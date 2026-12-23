//! O motor de bytecode (LE-016, passo 4).
//!
//! Uma função que o [`compile`] saiba tratar por inteiro corre aqui; as outras, e todas quando o
//! depurador está ligado, correm no avaliador de árvore (`eval`). A fronteira é a chamada, nos dois
//! sentidos, e as operações sobre valores são as MESMAS funções (`eval::index_value`, …): os erros e as
//! mensagens não se escrevem duas vezes. Aqui só há código próprio para os caminhos rápidos.
//!
//! Cada variável local tem um registo fixo no frame, e uma chamada entre funções compiladas não usa a
//! pilha do Rust. O que o avaliador garante em cada statement garante-se aqui antes de qualquer operação
//! que possa falhar ou sair do motor: a posição para o traceback e o `AYIZE_MEMLIMIT`.

mod compile;
pub(crate) mod ops;

use crate::codes::Code as Err_;
use crate::env::Env;
use crate::eval::{self, native_err, rt, Callee, Control, EvalResult, Unpack};
use crate::task_ctx;
use crate::value::{display, Closure, Value};
use ayize_lexer::Span;
use ayize_parser::ast::{BinOp, Pattern, UnOp};
use ayize_parser::name::Name;
use ops::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

/// Um operador sem instrução própria, num byte.
#[derive(Clone, Copy)]
pub(crate) struct Bop(u8);

const OPS: [BinOp; 17] = [
    BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Mod, BinOp::MatMul, BinOp::Pow, BinOp::Eq, BinOp::Ne,
    BinOp::Lt, BinOp::Gt, BinOp::Le, BinOp::Ge, BinOp::And, BinOp::Or, BinOp::Pipe, BinOp::In,
];

impl Bop {
    fn of(op: &BinOp) -> Bop {
        Bop(OPS.iter().position(|o| o == op).unwrap_or(0) as u8)
    }
    fn get(self) -> &'static BinOp {
        &OPS[usize::from(self.0)]
    }
}

/// Uma instrução. `d` é o registo do resultado; `a`, `b`, `v`, `i` e `f` são registos; `k` é um índice
/// numa tabela da função; `to` é um salto, contado a partir da instrução seguinte; `n` é uma quantidade
/// de registos seguidos a partir de `a`. Os valores nesses registos seguidos são MOVIDOS: um temporário
/// morre quando o avaliador o largaria.
#[derive(Clone, Copy)]
pub(crate) enum I {
    Const { d: u16, k: u16 },
    /// Copia uma variável.
    Move { d: u16, a: u16 },
    /// Tira o valor de um temporário.
    Take { d: u16, a: u16 },
    Clear { a: u16, n: u16 },
    GetName { d: u16, k: u16 },
    SetName { a: u16, k: u16 },
    Add { d: u16, a: u16, b: u16 }, AddK { d: u16, a: u16, k: u16 },
    Sub { d: u16, a: u16, b: u16 }, SubK { d: u16, a: u16, k: u16 },
    Mul { d: u16, a: u16, b: u16 }, MulK { d: u16, a: u16, k: u16 },
    Div { d: u16, a: u16, b: u16 }, DivK { d: u16, a: u16, k: u16 },
    Mod { d: u16, a: u16, b: u16 }, ModK { d: u16, a: u16, k: u16 },
    Bin { op: Bop, d: u16, a: u16, b: u16 },
    Unary { neg: bool, d: u16, a: u16 },
    /// Comparar e saltar se for falso.
    JEq { a: u16, b: u16, to: i16 }, JEqK { a: u16, k: u16, to: i16 },
    JNe { a: u16, b: u16, to: i16 }, JNeK { a: u16, k: u16, to: i16 },
    JLt { a: u16, b: u16, to: i16 }, JLtK { a: u16, k: u16, to: i16 },
    JGt { a: u16, b: u16, to: i16 }, JGtK { a: u16, k: u16, to: i16 },
    JLe { a: u16, b: u16, to: i16 }, JLeK { a: u16, k: u16, to: i16 },
    JGe { a: u16, b: u16, to: i16 }, JGeK { a: u16, k: u16, to: i16 },
    /// A condição `a`: salta se for falsa; se não for um booleano é um erro.
    JF { a: u16, to: i16 },
    /// Salta se for `nil`.
    JNil { a: u16, to: i16 },
    /// `&&`/`||`: salta se `a` já decide o resultado.
    Short { or: bool, a: u16, to: i16 },
    Jmp { to: i16 },
    /// O início de cada volta de um `while` ou de um `loop`: cede a vez.
    Tick,
    /// `role` é o de `eval::int_or`.
    CheckInt { a: u16, role: u16 },
    /// Um limite de `base[a..b]`: a mensagem depende de `base` ser `bytes`.
    CheckBound { base: u16, a: u16 },
    PastEnd { a: u16 },
    RangeList { inclusive: bool, d: u16, a: u16 },
    /// `a[a+1 .. a+2]`.
    Slice { inclusive: bool, d: u16, a: u16 },
    /// O contador está em `a`, o limite em `a + 1` e a variável em `a + 2`.
    NextInt { a: u16, to: i16 },
    /// Prepara o iterável em `a + 1` e põe o contador `a` a zero.
    ForPrep { a: u16, vars: u16 },
    NextItem { a: u16, to: i16 },
    /// Desfaz o valor em `a` em `n` registos a partir de `a`.
    Unpack { who_let: bool, a: u16, n: u16 },
    Index { d: u16, a: u16, b: u16 },
    SetIndex { a: u16, i: u16, v: u16 },
    GetField { d: u16, a: u16, k: u16 },
    SetField { a: u16, k: u16, v: u16 },
    /// Atribuição composta: o valor actual fica em `d`, e o setter ou a posição em `d + 1`.
    ReadPlace { d: u16, a: u16, k: u16 },
    WritePlace { d: u16, a: u16, k: u16 },
    ReadSlot { d: u16, a: u16, i: u16 },
    WriteSlot { d: u16, a: u16, i: u16 },
    List { d: u16, a: u16, n: u16 },
    Set { d: u16, a: u16, n: u16 },
    Tuple { d: u16, a: u16, n: u16 },
    CheckKey { a: u16 },
    /// `n` pares chave, valor.
    Map { d: u16, a: u16, n: u16 },
    Struct { d: u16, a: u16, k: u16 },
    Interp { d: u16, a: u16, k: u16 },
    Contains { d: u16, a: u16, b: u16 },
    KwArgs { a: u16, k: u16 },
    /// Chama o nome `k` com `n` argumentos.
    CallName { n: u8, d: u16, a: u16, k: u16 },
    Call { n: u8, d: u16, a: u16, f: u16 },
    /// Chama o método `k` do valor em `a`, com `n` argumentos a seguir.
    Method { n: u8, d: u16, a: u16, k: u16 },
    /// `?`: o valor de um `Ok`, ou sai da função com o `Err`.
    Try { d: u16, a: u16 },
    /// Salta se `a` não for um `Err`.
    TryOr { a: u16, to: i16 },
    Match { a: u16, k: u16, to: i16 },
    NoArm,
    CheckLet { a: u16, k: u16 },
    MakeChan { cap: bool, d: u16, a: u16 },
    Recv { d: u16, a: u16 },
    Send { a: u16, b: u16 },
    Ret { a: u16 },
    RetNil,
}

