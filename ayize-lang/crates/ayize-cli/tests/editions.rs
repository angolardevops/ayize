//! Editions (AEP-0038 F1) de ponta a ponta: `--edition`, o campo do `Ayize.toml` e as omissões.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn ayize(dir: &Path, args: &[&str]) -> Output {
    Command::new(PathBuf::from(env!("CARGO_BIN_EXE_ayize")))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("ayize")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize-editions-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("src")).unwrap();
    d
}

const MAIN: &str = "fn main() {\n    print(\"ok\")\n}\n";

#[test]
fn ficheiro_solto_com_e_sem_edition() {
    let d = tmp("solto");
    std::fs::write(d.join("x.az"), MAIN).unwrap();
    let o = ayize(&d, &["run", "x.az"]);
    assert!(o.status.success() && text(&o).contains("ok"), "{}", text(&o));
    let o = ayize(&d, &["run", "--edition", "2026", "x.az"]);
    assert!(o.status.success(), "{}", text(&o));
    // a flag é global: vale antes do subcomando e noutros comandos.
    assert!(ayize(&d, &["--edition", "2026", "check", "x.az"]).status.success());
    let o = ayize(&d, &["run", "--edition", "2099", "x.az"]);
    assert!(!o.status.success(), "uma edição desconhecida é erro:\n{}", text(&o));
    assert!(text(&o).contains("unknown edition `2099` (supported: 2026)"), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn edition_do_projecto() {
    let d = tmp("proj");
    std::fs::write(d.join("src/main.az"), MAIN).unwrap();
    let manifest = |ed: &str| format!("[package]\nname = \"p\"\nversion = \"0.1.0\"\n{ed}entry = \"src/main.az\"\n");
    // sem campo: a mais antiga; com campo válido: essa.
    std::fs::write(d.join("Ayize.toml"), manifest("")).unwrap();
    assert!(ayize(&d, &["run"]).status.success());
    std::fs::write(d.join("Ayize.toml"), manifest("edition = \"2026\"\n")).unwrap();
    assert!(ayize(&d, &["run"]).status.success());
    // desconhecida: erro em qualquer comando dentro do projecto, mesmo com um ficheiro explícito.
    std::fs::write(d.join("Ayize.toml"), manifest("edition = \"2030\"\n")).unwrap();
    for args in [&["run"][..], &["run", "src/main.az"], &["check", "src/main.az"]] {
        let o = ayize(&d, args);
        assert!(!o.status.success(), "{args:?}:\n{}", text(&o));
        assert!(text(&o).contains("unknown edition `2030`"), "{args:?}: {}", text(&o));
    }
    // a flag ganha ao manifesto.
    assert!(ayize(&d, &["run", "--edition", "2026", "src/main.az"]).status.success());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn ayize_new_escreve_a_mais_recente() {
    let d = tmp("new");
    let o = ayize(&d, &["new", "app"]);
    assert!(o.status.success(), "{}", text(&o));
    let m = std::fs::read_to_string(d.join("app/Ayize.toml")).unwrap();
    assert!(m.contains("edition = \"2026\""), "{m}");
    let _ = std::fs::remove_dir_all(&d);
}
