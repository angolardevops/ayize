//! `ayize test` com tarefas `spawn`, nos dois backends do escalonador (AEP-0029).
//!
//! Regressões: (1) um `spawn` dentro de um teste fazia a `main` falhar fora do
//! escalonador, e o erro era descartado — o ficheiro dava "no tests found";
//! (2) os resultados de `test.it` numa tarefa `spawn` ficavam num `thread_local!` da
//! thread dela e não chegavam ao relatório (no backend `green` a tarefa pode até mudar
//! de thread a meio de um `describe`).

use std::path::PathBuf;
use std::process::{Command, Output};

fn scratch(name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ayize_test_runner_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir scratch");
    let p = dir.join(name);
    std::fs::write(&p, src).expect("write scratch .az");
    p
}

fn ayize_test(path: &PathBuf, backend: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("test")
        .arg(path)
        .env("AYIZE_SCHED", backend)
        .env_remove("AYIZE_LANG")
        .output()
        .expect("launch ayize")
}

/// O relatório sem os tempos. Só se tira o tempo, não a linha: numa máquina lenta, um teste de 1 ms ou
/// mais traz ` (N ms)` no fim, e deitar fora a linha fazia-o desaparecer da comparação.
fn sem_tempos(report: &str) -> String {
    let line = |l: &str| match (l.split_once(" test(s) in "), l.strip_suffix(" ms)").and_then(|l| l.rsplit_once(" ("))) {
        (Some((n, rest)), _) => format!("{n} test(s):{}", rest.split_once(':').map_or("", |r| r.1)),
        (_, Some((l, _))) => l.to_string(),
        _ => l.to_string(),
    };
    report.lines().map(line).collect::<Vec<_>>().join("\n")
}

#[test]
fn sem_tempos_tira_o_tempo_e_nao_a_linha() {
    let lento = "  ✓      a (12 ms)\n\n1 test(s) in 12 ms: 1 passed";
    assert_eq!(sem_tempos(lento), "  ✓      a\n\n1 test(s): 1 passed");
    assert_eq!(sem_tempos(lento), sem_tempos("  ✓      a\n\n1 test(s) in 0 ms: 1 passed"));
}

const SPAWN_DENTRO_DE_DESCRIBE: &str = r#"import test

fn worker(done: chan<int>) {
    test.describe("na tarefa", fn() {
        test.it("antes de ceder", fn() { test.expect(1).to_equal(1) })
        let c = chan(1)
        c <- 1
        let _v = <- c
        for _i in 0..5000 { let _x = 1 }
        test.it("depois de ceder", fn() { test.expect(2).to_equal(2) })
    })
    done <- 1
}

test.describe("topo", fn() {
    let done = chan(1)
    spawn worker(done)
    test.it("no topo", fn() { test.expect(3).to_equal(3) })
    let _d = <- done
    test.it("depois da tarefa", fn() { test.expect(4).to_equal(4) })
})
"#;

#[test]
fn resultados_das_tarefas_spawn_chegam_ao_relatorio_nos_dois_backends() {
    let p = scratch("spawn_test.az", SPAWN_DENTRO_DE_DESCRIBE);
    let mut outs = Vec::new();
    for backend in ["threads", "green"] {
        let out = ayize_test(&p, backend);
        // o relatório do `ayize test` sai em stderr
        let stdout = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "[{backend}] falhou: {stdout}");
        for name in ["no topo", "antes de ceder", "depois de ceder", "depois da tarefa"] {
            assert!(stdout.contains(name), "[{backend}] falta `{name}`:\n{stdout}");
        }
        assert!(stdout.contains("4 passed"), "[{backend}] esperava 4 testes:\n{stdout}");
        outs.push(sem_tempos(&stdout));
    }
    assert_eq!(outs[0], outs[1], "os dois backends deram relatórios diferentes");
}

#[test]
fn falhas_do_topo_e_das_tarefas_nao_somem() {
    let p = scratch(
        "falhas_test.az",
        r#"import test

fn rebenta() { let x = [1][5] }

test.it("corre antes", fn() { test.expect(1).to_equal(1) })
spawn rebenta()
test.it("falha numa tarefa", fn() { test.expect(1).to_equal(2) })
// cede o token (preempção por contagem) para a tarefa correr e falhar antes do fim
for _i in 0..5000 { let _x = 1 }
let _y = [1][9]
"#,
    );
    for backend in ["threads", "green"] {
        let out = ayize_test(&p, backend);
        let stdout = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "[{backend}] esperava falha:\n{stdout}");
        assert!(stdout.contains("corre antes"), "[{backend}]\n{stdout}");
        assert!(stdout.contains("top level"), "[{backend}] o erro do topo sumiu:\n{stdout}");
        assert!(stdout.contains("E0583"), "[{backend}] a tarefa que falhou sumiu:\n{stdout}");
    }
}

