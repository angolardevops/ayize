//! Os exemplos da documentação correm, e a saída mostrada é a verdadeira.
//!
//! Regra: um bloco de código Ayize em `doc/index.html` tem de correr sem erro. As excepções
//! dizem porquê, à vista do leitor, num `data-nota` ("precisa de rede", "fragmento"…).
//!
//! `data-doc` pede mais do que isso e compara o bloco `<pre class="out">` que se segue:
//! - `corre`: termina bem e o stdout é esse;
//! - `avisa`: termina bem e mostra esse aviso (stderr, depois stdout);
//! - `falha`: termina mal, com essa saída e essa mensagem (stdout, depois stderr);
//! - `testa`: passa em `ayize test`, com esse relatório.
//! - `reprova`: `ayize test` sai com erro, com esse relatório.
//!
//! Um comentário `// => valor` no fim de uma linha promete o que essa linha escreve, e também se compara.
//! Depois do valor pode vir uma explicação, separada por dois espaços: `// => 4.0  (a raiz)`.
//! `data-args` passa opções ao `ayize run` de um exemplo que só corre com elas (`--allow-ffi=c`).
//!
//! Se a linguagem mudou de propósito, `AYIZE_DOC_BLESS=1 cargo test -p ayize-cli --test
//! doc_examples` reescreve as saídas no HTML. Revê o diff: o texto à volta pode já não bater certo.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

struct Exemplo {
    seccao: String,
    ficheiro: String,
    modo: String,
    /// Opções extra do `ayize run`.
    args: Vec<String>,
    codigo: String,
    /// Intervalo de bytes, no HTML, do texto da saída esperada.
    saida: Option<std::ops::Range<usize>>,
}

impl Exemplo {
    fn vazio(ficheiro: &str) -> Self {
        let (seccao, modo, codigo) = Default::default();
        Exemplo { seccao, ficheiro: ficheiro.to_string(), modo, args: Vec::new(), codigo, saida: None }
    }
}

fn html_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("doc/index.html")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#x27;", "'").replace("&amp;", "&")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn atributo<'a>(tag: &'a str, nome: &str) -> Option<&'a str> {
    let (_, resto) = tag.split_once(&format!("{nome}=\""))?;
    resto.split('"').next()
}

/// `(abertura da tag, intervalo do conteúdo)` do próximo `<pre…><code…>` a partir de `de`.
fn proximo_bloco(html: &str, de: usize) -> Option<(&str, std::ops::Range<usize>)> {
    let ini = de + html[de..].find("<pre")?;
    let code = ini + html[ini..].find("<code")?;
    let conteudo = code + html[code..].find('>')? + 1;
    let fim = conteudo + html[conteudo..].find("</code></pre>")?;
    Some((&html[ini..conteudo], conteudo..fim))
}

fn exemplos(html: &str) -> Vec<Exemplo> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some((tag, r)) = proximo_bloco(html, pos) {
        pos = r.end;
        let lingua = tag.split_once("<code").and_then(|(_, c)| atributo(c, "class"));
        if lingua.is_some_and(|l| l != "az") {
            continue;
        }
        let modo = atributo(tag, "data-doc");
        let args = atributo(tag, "data-args");
        if modo.is_none() && args.is_none() && atributo(tag, "data-nota").is_some() {
            continue;
        }
        let seccao = html[..r.start].rfind("<section").map(|i| atributo(&html[i..], "id").unwrap_or("?"));
        // A saída pode estar mais abaixo (dentro de "Ver a resposta"), mas é sempre o bloco seguinte.
        let saida = modo.and_then(|_| proximo_bloco(html, r.end)).filter(|(t, _)| t.contains("class=\"out")).map(|(_, s)| s);
        out.push(Exemplo {
            seccao: seccao.unwrap_or("?").to_string(),
            ficheiro: atributo(tag, "data-file").filter(|f| f.ends_with(".az")).unwrap_or("example.az").to_string(),
            modo: modo.unwrap_or("").to_string(),
            args: args.unwrap_or("").split_whitespace().map(String::from).collect(),
            codigo: unescape(&html[r]),
            saida,
        });
    }
    out
}

/// O relatório de `ayize test` traz a duração, que muda a cada corrida: a do conjunto, e a de cada teste que
/// demore pelo menos 1 ms.
fn sem_duracao(s: &str) -> String {
    let linha = |l: &str| match l.split_once(" test(s) in ") {
        Some((antes, resto)) => format!("{antes} test(s){}", resto.split_once(" ms").map_or(resto, |(_, r)| r)),
        None => match l.strip_suffix(" ms)").and_then(|x| x.rsplit_once(" (")) {
            Some((antes, n)) if n.bytes().all(|b| b.is_ascii_digit()) => antes.to_string(),
            _ => l.to_string(),
        },
    };
    s.lines().map(linha).collect::<Vec<_>>().join("\n")
}

#[test]
fn a_duracao_nao_conta() {
    let s = "✓      test_a (1 ms)\n✓      test_b\n\n2 test(s) in 12 ms: 2 passed\n";
    assert_eq!(sem_duracao(s), "✓      test_a\n✓      test_b\n\n2 test(s): 2 passed");
}

const PROMESSA: &str = "// => ";

