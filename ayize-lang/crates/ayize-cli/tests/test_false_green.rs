//! Falsos verdes do `ayize test`: programas que têm de reprovar, e que antes davam saída 0.
//!
//! Cada caso corre nos dois backends do escalonador (AEP-0029). Os pares que têm de continuar a
//! passar estão ao lado, para a recusa não apanhar programas certos.

use std::path::PathBuf;
use std::process::{Command, Output};

fn scratch(name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ayize_false_green_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir scratch");
    let p = dir.join(name);
    std::fs::write(&p, src).expect("write scratch .az");
    p
}

fn ayize(args: &[&str], file: &PathBuf, backend: &str) -> (Output, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(args)
        .arg(file)
        .env("AYIZE_SCHED", backend)
        .env_remove("AYIZE_LANG")
        .output()
        .expect("launch ayize");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out, text)
}

/// Corre `ayize test` nos dois backends: tem de reprovar e dizer `wants`.
fn reprova(name: &str, src: &str, wants: &[&str]) {
    let p = scratch(name, src);
    for backend in ["threads", "green"] {
        let (out, text) = ayize(&["test"], &p, backend);
        assert_eq!(out.status.code(), Some(1), "[{name}, {backend}] tinha de reprovar:\n{text}");
        for w in wants {
            assert!(text.contains(w), "[{name}, {backend}] falta `{w}`:\n{text}");
        }
    }
}

fn passa(name: &str, src: &str, wants: &str) {
    let p = scratch(name, src);
    for backend in ["threads", "green"] {
        let (out, text) = ayize(&["test"], &p, backend);
        assert!(out.status.success() && text.contains(wants), "[{name}, {backend}] tinha de passar:\n{text}");
    }
}

// ── anotações ──

#[test]
fn anotacao_numa_funcao_e_erro() {
    let ok = "fn test_ok() { assert(true, \"x\") }\n";
    for ann in ["test", "ignore", "naoexiste"] {
        let src = format!("{ok}@{ann}\nfn soma() {{ assert(false, \"nunca corre\") }}\n");
        reprova(&format!("ann_{ann}.az"), &src, &["E0618", &format!("`@{ann}`"), "line 2"]);
    }
}

#[test]
fn anotacao_desconhecida_ou_no_sitio_errado_e_erro() {
    let ok = "fn test_ok() { assert(true, \"x\") }\n";
    for (i, decl) in [
        "@modell\nstruct S { a }",
        "@model\nenum E { A }",
        "@model\ntype T { a }",
        "@model\ncontract C { fn f(self) }",
        "@model\nimpl S { fn f(self) { return 1 } }",
        "@model\nimport math",
        "@model\nlet x = 1",
        "@3\nstruct S { a }",
        "@model",
    ]
    .iter()
    .enumerate()
    {
        reprova(&format!("ann_decl_{i}.az"), &format!("{ok}{decl}\n"), &["E0618"]);
    }
}

#[test]
fn anotacoes_documentadas_continuam_a_passar() {
    passa(
        "ann_ok.az",
        "@model\n@distributed\nstruct S { a }\n@checkpoint\nmodel M { n: 1 }\nfn test_ok() { assert(M.n == 1, \"n\") }\n",
        "1 passed",
    );
}

/// O `fmt` apagava a anotação de uma `fn`. Agora recusa o ficheiro e deixa-o como estava.
#[test]
fn o_fmt_nao_apaga_anotacoes() {
    let src = "@ignore\nfn   test_a() { assert(false, \"x\") }\n";
    let p = scratch("ann_fmt.az", src);
    let (out, text) = ayize(&["fmt"], &p, "threads");
    assert!(!out.status.success() && text.contains("E0618"), "{text}");
    assert_eq!(std::fs::read_to_string(&p).expect("read"), src);
}

// ── nomes repetidos ──

#[test]
fn dois_testes_com_o_mesmo_nome_e_erro() {
    reprova(
        "dup.az",
        "fn test_dup() { assert(false, \"a primeira nunca corria\") }\nfn test_dup() { assert(true, \"x\") }\n",
        &["E0619", "`test_dup`", "line 2"],
    );
}

// ── expect sem comparação ──

#[test]
fn expect_sem_comparacao_reprova() {
    let casos = [
        ("fn", "import test\nfn test_a() {\n    test.expect(1)\n}\n", "line 3"),
        ("it", "import test\ntest.it(\"a\", fn() {\n    test.expect(1)\n})\n", "line 3"),
        ("not", "import test\nfn test_a() {\n    test.expect(1).not()\n}\n", "line 3"),
        ("describe", "import test\ntest.describe(\"d\", fn() {\n    test.expect(1)\n})\n", "line 3"),
        ("e2e", "import test\nimport e2e\ne2e.it(\"a\", fn() {\n    test.expect(1)\n})\n", "line 4"),
        // a segunda não compara, embora a primeira compare
        ("segunda", "import test\nfn test_a() {\n    test.expect(1).to_equal(1)\n    test.expect(2)\n}\n", "line 4"),
        // guardada e nunca usada
        ("guardada", "import test\nfn test_a() {\n    let _e = test.expect(1)\n}\n", "line 3"),
    ];
    for (name, src, line) in casos {
        reprova(&format!("expect_{name}.az"), src, &["E0550", "`test.expect`", "without a comparison", line]);
    }
}

