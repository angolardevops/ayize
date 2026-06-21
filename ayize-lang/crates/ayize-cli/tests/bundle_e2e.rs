//! Teste end-to-end do `ayize build`: cria um projecto, constrói um executável
//! self-contained, REMOVE a árvore de fontes e confirma que o binário corre na
//! mesma — prova de auto-contenção (deno-compile style).

use std::path::PathBuf;
use std::process::Command;

/// O binário `ayize` compilado por este crate (injectado pelo Cargo nos testes).
fn ayize_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ayize"))
}

#[test]
fn build_produz_binario_self_contained() {
    let ayize = ayize_bin();
    // diretório de trabalho isolado.
    let work = std::env::temp_dir().join(format!("ayize-build-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();

    let proj = work.join("hello");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(
        proj.join("Ayize.toml"),
        "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n",
    )
    .unwrap();
    std::fs::write(proj.join("src").join("main.az"), "fn main() { print(\"bundled-ok\") }\n").unwrap();

    // ayize build
    let out = Command::new(&ayize)
        .arg("build")
        .current_dir(&proj)
        .output()
        .expect("run ayize build");
    assert!(out.status.success(), "build failed: {}", String::from_utf8_lossy(&out.stderr));

    // copia o binário para fora e APAGA a árvore de fontes.
    let bin = work.join("hello-bin");
    std::fs::copy(proj.join("build").join("hello"), &bin).unwrap();
    std::fs::remove_dir_all(&proj).unwrap();

    // corre o binário standalone — sem fontes presentes.
    let run = Command::new(&bin).output().expect("run standalone binary");
    assert!(run.status.success(), "standalone run failed: {}", String::from_utf8_lossy(&run.stderr));
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("bundled-ok"), "unexpected output: {stdout}");

    let _ = std::fs::remove_dir_all(&work);
}