/// Um `?` que propaga um `Err` até ao topo do teste interrompe-o: é uma falha, não um `✓`.
#[test]
fn err_propagado_ate_ao_topo_faz_falhar_o_teste() {
    // (nome do ficheiro, fonte, o `Err` esperado): um por ficheiro, para que cada
    // caminho tenha de dar exit != 0 sozinho.
    let casos = [
        ("err_fn.az", r#"fn test_err() -> Result<(), string> { let _x = Err("no-fn")?  assert(true) return Ok() }"#, "no-fn"),
        ("err_it.az", "import test\ntest.it(\"t\", fn() { let _x = Err(\"no-it\")? })", "no-it"),
        ("err_e2e.az", "import e2e\ne2e.it(\"t\", fn() { let _x = Err(\"no-e2e\")? })", "no-e2e"),
        ("err_describe.az", "import test\ntest.describe(\"d\", fn() { let _x = Err(\"no-describe\")? })", "no-describe"),
        ("err_before.az", "import test\ntest.before_each(fn() { let _x = Err(\"no-before\")? })", "no-before"),
        ("err_after.az", "import test\ntest.after_each(fn() { let _x = Err(\"no-after\")? })", "no-after"),
        ("err_fuzz.az", "import fuzz\nfuzz.run(fuzz.int(0, 5), fn(_n) { let _x = Err(\"no-fuzz\")? }, runs: 3)", "no-fuzz"),
        ("err_topo.az", "import test\ntest.it(\"ok\", fn() { assert(true) })\nlet _x = Err(\"no-topo\")?", "no-topo"),
    ];
    for (file, src, err) in casos {
        let out = ayize_test(&scratch(file, src), "threads");
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "[{file}] esperava exit != 0:\n{text}");
        assert!(text.contains(&format!("uncaught Err({err})")), "[{file}] falta o Err:\n{text}");
        assert!(text.contains("1 failed"), "[{file}]\n{text}");
    }
}

