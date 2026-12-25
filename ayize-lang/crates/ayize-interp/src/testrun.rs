//! Os resultados de `test.describe`/`test.it`/`fuzz.run`/`e2e.it` (o testkit).
//!
//! PORQUÊ aqui e não na stdlib: o caminho dos `describe` activos é estado POR TAREFA
//! (vive no [`TaskCtx`](crate::task_ctx)), e a sessão onde os resultados se juntam é a da
//! corrida (vive no `ExecCtx`, herdada pelas tarefas `spawn`). Antes era um
//! `thread_local!` da stdlib: os resultados de uma tarefa `spawn` perdiam-se, e no
//! backend `green` uma tarefa pode mudar de thread a meio de um `describe` (AEP-0029).

use crate::task_ctx;
use ayize_stdlib::testkit::TestResult;

/// Fachada com a API que o testkit sempre teve (`TestState::record`, …).
pub(crate) struct TestState;

impl TestState {
    /// Entra num `describe`.
    pub(crate) fn push_suite(name: String) {
        task_ctx::with(|t| t.test_path.borrow_mut().push(name));
    }

    /// Sai do `describe` corrente.
    pub(crate) fn pop_suite() {
        task_ctx::with(|t| {
            t.test_path.borrow_mut().pop();
        });
    }

    /// Regista o resultado de um teste sob os `describe` activos desta tarefa.
    pub(crate) fn record(name: String, passed: bool, error: Option<String>, duration_ms: u64, kind: &'static str) {
        push(name, passed, error, duration_ms, kind, None);
    }

    /// Como [`record`](Self::record), para `fuzz.run`, com o número de casos corridos.
    pub(crate) fn record_fuzz(name: String, passed: bool, error: Option<String>, duration_ms: u64, cases: u64) {
        push(name, passed, error, duration_ms, "fuzz", Some(cases));
    }
}

static NEXT_EXPECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Regista um `test.expect(x)` acabado de criar e devolve o seu id. Fica em aberto até à
/// primeira comparação ([`expect_compared`]).
pub(crate) fn expect_created() -> u64 {
    let id = NEXT_EXPECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    task_ctx::with(|t| {
        let line = t.frames.borrow().last().map_or(0, |f| f.1);
        t.open_expects.borrow_mut().push((id, line));
    });
    id
}

/// O `expect` `id` comparou (`to_equal`, …): já não está em aberto. O mais recente está no fim.
pub(crate) fn expect_compared(id: u64) {
    task_ctx::with(|t| {
        let mut open = t.open_expects.borrow_mut();
        if let Some(i) = open.iter().rposition(|(e, _)| *e == id) {
            open.remove(i);
        }
    });
}

/// Corre o corpo de um teste e reprova-o se deixou um `test.expect(x)` sem comparação: não
/// verificou nada, e contava como passado. O erro do próprio teste, se houver, é a causa e fica.
pub(crate) fn check_expects<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let start = NEXT_EXPECT.load(std::sync::atomic::Ordering::Relaxed);
    let result = body();
    let open = task_ctx::with(|t| {
        let mut open = t.open_expects.borrow_mut();
        let first = open.iter().find(|(id, _)| *id >= start).copied();
        open.retain(|(id, _)| *id < start);
        first
    });
    match (result, open) {
        (Ok(_), Some((_, line))) => Err(crate::codes::err(
            crate::codes::Code::E0550,
            format!("`test.expect` without a comparison (line {line}): it checked nothing; add one, e.g. `.to_equal(…)`"),
        )),
        (r, _) => r,
    }
}

fn push(name: String, passed: bool, error: Option<String>, duration_ms: u64, kind: &'static str, fuzz_cases: Option<u64>) {
    // Fora de `ayize test` (p.ex. `ayize run` de um ficheiro com `test.it`) não há sessão:
    // o teste corre na mesma, mas ninguém lê o resultado.
    let Some(session) = crate::conc::current_test_session() else { return };
    let mut path = task_ctx::with(|t| t.test_path.borrow().clone());
    path.push(name);
    session.record(TestResult { path, passed, error, duration_ms, kind, fuzz_cases });
}
