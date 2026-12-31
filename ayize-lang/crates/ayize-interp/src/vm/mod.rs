//! O motor de bytecode (LE-016, passo 4).
//!
//! Todas as funções correm aqui, compiladas na primeira chamada. As operações sobre valores estão em `eval`
//! (`eval::index_value`, …), que o runtime nativo também usa: os erros e as mensagens não se escrevem duas
//! vezes. Aqui só há código próprio para os caminhos rápidos.
//!
//! Cada variável local tem um registo fixo no frame, e uma chamada entre funções compiladas não usa a
//! pilha do Rust. Antes de qualquer operação que possa falhar ou sair do motor, guarda-se a posição para o
//! traceback e verifica-se o `AYIZE_MEMLIMIT`.

mod compile;
mod kept;
mod last_use;
pub(crate) use compile::reuse;
pub(crate) mod ops;

use crate::codes::Code as Err_;
use crate::env::Env;
use crate::eval::{self, native_err, rt, Callee, Control, EvalResult, Unpack};
use crate::task_ctx;
use crate::typing::Sig;
use crate::value::{display, Closure, Value};
use ayize_lexer::Span;
use ayize_parser::ast::{BinOp, Pattern, UnOp};
use ayize_parser::name::Name;
use ops::*;

/// Um pedaço de uma string interpolada: texto, ou o valor seguinte (com o formato de
/// `${x:.2f}`, se o tiver).
pub(crate) enum Piece {
    Text(String),
    Val(Option<ayize_parser::fmtspec::FormatSpec>),
}
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

/// Um operador sem instrução própria, num byte.
#[derive(Clone, Copy)]
pub(crate) struct Bop(u8);

const OPS: [BinOp; 22] = [
    BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Mod, BinOp::MatMul, BinOp::Pow, BinOp::Eq, BinOp::Ne,
    BinOp::Lt, BinOp::Gt, BinOp::Le, BinOp::Ge, BinOp::And, BinOp::Or, BinOp::Pipe, BinOp::In,
    BinOp::BitAnd, BinOp::BitOr, BinOp::BitXor, BinOp::Shl, BinOp::Shr,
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
/// morre assim que a operação que o usa acaba.
#[derive(Clone, Copy)]
pub(crate) enum I {
    Const { d: u16, k: u16 },
    /// Copia uma variável.
    Move { d: u16, a: u16 },
    /// Tira o valor de um temporário.
    Take { d: u16, a: u16 },
    /// A última leitura de uma variável: um contentor sai dela, o resto copia-se.
    Last { d: u16, a: u16 },
    Clear { a: u16, n: u16 },
    GetName { d: u16, k: u16 },
    SetName { a: u16, k: u16 },
    /// Uma soma em que `a` não volta a ser lido: uma lista só dele cresce no sítio.
    AddOwn { d: u16, a: u16, b: u16 },
    Add { d: u16, a: u16, b: u16 }, AddK { d: u16, a: u16, k: u16 },
    Sub { d: u16, a: u16, b: u16 }, SubK { d: u16, a: u16, k: u16 },
    Mul { d: u16, a: u16, b: u16 }, MulK { d: u16, a: u16, k: u16 },
    Div { d: u16, a: u16, b: u16 }, DivK { d: u16, a: u16, k: u16 },
    Mod { d: u16, a: u16, b: u16 }, ModK { d: u16, a: u16, k: u16 },
    Bin { op: Bop, d: u16, a: u16, b: u16 },
    Unary { neg: bool, d: u16, a: u16 },
    BitNot { d: u16, a: u16 },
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
    PastEnd { a: u16 },
    RangeList { inclusive: bool, d: u16, a: u16 },
    /// `a[…]` com os componentes de `subscripts[k]` nos registos a seguir a `a` (AEP-0047 §1).
    IndexN { d: u16, a: u16, k: u16 },
    /// `a[a+1 .. a+2]`; um limite `nil` é omisso (`xs[..b]`, `xs[a..]`).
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
    /// O `GetField` de um campo `_x`, que só se lê no módulo do tipo.
    GetPrivate { d: u16, a: u16, k: u16 },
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
    /// `P { ..base, campos }`: a base em `a`, os campos a seguir.
    StructFrom { d: u16, a: u16, k: u16 },
    /// `d[a] = a+1`, num mapa que se está a construir.
    Put { d: u16, a: u16 },
    Interp { d: u16, a: u16, k: u16 },
    Contains { d: u16, a: u16, b: u16 },
    KwArgs { a: u16, k: u16 },
    /// Chama o nome `k` com `n` argumentos.
    CallName { n: u8, d: u16, a: u16, k: u16 },
    Call { n: u8, d: u16, a: u16, f: u16 },
    /// `assert(cond, …)`: como `CallName`, mas a falha da função embutida mostra a condição `k`.
    Assert { n: u8, d: u16, a: u16, k: u16 },
    /// As mesmas chamadas em posição de cauda (AEP-0059): a função chamada toma o lugar desta. Se for nativa,
    /// o resultado fica em `d`, e segue-se o `Ret` de sempre.
    TailName { n: u8, d: u16, a: u16, k: u16 },
    TailCall { n: u8, d: u16, a: u16, f: u16 },
    TailMethod { n: u8, d: u16, a: u16, k: u16 },
    /// O `Method` a seguir, se for `with`, `without` ou `with_all` de um contentor. Se o fez, salta-o.
    Update { n: u8, d: u16, a: u16, k: u16 },
    /// Chama o método `k` do valor em `a`, com `n` argumentos a seguir.
    Method { n: u8, d: u16, a: u16, k: u16 },
    /// `?`: o valor de um `Ok`, ou sai da função com o `Err`.
    Try { d: u16, a: u16 },
    /// O `?` com `defer` por correr: um `Err` sai como um erro, até à rede deles.
    TryRaise { d: u16, a: u16 },
    /// Salta se `a` não for um `Err`.
    TryOr { a: u16, to: i16 },
    /// Abre um escopo dentro do actual, para as variáveis que as closures usam.
    Open,
    Close,
    /// Move `a` para a variável `k` do escopo actual.
    Bind { a: u16, k: u16 },
    /// Lê e escreve a variável `k` do escopo número `s` do frame.
    GetOwn { d: u16, s: u16, k: u16 },
    SetOwn { a: u16, s: u16, k: u16 },
    Lambda { d: u16, k: u16 },
    /// A função que está a correr.
    Me { d: u16 },
    /// `Tipo.metodo`, ou um campo: o texto é `Tipo.nome`.
    GetMember { d: u16, a: u16, k: u16 },
    /// `spawn go`: lança a closure do sítio `k`.
    Go { d: u16, k: u16 },
    /// Lança a função de topo `k` com `n` argumentos.
    Spawn { n: u8, a: u16, k: u16 },
    SpawnTask { n: u8, d: u16, a: u16, k: u16 },
    /// O mesmo para `spawn m.f(args)`: o módulo está em `a`, e os `n` argumentos a seguir.
    SpawnIn { n: u8, a: u16, k: u16 },
    SpawnTaskIn { n: u8, d: u16, a: u16, k: u16 },
    /// Os canais e os valores estão a partir de `a`; o que se recebeu fica em `v`.
    Select { a: u16, v: u16, k: u16 },
    /// Corre os `defer` em `to`, e volta.
    Defers { to: i16 },
    EndDefers,
    /// Como `ForPrep` e `NextItem`, mas de uma comprehension: não cede a vez.
    CompPrep { a: u16, pairs: bool },
    CompNext { a: u16, to: i16 },
    /// Move `a` para o fim da lista `d`.
    Push { d: u16, a: u16 },
    /// Uma cópia da lista `k` das constantes.
    CopyList { d: u16, k: u16 },
    /// Transforma a lista `a`, com os elementos de um literal grande.
    Pack { what: Pack, d: u16, a: u16 },
    /// Uma expressão de IA: o modelo está em `a`, e o que se lhe dá a seguir.
    Ai { what: Ai, d: u16, a: u16 },
    /// Um erro que só existe se o programa chegar aqui.
    Fail { k: u16 },
    /// Vai para a instrução `to`.
    Far { to: u32 },
    /// O depurador pode parar antes do statement que aqui começa.
    Stmt,
    Match { a: u16, k: u16, to: i16 },
    NoArm,
    /// Desfaz `a` com o padrão `k`, que tem de casar: é o `Match` de fora de um `match`.
    Fit { a: u16, k: u16 },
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
            | I::NextItem { to, .. } | I::Match { to, .. } | I::TryOr { to, .. } | I::Defers { to }
            | I::CompNext { to, .. } => Some(to),
            _ => None,
        }
    }
}