/// Um `Err` guardado sem `?` é um valor como outro: o teste continua e passa.
#[test]
fn err_tratado_nao_faz_falhar_o_teste() {
    let p = scratch("err_tratado.az", r#"fn test_e() { let r = "abc".to_int()  assert(is_err(r), "abc") }"#);
    let out = ayize_test(&p, "threads");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn err_propagado_faz_falhar_o_bench() {
    let p = scratch("err_bench.az", r#"fn bench_err() -> Result<(), string> { let _x = Err("no-bench")? return Ok() }"#);
    let out = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("bench").arg(&p).output().expect("launch ayize");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "esperava exit != 0:\n{text}");
    assert!(text.contains("uncaught Err(no-bench)"), "{text}");
}

/// Um projecto numa pasta própria, apagada no fim.
struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Project {
    fn new(name: &str, manifest: &str, files: &[(&str, &str)]) -> Project {
        let dir = std::env::temp_dir().join(format!("ayize_test_proj_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Project(dir);
        p.write("Ayize.toml", &format!("[package]\nname = \"p\"\nversion = \"0.1.0\"\n{manifest}"));
        for (f, src) in files {
            p.write(f, src);
        }
        p
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// `(sucesso, stdout + stderr)`.
    fn run(&self, cwd: &str, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .args(args)
            .current_dir(self.0.join(cwd))
            .env("AYIZE_HOME", self.0.join(".home"))
            .env_remove("AYIZE_LANG")
            .output()
            .expect("launch ayize");
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.0)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn a_main_nunca_corre_nos_dois_backends() {
    let p = scratch("main_calada.az", "fn test_a() { assert(true) }\nfn main() { print(\"MAIN CORREU\") }\n");
    for backend in ["threads", "green"] {
        let out = ayize_test(&p, backend);
        assert!(out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("MAIN CORREU"), "[{backend}]");
    }
    // um script que não importa `test`: o topo é o programa, e também não corre.
    let p = scratch("script.az", "print(\"TOPO CORREU\")\nfn test_a() { assert(true) }\n");
    let out = ayize_test(&p, "threads");
    assert!(out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("TOPO CORREU"));
}

#[test]
fn suites_dentro_da_main_nao_desaparecem_em_silencio() {
    let src = "import test\nfn main() { test.it(\"perdido\", fn() { test.expect(1).to_equal(2) }) }\n";
    let out = ayize_test(&scratch("so_main.az", src), "threads");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && text.contains("`fn main()` is not run") && text.contains("registers no tests"), "{text}");
    let out = ayize_test(&scratch("main_e_test.az", &format!("{src}fn test_a() {{ assert(true) }}\n")), "threads");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("`fn main()` is not run") && text.contains("1 passed"), "{text}");
}

#[test]
fn sem_argumentos_descobre_src_e_tests() {
    let p = Project::new("descobre", "", &[
        ("src/main.az", "fn main() { print(\"MAIN CORREU\") }\nfn test_main() { assert(true) }\n"),
        ("src/util.az", "struct P { x: int }\nfn dobro(n: int) -> int { return P { x: n * 2 }.x }\nfn test_util() { assert(dobro(1) == 2) }\n"),
        ("src/sub/fundo.az", "fn test_fundo() { assert(true) }\n"),
        // o mesmo nome de tipo noutro ficheiro, com outros campos: cada ficheiro tem o seu ambiente.
        ("tests/u.az", "import util\nstruct P { y: string }\nfn test_import() { assert(util.dobro(2) == 4 && P { y: \"a\" }.y == \"a\") }\n"),
        ("tests/suite.az", "import test\nimport ajuda\ntest.describe(\"s\", fn() { test.it(\"i\", fn() { ajuda.igual(1, 1) }) })\n"),
        ("tests/ajuda.az", "import test\nfn igual(a: dyn, b: dyn) { test.expect(a).to_equal(b) }\n"),
        ("vendor/x/src/x.az", "fn test_vendor() { assert(false) }\n"),
        ("tests/.oculto/x.az", "fn test_oculto() { assert(false) }\n"),
    ]);
    let (ok, text) = p.run("", &["test"]);
    assert!(ok && text.contains("5 passed") && !text.contains("MAIN CORREU"), "{text}");
    for f in ["src/main.az", "src/sub/fundo.az", "src/util.az", "tests/suite.az", "tests/u.az"] {
        assert!(text.contains(f), "falta {f}:\n{text}");
    }
    assert_eq!(sem_tempos(&p.run("src/sub", &["test"]).1), sem_tempos(&text), "não depende da pasta onde se chama");
    let (ok, text) = p.run("", &["test", "tests"]);
    assert!(ok && text.contains("2 passed"), "{text}");
    // o import de `src/` também funciona no `run`.
    p.write("tests/prog.az", "import util\nfn main() { print(util.dobro(21)) }\n");
    assert!(p.run("", &["run", "tests/prog.az"]).1.contains("42"));
}

#[test]
fn uma_falha_ou_um_ficheiro_partido_fazem_falhar_e_os_outros_correm() {
    let p = Project::new("partido", "", &[
        ("src/main.az", "fn main() {}\nfn test_ok() { assert(true) }\n"),
        ("tests/a_mau.az", "fn f( {\n"),
        ("tests/b_falha.az", "fn test_b() { assert(false, \"visto\") }\n"),
    ]);
    let (ok, text) = p.run("", &["test"]);
    assert!(!ok && text.contains("visto") && text.contains("1 passed") && text.contains("1 file(s) not tested"), "{text}");
}

#[test]
fn zero_testes_e_erro_menos_com_allow_empty() {
    let p = Project::new("zero", "", &[("src/main.az", "fn main() {}\n")]);
    for alvo in [&[][..], &["src/main.az"], &["src"]] {
        let (ok, text) = p.run("", &[&["test"], alvo].concat());
        assert!(!ok && text.contains("no tests found") && text.contains("--allow-empty"), "{alvo:?}: {text}");
        let (ok, text) = p.run("", &[&["test", "--allow-empty"], alvo].concat());
        assert!(ok && text.contains("no tests found"), "{alvo:?}: {text}");
    }
}

/// O `test` e o `run` têm de usar a mesma versão de uma dependência, também depois de o manifesto
/// mudar: um teste verde contra outra versão não prova nada sobre o programa.
#[test]
fn test_e_run_usam_a_mesma_versao_das_dependencias() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("(sem git no PATH — teste saltado)");
        return;
    }
    let lib = Project::new("lockdep", "lib = \"src/lockdep.az\"\n", &[]);
    lib.git(&["init", "-q"]);
    for (v, tag) in [("1", "v1.0.0"), ("2", "v2.0.0")] {
        lib.write("src/lockdep.az", &format!("fn v() {{ return {v} }}\n"));
        lib.git(&["add", "."]);
        lib.git(&["commit", "-q", "-m", tag]);
        lib.git(&["tag", "--no-sign", tag]);
    }
    let main = "import lockdep\nfn main() { print(\"versao=\" + str(lockdep.v())) }\n\
        fn test_v() { print(\"versao=\" + str(lockdep.v())) }\n";
    let p = Project::new("locapp", "", &[("src/main.az", main)]);
    let versao = |cmd: &str| {
        let (ok, text) = p.run("", &[cmd]);
        assert!(ok, "{cmd}: {text}");
        text.lines().find_map(|l| l.strip_prefix("versao=").map(str::to_string)).expect("versão")
    };
    for tag in ["v1.0.0", "v2.0.0"] {
        p.write("Ayize.toml", &format!(
            "[package]\nname = \"locapp\"\nversion = \"0.1.0\"\n[dependencies]\nlockdep = {{ git = \"file://{}\", tag = \"{tag}\" }}\n",
            lib.0.display()
        ));
        // O `test` primeiro: tem de resolver sozinho a mudança do manifesto.
        for cmd in ["test", "run"] {
            assert_eq!(versao(cmd), tag[1..2], "`ayize {cmd}` com o manifesto em {tag}");
        }
    }
}

/// O `publish` aceita um pacote sem testes; o `ayize test` é que não.
#[test]
fn publish_aceita_um_pacote_sem_testes() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("(sem git no PATH — teste saltado)");
        return;
    }
    let p = Project::new("semtestes", "lib = \"src/p.az\"\n", &[(".gitignore", ".home/\n"), ("src/p.az", "fn f() -> int { return 1 }\n")]);
    p.git(&["init", "-q"]);
    p.git(&["config", "user.name", "t"]);
    p.git(&["config", "user.email", "t@example.invalid"]);
    p.git(&["config", "tag.gpgsign", "false"]);
    p.git(&["add", "."]);
    p.git(&["commit", "-q", "-m", "c"]);
    let (ok, text) = p.run("", &["publish"]);
    assert!(ok && text.contains("no tests found"), "{text}");
}

