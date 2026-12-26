//! As métricas de `runtime.stats()` e `runtime.prometheus()` (AEP-0033 F3).
//!
//! PORQUÊ uma tabela: o mapa e o texto Prometheus têm de dizer o mesmo. Cada métrica define-se uma
//! vez, com o nome da chave, o nome Prometheus e o significado, e as duas saídas percorrem-na.
//!
//! Tudo é do **processo inteiro**, e não da tarefa que pergunta: num servidor, quem responde a
//! `/metrics` é uma tarefa acabada de criar, que por si não fez nada.

use crate::value::{OrderedMap, Value};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Num {
    Int(u64),
    Secs(f64),
}

struct Metric {
    key: &'static str,
    prom: &'static str,
    kind: &'static str,
    help: &'static str,
    /// `None` se este processo não o sabe medir: `nil` no mapa e ausente do texto, nunca um 0 que
    /// pareceria uma medição.
    value: Option<Num>,
}

fn collect() -> Vec<Metric> {
    let tasks = crate::conc::task_counts();
    let (gc_runs, gc_freed) = crate::gc::totals();
    let int = |n: Option<u64>| n.map(Num::Int);
    let m = |key, prom, kind, help, value| Metric { key, prom, kind, help, value };
    vec![
        m("tasks_live", "ayize_tasks_live", "gauge", "Tasks that have not finished, main included.", int(tasks.map(|t| t.live))),
        m("tasks_spawned", "ayize_tasks_spawned_total", "counter", "Tasks created since the program started.", int(tasks.map(|t| t.spawned))),
        m("switches", "ayize_task_switches_total", "counter", "Times a waiting task was given the turn to run.", int(tasks.map(|t| t.switches))),
        m("cpu_seconds", "process_cpu_seconds_total", "counter", "User and system CPU time of the process, in seconds.", cpu_seconds().map(Num::Secs)),
        m("live_bytes", "ayize_live_bytes", "gauge", "Bytes allocated now.", int(crate::mem::live_bytes())),
        m("peak_bytes", "ayize_peak_bytes", "gauge", "Highest number of bytes allocated since the program started.", int(crate::mem::peak_bytes())),
        m("limit_bytes", "ayize_limit_bytes", "gauge", "Memory limit set with AYIZE_MEMLIMIT.", int(crate::mem::limit_bytes())),
        m("gc_runs", "ayize_gc_runs_total", "counter", "Runs of the cycle collector.", Some(Num::Int(gc_runs))),
        m("gc_freed", "ayize_gc_freed_total", "counter", "Containers freed by the cycle collector.", Some(Num::Int(gc_freed))),
    ]
}

/// O mapa de `runtime.stats()`.
pub(crate) fn map() -> OrderedMap<Value> {
    let mut out = OrderedMap::new();
    for m in collect() {
        let v = match m.value {
            None => Value::Nil,
            Some(Num::Int(n)) => Value::Int(n.min(i64::MAX as u64) as i64),
            Some(Num::Secs(s)) => Value::Float(s),
        };
        out.insert(m.key.to_string(), v);
    }
    out
}

/// O texto de `runtime.prometheus()`, no formato de exposição 0.0.4.
pub(crate) fn prometheus() -> String {
    render(&collect())
}

fn render(metrics: &[Metric]) -> String {
    let mut out = String::new();
    for m in metrics {
        let Some(v) = m.value else { continue };
        let name = m.prom;
        // `write!` numa `String` não falha.
        let _ = writeln!(out, "# HELP {name} {}\n# TYPE {name} {}", m.help, m.kind);
        let _ = match v {
            Num::Int(n) => writeln!(out, "{name} {n}"),
            Num::Secs(s) => writeln!(out, "{name} {s}"),
        };
    }
    out
}

/// O CPU gasto pelo processo (utilizador + sistema), em segundos.
#[cfg(unix)]
pub(crate) fn cpu_seconds() -> Option<f64> {
    let mut u = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `u` é um `rusage` válido para escrita, que o `getrusage` só preenche.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, u.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `rusage` só tem inteiros: os zeros já eram um valor válido, e a chamada preencheu-o.
    let u = unsafe { u.assume_init() };
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some(secs(u.ru_utime) + secs(u.ru_stime))
}

#[cfg(not(unix))]
pub(crate) fn cpu_seconds() -> Option<f64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_prometheus_omite_o_que_nao_se_mede() {
        let m = |prom, kind, value| Metric { key: "k", prom, kind, help: "Help.", value };
        let text = render(&[
            m("a_total", "counter", Some(Num::Int(3))),
            m("b", "gauge", None),
            m("c_seconds_total", "counter", Some(Num::Secs(0.25))),
        ]);
        assert_eq!(
            text,
            "# HELP a_total Help.\n# TYPE a_total counter\na_total 3\n\
             # HELP c_seconds_total Help.\n# TYPE c_seconds_total counter\nc_seconds_total 0.25\n"
        );
    }

    #[test]
    fn fora_do_escalonador_as_tarefas_nao_se_contam() {
        let m = map();
        assert!(matches!(m.get("tasks_live"), Some(Value::Nil)));
        assert!(matches!(m.get("gc_runs"), Some(Value::Int(_))));
        #[cfg(unix)]
        assert!(matches!(m.get("cpu_seconds"), Some(Value::Float(s)) if *s >= 0.0));
    }
}