/// O `decimal` que vale um literal, ou porque não cabe em nenhum.
type Exact = Result<Value, (Err_, String)>;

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
    interps: Vec<Vec<Piece>>,
    /// Os componentes de cada `t[i, a..b]`: `None` = uma posição (um registo), `Some(inclusive)`
    /// = uma fatia (dois registos, `nil` no limite omisso).
    pub(crate) subscripts: Vec<Vec<Option<bool>>>,
    kwargs: Vec<Vec<String>>,
    structs: Vec<(String, Vec<String>)>,
    /// A etiqueta do módulo a que o código pertence (`env::home`). Só se preenche se houver um `GetPrivate`.
    home: String,
    /// O padrão, o primeiro registo das ligações dele, e se casar é a última leitura do valor (um braço com
    /// guarda ainda pode passar o valor ao seguinte).
    patterns: Vec<(Pattern, u16, bool)>,
    lets: Vec<(Name, Rc<crate::typing::Check>)>,
    /// Os parâmetros anotados: `(registo, índice em `Sig::params`)`.
    checks: Vec<(u16, u16)>,
    sites: Vec<Site>,
    selects: Vec<Select>,
    asserts: Vec<Condition>,
    fails: Vec<(Err_, std::borrow::Cow<'static, str>)>,
    /// As operações com um literal: `(instrução, 1 = o da esquerda, 2 = o da direita)`. Se o outro operando for
    /// um `u8`, o literal também o é. Só se procura aqui quando a conta não é entre dois `int` ou dois `float`.
    lits: Vec<(usize, u8)>,
    /// As chamadas com literais: `(instrução, um bit por argumento)`.
    lit_args: Vec<(usize, u64)>,
    /// Os literais que não são um inteiro, em base 10: `(instrução, argumento, valor)`, por ordem. Um operando é o
    /// argumento 0, porque só um dos lados é literal.
    exacts: Vec<(usize, usize, Exact)>,
    /// Não é o corpo de uma função (ver [`run_top`]).
    top: bool,
    /// As redes: o que fazer a um erro quando há `defer` por correr. A número `n` está em `n - 1`.
    pads: Vec<Pad>,
    /// Que rede vale a partir de cada instrução: `(instrução, rede)`, por ordem; 0 = nenhuma.
    guards: Vec<(usize, u16)>,
    regs: u16,
}

impl Code {
    /// Os lados da instrução antes de `pc` que são literais (ver `lits`).
    fn literals(&self, pc: usize) -> u8 {
        self.lits.binary_search_by_key(&(pc - 1), |l| l.0).map_or(0, |i| self.lits[i].1)
    }

    /// O `decimal` que vale o literal `slot` da instrução antes de `pc`, se não for um inteiro.
    fn exact(&self, pc: usize, slot: usize) -> Option<EvalResult<Value>> {
        let i = self.exacts.binary_search_by_key(&(pc - 1, slot), |e| (e.0, e.1)).ok()?;
        Some(self.exacts[i].2.clone().map_err(|(code, m)| eval::rt(code, m)))
    }

    fn literal_args(&self, pc: usize) -> u64 {
        self.lit_args.binary_search_by_key(&(pc - 1), |l| l.0).map_or(0, |i| self.lit_args[i].1)
    }