/// Confere cada `// => valor`: corre uma cópia do programa em que marcas rodeiam o que a linha escreve.
fn promessas(e: &Exemplo, dir: &Path) -> Result<(), String> {
    let mut esperado = Vec::new();
    let marcado: Vec<String> = e
        .codigo
        .lines()
        .enumerate()
        .map(|(n, l)| match l.split_once(PROMESSA) {
            Some((codigo, valor)) => {
                esperado.push((n, valor.trim_end()));
                format!("print(\"§{n}<\")  {codigo}  print(\"§{n}>\")")
            }
            None => l.to_string(),
        })
        .collect();
    if esperado.is_empty() {
        return Ok(());
    }
    let copia = Exemplo { codigo: marcado.join("\n"), args: e.args.clone(), ..Exemplo::vazio(&e.ficheiro) };
    let so = corre(&copia, dir).map_err(|m| format!("com as marcas de `// =>`, {m}"))?;
    for (n, valor) in esperado {
        let (abre, fecha) = (format!("§{n}<\n"), format!("§{n}>"));
        let reais: Vec<&str> =
            so.split(&abre).skip(1).filter_map(|s| s.split(&fecha).next()).map(|s| s.trim_end_matches('\n')).collect();
        let certo = |r: &&str| valor.strip_prefix(*r).is_some_and(|resto| resto.is_empty() || resto.starts_with("  "));
        if reais.is_empty() || !reais.iter().all(certo) {
            return Err(format!("linha {}: a doc promete `{valor}`, a Ayize escreve {reais:?}", n + 1));
        }
    }
    Ok(())
}

/// Corre o exemplo numa pasta só dele. `Ok` traz a saída real; `Err`, o que correu mal.
fn corre(e: &Exemplo, dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|x| x.to_string())?;
    std::fs::write(dir.join(&e.ficheiro), &e.codigo).map_err(|x| x.to_string())?;
    let verbo = if matches!(e.modo.as_str(), "testa" | "reprova") { "test" } else { "run" };
    let p = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg(verbo)
        .args(&e.args)
        .arg(&e.ficheiro)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env_remove("AYIZE_LANG")
        .output()
        .map_err(|x| x.to_string())?;
    let (so, se) = (String::from_utf8_lossy(&p.stdout), String::from_utf8_lossy(&p.stderr));
    if p.status.success() == matches!(e.modo.as_str(), "falha" | "reprova") {
        return Err(format!("terminou com {:?}\n{so}{se}", p.status.code()));
    }
    let real = match e.modo.as_str() {
        "falha" => format!("{so}{se}"),
        "avisa" => format!("{se}{so}"),
        "testa" | "reprova" => sem_duracao(&se),
        _ => so.into_owned(),
    };
    Ok(real.trim_end().to_string())
}

#[test]
fn exemplos_da_documentacao_correm() {
    // Num checkout com CRLF as saídas não bateriam certo por uma razão que nada tem a ver com elas.
    let html = std::fs::read_to_string(html_path()).expect("doc/index.html").replace("\r\n", "\n");
    let exs = exemplos(&html);
    assert!(exs.len() > 150, "só {} exemplos encontrados: o formato do HTML mudou?", exs.len());
    let base = std::env::temp_dir().join(format!("ayize-doc-{}", std::process::id()));
    let (seguinte, reais) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    let n = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| loop {
                let i = seguinte.fetch_add(1, Ordering::Relaxed);
                let Some(e) = exs.get(i) else { break };
                let r = corre(e, &base.join(i.to_string()))
                    .and_then(|s| promessas(e, &base.join(format!("{i}-marcas"))).map(|()| s));
                reais.lock().expect("resultados").push((i, r));
            });
        }
    });
    let _ = std::fs::remove_dir_all(&base);

    let bless = std::env::var_os("AYIZE_DOC_BLESS").is_some();
    let mut reais = reais.into_inner().expect("resultados");
    reais.sort_by_key(|(i, _)| *i);
    let (mut falhas, mut novo) = (Vec::new(), html.clone());
    // Do fim para o princípio: trocar uma saída não desloca as que faltam trocar.
    for (i, real) in reais.into_iter().rev() {
        let e = &exs[i];
        let onde = format!("#{} ({})\n{}", e.seccao, e.ficheiro, e.codigo);
        match (real, &e.saida) {
            (Err(m), _) => falhas.push(format!("{onde}\n--- {m}")),
            (Ok(_), None) if !e.modo.is_empty() => falhas.push(format!("{onde}\n--- falta o <pre class=\"out\"> a seguir")),
            (Ok(real), Some(r)) if unescape(&html[r.clone()]) != real => {
                if bless {
                    novo.replace_range(r.clone(), &escape(&real));
                } else {
                    falhas.push(format!("{onde}\n--- a doc mostra:\n{}\n--- a Ayize dá:\n{real}", unescape(&html[r.clone()])));
                }
            }
            _ => {}
        }
    }
    if bless && novo != html {
        std::fs::write(html_path(), novo).expect("gravar doc/index.html");
    }
    assert!(falhas.is_empty(), "{} exemplo(s) da documentação falharam:\n\n{}", falhas.len(), falhas.join("\n\n"));
}