#[test]
fn resolve_as_dependencias_num_clone_limpo() {
    let p = Project::new("deps", "[dependencies]\nlib = { path = \"libs/lib\" }\n", &[
        ("src/main.az", "import lib\nfn main() {}\nfn test_lib() { assert(lib.v() == 1) }\n"),
        ("libs/lib/Ayize.toml", "[package]\nname = \"lib\"\nlib = \"src/lib.az\"\n"),
        ("libs/lib/src/lib.az", "fn v() -> int { return 1 }\n"),
    ]);
    let (ok, text) = p.run("", &["test"]);
    assert!(ok && text.contains("1 passed"), "{text}");
}

#[test]
fn publish_recusa_o_que_a_tag_nao_cumpriria() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("(sem git no PATH — teste saltado)");
        return;
    }
    let p = Project::new("publish", "lib = \"src/p.az\"\n", &[(".gitignore", ".home/\n"), ("src/p.az", "fn f( {\n")]);
    p.git(&["init", "-q"]);
    // o `ayize publish` cria a tag com a identidade de quem publica; a máquina da CI não tem nenhuma.
    p.git(&["config", "user.name", "t"]);
    p.git(&["config", "user.email", "t@example.invalid"]);
    p.git(&["config", "tag.gpgsign", "false"]);
    let commit = || {
        p.git(&["add", "."]);
        p.git(&["commit", "-q", "-m", "x"]);
    };
    commit();
    let recusa = |args: &[&str], needle: &str| {
        let (ok, text) = p.run("", args);
        assert!(!ok && text.contains(needle), "esperava `{needle}`:\n{text}");
        assert!(!p.0.join(".git/refs/tags/v0.1.0").exists(), "criou a tag");
    };
    recusa(&["publish"], "package has 1 error(s)");
    p.write("src/p.az", "fn f() -> int { return 1 }\n");
    p.write("tests/t.az", "import p\nfn test_f() { assert(p.f() == 2) }\n");
    commit();
    recusa(&["publish"], "tests failing");
    p.write("tests/t.az", "import p\nfn test_f() { assert(p.f() == 1) }\n");
    recusa(&["publish"], "uncommitted changes");
    commit();
    recusa(&["publish", "--tag", "v2.0.0"], "does not match the package version `0.1.0`");
    let (ok, text) = p.run("", &["publish"]);
    assert!(ok && text.contains("created annotated tag v0.1.0"), "{text}");
}
