//! Motor do depurador nativo (`ayize debug --dap`).
//!
//! PORQUÊ aqui, e não no CLI: só o avaliador sabe onde está — o statement, o frame, o
//! env. O CLI implementa o protocolo (DAP) por cima do [`Host`]; este módulo decide
//! QUANDO parar e expõe o estado parado (pilha, variáveis, avaliação) sem saber nada
//! de JSON.
//!
//! O modelo é **all-stop**: o escalonador cooperativo só deixa correr uma tarefa de
//! cada vez (quem tem o token), por isso a tarefa que pára segura o token e TODAS as
//! outras ficam paradas com ela — sem maquinaria extra. Por isso o depurador ignora o `AYIZE_PROCS`. O [`Host::stopped`] corre na
//! thread da tarefa parada e bloqueia até o cliente mandar continuar.
//!
//! Custo fora do depurador: um `load` relaxado de um `AtomicBool` por statement.
//!
//! Limites honestos (na doc): pára em statements (um lambda `fn(x) => e` não tem
//! linhas onde parar); as variáveis e a avaliação só existem para a tarefa parada (os
//! envs são `Rc`, de uma thread) — das outras tarefas vê-se a pilha (nomes e linhas).

use crate::env::Env;
use crate::value::{self, Value};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static ENABLED: AtomicBool = AtomicBool::new(false);
static CONTROLLER: OnceLock<Arc<Controller>> = OnceLock::new();

/// `true` se o depurador está ligado (o único custo no caminho quente).
#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Porque é que a execução parou (o `reason` do evento `stopped` do DAP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Entry,
    Breakpoint,
    Step,
    Pause,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::Entry => "entry",
            StopReason::Breakpoint => "breakpoint",
            StopReason::Step => "step",
            StopReason::Pause => "pause",
        }
    }
}

/// O que o cliente pediu ao retomar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    Continue,
    StepIn,
    StepOver,
    StepOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Run,
    StepIn,
    /// Pára na próxima linha da mesma tarefa com profundidade `<= depth`.
    StepOver { task: usize, depth: usize },
    /// Pára na próxima linha da mesma tarefa com profundidade `< depth`.
    StepOut { task: usize, depth: usize },
}

/// Um frame visto de fora da sua thread: nome, ficheiro e linha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameInfo {
    pub name: String,
    pub file: String,
    pub line: u32,
}

/// Uma tarefa viva (o `thread` do DAP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInfo {
    pub id: usize,
    pub name: String,
}

/// Uma variável para o cliente. `children > 0` → expansível com [`PausedCtx::variables`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarInfo {
    pub name: String,
    pub value: String,
    pub ty: String,
    pub children: usize,
}

/// Estado de controlo partilhado entre a thread do protocolo e as tarefas.
pub struct Controller {
    state: Mutex<State>,
}

struct State {
    breakpoints: HashMap<String, HashSet<u32>>,
    mode: Mode,
    pause: bool,
    /// Tarefa parada agora (`None` a correr).
    stopped: Option<usize>,
    /// Pilha publicada de cada tarefa viva (para `threads`/`stackTrace` de outras).
    tasks: BTreeMap<usize, Vec<FrameInfo>>,
}

impl Controller {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Substitui os breakpoints de UM ficheiro (semântica do `setBreakpoints` do DAP).
    /// O caminho é normalizado como os dos frames ([`normalize`]).
    pub fn set_breakpoints(&self, file: &str, lines: &[u32]) {
        let mut g = self.lock();
        let key = normalize(file);
        if lines.is_empty() {
            g.breakpoints.remove(&key);
        } else {
            g.breakpoints.insert(key, lines.iter().copied().collect());
        }
    }

    /// Pede uma paragem no próximo statement de qualquer tarefa.
    pub fn request_pause(&self) {
        self.lock().pause = true;
    }

    /// `true` se alguma tarefa está parada (as consultas de estado só valem aí).
    pub fn is_stopped(&self) -> bool {
        self.lock().stopped.is_some()
    }

    /// As tarefas vivas, por id (a 0 é a `main`).
    pub fn threads(&self) -> Vec<TaskInfo> {
        self.lock()
            .tasks
            .iter()
            .map(|(id, frames)| TaskInfo {
                id: *id,
                name: frames.first().map(|f| f.name.clone()).unwrap_or_else(|| format!("task {id}")),
            })
            .collect()
    }

    /// A pilha publicada de uma tarefa, do frame mais interno para o mais externo.
    pub fn stack_of(&self, task: usize) -> Vec<FrameInfo> {
        self.lock().tasks.get(&task).map(|f| f.iter().rev().cloned().collect()).unwrap_or_default()
    }
}

