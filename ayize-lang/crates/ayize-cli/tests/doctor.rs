//! `ayize doctor` e a procura das staticlibs do runtime na instalação (AEP-0034 F1).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn doctor(ayize_home: &Path) -> Output {
    Command::new(PathBuf::from(env!("CARGO_BIN_EXE_ayize")))
        .arg("doctor")
        .env("AYIZE_HOME", ayize_home)
        .output()
        .expect("run ayize doctor")
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize_doctor_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn doctor_mostra_a_versao_o_linker_e_o_git() {
    let home = scratch("basico");
    let o = doctor(&home);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.starts_with(&format!("✓ ayize {}", env!("CARGO_PKG_VERSION"))),
        "{out}"
    );
    assert!(out.contains("C linker"), "{out}");
    assert!(out.contains("git"), "{out}");
    // só um `✗` faz sair com erro; os avisos (`!`) não.
    assert_eq!(o.status.success(), !out.contains("\n✗ "), "{out}");
    if cfg!(not(feature = "jit")) {
        assert!(
            out.contains("! native backend: not in this binary"),
            "{out}"
        );
    }
}

/// A instalação (`$AYIZE_HOME/lib/<triple>/`) vem antes do `target/` do checkout, e uma staticlib
/// de outro build (sem o carimbo de ABI deste compilador) é saltada, não ligada.
#[cfg(feature = "jit")]
#[test]
fn a_staticlib_instalada_tem_prioridade_e_a_antiga_e_saltada() {
    let home = scratch("prioridade");
    let out = String::from_utf8_lossy(&doctor(&home).stdout).into_owned();
    let line = out
        .lines()
        .find(|l| l.starts_with("✓ runtime libayize_rt.a: "))
        .unwrap_or_else(|| panic!("the build's own staticlib must be found:\n{out}"));
    let from_target = PathBuf::from(line.trim_start_matches("✓ runtime libayize_rt.a: "));

    let triple = out
        .lines()
        .next()
        .and_then(|l| l.split('(').nth(1))
        .and_then(|l| l.split(')').next())
        .unwrap()
        .to_string();
    let lib = home.join("lib").join(&triple);
    std::fs::create_dir_all(&lib).unwrap();

    // 1. uma staticlib antiga (sem carimbo) na instalação: saltada, cai na do build.
    std::fs::write(lib.join("libayize_rt.a"), b"!<arch>\nnot this build\n").unwrap();
    let out = String::from_utf8_lossy(&doctor(&home).stdout).into_owned();
    assert!(
        out.contains(&format!(
            "✓ runtime libayize_rt.a: {}",
            from_target.display()
        )),
        "{out}"
    );

    // 2. a do mesmo build copiada para a instalação: passa a ser essa a escolhida.
    std::fs::copy(&from_target, lib.join("libayize_rt.a")).unwrap();
    let out = String::from_utf8_lossy(&doctor(&home).stdout).into_owned();
    assert!(
        out.contains(&format!(
            "✓ runtime libayize_rt.a: {}",
            lib.join("libayize_rt.a").display()
        )),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&home);
}