impl I {
    fn target(&mut self) -> Option<&mut i16> {
        match self {
            I::JEq { to, .. } | I::JEqK { to, .. } | I::JNe { to, .. } | I::JNeK { to, .. } | I::JLt { to, .. } | I::JLtK { to, .. }
            | I::JGt { to, .. } | I::JGtK { to, .. } | I::JLe { to, .. } | I::JLeK { to, .. } | I::JGe { to, .. } | I::JGeK { to, .. }
            | I::JF { to, .. } | I::JNil { to, .. } | I::Short { to, .. } | I::Jmp { to } | I::NextInt { to, .. }
            | I::NextItem { to, .. } | I::Match { to, .. } | I::TryOr { to, .. } => Some(to),
            _ => None,
        }
    }
}

/// Uma função compilada. Pertence a uma closure, na tarefa dela: por isso pode guardar `Value`s.
#[derive(Default)]
pub(crate) struct Code {
    code: Vec<I>,
    /// Para cada instrução, o índice em `places` do statement de onde veio.
    at: Vec<u16>,
    places: Vec<(u32, Span)>,
    consts: Vec<Value>,
    names: Vec<Global>,
    texts: Vec<Rc<str>>,
    /// O texto de cada parte de uma string interpolada (`None` = o registo seguinte).
    interps: Vec<Vec<Option<String>>>,
    kwargs: Vec<Vec<String>>,
    structs: Vec<(String, Vec<String>)>,
    /// O padrão e o primeiro registo das ligações dele.
    patterns: Vec<(Pattern, u16)>,
    lets: Vec<(Name, Rc<crate::typing::Check>)>,
    /// Os parâmetros anotados: `(registo, índice em `Sig::params`)`.
    checks: Vec<(u16, u16)>,
    regs: u16,
}

/// Um nome que não é local, e o que valia da última vez que se procurou no global.
struct Global {
    name: Name,
    version: Cell<u64>,
    seen: RefCell<Seen>,
}

/// PORQUÊ `Weak`: a função que se procura costuma ser a própria (recursão) ou uma que chama esta. Um `Rc`
/// fechava um ciclo que o fim da tarefa não desfaz.
enum Seen {
    Nothing,
    Fun(Weak<Closure>),
    Plain(Value),
}

impl Global {
    fn new(name: Name) -> Global {
        Global { name, version: Cell::new(0), seen: RefCell::new(Seen::Nothing) }
    }

    #[inline]
    fn get(&self, env: &Env) -> Option<Value> {
        if env.borrow().root_version() == Some(self.version.get()) {
            match &*self.seen.borrow() {
                Seen::Fun(f) => {
                    if let Some(f) = f.upgrade() {
                        return Some(Value::Closure(f));
                    }
                }
                Seen::Plain(v) => return Some(v.clone()),
                Seen::Nothing => {}
            }
        }
        self.look_up(env)
    }

    #[inline(never)]
    fn look_up(&self, env: &Env) -> Option<Value> {
        let v = crate::env::get(env, self.name)?;
        // Só o global tem versão: num escopo capturado ainda se podem declarar nomes.
        if let Some(version) = env.borrow().root_version() {
            let seen = match &v {
                Value::Closure(c) => Seen::Fun(Rc::downgrade(c)),
                Value::Native(_) | Value::NativeFn(_) | Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Nil => {
                    Seen::Plain(v.clone())
                }
                _ => return Some(v),
            };
            self.version.set(version);
            *self.seen.borrow_mut() = seen;
        }
        Some(v)
    }
}

// ── Quando se compila ──

