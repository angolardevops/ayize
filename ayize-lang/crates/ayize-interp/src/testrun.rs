//! Os resultados de `test.describe`/`test.it`/`fuzz.run`/`e2e.it` (o testkit).
//!
//! PORQUÊ aqui e não na stdlib: o caminho dos `describe` activos é estado POR TAREFA
//! (vive no [`TaskCtx`](crate::task_ctx)), e a sessão onde os resultados se juntam é a da
//! corrida (vive no `ExecCtx`, herdada pelas tarefas `spawn`). Antes era um
//! `thread_local!` da stdlib: os resultados de uma tarefa `spawn` perdiam-se, e no
//! backend `green` uma tarefa pode mudar de thread a meio de um `describe` (AEP-0029).

use crate::codes::{err, Code};
use crate::conc::Drained;
use crate::task_ctx;
use ayize_stdlib::testkit::{TestEvent, TestResult};
use std::sync::{Arc, Mutex};

/// Fachada com a API que o testkit sempre teve (`TestState::push_suite`, …).
pub(crate) struct TestState;

impl TestState {
    /// Corre `body` dentro de um `describe`: os testes dele herdam as etiquetas `tags`.
    pub(crate) fn in_suite<R>(name: String, tags: Vec<String>, body: impl FnOnce() -> R) -> R {
        let outer = task_ctx::with(|t| {
            t.test_path.borrow_mut().push(name);
            let mut all = t.test_tags.borrow_mut();
            let outer = all.len();
            all.extend(tags);
            outer
        });
        let r = body();
        task_ctx::with(|t| {
            t.test_path.borrow_mut().pop();
            t.test_tags.borrow_mut().truncate(outer);
        });
        r
    }

    /// Regista um teste que não corre (`test.skip`, `test.todo`).
    pub(crate) fn record_unrun(name: String, kind: &'static str) {
        let Some(session) = crate::conc::current_test_session() else { return };
        let path = path_of(name);
        let tags = task_ctx::with(|t| t.test_tags.borrow().clone());
        if session.begin(&path, &tags, inside_a_test()) {
            session.record(TestResult { path, passed: true, error: None, duration_ms: 0, kind, fuzz_cases: None, note: None, values: None });
        }
    }
}

/// Um teste a correr, partilhado com as tarefas que cria: o que elas fizerem de errado é dele.
#[derive(Default)]
pub(crate) struct TestCase {
    path: Vec<String>,
    kind: &'static str,
    /// Ver [`note`].
    note: Mutex<Option<String>>,
    /// O relógio do `--timeout` (ver `TestSession::clock_start`).
    clock: u64,
    /// As tarefas criadas durante o teste, também as criadas por outras: `(id, função)`.
    tasks: Mutex<Vec<(usize, String)>>,
    /// As falhas dessas tarefas; `None` depois de o resultado estar dado.
    failures: Mutex<Option<Vec<String>>>,
    /// A última comparação que falhou: a mensagem e os dois valores. O teste pode ter apanhado essa falha
    /// (`task.guard`), e por isso só conta se for a mensagem do resultado.
    compared: Mutex<Option<(String, String, String)>>,
}

