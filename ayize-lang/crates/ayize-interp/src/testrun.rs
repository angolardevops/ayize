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

fn push(name: String, passed: bool, error: Option<String>, duration_ms: u64, kind: &'static str, fuzz_cases: Option<u64>) {
    // Fora de `ayize test` (p.ex. `ayize run` de um ficheiro com `test.it`) não há sessão:
    // o teste corre na mesma, mas ninguém lê o resultado.
    let Some(session) = crate::conc::current_test_session() else { return };
    let mut path = task_ctx::with(|t| t.test_path.borrow().clone());
    path.push(name);
    session.record(TestResult { path, passed, error, duration_ms, kind, fuzz_cases });
}