/// O código de uma closure, e quantas vezes ela já foi chamada sem ele.
#[derive(Default)]
pub(crate) struct Slot {
    state: Cell<u8>,
    code: OnceCell<Box<Code>>,
}

const READY: u8 = u8::MAX;
const REFUSED: u8 = u8::MAX - 1;

/// Quantas chamadas uma função sem ciclos corre no avaliador antes de se compilar. Uma lambda criada e
/// chamada uma vez por volta não paga a compilação.
const WARM_CALLS: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    /// `AYIZE_ENGINE=tree`: sempre o avaliador.
    Tree,
    /// `AYIZE_ENGINE=bytecode`: compila-se logo na primeira chamada.
    Eager,
}

fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("AYIZE_ENGINE").as_deref() {
        Ok("tree") => Mode::Tree,
        Ok("bytecode") => Mode::Eager,
        _ => Mode::Auto,
    })
}

/// Se `c` corre aqui. Conta a chamada, e compila-a quando compensa.
#[inline]
pub(crate) fn ready(c: &Closure) -> bool {
    match c.code.state.get() {
        READY => !crate::debug::enabled(),
        REFUSED => false,
        calls => warm(c, calls),
    }
}

#[inline(never)]
fn warm(c: &Closure, calls: u8) -> bool {
    if crate::debug::enabled() {
        return false;
    }
    let wait = match mode() {
        Mode::Tree => {
            c.code.state.set(REFUSED);
            return false;
        }
        Mode::Eager => 0,
        // Um ciclo pode ser o programa inteiro: não se espera por uma segunda chamada. Numa tarefa
        // `spawn` espera-se: cada tarefa tem as suas closures, e uma tarefa curta pagava a compilação.
        Mode::Auto if compile::has_loop(&c.body) && !crate::env::in_task(&c.env) => 0,
        Mode::Auto => WARM_CALLS,
    };
    if calls < wait {
        c.code.state.set(calls + 1);
        return false;
    }
    match compile::compile(c) {
        Ok(code) => {
            let first = c.code.code.set(Box::new(code)).is_ok();
            debug_assert!(first, "a closure is compiled once");
            c.code.state.set(READY);
            true
        }
        Err(_) => {
            c.code.state.set(REFUSED);
            false
        }
    }
}

/// As funções e os métodos de `src`, e porque é que cada um ficaria no avaliador (`None` = compila-se).
/// Para medir a cobertura do motor.
pub fn coverage(src: &str) -> Result<Vec<(String, Option<&'static str>)>, String> {
    let prog = crate::parse_src(src)?;
    let env = crate::env::global();
    let methods = prog.types.iter().flat_map(|t| &t.methods).chain(prog.impl_blocks.iter().flat_map(|i| &i.methods));
    Ok(prog
        .functions
        .iter()
        .chain(methods)
        .map(|f| {
            let c = Closure {
                name: Rc::from(f.name.as_str()),
                params: f.params.iter().map(|p| p.name).collect(),
                body: f.body.clone(),
                env: env.clone(),
                sig: None,
                code: Slot::default(),
            };
            (f.name.clone(), compile::compile(&c).err())
        })
        .collect())
}

// ── Registos ──

/// Os registos de uma entrada no motor. Vazios (`Nil`) fora do que está em uso.
///
/// PORQUÊ um conjunto que se reutiliza: um `xs.map(f)` entra no motor uma vez por elemento.
pub(crate) struct Regs(Vec<Value>);

thread_local! {
    static POOL: RefCell<Vec<Vec<Value>>> = const { RefCell::new(Vec::new()) };
}

/// Um bloco maior do que isto (recursão funda) não se guarda.
const KEEP: usize = 4096;

impl Regs {
    /// `#[inline(never)]`: uma corrotina pode mudar de thread entre chamadas (ver `task_ctx::current`).
    #[inline(never)]
    pub(crate) fn new() -> Regs {
        Regs(POOL.try_with(|p| p.borrow_mut().pop()).ok().flatten().unwrap_or_default())
    }

    #[inline]
    pub(crate) fn set(&mut self, i: usize, v: Value) {
        if self.0.len() <= i {
            self.0.resize(i + 1, Value::Nil);
        }
        self.0[i] = v;
    }

    #[inline]
    fn grow(&mut self, need: usize) {
        if self.0.len() < need {
            self.0.resize(need + need / 2, Value::Nil);
        }
    }
}

impl Drop for Regs {
    #[inline(never)]
    fn drop(&mut self) {
        // Depois de um erro ainda há valores. Largam-se antes de tocar no `POOL`: o fim de um deles
        // pode voltar a entrar aqui.
        clear(&mut self.0);
        if self.0.len() <= KEEP {
            let regs = std::mem::take(&mut self.0);
            let _ = POOL.try_with(|p| {
                let mut p = p.borrow_mut();
                if p.len() < 8 {
                    p.push(regs);
                }
            });
        }
    }
}

// ── Execução ──

/// Uma chamada à espera do resultado de outra.
struct Frame {
    f: Rc<Closure>,
    pc: usize,
    base: usize,
    /// O registo que recebe o resultado.
    d: u16,
}

/// O que fazer quando se sai do frame actual.
enum Next {
    /// Chamar uma função compilada, com os argumentos a partir do registo `a`.
    Call { f: Rc<Closure>, a: usize, d: u16 },
    Return(Value),
}

/// Repõe a pilha de chamadas da tarefa, também quando a execução acaba num erro a meio de várias.
struct Unwind {
    frames: usize,
    depth: usize,
}

