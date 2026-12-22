//! Runner da **suite de conformância** (AEP-2): corre cada `conformance/NN-*.az` com o
//! binário `ayize` e exige que o `stdout` seja byte-a-byte igual ao `.out` emparelhado.
//! É o companheiro executável de `docs/SPEC.md` — falha o build se a implementação
//! divergir da especificação. A suite NEGATIVA (`conformance/neg/*.az` + `.err`) corre
//! `ayize check` e exige os diagnósticos esperados (ver `conformance_negative_suite`).
//!
//! Os casos concorrentes (`spawn`, `http.serve`) correm DUAS vezes, uma por backend do escalonador
//! (`AYIZE_SCHED=threads` e `green`, AEP-0029): os dois têm de dar o mesmo output.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn conformance_suite() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
    let bin = env!("CARGO_BIN_EXE_ayize");

    let mut cases: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("conformance dir {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "az"))
        .collect();
    cases.sort();
    assert!(
        !cases.is_empty(),
        "no conformance cases in {}",
        dir.display()
    );

    let mut failures = Vec::new();
    let mut green_cases = 0;
    for az in &cases {
        let expected = std::fs::read_to_string(az.with_extension("out"))
            .unwrap_or_else(|e| panic!("missing .out for {}: {e}", az.display()));
        let src = std::fs::read_to_string(az).unwrap_or_default();
        // `http.serve` cria uma tarefa por ligação por dentro, sem `spawn` no programa.
        let concurrent = src.contains("spawn") || src.contains("http.serve");
        let backends: &[&str] = if concurrent {
            &["threads", "green"]
        } else {
            &["threads"]
        };
        green_cases += usize::from(backends.len() == 2);
        for backend in backends {
            let out = Command::new(bin)
                .arg("run")
                .arg(az)
                // O limiar GPU do ambiente do utilizador não pode mudar o resultado da suite.
                .env_remove("AYIZE_GPU_THRESHOLD")
                // Nem a saída de emergência do colector de ciclos: a suite testa a omissão.
                .env_remove("AYIZE_GC")
                .env("AYIZE_SCHED", backend)
                .output()
                .unwrap_or_else(|e| panic!("failed to launch {}: {e}", az.display()));
            let stdout = String::from_utf8_lossy(&out.stdout);
            if !out.status.success() {
                failures.push(format!(
                    "{} [AYIZE_SCHED={backend}]: exited with error\n{}",
                    az.display(),
                    String::from_utf8_lossy(&out.stderr)
                ));
            } else if stdout != expected {
                failures.push(format!(
                "{} [AYIZE_SCHED={backend}]: stdout mismatch\n--- expected ---\n{expected}--- got ---\n{stdout}",
                az.display()
            ));
            }
        }
    }
    assert!(
        green_cases > 0,
        "no conformance case uses `spawn`: the green backend went untested"
    );
    assert!(
        failures.is_empty(),
        "conformance failures:\n{}",
        failures.join("\n\n")
    );
}

/// Conformance NEGATIVA: cada `conformance/neg/*.az` é corrido com `ayize check` e o
/// output tem de conter cada linha do `.err` homónimo (o diagnóstico esperado, com o
/// código). Um `.err` com uma linha `error:` exige saída de falha; só avisos, sucesso.
#[test]
fn conformance_negative_suite() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/neg");
    let bin = env!("CARGO_BIN_EXE_ayize");

    let mut cases: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("conformance dir {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "az"))
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no negative conformance cases in {}", dir.display());

    let mut failures = Vec::new();
    for az in &cases {
        let expected = std::fs::read_to_string(az.with_extension("err"))
            .unwrap_or_else(|e| panic!("missing .err for {}: {e}", az.display()));
        let out = Command::new(bin)
            .arg("check")
            .arg(az)
            .env_remove("AYIZE_LANG") // mensagens em inglês, independentes do ambiente
            .output()
            .unwrap_or_else(|e| panic!("failed to launch {}: {e}", az.display()));
        let got = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let lines: Vec<&str> = expected.lines().filter(|l| !l.trim().is_empty()).collect();
        let wants_error = lines.iter().any(|l| l.contains("] error:"));
        if wants_error == out.status.success() {
            failures.push(format!(
                "{}: expected {} exit\n{got}",
                az.display(),
                if wants_error { "a failing" } else { "a successful" }
            ));
        }
        for l in lines {
            if !got.contains(l) {
                failures.push(format!("{}: missing diagnostic\n  {l}\n--- got ---\n{got}", az.display()));
            }
        }
    }
    assert!(failures.is_empty(), "negative conformance failures:\n{}", failures.join("\n\n"));
}
