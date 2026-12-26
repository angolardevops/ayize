//! `ayize run --time`: para onde foi o tempo de uma corrida.
//!
//! PORQUÊ separar o arranque: num programa curto, ler e compilar pode custar mais do que correr, e o total
//! sozinho culpa o programa por isso. A fronteira é a chamada a `main`: tudo o que vem antes (dependências,
//! leitura, análise, compilação, imports) é arranque.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// O início da medição: o relógio e o CPU já gasto. Os dois contam daqui, senão o CPU de carregar o executável
/// entrava na conta sem o tempo correspondente.
#[derive(Clone, Copy)]
pub struct Start {
    at: Instant,
    cpu: Option<f64>,
}

impl Start {
    pub fn now() -> Start {
        Start { at: Instant::now(), cpu: crate::stats::cpu_seconds() }
    }
}

static PROCESS: OnceLock<Start> = OnceLock::new();
static MAIN: OnceLock<Instant> = OnceLock::new();
/// O `os.exit` de uma tarefa e o fim da `main` podem coincidir: só o primeiro escreve.
static DONE: OnceLock<()> = OnceLock::new();

/// Liga a medição, a contar de quando o processo começou a correr código nosso.
pub fn start(process: Start) {
    let _ = PROCESS.set(process);
}

/// A `main` vai ser chamada.
pub(crate) fn main_starts() {
    if PROCESS.get().is_some() {
        let _ = MAIN.set(Instant::now());
    }
}

/// O relatório, se a medição estiver ligada e ainda ninguém o tiver pedido.
pub(crate) fn finish() -> Option<String> {
    let process = *PROCESS.get()?;
    let total = process.at.elapsed();
    DONE.set(()).ok()?;
    let (gc_runs, _) = crate::gc::totals();
    Some(render(&Report {
        total,
        startup: MAIN.get().map(|m| m.duration_since(process.at)),
        cpu: crate::stats::cpu_seconds().zip(process.cpu).map(|(now, before)| now - before),
        peak_rss: ayize_stdlib::trainbench::peak_rss_bytes(),
        gc_runs,
        gc: crate::gc::total_time(),
    }))
}

struct Report {
    total: Duration,
    /// `None` se a `main` nunca chegou a correr.
    startup: Option<Duration>,
    cpu: Option<f64>,
    peak_rss: Option<u64>,
    gc_runs: u64,
    gc: Duration,
}

fn render(r: &Report) -> String {
    let secs = r.total.as_secs_f64();
    let split = match r.startup {
        Some(s) => format!("startup {} + run {}", ms(s.as_secs_f64()), ms(r.total.saturating_sub(s).as_secs_f64())),
        None => "startup only: `main` never ran".into(),
    };
    let cpu = match r.cpu {
        Some(c) => format!("{} ({:.2} cores on average)", ms(c), if secs > 0.0 { c / secs } else { 0.0 }),
        None => "not available on this system".into(),
    };
    let memory = match r.peak_rss {
        Some(b) => format!("{:.1} MiB at the peak", b as f64 / 1024.0 / 1024.0),
        None => "not available on this system".into(),
    };
    let gc = match r.gc_runs {
        0 => "did not run".into(),
        n => format!("{} in {n} run{}", ms(r.gc.as_secs_f64()), if n == 1 { "" } else { "s" }),
    };
    format!("time:      {} = {split}\ncpu:       {cpu}\nmemory:    {memory}\ncollector: {gc}", ms(secs))
}

fn ms(secs: f64) -> String {
    format!("{:.1} ms", secs * 1e3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_partes_somam_e_o_que_falta_diz_se() {
        let d = Duration::from_millis;
        let mut r = Report { total: d(100), startup: Some(d(10)), cpu: Some(0.15), peak_rss: Some(3 << 20), gc_runs: 2, gc: d(5) };
        assert_eq!(
            render(&r),
            "time:      100.0 ms = startup 10.0 ms + run 90.0 ms\n\
             cpu:       150.0 ms (1.50 cores on average)\n\
             memory:    3.0 MiB at the peak\n\
             collector: 5.0 ms in 2 runs"
        );
        (r.startup, r.cpu, r.peak_rss, r.gc_runs) = (None, None, None, 0);
        assert_eq!(
            render(&r),
            "time:      100.0 ms = startup only: `main` never ran\n\
             cpu:       not available on this system\n\
             memory:    not available on this system\n\
             collector: did not run"
        );
    }
}