impl Drop for Unwind {
    fn drop(&mut self) {
        task_ctx::with(|t| {
            crate::profile::tick(t);
            t.frames.borrow_mut().truncate(self.frames);
            t.call_depth.set(self.depth);
        });
    }
}

/// Corre `f`, já com os argumentos nos primeiros registos. Quem chama já contou a chamada
/// (`eval::enter_call`).
pub(crate) fn run(f: Rc<Closure>, mut regs: Regs) -> EvalResult<Value> {
    let Some(c) = f.code.code.get() else {
        return Err(internal("running a function that was not compiled"));
    };
    regs.grow(usize::from(c.regs).max(f.params.len()));
    check_params(&f, c, &regs.0)?;
    let _unwind = task_ctx::with(|t| {
        crate::profile::tick(t);
        let mut frames = t.frames.borrow_mut();
        let u = Unwind { frames: frames.len(), depth: t.call_depth.get() };
        frames.push((f.name.clone(), 0, 0..0));
        u
    });
    exec(f, &mut regs)
}

#[inline]
fn check_params(f: &Closure, c: &Code, r: &[Value]) -> EvalResult<()> {
    match bad_param(f, c, r) {
        None => Ok(()),
        Some(e) => Err(e()),
    }
}

/// O primeiro parâmetro que não respeita a anotação, como erro por construir (a posição é a de quem chama).
#[inline]
fn bad_param<'a>(f: &'a Closure, c: &Code, r: &'a [Value]) -> Option<impl FnOnce() -> Control + 'a> {
    let sig = f.sig.as_deref()?;
    c.checks.iter().find_map(|&(reg, i)| {
        let (name, check) = &sig.params[usize::from(i)];
        let v = &r[usize::from(reg)];
        (!check.accepts(v)).then_some(move || eval::bad_arg(sig, *name, check, v))
    })
}

/// Escreve no frame da tarefa a posição da instrução antes de `pc`.
#[inline]
fn set_place(c: &Code, pc: usize) {
    let (line, span) = &c.places[usize::from(c.at[pc - 1])];
    eval::set_current_pos(*line, span);
}

/// Antes de uma operação que pode falhar ou sair do motor.
#[inline]
fn leave(c: &Code, pc: usize) -> EvalResult<()> {
    set_place(c, pc);
    crate::mem::check().map_err(|m| rt(Err_::E0585, m))
}

/// O que o avaliador faz em cada volta de um ciclo.
#[inline]
fn tick(c: &Code, pc: usize) -> EvalResult<()> {
    let due = task_ctx::with(|t| {
        crate::profile::tick(t);
        crate::conc::count_tick(t)
    });
    if due {
        set_place(c, pc);
        crate::conc::yield_now().map_err(native_err)?;
    }
    crate::mem::check().map_err(|m| {
        set_place(c, pc);
        rt(Err_::E0585, m)
    })
}

/// Entra numa função compilada: conta a chamada, cede a vez, verifica os argumentos (em `args`) e empilha
/// o frame, pela ordem do avaliador (`eval::enter_call` e `run_closure`).
#[inline]
fn enter(c: &Code, pc: usize, f: &Closure, args: &[Value]) -> EvalResult<()> {
    let bad = f.code.code.get().and_then(|code| bad_param(f, code, args));
    let (line, span) = &c.places[usize::from(c.at[pc - 1])];
    let (depth, due) = task_ctx::with(|t| {
        crate::profile::tick(t);
        let depth = t.call_depth.get() + 1;
        t.call_depth.set(depth);
        if depth > t.max_call_depth.get() {
            t.max_call_depth.set(depth);
        }
        let mut frames = t.frames.borrow_mut();
        if let Some(top) = frames.last_mut().filter(|_| *line != 0) {
            top.1 = *line;
            top.2 = span.clone();
        }
        let ok = depth <= eval::MAX_CALL_DEPTH;
        let due = ok && crate::conc::count_tick(t);
        if ok && !due && bad.is_none() {
            frames.push((f.name.clone(), 0, 0..0));
        }
        (depth, due)
    });
    if depth > eval::MAX_CALL_DEPTH {
        return Err(eval::too_deep());
    }
    if due {
        crate::conc::yield_now().map_err(native_err)?;
    }
    if let Some(e) = bad {
        return Err(e());
    }
    if due {
        task_ctx::with(|t| t.frames.borrow_mut().push((f.name.clone(), 0, 0..0)));
    }
    crate::mem::check().map_err(|m| rt(Err_::E0585, m))
}

/// Guarda `v` em `slot`. Um número não tem nada para largar, e perguntá-lo ao `Drop` geral era um quinto
/// do tempo de uma chamada.
#[inline(always)]
fn put(slot: &mut Value, v: Value) {
    let old = std::mem::replace(slot, v);
    if matches!(old, Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Nil) {
        std::mem::forget(old);
    }
}

fn clear(r: &mut [Value]) {
    r.iter_mut().for_each(|v| put(v, Value::Nil));
}

#[inline]
fn take(v: &mut Value) -> Value {
    std::mem::replace(v, Value::Nil)
}

fn take_all(r: &mut [Value]) -> Vec<Value> {
    r.iter_mut().map(take).collect()
}