/// O lado do protocolo. `stopped` corre na thread da tarefa parada e devolve quando o
/// cliente retoma; entretanto responde aos pedidos através de `ctx`.
pub trait Host: Send + Sync {
    fn stopped(&self, reason: StopReason, task: usize, ctx: &mut PausedCtx) -> Resume;
}

static HOST: OnceLock<Arc<dyn Host>> = OnceLock::new();

/// Liga o depurador para este processo (uma vez). `stop_on_entry` pára no primeiro
/// statement. Devolve o [`Controller`] (breakpoints, pausa, threads).
pub fn enable(host: Arc<dyn Host>, stop_on_entry: bool) -> Result<Arc<Controller>, String> {
    let ctl = Arc::new(Controller {
        state: Mutex::new(State {
            breakpoints: HashMap::new(),
            mode: if stop_on_entry { Mode::StepIn } else { Mode::Run },
            pause: false,
            stopped: None,
            tasks: BTreeMap::new(),
        }),
    });
    CONTROLLER.set(ctl.clone()).map_err(|_| "the debugger is already enabled".to_string())?;
    HOST.set(host).map_err(|_| "the debugger is already enabled".to_string())?;
    ENTRY_PENDING.store(stop_on_entry, Ordering::Relaxed);
    ENABLED.store(true, Ordering::Relaxed);
    Ok(ctl)
}

static ENTRY_PENDING: AtomicBool = AtomicBool::new(false);

/// Normaliza um caminho para comparar breakpoints com frames (`canonicalize` se o
/// ficheiro existir; senão o texto tal como veio).
pub fn normalize(path: &str) -> String {
    std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string())
}

// ── estado por tarefa (vive no `TaskCtx`, AEP-0029) ──
//
// A pilha do depurador, o ficheiro em carregamento e os corpos registados são da TAREFA
// (cada uma constrói o seu env a partir do programa), não da OS-thread: ficam no
// `TaskCtx`, que acompanha a tarefa em cada passagem do token.

pub(crate) struct LocalFrame {
    name: Rc<str>,
    file: Rc<str>,
    line: u32,
    env: Option<Env>,
}

fn frames<R>(f: impl FnOnce(&RefCell<Vec<LocalFrame>>) -> R) -> R {
    crate::task_ctx::with(|t| f(&t.debug_frames))
}
/// Ficheiro do código a ser registado agora (o módulo em carregamento).
fn loading_file<R>(f: impl FnOnce(&RefCell<Option<Rc<str>>>) -> R) -> R {
    crate::task_ctx::with(|t| f(&t.debug_loading_file))
}
/// Corpo (endereço do `std::sync::Arc<Block>`) → ficheiro de origem, registado no carregamento.
fn body_file<R>(f: impl FnOnce(&RefCell<crate::task_ctx::FixedMap<usize, Rc<str>>>) -> R) -> R {
    crate::task_ctx::with(|t| f(&t.debug_body_file))
}
/// `true` enquanto o cliente avalia uma expressão na pausa: sem paragens aninhadas.
fn in_eval<R>(f: impl FnOnce(&Cell<bool>) -> R) -> R {
    crate::task_ctx::with(|t| f(&t.debug_in_eval))
}

static ENTRY_FILE: OnceLock<String> = OnceLock::new();

/// O ficheiro de entrada (o `program` do `launch`); o código de topo pertence-lhe.
pub fn set_entry_file(path: &str) {
    let _ = ENTRY_FILE.set(normalize(path));
}

/// Corre `f` com `file` como o ficheiro em carregamento (um módulo `.az` importado).
pub(crate) fn with_loading_file<T>(file: &std::path::Path, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let new: Rc<str> = Rc::from(file.to_string_lossy().as_ref());
    let old = loading_file(|l| l.borrow_mut().replace(new));
    let out = f();
    loading_file(|l| *l.borrow_mut() = old);
    out
}

/// Regista o ficheiro de origem de um corpo de função/método no carregamento.
pub(crate) fn register_body(body: &std::sync::Arc<ayize_parser::ast::Block>) {
    if !enabled() {
        return;
    }
    let file = loading_file(|l| l.borrow().clone())
        .unwrap_or_else(|| Rc::from(ENTRY_FILE.get().map(String::as_str).unwrap_or("")));
    body_file(|m| m.borrow_mut().insert(std::sync::Arc::as_ptr(body) as usize, file));
}

fn task_id() -> usize {
    crate::conc::current_task_id()
}

