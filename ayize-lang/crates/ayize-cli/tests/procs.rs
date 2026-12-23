//! `AYIZE_PROCS` (AEP-0031): com várias tarefas a correr ao mesmo tempo, o resultado de um programa sem
//! corridas na lógica é o mesmo, nos dois backends.

use std::process::Command;
use std::time::{Duration, Instant};

fn run(program: &str, backend: &str, procs: &str) -> (Option<i32>, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(["run", program])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/procs"))
        .env("AYIZE_SCHED", backend)
        .env("AYIZE_PROCS", procs)
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (o.status.code(), text(&o.stdout), text(&o.stderr))
}

/// Muitas repetições: o que falha aqui é uma intercalação rara. Pára ao fim de uns segundos, para uma
/// máquina lenta não ficar presa.
fn repeat(program: &str, want: &str) {
    for backend in ["threads", "green"] {
        let start = Instant::now();
        for i in 0..60 {
            let (code, out, err) = run(program, backend, "4");
            assert_eq!((code, out.as_str()), (Some(0), want), "{backend}, volta {i}: {err}");
            if start.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
    }
}

/// Emissores em leque, ida e volta, handles, um `task.scope` que falha e um `select`.
#[test]
fn mistura() {
    repeat("mistura.az", "516735 Err(f)\n");
}

/// Quatro emissores num canal sem buffer, cada um a avisar que a sua mensagem foi recebida.
#[test]
fn canal_sem_buffer() {
    repeat("sem_buffer.az", "3600\n");
}

/// Um deadlock a sério continua a ser detectado, e não fica à espera para sempre.
#[test]
fn deadlock() {
    for backend in ["threads", "green"] {
        let (code, _, err) = run("deadlock.az", backend, "4");
        assert_eq!(code, Some(1), "{backend}: {err}");
        assert!(err.contains("E0576"), "{backend}: {err}");
    }
}

#[test]
fn valor_invalido_avisa_e_usa_um() {
    let (code, out, err) = run("sem_buffer.az", "threads", "muitos");
    assert_eq!((code, out.as_str()), (Some(0), "3600\n"));
    assert!(err.contains("AYIZE_PROCS=\"muitos\""), "{err}");
}