/// Só reprova o teste que se esqueceu da comparação, e não o seguinte.
#[test]
fn expect_sem_comparacao_nao_contamina_o_teste_seguinte() {
    reprova(
        "expect_isolado.az",
        "import test\nfn test_a() { test.expect(1) }\nfn test_b() { test.expect(1).to_equal(1) }\n",
        &["1 passed", "1 failed"],
    );
}

/// O erro do próprio teste é a causa: não se troca por este.
#[test]
fn a_falha_do_teste_ganha_ao_expect_por_comparar() {
    reprova(
        "expect_causa.az",
        "import test\nfn test_a() {\n    test.expect(1)\n    assert(false, \"a causa\")\n}\n",
        &["a causa"],
    );
}

#[test]
fn expect_guardado_e_comparado_depois_passa() {
    passa(
        "expect_ok.az",
        "import test\nfn compara(e: dyn) { e.not().to_equal(2) }\nfn test_a() {\n    let e = test.expect(1)\n    \
         for _i in 0..5000 { test.expect(1).to_equal(1) }\n    e.to_equal(1)\n    e.to_be_truthy()\n    \
         compara(test.expect(1))\n}\n",
        "1 passed",
    );
}

// ── processo por ficheiro ──

#[test]
fn sair_do_processo_reprova_o_teste_e_os_outros_correm() {
    let src = "import os\n\
        fn test_a_falha() { assert(1 == 2, \"falha real\") }\n\
        fn test_b_sai() { os.exit(0) }\n\
        fn test_c_corre() { assert(false, \"a seguir ao exit\") }\n\
        fn test_d_passa() { assert(true, \"x\") }\n";
    reprova(
        "exit.az",
        src,
        &["falha real", "FAIL test_b_sai", "E0620", "os.exit(0)", "a seguir ao exit", "4 test(s)", "1 passed, 3 failed"],
    );
}

#[test]
fn sair_num_it_reprova_so_esse_e_o_resto_da_suite_corre_uma_vez() {
    let src = "import os\nimport test\n\
        test.describe(\"s\", fn() {\n\
            test.it(\"antes\", fn() { print(\"corri-antes\") })\n\
            test.it(\"sai\", fn() { os.exit(0) })\n\
            test.it(\"depois\", fn() { print(\"corri-depois\") })\n\
        })\n";
    let p = scratch("exit_it.az", src);
    for backend in ["threads", "green"] {
        let (out, text) = ayize(&["test"], &p, backend);
        assert_eq!(out.status.code(), Some(1), "{text}");
        assert!(text.contains("FAIL s › sai") && text.contains("3 test(s)") && text.contains("2 passed, 1 failed"), "{text}");
        for uma in ["corri-antes", "corri-depois"] {
            assert_eq!(text.matches(uma).count(), 1, "{uma}: {text}");
        }
    }
}

#[test]
fn sair_no_topo_do_ficheiro_ou_numa_tarefa_reprova() {
    reprova("exit_top.az", "import os\nimport test\ntest.it(\"a\", fn() { assert(true, \"x\") })\nos.exit(0)\n", &["FAIL top level", "E0620"]);
    let task = "import os\nfn sai() { os.exit(0) }\nfn test_x() { spawn sai() }\nfn test_y() { assert(true, \"x\") }\n";
    reprova("exit_task.az", task, &["FAIL test_x", "E0620", "1 passed, 1 failed"]);
}

#[cfg(unix)]
#[test]
fn processo_que_morre_reprova_o_teste_que_corria() {
    // Um sinal termina o processo sem passar pelo `os.exit`, como uma biblioteca nativa que rebenta.
    // O `sleep` mantém o `os.exec` à espera: o SIGKILL não é imediato, e sem ele o teste podia acabar antes.
    let src = "import os\n\
        fn test_antes() { assert(false, \"antes\") }\n\
        fn test_morre() { let _r = os.exec(\"sh\", [\"-c\", \"kill -9 $PPID; sleep 5\"]) }\n\
        fn test_ok() { assert(true, \"x\") }\n";
    reprova("morre.az", src, &["FAIL test_antes", "FAIL test_morre", "E0620", "signal 9", "1 passed, 2 failed"]);
}

// ── tarefas ──

