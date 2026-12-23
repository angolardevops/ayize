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

const SPAWN_DENTRO_DE_DESCRIBE: &str = r#"import test

fn worker(done) {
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

fn main() {
    test.describe("main", fn() {
        let done = chan(1)
        spawn worker(done)
        test.it("em main", fn() { test.expect(3).to_equal(3) })
        let _d = <- done
        test.it("depois da tarefa", fn() { test.expect(4).to_equal(4) })
    })
}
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
        for name in ["em main", "antes de ceder", "depois de ceder", "depois da tarefa"] {
            assert!(stdout.contains(name), "[{backend}] falta `{name}`:\n{stdout}");
        }
        assert!(stdout.contains("4 passed"), "[{backend}] esperava 4 testes:\n{stdout}");
        outs.push(stdout.lines().filter(|l| !l.contains(" ms")).collect::<Vec<_>>().join("\n"));
    }
    assert_eq!(outs[0], outs[1], "os dois backends deram relatórios diferentes");
}

#[test]
fn falhas_da_main_e_das_tarefas_nao_somem() {
    let p = scratch(
        "falhas_test.az",
        r#"import test

fn rebenta() { let x = [1][5] }

fn main() {
    test.it("corre antes", fn() { test.expect(1).to_equal(1) })
    spawn rebenta()
    test.it("falha numa tarefa", fn() { test.expect(1).to_equal(2) })
    // cede o token (preempção por contagem) para a tarefa correr e falhar antes do fim
    for _i in 0..5000 { let _x = 1 }
    let _y = [1][9]
}
"#,
    );
    for backend in ["threads", "green"] {
        let out = ayize_test(&p, backend);
        let stdout = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "[{backend}] esperava falha:\n{stdout}");
        assert!(stdout.contains("corre antes"), "[{backend}]\n{stdout}");
        assert!(stdout.contains("main()"), "[{backend}] o erro da main sumiu:\n{stdout}");
        assert!(stdout.contains("E0583"), "[{backend}] a tarefa que falhou sumiu:\n{stdout}");
    }
}

/// Um `?` que propaga um `Err` até ao topo do teste interrompe-o: é uma falha, não um `✓`.
#[test]
fn err_propagado_ate_ao_topo_faz_falhar_o_teste() {
    // (nome do ficheiro, fonte, o `Err` esperado): um por ficheiro, para que cada
    // caminho tenha de dar exit != 0 sozinho.
    let casos = [
        ("err_fn.az", r#"fn test_err() { let _x = Err("no-fn")?  assert(true) }"#, "no-fn"),
        ("err_it.az", "import test\nfn main() { test.it(\"t\", fn() { let _x = Err(\"no-it\")? }) }", "no-it"),
        ("err_e2e.az", "import e2e\nfn main() { e2e.it(\"t\", fn() { let _x = Err(\"no-e2e\")? }) }", "no-e2e"),
        ("err_describe.az", "import test\nfn main() { test.describe(\"d\", fn() { let _x = Err(\"no-describe\")? }) }", "no-describe"),
        ("err_before.az", "import test\nfn main() { test.before_each(fn() { let _x = Err(\"no-before\")? }) }", "no-before"),
        ("err_after.az", "import test\nfn main() { test.after_each(fn() { let _x = Err(\"no-after\")? }) }", "no-after"),
        ("err_fuzz.az", "import fuzz\nfn main() { fuzz.run(fuzz.int(0, 5), fn(_n) { let _x = Err(\"no-fuzz\")? }, runs: 3) }", "no-fuzz"),
        ("err_main.az", r#"fn test_ok() { assert(true) } fn main() { let _x = Err("na-main")? }"#, "na-main"),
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
    let p = scratch("err_bench.az", r#"fn bench_err() { let _x = Err("no-bench")? }"#);
    let out = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("bench").arg(&p).output().expect("launch ayize");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "esperava exit != 0:\n{text}");
    assert!(text.contains("uncaught Err(no-bench)"), "{text}");
}
