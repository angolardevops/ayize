//! `s3://` e `objstore` (AEP-0035 F4) de ponta a ponta, contra um servidor S3 local mínimo que
//! verifica a assinatura SigV4 de cada pedido, pagina as listagens e regista os bytes servidos.

use ayize_stdlib::hash::sha256_hex;
use ayize_stdlib::s3::{authorization, Keys};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const SECRET: &str = "segredo-de-teste";

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Vec<u8>>,
    /// `(método, chave, bytes do corpo servido)` por pedido.
    log: Vec<(String, String, usize)>,
    /// Muda a ETag de tudo depois de tantos `GET` de objectos.
    change_after: Option<usize>,
}

#[derive(Clone)]
struct Server {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Server {
    fn start() -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = Server { port: l.local_addr().unwrap().port(), state: Arc::default() };
        let state = s.state.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let state = state.clone();
                std::thread::spawn(move || serve(c, &state));
            }
        });
        s
    }

    fn put(&self, key: &str, body: impl Into<Vec<u8>>) {
        self.state.lock().unwrap().objects.insert(key.into(), body.into());
    }

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.state.lock().unwrap().objects.get(key).cloned()
    }

    fn take_log(&self) -> Vec<(String, String, usize)> {
        std::mem::take(&mut self.state.lock().unwrap().log)
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn serve(c: TcpStream, state: &Mutex<State>) {
    let mut r = BufReader::new(c);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let (method, target) = (parts.next().unwrap().to_string(), parts.next().unwrap().to_string());
        let mut hs = BTreeMap::new();
        loop {
            let mut h = String::new();
            r.read_line(&mut h).unwrap();
            let Some((k, v)) = h.trim_end().split_once(':') else { break };
            hs.insert(k.to_ascii_lowercase(), v.trim().to_string());
        }
        let n = hs.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut body = vec![0; n];
        r.read_exact(&mut body).unwrap();
        let (status, extra, out) = answer(&method, &target, &hs, body, state);
        let len = extra.iter().find(|(k, _)| *k == "Content-Length").map_or(out.len().to_string(), |(_, v)| v.clone());
        let mut resp = format!("HTTP/1.1 {status} X\r\nContent-Length: {len}\r\n");
        for (k, v) in extra.iter().filter(|(k, _)| *k != "Content-Length") {
            resp.push_str(&format!("{k}: {v}\r\n"));
        }
        resp.push_str("\r\n");
        let w = r.get_mut();
        if w.write_all(resp.as_bytes()).and_then(|()| w.write_all(&out)).is_err() {
            return;
        }
    }
}

type Answer = (u16, Vec<(&'static str, String)>, Vec<u8>);

fn xml_err(status: u16, code: &str, msg: &str) -> Answer {
    (status, vec![], format!("<Error><Code>{code}</Code><Message>{msg}</Message></Error>").into_bytes())
}

fn answer(method: &str, target: &str, hs: &BTreeMap<String, String>, body: Vec<u8>, state: &Mutex<State>) -> Answer {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    // A assinatura, sobre os cabeçalhos que o cliente diz que assinou.
    let auth = hs.get("authorization").cloned().unwrap_or_default();
    let signed = auth.split("SignedHeaders=").nth(1).and_then(|s| s.split(',').next()).unwrap_or("");
    let list: Vec<(String, String)> =
        signed.split(';').map(|k| (k.to_string(), hs.get(k).cloned().unwrap_or_default())).collect();
    let keys = Keys { access: "AKTESTE".into(), secret: SECRET.into(), region: "eu-test-1".into() };
    let hash = sha256_hex(&body);
    let want = authorization(&keys, method, path, query, &list, &hash, hs.get("x-amz-date").map_or("", |s| s));
    if auth != want || !signed.contains("host") || hs.get("x-amz-content-sha256") != Some(&hash) {
        return xml_err(403, "SignatureDoesNotMatch", "bad signature");
    }
    let mut st = state.lock().unwrap();
    let key = decode(path.strip_prefix("/balde/").unwrap_or(""));
    if key.is_empty() {
        // ListObjectsV2, em páginas de 2.
        let q: BTreeMap<String, String> =
            query.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.into(), decode(v))).collect();
        let after = q.get("continuation-token").cloned().unwrap_or_default();
        let all: Vec<(&String, usize)> = st
            .objects
            .iter()
            .filter(|(k, _)| k.starts_with(&q["prefix"]) && **k > after)
            .map(|(k, v)| (k, v.len()))
            .collect();
        let mut x = String::from("<?xml version=\"1.0\"?><ListBucketResult>");
        for (k, n) in all.iter().take(2) {
            x.push_str(&format!("<Contents><Key>{}</Key><Size>{n}</Size></Contents>", k.replace('&', "&amp;")));
        }
        if all.len() > 2 {
            x.push_str(&format!("<IsTruncated>true</IsTruncated><NextContinuationToken>{}</NextContinuationToken>", all[1].0));
        } else {
            x.push_str("<IsTruncated>false</IsTruncated>");
        }
        x.push_str("</ListBucketResult>");
        st.log.push(("LIST".into(), q["prefix"].clone(), x.len()));
        return (200, vec![], x.into_bytes());
    }
    if method == "PUT" {
        st.log.push(("PUT".into(), key.clone(), 0));
        st.objects.insert(key, body);
        return (200, vec![], vec![]);
    }
    let gets = st.log.iter().filter(|l| l.0 == "GET").count();
    let etag = if st.change_after.is_some_and(|n| gets >= n) { "\"v2\"" } else { "\"v1\"" };
    let Some(data) = st.objects.get(&key).cloned() else {
        return if method == "HEAD" { (404, vec![], vec![]) } else { xml_err(404, "NoSuchKey", "nope") };
    };
    if method == "HEAD" {
        return (200, vec![("Content-Length", data.len().to_string()), ("ETag", etag.into())], vec![]);
    }
    if hs.get("if-match").is_some_and(|e| e != etag) {
        return xml_err(412, "PreconditionFailed", "changed");
    }
    let (a, b) = hs["range"].strip_prefix("bytes=").unwrap().split_once('-').unwrap();
    let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
    let part = data[a..=b.min(data.len() - 1)].to_vec();
    st.log.push(("GET".into(), key, part.len()));
    (206, vec![("ETag", etag.into())], part)
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize_objstore_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("tmp")).unwrap();
    d
}