/// Uma falha com a forma que as outras têm no relatório: `[E0xxx] …`.
fn failure(code: Code, msg: &str) -> String {
    format!("[{}] {msg}", code.as_str())
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl TestCase {
    pub(crate) fn adopt(&self, task: usize, name: &str) {
        locked(&self.tasks).push((task, name.to_string()));
    }

    /// Uma tarefa deste teste falhou. `false` se ele já acabou: a falha é de quem chama.
    pub(crate) fn task_failed(&self, name: &str, msg: &str) -> bool {
        let mut f = locked(&self.failures);
        let Some(list) = f.as_mut() else { return false };
        list.push(failure(Code::E0583, &format!("spawned `{name}` failed: {msg}")));
        true
    }

    /// Uma asserção falhou com `error` (`E0550: …`), a comparar `a` com `b`.
    pub(crate) fn compared(&self, error: &str, a: String, b: String) {
        let text = error.split_once(": ").map_or(error, |(_, t)| t);
        *locked(&self.compared) = Some((text.to_string(), a, b));
    }

    fn values(&self, error: Option<&String>) -> Option<(String, String)> {
        let (text, a, b) = locked(&self.compared).take()?;
        error.is_some_and(|e| e.contains(&text)).then_some((a, b))
    }

    fn task_ids(&self) -> Vec<usize> {
        locked(&self.tasks).iter().map(|(id, _)| *id).collect()
    }

    /// `` `a`, `b` ``: as funções das tarefas `ids`.
    fn names(&self, ids: &[usize]) -> String {
        let tasks = locked(&self.tasks);
        let names = tasks.iter().filter(|(id, _)| ids.contains(id)).map(|(_, n)| format!("`{n}`"));
        names.collect::<Vec<_>>().join(", ")
    }

    /// Espera pelas tarefas do teste e junta o que falhou nelas ao que o corpo deu. O `bool` diz se
    /// ficou alguma a correr.
    fn close(&self, body: Result<(), String>) -> (Result<(), String>, bool) {
        let left = crate::conc::drain_tasks(|| self.task_ids(), TASK_GRACE);
        let mut errors: Vec<String> = body.err().into_iter().collect();
        errors.extend(locked(&self.failures).take().unwrap_or_default());
        let late = match left {
            Drained::Done => false,
            Drained::Blocked(ids) => {
                errors.push(failure(Code::E0621, &format!(
                    "the test ended with spawned task(s) blocked for ever: {}; close the channel they wait on, or cancel them",
                    self.names(&ids)
                )));
                false
            }
            Drained::Late(ids) => {
                errors.push(failure(Code::E0621, &format!(
                    "spawned task(s) still running {} s after the test ended: {}; wait for them, or cancel them",
                    TASK_GRACE.as_secs(),
                    self.names(&ids)
                )));
                true
            }
        };
        (if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }, late)
    }
}

/// Quanto se espera pelas tarefas que um teste deixou a correr.
const TASK_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// O teste a que a tarefa corrente pertence.
pub(crate) fn current_case() -> Option<Arc<TestCase>> {
    task_ctx::with(|t| t.test_case.borrow().clone())
}

/// O que o relatório mostra ao lado do teste corrente, se ele passar.
pub(crate) fn note(text: String) {
    if let Some(case) = current_case() {
        *locked(&case.note) = Some(text);
    }
}

/// Numa tarefa: um pânico do interpretador reprova o teste que a criou.
pub(crate) struct PanicWatch(pub(crate) Option<Arc<TestCase>>);

impl Drop for PanicWatch {
    fn drop(&mut self) {
        if let (true, Some(case)) = (std::thread::panicking(), &self.0) {
            case.task_failed("?", "[E0500] internal interpreter error (this is a bug; please report)");
        }
    }
}

/// O nome, no relatório, do que corre fora de qualquer teste: as instruções de topo do ficheiro.
pub(crate) const TOP_LEVEL: &str = "top level";

/// `true` dentro de um teste que já está a correr (sem contar as instruções de topo).
fn inside_a_test() -> bool {
    current_case().is_some_and(|c| c.path != [TOP_LEVEL])
}

