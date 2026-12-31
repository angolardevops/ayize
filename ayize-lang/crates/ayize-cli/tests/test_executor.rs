//! O executor do `ayize test`: paralelismo, escolha dos testes, limites, repetições e `--watch`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Uma pasta nova com estes ficheiros, apagada no fim.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str, files: &[(&str, &str)]) -> Dir {
        let dir = std::env::temp_dir().join(format!("ayize_executor_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let d = Dir(dir);
        files.iter().for_each(|(f, src)| d.write(f, src));
        d
    }

    /// `DIR` na fonte é esta pasta.
    fn write(&self, file: &str, src: &str) {
        std::fs::write(self.0.join(file), src.replace("DIR", &self.0.to_string_lossy())).expect("write .az");
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ayize"));
        c.arg("test").args(args).current_dir(&self.0).env_remove("AYIZE_LANG");
        c
    }

    fn run(&self, args: &[&str]) -> Run {
        let start = Instant::now();
        let out = self.cmd(args).output().expect("launch ayize");
        Run {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            report: String::from_utf8_lossy(&out.stderr).into_owned(),
            took: start.elapsed(),
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    report: String,
    took: Duration,
}

impl Run {
    #[track_caller]
    fn want(self, code: i32, has: &[&str], lacks: &[&str]) -> Run {
        assert_eq!(self.code, Some(code), "{self:#?}");
        for w in has {
            assert!(self.report.contains(w), "falta `{w}`:\n{}", self.report);
        }
        for w in lacks {
            assert!(!self.report.contains(w), "não devia ter `{w}`:\n{}", self.report);
        }
        self
    }

    /// Os testes com resultado, sem o tempo, e o sumário, sem o tempo.
    fn lines(&self) -> Vec<String> {
        let line = |l: &str| match (l.split_once(" test(s) in "), l.strip_suffix(" ms)").and_then(|l| l.rsplit_once(" ("))) {
            (Some((n, rest)), _) => format!("{n}:{}", rest.split_once(':').map_or("", |r| r.1)),
            (_, Some((l, _))) => l.to_string(),
            _ => l.to_string(),
        };
        self.report.lines().map(line).collect()
    }

    fn tests(&self) -> Vec<String> {
        self.lines().iter().filter_map(|l| l.trim_start().strip_prefix("✓      ").map(str::to_string)).collect()
    }
}

const OK: &str = "fn test_ok() { assert(true, \"x\") }\n";

// ── ao mesmo tempo ──

/// Cada ficheiro espera pelo outro: só passam se correrem os dois ao mesmo tempo.
#[test]
fn os_ficheiros_correm_ao_mesmo_tempo_e_com_um_job_nao() {
    let encontro = |eu: &str, outro: &str| {
        format!(
            "import io\nimport time\nfn test_{eu}() {{\n    io.write(\"DIR/{eu}.on\", \"x\")?\n    \
             while is_err(io.read_to_string(\"DIR/{outro}.on\")) {{ time.sleep(0.01) }}\n}}\n"
        )
    };
    let d = Dir::new("encontro", &[("a.az", &encontro("a", "b")), ("b.az", &encontro("b", "a"))]);
    d.run(&["-j", "2", "--timeout", "20s", "."]).want(0, &["2 passed"], &[]);
    for f in ["a.on", "b.on"] {
        std::fs::remove_file(d.0.join(f)).expect("rm");
    }
    // `a` espera em vão; `b` já encontra a marca de `a`.
    d.run(&["-j", "1", "--timeout", "500ms", "."]).want(1, &["FAIL test_a", "E0622", "1 passed, 1 failed"], &[]);
}

/// O relatório e o que os programas escrevem saem pela ordem dos ficheiros, com qualquer `--jobs`.
#[test]
fn o_relatorio_nao_depende_dos_jobs() {
    let files: Vec<(String, String)> = (0..8)
        .map(|i| {
            let serial = if i % 3 == 0 { "@serial\n" } else { "" };
            let src = format!(
                "import time\nfn test_a{i}() {{ time.sleep({}) print(\"stdout {i}\") }}\n{serial}fn test_b{i}() {{ assert({i} != 5, \"cinco\") }}\n",
                (8 - i) as f64 * 0.02
            );
            (format!("f{i}.az"), src)
        })
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let d = Dir::new("ordem", &files);
    let um = d.run(&["-j", "1", "."]).want(1, &["15 passed, 1 failed"], &[]);
    assert_eq!(um.stdout, (0..8).map(|i| format!("stdout {i}\n")).collect::<String>());
    for jobs in ["2", "8"] {
        let varios = d.run(&["-j", jobs, "."]);
        assert_eq!((um.lines(), &um.stdout), (varios.lines(), &varios.stdout), "--jobs {jobs}");
    }
}

/// `@serial`: nenhum outro ficheiro corre ao lado. Sem a anotação, o mesmo teste vê os outros.
#[test]
fn serial_corre_sozinho() {
    let vizinho = |n: u32| {
        (format!("v{n}.az"), format!("import io\nimport os\nimport time\nfn test_v{n}() {{\n    io.write(\"DIR/v{n}.on\", \"x\")?\n    time.sleep(1.5)\n    os.exec(\"rm\", [\"DIR/v{n}.on\"])\n}}\n"))
    };
    let so = "import io\nimport time\n@serial\nfn test_so() {\n    time.sleep(0.5)\n    \
              for n in 1..4 { assert(is_err(io.read_to_string(\"DIR/v${n}.on\")), \"vi o ${n}\") }\n}\n";
    let vs: Vec<_> = (1..4).map(vizinho).collect();
    let mut files: Vec<(&str, &str)> = vs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    files.push(("a_so.az", so));
    let d = Dir::new("serial", &files);
    d.run(&["-j", "4", "."]).want(0, &["4 passed"], &[]);
    d.write("a_so.az", &so.replace("@serial\n", ""));
    d.run(&["-j", "4", "."]).want(1, &["vi o "], &[]);
}

#[test]
fn serial_so_se_aceita_num_teste_e_o_fmt_guarda_a() {
    for (i, src) in ["@serial\nfn soma() { return 1 }\n", "@serial\nstruct A { x: int }\n", "@serial @lento\nfn test_a() { return nil }\n"].iter().enumerate() {
        let d = Dir::new(&format!("ann{i}"), &[("a.az", src)]);
        d.run(&["a.az"]).want(1, &["E0618"], &[]);
    }
    let d = Dir::new("fmt", &[("a.az", "@serial\n// porquê\nfn test_a() {\nassert(true, \"x\") }\n")]);
    let fmt = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("fmt").arg(d.0.join("a.az")).status().expect("fmt");
    assert!(fmt.success());
    let out = std::fs::read_to_string(d.0.join("a.az")).expect("read");
    assert_eq!(out, "@serial\n// porquê\nfn test_a() {\n    assert(true, \"x\")\n}\n");
}

// ── que testes correm ──

const SUITE: &str = r#"import test
import fuzz
test.describe("soma", fn() {
    test.it("zeros", fn() { test.expect(0).to_equal(0) })
    test.it("grandes", fn() { test.expect(1).to_equal(1) }, tags: ["slow"])
}, tags: ["math"])
test.it("rede", fn() { test.expect(1).to_equal(1) }, tags: ["net", "slow"])
fuzz.run(fuzz.int(), fn(n) => true, name: "aleatório", runs: 3, tags: ["fuzz"])
fn test_dobro() { assert(true, "x") }
"#;

#[test]
fn filtro_e_etiquetas_escolhem_os_testes() {
    let d = Dir::new("filtro", &[("a.az", SUITE), ("b.az", OK)]);
    let casos: [(&[&str], &[&str]); 9] = [
        (&["--filter", "zeros"], &["zeros"]),
        (&["--filter", "soma › "], &["zeros", "grandes"]),
        (&["--filter", "zeros", "--filter", "test_"], &["zeros", "test_dobro", "test_ok"]),
        (&["--tag", "slow"], &["grandes", "rede"]),
        (&["--tag", "math"], &["zeros", "grandes"]),
        (&["--tag", "math", "--filter", "gran"], &["grandes"]),
        (&["--tag", "net", "--tag", "math"], &["zeros", "grandes", "rede"]),
        (&["--filter", "test_ok"], &["test_ok"]),
        (&[], &["zeros", "grandes", "rede", "test_dobro", "test_ok"]),
    ];
    for (args, want) in casos {
        let r = d.run(&[args, &["a.az", "b.az"]].concat());
        assert_eq!((r.code, r.tests()), (Some(0), want.iter().map(|s| s.to_string()).collect()), "{args:?}\n{}", r.report);
    }
    d.run(&["--tag", "fuzz", "."]).want(0, &["✓ fuzz aleatório", "1 passed, 5 not selected"], &[]);
}

/// Um filtro com um erro de escrita não pode dar sucesso.
#[test]
fn nenhum_teste_escolhido_e_erro() {
    let d = Dir::new("nada", &[("a.az", SUITE), ("b.az", OK)]);
    d.run(&["--filter", "Zeros", "."]).want(1, &["no test in . matches --filter \"Zeros\" (6 test(s) left out)"], &["registers no tests"]);
    d.run(&["--tag", "slwo", "."]).want(1, &["--tag \"slwo\""], &[]);
    d.run(&["--filter", "Zeros", "--allow-empty", "."]).want(0, &[], &[]);
}

/// O que falha fora dos testes escolhidos continua a ver-se: o topo pode ter parado antes de os registar.
#[test]
fn o_filtro_nao_esconde_o_erro_do_topo_nem_o_que_corre_dentro_do_teste() {
    let topo = "import test\ntest.it(\"a\", fn() { test.expect(1).to_equal(1) })\nlet _x = [1][9]\ntest.it(\"b\", fn() { })\n";
    let d = Dir::new("topo", &[("a.az", topo)]);
    d.run(&["--filter", "a", "a.az"]).want(1, &["FAIL top level", "E0502"], &[]);
    d.run(&["--shard", "1/50", "a.az"]).want(1, &["FAIL top level"], &[]);
    let dentro = "import test\nfn test_fora() { test.it(\"cá dentro\", fn() { test.expect(1).to_equal(2) }) }\n";
    let d = Dir::new("dentro", &[("a.az", dentro)]);
    d.run(&["--filter", "test_fora", "a.az"]).want(1, &["FAIL cá dentro", "1 passed, 1 failed"], &["not selected"]);
}

#[test]
fn etiquetas_erradas_sao_erro() {
    for (i, args) in ["tags: \"slow\"", "tags: [1]", "tag: [\"slow\"]"].iter().enumerate() {
        let src = format!("import test\ntest.it(\"a\", fn() {{ test.expect(1).to_equal(1) }}, {args})\n");
        Dir::new(&format!("tags{i}"), &[("a.az", &src)]).run(&["a.az"]).want(1, &["E0"], &["1 passed"]);
    }
}

#[test]
fn as_partes_do_shard_sao_todos_os_testes_uma_vez_cada() {
    let muitos: String = (0..40).map(|i| format!("fn test_m{i}() {{ assert(true, \"x\") }}\n")).collect();
    let d = Dir::new("shard", &[("a.az", SUITE), ("m.az", &muitos)]);
    let mut todos = d.run(&["."]).want(0, &[], &[]).tests();
    let mut partes: Vec<String> = (1..=4).flat_map(|i| d.run(&["--shard", &format!("{i}/4"), "."]).want(0, &[], &[]).tests()).collect();
    todos.sort();
    partes.sort();
    assert_eq!((todos.len(), &todos), (44, &partes));
    // Mais partes do que testes: as vazias não são um erro.
    let d = Dir::new("shard_vazio", &[("a.az", OK)]);
    let codes: Vec<_> = (1..=5).map(|i| d.run(&["--shard", &format!("{i}/5"), "."])).collect();
    assert!(codes.iter().all(|r| r.code == Some(0)), "{codes:#?}");
    assert_eq!(codes.iter().filter(|r| r.report.contains("1 passed")).count(), 1);
    for mau in ["0/3", "4/3", "1", "a/b", "1/0"] {
        assert_eq!(d.run(&["--shard", mau, "."]).code, Some(2), "{mau}");
    }
}

#[test]
fn varios_caminhos_sem_repetir_ficheiros() {
    let d = Dir::new("caminhos", &[("a.az", OK), ("b.az", &OK.replace("ok", "outro"))]);
    d.run(&["b.az", ".", "./a.az"]).want(0, &["2 passed"], &[]);
    d.run(&["a.az", "nao_existe.az"]).want(1, &["nao_existe.az", "1 passed, 1 file(s) not tested"], &[]);
}

// ── limites ──

#[test]
fn o_timeout_reprova_o_teste_preso_e_os_outros_correm() {
    let src = r#"import test
import time
test.describe("s", fn() {
    test.it("preso", fn() { while true { } })
    test.it("a dormir", fn() { time.sleep(60) })
    test.it("depois", fn() { test.expect(1).to_equal(1) })
})
fn test_fim() { assert(true, "x") }
"#;
    let d = Dir::new("timeout", &[("a.az", src)]);
    for sched in ["threads", "green"] {
        let out = d.cmd(&["--timeout", "300ms", "a.az"]).env("AYIZE_SCHED", sched).output().expect("ayize");
        let r = Run { code: out.status.code(), stdout: String::new(), report: String::from_utf8_lossy(&out.stderr).into_owned(), took: Duration::ZERO };
        r.want(1, &["FAIL s › preso", "FAIL s › a dormir", "[E0622] the test took longer than 300ms", "2 passed, 2 failed"], &["top level"]);
    }
}

/// O tempo é de cada teste, e não do ficheiro. O das instruções de topo também conta.
#[test]
fn o_timeout_conta_por_teste() {
    let varios = "import test\nimport time\nfor i in 0..5 { test.it(\"t${i}\", fn() { time.sleep(0.4) }) }\n";
    let topo = "import test\ntest.it(\"a\", fn() { test.expect(1).to_equal(1) })\nwhile true { }\n";
    let d = Dir::new("por_teste", &[("varios.az", varios), ("topo.az", topo)]);
    d.run(&["--timeout", "1500ms", "varios.az"]).want(0, &["5 passed"], &[]);
    d.run(&["--timeout", "300ms", "topo.az"]).want(1, &["FAIL top level", "E0622", "1 passed, 1 failed"], &[]);
}

#[test]
fn fail_fast_para_no_primeiro_e_nao_espera_pelos_outros() {
    let falha = "fn test_a() { assert(true, \"x\") }\nfn test_b() { assert(false, \"x\") }\nfn test_c() { assert(true, \"x\") }\n";
    let lento = "import time\nfn test_lento() { time.sleep(60) }\n";
    let d = Dir::new("fail_fast", &[("a.az", falha), ("b.az", lento), ("c.az", OK)]);
    d.run(&["--fail-fast", "-j", "1", "."]).want(1, &["1 passed, 1 failed; stopped at the first failure, 2 file(s) not run"], &["test_c", "test_ok"]);
    let r = d.run(&["--fail-fast", "-j", "3", "."]).want(1, &["FAIL test_b", "stopped at the first failure"], &["test_c", "FAIL test_lento"]);
    assert!(r.took < Duration::from_secs(30), "esperou pelo teste lento: {:?}", r.took);
    d.run(&["--fail-fast", "c.az"]).want(0, &["1 passed"], &["stopped"]);
}

// ── repetições ──

/// `test_{nome}` falha até à `n`-ésima vez que corre.
fn instavel(nome: &str, n: usize) -> String {
    format!(
        "fn test_{nome}() {{\n    let p = \"DIR/{nome}.vezes\"\n    let antes = unwrap_or(io.read_to_string(p), \"\")\n    \
         io.write(p, antes + \"x\")?\n    assert(len(antes) >= {n}, \"falhei na ${{len(antes) + 1}}\")\n}}\n"
    )
}

#[test]
fn retries_marca_o_instavel_e_mostra_a_primeira_falha() {
    let src = format!("import io\n{}{}{}", instavel("segura", 0), instavel("instavel", 2), instavel("ma", 99));
    let d = Dir::new("retries", &[("a.az", &src)]);
    let vezes = |n: &str| std::fs::read_to_string(d.0.join(format!("{n}.vezes"))).unwrap_or_default().len();
    d.run(&["--retries", "3", "a.az"]).want(
        1,
        &["flaky, passed on attempt 3: test_instavel", "FLAKY test_instavel", "falhei na 1", "FAIL test_ma", "3 test(s)", "2 passed (1 flaky), 1 failed"],
        &["falhei na 2", "falhei na 4"],
    );
    // Só se repete o que falhou.
    assert_eq!((vezes("segura"), vezes("instavel"), vezes("ma")), (1, 3, 4));
    // Sem `ma`, um instável não reprova; e sem `--retries` é uma falha.
    let d = Dir::new("retries_ok", &[("a.az", &format!("import io\n{}", instavel("i", 1)))]);
    d.run(&["--retries", "1", "a.az"]).want(0, &["1 passed (1 flaky)"], &["FAIL"]);
    std::fs::remove_file(d.0.join("i.vezes")).expect("rm");
    d.run(&["a.az"]).want(1, &["1 failed"], &["flaky"]);
}

/// Dois `test.it` com o mesmo nome: repete-se o que falhou, e não o outro. E um que mata o processo.
#[test]
fn retries_com_nomes_repetidos_e_com_o_processo_a_morrer() {
    let src = r#"import test
import io
import os
fn vez(nome: string) -> Result<int, string> {
    let antes = unwrap_or(io.read_to_string("DIR/" + nome), "")
    io.write("DIR/" + nome, antes + "x")?
    return Ok(len(antes))
}
test.it("igual", fn() { vez("um")? test.expect(1).to_equal(1) })
test.it("igual", fn() { test.expect(vez("dois")?).to_equal(1) })
test.it("sai", fn() { if vez("sai")? == 0 { os.exit(0) } })
"#;
    let d = Dir::new("retries_nomes", &[("a.az", src)]);
    d.run(&["--retries", "1", "a.az"]).want(0, &["3 test(s)", "3 passed (2 flaky)", "actual:   0", "expected: 1", "E0620"], &["FAIL"]);
    let vezes = |n: &str| std::fs::read_to_string(d.0.join(n)).unwrap_or_default().len();
    assert_eq!((vezes("um"), vezes("dois"), vezes("sai")), (1, 2, 2));
}

/// Se o topo falhou, há testes que não chegaram a registar-se: repetir até passar escondia-os.
#[test]
fn retries_nao_repete_o_topo() {
    let src = "import test\nimport io\ntest.it(\"a\", fn() { test.expect(1).to_equal(1) })\n\
               if is_err(io.read_to_string(\"DIR/m\")) { io.write(\"DIR/m\", \"x\")?\n let _x = [1][9] }\n\
               test.it(\"b\", fn() { test.expect(1).to_equal(1) })\n";
    let d = Dir::new("retries_topo", &[("a.az", src)]);
    d.run(&["--retries", "3", "a.az"]).want(1, &["FAIL top level"], &["flaky"]);
}

#[test]
fn fail_fast_so_para_depois_das_repeticoes() {
    let src = format!("import io\n{}{}{}", instavel("i", 1), instavel("ma", 99), instavel("fim", 0));
    let d = Dir::new("ff_retries", &[("a.az", &src)]);
    d.run(&["--fail-fast", "--retries", "1", "a.az"]).want(1, &["1 passed (1 flaky), 1 failed; stopped"], &["test_fim"]);
}

// ── --watch ──

fn espera(p: &Path, o_que: &str, vezes: usize) -> String {
    let start = Instant::now();
    loop {
        let s = std::fs::read_to_string(p).unwrap_or_default();
        if s.matches(o_que).count() >= vezes {
            return s;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "não apareceu {vezes}x `{o_que}`:\n{s}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn watch_volta_a_correr_quando_um_ficheiro_muda() {
    let d = Dir::new("watch", &[("a_test.az", "import soma\nfn test_soma() { assert(soma.add(1, 1) == 2, \"soma\") }\n"), ("soma.az", "fn add(a: int, b: int) -> int { return a - b }\n")]);
    let log = d.0.join("log");
    let mut child = d
        .cmd(&["--watch", "a_test.az"])
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).expect("log"))
        .spawn()
        .expect("ayize --watch");
    let visto = std::panic::catch_unwind(|| {
        espera(&log, "waiting for changes", 1);
        // O teste não mudou: mudou o módulo que ele importa.
        d.write("soma.az", "fn add(a: int, b: int) -> int {\n    return a + b\n}\n");
        espera(&log, "waiting for changes", 2)
    });
    let _ = child.kill();
    let _ = child.wait();
    let visto = visto.expect("watch");
    let (antes, depois) = visto.split_once("waiting for changes").expect("duas corridas");
    assert!(antes.contains("1 failed") && depois.contains("1 passed"), "{visto}");
}