fn publish() {
    let Some(ctl) = CONTROLLER.get() else { return };
    let snapshot: Vec<FrameInfo> = frames(|f| {
        f.borrow()
            .iter()
            .map(|fr| FrameInfo { name: fr.name.to_string(), file: fr.file.to_string(), line: fr.line })
            .collect()
    });
    let id = task_id();
    let mut g = ctl.lock();
    if snapshot.is_empty() {
        g.tasks.remove(&id);
    } else {
        g.tasks.insert(id, snapshot);
    }
}

/// Entrada numa closure `.az` (o par do `FrameGuard` do traceback). `false` (e nada
/// empilhado) fora do token do escalonador: os workers de `parallel.*` e as tarefas
/// `spawn go` correm EM PARALELO com as outras, por isso não podem parar sem partir o
/// all-stop — correm sem paragens (limite documentado).
pub(crate) fn push_frame(name: &Rc<str>, body: &std::sync::Arc<ayize_parser::ast::Block>) -> bool {
    if !crate::conc::in_scheduler() {
        return false;
    }
    let file = body_file(|m| m.borrow().get(&(std::sync::Arc::as_ptr(body) as usize)).cloned())
        // Lambdas (corpos clonados a cada avaliação): o ficheiro de quem as chama.
        .or_else(|| frames(|f| f.borrow().last().map(|t| t.file.clone())))
        .unwrap_or_else(|| Rc::from(ENTRY_FILE.get().map(String::as_str).unwrap_or("")));
    let name: Rc<str> = if name.is_empty() { Rc::from("<lambda>") } else { name.clone() };
    frames(|f| f.borrow_mut().push(LocalFrame { name, file, line: 0, env: None }));
    publish();
    true
}

pub(crate) fn pop_frame() {
    frames(|f| {
        f.borrow_mut().pop();
    });
    publish();
}

/// Antes de cada statement (só com o depurador ligado): decide se pára.
pub(crate) fn on_stmt(line: u32, env: &Env) {
    if line == 0 || in_eval(Cell::get) || !crate::conc::in_scheduler() {
        return;
    }
    let (depth, file) = frames(|f| {
        let mut f = f.borrow_mut();
        let depth = f.len();
        match f.last_mut() {
            Some(top) => {
                top.line = line;
                top.env = Some(env.clone());
                (depth, top.file.clone())
            }
            None => (0, Rc::from("")),
        }
    });
    if depth == 0 {
        return;
    }
    let (Some(ctl), Some(host)) = (CONTROLLER.get(), HOST.get()) else { return };
    let task = task_id();
    let reason = {
        let mut g = ctl.lock();
        if let Some(frames) = g.tasks.get_mut(&task) {
            if let Some(top) = frames.last_mut() {
                top.line = line;
            }
        }
        let reason = if g.pause {
            g.pause = false;
            Some(StopReason::Pause)
        } else if g.breakpoints.get(&*file).is_some_and(|ls| ls.contains(&line)) {
            Some(StopReason::Breakpoint)
        } else {
            match g.mode {
                Mode::Run => None,
                Mode::StepIn => Some(if ENTRY_PENDING.swap(false, Ordering::Relaxed) {
                    StopReason::Entry
                } else {
                    StopReason::Step
                }),
                Mode::StepOver { task: t, depth: d } if t == task && depth <= d => Some(StopReason::Step),
                Mode::StepOut { task: t, depth: d } if t == task && depth < d => Some(StopReason::Step),
                _ => None,
            }
        };
        if reason.is_some() {
            g.stopped = Some(task);
            g.mode = Mode::Run;
        }
        reason
    };
    let Some(reason) = reason else { return };
    let mut ctx = PausedCtx { refs: Vec::new() };
    let resume = host.stopped(reason, task, &mut ctx);
    let mut g = ctl.lock();
    g.stopped = None;
    g.mode = match resume {
        Resume::Continue => Mode::Run,
        Resume::StepIn => Mode::StepIn,
        Resume::StepOver => Mode::StepOver { task, depth },
        Resume::StepOut => Mode::StepOut { task, depth },
    };
}

/// O estado da tarefa parada, consultável enquanto o [`Host::stopped`] não devolve.
/// As referências de variáveis valem só nesta pausa (como no DAP).
pub struct PausedCtx {
    /// Valores expansíveis entregues ao cliente; a referência é `índice + 1`.
    refs: Vec<RefTarget>,
}

enum RefTarget {
    /// As variáveis locais de um frame (índice a partir do mais interno).
    Locals(usize),
    Value(Value),
}

/// Limite do texto de um valor na vista (um `[0.0; 1e6]` não pode encher o painel).
const MAX_VALUE_TEXT: usize = 256;

