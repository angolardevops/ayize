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
        ("it", "import test\nfn main() {\n    test.it(\"a\", fn() {\n        test.expect(1)\n    })\n}\n", "line 4"),
        ("not", "import test\nfn test_a() {\n    test.expect(1).not()\n}\n", "line 3"),
        ("describe", "import test\nfn main() {\n    test.describe(\"d\", fn() {\n        test.expect(1)\n    })\n}\n", "line 4"),
        ("e2e", "import test\nimport e2e\nfn main() {\n    e2e.it(\"a\", fn() {\n        test.expect(1)\n    })\n}\n", "line 5"),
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
        "import test\nfn compara(e) { e.not().to_equal(2) }\nfn test_a() {\n    let e = test.expect(1)\n    \
         for _i in 0..5000 { test.expect(1).to_equal(1) }\n    e.to_equal(1)\n    e.to_be_truthy()\n    \
         compara(test.expect(1))\n}\n",
        "1 passed",
    );
}