/// Corre `src` em `dir` com o ambiente do servidor (e `env` por cima).
fn run(dir: &Path, s: &Server, env: &[(&str, &str)], src: &str) -> (bool, String, String) {
    std::fs::write(dir.join("t.az"), src).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ayize"));
    c.arg("run").arg("t.az").current_dir(dir);
    for k in ["AWS_SESSION_TOKEN", "AWS_DEFAULT_REGION"] {
        c.env_remove(k);
    }
    c.env("AWS_ACCESS_KEY_ID", "AKTESTE")
        .env("AWS_SECRET_ACCESS_KEY", SECRET)
        .env("AWS_REGION", "eu-test-1")
        .env("AWS_ENDPOINT_URL", format!("http://127.0.0.1:{}", s.port))
        .env("TMPDIR", dir.join("tmp"))
        .envs(env.iter().copied());
    let o = c.output().unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
}

/// Nenhum temporário de um sink ficou para trás.
fn no_leftovers(dir: &Path) {
    let left: Vec<_> = std::fs::read_dir(dir.join("tmp")).unwrap().flatten().map(|e| e.path()).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn csv_ida_e_volta_glob_e_objstore() {
    let (d, s) = (scratch("csv"), Server::start());
    for i in 0..5 {
        s.put(&format!("d/p{i}.csv"), format!("id,nome\n{i},n{i}\n{},m\n", i + 10));
    }
    s.put("d/sub/p9.csv", "id,nome\n999,x\n"); // o `*` não atravessa `/`
    s.put("d/p&q á.txt", "olá");
    std::fs::write(d.join("local.bin"), [0u8, 255, 10]).unwrap();
    let (ok, out, err) = run(
        &d,
        &s,
        &[("AWS_SESSION_TOKEN", "um-token")],
        r#"import data
import objstore
fn main() {
    print(data.scan_csv("s3://balde/d/p*.csv", columns: ["id"]).map(fn(df) => df.col("id").sum()).collect())
    print(data.sink_csv(data.scan_csv("s3://balde/d/p*.csv"), "s3://balde/out/tudo.csv"))
    print(data.scan_csv("s3://balde/out/tudo.csv", batch_rows: 4).map(fn(df) => df.nrows()).collect())
    print(objstore.list("s3://balde/d/p")?.map(fn(o) => o["key"]))
    print(objstore.upload("local.bin", "s3://balde/b/x.bin")?, objstore.list("s3://balde/b/")?)
    print(objstore.download("s3://balde/b/x.bin", "volta.bin")?, objstore.download("s3://balde/d/p&q á.txt", "t.txt")?)
    print(objstore.list("s3://balde/nada")?)
}
"#,
    );
    assert!(ok, "{err}");
    assert_eq!(
        out,
        "[10.0, 12.0, 14.0, 16.0, 18.0]\n10\n[4, 4, 2]\n\
         [d/p&q á.txt, d/p0.csv, d/p1.csv, d/p2.csv, d/p3.csv, d/p4.csv]\n\
         3 [{url: s3://balde/b/x.bin, key: b/x.bin, size: 3}]\n3 4\n[]\n"
    );
    assert_eq!(std::fs::read(d.join("volta.bin")).unwrap(), [0, 255, 10]);
    assert_eq!(std::fs::read_to_string(d.join("t.txt")).unwrap(), "olá");
    assert!(s.get("out/tudo.csv").unwrap().starts_with(b"id,nome\n0,n0\n"));
    no_leftovers(&d);
}

#[test]
fn get_e_put_com_bytes() {
    let (d, s) = (scratch("getput"), Server::start());
    s.put("g.bin", (0..9 * 1024 * 1024).map(|i| (i % 251) as u8).collect::<Vec<u8>>()); // dois pedidos
    s.put("vazio", "");
    let (ok, out, err) = run(
        &d,
        &s,
        &[],
        r#"import objstore
fn main() {
    print(objstore.put("s3://balde/x", b"\x00\xffa")?, objstore.get("s3://balde/x")?)
    print(objstore.put("s3://balde/t", "olá")?, objstore.get("s3://balde/t")?.to_str()?)
    print(objstore.get("s3://balde/vazio")?, objstore.put("s3://balde/v2", b"")?)
    let g = objstore.get("s3://balde/g.bin")?
    print(g.len(), g[250..253])
    objstore.put("s3://balde/copia", g)?
}
"#,
    );
    assert!(ok, "{err}");
    assert_eq!(out, "3 b\"\\x00\\xffa\"\n4 olá\nb\"\" 0\n9437184 b\"\\xfa\\x00\\x01\"\n");
    assert_eq!(s.get("x").unwrap(), [0, 255, b'a']);
    assert!(s.get("copia") == s.get("g.bin"));
    // Um objecto que muda entre os dois pedaços é um erro, e um que não existe também.
    s.take_log();
    s.state.lock().unwrap().change_after = Some(1);
    let main = |e: &str| format!("import objstore\nfn main() {{ print({e}) }}\n");
    let (ok, out, err) = run(&d, &s, &[], &main("objstore.get(\"s3://balde/g.bin\")"));
    assert!(ok && out.starts_with("Err(") && out.contains("changed while it was being read"), "{out}{err}");
    // O que falha fora do programa (servidor, URL, credenciais, disco) é um `Err`, e ele continua.
    for (e, env, want) in [
        ("objstore.get(\"s3://balde/nao\")", &[][..], "no such object"),
        ("objstore.put(\"s3://balde/\", b\"a\")", &[], "not an object"),
        ("objstore.list(\"balde\")", &[], "missing s3://"),
        ("objstore.upload(\"nao-existe.bin\", \"s3://balde/x\")", &[], "nao-existe.bin"),
        ("objstore.download(\"s3://balde/x\", \"nao/existe.bin\")", &[], "nao/existe.bin"),
        ("objstore.list(\"s3://balde/\")", &[("AWS_ACCESS_KEY_ID", "")], "AWS_ACCESS_KEY_ID is not set"),
    ] {
        let (ok, out, err) = run(&d, &s, env, &main(e));
        assert!(ok && out.starts_with("Err(") && out.contains(want), "{e}: {out}{err}");
    }
    // Um argumento do tipo errado é erro de quem chama: o `check` recusa-o antes de correr.
    let (ok, _, err) = run(&d, &s, &[], &main("objstore.put(\"s3://balde/n\", 3)"));
    assert!(!ok && err.contains("E0510"), "{err}");
}

/// `(expressão, ambiente a mais, o que o erro tem de dizer)`.
type Case = (&'static str, &'static [(&'static str, &'static str)], &'static str);

#[test]
fn erros_dizem_a_causa_e_um_sink_que_falha_nao_envia_nada() {
    let (d, s) = (scratch("erros"), Server::start());
    s.put("a.csv", "x\n1\n");
    s.put("o.csv", "antes");
    let cases: [Case; 9] = [
        ("data.scan_csv(\"s3://balde/a.csv\")", &[("AWS_ACCESS_KEY_ID", "")], "AWS_ACCESS_KEY_ID is not set"),
        ("data.scan_csv(\"s3://balde/a.csv\")", &[("AWS_SECRET_ACCESS_KEY", "errado")], "access denied"),
        ("data.scan_csv(\"s3://balde/*.csv\")", &[("AWS_SECRET_ACCESS_KEY", "errado")], "SignatureDoesNotMatch"),
        ("data.scan_csv(\"s3://balde/nao.csv\")", &[], "no such object"),
        ("data.scan_csv(\"s3://balde/z*.csv\")", &[], "no files match"),
        ("data.scan_csv(\"s3://balde/*/a.csv\")", &[], "only supported in the file name"),
        ("data.scan_csv(\"s3://balde\")", &[], "not an object"),
        ("data.sink_csv([data.from_cols({\"x\": [1]}), 2], \"s3://balde/o.csv\")", &[], "element 2 is integer"),
        ("data.sink_csv([data.from_cols({\"x\": [1]})], \"s3://BALDE/o.csv\")", &[], "bucket name"),
    ];
    for (expr, env, want) in cases {
        // Num `dyn`, o erro é o da execução, e não o do `check`.
        let (ok, _, err) = run(&d, &s, env, &format!("import data\nfn main() {{ let data: dyn = data  print({expr}) }}\n"));
        assert!(!ok, "{expr} should fail");
        assert!(err.contains(want), "{expr}: expected `{want}` in:\n{err}");
        assert!(!err.contains(SECRET), "the secret must not be printed:\n{err}");
    }
    assert_eq!(s.get("o.csv").unwrap(), b"antes");
    no_leftovers(&d);
}

#[test]
fn objecto_que_muda_a_meio_da_erro_e_nao_mistura_versoes() {
    let (d, s) = (scratch("muda"), Server::start());
    s.put("g.bin", vec![7u8; 9 * 1024 * 1024]); // dois pedidos de no máximo 8 MiB
    let src = "import objstore\nfn main() { print(objstore.download(\"s3://balde/g.bin\", \"g.bin\")) }\n";
    let (ok, out, err) = run(&d, &s, &[], src);
    assert!(ok && out == "Ok(9437184)\n", "{out}{err}");
    let sizes: Vec<usize> = s.take_log().into_iter().filter(|l| l.0 == "GET").map(|l| l.2).collect();
    assert_eq!(sizes, [8 << 20, 1 << 20]);
    std::fs::remove_file(d.join("g.bin")).unwrap();
    s.state.lock().unwrap().change_after = Some(1);
    let (ok, out, err) = run(&d, &s, &[], src);
    assert!(ok && out.starts_with("Err(") && out.contains("changed while it was being read"), "{out}{err}");
    assert!(!d.join("g.bin").exists());
}

#[cfg(feature = "parquet")]
#[test]
fn parquet_le_so_o_footer_as_colunas_e_os_row_groups_precisos() {
    let (d, s) = (scratch("parquet"), Server::start());
    let (ok, out, err) = run(
        &d,
        &s,
        &[],
        r#"import data
import iter
fn parte(i: int) {
    let ids = iter.range(i * 2000, i * 2000 + 2000).collect()
    return data.from_cols({"id": ids, "t": ids.map(fn(x) => "linha ${x} ${x * 7919 % 10007}")})
}
fn main() {
    print(data.sink_parquet(iter.range(0, 10).map(parte), "s3://balde/p/a.parquet", row_group_rows: 2000))
}
"#,
    );
    assert!(ok && out == "20000\n", "{err}");
    no_leftovers(&d);
    let size = s.get("p/a.parquet").unwrap().len();
    let read = |opts: &str| {
        s.take_log();
        let (ok, out, err) = run(
            &d,
            &s,
            &[],
            &format!(
                "import data\nfn main() {{ print(data.scan_parquet(\"s3://balde/p/*.parquet\"{opts}).map(fn(df) => df.col(\"id\").sum()).reduce(fn(a, b) => a + b)) }}\n"
            ),
        );
        assert!(ok, "{err}");
        let gets: Vec<usize> = s.take_log().into_iter().filter(|l| l.0 == "GET").map(|l| l.2).collect();
        (out, gets.iter().sum::<usize>(), gets.len())
    };
    let (out, all, n) = read("");
    assert_eq!(out, "199990000.0\n");
    assert!(all <= size + size / 10, "reads each byte about once: {all} of {size}");
    // 10 row groups × 2 colunas, uma janela cada, mais o footer: não um pedido por página.
    assert!(n <= 26, "{n} requests");
    let (out, some, _) = read(", where: {\"id\": [\">=\", 18000]}");
    assert_eq!(out, "37999000.0\n");
    assert!(some * 100 <= size * 15, "where read {some} of {size} bytes");
    let (out, ids, _) = read(", columns: [\"id\"]");
    assert_eq!(out, "199990000.0\n");
    assert!(ids * 2 < size, "columns read {ids} of {size} bytes");
    eprintln!("size {size}: all {all} in {n} requests, where {some}, columns {ids}");
}