#[test]
fn tarefa_que_falha_reprova_o_teste_que_a_criou() {
    let src = "fn parte() { assert(false, \"na tarefa\") }\n\
        fn devolve() { return Err(\"devolvido\") }\n\
        fn test_a() { spawn parte() }\n\
        fn test_b() { spawn devolve() }\n\
        fn test_c() { let t = spawn parte() }\n\
        fn test_ok() { assert(true, \"x\") }\n";
    let wants = ["FAIL test_a", "FAIL test_b", "FAIL test_c", "E0583", "`parte`", "na tarefa", "devolvido", "1 passed, 3 failed"];
    reprova("task_fail.az", src, &wants);
}

#[test]
fn tarefa_presa_ou_que_nao_acaba_reprova_e_nao_estraga_os_seguintes() {
    let presa = "fn espera(c: chan<int>) { let x = <-c }\n\
        fn test_presa() { let c = chan()  spawn espera(c) }\n\
        fn test_ok() { let c = chan(1)  c <- 1  assert(<-c == 1, \"x\") }\n";
    reprova("task_blocked.az", presa, &["FAIL test_presa", "E0621", "`espera`", "1 passed, 1 failed"]);
    let laco = "fn roda() { while true {} }\nfn test_laco() { spawn roda() }\nfn test_ok() { assert(true, \"x\") }\n";
    reprova("task_loop.az", laco, &["FAIL test_laco", "E0621", "`roda`", "1 passed, 1 failed"]);
}

#[test]
fn tarefas_que_acabam_ou_cujo_erro_foi_lido_passam() {
    let src = "import time\n\
        fn dorme() { time.sleep(0.05)  print(\"acabei\") }\n\
        fn neto() { spawn dorme() }\n\
        fn falha() -> Result<int, string> { return Err(\"esperado\") }\n\
        fn test_dorme() { spawn dorme() }\n\
        fn test_neto() { spawn neto() }\n\
        fn test_lido() { let t = spawn falha()  assert(is_err(t.wait()), \"x\") }\n";
    passa("task_ok.az", src, "3 passed");
}

#[test]
fn um_deadlock_reprova_so_o_seu_teste() {
    let src = "fn test_preso() { let c = chan()  let x = <-c }\n\
        fn soma(c: chan<int>) { c <- 2 }\n\
        fn test_ok() { let c = chan()  spawn soma(c)  assert(<-c == 2, \"x\") }\n";
    reprova("deadlock.az", src, &["FAIL test_preso", "E0576", "2 test(s)", "1 passed, 1 failed"]);
}

#[test]
fn expect_sem_comparacao_numa_tarefa_ou_no_topo_reprova() {
    let task = "import test\nfn v() { test.expect(1) }\nfn test_x() { spawn v() }\n";
    reprova("expect_task.az", task, &["FAIL test_x", "without a comparison"]);
    let top = "import test\ntest.it(\"a\", fn() { test.expect(1).to_equal(1) })\ntest.expect(2)\n";
    reprova("expect_top.az", top, &["FAIL top level", "without a comparison"]);
}

/// Com várias tarefas ao mesmo tempo, o resultado é o mesmo.
#[test]
fn as_tarefas_sao_do_seu_teste_tambem_com_procs() {
    let src = "import test\nimport time\n\
        fn espera(c: chan<int>) { let x = <-c }\n\
        fn parte() { time.sleep(0.01)  assert(false, \"na tarefa\") }\n\
        fn dentro(n: int) { test.it(\"filho\" + str(n), fn() { let c = chan()  spawn espera(c) }) }\n\
        fn test_mae() { for i in 0..3 { spawn dentro(i) } }\n\
        fn test_falha() { for _i in 0..8 { spawn parte() } }\n\
        fn test_ok() { let c = chan()  spawn espera(c)  c <- 1 }\n";
    let p = scratch("procs.az", src);
    for backend in ["threads", "green"] {
        for procs in ["1", "4"] {
            let (out, text) = ayize(&["test", "--procs", procs], &p, backend);
            assert_eq!(out.status.code(), Some(1), "{text}");
            for w in ["FAIL filho0", "FAIL filho1", "FAIL filho2", "FAIL test_falha", "6 test(s)", "2 passed, 4 failed"] {
                assert!(text.contains(w), "[{backend}, {procs}] falta `{w}`:\n{text}");
            }
            assert_eq!(text.matches("E0583").count(), 8, "{text}");
            assert_eq!(text.matches("E0621").count(), 3, "{text}");
        }
    }
}

// ── zero testes ──

#[test]
fn zero_testes_e_erro_menos_com_allow_empty() {
    let vazio = "fn soma(a: int, b: int) -> int { return a + b }\n";
    reprova("vazio.az", vazio, &["no tests found"]);
    let p = scratch("vazio.az", vazio);
    let (out, text) = ayize(&["test", "--allow-empty"], &p, "threads");
    assert!(out.status.success() && text.contains("no tests found"), "{text}");
    // Uma suite que não regista nada é um engano, com ou sem a opção.
    let p = scratch("suite_vazia.az", "import test\nprint(\"nada\")\n");
    let (out, text) = ayize(&["test", "--allow-empty"], &p, "threads");
    assert_eq!(out.status.code(), Some(1), "{text}");
}