    /// A rede da instrução `at`.
    fn pad(&self, at: usize) -> Option<&Pad> {
        let n = self.guards.partition_point(|g| g.0 <= at);
        let id = self.guards.get(n.checked_sub(1)?)?.1;
        self.pads.get(usize::from(id).checked_sub(1)?)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Pack {
    Set,
    Tuple,
    Map,
}

#[derive(Clone, Copy)]
pub(crate) enum Ai {
    Train,
    /// Com o método que o tipo declarado do modelo manda chamar.
    Infer(Option<ayize_parser::model::Verb>),
    Embed,
}

/// A condição de um `assert`.
struct Condition {
    /// O índice de `assert` em `Code::names`: o programa pode ter uma função com esse nome.
    name: u16,
    text: Box<str>,
    /// Numa comparação: o operador, e os registos dos dois lados.
    sides: Option<(Bop, u16, u16)>,
}

/// Um sítio do programa onde se cria uma closure. O código é o mesmo para todas as que lá nascem.
struct Site {
    name: Rc<str>,
    params: std::sync::Arc<[Name]>,
    body: std::sync::Arc<ayize_parser::ast::Block>,
    sig: Option<std::sync::Arc<crate::typing::Sig>>,
    /// Ver [`Slot::me`].
    me: Option<Name>,
    code: Rc<Slot>,
}

impl Site {
    fn closure(&self, env: &Env) -> Value {
        Value::Closure(Rc::new(Closure {
            name: self.name.clone(),
            params: self.params.clone(),
            body: self.body.clone(),
            env: env.clone(),
            sig: self.sig.clone(),
            code: Slot { site: Some(self.code.clone()), me: self.me, ..Slot::default() },
        }))
    }
}

struct Select {
    /// Para cada caso, se envia (e então o valor está a seguir ao canal).
    sends: Vec<bool>,
    default: bool,
    /// Onde começa o corpo de cada caso, e no fim o do `default`.
    to: Vec<usize>,
}

struct Pad {
    entry: usize,
    /// O que está daqui para cima é dos blocos de dentro, que já acabaram.
    from: u16,
    /// Quantos escopos ficam.
    scopes: u16,
    /// Foi um `defer` que falhou: os outros correm na mesma.
    failed: bool,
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
                v if crate::num::callable(v).is_some() => Seen::Plain(v.clone()),
                Value::Native(_) | Value::NativeFn(_) | Value::Int(_) | Value::Float(_) | Value::Num(..) | Value::Bool(_) | Value::Nil => {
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

/// O código de uma closure.
#[derive(Default)]
pub(crate) struct Slot {
    code: OnceCell<Rc<Code>>,
    /// Numa closure criada pelo bytecode: o que as do mesmo sítio partilham.
    ///
    /// PORQUÊ: uma lambda dentro de um ciclo é outra closure em cada volta, e cada uma pagava a compilação.
    /// Pode partilhar-se porque o código não depende do escopo dela.
    site: Option<Rc<Slot>>,
    /// O nome com que uma `fn` local se chama a si própria. Lê-se do frame, e não do ambiente capturado:
    /// senão cada `fn` local era um ciclo de referências.
    pub(crate) me: Option<Name>,
    /// Num método: o código dele quando `self` já está ligado ([`eval::bind_method`]).
    bound: OnceCell<Rc<Slot>>,
}

impl Slot {
    pub(crate) fn named(me: Option<Name>) -> Slot {
        Slot { me, ..Slot::default() }
    }

    /// O de um método com `self` já ligado, que partilha o código com os outros.
    pub(crate) fn of_bound(method: &Slot) -> Slot {
        Slot { site: Some(method.bound.get_or_init(Rc::default).clone()), ..Slot::default() }
    }
}

/// Compila `c`, se ainda não o foi.
#[inline]
fn prepare(c: &Closure) -> EvalResult<()> {
    if c.code.code.get().is_some() {
        return Ok(());
    }
    compile_now(c)
}

#[inline(never)]
fn compile_now(c: &Closure) -> EvalResult<()> {
    let slot = c.code.site.as_deref().unwrap_or(&c.code);
    let code = match slot.code.get() {
        Some(code) => code.clone(),
        None => {
            let code = Rc::new(compile::compile(c, false).map_err(too_large)?);
            let _ = slot.code.set(code.clone());
            code
        }
    };
    let _ = c.code.code.set(code); // já lá está, se não houver sítio
    Ok(())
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
    /// Onde começam os escopos dele em `Side::scopes`.
    scopes: usize,
}

/// O que os frames de uma entrada no motor têm além dos registos.
#[derive(Default)]
struct Side {
    scopes: Vec<Env>,
    /// Um escopo largado, para o próximo: um ciclo abre um por volta.
    spare: Option<Env>,
    /// Os `defer` que estão a correr.
    defers: Vec<Running>,
    /// Os retornos por verificar das funções que saíram pela cauda, da mais antiga para a mais recente: o
    /// resultado de quem lhes tomou o lugar também tem de lhes servir (AEP-0059). Com cada uma, quantos frames
    /// há por baixo do dela: assim uma chamada normal não tem nada para guardar nem repor.
    owed: Vec<(usize, std::sync::Arc<Sig>)>,
}

/// Os `defer` de um bloco, enquanto correm.
struct Running {
    /// O erro que os fez correr (`None`: o bloco acabou bem).
    cause: Option<Control>,
    /// O primeiro erro de um deles.
    failed: Option<Control>,
    /// Para onde se volta.
    back: usize,
    _guard: Option<crate::conc::Deferring>,
}

impl Side {
    /// `f` dá o lugar a `g`: o que se verificava no retorno dela fica por verificar, se `g` não o verificar já.
    fn owe(&mut self, depth: usize, f: &Closure, g: &Closure) {
        let Some((sig, ret)) = f.sig.as_ref().and_then(|s| Some((s, s.ret.as_ref()?))) else { return };
        if g.sig.as_ref().is_some_and(|s| std::sync::Arc::ptr_eq(s, sig) || s.ret.as_ref() == Some(ret)) {
            return;
        }
        // Uma só por função, e a ordem é a da última vez que cada uma correu: a memória não cresce com a cadeia.
        let same = |s: &std::sync::Arc<Sig>| std::sync::Arc::ptr_eq(s, sig) || s.fn_name == sig.fn_name && s.ret == sig.ret;
        let own = self.owed.partition_point(|(d, _)| *d < depth);
        match self.owed[own..].iter().position(|(_, s)| same(s)) {
            Some(i) => self.owed[own + i..].rotate_left(1),
            None => self.owed.push((depth, sig.clone())),
        }
    }

    /// Confere o valor que `f` devolve com os retornos que o frame dela deve, do mais recente para o mais antigo.
    #[cold]
    #[inline(never)]
    fn settle(&mut self, depth: usize, f: &Closure, pc: usize, next: Next) -> EvalResult<Next> {
        let Next::Return(v) = &next else { return Ok(next) };
        for (_, sig) in self.owed.iter().rev().take_while(|(d, _)| *d == depth) {
            if let Some(check) = sig.ret.as_ref().filter(|check| !check.accepts(v)) {
                if let Some(c) = f.code.code.get() {
                    set_place(c, pc);
                }
                return Err(eval::bad_ret(sig, check, v));
            }
        }
        self.forget(depth);
        Ok(next)
    }

    /// O frame com `depth` por baixo acabou.
    fn forget(&mut self, depth: usize) {
        self.owed.truncate(self.owed.partition_point(|(d, _)| *d < depth));
    }

    /// Fica só com `n` escopos, do de dentro para o de fora.
    #[inline]
    fn keep(&mut self, n: usize) {
        while self.scopes.len() > n {
            self.close();
        }
    }

    fn close(&mut self) {
        if let Some(e) = self.scopes.pop() {
            if let Some(e) = crate::env::retire(e) {
                self.spare = Some(e);
            }
        }
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        self.keep(0);
    }
}

/// O que fazer quando se sai do frame actual.
enum Next {
    /// Chamar uma função compilada, com os argumentos a partir do registo `a`.
    Call { f: Rc<Closure>, a: usize, d: u16 },
    /// Como `Call`, mas `f`, com `n` argumentos, toma o lugar da função actual.
    Tail { f: Rc<Closure>, a: usize, n: usize },
    Return(Value),
    /// Continuar neste frame, noutra instrução.
    Goto,
}

/// Repõe a pilha de chamadas da tarefa, também quando a execução acaba num erro a meio de várias.
struct Unwind {
    frames: usize,
    depth: usize,
    /// Se o depurador também tem um frame desta chamada.
    debug: bool,
}

impl Drop for Unwind {
    fn drop(&mut self) {
        task_ctx::with(|t| {
            crate::profile::tick(t);
            t.frames.borrow_mut().truncate(self.frames);
            t.call_depth.set(self.depth);
        });
        if self.debug {
            crate::debug::pop_frame();
        }
    }
}

/// Corre `body` no próprio escopo `env`, fora de qualquer função: uma entrada do REPL, um valor de topo ou uma
/// expressão do depurador. Um `return` acaba-o, e um `?` com um `Err` é um erro.
pub(crate) fn run_top(body: ayize_parser::ast::Block, env: &Env) -> EvalResult<Value> {
    let f = Closure {
        name: Rc::from(""),
        params: Vec::new().into(),
        body: std::sync::Arc::new(body),
        env: env.clone(),
        sig: None,
        code: Slot::default(),
    };
    let code = compile::compile(&f, true).map_err(too_large)?;
    let _ = f.code.code.set(Rc::new(code));
    exec(Rc::new(f), &mut Regs::new())
}

/// O valor de `e` em `env` (ver [`run_top`]).
pub fn eval_expr(e: &ayize_parser::ast::Expr, env: &Env) -> EvalResult<Value> {
    use ayize_parser::ast::{Spanned, Stmt};
    run_top(vec![Spanned::no_span(0, Stmt::Return(Some(e.clone())))].into(), env)
}

/// O programa não cabe nas tabelas de uma função (65 535 registos, constantes ou statements).
#[cold]
fn too_large(why: compile::Refused) -> Control {
    rt(Err_::E0616, format!("{why}: split it into smaller functions"))
}

/// As chamadas que passam por código nativo (o callback de um `map`) e voltam à VM, umas dentro das outras.
///
/// Uma chamada normal não gasta stack do sistema, mas estas gastam. Em WebAssembly a stack é a que o runtime
/// WASI der, e esgotá-la pára o módulo sem um erro da linguagem: conta-se, para o E0522 chegar primeiro. Com os
/// 512 KiB que o `wasmtime` dá por omissão, um `map` recursivo chegava aos 296 níveis.
#[cfg(target_family = "wasm")]
mod reentry {
    use super::{rt, EvalResult};
    use crate::codes::Code;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    const MAX: usize = 128;
    static DEPTH: AtomicUsize = AtomicUsize::new(0); // há uma só thread

    pub(super) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            DEPTH.fetch_sub(1, Relaxed);
        }
    }

    pub(super) fn enter() -> EvalResult<Guard> {
        let depth = DEPTH.fetch_add(1, Relaxed);
        let guard = Guard;
        if depth >= MAX {
            return Err(rt(
                Code::E0522,
                format!("recursion limit exceeded ({MAX} callbacks inside one another, the limit in WebAssembly); possible infinite recursion"),
            ));
        }
        Ok(guard)
    }
}

/// Corre `f`, já com os argumentos nos primeiros registos. Quem chama já contou a chamada
/// (`eval::enter_call`).
pub(crate) fn run(f: Rc<Closure>, mut regs: Regs) -> EvalResult<Value> {
    #[cfg(target_family = "wasm")]
    let _reentry = reentry::enter()?;
    prepare(&f)?;
    let Some(c) = f.code.code.get() else {
        return Err(internal("running a function that was not compiled"));
    };
    regs.grow(usize::from(c.regs).max(f.params.len()));
    check_params(&f, c, &regs.0)?;
    let debug = crate::debug::enabled() && crate::debug::push_frame(&f.name, &f.body);
    let _unwind = task_ctx::with(|t| {
        crate::profile::tick(t);
        let mut frames = t.frames.borrow_mut();
        let u = Unwind { frames: frames.len(), depth: t.call_depth.get(), debug };
        frames.push((f.name.clone(), 0, 0..0, 0));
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

/// O que se faz em cada volta de um ciclo: ceder a vez e verificar a memória.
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

/// Um argumento que é um literal toma o tipo de número que o parâmetro pede. O compilador já o fez quando sabia
/// qual era a função; aqui é o de uma closure ou de um método de um valor sem tipo conhecido.
#[cold]
#[inline(never)]
fn adapt_args(c: &Code, pc: usize, f: &Closure, args: &mut [Value], recv: usize) -> EvalResult<()> {
    let (bits, Some(sig), Some(code)) = (c.literal_args(pc), &f.sig, f.code.code.get()) else { return Ok(()) };
    for &(reg, i) in &code.checks {
        let Some(at) = usize::from(reg).checked_sub(recv).filter(|at| *at < 64 && bits >> at & 1 == 1) else { continue };
        let want = &sig.params[usize::from(i)].1;
        let like = |v: &Value| match crate::decimal::wanted(want) {
            true => c.exact(pc, at).or_else(|| crate::decimal::from_literal(v).map(Ok)),
            false => crate::num::adapt(v, want),
        };
        if let Some(v) = args.get(at + recv).and_then(like) {
            set_place(c, pc);
            args[at + recv] = v?;
        }
    }
    Ok(())
}

/// Entra numa função compilada: conta a chamada, cede a vez, verifica os argumentos (em `args`) e empilha
/// o frame, por esta ordem: é ela que decide que erro sai primeiro.
#[inline]
fn enter(c: &Code, pc: usize, f: &Closure, args: &mut [Value], recv: usize) -> EvalResult<()> {
    if f.code.code.get().is_some_and(|code| bad_param(f, code, args).is_some()) {
        adapt_args(c, pc, f, args, recv)?;
    }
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
            frames.push((f.name.clone(), 0, 0..0, 0));
        }
        (depth, due)
    });
    // Um erro aqui pode ter um `defer` à espera em quem chama: a chamada que não chegou a começar não conta.
    let refused = |e: Control| {
        task_ctx::with(|t| t.call_depth.set(depth - 1));
        e
    };
    if depth > eval::MAX_CALL_DEPTH {
        return Err(refused(too_deep_in(f)));
    }
    if due {
        crate::conc::yield_now().map_err(|e| refused(native_err(e)))?;
    }
    if let Some(e) = bad {
        return Err(refused(e()));
    }
    if due {
        task_ctx::with(|t| t.frames.borrow_mut().push((f.name.clone(), 0, 0..0, 0)));
    }
    if crate::debug::enabled() {
        crate::debug::push_frame(&f.name, &f.body);
    }
    crate::mem::check().map_err(|m| {
        let e = rt(Err_::E0585, m);
        pop_call();
        e
    })
}

/// O E0522 numa chamada a `f`. Se foi `f` a chamar-se a si própria, diz porque é que a pilha cresceu.
#[cold]
fn too_deep_in(f: &Closure) -> Control {
    let e = eval::too_deep();
    let direct = task_ctx::with(|t| t.frames.borrow().last().is_some_and(|top| top.0 == f.name));
    match kept::why(&f.name, &f.body).filter(|_| direct && !f.name.is_empty()) {
        Some(why) => e.with_context(&format!("this call to `{}` is not a tail call: {why}", f.name)),
        None => e,
    }
}

/// `f` toma o lugar da função que está a correr. Como [`enter`], mas a pilha não cresce, e por isso não há
/// limite de profundidade: conta como uma volta de um ciclo.
#[inline(never)]
fn enter_tail(c: &Code, pc: usize, f: &Closure, args: &mut [Value], recv: usize) -> EvalResult<()> {
    // Um argumento errado é um erro de quem chama, que ainda está na pilha.
    if f.code.code.get().is_some_and(|code| bad_param(f, code, args).is_some()) {
        adapt_args(c, pc, f, args, recv)?;
    }
    if let Some(e) = f.code.code.get().and_then(|code| bad_param(f, code, args)) {
        set_place(c, pc);
        return Err(e());
    }
    tick(c, pc)?;
    task_ctx::with(|t| {
        if let Some(top) = t.frames.borrow_mut().last_mut() {
            if !Rc::ptr_eq(&top.0, &f.name) {
                top.0 = f.name.clone();
            }
            (top.1, top.2) = (0, 0..0);
            top.3 = top.3.saturating_add(1);
        }
    });
    if crate::debug::enabled() && crate::conc::in_scheduler() {
        crate::debug::pop_frame();
        crate::debug::push_frame(&f.name, &f.body);
    }
    Ok(())
}

/// Guarda `v` em `slot`. Um número não tem nada para largar, e perguntá-lo ao `Drop` geral era um quinto
/// do tempo de uma chamada.
#[inline(always)]
fn put(slot: &mut Value, v: Value) {
    let old = std::mem::replace(slot, v);
    if matches!(old, Value::Int(_) | Value::Float(_) | Value::Num(..) | Value::Bool(_) | Value::Nil) {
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

/// A função que está a correr, e onde vai.
struct At {
    f: Rc<Closure>,
    pc: usize,
    base: usize,
    scopes: usize,
}

/// Um erro acaba com as funções da pilha, uma a uma, até a uma que tenha o que fazer com ele. À parte do
/// ciclo de [`exec`], que com isto lá dentro fica mais lento em cada chamada.
#[cold]
#[inline(never)]
fn unwind(mut e: Control, at: &mut At, frames: &mut Vec<Frame>, regs: &mut Regs, side: &mut Side) -> EvalResult<Next> {
    let mut end = regs.0.len();
    loop {
        let next = match recover(e, &at.f, &mut regs.0[at.base..], &mut at.pc, side, at.scopes) {
            Ok(next) => side.settle(frames.len(), &at.f, at.pc, next),
            Err(e) => Err(e),
        };
        e = match next {
            Ok(next) => return Ok(next),
            Err(same) => same,
        };
        // Esta função acabou: os `defer` de quem a chamou ainda podem ter de correr.
        let Some(fr) = frames.pop() else { return Err(e) };
        side.keep(at.scopes);
        side.forget(frames.len() + 1);
        // O que está por cima já foi limpo: limpá-lo em cada nível era quadrático.
        clear(&mut regs.0[at.base..end]);
        end = at.base;
        pop_call();
        *at = At { f: fr.f, pc: fr.pc, base: fr.base, scopes: fr.scopes };
    }
}

fn exec(mut cur: Rc<Closure>, regs: &mut Regs) -> EvalResult<Value> {
    let mut frames: Vec<Frame> = Vec::new();
    let mut side = Side::default();
    let (mut base, mut pc, mut scopes) = (0usize, 0usize, 0usize);
    macro_rules! unwind {
        ($e:expr) => {{
            let mut at = At { f: cur, pc, base, scopes };
            let next = unwind($e, &mut at, &mut frames, regs, &mut side)?;
            (cur, pc, base, scopes) = (at.f, at.pc, at.base, at.scopes);
            next
        }};
    }
    loop {
        let next = match run_frame(&cur, regs, base, &mut pc, &mut side, scopes) {
            Ok(next) if side.owed.is_empty() => next,
            Ok(next) => match side.settle(frames.len(), &cur, pc, next) {
                Ok(next) => next,
                Err(e) => unwind!(e),
            },
            Err(e) => unwind!(e),
        };
        match next {
            Next::Goto => {}
            Next::Call { f, a, d } => {
                frames.push(Frame { f: std::mem::replace(&mut cur, f), pc, base, d, scopes });
                base += a;
                pc = 0;
                scopes = side.scopes.len();
            }
            Next::Tail { f, a, n } => {
                side.owe(frames.len(), &cur, &f);
                side.keep(scopes);
                // Os argumentos vão para o início do frame, que nunca está depois deles.
                let r = &mut regs.0[base..];
                for i in 0..n {
                    let v = take(&mut r[a + i]);
                    put(&mut r[i], v);
                }
                let used = cur.code.code.get().map_or(n, |c| usize::from(c.regs));
                clear(&mut r[n..used.max(n)]);
                cur = f;
                pc = 0;
            }
            Next::Return(v) => {
                side.keep(scopes);
                let Some(fr) = frames.pop() else { return Ok(v) };
                pop_call();
                (cur, base, pc, scopes) = (fr.f, fr.base, fr.pc, fr.scopes);
                put(&mut regs.0[base + usize::from(fr.d)], v);
            }
        }
    }
}

/// O fim de uma chamada, na pilha da tarefa.
#[inline]
fn pop_call() {
    task_ctx::with(|t| {
        crate::profile::tick(t);
        t.frames.borrow_mut().pop();
        t.call_depth.set(t.call_depth.get().saturating_sub(1));
    });
    if crate::debug::enabled() && crate::conc::in_scheduler() {
        crate::debug::pop_frame();
    }
}

/// O que um erro na instrução antes de `pc` faz a esta função: corre os `defer` (se os houver, `Goto`), ou
/// acaba-a (o `Err` de um `?`). Se não for nenhum dos dois, o erro sobe.
#[cold]
#[inline(never)]
fn recover(e: Control, f: &Closure, r: &mut [Value], pc: &mut usize, side: &mut Side, scopes: usize) -> EvalResult<Next> {
    let Some(c) = f.code.code.get() else { return Err(e) };
    if let Some(pad) = c.pad(pc.saturating_sub(1)) {
        clear(&mut r[usize::from(pad.from)..]);
        side.keep(scopes + usize::from(pad.scopes));
        if pad.failed {
            if let Some(d) = side.defers.last_mut() {
                d.failed.get_or_insert(e);
            }
        } else {
            side.defers.push(Running { cause: Some(e), failed: None, back: 0, _guard: crate::conc::defer_guard() });
        }
        *pc = pad.entry;
        return Ok(Next::Goto);
    }
    match e {
        Control::Propagate(v) if !c.top => {
            let at = (*pc).max(1);
            finish(f, c, at, r, Value::Result(false, Rc::new(v))).map(Next::Return)
        }
        e => Err(e),
    }
}

/// Corre as instruções de `f` até ela chamar outra função compilada ou acabar.
#[inline(always)]
fn run_frame(f: &Rc<Closure>, regs: &mut Regs, base: usize, at: &mut usize, side: &mut Side, scopes: usize) -> EvalResult<Next> {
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
    /// Antes de um erro: a posição dele, e a instrução, para a rede dos `defer`.
    macro_rules! place {
        () => {{
            *at = pc;
            set_place(c, pc);
        }};
    }
    /// Antes de sair do motor.
    macro_rules! leave {
        () => {{
            *at = pc;
            leave(c, pc)?
        }};
    }
    /// O escopo actual.
    macro_rules! scope {
        () => {
            side.scopes[scopes..].last().unwrap_or(env)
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
                    place!();
                    slow(c, pc, &$o::OP, &r!($a), $b)?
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
                    place!();
                    slow(c, pc, &$o::OP, &r!($a), $b)?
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
        ($f:expr, $a:expr, $n:expr, $d:expr) => { call!($f, $a, $n, $d, 0) };
        // `$recv`: quantos registos há antes dos argumentos (o `self` de um método).
        ($f:expr, $a:expr, $n:expr, $d:expr, $recv:expr) => {{
            let (f, a, n): (Value, usize, usize) = ($f, $a, $n);
            match f {
                Value::Closure(g) if n == g.params.len() && !matches!(r[a..a + n].last(), Some(Value::KwArgs(_))) => {
                    *at = pc;
                    if g.code.code.get().is_none() {
                        place!();
                        prepare(&g)?;
                    }
                    enter(c, pc, &g, &mut r[a..a + n], $recv)?;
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

    /// Como `call!`, em posição de cauda.
    macro_rules! tail {
        ($f:expr, $a:expr, $n:expr, $d:expr, $recv:expr) => {{
            let (f, a, n): (Value, usize, usize) = ($f, $a, $n);
            match f {
                Value::Closure(g) if n == g.params.len() && !matches!(r[a..a + n].last(), Some(Value::KwArgs(_))) => {
                    *at = pc;
                    if g.code.code.get().is_none() {
                        place!();
                        prepare(&g)?;
                    }
                    enter_tail(c, pc, &g, &mut r[a..a + n], $recv)?;
                    return Ok(Next::Tail { f: g, a, n });
                }
                f => call!(f, a, n, $d, $recv),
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
            I::Last { d, a } => {
                let v = match &r!(a) {
                    Value::List(_) | Value::Map(_) | Value::Set(_) | Value::Struct { .. } | Value::Tuple(_) => take(&mut r!(a)),
                    v => copy(v),
                };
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
                        place!();
                        return Err(eval::ident_not_defined(&g.name));
                    }
                };
            }
            I::SetName { a, k } => {
                let mut v = take(&mut r!(a));
                let name = c.names[usize::from(k)].name;
                leave!();
                if c.literals(pc) != 0 {
                    // Numa closure não se sabe o tipo da variável de fora: é o do valor que lá está.
                    if let Some(old) = crate::env::get(env, name) {
                        let like = match old {
                            Value::Decimal(_) => c.exact(pc, 0).or_else(|| crate::decimal::from_literal(&v).map(Ok)),
                            old => crate::num::adapt(&v, &crate::num::check_of(&old)),
                        };
                        if let Some(like) = like {
                            v = like?;
                        }
                    }
                }
                if !crate::env::assign(env, name, v) {
                    return Err(eval::not_declared(&name));
                }
            }
            I::Add { d, a, b } => bin!(OpAdd, d, a, &r!(b)),
            I::AddOwn { d, a, b } => {
                let v = match OpAdd::fast(&r!(a), &r!(b)) {
                    Some(v) => v,
                    None if a != b && matches!((&r!(a), &r!(b)), (Value::List(_), Value::List(_))) => {
                        if crate::profile::on() {
                            place!();
                        }
                        let xs = take(&mut r!(a));
                        eval::concat(xs, &r!(b))
                    }
                    None => {
                        place!();
                        slow(c, pc, &OpAdd::OP, &r!(a), &r!(b))?
                    }
                };
                put(&mut r!(d), v);
            }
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
                place!();
                r!(d) = slow(c, pc, op.get(), &r!(a), &r!(b))?;
            }
            I::Unary { neg, d, a } => {
                r!(d) = match (neg, &r!(a)) {
                    (true, Value::Float(f)) => Value::Float(-f),
                    (false, Value::Bool(b)) => Value::Bool(!b),
                    (_, v) => {
                        place!();
                        eval::apply_unop(if neg { &UnOp::Neg } else { &UnOp::Not }, v.clone())?
                    }
                }
            }
            I::BitNot { d, a } => {
                place!();
                r!(d) = crate::num::not(&r!(a))?;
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
                    place!();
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
            I::Tick => {
                *at = pc;
                tick(c, pc)?;
            }
            I::CheckInt { a, role } => {
                if !matches!(r!(a), Value::Int(_)) {
                    place!();
                    eval::int_or(take(&mut r!(a)), role)?;
                }
            }
            I::PastEnd { a } => {
                if let Value::Int(n) = r!(a) {
                    place!();
                    r!(a) = Value::Int(eval::past_end(n)?);
                }
            }
            I::RangeList { inclusive, d, a } => {
                leave!();
                let (Value::Int(lo), Value::Int(hi)) = (&r!(a), &r!(a + 1)) else { return Err(broken()) };
                r!(d) = eval::range_list(*lo, *hi, inclusive)?;
            }
            I::IndexN { d, a, k } => {
                leave!();
                let base = take(&mut r!(a));
                let mut at = usize::from(a) + 1;
                let mut subs = Vec::new();
                for kind in &c.subscripts[usize::from(k)] {
                    let bound = |v: &Value| match v {
                        Value::Nil => Ok(None),
                        v => crate::tensor_index::sub_int(v).map(Some),
                    };
                    match kind {
                        None => {
                            subs.push(ayize_stdlib::linalg::Sub::At(crate::tensor_index::sub_int(&r[at])?));
                            at += 1;
                        }
                        Some(inclusive) => {
                            subs.push(ayize_stdlib::linalg::Sub::Range(bound(&r[at])?, bound(&r[at + 1])?, *inclusive));
                            at += 2;
                        }
                    }
                }
                if !crate::tensor_index::is_indexable_tensor(&base) {
                    return Err(crate::tensor_index::not_a_tensor(&base, subs.len()));
                }
                r!(d) = crate::tensor_index::subscript(&base, &subs)?;
            }
            I::Slice { inclusive, d, a } => {
                leave!();
                let b = take(&mut r!(a));
                let bound = |v: &Value| match v {
                    Value::Int(n) => Ok(Some(*n)),
                    Value::Nil => Ok(None),
                    _ => Err(broken()),
                };
                let (lo, hi) = (bound(&r!(a + 1))?, bound(&r!(a + 2))?);
                r!(d) = eval::slice_value(&b, lo, hi, inclusive)?;
            }
            I::NextInt { a, to } => {
                let a = usize::from(a);
                match (&r[a], &r[a + 1]) {
                    (Value::Int(i), Value::Int(hi)) if i < hi => {
                        let i = *i;
                        *at = pc;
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
                    Value::list(eval::for_items(it, usize::from(vars))?)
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
                            *at = pc;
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
                place!();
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
                        place!();
                        eval::index_value(&r!(a), &r!(b))?
                    }
                };
                put(&mut r!(d), v);
            }
            I::SetIndex { a, i, v } => {
                let v = take(&mut r!(v));
                // Só um valor sem referências dispensa o colector de ciclos.
                let slot = match (&r!(a), &r!(i), &v) {
                    (Value::List(xs), Value::Int(n), Value::Int(_) | Value::Float(_) | Value::Num(..) | Value::Bool(_)) => {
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
            I::GetPrivate { d, a, k } => {
                let name = &c.texts[usize::from(k)];
                let fast = match &r!(a) {
                    Value::Struct { type_name, fields } if *eval::module_of(type_name) == *c.home => {
                        fields.borrow().get(&**name).map(copy)
                    }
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
                place!();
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
                r!(d) = Value::list(take_all(&mut r[a..a + usize::from(n)]));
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
                    place!();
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
                        Piece::Text(t) => out.push_str(t),
                        Piece::Val(spec) => {
                            if let Some(v) = vals.next() {
                                let v = take(v);
                                match spec {
                                    None => out.push_str(&display(&v)),
                                    Some(f) => out.push_str(&crate::value::format_with(&v, f).map_err(|m| rt(Err_::E0531, m))?),
                                }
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
                    place!();
                    return Err(eval::ident_not_defined(&g.name));
                };
                call!(f, usize::from(a), usize::from(n), d);
            }
            I::Assert { n, d, a, k } => {
                let cond = &c.asserts[usize::from(k)];
                let g = &c.names[usize::from(cond.name)];
                let Some(f) = g.get(env) else {
                    place!();
                    return Err(eval::ident_not_defined(&g.name));
                };
                let (a, n) = (usize::from(a), usize::from(n));
                let failed = matches!(r[a], Value::Bool(false)) && matches!(&f, Value::NativeFn(p) if crate::is_assert(*p));
                if failed {
                    place!();
                    let mut args = take_all(&mut r[a..a + n]);
                    if crate::named::has_names(&args) {
                        args = crate::named::function(&f, args).map_err(eval::native_err)?;
                    }
                    if args.len() <= 2 {
                        let sides = cond.sides.map(|(op, x, y)| (op.get(), &r!(x), &r!(y)));
                        let e = crate::assertions::condition_failed(&cond.text, sides, args.get(1));
                        return Err(eval::native_err(e));
                    }
                    r!(d) = eval::call(f, args)?; // argumentos a mais
                } else {
                    call!(f, a, n, d);
                }
            }
            I::Call { n, d, a, f } => {
                let f = r!(f).clone();
                call!(f, usize::from(a), usize::from(n), d);
            }
            I::TailName { n, d, a, k } => {
                let g = &c.names[usize::from(k)];
                let Some(f) = g.get(env) else {
                    place!();
                    return Err(eval::ident_not_defined(&g.name));
                };
                tail!(f, usize::from(a), usize::from(n), d, 0);
            }
            I::TailCall { n, d, a, f } => {
                let f = r!(f).clone();
                tail!(f, usize::from(a), usize::from(n), d, 0);
            }
            // `with` e companhia: se não for uma cópia alterada, segue-se o `Method` de sempre.
            I::Update { n, d, a, k } => {
                let (a, n) = (usize::from(a), usize::from(n));
                if eval::updates(&r[a], &c.texts[usize::from(k)], &r[a + 1..=a + n]) {
                    leave!();
                    let v = take(&mut r[a]);
                    let v = eval::update(v, &c.texts[usize::from(k)], &r[a + 1..=a + n])?;
                    clear(&mut r[a..=a + n]);
                    r!(d) = v;
                    pc += 1;
                }
            }
            I::Method { n, d, a, k } | I::TailMethod { n, d, a, k } => {
                let last = matches!(i, I::TailMethod { .. });
                leave!();
                let (a, n) = (usize::from(a), usize::from(n));
                if n > 0 && matches!(r[a], Value::Num(..)) {
                    // `x.wrapping_add(1)`: o literal toma o tipo de `x`.
                    let params = ayize_parser::num::int_method(&c.texts[usize::from(k)]).unwrap_or(&[]);
                    let literals = if params.is_empty() { 0 } else { c.literal_args(pc) };
                    for (i, p) in params.iter().enumerate().take(n) {
                        if literals >> i & 1 == 1 && *p == ayize_parser::num::IntArg::T {
                            if let Some(v) = crate::num::adapt(&r[a + 1 + i], &crate::num::check_of(&r[a])) {
                                r[a + 1 + i] = v?;
                            }
                        }
                    }
                }
                if n > 0 && matches!(r[a], Value::Decimal(_)) && matches!(&*c.texts[usize::from(k)], "mul" | "div") {
                    // `x.mul(0.14, dp: 2)`
                    if let Some(v) = c.exact(pc, 0) {
                        r[a + 1] = v?;
                    }
                }
                let (recv, args) = match r[a..=a + n].split_first() {
                    Some(x) => x,
                    None => return Err(broken()),
                };
                match eval::find_callee(recv, &c.texts[usize::from(k)], args, env)? {
                    Callee::Done(v) => {
                        clear(&mut r[a..=a + n]);
                        r!(d) = v;
                    }
                    Callee::Method(m) if last => tail!(m, a, n + 1, d, 1),
                    Callee::Method(m) => call!(m, a, n + 1, d, 1),
                    Callee::Member(f) => {
                        // O módulo sai da frente dos argumentos.
                        r[a] = Value::Nil;
                        r[a..=a + n].rotate_left(1);
                        if last {
                            tail!(f, a, n, d, 0)
                        } else {
                            call!(f, a, n, d)
                        }
                    }
                }
            }
            I::Try { d, a } => match take(&mut r!(a)) {
                Value::Result(true, v) => r!(d) = Rc::try_unwrap(v).unwrap_or_else(|v| (*v).clone()),
                e @ Value::Result(false, _) => {
                    let v = finish(f, c, pc, r, e)?;
                    *at = pc;
                    return Ok(Next::Return(v));
                }
                v => {
                    place!();
                    return Err(eval::try_on(&v));
                }
            },
            I::TryRaise { d, a } => match take(&mut r!(a)) {
                Value::Result(true, v) => r!(d) = Rc::try_unwrap(v).unwrap_or_else(|v| (*v).clone()),
                Value::Result(false, e) => {
                    place!();
                    return Err(Control::Propagate(Rc::try_unwrap(e).unwrap_or_else(|e| (*e).clone())));
                }
                v => {
                    place!();
                    return Err(eval::try_on(&v));
                }
            },
            I::Open => {
                let e = crate::env::child_in(side.spare.take(), scope!());
                side.scopes.push(e);
            }
            I::Close => side.close(),
            I::Bind { a, k } => {
                let v = take(&mut r!(a));
                eval::bind(scope!(), c.names[usize::from(k)].name, v);
            }
            I::GetOwn { d, s, k } => {
                let name = c.names[usize::from(k)].name;
                let Some(v) = side.scopes.get(scopes + usize::from(s)).and_then(|e| crate::env::own(e, name)) else {
                    place!();
                    return Err(eval::ident_not_defined(&name));
                };
                put(&mut r!(d), v);
            }
            I::SetOwn { a, s, k } => {
                let v = take(&mut r!(a));
                let name = c.names[usize::from(k)].name;
                leave!();
                let done = side.scopes.get(scopes + usize::from(s)).is_some_and(|e| crate::env::assign(e, name, v));
                if !done {
                    return Err(eval::not_declared(&name));
                }
            }
            I::Far { to } => pc = to as usize,
            I::Stmt => {
                leave!();
                crate::debug::on_stmt(c.places[usize::from(c.at[pc - 1])].0, scope!());
            }
            I::Me { d } => r!(d) = Value::Closure(f.clone()),
            I::GetMember { d, a, k } => {
                leave!();
                r!(d) = eval::get_member(&r!(a), &c.texts[usize::from(k)], env)?;
            }
            I::Lambda { .. } | I::Go { .. } | I::Spawn { .. } | I::SpawnTask { .. } | I::SpawnIn { .. }
            | I::SpawnTaskIn { .. } | I::CompPrep { .. } | I::CopyList { .. }
            | I::Pack { .. } | I::Ai { .. } | I::Fail { .. } => {
                leave!();
                create(i, c, scope!(), r)?;
            }
            I::Select { a, v, k } => {
                leave!();
                let s = &c.selects[usize::from(k)];
                let (pick, got) = select(s, &r[usize::from(a)..])?;
                r!(v) = got;
                pc = s.to[pick];
            }
            I::Defers { to } => {
                side.defers.push(Running { cause: None, failed: None, back: pc, _guard: crate::conc::defer_guard() });
                jump!(to);
            }
            I::EndDefers => {
                *at = pc;
                let Some(d) = side.defers.pop() else { return Err(broken()) };
                match (d.cause, d.failed) {
                    (None, None) => pc = d.back,
                    (Some(e), None) | (None, Some(e)) => return Err(e),
                    (Some(e), Some(f)) => return Err(eval::defer_failed(e, &f)),
                }
            }
            I::CompNext { a, to } => {
                let Value::Int(n) = r!(a) else { return Err(broken()) };
                let item = match &r!(a + 1) {
                    Value::Int(hi) => (n < *hi).then_some(Value::Int(n)),
                    Value::List(xs) => xs.borrow_mut().get_mut(n as usize).map(take),
                    _ => return Err(broken()),
                };
                match item {
                    Some(v) => {
                        if let Err(m) = crate::mem::check() {
                            place!();
                            return Err(rt(Err_::E0585, m));
                        }
                        put(&mut r!(a), Value::Int(n + 1));
                        put(&mut r!(a + 2), v);
                    }
                    None => jump!(to),
                }
            }
            I::StructFrom { d, a, k } => {
                leave!();
                let (name, fields) = &c.structs[usize::from(k)];
                let base = take(&mut r!(a));
                let new = fields.iter().cloned().zip(r[usize::from(a) + 1..].iter_mut().map(take)).collect();
                r!(d) = eval::struct_from(name, base, new, env)?;
            }
            I::Put { d, a } => {
                let (k, v) = (eval::map_key(&take(&mut r!(a)))?, take(&mut r!(a + 1)));
                let Value::Map(m) = &r!(d) else { return Err(broken()) };
                m.borrow_mut().insert(k, v);
            }
            I::Push { d, a } => {
                let v = take(&mut r!(a));
                let Value::List(xs) = &r!(d) else { return Err(broken()) };
                xs.borrow_mut().push(v);
            }
            I::TryOr { a, to } => {
                if !matches!(r!(a), Value::Result(false, _)) {
                    jump!(to);
                }
            }
            I::Match { a, k, to } => {
                let (p, first, last) = &c.patterns[usize::from(k)];
                if crate::profile::on() {
                    place!();
                }
                let binds = if *last { eval::pattern_take(p, &mut r!(a), false) } else { eval::pattern_match(p, &r!(a), false) };
                match binds {
                    Some(binds) => {
                        for (slot, v) in r[usize::from(*first)..].iter_mut().zip(binds) {
                            *slot = v;
                        }
                    }
                    None => jump!(to),
                }
            }
            I::Fit { a, k } => {
                let (p, first, _) = &c.patterns[usize::from(k)];
                let mut v = take(&mut r!(a));
                match eval::pattern_take(p, &mut v, true) {
                    Some(binds) => {
                        for (slot, v) in r[usize::from(*first)..].iter_mut().zip(binds) {
                            *slot = v;
                        }
                    }
                    None => {
                        place!();
                        return Err(eval::no_fit(p, &v));
                    }
                }
            }
            I::NoArm => {
                place!();
                return Err(eval::no_arm());
            }
            I::CheckLet { a, k } => {
                let (name, check) = &c.lets[usize::from(k)];
                if !check.accepts(&r!(a)) {
                    place!();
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
                *at = pc;
                return Ok(Next::Return(v));
            }
            I::RetNil => {
                let v = finish(f, c, pc, r, Value::Nil)?;
                *at = pc;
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

/// As instruções que criam closures, tarefas e listas. Fora do ciclo do motor, que com elas lá dentro fica
/// mais lento em tudo o resto.
#[inline(never)]
fn create(i: I, c: &Code, scope: &Env, r: &mut [Value]) -> EvalResult<()> {
    let mut args = |n: u8, a: u16| take_all(&mut r[usize::from(a)..usize::from(a) + usize::from(n)]);
    let (d, v) = match i {
        I::Lambda { d, k } => (d, c.sites[usize::from(k)].closure(scope)),
        I::Go { d, k } => (d, eval::launch_go(&c.sites[usize::from(k)].closure(scope))?),
        I::Spawn { n, a, k } => {
            let f = crate::conc::Target::named(&c.texts[usize::from(k)], scope).map_err(native_err)?;
            return crate::conc::spawn(f, &args(n, a)).map_err(native_err);
        }
        I::SpawnTask { n, d, a, k } => {
            let f = crate::conc::Target::named(&c.texts[usize::from(k)], scope).map_err(native_err)?;
            (d, crate::conc::spawn_task(f, &args(n, a)).map_err(native_err)?)
        }
        I::SpawnIn { n, a, k } => {
            let mut xs = args(n + 1, a);
            let f = eval::spawn_member(&xs.remove(0), &c.texts[usize::from(k)])?;
            return crate::conc::spawn(f, &xs).map_err(native_err);
        }
        I::SpawnTaskIn { n, d, a, k } => {
            let mut xs = args(n + 1, a);
            let f = eval::spawn_member(&xs.remove(0), &c.texts[usize::from(k)])?;
            (d, crate::conc::spawn_task(f, &xs).map_err(native_err)?)
        }
        I::CompPrep { a, pairs } => {
            let from = take(&mut r[usize::from(a) + 1]);
            let items = match from {
                Value::Map(_) if pairs => eval::for_items(from, 2)?,
                from => eval::comp_values(&from)?,
            };
            r[usize::from(a)] = Value::Int(0);
            (a + 1, Value::list(items))
        }
        I::CopyList { d, k } => match &c.consts[usize::from(k)] {
            Value::List(xs) => (d, Value::list(xs.borrow().to_vec())),
            _ => return Err(broken()),
        },
        I::Pack { what, d, a } => {
            let Value::List(xs) = take(&mut r[usize::from(a)]) else { return Err(broken()) };
            (d, pack(what, xs.take().into())?)
        }
        I::Ai { what, d, a } => {
            let mut args = args(2, a).into_iter();
            let (Some(model), Some(with)) = (args.next(), args.next()) else { return Err(broken()) };
            let v = match what {
                Ai::Train => crate::model::train(&model, with)?,
                Ai::Infer(by) => crate::model::infer(&model, with, by)?,
                Ai::Embed => crate::model::embed(&model, with)?,
            };
            (d, v)
        }
        I::Fail { k } => {
            let (code, msg) = &c.fails[usize::from(k)];
            return Err(rt(*code, msg.as_ref()));
        }
        _ => return Err(broken()),
    };
    r[usize::from(d)] = v;
    Ok(())
}

/// Um literal grande que não é uma lista, a partir dos elementos (num mapa, chave e valor à vez).
fn pack(what: Pack, xs: Vec<Value>) -> EvalResult<Value> {
    Ok(match what {
        Pack::Tuple => Value::Tuple(Rc::new(xs)),
        Pack::Set => {
            let mut s = crate::value::OrderedSet::new();
            xs.into_iter().for_each(|v| s.push(v));
            Value::Set(Rc::new(RefCell::new(s)))
        }
        Pack::Map => {
            let mut m = crate::value::OrderedMap::with_capacity(xs.len() / 2);
            let mut xs = xs.into_iter();
            while let (Some(k), Some(v)) = (xs.next(), xs.next()) {
                m.insert(eval::map_key(&k)?, v);
            }
            Value::Map(Rc::new(RefCell::new(m)))
        }
    })
}

/// Corre um `select`: o número do caso escolhido (o do `default` é o último) e o que ele recebeu.
#[inline(never)]
fn select(s: &Select, r: &[Value]) -> EvalResult<(usize, Value)> {
    let mut r = r.iter();
    let mut inputs = Vec::with_capacity(s.sends.len());
    for &is_send in &s.sends {
        let chan = r.next().cloned().ok_or_else(broken)?;
        let value = if is_send { r.next().cloned() } else { None };
        inputs.push(crate::conc::SelCaseInput { is_send, chan, value });
    }
    let (pick, got) = crate::conc::select(&inputs, s.default).map_err(native_err)?;
    Ok((pick.unwrap_or(s.sends.len()), got.unwrap_or(Value::Nil)))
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