fn exec(mut cur: Rc<Closure>, regs: &mut Regs) -> EvalResult<Value> {
    let mut frames: Vec<Frame> = Vec::new();
    let mut base = 0usize;
    let mut pc = 0usize;
    loop {
        let next = run_frame(&cur, regs, base, &mut pc)?;
        match next {
            Next::Call { f, a, d } => {
                frames.push(Frame { f: std::mem::replace(&mut cur, f), pc, base, d });
                base += a;
                pc = 0;
            }
            Next::Return(v) => {
                let Some(fr) = frames.pop() else { return Ok(v) };
                task_ctx::with(|t| {
                    crate::profile::tick(t);
                    t.frames.borrow_mut().pop();
                    t.call_depth.set(t.call_depth.get().saturating_sub(1));
                });
                cur = fr.f;
                base = fr.base;
                pc = fr.pc;
                put(&mut regs.0[base + usize::from(fr.d)], v);
            }
        }
    }
}

/// Corre as instruções de `f` até ela chamar outra função compilada ou acabar.
#[inline(always)]
fn run_frame(f: &Rc<Closure>, regs: &mut Regs, base: usize, at: &mut usize) -> EvalResult<Next> {
    let Some(c) = f.code.code.get() else {
        return Err(internal("running a function that was not compiled"));
    };
    let c: &Code = c;
    let env = &f.env;
    let need = base + usize::from(c.regs);
    regs.grow(need);
    let r = &mut regs.0[base..need];
    let code = &c.code[..];
    let mut pc = *at;

    macro_rules! r {
        ($i:expr) => {
            r[usize::from($i)]
        };
    }
    /// Antes de sair do motor.
    macro_rules! leave {
        () => {
            leave(c, pc)?
        };
    }
    macro_rules! jump {
        ($to:expr) => {
            pc = pc.wrapping_add_signed($to as isize)
        };
    }
    macro_rules! bin {
        ($o:ident, $d:expr, $a:expr, $b:expr) => {{
            let v = match $o::fast(&r!($a), $b) {
                Some(v) => v,
                None => {
                    set_place(c, pc);
                    slow(&$o::OP, &r!($a), $b)?
                }
            };
            put(&mut r!($d), v);
        }};
    }
    macro_rules! branch {
        ($o:ident, $a:expr, $b:expr, $to:expr) => {{
            let v = match $o::fast(&r!($a), $b) {
                Some(v) => v,
                None => {
                    set_place(c, pc);
                    slow(&$o::OP, &r!($a), $b)?
                }
            };
            match v {
                Value::Bool(true) => {}
                Value::Bool(false) => jump!($to),
                v => return Err(eval::not_bool(&v)),
            }
        }};
    }
    /// Chama `$f` com os argumentos em `$a..$a+$n`: sem usar a pilha do Rust, se estiver compilada.
    macro_rules! call {
        ($f:expr, $a:expr, $n:expr, $d:expr) => {{
            let (f, a, n): (Value, usize, usize) = ($f, $a, $n);
            match f {
                Value::Closure(g) if n == g.params.len() && !matches!(r[a..a + n].last(), Some(Value::KwArgs(_))) && ready(&g) => {
                    enter(c, pc, &g, &r[a..a + n])?;
                    *at = pc;
                    return Ok(Next::Call { f: g, a, d: $d });
                }
                f => {
                    leave!();
                    let args = take_all(&mut r[a..a + n]);
                    r!($d) = eval::call(f, args)?;
                }
            }
        }};
    }

    loop {
        let i = code[pc];
        pc += 1;
        match i {
            I::Const { d, k } => put(&mut r!(d), copy(&c.consts[usize::from(k)])),
            I::Move { d, a } => {
                let v = copy(&r!(a));
                put(&mut r!(d), v);
            }
            I::Take { d, a } => {
                let v = take(&mut r!(a));
                put(&mut r!(d), v);
            }
            I::Clear { a, n } => clear(&mut r[usize::from(a)..usize::from(a) + usize::from(n)]),
            I::GetName { d, k } => {
                let g = &c.names[usize::from(k)];
                r!(d) = match g.get(env) {
                    Some(v) => v,
                    None => {
                        set_place(c, pc);
                        return Err(eval::ident_not_defined(&g.name));
                    }
                };
            }
            I::SetName { a, k } => {
                let v = take(&mut r!(a));
                let name = c.names[usize::from(k)].name;
                leave!();
                if !crate::env::assign(env, name, v) {
                    return Err(eval::not_declared(&name));
                }
            }
            I::Add { d, a, b } => bin!(OpAdd, d, a, &r!(b)),
            I::AddK { d, a, k } => bin!(OpAdd, d, a, &c.consts[usize::from(k)]),
            I::Sub { d, a, b } => bin!(OpSub, d, a, &r!(b)),
            I::SubK { d, a, k } => bin!(OpSub, d, a, &c.consts[usize::from(k)]),
            I::Mul { d, a, b } => bin!(OpMul, d, a, &r!(b)),
            I::MulK { d, a, k } => bin!(OpMul, d, a, &c.consts[usize::from(k)]),
            I::Div { d, a, b } => bin!(OpDiv, d, a, &r!(b)),
            I::DivK { d, a, k } => bin!(OpDiv, d, a, &c.consts[usize::from(k)]),
            I::Mod { d, a, b } => bin!(OpMod, d, a, &r!(b)),
            I::ModK { d, a, k } => bin!(OpMod, d, a, &c.consts[usize::from(k)]),
            I::Bin { op, d, a, b } => {
                set_place(c, pc);
                r!(d) = slow(op.get(), &r!(a), &r!(b))?;
            }
            I::Unary { neg, d, a } => {
                r!(d) = match (neg, &r!(a)) {
                    (true, Value::Float(f)) => Value::Float(-f),
                    (false, Value::Bool(b)) => Value::Bool(!b),
                    (_, v) => {
                        set_place(c, pc);
                        eval::apply_unop(if neg { &UnOp::Neg } else { &UnOp::Not }, v.clone())?
                    }
                }
            }
            I::JEq { a, b, to } => branch!(OpEq, a, &r!(b), to),
            I::JEqK { a, k, to } => branch!(OpEq, a, &c.consts[usize::from(k)], to),
            I::JNe { a, b, to } => branch!(OpNe, a, &r!(b), to),
            I::JNeK { a, k, to } => branch!(OpNe, a, &c.consts[usize::from(k)], to),
            I::JLt { a, b, to } => branch!(OpLt, a, &r!(b), to),
            I::JLtK { a, k, to } => branch!(OpLt, a, &c.consts[usize::from(k)], to),
            I::JGt { a, b, to } => branch!(OpGt, a, &r!(b), to),
            I::JGtK { a, k, to } => branch!(OpGt, a, &c.consts[usize::from(k)], to),
            I::JLe { a, b, to } => branch!(OpLe, a, &r!(b), to),
            I::JLeK { a, k, to } => branch!(OpLe, a, &c.consts[usize::from(k)], to),
            I::JGe { a, b, to } => branch!(OpGe, a, &r!(b), to),
            I::JGeK { a, k, to } => branch!(OpGe, a, &c.consts[usize::from(k)], to),
            I::JF { a, to } => match &r!(a) {
                Value::Bool(true) => {}
                Value::Bool(false) => jump!(to),
                v => {
                    set_place(c, pc);
                    return Err(eval::not_bool(v));
                }
            },
            I::JNil { a, to } => {
                if matches!(r!(a), Value::Nil) {
                    jump!(to);
                }
            }
            I::Short { or, a, to } => {
                if matches!(r!(a), Value::Bool(b) if b == or) {
                    jump!(to);
                }
            }
            I::Jmp { to } => jump!(to),
            I::Tick => tick(c, pc)?,
            I::CheckInt { a, role } => {
                if !matches!(r!(a), Value::Int(_)) {
                    set_place(c, pc);
                    eval::int_or(take(&mut r!(a)), role)?;
                }
            }
            I::CheckBound { base, a } => {
                if !matches!(r!(a), Value::Int(_)) {
                    set_place(c, pc);
                    let role = if matches!(r!(base), Value::Bytes(_)) { eval::SLICE_BOUNDS } else { eval::RANGE_BOUNDS };
                    eval::int_or(take(&mut r!(a)), role)?;
                }
            }
            I::PastEnd { a } => {
                if let Value::Int(n) = r!(a) {
                    set_place(c, pc);
                    r!(a) = Value::Int(eval::past_end(n)?);
                }
            }
            I::RangeList { inclusive, d, a } => {
                leave!();
                let (Value::Int(lo), Value::Int(hi)) = (&r!(a), &r!(a + 1)) else { return Err(broken()) };
                r!(d) = eval::range_list(*lo, *hi, inclusive)?;
            }
            I::Slice { inclusive, d, a } => {
                leave!();
                let b = take(&mut r!(a));
                let (Value::Int(lo), Value::Int(hi)) = (&r!(a + 1), &r!(a + 2)) else { return Err(broken()) };
                r!(d) = match &b {
                    Value::Bytes(bs) => crate::bytes::index_range(bs, *lo, *hi, inclusive).map_err(native_err)?,
                    b => eval::index_value(b, &eval::range_list(*lo, *hi, inclusive)?)?,
                };
            }
            I::NextInt { a, to } => {
                let a = usize::from(a);
                match (&r[a], &r[a + 1]) {
                    (Value::Int(i), Value::Int(hi)) if i < hi => {
                        let i = *i;
                        tick(c, pc)?;
                        put(&mut r[a], Value::Int(i + 1));
                        put(&mut r[a + 2], Value::Int(i));
                    }
                    _ => jump!(to),
                }
            }
            I::ForPrep { a, vars } => {
                leave!();
                let a = usize::from(a);
                let it = take(&mut r[a + 1]);
                r[a + 1] = if streams(&it) {
                    it
                } else {
                    Value::List(Rc::new(RefCell::new(eval::for_items(it, usize::from(vars))?)))
                };
                r[a] = Value::Int(0);
            }
            I::NextItem { a, to } => {
                let a = usize::from(a);
                let Value::Int(n) = r[a] else { return Err(broken()) };
                let item = match &r[a + 1] {
                    // A cópia é só deste ciclo: cada elemento sai dela, e morre no fim da sua volta.
                    Value::List(xs) => {
                        let item = xs.borrow_mut().get_mut(n as usize).map(take);
                        if item.is_some() {
                            tick(c, pc)?;
                        }
                        item
                    }
                    it => {
                        leave!();
                        next_streamed(it, n)?
                    }
                };
                match item {
                    Some(v) => {
                        put(&mut r[a], Value::Int(n + 1));
                        put(&mut r[a + 2], v);
                    }
                    None => jump!(to),
                }
            }
            I::Unpack { who_let, a, n } => {
                set_place(c, pc);
                let a = usize::from(a);
                let who = if who_let { Unpack::Let } else { Unpack::For };
                let parts = eval::unpack(take(&mut r[a]), usize::from(n), who)?;
                for (slot, v) in r[a..].iter_mut().zip(parts) {
                    *slot = v;
                }
            }
            I::Index { d, a, b } => {
                let fast = match (&r!(a), &r!(b)) {
                    (Value::List(xs), Value::Int(n)) => usize::try_from(*n).ok().and_then(|n| xs.borrow().get(n).map(copy)),
                    _ => None,
                };
                let v = match fast {
                    Some(v) => v,
                    None => {
                        set_place(c, pc);
                        eval::index_value(&r!(a), &r!(b))?
                    }
                };
                put(&mut r!(d), v);
            }
            I::SetIndex { a, i, v } => {
                let v = take(&mut r!(v));
                // Só um valor sem referências dispensa o colector de ciclos.
                let slot = match (&r!(a), &r!(i), &v) {
                    (Value::List(xs), Value::Int(n), Value::Int(_) | Value::Float(_) | Value::Bool(_)) => {
                        usize::try_from(*n).ok().filter(|n| *n < xs.borrow().len()).map(|n| (xs, n))
                    }
                    _ => None,
                };
                match slot {
                    Some((xs, n)) => {
                        let old = std::mem::replace(&mut xs.borrow_mut()[n], v);
                        put(&mut { old }, Value::Nil);
                    }
                    None => {
                        leave!();
                        eval::set_index(r!(a).clone(), r!(i).clone(), v)?;
                    }
                }
            }
            I::GetField { d, a, k } => {
                let name = &c.texts[usize::from(k)];
                let fast = match &r!(a) {
                    Value::Struct { fields, .. } => fields.borrow().get(&**name).map(copy),
                    _ => None,
                };
                r!(d) = match fast {
                    Some(v) => v,
                    None => {
                        leave!();
                        eval::get_field(&r!(a), name, env)?
                    }
                };
            }
            I::SetField { a, k, v } => {
                leave!();
                let v = take(&mut r!(v));
                eval::set_field(&r!(a), &c.texts[usize::from(k)], v, env)?;
            }
            I::ReadPlace { d, a, k } => {
                leave!();
                let (cur, setter) = eval::read_place(&r!(a), &c.texts[usize::from(k)], env)?;
                r!(d) = cur;
                r!(d + 1) = setter.unwrap_or(Value::Nil);
            }
            I::WritePlace { d, a, k } => {
                leave!();
                let setter = match take(&mut r!(d + 1)) {
                    Value::Nil => None,
                    s => Some(s),
                };
                let new = take(&mut r!(d));
                eval::write_place(&r!(a), &c.texts[usize::from(k)], setter, new)?;
            }
            I::ReadSlot { d, a, i } => {
                set_place(c, pc);
                let (cur, pos) = eval::read_slot(&r!(a), &r!(i))?;
                r!(d) = cur;
                r!(d + 1) = Value::Int(pos as i64);
            }
            I::WriteSlot { d, a, i } => {
                leave!();
                let Value::Int(pos) = r!(d + 1) else { return Err(broken()) };
                let new = take(&mut r!(d));
                eval::write_slot(&r!(a), &r!(i), pos as usize, new)?;
            }
            I::List { d, a, n } => {
                let a = usize::from(a);
                r!(d) = Value::List(Rc::new(RefCell::new(take_all(&mut r[a..a + usize::from(n)]))));
            }
            I::Set { d, a, n } => {
                leave!();
                let a = usize::from(a);
                let mut set = crate::value::OrderedSet::new();
                for v in &mut r[a..a + usize::from(n)] {
                    set.insert(take(v));
                }
                r!(d) = Value::Set(Rc::new(RefCell::new(set)));
            }
            I::Tuple { d, a, n } => {
                let a = usize::from(a);
                r!(d) = Value::Tuple(Rc::new(take_all(&mut r[a..a + usize::from(n)])));
            }
            I::CheckKey { a } => {
                if !matches!(r!(a), Value::Str(_)) {
                    set_place(c, pc);
                    eval::map_key(&r!(a))?;
                }
            }
            I::Map { d, a, n } => {
                leave!();
                let a = usize::from(a);
                let mut map = crate::value::OrderedMap::with_capacity(usize::from(n));
                for kv in r[a..a + 2 * usize::from(n)].chunks_exact_mut(2) {
                    let v = take(&mut kv[1]);
                    map.insert(eval::map_key(&take(&mut kv[0]))?, v);
                }
                r!(d) = Value::Map(Rc::new(RefCell::new(map)));
            }
            I::Struct { d, a, k } => {
                leave!();
                let (name, fields) = &c.structs[usize::from(k)];
                let map = fields.iter().cloned().zip(r[usize::from(a)..].iter_mut().map(take)).collect();
                r!(d) = eval::make_struct(name, fields.iter().map(String::as_str), map, env)?;
            }
            I::Interp { d, a, k } => {
                leave!();
                let mut out = String::new();
                let mut vals = r[usize::from(a)..].iter_mut();
                for part in &c.interps[usize::from(k)] {
                    match part {
                        Some(t) => out.push_str(t),
                        None => {
                            if let Some(v) = vals.next() {
                                out.push_str(&display(&take(v)));
                            }
                        }
                    }
                }
                r!(d) = Value::Str(Rc::new(out));
            }
            I::Contains { d, a, b } => {
                leave!();
                r!(d) = eval::contains(&r!(a), r!(b).clone(), env)?;
            }
            I::KwArgs { a, k } => {
                let names = &c.kwargs[usize::from(k)];
                let vals = names.iter().cloned().zip(r[usize::from(a)..].iter_mut().map(take)).collect();
                r!(a) = Value::KwArgs(Rc::new(vals));
            }
            I::CallName { n, d, a, k } => {
                let g = &c.names[usize::from(k)];
                let Some(f) = g.get(env) else {
                    set_place(c, pc);
                    return Err(eval::ident_not_defined(&g.name));
                };
                call!(f, usize::from(a), usize::from(n), d);
            }
            I::Call { n, d, a, f } => {
                let f = r!(f).clone();
                call!(f, usize::from(a), usize::from(n), d);
            }
            I::Method { n, d, a, k } => {
                leave!();
                let (a, n) = (usize::from(a), usize::from(n));
                let (recv, args) = match r[a..=a + n].split_first() {
                    Some(x) => x,
                    None => return Err(broken()),
                };
                match eval::find_callee(recv, &c.texts[usize::from(k)], args, env)? {
                    Callee::Done(v) => {
                        clear(&mut r[a..=a + n]);
                        r!(d) = v;
                    }
                    Callee::Method(m) => call!(m, a, n + 1, d),
                    Callee::Member(f) => {
                        // O módulo sai da frente dos argumentos.
                        r[a] = Value::Nil;
                        r[a..=a + n].rotate_left(1);
                        call!(f, a, n, d)
                    }
                }
            }
            I::Try { d, a } => match take(&mut r!(a)) {
                Value::Result(true, v) => r!(d) = Rc::try_unwrap(v).unwrap_or_else(|v| (*v).clone()),
                e @ Value::Result(false, _) => {
                    let v = finish(f, c, pc, r, e)?;
                    return Ok(Next::Return(v));
                }
                v => {
                    set_place(c, pc);
                    return Err(eval::try_on(&v));
                }
            },
            I::TryOr { a, to } => {
                if !matches!(r!(a), Value::Result(false, _)) {
                    jump!(to);
                }
            }
            I::Match { a, k, to } => {
                let (p, first) = &c.patterns[usize::from(k)];
                match eval::pattern_match(p, &r!(a)) {
                    Some(binds) => {
                        for (slot, (_, v)) in r[usize::from(*first)..].iter_mut().zip(binds) {
                            *slot = v;
                        }
                    }
                    None => jump!(to),
                }
            }
            I::NoArm => {
                set_place(c, pc);
                return Err(eval::no_arm());
            }
            I::CheckLet { a, k } => {
                let (name, check) = &c.lets[usize::from(k)];
                if !check.accepts(&r!(a)) {
                    set_place(c, pc);
                    return Err(eval::bad_let(name, check, &r!(a)));
                }
            }
            I::MakeChan { cap, d, a } => {
                leave!();
                r!(d) = eval::make_chan(cap.then_some(&r!(a)))?;
            }
            I::Recv { d, a } => {
                leave!();
                r!(d) = crate::conc::recv(&r!(a)).map_err(native_err)?;
            }
            I::Send { a, b } => {
                leave!();
                crate::conc::send(&r!(a), &r!(b)).map_err(native_err)?;
            }
            I::Ret { a } => {
                let v = take(&mut r!(a));
                let v = finish(f, c, pc, r, v)?;
                return Ok(Next::Return(v));
            }
            I::RetNil => {
                let v = finish(f, c, pc, r, Value::Nil)?;
                return Ok(Next::Return(v));
            }
        }
    }
}

