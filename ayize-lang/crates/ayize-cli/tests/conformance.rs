//! Runner da **suite de conformância** (AEP-2): corre cada `conformance/NN-*.az` com o
//! binário `ayize` e exige que o `stdout` seja byte-a-byte igual ao `.out` emparelhado.
//! É o companheiro executável de `docs/SPEC.md` — falha o build se a implementação
//! divergir da especificação. A suite NEGATIVA (`conformance/neg/*.az` + `.err`) corre
//! `ayize check` e exige os diagnósticos esperados (ver `conformance_negative_suite`).
//!
//! Os casos concorrentes (`spawn`, `http.serve`) correm DUAS vezes, uma por backend do escalonador
//! (`AYIZE_SCHED=threads` e `green`, AEP-0029): os dois têm de dar o mesmo output.
//!
//! Cada caso corre também com `AYIZE_REUSE=0`: reaproveitar a memória de um valor que ninguém mais vê
//! (AEP-0057) não pode mudar nenhum resultado.
//!
//! Cada edição da linguagem tem a sua suite (AEP-0038 F2, ver [`suite_dir`]), e corre sempre com o
//! `--edition` dela. Sem isso, a suite seguia a edição mais recente (a omissão de um ficheiro solto), e
//! a promessa às edições antigas deixava de ser testada no dia em que houvesse uma nova.

use ayize_sema::edition::{Edition, SUPPORTED};
use std::path::PathBuf;
use std::process::Command;

/// A pasta da suite de `edition`: `conformance/` é a da primeira (2026), e cada edição nova tem
/// `conformance/<edição>/`, com os programas que ela trata de outra maneira.
fn suite_dir(edition: Edition) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
    if edition == Edition::E2026 {
        root
    } else {
        root.join(edition.as_str())
    }
}

#[test]
fn conformance_suite() {
    for &edition in SUPPORTED {
        run_suite(edition);
    }
}

/// Chamadas que só fazem sentido em Unix: em Windows, os casos que as usam ficam de fora. Os
/// sinais (E0534) e o `sh` (E0536) são lá um erro com causa, e o CPU do processo é `nil`.
const UNIX_ONLY: [&str; 3] = ["context.with_signal", "e2e.shell", "cpu_seconds"];

fn run_suite(edition: Edition) {
    let dir = suite_dir(edition);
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
    // Cada chamada nativa da suite é confrontada com a assinatura que o `check` usa (AEP-0043, F3).
    let calls = std::env::temp_dir().join(format!("ayize-sigcheck-{}-{edition}", std::process::id()));
    let _ = std::fs::remove_file(&calls);
    for az in &cases {
        let expected = std::fs::read_to_string(az.with_extension("out"))
            .unwrap_or_else(|e| panic!("missing .out for {}: {e}", az.display()));
        let src = std::fs::read_to_string(az).unwrap_or_default();
        if cfg!(windows) && UNIX_ONLY.iter().any(|call| src.contains(call)) {
            continue;
        }
        // `http.serve` cria uma tarefa por ligação por dentro, sem `spawn` no programa.
        let concurrent = src.contains("spawn") || src.contains("http.serve");
        let runs: &[(&str, &str)] = if concurrent {
            &[("threads", "1"), ("green", "1"), ("threads", "0")]
        } else {
            &[("threads", "1"), ("threads", "0")]
        };
        green_cases += usize::from(concurrent);
        for (backend, reuse) in runs {
            let out = Command::new(bin)
                .args(["run", "--edition", edition.as_str()])
                .arg(az)
                // O limiar GPU do ambiente do utilizador não pode mudar o resultado da suite.
                .env_remove("AYIZE_GPU_THRESHOLD")
                // Nem a saída de emergência do colector de ciclos: a suite testa a omissão.
                .env_remove("AYIZE_GC")
                .env("AYIZE_SCHED", backend)
                .env("AYIZE_REUSE", reuse)
                .env("AYIZE_SIGCHECK", &calls)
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
    // `refuses` não conta: a assinatura não promete que um `dyn` traga o tipo certo.
    let wrong = std::fs::read_to_string(&calls).unwrap_or_default();
    let _ = std::fs::remove_file(&calls);
    failures.extend(wrong.lines().filter(|l| !l.contains(": refuses (")).map(|l| format!("wrong library signature: {l}")));
    assert!(
        green_cases > 0,
        "edition {edition}: no conformance case uses `spawn`: the green backend went untested"
    );
    assert!(
        failures.is_empty(),
        "conformance failures (edition {edition}):\n{}",
        failures.join("\n\n")
    );
}

/// Conformance NEGATIVA: cada `conformance/neg/*.az` é corrido com `ayize check` e o
/// output tem de conter cada linha do `.err` homónimo (o diagnóstico esperado, com o
/// código). Um `.err` com uma linha `error:` ou `SyntaxError:` exige saída de falha; só avisos,
/// sucesso.
#[test]
fn conformance_negative_suite() {
    for &edition in SUPPORTED {
        run_negative_suite(edition);
    }
}

fn run_negative_suite(edition: Edition) {
    let dir = suite_dir(edition).join("neg");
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
            .args(["check", "--edition", edition.as_str()])
            .arg(az)
            .env_remove("AYIZE_LANG") // mensagens em inglês, independentes do ambiente
            .output()
            .unwrap_or_else(|e| panic!("failed to launch {}: {e}", az.display()));
        let got = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let lines: Vec<&str> = expected.lines().filter(|l| !l.trim().is_empty()).collect();
        // um erro de análise sai como `SyntaxError: …` (sem código), e também é uma falha
        let wants_error = lines.iter().any(|l| l.contains("] error:") || l.starts_with("SyntaxError:"));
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
    assert!(failures.is_empty(), "negative conformance failures (edition {edition}):\n{}", failures.join("\n\n"));
}
