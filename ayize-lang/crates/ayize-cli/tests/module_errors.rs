//! Erros ao carregar módulos `.az` importados (AEP-0061 §4): um erro de sintaxe num módulo
//! aparece com o ficheiro e a linha DELE, em todos os comandos, e nunca como E0500 (que quer
//! dizer bug do interpretador).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Uma pasta nova com os ficheiros dados.
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ayize_module_errors_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (f, src) in files {
        std::fs::write(dir.join(f), src).unwrap();
    }
    dir
}

fn ayize(dir: &Path, args: &[&str]) -> (String, Output) {
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(args)
        .current_dir(dir)
        .env_remove("AYIZE_LANG")
        .output()
        .unwrap();
    (format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)), out)
}

const BROKEN: &str = "// um comentário\nfn f( { return 1 }\n";

#[test]
fn erro_de_sintaxe_num_modulo_diz_o_ficheiro_e_quem_o_importou() {
    // O `ayize test` só carrega um ficheiro que tenha testes.
    let main = "\nimport partido\nfn main() { print(partido.f()) }\nfn test_f() { assert(partido.f() == 1, \"f\") }\n";
    let dir = project("directo", &[("partido.az", BROKEN), ("main.az", main)]);
    for cmd in ["run", "check", "lint", "test"] {
        let (text, out) = ayize(&dir, &[cmd, "main.az"]);
        assert!(!out.status.success(), "{cmd}: devia falhar\n{text}");
        let want = "  File \"partido.az\", line 2\n    fn f( { return 1 }\n            ^^^^^^\nSyntaxError: expected `an identifier` here\n  imported from \"main.az\", line 2";
        assert!(text.contains(want), "{cmd}:\n{text}");
        assert!(!text.contains("E0500") && !text.contains("<source>"), "{cmd}:\n{text}");
    }
}

#[test]
fn erro_num_modulo_importado_por_outro() {
    let dir = project(
        "indirecto",
        &[
            ("partido.az", "fn f() { return 1 § 2 }\n"),
            ("meio.az", "import partido\nfn g() { return partido.f() }\n"),
            ("main.az", "import meio\nfn main() { print(meio.g()) }\n"),
        ],
    );
    for cmd in ["run", "check"] {
        let (text, out) = ayize(&dir, &[cmd, "main.az"]);
        assert!(!out.status.success(), "{cmd}: devia falhar\n{text}");
        assert!(text.contains("File \"partido.az\", line 1") && text.contains("LexError"), "{cmd}:\n{text}");
        assert!(text.contains("imported from \"meio.az\", line 1"), "{cmd}:\n{text}");
        assert!(!text.contains("E0500"), "{cmd}:\n{text}");
    }
}

/// O `check`, o `lint` e o `run` dão o mesmo código, também a quem só importa um módulo do ciclo.
#[test]
fn ciclo_de_imports_e_e0427_no_check_no_lint_e_no_run() {
    let dir = project(
        "ciclo",
        &[
            ("a.az", "import b\nfn f() { return b.g() }\n"),
            ("b.az", "import a\nfn g() { return a.f() }\n"),
            ("main.az", "import a\nimport b\nfn main() { print(a.f(), b.g()) }\n"),
        ],
    );
    let main = "[E0427] error: circular import of module `a`: a.az -> b.az -> a.az";
    for (file, want) in [
        ("main.az", main),
        ("a.az", main),
        ("b.az", "[E0427] error: circular import of module `b`: b.az -> a.az -> b.az"),
    ] {
        let (text, out) = ayize(&dir, &["check", file]);
        assert_eq!(out.status.code(), Some(1), "{file}: {text}");
        assert!(text.contains(&format!("File \"{file}\", line 1")) && text.contains(want), "{file}: {text}");
        // Um ciclo é um erro, mesmo que dois `import` lá cheguem.
        assert_eq!(text.matches("E0427").count(), 1, "{file}: {text}");
        let (text, out) = ayize(&dir, &["lint", file]);
        assert_eq!(out.status.code(), Some(1), "{file}: {text}");
        assert!(text.contains(&format!("{file}:1: {want}")), "{file}: {text}");
    }
    let (text, out) = ayize(&dir, &["run", "main.az"]);
    assert!(!out.status.success());
    assert!(text.contains("[E0427] circular import of module `a`: a.az -> b.az -> a.az"), "{text}");
    assert!(!text.contains("E0500"), "{text}");
}

/// Dois ciclos são dois erros, cada um no seu `import`; o mesmo módulo por dois caminhos não é nenhum.
#[test]
fn cada_ciclo_aponta_o_seu_import_e_um_diamante_passa() {
    let dir = project(
        "varios",
        &[
            ("main.az", "import a\nimport b\nfn main() { print(a.f(), b.f()) }\n"),
            ("a.az", "import fim\nfn f() { return fim.f() }\n"),
            ("b.az", "import fim\nfn f() { return fim.f() }\n"),
            ("fim.az", "fn f() { return 1 }\n"),
        ],
    );
    let (text, out) = ayize(&dir, &["check", "main.az"]);
    assert!(out.status.success(), "{text}");

    std::fs::write(dir.join("a.az"), "import main\nfn f() { return main.main() }\n").unwrap();
    std::fs::write(dir.join("b.az"), "import main\nfn f() { return main.main() }\n").unwrap();
    let (text, _) = ayize(&dir, &["lint", "main.az"]);
    assert!(text.contains("main.az:1: [E0427] error: circular import of module `main`: main.az -> a.az -> main.az"), "{text}");
    assert!(text.contains("main.az:2: [E0427] error: circular import of module `main`: main.az -> b.az -> main.az"), "{text}");
}

#[test]
fn modulo_inexistente_e_e0426_e_nao_um_bug_do_interpretador() {
    let dir = project("falta", &[("main.az", "import naoexiste\nfn main() { print(naoexiste.f()) }\n")]);
    let (text, out) = ayize(&dir, &["run", "main.az"]);
    assert!(!out.status.success());
    assert!(text.contains("[E0426] module `naoexiste`: not found") && !text.contains("E0500"), "{text}");
    // A dica das variáveis (`let`) não serve para um módulo.
    assert!(!text.contains("hint:"), "{text}");
}
