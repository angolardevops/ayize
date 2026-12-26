//! Smoke-test dos exemplos de `examples/stdlib/`: cada exemplo que se DECLARA
//! executável (o cabeçalho contém `CORRE: ayize run <ficheiro>`) tem de correr até
//! ao fim com código de saída 0. É o guarda executável do invariante de doc honesta
//! (#5): se um exemplo promete correr, ele corre — sem E0xxx, sem pânico.
//!
//! Não compara o `stdout` (ao contrário da suite de conformância): muitos exemplos
//! treinam modelos e o output numérico não é reproduzível byte-a-byte. O contrato
//! aqui é mais fraco de propósito — "não parte" — mas é exactamente o que apanha a
//! classe de regressão em que um exemplo de superfície fica silenciosamente partido
//! (ex.: E0560 quando um `impl Contract for T` deixa de casar a aridade).
//!
//! Os sketches marcados `NOTA: design da superfície` NÃO declaram `CORRE:` e ficam
//! de fora — não prometem correr, logo não são verificados. Um exemplo novo entra
//! neste teste ao adicionar `CORRE: ayize run <ficheiro>` ao seu cabeçalho.

use std::path::PathBuf;
use std::process::Command;

/// A marca que um exemplo usa para prometer, no seu próprio cabeçalho, que corre.
const RUNNABLE_MARKER: &str = "CORRE: ayize run";

#[test]
fn stdlib_examples_run_clean() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/stdlib");
    let bin = env!("CARGO_BIN_EXE_ayize");

    // cwd isolado: alguns exemplos gravam ficheiros (checkpoints, safetensors, PNGs)
    // relativos ao cwd — mantemo-los fora da árvore do repositório.
    let work = std::env::temp_dir().join(format!("ayize_examples_smoke_{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap_or_else(|e| panic!("mkdir {}: {e}", work.display()));

    let mut cases: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("examples dir {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "az"))
        .filter(|p| {
            std::fs::read_to_string(p)
                .map(|src| src.contains(RUNNABLE_MARKER))
                .unwrap_or(false)
        })
        .collect();
    cases.sort();
    assert!(
        !cases.is_empty(),
        "no `{RUNNABLE_MARKER}` examples in {}",
        dir.display()
    );

    let mut failures = Vec::new();
    for az in &cases {
        let out = Command::new(bin)
            .arg("run")
            .arg(az)
            .current_dir(&work)
            .output()
            .unwrap_or_else(|e| panic!("failed to launch {}: {e}", az.display()));
        if !out.status.success() {
            failures.push(format!(
                "{}: exited with {}\n{}",
                az.file_name().unwrap().to_string_lossy(),
                out.status,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }

    let _ = std::fs::remove_dir_all(&work);
    assert!(
        failures.is_empty(),
        "{} runnable example(s) failed:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// Os programas de `examples/funcional/` (AEP-0058): escrevem o que está no `.out`, toda a lógica está em
/// funções `@pure`, e nenhum usa uma variável mutável, um ciclo ou um método que altera.
#[test]
fn exemplos_funcionais() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/funcional");
    let work = std::env::temp_dir().join(format!("ayize_examples_funcional_{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("mkdir");
    for name in ["expressoes", "vendas", "sentimento"] {
        let az = dir.join(format!("{name}.az"));
        let src = std::fs::read_to_string(&az).expect("ler o exemplo");
        let code: Vec<&str> = src.lines().map(str::trim).filter(|l| !l.starts_with("//")).collect();
        for banned in ["let mut ", "while ", "loop ", ".push(", ".extend(", ".insert("] {
            assert!(!code.iter().any(|l| l.contains(banned)), "{name}: `{banned}`");
        }
        assert!(!code.iter().any(|l| l.starts_with("for ")), "{name}: `for`");
        let marks = code.iter().filter(|l| **l == "@pure").count();
        let fns = code.iter().filter(|l| l.starts_with("fn ")).count();
        assert!(marks > 0 && marks == fns - 1, "{name}: só o `main` pode não ser `@pure` ({marks} de {fns})");
        let out = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").arg(&az).current_dir(&work).output().expect("ayize");
        let want = std::fs::read_to_string(dir.join(format!("{name}.out"))).expect("ler o .out");
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name}\n{}", String::from_utf8_lossy(&out.stderr));
    }
    std::fs::remove_dir_all(&work).ok();
}