impl PausedCtx {
    /// A pilha da tarefa parada, do frame mais interno (0) para o mais externo.
    pub fn stack(&self) -> Vec<FrameInfo> {
        frames(|f| {
            f.borrow()
                .iter()
                .rev()
                .map(|fr| FrameInfo { name: fr.name.to_string(), file: fr.file.to_string(), line: fr.line })
                .collect()
        })
    }

    /// A referência do scope "Locals" do frame `frame` (0 = o mais interno).
    pub fn locals_ref(&mut self, frame: usize) -> usize {
        self.refs.push(RefTarget::Locals(frame));
        self.refs.len()
    }

    fn frame_env(frame: usize) -> Option<Env> {
        frames(|f| {
            let f = f.borrow();
            f.len().checked_sub(frame + 1).and_then(|i| f[i].env.clone())
        })
    }

    /// As variáveis por trás de uma referência (scope ou valor expansível).
    pub fn variables(&mut self, reference: usize) -> Vec<(VarInfo, usize)> {
        let items: Vec<(String, Value)> = match reference.checked_sub(1).and_then(|i| self.refs.get(i)) {
            None => return Vec::new(),
            Some(RefTarget::Locals(frame)) => match Self::frame_env(*frame) {
                Some(env) => crate::env::locals(&env),
                None => Vec::new(),
            },
            Some(RefTarget::Value(v)) => children(v),
        };
        items.into_iter().map(|(name, v)| self.var(name, v)).collect()
    }

    /// Uma variável + a sua referência (0 se não for expansível).
    fn var(&mut self, name: String, v: Value) -> (VarInfo, usize) {
        let n = children_count(&v);
        let info = VarInfo { name, value: short(&v), ty: describe(&v), children: n };
        if n == 0 {
            return (info, 0);
        }
        self.refs.push(RefTarget::Value(v));
        (info, self.refs.len())
    }

    /// Avalia uma expressão no env do frame `frame` (watch, hover, consola). Uma
    /// chamada a uma função `.az` corre, mas sem parar em breakpoints.
    pub fn evaluate(&mut self, expr: &str, frame: usize) -> Result<(VarInfo, usize), String> {
        let env = Self::frame_env(frame).ok_or_else(|| "no frame to evaluate in".to_string())?;
        let toks = ayize_lexer::tokenize(expr).map_err(|e| format!("{e:?}"))?;
        let mut p = ayize_parser::Parser::new(toks).with_src(expr);
        let e = p.parse_expr(0).map_err(|e| e.msg)?;
        in_eval(|f| f.set(true));
        let out = crate::vm::eval_expr(&e, &env);
        in_eval(|f| f.set(false));
        let v = out.map_err(|c| c.brief())?;
        Ok(self.var(expr.to_string(), v))
    }
}

fn describe(v: &Value) -> String {
    crate::typing::present(crate::typing::describe_value(v))
}

fn short(v: &Value) -> String {
    let s = match v {
        Value::Str(s) => format!("{:?}", s.as_str()),
        other => value::display(other),
    };
    if s.chars().count() > MAX_VALUE_TEXT {
        let cut: String = s.chars().take(MAX_VALUE_TEXT).collect();
        format!("{cut}…")
    } else {
        s
    }
}

fn children_count(v: &Value) -> usize {
    match v {
        Value::List(xs) => xs.borrow().len(),
        Value::Tuple(xs) => xs.len(),
        Value::Map(m) => m.borrow().len(),
        Value::Struct { fields, .. } => fields.borrow().len(),
        Value::Enum { payload, .. } => payload.len(),
        Value::Result(_, inner) => usize::from(!matches!(**inner, Value::Nil)),
        _ => 0,
    }
}

/// Os filhos de um valor expansível, em ordem estável (campos de struct por nome).
fn children(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::List(xs) => xs.borrow().iter().enumerate().map(|(i, x)| (format!("[{i}]"), x.clone())).collect(),
        Value::Tuple(xs) => xs.iter().enumerate().map(|(i, x)| (format!("[{i}]"), x.clone())).collect(),
        Value::Map(m) => m.borrow().iter().map(|(k, x)| (format!("{k:?}"), x.clone())).collect(),
        Value::Struct { fields, .. } => {
            let mut fs: Vec<(String, Value)> = fields.borrow().iter().map(|(k, x)| (k.clone(), x.clone())).collect();
            fs.sort_by(|a, b| a.0.cmp(&b.0));
            fs
        }
        Value::Enum { payload, .. } => payload.iter().enumerate().map(|(i, x)| (format!("[{i}]"), x.clone())).collect(),
        Value::Result(ok, inner) => vec![(if *ok { "Ok" } else { "Err" }.to_string(), (**inner).clone())],
        _ => Vec::new(),
    }
}