/// O fim de uma chamada: larga o que a função tinha e verifica o que ela devolve.
#[inline]
fn finish(f: &Closure, c: &Code, pc: usize, r: &mut [Value], v: Value) -> EvalResult<Value> {
    clear(r);
    if let Some((sig, check)) = f.sig.as_deref().and_then(|s| Some((s, s.ret.as_ref()?))) {
        if !check.accepts(&v) {
            set_place(c, pc);
            return Err(eval::bad_ret(sig, check, &v));
        }
    }
    Ok(v)
}

/// Se um `for` puxa os elementos um a um, em vez de os copiar no início.
fn streams(v: &Value) -> bool {
    match v {
        Value::Channel(_) | Value::Bytes(_) => true,
        Value::Object { type_name, .. } => matches!(type_name.as_str(), "Queue" | "Iter"),
        _ => false,
    }
}

#[inline(never)]
fn next_streamed(it: &Value, n: i64) -> EvalResult<Option<Value>> {
    let item = match it {
        Value::Bytes(b) => b.get(n as usize).map(|x| Value::Int(i64::from(*x))),
        Value::Object { type_name, data } if type_name.as_str() == "Iter" => crate::fp::for_next(data).map_err(native_err)?,
        // Um canal cede a vez ao receber.
        chan => return crate::conc::recv_opt(chan).map_err(native_err),
    };
    if item.is_some() {
        crate::conc::maybe_yield().map_err(native_err)?;
    }
    Ok(item)
}

/// O compilador garante os tipos dos registos de controlo; se falhar é um erro, nunca um pânico.
#[cold]
#[inline(never)]
fn broken() -> Control {
    internal("a bytecode register has the wrong type")
}

/// Um erro do motor, e não do programa: o código dos pânicos apanhados pelo driver (E0500).
#[cold]
#[inline(never)]
fn internal(what: &str) -> Control {
    match rt(Err_::E0531, format!("internal: {what}")) {
        Control::Error(mut e) => {
            e.code = "E0500".to_string();
            Control::Error(e)
        }
        c => c,
    }
}

#[cfg(test)]
mod tests;