/// Corre um teste e regista o resultado. As etiquetas `tags` somam-se às dos `describe`. O teste só acaba quando acabam as tarefas que criou.
/// `body` devolve também o número de casos (só o `fuzz.run`). `false` se o teste falhou.
pub(crate) fn run_case(name: String, kind: &'static str, tags: Vec<String>, body: impl FnOnce() -> (Result<(), String>, Option<u64>)) -> bool {
    // Fora de `ayize test` (p.ex. `ayize run` de um ficheiro com `test.it`) não há sessão:
    // o teste corre na mesma, mas ninguém lê o resultado.
    let Some(session) = crate::conc::current_test_session() else { return body().0.is_ok() };
    let top_level = name == TOP_LEVEL && current_case().is_none();
    let path = path_of(name);
    let tags = task_ctx::with(|t| [&t.test_tags.borrow()[..], &tags].concat());
    if !session.begin(&path, &tags, top_level || inside_a_test()) {
        return true; // o resultado já está dado, ou não foi escolhido
    }
    let clock = session.clock_start(current_case().map(|c| c.clock), path.clone(), kind);
    let case = Arc::new(TestCase { path: path.clone(), kind, clock, failures: Mutex::new(Some(Vec::new())), ..Default::default() });
    let outer = task_ctx::with(|t| t.test_case.replace(Some(case.clone())));
    let start = std::time::Instant::now();
    let mut fuzz_cases = None;
    let mut late = false;
    // A contagem de fugas (`--leaks`) é a última: as tarefas já acabaram.
    let result = crate::with_leak_check(|| {
        let (r, n) = body();
        fuzz_cases = n;
        let (r, l) = case.close(r);
        late = l;
        r
    });
    task_ctx::with(|t| *t.test_case.borrow_mut() = outer);
    session.clock_stop(clock);
    let passed = result.is_ok();
    if top_level && passed {
        session.emit(&TestEvent::Passed(path));
    } else {
        let note = locked(&case.note).take().filter(|_| passed);
        let duration_ms = start.elapsed().as_millis() as u64;
        let error = result.err();
        let values = case.values(error.as_ref());
        session.record(TestResult { path, passed, error, duration_ms, kind, fuzz_cases, note, values });
    }
    // Uma tarefa que não pára, ou um escalonador abortado por um deadlock, estragava os testes
    // seguintes: esses correm num processo novo. Com `--fail-fast`, quem lançou este decide se há seguintes.
    let stop = !passed && session.stops_on_failure();
    if session.has_own_process() && (late || stop || crate::conc::scheduler_aborted()) {
        session.emit(&TestEvent::Restart);
        std::process::exit(0);
    }
    passed
}

/// O programa chamou `os.exit(code)`. Em `ayize test`, isso reprova o teste que o fez: com
/// `os.exit(0)`, os que faltavam não corriam e o comando dava sucesso.
pub(crate) fn exiting(code: i32) {
    let Some(session) = crate::conc::current_test_session().filter(|s| s.has_own_process()) else { return };
    let msg = failure(Code::E0620, &format!("`os.exit({code})` ended the process in the middle of the test"));
    match current_case() {
        Some(case) => {
            let path = case.path.clone();
            session.record(TestResult { path, passed: false, error: Some(msg), duration_ms: 0, kind: case.kind, fuzz_cases: None, note: None, values: None });
            session.emit(&TestEvent::Restart);
        }
        None => session.emit(&TestEvent::Error(msg)),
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

/// Os `test.expect` criados a partir daqui têm de comparar até ao [`compared_since`].
pub(crate) fn expect_mark() -> u64 {
    NEXT_EXPECT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Erro se algum `test.expect(x)` desta tarefa, criado desde `mark`, não comparou nada.
pub(crate) fn compared_since(mark: u64) -> Result<(), String> {
    let open = task_ctx::with(|t| {
        let mut open = t.open_expects.borrow_mut();
        let first = open.iter().find(|(id, _)| *id >= mark).copied();
        open.retain(|(id, _)| *id < mark);
        first
    });
    match open {
        Some((_, line)) => Err(err(
            Code::E0550,
            format!("`test.expect` without a comparison (line {line}): it checked nothing; add one, e.g. `.to_equal(…)`"),
        )),
        None => Ok(()),
    }
}

/// Corre o corpo de um teste e reprova-o se deixou um `test.expect(x)` sem comparação: não
/// verificou nada, e contava como passado. O erro do próprio teste, se houver, é a causa e fica.
pub(crate) fn check_expects<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let mark = expect_mark();
    let result = body();
    let compared = compared_since(mark);
    result.and_then(|v| compared.map(|()| v))
}

/// O caminho do teste `name` sob os `describe` activos desta tarefa.
fn path_of(name: String) -> Vec<String> {
    let mut path = task_ctx::with(|t| t.test_path.borrow().clone());
    path.push(name);
    path
}
