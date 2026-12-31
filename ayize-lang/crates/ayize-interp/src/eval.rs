//! As operações sobre valores (índices, campos, operadores, métodos, chamadas) e os erros do interpretador.
//!
//! Quem percorre o programa é o `vm`. PORQUÊ separado: o runtime nativo usa estas mesmas funções.

use crate::{decimal, num};
use crate::codes::Code;
use crate::crossing::is_moved;
use crate::env::{lookup, Env};
use crate::task_ctx;
use crate::items::Items;
use crate::value::{type_name, Closure, Value};
use ayize_parser::builtin_types::is_secret;
use ayize_parser::name::Name;
use ayize_parser::ast::{BinOp, Block, Expr, Pattern, Spanned, Stmt, UnOp};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Profundidade máxima de chamadas. Recursão infinita (ou patológica) passa a ser
/// um erro limpo `[E0522]` em vez de um *stack overflow* que aborta o processo
/// (hardening H2 — anti-DoS). O interpretador corre numa thread com stack grande
/// (ver `ayize-driver`) para que este limite dispare ANTES do overflow do SO.
pub const MAX_CALL_DEPTH: usize = 10_000;

/// Stack de TODAS as threads que correm o avaliador: principal (`ayize-driver`),
/// tarefas `spawn` (`sched.rs`) e workers (`parallel.rs`). Constante única para
/// garantir **paridade de recursão**: o que é legal em `main()` é legal numa tarefa,
/// e o `MAX_CALL_DEPTH` dispara sempre ANTES do overflow do SO. Os frames em debug
/// gastam ~60 KiB/nível, logo 10.000 níveis não cabem em 512 MiB. É uma RESERVA
/// virtual (commit preguiçoso): o custo real é só o que a recursão usar.
pub const EVAL_STACK: usize = 1024 * 1024 * 1024;

// A profundidade de chamadas e a pilha de frames são estado DA TAREFA: vivem no
// `TaskCtx` (AEP-0029 F1). A pilha de frames (`(função, última linha, span do último
// statement)`) é fotografada na criação de um erro para formar o **traceback**: o
// utilizador vê *onde* (linha:coluna) e *por que caminho* lá chegou.

/// Incrementa a profundidade ao entrar numa chamada; decrementa sempre ao sair
/// (mesmo em erro/return), via `Drop`.
struct DepthGuard;
impl Drop for DepthGuard {
    fn drop(&mut self) {
        task_ctx::with(|t| t.call_depth.set(t.call_depth.get().saturating_sub(1)));
    }
}

/// Regista a linha **e o span** do statement que o frame no topo está a executar
/// (chamado pelo `vm` antes de sair do motor). Linha `0` ("desconhecida")
/// não sobrescreve. Custo no caminho quente: duas escritas de palavra num
/// thread-local já tocado — a formatação (linha:coluna) só acontece se nascer um erro.
pub(crate) fn set_current_pos(line: u32, span: &ayize_lexer::Span) {
    if line == 0 {
        return;
    }
    task_ctx::with(|t| {
        crate::profile::tick(t);
        if let Some(top) = t.frames.borrow_mut().last_mut() {
            top.1 = line;
            top.2 = span.clone();
        }
    });
}

/// O span do statement corrente no frame do topo (`0..0` se não houver frame ou
/// span). Usado por `rt()` para ancorar o caret ao ponto exacto do erro.
fn current_span() -> ayize_lexer::Span {
    task_ctx::with(|t| t.frames.borrow().last().map(|f| f.2.clone()).unwrap_or(0..0))
}

/// O que o traceback mostra no lugar das funções que saíram pela cauda (AEP-0059).
fn tail_note(n: u32) -> String {
    // O contador pára no máximo de um `u32`: com 64 bits, o frame crescia e cada chamada ficava mais lenta.
    let at_least = if n == u32::MAX { "at least " } else { "" };
    format!("… {at_least}{n} tail call{} not shown", if n == 1 { "" } else { "s" })
}

/// Fotografa a pilha de chamadas actual (do mais externo ao mais interno —
/// "most recent call last") para anexar a um erro: `(função, linha, span)`.
fn snapshot_trace() -> Vec<(String, u32, ayize_lexer::Span)> {
    task_ctx::with(|t| {
        let frames = t.frames.borrow();
        let mut trace = Vec::with_capacity(frames.len());
        for (n, l, s, tails) in frames.iter() {
            if *tails > 0 {
                trace.push((tail_note(*tails), 0, 0..0));
            }
            trace.push((n.to_string(), *l, s.clone()));
        }
        trace
    })
}

/// Erro de execução. Carrega um **código** (para o IDE/tutor) e uma **mensagem que
/// aponta a causa raiz** — nunca uma falha silenciosa (pilar não-negociável da Ayize).
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeError {
    pub code: String,
    pub msg: String,
    /// O span (bytes) do ponto EXACTO do erro — a expressão que falhou, ou, em
    /// falta, o statement corrente. `0..0` = sem posição (ex.: erro fora de fonte).
    /// O caret do CLI vem daqui; o traceback usa os spans por frame.
    pub span: ayize_lexer::Span,
    /// A pilha de chamadas no momento do erro: `(função, linha, span do statement)`,
    /// do mais externo ao mais interno. Uma entrada com a linha 0 pode ser a nota das chamadas em cauda que
    /// não se mostram ([`tail_note`]). Vazia quando o erro ocorre fora de qualquer
    /// função (ex.: testes que invocam o avaliador directamente, sem fonte associada).
    pub trace: Vec<(String, u32, ayize_lexer::Span)>,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.msg)
    }
}

impl std::error::Error for RuntimeError {}

/// Sinal de erro/controlo do avaliador. Distingue um **erro de execução** real de
/// uma **propagação `?`** (um `Err` que o `?` faz subir até à função envolvente,
/// que então retorna esse `Err`). É como o `?` do Rust funciona, em runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    /// Erro de execução com código + causa (não é uma falha silenciosa).
    ///
    /// Numa `Box`: cada passo do avaliador devolve um `Result`, e o tamanho dele é o do maior caso. Com o
    /// erro por valor eram ~90 bytes copiados em cada expressão que corre bem.
    Error(Box<RuntimeError>),
    /// `?` encontrou um `Err(v)`: desenrola até à fronteira da função.
    Propagate(Value),
}

impl Control {
    /// O código do erro (para testes/IDE). `Propagate` não tem código próprio.
    pub fn code(&self) -> &str {
        match self {
            Control::Error(e) => &e.code,
            Control::Propagate(_) => Code::E0524.as_str(),
        }
    }

    /// Mensagem curta (código + causa), sem traceback — para anexar como contexto
    /// a outro erro (ex.: a falha de um `defer` durante o unwinding).
    pub fn brief(&self) -> String {
        match self {
            Control::Error(e) => format!("[{}] {}", e.code, e.msg),
            Control::Propagate(v) => format!("Err({})", crate::value::display(v)),
        }
    }

    /// Anexa uma nota de contexto ao erro SEM substituir a causa raiz — o erro
    /// primário vence sempre (espelha o Drop do Rust durante unwind).
    pub fn with_context(self, note: &str) -> Control {
        match self {
            Control::Error(mut e) => {
                e.msg.push_str("\n  note: ");
                e.msg.push_str(note);
                Control::Error(e)
            }
            // `Propagate` transporta um VALOR .az (não texto): alterá-lo mudaria a
            // semântica do programa. A nota vai para stderr para não se perder.
            p @ Control::Propagate(_) => {
                eprintln!("note: {note}");
                p
            }
        }
    }

    /// O erro como uma função nativa o devolve (`CÓDIGO: causa`), para o voltar a lançar sem perder
    /// o código nem o traceback.
    pub fn into_native(self) -> String {
        match self {
            Control::Error(ref e) => {
                let code = e.code.clone();
                let full = self.into_message();
                format!("{code}: {}", full.strip_prefix(&format!("[{code}] ")).unwrap_or(&full))
            }
            other => other.into_message(),
        }
    }

    /// Mensagem legível (para o CLI/driver). A propagação não-apanhada é um bug.
    pub fn into_message(self) -> String {
        match self {
            Control::Error(e) => {
                let mut s = format!("[{}] {}", e.code, e.msg);
                if e.trace.iter().any(|(_, l, _)| *l > 0) {
                    s.push_str("\n  traceback (most recent call last):");
                    for (name, line, _span) in &e.trace {
                        if *line > 0 {
                            s.push_str(&format!("\n    {name} (line {line})"));
                        } else {
                            s.push_str(&format!("\n    {name}"));
                        }
                    }
                }
                s
            }
            Control::Propagate(v) => {
                format!(
                    "[{}] error propagated out of the program: {}",
                    Code::E0524.as_str(),
                    crate::value::display(&v)
                )
            }
        }
    }
}

impl From<RuntimeError> for Control {
    fn from(e: RuntimeError) -> Self {
        Control::Error(Box::new(e))
    }
}

/// Erro de execução **estruturado e `Send`** — atravessa a fronteira de thread do
/// driver (`on_big_stack`) sem achatar para `String`. É o que o CLI consome para
/// desenhar o caret a partir do span REAL (em vez de reparse do texto). Tudo owned
/// (String/Vec/tuplos de bytes) → `Send`, ao contrário de `Control` (o `Propagate`
/// segura um `Value` com `Rc`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunError {
    /// `E0xxx`; vazio num erro de sintaxe, que não tem código.
    pub code: String,
    pub msg: String,
    /// `(início, fim)` em bytes do ponto do erro; `(0, 0)` = sem posição.
    pub span: (usize, usize),
    /// Traceback: `(função, linha, (span_início, span_fim))`, do mais externo ao
    /// mais interno.
    pub trace: Vec<(String, u32, (usize, usize))>,
}

impl RunError {
    /// Um erro ao carregar o programa ou um módulo. O texto traz o código à cabeça
    /// (`E0426: …`), ou não tem código (um erro de sintaxe, já com o seu contexto): nesse caso
    /// `code` fica vazio e mostra-se só `msg`. Nunca é E0500, que é um bug do interpretador.
    pub(crate) fn from_load(m: String) -> Self {
        let coded = m.split_once(": ").filter(|(c, _)| {
            c.len() == 5 && c.starts_with('E') && c[1..].bytes().all(|b| b.is_ascii_digit())
        });
        let (code, msg) = match coded {
            Some((c, rest)) => (c.to_string(), rest.to_string()),
            None => (String::new(), m),
        };
        RunError { code, msg, span: (0, 0), trace: Vec::new() }
    }
}

impl From<String> for RunError {
    /// Para a rede de segurança do `on_big_stack` (um pânico interno vira `String`).
    fn from(m: String) -> Self {
        RunError { code: "E0500".to_string(), msg: m, span: (0, 0), trace: Vec::new() }
    }
}

impl From<Control> for RunError {
    fn from(c: Control) -> Self {
        match c {
            Control::Error(e) => RunError {
                code: e.code,
                msg: e.msg,
                span: (e.span.start, e.span.end),
                trace: e.trace.into_iter().map(|(n, l, s)| (n, l, (s.start, s.end))).collect(),
            },
            // Uma propagação `?` não-apanhada até `main` é um erro do programa.
            Control::Propagate(v) => RunError {
                code: Code::E0524.as_str().to_string(),
                msg: format!("error propagated out of the program: {}", crate::value::display(&v)),
                span: (0, 0),
                trace: Vec::new(),
            },
        }
    }
}

/// Constrói um `Control::Error` de forma concisa.
pub(crate) fn rt(code: crate::codes::Code, msg: impl Into<String>) -> Control {
    Control::Error(Box::new(RuntimeError {
        code: code.as_str().to_string(),
        msg: crate::typing::present(msg.into()),
        span: current_span(), // fallback: o span do statement corrente
        trace: snapshot_trace(),
    }))
}

/// Converte o erro (String) de uma função nativa de módulo num `Control::Error`.
/// Se a mensagem começar com um código **válido** (`E0549: ...`, reconhecido pelo
/// enum `Code`), respeita-o; senão usa o genérico `E0531`. A validação garante que
/// nenhum código fora da taxonomia escapa (um código inventado cai em E0531).
pub(crate) fn native_err(m: String) -> Control {
    native_err_or(m, Code::E0531)
}

/// O [`native_err`], com o código de uma mensagem que não traz nenhum.
pub(crate) fn native_err_or(m: String, otherwise: Code) -> Control {
    if let Some((code, rest)) = m.split_once(": ") {
        if let Some(c) = crate::codes::Code::from_code(code) {
            return rt(c, rest);
        }
    }
    // Um erro que já passou por `Control::into_message` (uma função do utilizador chamada por um
    // iterador): `[E0502] causa`. Sem isto, o código verdadeiro ficava dentro de um E0531.
    if let Some((code, rest)) = m.strip_prefix('[').and_then(|s| s.split_once("] ")) {
        if let Some(c) = crate::codes::Code::from_code(code) {
            return rt(c, rest);
        }
    }
    rt(otherwise, m)
}

/// Resultado de avaliar uma expressão/bloco.
pub type EvalResult<T> = Result<T, Control>;

#[cold]
#[inline(never)]
pub(crate) fn ident_not_defined(n: &str) -> Control {
    rt(Code::E0420, format!("name `{n}` is not defined at runtime"))
}

// ── Operações sobre valores ──

/// Quem pede um inteiro, para a mensagem de [`int_or`] (índice em [`INT_ROLES`]).
pub(crate) const RANGE_BOUNDS: u16 = 0;
pub(crate) const RANGE_START: u16 = 1;
pub(crate) const RANGE_END: u16 = 2;
pub(crate) const SLICE_BOUNDS: u16 = 3;
const INT_ROLES: [(Code, &str); 4] = [
    (Code::E0531, "range bounds must be integers"),
    (Code::E0531, "range start must be an integer, got "),
    (Code::E0531, "range end must be an integer, got "),
    (Code::E0503, "slice bounds must be integers, got "),
];

/// O inteiro que `v` tem de ser. `role` é uma das constantes acima.
#[inline]
pub(crate) fn int_or(v: Value, role: u16) -> EvalResult<i64> {
    match v {
        Value::Int(n) => Ok(n),
        v => Err(not_int(&v, role)),
    }
}

#[cold]
#[inline(never)]
fn not_int(v: &Value, role: u16) -> Control {
    let (code, text) = INT_ROLES[usize::from(role)];
    if num::index(v).is_some() {
        // `u8`, `u32`…: é um inteiro, mas não um `int`.
        let what = if role == SLICE_BOUNDS { "slice" } else { "range" };
        return rt(code, format!("the bounds of a {what} are int, got {}: convert it with `int(x)`", type_name(v)));
    }
    let got = if role == RANGE_BOUNDS { "" } else { type_name(v) };
    rt(code, format!("{text}{got}"))
}

/// O fim exclusivo de `lo..=hi`.
#[inline]
pub(crate) fn past_end(hi: i64) -> EvalResult<i64> {
    hi.checked_add(1).ok_or_else(range_overflow)
}

/// `lo..hi` como valor: a lista dos inteiros.
#[inline(never)]
pub(crate) fn range_list(lo: i64, hi: i64, inclusive: bool) -> EvalResult<Value> {
    let hi = if inclusive { past_end(hi)? } else { hi };
    // Materializar `0..10^10` abortava o processo (OOM / capacity overflow) —
    // um `for` sobre um range NÃO passa por aqui (é preguiçoso).
    let n = (hi as i128 - lo as i128).max(0) as u128;
    if n > MAX_RANGE_LEN as u128 {
        return Err(rt(Code::E0559, format!(
            "range {lo}..{hi} would materialize {n} elements (limit {MAX_RANGE_LEN}); \
             iterate it with `for` (lazy) or use a smaller range"
        )));
    }
    Ok(Value::list((lo..hi).map(Value::Int).collect()))
}

/// A chave de um literal de mapa.
pub(crate) fn map_key(k: &Value) -> EvalResult<String> {
    match k {
        Value::Str(s) => Ok((**s).clone()),
        other => Err(rt(Code::E0548, format!("map keys must be strings, got {}", type_name(other)))),
    }
}

fn no_index_assign(b: &Value, i: &Value) -> String {
    let hint = if matches!(b, Value::Object { type_name, .. } if matches!(type_name.as_str(), "Frame" | "Lazy")) {
        "\n  hint: a table does not change: use `let df2 = df.with_column(name, values)`"
    } else {
        ""
    };
    format!("cannot index-assign `{}[{}]`{hint}", crate::value::kind_name(b), type_name(i))
}

/// As posições de `[lo..hi]` (ou `[lo..=hi]`) sobre `len` elementos: `None` é o princípio ou o fim.
/// O `Err` é a mensagem do E0502, que acaba em `unit` ("the list has 4 elements"). Os três motores
/// passam por aqui, para darem o mesmo erro.
pub fn slice_bounds(
    len: usize,
    lo: Option<i64>,
    hi: Option<i64>,
    inclusive: bool,
    unit: &str,
) -> Result<std::ops::Range<usize>, String> {
    let start = lo.unwrap_or(0);
    let end = match hi {
        Some(h) if inclusive => h.checked_add(1),
        Some(h) => Some(h),
        None => i64::try_from(len).ok(),
    };
    match (usize::try_from(start), end.map(usize::try_from)) {
        (Ok(a), Some(Ok(e))) if a <= e && e <= len => Ok(a..e),
        _ => {
            let show = |x: Option<i64>| x.map_or(String::new(), |n| n.to_string());
            let dots = if inclusive { "..=" } else { ".." };
            let backwards = matches!((usize::try_from(start), end.map(usize::try_from)), (Ok(a), Some(Ok(e))) if a > e && a <= len);
            let why = if backwards { "starts after it ends" } else { "out of range" };
            Err(format!("slice {}{dots}{} {why}: {unit}", show(lo), show(hi)))
        }
    }
}

/// `b[lo..hi]` ou `b[lo..=hi]` (AEP-0048 §3). Um limite `None` é o princípio ou o fim. Uma lista dá
/// uma lista nova (cópia superficial), uma string corta em caracteres (como `s[i]`) e os `bytes` dão
/// uma vista sem cópia. Um limite fora de `0..=len`, ou o início depois do fim, é E0502: não se corta
/// em silêncio.
#[inline(never)]
pub(crate) fn slice_value(b: &Value, lo: Option<i64>, hi: Option<i64>, inclusive: bool) -> EvalResult<Value> {
    if crate::tensor_index::is_indexable_tensor(b) {
        // Num tensor, a fatia é do eixo 0 (AEP-0047 §1).
        return crate::tensor_index::subscript(b, &[ayize_stdlib::linalg::Sub::Range(lo, hi, inclusive)]);
    }
    slice_of(b, lo, hi, inclusive).map_err(|(code, m)| rt(code, m))
}

/// [`slice_value`] com o erro por código e mensagem: a ponte do nativo (`__slice.range`) também o usa.
pub(crate) fn slice_of(b: &Value, lo: Option<i64>, hi: Option<i64>, inclusive: bool) -> Result<Value, (Code, String)> {
    let bounds = |len: usize, unit: &str| slice_bounds(len, lo, hi, inclusive, unit).map_err(|m| (Code::E0502, m));
    match b {
        Value::List(xs) => {
            let xs = xs.borrow();
            let r = bounds(xs.len(), &format!("the list has {} elements", xs.len()))?;
            crate::profile::copied::<Value>(r.len());
            Ok(Value::list(xs[r].to_vec()))
        }
        Value::Str(s) => {
            let n = if s.is_ascii() { s.len() } else { s.chars().count() };
            let r = bounds(n, &format!("the string has {n} characters"))?;
            let out = if s.is_ascii() { s[r].to_string() } else { s.chars().skip(r.start).take(r.len()).collect() };
            Ok(Value::Str(Rc::new(out)))
        }
        Value::Bytes(bs) => {
            let r = bounds(bs.len(), &format!("the bytes have {} elements", bs.len()))?;
            bs.slice(r.start, r.end).map(Value::Bytes).ok_or((Code::E0502, "slice out of range".to_string()))
        }
        other => Err((
            Code::E0503,
            format!("a {} cannot be sliced: `[a..b]` is for list, string, bytes, Tensor and Var", type_name(other)),
        )),
    }
}

/// `b[i]`.
#[inline(never)]
pub(crate) fn index_value(b: &Value, i: &Value) -> EvalResult<Value> {
    if crate::tensor_index::is_indexable_tensor(b) {
        let i = crate::tensor_index::sub_int(i)?;
        return crate::tensor_index::subscript(b, &[ayize_stdlib::linalg::Sub::At(i)]);
    }
    let wide = if matches!(b, Value::Map(_)) { None } else { num::index(i) };
    let i = wide.as_ref().unwrap_or(i);
    match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let len = xs.borrow().len();
            match norm_index(*idx, len) {
                // negativos contam do fim (`-1` = último).
                Some(i) => Ok(xs.borrow()[i].clone()),
                None => Err(rt(Code::E0502,
                    format!("index {idx} out of range: the list has {len} elements"),
                )),
            }
        }
        (Value::Tuple(xs), Value::Int(idx)) => match norm_index(*idx, xs.len()) {
            Some(i) => Ok(xs[i].clone()),
            None => Err(rt(Code::E0502,
                format!("index {idx} out of range: the tuple has {} elements", xs.len()),
            )),
        },
        // indexar uma string → o carácter nessa posição (string de 1 char).
        (Value::Str(s), Value::Int(idx)) => {
            let (n, at) = str_char_at(s, *idx);
            match at {
                Some(c) => Ok(Value::Str(Rc::new(c.to_string()))),
                None => Err(rt(Code::E0502,
                    format!("index {idx} out of range: the string has {n} characters"),
                )),
            }
        }
        (Value::Bytes(bs), Value::Int(idx)) => match norm_index(*idx, bs.len()) {
            Some(i) => Ok(Value::Int(bs[i] as i64)),
            None => Err(rt(Code::E0502,
                format!("index {idx} out of range: the bytes have {} elements", bs.len()),
            )),
        },
        (Value::Map(m), Value::Str(key)) => {
            let map = m.borrow();
            match map.get(key.as_str()) {
                Some(v) => Ok(v.clone()),
                // Código próprio (E0553): chave em falta num mapa é um erro
                // distinto de "nenhum braço de `match` casou" (E0547). Um código,
                // uma causa — o tutor/IDE conseguem mapear cada um ao seu fix.
                None => Err(rt(Code::E0553, format!("key `{key}` not found in map"))),
            }
        }
        (Value::Map(_), other) => Err(rt(Code::E0503,
            format!(
                "map keys must be strings, but the index is {}",
                type_name(other)
            ),
        )),
        (Value::List(_) | Value::Tuple(_) | Value::Bytes(_), other) => Err(rt(Code::E0503,
            format!("index must be an integer, but it is {}", type_name(other)),
        )),
        (other, i) => crate::modules::table_index(other, i).map_or_else(
            || {
                Err(rt(Code::E0503, format!(
                    "only a list, tuple, map, string, bytes or table can be indexed, but this is {}",
                    type_name(other)
                )))
            },
            |r| r.map_err(native_err),
        ),
    }
}

/// `?` sobre um valor que não é um `Result`.
#[cold]
#[inline(never)]
pub(crate) fn try_on(v: &Value) -> Control {
    rt(Code::E0523, format!("`?` applied to a non-Result value (got {})", type_name(v)))
}

/// `chan()` ou `chan(cap)`.
#[inline(never)]
pub(crate) fn make_chan(cap: Option<&Value>) -> EvalResult<Value> {
    let n = match cap {
        Some(Value::Int(n)) if *n >= 0 => *n as usize,
        Some(other) => {
            return Err(rt(Code::E0574,
                format!("channel capacity must be a non-negative integer, got {}", type_name(other)),
            ))
        }
        // Sem argumento → canal **unbuffered** (rendezvous): `c <- v` espera
        // por um recetor. É a primitiva CSP honesta; usa `chan(n)` p/ buffer.
        None => 0,
    };
    crate::conc::make_chan(n).map_err(native_err)
}

/// O erro de usar um struct que já mudou de tarefa.
fn moved(tn: &str, fields: &Rc<RefCell<HashMap<String, Value>>>) -> Control {
    native_err(crate::crossing::moved_struct(tn, fields).unwrap_or_default())
}

/// `b.name`: um campo, uma propriedade ou um membro de módulo.
#[inline(never)]
pub(crate) fn get_field(b: &Value, name: &str, env: &Env) -> EvalResult<Value> {
    match b {
        Value::Struct {
            type_name: tn,
            fields,
        } => {
            // Caminho rápido: um campo. Só se não existir é que se procura uma
            // propriedade (`@property`), por isso structs sem propriedades não
            // pagam nada a mais.
            check_private(tn, name, env)?;
            if let Some(v) = fields.borrow().get(name) {
                return Ok(v.clone());
            }
            match find_method(tn, &format!("@get:{name}"), env) {
                Some(getter) => call(getter, vec![b.clone()]),
                None if is_moved(&fields.borrow()) => Err(moved(tn, fields)),
                None => match find_method(tn, name, env) {
                    Some(Value::Closure(m)) => Ok(bind_method(b, &m)),
                    _ => Err(rt(Code::E0541, format!("struct `{tn}` has no field `{name}`"))),
                },
            }
        }
        Value::Module { name: mname, items } => items
            .get(name)
            .cloned()
            .ok_or_else(|| missing_member(mname, name)),
        other => {
            let note = if crate::arity::is_method(other, name) {
                format!(" (a method of a built-in type is not a value: write `fn(x) => x.{name}(...)`)")
            } else {
                String::new()
            };
            Err(rt(Code::E0540, format!("cannot access field `{name}` on {}{note}", type_name(other))))
        }
    }
}

/// `Tipo.metodo` (em `path`), sem parênteses: a função, com `self` como primeiro parâmetro. Se `b` não é
/// esse tipo, é um campo de `b`.
#[inline(never)]
pub(crate) fn get_member(b: &Value, path: &str, env: &Env) -> EvalResult<Value> {
    let (ty, name) = path.split_once('.').unwrap_or(("", path));
    if let Value::Struct { type_name: tn, fields } = b {
        let bare = tn.rsplit('.').next().unwrap_or(tn);
        if bare == ty && fields.borrow().is_empty() {
            return find_method(tn, name, env)
                .ok_or_else(|| rt(Code::E0541, format!("type `{tn}` has no method `{name}`")));
        }
    }
    get_field(b, name, env)
}

/// O método `m` com `self` já ligado a `recv`. O corpo é o mesmo, num escopo que tem `self`.
fn bind_method(recv: &Value, m: &Rc<Closure>) -> Value {
    let Some((me, rest)) = m.params.split_first() else { return Value::Closure(m.clone()) };
    let env = crate::env::child(&m.env);
    env.borrow_mut().define(me, recv.clone());
    let sig = m.sig.as_ref().map(|s| match s.params.iter().any(|(n, _)| n == me) {
        true => std::sync::Arc::new(s.without(*me)),
        false => s.clone(),
    });
    Value::Closure(Rc::new(Closure {
        name: m.name.clone(),
        params: rest.into(),
        body: m.body.clone(),
        env,
        sig,
        code: crate::vm::Slot::of_bound(&m.code),
    }))
}

/// O que `recv.name(args)` quer dizer.
pub(crate) enum Callee {
    /// Era um método nativo, e já correu.
    Done(Value),
    /// Uma função de módulo: chama-se só com os argumentos (o módulo NÃO é `self`).
    Member(Value),
    /// Um método de um `struct`: chama-se com o receptor à frente.
    Method(Value),
}

pub(crate) fn find_callee(recv: &Value, name: &str, args: &[Value], env: &Env) -> EvalResult<Callee> {
    let placed;
    let args = match crate::value::methods_of(recv) {
        Some(ty) if crate::named::has_names(args) => {
            placed = crate::named::method(ty, name, args).map_err(native_err)?;
            &placed[..]
        }
        _ => args,
    };
    match recv {
        Value::Module { name: mname, items } => {
            return match items.get(name) {
                Some(f) => Ok(Callee::Member(f.clone())),
                None => Err(missing_member(mname, name)),
            }
        }
        // Métodos de objeto opaco da stdlib (ex.: `dt.millis()`).
        Value::Object { type_name, data } => {
            if let Some(e) = crate::crossing::moved_object(data) {
                return Err(native_err(e));
            }
            let r = crate::modules::call_method(type_name, name, data, args);
            #[cfg(debug_assertions)]
            if let Some(r) = &r {
                crate::sigcheck::method(recv, name, args, r.as_ref().map_err(String::as_str));
            }
            return match r {
                Some(r) => r.map(Callee::Done).map_err(native_err),
                None => Err(rt(Code::E0542, format!("`{type_name}` has no method `{name}`"))),
            }
        }
        _ => {}
    }
    // Métodos built-in sobre tipos nativos (ex.: `xs.len()`).
    if let Some(r) = builtin_method(recv, name, args) {
        #[cfg(debug_assertions)]
        match &r {
            Ok(v) => crate::sigcheck::method(recv, name, args, Ok(v)),
            Err(Control::Error(e)) => crate::sigcheck::method(recv, name, args, Err(&e.to_string())),
            Err(_) => {}
        }
        return r.map(Callee::Done);
    }
    // Métodos de `type` (struct): despacha por "Tipo#metodo".
    match recv {
        Value::Struct { type_name: tn, fields } if is_moved(&fields.borrow()) => Err(moved(tn, fields)),
        Value::Struct { type_name: tn, .. } => match find_method(tn, name, env) {
            Some(m) => Ok(Callee::Method(m)),
            None if find_method(tn, &format!("@get:{name}"), env).is_some() => Err(rt(
                Code::E0612,
                format!("`{tn}.{name}` is a property, not a method — read it without parentheses: `x.{name}`"),
            )),
            None => Err(rt(Code::E0542, format!("type `{tn}` has no method `{name}`"))),
        },
        other => Err(rt(Code::E0543,
            format!("cannot call method `{name}` on {}", type_name(other)),
        )),
    }
}

/// `obj.field = v`.
#[inline(never)]
pub(crate) fn set_field(obj: &Value, field: &str, v: Value, env: &Env) -> EvalResult<()> {
    match obj {
        Value::Struct {
            type_name: tn,
            fields,
        } => {
            check_private(tn, field, env)?;
            if !fields.borrow().contains_key(field) {
                if is_moved(&fields.borrow()) {
                    return Err(moved(tn, fields));
                }
                // Não é um campo: pode ser uma propriedade com `@setter`.
                if find_method(tn, &format!("@get:{field}"), env).is_some() {
                    let setter = property_setter(tn, field, env)?;
                    call_setter(setter, tn, field, obj.clone(), v)?;
                    return Ok(());
                }
                return Err(rt(Code::E0541, format!("struct `{tn}` has no field `{field}`")));
            }
            check_field_assign(tn, field, &v)?;
            let track = crate::gc::tracks_in(fields, &v);
            fields.borrow_mut().insert(field.to_string(), v);
            if track {
                crate::gc::note_container(obj);
            }
            Ok(())
        }
        other => Err(rt(Code::E0540,
            format!("cannot set field `{field}` on {}", type_name(other)),
        )),
    }
}

/// `b[i] = v`.
#[inline(never)]
pub(crate) fn set_index(b: Value, i: Value, v: Value) -> EvalResult<()> {
    let i = num::index(&i).unwrap_or(i);
    let track = match &b {
        Value::List(r) => crate::gc::tracks_in(r, &v),
        Value::Map(r) => crate::gc::tracks_in(r, &v),
        _ => false,
    };
    match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let len = xs.borrow().len();
            match norm_index(idx, len) {
                Some(i) => {
                    xs.borrow_mut()[i] = v;
                    if track {
                        crate::gc::note_container(&Value::List(xs));
                    }
                    Ok(())
                }
                None => Err(rt(Code::E0502,
                    format!("index {idx} out of range: the list has {len} elements"),
                )),
            }
        }
        (Value::Map(m), Value::Str(key)) => {
            m.borrow_mut().insert((*key).clone(), v);
            if track {
                crate::gc::note_container(&Value::Map(m));
            }
            Ok(())
        }
        (b, i) => Err(rt(Code::E0540,
            no_index_assign(&b, &i),
        )),
    }
}

/// A leitura de `obj.field op= …`: o valor actual e, se for uma propriedade, o setter dela (lê-se pelo
/// getter, escreve-se pelo setter).
#[inline(never)]
pub(crate) fn read_place(obj: &Value, field: &str, env: &Env) -> EvalResult<(Value, Option<Value>)> {
    let Value::Struct { type_name: tn, fields } = obj else {
        return Err(rt(Code::E0540, format!("cannot set field `{field}` on {}", type_name(obj))));
    };
    check_private(tn, field, env)?;
    if let Some(v) = fields.borrow().get(field) {
        return Ok((v.clone(), None));
    }
    if is_moved(&fields.borrow()) {
        return Err(moved(tn, fields));
    }
    let getter = find_method(tn, &format!("@get:{field}"), env)
        .ok_or_else(|| rt(Code::E0541, format!("struct `{tn}` has no field `{field}`")))?;
    let setter = property_setter(tn, field, env)?;
    Ok((call(getter, vec![obj.clone()])?, Some(setter)))
}

/// A escrita que completa um [`read_place`].
#[inline(never)]
pub(crate) fn write_place(obj: &Value, field: &str, setter: Option<Value>, new: Value) -> EvalResult<()> {
    let Value::Struct { type_name: tn, fields } = obj else {
        return Err(rt(Code::E0540, format!("cannot set field `{field}` on {}", type_name(obj))));
    };
    if let Some(setter) = setter {
        return call_setter(setter, tn, field, obj.clone(), new);
    }
    check_field_assign(tn, field, &new)?;
    let track = crate::gc::tracks_in(fields, &new);
    let old = fields.borrow_mut().insert(field.to_string(), new);
    drop(old);
    if track {
        crate::gc::note_container(obj);
    }
    Ok(())
}

/// A leitura de `b[i] op= …`: o valor actual e, numa lista, a posição já normalizada.
#[inline(never)]
pub(crate) fn read_slot(b: &Value, i: &Value) -> EvalResult<(Value, usize)> {
    let wide = num::index(i);
    let i = wide.as_ref().unwrap_or(i);
    match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let xs = xs.borrow();
            let pos = norm_index(*idx, xs.len()).ok_or_else(|| {
                rt(Code::E0502, format!("index {idx} out of range: the list has {} elements", xs.len()))
            })?;
            Ok((xs[pos].clone(), pos))
        }
        (Value::Map(m), Value::Str(key)) => match m.borrow().get(key.as_str()) {
            Some(v) => Ok((v.clone(), 0)),
            None => Err(rt(Code::E0553, format!("key `{key}` not found"))),
        },
        (b, i) => Err(rt(Code::E0540, no_index_assign(b, i))),
    }
}

/// A escrita que completa um [`read_slot`].
#[inline(never)]
pub(crate) fn write_slot(b: &Value, i: &Value, pos: usize, new: Value) -> EvalResult<()> {
    let wide = num::index(i);
    let i = wide.as_ref().unwrap_or(i);
    let track = match (b, i) {
        (Value::List(xs), Value::Int(idx)) => {
            let track = crate::gc::tracks_in(xs, &new);
            // O RHS pode ter encolhido a lista (`xs[0] += xs.pop()`): re-verifica o
            // índice ANTES de escrever — antes era um pânico de índice (E0500).
            let mut xs = xs.borrow_mut();
            let now = xs.len();
            match xs.get_mut(pos) {
                Some(slot) => *slot = new,
                None => {
                    return Err(rt(Code::E0502, format!(
                        "index {idx} out of range: the list shrank to {now} elements \
                         while evaluating the right-hand side of the compound assignment"
                    )))
                }
            }
            track
        }
        (Value::Map(m), Value::Str(key)) => {
            let track = crate::gc::tracks_in(m, &new);
            // O RHS pode ter removido a chave (`m["a"] += m.remove("a")`): a escrita
            // NÃO pode desaparecer em silêncio. Semântica de `m[k] = v` (e do Python):
            // re-insere a chave no fim, com o valor calculado.
            m.borrow_mut().insert((**key).clone(), new);
            track
        }
        (b, i) => return Err(rt(Code::E0540, no_index_assign(b, i))),
    };
    if track {
        crate::gc::note_container(b);
    }
    Ok(())
}

#[cold]
#[inline(never)]
pub(crate) fn not_declared(name: &str) -> Control {
    rt(Code::E0426, format!("cannot assign to `{name}`: it was not declared (use `let {name} = …`)"))
}

#[cold]
#[inline(never)]
pub(crate) fn not_bool(v: &Value) -> Control {
    let hint = if crate::modules::is_column(v) {
        "\n  hint: a column has one value per row: use it in .filter(…), or take one value with .to_list()"
    } else {
        ""
    };
    rt(Code::E0505, format!("condition must be a boolean, but it is {}{hint}", crate::value::kind_name(v)))
}

#[cold]
#[inline(never)]
pub(crate) fn no_arm() -> Control {
    rt(Code::E0547, "no match arm matched the value (add a `_` arm)")
}

/// Os elementos de um `for` que não é preguiçoso, copiados no início: mudar a colecção no corpo não
/// afecta as voltas. Um mapa dá a chave (1 variável) ou o par `(chave, valor)`.
#[inline(never)]
pub(crate) fn for_items(iterable: Value, vars: usize) -> EvalResult<Vec<Value>> {
    Ok(match iterable {
        // Um temporário não precisa de cópia: ninguém mais o vê.
        Value::List(xs) => match Rc::try_unwrap(xs) {
            Ok(xs) => xs.into_inner().into(),
            Err(xs) => xs.borrow().to_vec(),
        },
        Value::Map(m) => m
            .borrow()
            .iter()
            .map(|(k, v)| {
                let key = Value::Str(Rc::new(k.clone()));
                if vars == 1 {
                    key
                } else {
                    Value::Tuple(Rc::new(vec![key, v.clone()]))
                }
            })
            .collect(),
        Value::Set(s) => s.borrow().to_vec(),
        // Um `Loader` dá os lotes da época 0 (`l.epoch(e)` escolhe outra) (AEP-0046 §1).
        Value::Object { ref type_name, ref data } if type_name.as_str() == "Loader" => {
            match data.downcast_ref::<ayize_stdlib::loader::Loader>() {
                Some(l) => crate::modules::loader_epoch_batches(l, 0),
                None => return Err(rt(Code::E0504, "bad Loader")),
            }
        }
        // Deque: snapshot da frente para trás (mutá-la no corpo não afecta a volta).
        Value::Object { ref type_name, ref data } if type_name.as_str() == "Deque" => {
            match data.downcast_ref::<crate::ds::DequeCell>() {
                Some(d) => crate::ds::deque_items(d),
                None => return Err(rt(Code::E0504, "bad Deque")),
            }
        }
        other => {
            return Err(rt(Code::E0504,
                format!("`for` only iterates over lists, maps, sets, bytes, deques, loaders and iterators, but this is {}", type_name(&other)),
            ))
        }
    })
}

#[cold]
#[inline(never)]
pub(crate) fn bad_arg(sig: &crate::typing::Sig, param: Name, check: &crate::typing::Check, v: &Value) -> Control {
    rt(Code::E0554, format!(
        "`{}`: parameter `{param}` expects {}, got {}",
        sig.fn_name,
        check.describe(),
        crate::typing::explain_mismatch(check, v)
    ))
}

#[cold]
#[inline(never)]
pub(crate) fn bad_let(name: &str, check: &crate::typing::Check, v: &Value) -> Control {
    rt(Code::E0566, format!(
        "`let {name}` is annotated as {}, but the value is {}",
        check.describe(),
        crate::typing::explain_mismatch(check, v)
    ))
}

#[cold]
#[inline(never)]
pub(crate) fn bad_ret(sig: &crate::typing::Sig, check: &crate::typing::Check, v: &Value) -> Control {
    rt(Code::E0555, format!(
        "`{}` is declared to return {}, but returned {}",
        sig.fn_name,
        check.describe(),
        crate::typing::explain_mismatch(check, v)
    ))
}

/// Limite de uma string construída por `repeat` (1 GiB). Acima disto o processo
/// abortaria por falta de memória em vez de devolver um erro-valor (E0559).
pub const MAX_STR_BYTES: usize = ayize_stdlib::strings::MAX_BYTES;

/// Limite de elementos de um range MATERIALIZADO (`let xs = 0..n`) — 2^25 ≈ 33,5M
/// inteiros (~1 GiB de `Value`s). Um `for i in 0..n` é preguiçoso e não tem limite.
pub const MAX_RANGE_LEN: usize = 1 << 25;

/// Índice de caracteres de uma string grande, em cache (ver [`str_char_at`]).
pub(crate) struct StrIndex {
    /// Mantém a string viva: o endereço do `Rc` é a chave, e assim não pode ser
    /// reutilizado por outra string enquanto a entrada existir.
    s: Rc<String>,
    /// Offsets em bytes de cada carácter (vazio se a string for ASCII).
    offsets: Vec<u32>,
    chars: usize,
}

// A cache é de UMA entrada (`TaskCtx::str_index`): o padrão quente é
// `for i in 0..n { s[i] }` sobre a mesma string. As strings são imutáveis
// (`Rc<String>` sem `RefCell`), por isso o índice nunca fica desactualizado.

/// Strings abaixo deste tamanho (bytes) são indexadas directamente — mais barato
/// que a cache.
const STR_INDEX_MIN: usize = 64;

/// `s[idx]` por CARÁCTER (code point), com negativos a contar do fim. Devolve
/// `(nº de caracteres, carácter)`. Antes era O(n) por acesso (colectava todos os
/// chars): um ciclo de 200k `s[i]` levava 13,5 s. Agora: ASCII → O(1) directo;
/// não-ASCII grande → índice de offsets construído uma vez e reutilizado.
fn str_char_at(s: &Rc<String>, idx: i64) -> (usize, Option<char>) {
    if s.len() < STR_INDEX_MIN {
        let n = s.chars().count();
        return (n, norm_index(idx, n).and_then(|i| s.chars().nth(i)));
    }
    task_ctx::with(|t| {
        let mut slot = t.str_index.borrow_mut();
        let hit = matches!(&*slot, Some(e) if Rc::ptr_eq(&e.s, s));
        if !hit {
            let (offsets, chars) = if s.is_ascii() {
                (Vec::new(), s.len())
            } else {
                let o: Vec<u32> = s.char_indices().map(|(b, _)| b as u32).collect();
                let n = o.len();
                (o, n)
            };
            *slot = Some(StrIndex { s: s.clone(), offsets, chars });
        }
        let e = slot.as_ref().expect("cache acabada de preencher");
        let n = e.chars;
        let c = norm_index(idx, n).and_then(|i| {
            let b = if e.offsets.is_empty() { i } else { e.offsets[i] as usize };
            s[b..].chars().next()
        });
        (n, c)
    })
}

/// Membro de módulo inexistente — ou PRIVADO (`_`-prefixado: não exportado, E0557).
#[cold]
#[inline(never)]
fn missing_member(mname: &str, name: &str) -> Control {
    if name.starts_with('_') {
        rt(Code::E0557, format!(
            "`{mname}.{name}` is private to module `{mname}` (names starting with `_` are not exported)"
        ))
    } else {
        rt(Code::E0544, format!("module `{mname}` has no member `{name}`"))
    }
}

/// A função de `spawn m.f(..)`, com `m` já avaliado.
pub(crate) fn spawn_member(m: &Value, name: &str) -> EvalResult<crate::conc::Target> {
    let Value::Module { name: mname, items } = m else {
        return Err(rt(Code::E0575, SPAWN_TARGET));
    };
    match items.get(name) {
        Some(f) => crate::conc::Target::of(f).ok_or_else(|| {
            rt(Code::E0575, format!("`{mname}.{name}` cannot run in a task: spawn needs a top-level function of a `.az` file, not a native one"))
        }),
        None if name.starts_with('_') => Err(missing_member(mname, name)),
        None => Err(rt(Code::E0575, format!("module `{mname}` has no function `{name}` to spawn"))),
    }
}

/// Encontra o método `name` de um struct de tipo `tn`. Um tipo declarado resolve os
/// métodos no env do módulo que o DEFINE (identidade qualificada, ver `typing`) — o
/// `struct P` + `impl P` homónimo do chamador não pode sequestrar um `lib.P`. Tipos
/// sem registo (models, proxies antigos) mantêm o lookup no env do chamador.
#[inline(never)]
pub(crate) fn find_method(tn: &str, name: &str, env: &Env) -> Option<Value> {
    match crate::typing::type_info(tn) {
        Some(info) => lookup(&info.env, &format!("{}#{name}", info.bare)),
        None => lookup(env, &format!("{tn}#{name}")),
    }
}

/// O método `name` de um tipo declarado, sem o env de quem chama.
pub(crate) fn find_method_in(tn: &str, name: &str) -> Option<Value> {
    let info = crate::typing::type_info(tn)?;
    lookup(&info.env, &format!("{}#{name}", info.bare))
}

/// Corre um setter. Uma atribuição (`x.prop = v`) não tem onde pôr um valor de retorno,
/// por isso um `Err(...)` devolvido pelo setter (ex.: validação) NÃO pode ser descartado
/// em silêncio: vira um erro de runtime que o nomeia.
fn call_setter(setter: Value, tn: &str, field: &str, obj: Value, v: Value) -> EvalResult<()> {
    match call(setter, vec![obj, v])? {
        Value::Result(false, e) => Err(rt(
            Code::E0612,
            format!(
                "the setter of `{tn}.{field}` returned Err({}) — an assignment cannot return it; \
                 use a method (e.g. `x.set_{field}(v)?`) when the caller should handle the error",
                crate::value::display(&e)
            ),
        )),
        _ => Ok(()),
    }
}

/// O setter da propriedade `tn.field`, ou E0612 se ela for só de leitura.
fn property_setter(tn: &str, field: &str, env: &Env) -> EvalResult<Value> {
    find_method(tn, &format!("@set:{field}"), env).ok_or_else(|| {
        rt(
            Code::E0612,
            format!("property `{tn}.{field}` is read-only — add `@setter fn {field}(self, value)` to assign it"),
        )
    })
}

/// O nome qualificado do tipo `name` (`P`, ou `lib.P`), visto de `env`.
pub(crate) fn struct_name(name: &str, env: &Env) -> Rc<String> {
    if let Some((binding, bare)) = name.split_once('.') {
        return match crate::env::import_env(env, binding) {
            Some(module) => struct_name(bare, &module),
            None => Rc::new(match crate::env::import_label(env, binding) {
                Some(label) => format!("{label}.{bare}"),
                None => name.to_string(),
            }),
        };
    }
    match lookup(env, name) {
        Some(Value::Struct { type_name, .. })
            if crate::typing::type_info(&type_name).is_some_and(|i| i.bare == name) =>
        {
            type_name
        }
        _ => Rc::new(name.to_string()),
    }
}

/// `p` com os nomes de struct e das variantes qualificados, como os vê `env`. Uma variante `Tom` do módulo `lib`
/// fica `lib.Tom` (ver [`is_variant`]).
///
/// PORQUÊ: um valor construído no módulo `lib` tem o tipo `lib.P`, e o padrão escrito lá diz só `P`. Sem
/// isto, o padrão nunca casava dentro de um módulo importado e o `match` caía no `_`, calado.
pub(crate) fn qualify_pattern(p: &Pattern, env: &Env) -> Pattern {
    let all = |ps: &[Pattern]| ps.iter().map(|p| qualify_pattern(p, env)).collect();
    match p {
        Pattern::Struct { name, fields, rest } => Pattern::Struct {
            name: struct_name(name, env).as_ref().clone(),
            fields: fields.iter().map(|(f, p)| (f.clone(), qualify_pattern(p, env))).collect(),
            rest: *rest,
        },
        Pattern::Ctor(name, ps) => {
            let name = match name.split_once('.') {
                // `Ok` e `Err` também são os do `Result`, que não é de nenhum módulo.
                None if matches!(name.as_str(), "Ok" | "Err") => name.clone(),
                None => match crate::env::home(env) {
                    module if module.is_empty() => name.clone(),
                    module => format!("{module}.{name}"),
                },
                Some((binding, bare)) => match crate::env::import_label(env, binding) {
                    Some(module) => format!("{module}.{bare}"),
                    None => name.clone(),
                },
            };
            Pattern::Ctor(name, all(ps))
        }
        Pattern::Tuple(ps) => Pattern::Tuple(all(ps)),
        Pattern::Or(ps) => Pattern::Or(all(ps)),
        Pattern::List { before, rest, after } => Pattern::List { before: all(before), rest: *rest, after: all(after) },
        Pattern::Int(_) | Pattern::Str(_) | Pattern::Bool(_) | Pattern::Wildcard | Pattern::Binding(_) | Pattern::Nil => p.clone(),
    }
}

/// O [`eval_struct_lit`] com os campos já avaliados. `written` são os nomes pela ordem da fonte.
pub(crate) fn make_struct<'a>(
    name: &str,
    written: impl Iterator<Item = &'a str>,
    mut map: HashMap<String, Value>,
    env: &Env,
) -> EvalResult<Value> {
    // O nome do tipo resolve-se pelo proxy ligado no env do módulo (`P` → `lib.P`).
    let qual = struct_name(name, env);
    let info = crate::typing::type_info(&qual);
    if let (None, Some((binding, bare))) = (&info, name.split_once('.')) {
        // Num worker não há declarações para ver; no REPL, é um nome que o módulo não tem.
        if crate::env::import_env(env, binding).is_some() || crate::env::import_label(env, binding).is_none() {
            return Err(missing_member(binding, bare));
        }
    }
    if let Some(info) = info {
        if name.contains('.') {
            if let Some((f, _)) = info.fields.iter().find(|(f, _)| f.starts_with('_')) {
                check_private(&qual, f, env)?;
            }
        }
        for fname in written {
            if !info.fields.iter().any(|(f, _)| f == fname) {
                return Err(no_field(&qual, &info, fname));
            }
        }
        let missing: Vec<&str> = info
            .fields
            .iter()
            .filter(|(f, _)| !map.contains_key(f))
            .map(|(f, _)| f.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(rt(Code::E0556, format!(
                "struct `{qual}` literal is missing field(s): {}", missing.join(", ")
            )));
        }
        for (fname, _) in &info.fields {
            if let Some(v) = map.get(fname) {
                check_field(&qual, &info, fname, v)?;
            }
        }
    } else if ayize_parser::model::literal_fields(&qual).is_some() {
        map = crate::train::library_struct(&qual, map).map_err(native_err)?;
    }
    Ok(Value::Struct { type_name: qual, fields: Rc::new(RefCell::new(map)) })
}

/// `P { ..base, campos }` (AEP-0057): um `P` com os campos de `base`, salvo os escritos. Só copia `base` se
/// alguém mais a vir.
pub(crate) fn struct_from(name: &str, base: Value, new: Vec<(String, Value)>, env: &Env) -> EvalResult<Value> {
    let wrong = |got: &str| rt(Code::E0556, format!("`{name} {{ ..base }}` needs a `{name}` as base, got {got}"));
    let Value::Struct { type_name: tn, fields } = base else { return Err(wrong(type_name(&base))) };
    let qual = struct_name(name, env);
    if qual != tn {
        return Err(wrong(&format!("a `{tn}`")));
    }
    for (fname, _) in &new {
        check_private(&qual, fname, env)?;
    }
    if let Some(info) = crate::typing::type_info(&qual) {
        for (fname, v) in &new {
            check_field(&qual, &info, fname, v)?;
        }
    }
    let len = fields.borrow().len();
    let fields = own::<_, (String, Value)>(fields, len);
    fields.borrow_mut().extend(new);
    if crate::typing::type_info(&qual).is_none() && ayize_parser::model::literal_fields(&qual).is_some() {
        let all = crate::train::library_struct(&qual, fields.take()).map_err(native_err)?;
        *fields.borrow_mut() = all;
    }
    Ok(Value::Struct { type_name: tn, fields })
}

/// A etiqueta do módulo do tipo `tn`; vazia para um tipo do programa.
pub(crate) fn module_of(tn: &str) -> &str {
    tn.rsplit_once('.').map_or("", |(m, _)| m)
}

/// Um campo `_x` só se usa no ficheiro que declara o tipo (E0557; AEP-0075, D3).
#[inline]
fn check_private(tn: &str, field: &str, env: &Env) -> EvalResult<()> {
    if field.starts_with('_') { check_home(tn, field, env) } else { Ok(()) }
}

#[inline(never)]
fn check_home(tn: &str, field: &str, env: &Env) -> EvalResult<()> {
    let module = module_of(tn);
    if crate::env::is_home(env, module) {
        return Ok(());
    }
    // Os structs da biblioteca, e o que não é um campo, seguem as regras de sempre.
    if !crate::typing::type_info(tn).is_some_and(|i| i.fields.iter().any(|(f, _)| f == field)) {
        return Ok(());
    }
    let owner = if module.is_empty() { "the file that declares it".to_string() } else { format!("module `{module}`") };
    Err(rt(Code::E0557, format!("the field `{tn}.{field}` is private to {owner} (names starting with `_` are not exported)")))
}

/// O campo `fname` existe em `qual` e aceita `v` (E0556).
fn check_field(qual: &str, info: &crate::typing::TypeInfo, fname: &str, v: &Value) -> EvalResult<()> {
    let Some((_, check)) = info.fields.iter().find(|(f, _)| f == fname) else {
        return Err(no_field(qual, info, fname));
    };
    if check.matches(v) {
        return Ok(());
    }
    Err(rt(
        Code::E0556,
        format!("field `{qual}.{fname}` expects {}, got {}", check.describe(), crate::typing::explain_mismatch(check, v)),
    ))
}

fn no_field(qual: &str, info: &crate::typing::TypeInfo, fname: &str) -> Control {
    let known: Vec<&str> = info.fields.iter().map(|(f, _)| f.as_str()).collect();
    rt(Code::E0556, format!("struct `{qual}` has no field `{fname}` (fields: {})", known.join(", ")))
}

/// Atribuição a um campo de um struct declarado: o valor tem de respeitar o tipo do
/// campo (E0556) — sem isto, `p.x = "s"` desfazia a validação do literal.
#[inline(never)]
fn check_field_assign(tn: &str, field: &str, v: &Value) -> EvalResult<()> {
    if let Some(info) = crate::typing::type_info(tn) {
        if let Some((_, check)) = info.fields.iter().find(|(f, _)| f == field) {
            if !check.matches(v) {
                return Err(rt(Code::E0556, format!(
                    "field `{tn}.{field}` expects {}, got {}",
                    check.describe(),
                    crate::typing::explain_mismatch(check, v)
                )));
            }
        }
    }
    Ok(())
}

/// Despacho PÚBLICO de um método built-in sobre um valor nativo (lista/conjunto/mapa/string/…)
/// — o MESMO `builtin_method` que o interpretador usa, exposto para a ponte de marshalling do backend
/// nativo (`ayize-rt-std`, AEP-0022 Fase 3). É o caminho honesto para as funções de ordem superior
/// de lista (`map`/`filter`/`reduce`/`find`/`sort_by`/`flat_map`/…): o nativo marshala o receptor e
/// o callback (este último como um `Value::NativeClosure` trampolim) e chama esta função, que corre
/// EXACTAMENTE a lógica do interpretador (`map` chama `call` por elemento, etc.) — equivalência por
/// construção. `Err(msg)` com o código `E05xx`/`E0542` se o método for desconhecido ou falhar.
pub fn dispatch_builtin_method(recv: &Value, name: &str, args: &[Value]) -> Result<Value, String> {
    match builtin_method(recv, name, args) {
        Some(r) => r.map_err(|c| c.into_message()),
        None => Err(crate::codes::err(Code::E0542,
            format!("`{}` has no method `{name}`", crate::value::type_name(recv)),
        )),
    }
}

/// Métodos built-in sobre valores nativos (listas, strings, tuplos). Devolve
/// `None` se `name` não for um método built-in do tipo de `recv` (segue para o
/// despacho de métodos de `type`). `Some(Err)` se for o método certo com aridade
/// errada.
/// Métodos O(n) (ou mais) de listas, conjuntos, strings e mapas — candidatos a correr fora do
/// token sobre dados grandes ([`crate::conc::native`]). Os restantes são O(1)/O(k) pequenos.
const LIST_HEAVY: &[&str] = &[
    "contains", "reverse", "sort", "index_of", "sum", "join", "min", "max", "mean", "unique",
    "flatten", "zip", "enumerate", "count", "sort_desc", "extend",
];
const SET_HEAVY: &[&str] = &["union", "inter", "diff", "to_list"];
const STR_HEAVY: &[&str] = &[
    "bytes", "upper", "lower", "trim", "contains", "replace", "split", "chars", "index_of",
    "reverse", "lines", "count", "rfind", "capitalize", "trim_start", "trim_end", "repeat",
];
const MAP_HEAVY: &[&str] = &["keys", "values", "entries", "merge"];

fn builtin_method(recv: &Value, name: &str, args: &[Value]) -> Option<EvalResult<Value>> {
    // `.len()` — comum a listas, strings e tuplos.
    if name == "len" {
        if !args.is_empty() {
            return Some(Err(rt(Code::E0545, "`len` takes no arguments".to_string())));
        }
        return match recv {
            Value::List(xs) => Some(Ok(Value::Int(xs.borrow().len() as i64))),
            Value::Set(s) => Some(Ok(Value::Int(s.borrow().len() as i64))),
            Value::Tuple(xs) => Some(Ok(Value::Int(xs.len() as i64))),
            Value::Str(s) => Some(Ok(Value::Int(s.chars().count() as i64))),
            Value::Map(m) => Some(Ok(Value::Int(m.borrow().len() as i64))),
            Value::Bytes(b) => Some(Ok(Value::Int(b.len() as i64))),
            _ => None,
        };
    }
    if let Some(r) = num::method(recv, name, args) {
        return Some(r);
    }
    if let Err(m) = crate::arity::check(recv, name, args) {
        return Some(Err(native_err(m)));
    }
    if let Value::Decimal(d) = recv {
        return Some(decimal::method(**d, name, args).map_err(native_err));
    }
    if name == "to_decimal" {
        if let Some(r) = decimal::convert(recv, args) {
            return Some(r.map_err(native_err));
        }
    }
    // Os métodos O(n) dos contentores e strings seguem a regra GERAL (`conc::native`): sobre
    // dados grandes e sem callbacks, correm fora do token do escalonador. Os O(1) (`push`,
    // `get`, `first`, …) ficam sempre no token — senão cada chamada num ciclo seria um ponto de
    // troca de tarefa. As formas com callback (`map(fn)`, `sort_by(fn)`, …) ficam no token
    // (`may_call_back`) e cedem a vez nas chamadas (`maybe_yield`).
    let heavy = match recv {
        Value::List(_) => LIST_HEAVY.contains(&name),
        Value::Set(_) => SET_HEAVY.contains(&name),
        Value::Str(_) => STR_HEAVY.contains(&name),
        Value::Map(_) => MAP_HEAVY.contains(&name),
        Value::Bytes(_) => crate::bytes::HEAVY.contains(&name),
        _ => false,
    };
    let run = || -> Option<EvalResult<Value>> {
        // Métodos de lista (mutam in-place, como o `Rc<RefCell>` permite).
        if let Value::List(xs) = recv {
            return Some(list_method(xs, name, args));
        }
        // Métodos de conjunto (add/contains/remove/union/inter/diff — ver modules::set_method).
        if let Value::Set(s) = recv {
            let track = name == "add" && args.first().is_some_and(|v| crate::gc::tracks_in(s, v));
            let r = crate::modules::set_method(s, name, args).map_err(native_err);
            if track {
                crate::gc::note_container(recv);
            }
            return Some(r);
        }
        // Métodos de string.
        if let Value::Str(s) = recv {
            return Some(str_method(s, name, args));
        }
        // Métodos de mapa.
        if let Value::Map(m) = recv {
            return Some(map_method(m, name, args));
        }
        if let Value::Bytes(b) = recv {
            return Some(crate::bytes::method(b, name, args).map_err(native_err));
        }
        None
    };
    if matches!(recv, Value::List(_) | Value::Set(_) | Value::Str(_) | Value::Map(_) | Value::Bytes(_)) {
        if heavy {
            let mut inputs: Vec<&Value> = vec![recv];
            inputs.extend(args.iter());
            return crate::conc::native(&inputs, run);
        }
        return run();
    }
    if let Value::Result(ok, inner) = recv {
        return result_method(*ok, inner, name, args);
    }
    None
}

/// Métodos de `Result`: a forma fluente (`r.unwrap_or(x)`, `r.map(f)`), a ler da esquerda para a
/// direita como o resto da linguagem (as funções livres mantêm-se). `None` = não é um deles.
fn result_method(ok: bool, inner: &Rc<Value>, name: &str, args: &[Value]) -> Option<EvalResult<Value>> {
    // Verificada mesmo quando não vai ser chamada: `Err(e).map(3)` é um engano, não um `Err`.
    let func = || crate::fp::callable(args.first(), name).map_err(native_err);
    let same = || Value::Result(ok, inner.clone());
    let apply = |f: Value| call(f, vec![(**inner).clone()]);
    Some(match name {
        "unwrap_or" => match args.first() {
            // O default é obrigatório (antes faltava em silêncio e virava `nil`).
            None => Err(rt(Code::E0533, "`unwrap_or` needs a default value: r.unwrap_or(d)")),
            Some(default) => Ok(if ok { (**inner).clone() } else { default.clone() }),
        },
        "is_ok" => Ok(Value::Bool(ok)),
        "is_err" => Ok(Value::Bool(!ok)),
        // `map(f)` → `Ok(f(v))`; um `Err` passa.
        "map" => func().and_then(|f| if ok { Ok(Value::Result(true, Rc::new(apply(f)?))) } else { Ok(same()) }),
        // `map_err(f)` → `Err(f(e))`; um `Ok` passa.
        "map_err" => func().and_then(|f| if ok { Ok(same()) } else { Ok(Value::Result(false, Rc::new(apply(f)?))) }),
        // `and_then(f)` → o `Result` de `f(v)`; um `Err` passa.
        "and_then" => func().and_then(|f| {
            if !ok {
                return Ok(same());
            }
            match apply(f)? {
                r @ Value::Result(..) => Ok(r),
                other => Err(rt(Code::E0533, format!(
                    "`and_then` function must return a Result, got {} — to transform the value, use `map(f)`",
                    type_name(&other)
                ))),
            }
        }),
        _ => return None,
    })
}

/// O valor dentro do `Result` que a função de `try_map` devolveu: `Ok(v)`, ou `Err(e)` já embrulhado
/// para sair tal como está.
pub(crate) fn try_map_step(r: Value) -> Result<Result<Value, Value>, String> {
    match r {
        Value::Result(true, v) => Ok(Ok(Rc::try_unwrap(v).unwrap_or_else(|v| (*v).clone()))),
        e @ Value::Result(false, _) => Ok(Err(e)),
        other => Err(crate::codes::err(Code::E0533, format!(
            "`try_map` function must return a Result, got {} — if it cannot fail, use `map(f)`",
            type_name(&other)
        ))),
    }
}

/// Os grupos de `group_by`, pela ordem em que cada chave aparece. As chaves comparam-se com o `==` da
/// linguagem; as `int`, `bool` e `string` têm um índice, para o custo ser linear.
#[derive(Default)]
struct Groups {
    groups: Vec<(Value, Vec<Value>)>,
    index: std::collections::HashMap<GroupKey, usize>,
    /// Os grupos cuja chave não está no índice (`float`, tuplos, structs, …).
    loose: Vec<usize>,
}

#[derive(PartialEq, Eq, Hash)]
enum GroupKey {
    Int(i64),
    Bool(bool),
    Str(Rc<String>),
}

impl Groups {
    fn add(&mut self, key: Value, x: Value) {
        let hashed = match &key {
            Value::Int(n) => Some(GroupKey::Int(*n)),
            Value::Bool(b) => Some(GroupKey::Bool(*b)),
            Value::Str(s) => Some(GroupKey::Str(s.clone())),
            _ => None,
        };
        // Uma chave indexada pode ser igual a uma que o não está (`1 == 1.0`), e vice-versa.
        let at = match &hashed {
            Some(h) => {
                self.index.get(h).copied().or_else(|| self.loose.iter().copied().find(|&i| self.groups[i].0 == key))
            }
            None => self.groups.iter().position(|(k, _)| *k == key),
        };
        if let Some(i) = at {
            self.groups[i].1.push(x);
            return;
        }
        let i = self.groups.len();
        match hashed {
            Some(h) => {
                self.index.insert(h, i);
            }
            None => self.loose.push(i),
        }
        self.groups.push((key, vec![x]));
    }
}

/// Ordem total entre valores comparáveis (números entre si; strings entre si). `None` se
/// os tipos não forem comparáveis. Usada pelo `sort`.
fn cmp_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
        (Value::Int(x), Value::Float(y)) => (*x as f64).partial_cmp(y),
        (Value::Float(x), Value::Int(y)) => x.partial_cmp(&(*y as f64)),
        (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
        (Value::Bytes(x), Value::Bytes(y)) => Some(x[..].cmp(&y[..])),
        (Value::Decimal(_), _) | (_, Value::Decimal(_)) => decimal::cmp(a, b),
        (Value::Num(..), _) | (_, Value::Num(..)) => num::cmp(a, b),
        _ => Some(crate::modules::timestamp(a)?.cmp(&crate::modules::timestamp(b)?)),
    }
}

/// Ordem TOTAL para `sort`/`sort_by`/`sort_desc`: `NaN` vai SEMPRE para o fim (em
/// ambos os sentidos, como o `na_position="last"` do pandas). Antes, um `NaN` dava
/// `Equal` contra tudo — uma relação não-transitiva que deixava a lista meio-ordenada
/// conforme a posição do `NaN` (auditoria 2026-12). Pares não comparáveis dariam `Equal`
/// e deixariam a lista por ordenar em silêncio: quem chama recusa-os antes, com [`sortable`].
fn sort_cmp(a: &Value, b: &Value, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let is_nan = |v: &Value| num::as_f64(v).is_some_and(f64::is_nan);
    match (is_nan(a), is_nan(b)) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            let o = cmp_values(a, b).unwrap_or(Ordering::Equal);
            if desc { o.reverse() } else { o }
        }
    }
}

/// `true` se [`cmp_values`] ordena todos estes valores entre si: só números, só strings, só
/// bytes ou só `Timestamp`. É a condição de `sort` e `sort_desc` (nos elementos) e de `sort_by` (nas chaves).
fn sortable<'a>(vals: impl Iterator<Item = &'a Value> + Clone) -> bool {
    // Um `decimal` não se compara com um `float`.
    let number = |v: &Value| matches!(v, Value::Int(_) | Value::Num(..) | Value::Decimal(_));
    vals.clone().all(|v| matches!(v, Value::Int(_) | Value::Float(_) | Value::Num(..)))
        || vals.clone().all(|v| number(v) && num::as_f64(v).is_none_or(|_| num::as_int(v).is_some()))
        || vals.clone().all(|v| matches!(v, Value::Str(_)))
        || vals.clone().all(|v| matches!(v, Value::Bytes(_)))
        || vals.clone().all(|v| crate::modules::timestamp(v).is_some())
}

/// Métodos built-in de lista: `push`/`pop`/`contains`/`get`/`sort`/`reverse`/… (E0542 se
/// desconhecido).
/// Agregação numérica de uma lista (`min`/`max`/`mean`). Lista vazia → `nil`.
/// `min`/`max` preservam `int` se a lista for toda de inteiros; `mean` é sempre float.
fn list_aggregate(xs: &Rc<RefCell<Items>>, op: &str) -> EvalResult<Value> {
    let b = xs.borrow();
    if let Some(Value::Num(k, _)) = b.first() {
        return num::aggregate(&b, *k, op);
    }
    let mut all_int = true;
    let mut ints: Vec<i64> = Vec::new();
    let mut nums: Vec<f64> = Vec::with_capacity(b.len());
    for v in b.iter() {
        match v {
            Value::Int(n) => {
                ints.push(*n);
                nums.push(*n as f64);
            }
            Value::Float(f) => {
                all_int = false;
                nums.push(*f);
            }
            Value::Decimal(_) => return decimal::aggregate(&b, op),
            other => {
                return Err(rt(Code::E0546, format!("`{op}` needs numbers, found {}", type_name(other))))
            }
        }
    }
    if nums.is_empty() {
        return Ok(Value::Nil);
    }
    // Ints puros: min/max por comparação i64 EXATA — o desvio por f64 perdia precisão
    // acima de 2^53 e podia devolver um inteiro que nem sequer está na lista.
    if all_int && op != "mean" {
        let r = if op == "min" { ints.iter().copied().min() } else { ints.iter().copied().max() };
        if let Some(n) = r {
            return Ok(Value::Int(n));
        }
    }
    // `NaN` propaga (como `numpy.min`/`max`): o `f64::min` ignorava-o em silêncio e
    // `[1.0, NaN].max()` dava `1.0` — um dado inválido passava por válido.
    if op != "mean" && nums.iter().any(|f| f.is_nan()) {
        return Ok(Value::Float(f64::NAN));
    }
    let r = match op {
        "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
        "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        _ => nums.iter().sum::<f64>() / nums.len() as f64, // mean
    };
    Ok(Value::Float(r))
}

/// O segundo argumento de `get(onde, omissão)`, ou nil.
fn or_default(args: &[Value]) -> Value {
    args.get(1).cloned().unwrap_or(Value::Nil)
}

/// `f(x)` como resposta de sim ou não. Outro tipo é erro: contá-lo como `false` escondia o engano.
fn passes(f: &Value, x: Value, method: &str) -> EvalResult<bool> {
    match call(f.clone(), vec![x])? {
        Value::Bool(b) => Ok(b),
        other => Err(rt(Code::E0546,
            format!("`{method}` function must return a boolean, got {}", type_name(&other)),
        )),
    }
}

fn list_method(xs: &Rc<RefCell<Items>>, name: &str, args: &[Value]) -> EvalResult<Value> {
    match name {
        "push" => {
            let v = args
                .first()
                .cloned()
                .ok_or_else(|| rt(Code::E0546, "`push` is missing an argument"))?;
            let track = crate::gc::tracks_in(xs, &v);
            xs.borrow_mut().push(v);
            if track {
                crate::gc::note_container(&Value::List(xs.clone()));
            }
            Ok(Value::Nil)
        }
        // remove e devolve o último elemento; `nil` se a lista estiver vazia.
        "pop" => Ok(xs.borrow_mut().pop().unwrap_or(Value::Nil)),
        // `first`/`last` — o 1.º/último elemento, ou `nil` se a lista estiver vazia (suave).
        "first" => Ok(xs.borrow().first().cloned().unwrap_or(Value::Nil)),
        "last" => Ok(xs.borrow().last().cloned().unwrap_or(Value::Nil)),
        "contains" => {
            let v = args.first().ok_or_else(|| rt(Code::E0546, "`contains` is missing an argument"))?;
            let found = xs.borrow().iter().any(|x| x == v);
            decimal::comparable(name, v, xs.borrow().iter().filter(|_| !found))?;
            Ok(Value::Bool(found))
        }
        // Acesso SEGURO por índice: `nil` fora dos limites (vs `xs[i]`, que dá erro).
        // Regra única: `.get` = suave (nil); `[]` = estrito (erro). Negativos contam
        // do fim em AMBOS (`.get(-1)` = último, igual a `xs[-1]`). `get(i, d)`: `d` em vez de nil.
        "get" => {
            let wide = args.first().and_then(num::index);
            let i = match wide.as_ref().or(args.first()) {
                Some(Value::Int(n)) => *n,
                _ => return Err(rt(Code::E0546, "`get` expects an integer index")),
            };
            let b = xs.borrow();
            Ok(norm_index(i, b.len()).map(|k| b[k].clone()).unwrap_or_else(|| or_default(args)))
        }
        // `reverse()` → nova lista invertida.
        "reverse" => {
            let mut items: Vec<Value> = xs.borrow().to_vec();
            items.reverse();
            Ok(Value::list(items))
        }
        // `sort()` → nova lista ordenada (lista toda de números, de strings ou de bytes);
        // `sort_desc()` → o mesmo, por ordem decrescente.
        "sort" | "sort_desc" => {
            let mut items: Vec<Value> = xs.borrow().to_vec();
            if !sortable(items.iter()) {
                return Err(rt(Code::E0546, format!("`{name}` needs a list of all-numbers, all-strings, all-bytes or all-Timestamps")));
            }
            items.sort_by(|a, b| sort_cmp(a, b, name == "sort_desc"));
            Ok(Value::list(items))
        }
        // `index_of(v)` → índice da 1ª ocorrência, ou -1 se não existir.
        "index_of" => {
            let v = args.first().ok_or_else(|| rt(Code::E0546, "`index_of` needs an argument"))?;
            let pos = xs.borrow().iter().position(|x| x == v).map(|i| i as i64).unwrap_or(-1);
            decimal::comparable(name, v, xs.borrow().iter().filter(|_| pos < 0))?;
            Ok(Value::Int(pos))
        }
        // `sum()` → soma dos números (int se todos int; senão float). A soma inteira é
        // VERIFICADA: um wraparound silencioso de i64 seria a mesma classe de bug que
        // o E0521 do `int_binop` existe para matar.
        "sum" => {
            if let Some(Value::Num(k, _)) = xs.borrow().first() {
                return num::aggregate(&xs.borrow(), *k, name);
            }
            let mut int_acc = 0i64;
            let mut float_acc = 0f64;
            let mut is_float = false;
            let mut overflowed = false;
            for v in xs.borrow().iter() {
                match v {
                    Value::Int(n) => {
                        let (s, o) = int_acc.overflowing_add(*n);
                        int_acc = s;
                        overflowed |= o;
                        float_acc += *n as f64;
                    }
                    Value::Float(f) => {
                        is_float = true;
                        float_acc += f;
                    }
                    Value::Decimal(_) => return decimal::aggregate(&xs.borrow(), name),
                    other => {
                        return Err(rt(Code::E0546, format!("`sum` needs numbers, found {}", type_name(other))))
                    }
                }
            }
            if is_float {
                Ok(Value::Float(float_acc))
            } else if overflowed {
                Err(rt(Code::E0521, "integer overflow in `sum` (result exceeds the i64 range)"))
            } else {
                Ok(Value::Int(int_acc))
            }
        }
        // `join(sep)` — junta uma lista de strings com o separador → string (inverso do split).
        "join" => {
            let sep = match args.first() {
                Some(Value::Str(s)) => s.to_string(),
                _ => return Err(rt(Code::E0546, "`join` expects a string separator")),
            };
            let borrow = xs.borrow();
            let mut parts = Vec::with_capacity(borrow.len());
            for x in borrow.iter() {
                match x {
                    Value::Str(s) => parts.push(s.to_string()),
                    other => {
                        return Err(rt(Code::E0546,
                            format!("`join` needs a list of strings, found {}", type_name(other)),
                        ))
                    }
                }
            }
            Ok(Value::Str(Rc::new(parts.join(&sep))))
        }
        // `map(f)` — aplica `f` a cada elemento → nova lista. `f` é uma função/closure.
        "map" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`map` needs a function"))?;
            let items: Vec<Value> = xs.borrow().to_vec(); // snapshot (f não segura o borrow)
            let mut out = Vec::with_capacity(items.len());
            for x in items {
                out.push(call(f.clone(), vec![x])?);
            }
            Ok(Value::list(out))
        }
        // `reduce(f, init)` — a terceira perna do banco (a par de `map`/`filter`):
        // dobra a lista da esquerda p/ a direita, `acc = f(acc, x)`.
        "reduce" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`reduce` needs a function"))?;
            let mut acc = args.get(1).cloned().ok_or_else(|| {
                rt(Code::E0533, "`reduce` needs an initial value: reduce(f, init)")
            })?;
            let items: Vec<Value> = xs.borrow().to_vec();
            for x in items {
                acc = call(f.clone(), vec![acc, x])?;
            }
            Ok(acc)
        }
        // Agregações numéricas comuns (números; lista vazia → nil p/ min/max/mean).
        "min" | "max" | "mean" => list_aggregate(xs, name),
        // `any(f)`/`all(f)` — algum/todos os elementos passam em `f`; pára no primeiro que decide.
        // Sem `f`, a lista é ela própria de booleanos. O argumento nunca é ignorado: `xs.any(f)`
        // chegou a responder `false` sem chamar `f`.
        "any" | "all" => {
            let want = name == "any";
            let Some(f) = args.first() else {
                let hit = xs.borrow().iter().any(|v| matches!(v, Value::Bool(true)) == want);
                return Ok(Value::Bool(hit == want));
            };
            // Verificado antes do ciclo: numa lista vazia, `call` nunca o diria.
            if crate::fp::callable(Some(f), name).is_err() {
                return Err(rt(Code::E0546, format!("`{name}` expects a function, got {}", type_name(f))));
            }
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            for x in snap {
                if passes(f, x, name)? == want {
                    return Ok(Value::Bool(want));
                }
            }
            Ok(Value::Bool(!want))
        }
        // `filter(f)` — mantém os elementos em que `f(x)` é `true`. `f` devolve um bool.
        "filter" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`filter` needs a function"))?;
            let items: Vec<Value> = xs.borrow().to_vec();
            let mut out = Vec::new();
            for x in items {
                if passes(&f, x.clone(), name)? {
                    out.push(x);
                }
            }
            Ok(Value::list(out))
        }
        // `find(f)` → 1.º elemento onde `f(x)` é true, ou nil. `position(f)` → índice ou -1.
        "find" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`find` needs a function"))?;
            // Snapshot ANTES de chamar código do utilizador: um `for x in xs.borrow().clone()`
            // mantém o `Ref` temporário vivo durante TODO o ciclo, e um callback que mutasse
            // a lista (`xs.push(..)`) rebentava num pânico de double-borrow (E0500).
            let snap: Vec<Value> = xs.borrow().to_vec();
            for x in snap {
                if passes(&f, x.clone(), name)? {
                    return Ok(x);
                }
            }
            Ok(Value::Nil)
        }
        "position" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`position` needs a function"))?;
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            for (i, x) in snap.into_iter().enumerate() {
                if passes(&f, x, name)? {
                    return Ok(Value::Int(i as i64));
                }
            }
            Ok(Value::Int(-1))
        }
        // `count(v)` → quantas vezes `v` ocorre (por igualdade).
        "count" => {
            let v = args.first().ok_or_else(|| rt(Code::E0546, "`count` needs an argument"))?;
            decimal::comparable(name, v, xs.borrow().iter())?;
            Ok(Value::Int(xs.borrow().iter().filter(|x| *x == v).count() as i64))
        }
        "is_empty" => Ok(Value::Bool(xs.borrow().is_empty())),
        // `sort_by(f)` → ordena pela chave `f(x)`; as chaves têm de se comparar entre si.
        "sort_by" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`sort_by` needs a key function"))?;
            let mut keyed: Vec<(Value, Value)> = Vec::new();
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            for x in snap {
                let k = call(f.clone(), vec![x.clone()])?;
                keyed.push((k, x));
            }
            if !sortable(keyed.iter().map(|(k, _)| k)) {
                return Err(rt(Code::E0546, "`sort_by` needs a key function that returns all-numbers, all-strings, all-bytes or all-Timestamps"));
            }
            keyed.sort_by(|a, b| sort_cmp(&a.0, &b.0, false));
            Ok(Value::list(keyed.into_iter().map(|(_, x)| x).collect()))
        }
        // `unique()` → remove duplicados preservando a ordem.
        "unique" => {
            let mut seen: Vec<Value> = Vec::new();
            for x in xs.borrow().iter() {
                if !seen.iter().any(|y| y == x) {
                    seen.push(x.clone());
                }
            }
            Ok(Value::list(seen))
        }
        // `flatten()` → achata um nível; `flat_map(f)` → map + flatten.
        "flatten" => {
            let mut out = Vec::new();
            for x in xs.borrow().iter() {
                match x {
                    Value::List(inner) => out.extend(inner.borrow().iter().cloned()),
                    other => out.push(other.clone()),
                }
            }
            Ok(Value::list(out))
        }
        "flat_map" => {
            let f = args.first().cloned().ok_or_else(|| rt(Code::E0546, "`flat_map` needs a function"))?;
            let mut out = Vec::new();
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            for x in snap {
                match call(f.clone(), vec![x])? {
                    Value::List(inner) => out.extend(inner.borrow().iter().cloned()),
                    other => out.push(other),
                }
            }
            Ok(Value::list(out))
        }
        // `try_map(f)` → `f` devolve um `Result`: `Ok` com todos os valores, ou o primeiro `Err`.
        "try_map" => {
            let f = crate::fp::callable(args.first(), name).map_err(native_err)?;
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            let mut out = Vec::with_capacity(snap.len());
            for x in snap {
                match try_map_step(call(f.clone(), vec![x])?).map_err(native_err)? {
                    Ok(v) => out.push(v),
                    Err(e) => return Ok(e),
                }
            }
            Ok(Value::Result(true, Rc::new(Value::list(out))))
        }
        // `group_by(f)` → `[(chave, [elementos])]`, pela ordem em que cada chave aparece. São pares e
        // não um mapa porque as chaves de um mapa têm de ser strings.
        "group_by" => {
            let f = crate::fp::callable(args.first(), name).map_err(native_err)?;
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            let mut groups = Groups::default();
            for x in snap {
                let key = call(f.clone(), vec![x.clone()])?;
                groups.add(key, x);
            }
            let pairs = groups.groups.into_iter().map(|(k, xs)| Value::Tuple(Rc::new(vec![k, Value::list(xs)])));
            Ok(Value::list(pairs.collect()))
        }
        // `partition(f)` → `(os que passam, os que não passam)`.
        "partition" => {
            let f = crate::fp::callable(args.first(), name).map_err(native_err)?;
            let snap: Vec<Value> = xs.borrow().to_vec(); // snapshot (ver `find`)
            let (mut yes, mut no) = (Vec::new(), Vec::new());
            for x in snap {
                if passes(&f, x.clone(), name)? { yes.push(x) } else { no.push(x) }
            }
            Ok(Value::Tuple(Rc::new(vec![Value::list(yes), Value::list(no)])))
        }
        // `zip(other)` → lista de tuplos `(a, b)` (até ao mais curto).
        "zip" => {
            let other = match args.first() {
                Some(Value::List(o)) => o.borrow().clone(),
                _ => return Err(rt(Code::E0546, "`zip` expects a list")),
            };
            let me = xs.borrow();
            let out: Vec<Value> = me
                .iter()
                .zip(other.iter())
                .map(|(a, b)| Value::Tuple(Rc::new(vec![a.clone(), b.clone()])))
                .collect();
            Ok(Value::list(out))
        }
        // `enumerate()` → lista de tuplos `(índice, elemento)`.
        "enumerate" => {
            let out: Vec<Value> = xs
                .borrow()
                .iter()
                .enumerate()
                .map(|(i, x)| Value::Tuple(Rc::new(vec![Value::Int(i as i64), x.clone()])))
                .collect();
            Ok(Value::list(out))
        }
        // `slice(a, b)` / `take(n)` / `drop(n)` → sublistas (índices saturados).
        "slice" => {
            let b = xs.borrow();
            let pick = |v: Option<&Value>| -> EvalResult<usize> {
                match v {
                    Some(Value::Int(n)) if *n >= 0 => Ok((*n as usize).min(b.len())),
                    _ => Err(rt(Code::E0546, "`slice` expects two non-negative integers")),
                }
            };
            let (a, e) = (pick(args.first())?, pick(args.get(1))?);
            if a > e {
                return Err(rt(Code::E0546, format!("`slice` start ({a}) is after end ({e})")));
            }
            Ok(Value::list(b[a..e].to_vec()))
        }
        "take" => {
            let n = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`take` expects a non-negative integer")),
            };
            let b = xs.borrow();
            Ok(Value::list(b[..n.min(b.len())].to_vec()))
        }
        "drop" => {
            let n = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`drop` expects a non-negative integer")),
            };
            let b = xs.borrow();
            Ok(Value::list(b[n.min(b.len())..].to_vec()))
        }
        // Cópias alteradas (AEP-0057). O índice é o de `xs[i]`.
        "with" | "without" => {
            let xs = Value::List(xs.clone());
            if !updates(&xs, name, args) {
                let want = if name == "with" { "(index, value), with an integer index" } else { "an integer index" };
                return Err(rt(Code::E0546, format!("`{name}` expects {want}")));
            }
            update(xs, name, args)
        }
        // mutações: `insert(i, v)`, `remove_at(i)`, `extend(other)`, `clear()`.
        "insert" => {
            let i = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`insert` expects (index, value)")),
            };
            let v = args.get(1).cloned().ok_or_else(|| rt(Code::E0546, "`insert` expects (index, value)"))?;
            let track = crate::gc::tracks_in(xs, &v);
            {
                let mut b = xs.borrow_mut();
                if i > b.len() {
                    return Err(rt(Code::E0546, format!("`insert` index {i} out of bounds (len {})", b.len())));
                }
                b.insert(i, v);
            }
            if track {
                crate::gc::note_container(&Value::List(xs.clone()));
            }
            Ok(Value::Nil)
        }
        "remove_at" => {
            let i = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`remove_at` expects an index")),
            };
            let mut b = xs.borrow_mut();
            if i >= b.len() {
                return Err(rt(Code::E0546, format!("`remove_at` index {i} out of bounds (len {})", b.len())));
            }
            Ok(b.remove(i))
        }
        "extend" => {
            let other = match args.first() {
                Some(Value::List(o)) => o.borrow().clone(),
                _ => return Err(rt(Code::E0546, "`extend` expects a list")),
            };
            let track = other.iter().any(|v| crate::gc::tracks_in(xs, v));
            xs.borrow_mut().extend(other);
            if track {
                crate::gc::note_container(&Value::List(xs.clone()));
            }
            Ok(Value::Nil)
        }
        "clear" => {
            xs.borrow_mut().clear();
            Ok(Value::Nil)
        }
        _ => Err(rt(Code::E0542, format!("list has no method `{name}`"))),
    }
}

/// Métodos built-in de mapa: `keys`/`values`/`contains`/`get`. Erro (E0542) se desconhecido.
fn map_method(
    m: &Rc<RefCell<crate::value::OrderedMap<Value>>>,
    name: &str,
    args: &[Value],
) -> EvalResult<Value> {
    let key_arg = |i: usize| -> EvalResult<String> {
        match args.get(i) {
            Some(Value::Str(s)) => Ok((**s).clone()),
            Some(other) => Err(rt(Code::E0546,
                format!("`{name}` expects a string key, got {}", type_name(other)),
            )),
            None => Err(rt(Code::E0546, format!("`{name}` is missing a key argument"))),
        }
    };
    match name {
        "keys" => Ok(Value::list(
            m.borrow()
                .iter()
                .map(|(k, _)| Value::Str(Rc::new(k.clone())))
                .collect(),
        )),
        "values" => Ok(Value::list(
            m.borrow().iter().map(|(_, v)| v.clone()).collect(),
        )),
        // `contains` — pertença de uma chave (também via `k in mapa`). Uma só grafia,
        // consistente com `set.contains`.
        "contains" => {
            let k = key_arg(0)?;
            Ok(Value::Bool(m.borrow().contains_key(&k)))
        }
        // `get` devolve nil se a chave não existir (acesso seguro, vs `m[k]`); `get(k, d)` devolve `d`.
        // Uma chave que existe com o valor nil dá nil: a omissão é para a chave que falta.
        "get" => {
            let k = key_arg(0)?;
            Ok(m.borrow().get(&k).cloned().unwrap_or_else(|| or_default(args)))
        }
        // `remove(k)` → remove a chave e devolve o valor (ou nil se ausente).
        "remove" => {
            let k = key_arg(0)?;
            Ok(m.borrow_mut().remove_key(&k).unwrap_or(Value::Nil))
        }
        // `merge(other)` → copia as entradas de `other` (sobrescreve as existentes).
        "merge" => {
            let other = match args.first() {
                Some(Value::Map(o)) => o.borrow().clone(),
                _ => return Err(rt(Code::E0546, "`merge` expects a map")),
            };
            let track = other.values().any(|v| crate::gc::tracks_in(m, v));
            {
                let mut b = m.borrow_mut();
                for (k, v) in other {
                    b.insert(k, v);
                }
            }
            if track {
                crate::gc::note_container(&Value::Map(m.clone()));
            }
            Ok(Value::Nil)
        }
        // Cópias alteradas (AEP-0057).
        "with" | "without" | "with_all" => {
            let m = Value::Map(m.clone());
            if !updates(&m, name, args) {
                if name == "with_all" {
                    return Err(rt(Code::E0546, "`with_all` expects a map"));
                }
                key_arg(0)?;
                return Err(rt(Code::E0546, "`with` expects (key, value)"));
            }
            update(m, name, args)
        }
        // `entries()` → lista de tuplos `(chave, valor)`.
        "entries" => Ok(Value::list(
            m.borrow()
                .iter()
                .map(|(k, v)| Value::Tuple(Rc::new(vec![Value::Str(Rc::new(k.clone())), v.clone()])))
                .collect(),
        )),
        "is_empty" => Ok(Value::Bool(m.borrow().is_empty())),
        _ => Err(rt(Code::E0542, format!("map has no method `{name}`"))),
    }
}

/// Argumento de string posicional para um método built-in.
fn str_arg(args: &[Value], i: usize, method: &str) -> EvalResult<String> {
    match args.get(i) {
        Some(Value::Str(s)) => Ok(s.to_string()),
        Some(other) => Err(rt(Code::E0546,
            format!(
                "`{method}` expects a string argument, got {}",
                type_name(other)
            ),
        )),
        None => Err(rt(Code::E0546, format!("`{method}` is missing an argument"))),
    }
}

/// Métodos built-in de string. Erro (E0542) se o método não existir.
fn str_method(s: &str, name: &str, args: &[Value]) -> EvalResult<Value> {
    let s_val = |x: String| Ok(Value::Str(Rc::new(x)));
    match name {
        "to_bytes" => Ok(crate::bytes::value(s.as_bytes().to_vec())),
        "bytes" => Ok(Value::list(
            s.bytes().map(|b| Value::Int(b as i64)).collect(),
        )),
        "upper" => s_val(s.to_uppercase()),
        "lower" => s_val(s.to_lowercase()),
        "trim" => s_val(s.trim().to_string()),
        "contains" => Ok(Value::Bool(s.contains(&str_arg(args, 0, "contains")?))),
        "starts_with" => Ok(Value::Bool(s.starts_with(&str_arg(
            args,
            0,
            "starts_with",
        )?))),
        "ends_with" => Ok(Value::Bool(s.ends_with(&str_arg(args, 0, "ends_with")?))),
        "replace" => s_val(s.replace(&str_arg(args, 0, "replace")?, &str_arg(args, 1, "replace")?)),
        "split" => {
            let sep = str_arg(args, 0, "split")?;
            let parts: Vec<Value> = if sep.is_empty() {
                s.chars()
                    .map(|c| Value::Str(Rc::new(c.to_string())))
                    .collect()
            } else {
                s.split(&sep)
                    .map(|p| Value::Str(Rc::new(p.to_string())))
                    .collect()
            };
            Ok(Value::list(parts))
        }
        // `chars()` → lista de strings de 1 carácter.
        "chars" => Ok(Value::list(
            s.chars().map(|c| Value::Str(Rc::new(c.to_string()))).collect(),
        )),
        // `to_int()`/`to_float()` → Result (parse seguro; compõe com `?`). Espaços nas pontas
        // são ignorados.
        "to_int" => Ok(match s.trim().parse::<i64>() {
            Ok(n) => Value::Result(true, Rc::new(Value::Int(n))),
            Err(_) => Value::Result(false, Rc::new(Value::Str(Rc::new(format!("cannot parse `{s}` as int"))))),
        }),
        "to_float" => Ok(match s.trim().parse::<f64>() {
            Ok(x) => Value::Result(true, Rc::new(Value::Float(x))),
            Err(_) => Value::Result(false, Rc::new(Value::Str(Rc::new(format!("cannot parse `{s}` as float"))))),
        }),
        "to_decimal" => Ok(decimal::parse(s)),
        // `index_of(sub)` → índice (em caracteres) da 1ª ocorrência, ou -1.
        "index_of" => {
            let sub = str_arg(args, 0, "index_of")?;
            let pos = match s.find(&sub) {
                Some(byte) => s[..byte].chars().count() as i64,
                None => -1,
            };
            Ok(Value::Int(pos))
        }
        // `repeat(n)` → a string repetida `n` vezes.
        "repeat" => {
            let n = match args.first() {
                Some(Value::Int(k)) if *k >= 0 => *k as usize,
                _ => return Err(rt(Code::E0546, "`repeat` expects a non-negative integer")),
            };
            // `s.repeat(n)` com `len * n` acima do limite abortava (capacity overflow /
            // OOM) em vez de devolver um erro.
            match s.len().checked_mul(n) {
                Some(total) if total <= MAX_STR_BYTES => s_val(s.repeat(n)),
                _ => Err(rt(Code::E0559, format!(
                    "`repeat({n})` of a {}-byte string exceeds the string size limit ({MAX_STR_BYTES} bytes)",
                    s.len()
                ))),
            }
        }
        // `slice(start, end)` → substring por caracteres `[start, end)` (índices saturados).
        "slice" => {
            let chars: Vec<char> = s.chars().collect();
            let idx = |i: usize| -> Result<usize, Control> {
                match args.get(i) {
                    Some(Value::Int(n)) if *n >= 0 => Ok((*n as usize).min(chars.len())),
                    _ => Err(rt(Code::E0546, "`slice` expects two non-negative integer indices")),
                }
            };
            let (a, b) = (idx(0)?, idx(1)?);
            if a > b {
                return Err(rt(Code::E0546, format!("`slice` start ({a}) is after end ({b})")));
            }
            s_val(chars[a..b].iter().collect())
        }
        "trim_start" => s_val(s.trim_start().to_string()),
        "trim_end" => s_val(s.trim_end().to_string()),
        "is_empty" => Ok(Value::Bool(s.is_empty())),
        "reverse" => s_val(s.chars().rev().collect()),
        // `lines()` → lista de linhas (sem o `\n`).
        "lines" => Ok(Value::list(
            s.lines().map(|l| Value::Str(Rc::new(l.to_string()))).collect(),
        )),
        // `count(sub)` → número de ocorrências (não sobrepostas) de `sub`.
        "count" => {
            let sub = str_arg(args, 0, "count")?;
            Ok(Value::Int(if sub.is_empty() { 0 } else { s.matches(&sub).count() as i64 }))
        }
        // `rfind(sub)` → índice (em caracteres) da ÚLTIMA ocorrência, ou -1.
        "rfind" => {
            let sub = str_arg(args, 0, "rfind")?;
            let pos = match s.rfind(&sub) {
                Some(byte) => s[..byte].chars().count() as i64,
                None => -1,
            };
            Ok(Value::Int(pos))
        }
        // `capitalize()` → primeira letra maiúscula, resto minúsculo.
        "capitalize" => {
            s_val(ayize_stdlib::strings::capitalize(s))
        }
        // `pad_start(width, [ch])` / `pad_end(...)` → preenche até `width` caracteres.
        "pad_start" | "pad_end" => {
            let width = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(rt(Code::E0546, "`pad` expects a non-negative width")),
            };
            let ch = match args.get(1) {
                Some(Value::Str(c)) if c.chars().count() == 1 => c.chars().next().unwrap(),
                None => ' ',
                _ => return Err(rt(Code::E0546, "`pad` fill must be a single character")),
            };
            s_val(ayize_stdlib::strings::pad(s, width, ch, name == "pad_start").map_err(native_err)?)
        }
        _ => Err(rt(Code::E0542, format!("string has no method `{name}`"))),
    }
}

/// O que toda a chamada faz à entrada: conta a profundidade (até o `DepthGuard` morrer) e cede a vez.
#[inline]
fn enter_call() -> EvalResult<DepthGuard> {
    // Limite de profundidade (H2): apanha recursão infinita/patológica como erro
    // limpo, em vez de deixar a stack do SO transbordar e abortar o processo.
    let depth = task_ctx::with(|t| {
        let n = t.call_depth.get() + 1;
        t.call_depth.set(n);
        if n > t.max_call_depth.get() {
            t.max_call_depth.set(n);
        }
        n
    });
    let guard = DepthGuard;
    if depth > MAX_CALL_DEPTH {
        return Err(too_deep());
    }
    // preempção cooperativa também na recursão (um `fn f() { f2() }` sem ciclos).
    crate::conc::maybe_yield().map_err(native_err)?;
    Ok(guard)
}

#[cold]
#[inline(never)]
pub(crate) fn too_deep() -> Control {
    rt(Code::E0522, format!("recursion limit exceeded ({MAX_CALL_DEPTH}); possible infinite recursion"))
}

/// Chama uma closure ou função nativa.
pub fn call(f: Value, args: Vec<Value>) -> EvalResult<Value> {
    let _guard = enter_call()?;
    let f = num::callable(&f).cloned().unwrap_or(f);
    let args = if crate::named::has_names(&args) && matches!(f, Value::NativeFn(_) | Value::Native(_)) {
        crate::named::function(&f, args).map_err(native_err)?
    } else {
        args
    };
    match f {
        Value::Closure(c) => {
            let who = if c.name.is_empty() { "<lambda>" } else { &*c.name };
            let args = if matches!(args.last(), Some(Value::KwArgs(_))) {
                bind_named(who, &c.params, args)?
            } else if args.len() == c.params.len() {
                args
            } else {
                return Err(wrong_arity(who, &c.params, args.len()));
            };
            let mut regs = crate::vm::Regs::new();
            args.into_iter().enumerate().for_each(|(i, a)| regs.set(i, a));
            crate::vm::run(c, regs)
        }
        Value::Native(nf) => {
            let v = nf(&args);
            #[cfg(debug_assertions)]
            crate::sigcheck::function(&Value::Native(nf), &args, Ok(&v));
            Ok(v)
        }
        // Funções de módulo e builtins falíveis: a regra GERAL (`conc::native`) — sobre dados
        // grandes, e sem nada que possa chamar código `.az`, correm fora do token do escalonador.
        // Ficam sempre no token os builtins O(1) e os de concorrência (`len`, `close`, …).
        Value::NativeFn(nf) => {
            let r = if crate::is_token_bound_builtin(nf) {
                nf(&args)
            } else {
                let inputs: Vec<&Value> = args.iter().collect();
                crate::conc::native(&inputs, || nf(&args))
            };
            #[cfg(debug_assertions)]
            crate::sigcheck::function(&Value::NativeFn(nf), &args, r.as_ref().map_err(String::as_str));
            r.map_err(native_err)
        }
        // Callback nativo (trampolim, AEP-0022 Fase 3): invoca o thunk, que marshala os args
        // para o `fn_ptr` nativo (despachando pela aridade real, 1 ou 2) e de volta. A função
        // içada nativa usa só os params que declara; uma aridade não suportada → `Err` no thunk
        // (idêntico ao erro de aridade de uma closure `.az`). `nc.arity` fica reservado (a célula
        // nativa não expõe a aridade declarada) — por isso a validação é no thunk.
        Value::NativeClosure(nc) => (nc.thunk)(&args).map_err(native_err),
        // Construtor de variante com campos: `Circle(2.0)` → Value::Enum.
        Value::EnumCtor { enum_name, variant, arity } => {
            if args.len() != arity {
                return Err(rt(Code::E0579,
                    format!(
                        "enum constructor `{variant}` expects {arity} field(s), got {}",
                        args.len()
                    ),
                ));
            }
            Ok(Value::Enum { enum_name, variant, payload: Rc::new(args) })
        }
        other => Err(rt(Code::E0530,
            format!("cannot call a value of type {}", type_name(&other)),
        )),
    }
}

/// Os argumentos de uma chamada com nomes, pela ordem dos parâmetros: os posicionais por posição e depois os
/// outros por nome. Fora do frame quente de `call` (H2).
#[inline(never)]
fn bind_named(who: &str, params: &[Name], mut args: Vec<Value>) -> EvalResult<Vec<Value>> {
    let kw = match args.pop() {
        Some(Value::KwArgs(kw)) => kw,
        other => {
            args.extend(other);
            Rc::new(Vec::new())
        }
    };
    let given = args.len() + kw.len();
    let mut bound: Vec<Option<Value>> = args.into_iter().map(Some).take(params.len()).collect();
    bound.resize(params.len(), None);
    for (k, v) in kw.iter() {
        match params.iter().position(|p| *p == *k) {
            Some(i) => bound[i] = Some(v.clone()),
            // Um named arg sem parâmetro correspondente é um ERRO — um typo (`verbos:` por `verbose:`)
            // que desaparecesse em silêncio é exatamente a classe de falha que o pilar #1 proíbe.
            None => return Err(unknown_kwarg(who, k, params)),
        }
    }
    let missing: Vec<&str> = params.iter().zip(&bound).filter(|(_, v)| v.is_none()).map(|(p, _)| p.as_str()).collect();
    if !missing.is_empty() {
        return Err(missing_args(who, params, given, &missing));
    }
    Ok(bound.into_iter().flatten().collect())
}

/// Uma chamada só com posicionais tem de trazer um argumento por parâmetro.
#[cold]
#[inline(never)]
fn wrong_arity(who: &str, params: &[Name], given: usize) -> Control {
    if given > params.len() {
        return rt(Code::E0581, format!("`{who}` expects {} argument(s), got {given}", params.len()));
    }
    let missing: Vec<&str> = params[given..].iter().map(|p| p.as_str()).collect();
    missing_args(who, params, given, &missing)
}

#[cold]
fn missing_args(who: &str, params: &[Name], given: usize, missing: &[&str]) -> Control {
    rt(Code::E0581, format!(
        "`{who}` expects {} argument(s), got {given} (missing: {})",
        params.len(),
        missing.join(", ")
    ))
}

/// Corre os defers acumulados em ordem LIFO. Correm SEMPRE ao sair do bloco —
/// inclusive quando o bloco termina com erro. Devolve o primeiro erro de um defer.
/// Erro de kwarg desconhecido — `#[cold]`: fora do frame quente de `call` (H2).
#[cold]
#[inline(never)]
fn unknown_kwarg(who: &str, k: &str, params: &[Name]) -> Control {
    rt(Code::E0581,
        format!("`{who}` has no parameter `{k}` (parameters: {})", params.join(", ")))
}

/// Erro de overflow de range inclusivo — `#[cold]`: fora dos frames quentes (H2).
#[cold]
#[inline(never)]
fn range_overflow() -> Control {
    rt(Code::E0521, "integer overflow: inclusive range ends at i64::MAX")
}

/// Quem desempacota, para os erros de [`unpack`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unpack {
    /// `for a, b in …` (E0504).
    For,
    /// `let (a, b) = …` (E0551, E0552).
    Let,
}

/// Os `n` valores de um tuplo ou de uma lista com exactamente esse tamanho.
pub(crate) fn unpack(item: Value, n: usize, who: Unpack) -> EvalResult<Vec<Value>> {
    let parts: Vec<Value> = match item {
        Value::Tuple(xs) => (*xs).clone(),
        Value::List(xs) => xs.borrow().to_vec(),
        other => {
            let t = type_name(&other);
            return Err(match who {
                Unpack::For => rt(Code::E0504, format!("cannot destructure {t} into {n} names")),
                Unpack::Let => rt(Code::E0551, format!("cannot destructure a value of type {t} (expected a tuple or list)")),
            });
        }
    };
    if parts.len() != n {
        let got = parts.len();
        return Err(match who {
            Unpack::For => rt(Code::E0504, format!("destructuring expected {n} values, got {got}")),
            Unpack::Let => rt(Code::E0552, format!("destructuring mismatch: {n} names but the value has {got} element(s)")),
        });
    }
    Ok(parts)
}

/// Normaliza um índice (suporta negativos: `-1` = último). `None` se ficar fora dos limites.
/// `xs + ys`. Se `xs` for a única referência à lista, ela cresce em vez de se copiar.
pub(crate) fn concat(xs: Value, ys: &Value) -> Value {
    let (Value::List(a), Value::List(b)) = (&xs, ys) else { return xs };
    if Rc::strong_count(a) > 1 {
        let (a, b) = (a.borrow(), b.borrow());
        let mut out = Vec::with_capacity(a.len() + b.len());
        crate::profile::copied::<Value>(a.len());
        out.extend_from_slice(&a);
        out.extend_from_slice(&b);
        return Value::list(out);
    }
    a.borrow_mut().extend_from_slice(&b.borrow());
    xs
}

/// `c`, ou uma cópia se alguém mais a vir. `len`: quantos `E` tem.
fn own<T: Clone, E>(c: Rc<RefCell<T>>, len: usize) -> Rc<RefCell<T>> {
    if Rc::strong_count(&c) == 1 {
        return c;
    }
    crate::profile::copied::<E>(len);
    let copy = c.borrow().clone();
    Rc::new(RefCell::new(copy))
}

/// Se `recv.name(args)` é uma das cópias alteradas da linguagem (AEP-0057). Com os argumentos errados não
/// é: o erro é o do caminho normal.
pub(crate) fn updates(recv: &Value, name: &str, args: &[Value]) -> bool {
    if args.iter().any(|a| matches!(a, Value::KwArgs(_))) {
        return false;
    }
    matches!(
        (recv, name, args),
        (Value::List(_), "with", [Value::Int(_), _])
            | (Value::List(_), "without", [Value::Int(_)])
            | (Value::Map(_), "with", [Value::Str(_), _])
            | (Value::Map(_), "without", [Value::Str(_)])
            | (Value::Map(_), "with_all", [Value::Map(_)])
            | (Value::Set(_), "with" | "without", [_])
    )
}

/// Faz o que [`updates`] reconheceu. Só copia o contentor se alguém mais o vir.
pub(crate) fn update(recv: Value, name: &str, args: &[Value]) -> EvalResult<Value> {
    match (recv, args) {
        (Value::List(xs), [Value::Int(n), rest @ ..]) => {
            let len = xs.borrow().len();
            let i = norm_index(*n, len)
                .ok_or_else(|| rt(Code::E0502, format!("index {n} out of range: the list has {len} elements")))?;
            let xs = own::<_, Value>(xs, len);
            match rest {
                [v] => xs.borrow_mut()[i] = v.clone(),
                _ => drop(xs.borrow_mut().remove(i)),
            }
            Ok(Value::List(xs))
        }
        (Value::Map(m), args) => {
            // `m.with_all(m)`: conta duas vezes, e por isso copia.
            let len = m.borrow().len();
            let m = own::<_, (String, Value)>(m, len);
            match args {
                [Value::Str(k), v] => drop(m.borrow_mut().insert(k.to_string(), v.clone())),
                [Value::Str(k)] => drop(m.borrow_mut().remove_key(k)),
                [Value::Map(o)] => {
                    let mut m = m.borrow_mut();
                    for (k, v) in o.borrow().iter() {
                        m.insert(k.clone(), v.clone());
                    }
                }
                _ => {}
            }
            Ok(Value::Map(m))
        }
        (Value::Set(s), [v]) => {
            let len = s.borrow().len();
            let s = own::<_, Value>(s, len);
            if name == "with" {
                s.borrow_mut().insert(v.clone());
            } else {
                let at = s.borrow().position(v);
                if let Some(i) = at {
                    s.borrow_mut().remove(i);
                }
            }
            Ok(Value::Set(s))
        }
        (v, _) => Ok(v),
    }
}

fn norm_index(idx: i64, len: usize) -> Option<usize> {
    let i = if idx < 0 { idx + len as i64 } else { idx };
    if i < 0 || i as usize >= len {
        None
    } else {
        Some(i as usize)
    }
}

/// Casa um padrão com um valor. Devolve `None` se não casa, ou os valores a ligar, pela ordem de
/// [`Pattern::names`]. `loose`: fora de um `match`, em que `(a, b)` também desfaz uma lista de dois, como
/// sempre fez o `let`.
pub(crate) fn pattern_match(pat: &Pattern, v: &Value, loose: bool) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    matches(pat, v, loose, &mut out).then_some(out)
}

/// O [`pattern_match`] de um valor que não volta a ser lido, salvo se o padrão não casar: nesse caso fica
/// como estava. O `..r` do fim de uma lista que ninguém mais vê fica com ela, em vez de a copiar
/// (AEP-0057), também quando a lista está num tuplo que ninguém mais vê.
pub(crate) fn pattern_take(pat: &Pattern, v: &mut Value, loose: bool) -> Option<Vec<Value>> {
    if let Some(n) = own_rest(pat, v) {
        let mut out = own_head(pat, v, loose)?;
        out.push(cut(v, n));
        return Some(out);
    }
    let (Pattern::Tuple(ps), Value::Tuple(vs)) = (pat, &mut *v) else { return pattern_match(pat, v, loose) };
    if ps.len() != vs.len() || !ps.iter().zip(vs.iter()).any(|(p, v)| own_rest(p, v).is_some()) {
        return pattern_match(pat, v, loose);
    }
    let Some(vs) = Rc::get_mut(vs) else { return pattern_match(pat, v, loose) };
    // Primeiro confirma-se que tudo casa; só depois se mexe nas listas.
    let mut out = Vec::new();
    let mut cuts = Vec::new();
    for (i, (p, v)) in ps.iter().zip(vs.iter()).enumerate() {
        match own_rest(p, v) {
            Some(n) => {
                out.extend(own_head(p, v, loose)?);
                cuts.push((out.len(), i, n));
                out.push(Value::Nil);
            }
            None if matches(p, v, loose, &mut out) => {}
            None => return None,
        }
    }
    for (at, i, n) in cuts {
        out[at] = cut(&mut vs[i], n);
    }
    Some(out)
}

/// Se `p` é `[.., ..r]` e `v` uma lista que só ele segura: quantos elementos vêm antes de `r`.
fn own_rest(p: &Pattern, v: &Value) -> Option<usize> {
    match (p, v) {
        (Pattern::List { before, rest: Some(Some(_)), after }, Value::List(xs))
            if after.is_empty() && Rc::strong_count(xs) == 1 && crate::vm::reuse() =>
        {
            Some(before.len())
        }
        _ => None,
    }
}

/// O que os elementos antes de `..r` ligam.
fn own_head(p: &Pattern, v: &Value, loose: bool) -> Option<Vec<Value>> {
    let (Pattern::List { before, .. }, Value::List(xs)) = (p, v) else { return None };
    let xs = xs.borrow();
    let mut out = Vec::with_capacity(before.len() + 1);
    let fits = xs.len() >= before.len() && before.iter().zip(xs.iter()).all(|(p, v)| matches(p, v, loose, &mut out));
    fits.then_some(out)
}

/// Tira a lista de `v`, sem os primeiros `n`.
fn cut(v: &mut Value, n: usize) -> Value {
    if let Value::List(xs) = &*v {
        xs.borrow_mut().skip_front(n);
    }
    std::mem::replace(v, Value::Nil)
}

/// Se o padrão `name` (`Tom`, ou `lib.Tom`: ver [`qualify_pattern`]) é a variante `variant` do enum `enum_name`:
/// o mesmo nome, no mesmo módulo.
fn is_variant(name: &str, enum_name: &str, variant: &str) -> bool {
    let Some(module) = name.strip_suffix(variant) else { return false };
    if module.is_empty() && matches!(name, "Ok" | "Err") {
        return true;
    }
    // `lib.` + `Cor`: o que sobra do enum não tem outro prefixo.
    (module.is_empty() || module.ends_with('.')) && enum_name.strip_prefix(module).is_some_and(|e| !e.contains('.'))
}

fn matches(pat: &Pattern, v: &Value, loose: bool, out: &mut Vec<Value>) -> bool {
    let all = |ps: &[Pattern], vs: &[Value], out: &mut Vec<Value>| {
        ps.len() == vs.len() && ps.iter().zip(vs).all(|(p, v)| matches(p, v, loose, out))
    };
    match (pat, v) {
        (Pattern::Wildcard, _) | (Pattern::Nil, Value::Nil) => true,
        (Pattern::Binding(_), v) => {
            out.push(v.clone());
            true
        }
        (Pattern::Int(n), Value::Int(m)) => n == m,
        (Pattern::Int(n), Value::Num(..)) => num::as_int(v) == Some((*n).into()),
        (Pattern::Int(n), Value::Decimal(d)) => d.to_int() == Some((*n).into()),
        (Pattern::Bool(b), Value::Bool(m)) => b == m,
        (Pattern::Str(s), Value::Str(m)) => s == m.as_str(),
        (Pattern::Ctor(name, ps), Value::Result(ok, inner)) => {
            name == (if *ok { "Ok" } else { "Err" }) && all(ps, std::slice::from_ref(&**inner), out)
        }
        (Pattern::Ctor(name, ps), Value::Enum { enum_name, variant, payload }) => {
            is_variant(name, enum_name, variant) && all(ps, payload, out)
        }
        (Pattern::Tuple(ps), Value::Tuple(vs)) => all(ps, vs, out),
        (Pattern::Tuple(ps), Value::List(vs)) if loose => all(ps, &vs.borrow(), out),
        (Pattern::List { before, rest, after }, Value::List(vs)) => {
            let vs = vs.borrow();
            let (b, a) = (before.len(), after.len());
            if vs.len() < b + a || (rest.is_none() && vs.len() != b + a) {
                return false;
            }
            let end = vs.len() - a;
            if !all(before, &vs[..b], out) {
                return false;
            }
            if let Some(Some(_)) = rest {
                crate::profile::copied::<Value>(end - b);
                out.push(Value::list(vs[b..end].to_vec()));
            }
            all(after, &vs[end..], out)
        }
        (Pattern::Struct { name, fields, .. }, Value::Struct { type_name, fields: vs }) => {
            let vs = vs.borrow();
            type_name.as_str() == name
                && fields.iter().all(|(f, p)| vs.get(f).is_some_and(|v| matches(p, v, loose, out)))
        }
        (Pattern::Or(ps), v) => {
            let start = out.len();
            for p in ps {
                if matches(p, v, loose, out) {
                    return in_order(p, &ps[0], &mut out[start..]);
                }
                out.truncate(start);
            }
            false
        }
        _ => false,
    }
}

/// Põe os valores que `p` ligou na ordem em que `first` liga os mesmos nomes.
fn in_order(p: &Pattern, first: &Pattern, vs: &mut [Value]) -> bool {
    let (mut have, want) = (p.names(), first.names());
    if have.len() != want.len() {
        return false; // a análise recusa-o (E0625)
    }
    for (i, n) in want.iter().enumerate() {
        match have[i..].iter().position(|h| h == n) {
            Some(j) => {
                have.swap(i, i + j);
                vs.swap(i, i + j);
            }
            None => return false,
        }
    }
    true
}

/// O erro de um valor que não tem a forma do padrão de um `let`, parâmetro, `for` ou compreensão.
#[cold]
#[inline(never)]
pub(crate) fn no_fit(pat: &Pattern, v: &Value) -> Control {
    rt(Code::E0551, format!("cannot destructure {} into `{pat}`: the value does not have that shape", type_name(v)))
}

/// `needle in container`.
#[inline(never)]
pub(crate) fn contains(container: &Value, needle: Value, env: &Env) -> EvalResult<Value> {
    match container {
        // Objecto opaco da stdlib (ex.: `Args`): mesmo despacho que `.contains`.
        Value::Object { type_name, data } => {
            match crate::modules::call_method(type_name, "contains", data, &[needle]) {
                Some(r) => r.map_err(native_err),
                None => Err(rt(Code::E0542, format!("`{type_name}` has no method `contains`"))),
            }
        }
        // Struct do utilizador: método `Tipo#contains` com `self` ligado ao contentor.
        Value::Struct { type_name: tn, .. } => {
            match find_method(tn, "contains", env) {
                Some(m) => call(m, vec![container.clone(), needle]),
                None => Err(rt(Code::E0542, format!("type `{tn}` has no method `contains`"))),
            }
        }
        // list/set/str/map: método built-in partilhado (fonte única de verdade).
        _ => match builtin_method(container, "contains", &[needle]) {
            Some(r) => r,
            None => Err(rt(Code::E0543,
                format!("cannot call method `contains` on {}", type_name(container)),
            )),
        },
    }
}

/// Declara `name` em `env`.
#[inline]
pub(crate) fn bind(env: &Env, name: Name, v: Value) {
    let track = crate::gc::tracks_env(env, &v); // `let f = fn…` liga o escopo à closure
    env.borrow_mut().bind(name, v);
    if track {
        crate::gc::note_env(env);
    }
}

/// O que antecede a falha de um `defer`, anexada a um erro que já vinha a subir.
pub(crate) const DEFER_FAILED: &str = "additionally, a `defer` failed while unwinding";

/// `err`, com a nota de que um `defer` também falhou.
pub(crate) fn defer_failed(err: Control, defer: &Control) -> Control {
    err.with_context(&format!("{DEFER_FAILED}: {}", defer.brief()))
}

/// Mensagem partilhada: controlo de fluxo num ramo de `if`/`match`-expressão.
pub(crate) const EXPR_FLOW: &str =
    "an `if`/`match` used as an expression cannot return/break/continue from a branch";

pub(crate) const GO_NAME: &str = "<spawn go>";

/// O corpo da closure em que `spawn go e` se transforma.
pub(crate) fn go_body(e: &Expr) -> std::sync::Arc<Block> {
    std::sync::Arc::new(vec![Spanned::no_span(0, Stmt::Return(Some(e.clone())))].into())
}

/// Lança a closure de um `spawn go` e devolve a `Task`.
pub(crate) fn launch_go(f: &Value) -> EvalResult<Value> {
    let id = crate::parallel::go(f).map_err(native_err)?;
    Ok(Value::Object {
        type_name: Rc::new("Task".to_string()),
        data: Rc::new(id),
    })
}

pub(crate) const SPAWN_METHOD: &str =
    "spawn expects a call to a top-level function; to use the task, bind it first: `let t = spawn f(x)`, then `t.wait()`";
pub(crate) const SPAWN_TARGET: &str = "spawn expects a call to a top-level function, e.g. `spawn worker(c)`";

/// Os elementos que uma comprehension tira de `it`, copiados antes da primeira volta.
pub(crate) fn comp_values(it: &Value) -> EvalResult<Vec<Value>> {
    match it {
        Value::List(xs) => Ok(xs.borrow().to_vec()),
        Value::Map(m) => Ok(m.borrow().iter().map(|(k, _)| Value::Str(Rc::new(k.clone()))).collect()),
        Value::Str(s) => Ok(s.chars().map(|c| Value::Str(Rc::new(c.to_string()))).collect()),
        Value::Set(s) => Ok(s.borrow().to_vec()),
        Value::Bytes(b) => Ok(b.iter().map(|x| Value::Int(*x as i64)).collect()),
        other => Err(rt(
            Code::E0504,
            format!("comprehension iterates lists, maps, strings, bytes, sets or ranges, not {}", type_name(other)),
        )),
    }
}

pub(crate) fn apply_unop(op: &UnOp, v: Value) -> EvalResult<Value> {
    match (op, &v) {
        // `-i64::MIN` transborda → erro explícito (não panic).
        (UnOp::Neg, Value::Int(n)) => n
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| rt(Code::E0521, format!("integer overflow: -({n})"))),
        (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
        (UnOp::Neg, Value::Num(k, bits)) => num::neg(*k, *bits),
        (UnOp::Neg, Value::Decimal(d)) => Ok(decimal::value(d.neg())),
        (UnOp::BitNot, v) => num::not(v),
        (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
        // `-t` num tensor/Var: elemento-a-elemento (Var: scale(-1), diferenciável).
        // Antes passava no typeck e caía aqui em E0511 — seam accept-but-crash.
        (UnOp::Neg, Value::Object { type_name, .. })
            if type_name.as_str() == "Tensor" || type_name.as_str() == "Var" =>
        {
            crate::modules::tensor_neg(&v).map_err(|m| rt(Code::E0511, m))
        }
        (UnOp::Not | UnOp::Neg, Value::Object { .. }) if crate::modules::is_column(&v) => {
            crate::modules::column_unop(matches!(op, UnOp::Not), &v).map_err(native_err)
        }
        (UnOp::Neg, other) => Err(rt(Code::E0511,
            format!("cannot negate (`-`) a value of type {}", type_name(other)),
        )),
        (UnOp::Not, other) => Err(rt(Code::E0511,
            format!("`!` expects a boolean, but received {}", type_name(other)),
        )),
    }
}

/// O `apply_binop` para a ponte do backend nativo: um operador sobre valores que o runtime nativo só
/// conhece como objectos opacos (`bytes`, tensores) é o MESMO do interpretador.
pub fn dispatch_binop(op: &BinOp, l: Value, r: Value) -> Result<Value, String> {
    apply_binop(op, l, r).map_err(|c| c.into_message())
}

pub(crate) fn apply_binop(op: &BinOp, l: Value, r: Value) -> EvalResult<Value> {
    use Value::*;
    match (&l, &r) {
        (Int(a), Int(b)) => int_binop(op, *a, *b),
        (Float(a), Float(b)) => float_binop(op, *a, *b),
        // Coerção numérica Int↔Float (em vez de devolver `Nil` em silêncio).
        (Int(a), Float(b)) => float_binop(op, *a as f64, *b),
        (Float(a), Int(b)) => float_binop(op, *a, *b as f64),
        (Num(..), Int(_) | Float(_) | Num(..)) | (Int(_) | Float(_), Num(..)) => num::binop(op, &l, &r),
        (Decimal(_), Int(_) | Float(_) | Num(..) | Decimal(_)) | (Int(_) | Float(_) | Num(..), Decimal(_)) => {
            decimal::binop(op, &l, &r)
        }
        (Bool(a), Bool(b)) => bool_binop(op, *a, *b),
        (Str(a), Str(b)) => str_binop(op, a, b),
        (List(a), List(b)) if matches!(op, BinOp::Add) => {
            Ok(concat(List(a.clone()), &List(b.clone())))
        }
        (Bytes(a), Bytes(b)) if matches!(op, BinOp::Add | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge) => {
            Ok(match op {
                BinOp::Add => crate::bytes::value([&a[..], &b[..]].concat()),
                BinOp::Lt => Bool(a[..] < b[..]),
                BinOp::Gt => Bool(a[..] > b[..]),
                BinOp::Le => Bool(a[..] <= b[..]),
                _ => Bool(a[..] >= b[..]),
            })
        }
        // Uma `Column` ou `LazyColumn`: linha a linha (AEP-0072).
        (Object { .. }, _) | (_, Object { .. }) if crate::modules::is_column(&l) || crate::modules::is_column(&r) => {
            crate::modules::column_binop(op, &l, &r).map_err(native_err)
        }
        // Tensores e Vars: `@` (matmul) e `+`/`-`/`*`/`/` (elemento-a-elemento com
        // broadcasting) despacham para tensor_binop. Var → autograd (diferenciável);
        // Tensor → linalg. Antes só @ e + existiam (accept-but-crash no resto).
        (Object { type_name, .. }, Object { .. })
            if (type_name.as_str() == "Tensor" || type_name.as_str() == "Var")
                && matches!(op, BinOp::MatMul | BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) =>
        {
            crate::modules::tensor_binop(op, &l, &r).map_err(|m| rt(Code::E0510, m))
        }
        // Promoção escalar ⊗ tensor (ambas as ordens — importa para `-` e `/`):
        // o escalar difunde como tensor rank-0 pelas regras NumPy.
        (Int(_) | Float(_), Object { type_name, .. }) | (Object { type_name, .. }, Int(_) | Float(_))
            if (type_name.as_str() == "Tensor" || type_name.as_str() == "Var")
                && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) =>
        {
            crate::modules::tensor_scalar_binop(op, &l, &r).map_err(|m| rt(Code::E0510, m))
        }
        // `==` pára no primeiro byte diferente, e o tempo diria onde.
        (Object { type_name: a, .. }, Object { type_name: b, .. })
            if matches!(op, BinOp::Eq | BinOp::Ne) && is_secret(a) && is_secret(b) =>
        {
            Err(rt(
                Code::E0510,
                format!("invalid operation `{}` between {a} and {b} (compare secret keys with `crypto.equal(a, b)`)", op_sym(op)),
            ))
        }
        // Dois `Timestamp` têm ordem; o `==` é o de todos os valores.
        (Object { .. }, Object { .. })
            if matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge)
                && crate::modules::timestamp(&l).is_some()
                && crate::modules::timestamp(&r).is_some() =>
        {
            let (a, b) = (crate::modules::timestamp(&l), crate::modules::timestamp(&r));
            Ok(Bool(match op {
                BinOp::Lt => a < b,
                BinOp::Gt => a > b,
                BinOp::Le => a <= b,
                _ => a >= b,
            }))
        }
        // Um `Frame` não tem igualdade estrutural: `==` daria sempre `false`, e um `if` seguiria em
        // frente com a resposta errada.
        (l, r) if matches!(op, BinOp::Eq | BinOp::Ne) && table_eq_hint(l, r).is_some() => Err(rt(
            Code::E0510,
            format!("`{}` does not compare tables{}", op_sym(op), table_eq_hint(l, r).unwrap_or_default()),
        )),
        // `==`/`!=` estruturais para QUALQUER par (listas, tuplos, mapas, nil, tipos
        // mistos) — usa a igualdade do `Value`. Tipos diferentes ⇒ `!=` (não erro).
        _ if matches!(op, BinOp::Eq | BinOp::Ne) => {
            let eq = l == r;
            Ok(Value::Bool(if matches!(op, BinOp::Eq) { eq } else { !eq }))
        }
        _ => Err(rt(Code::E0510,
            format!(
                "invalid operation `{}` between {} and {}",
                op_sym(op),
                type_name(&l),
                type_name(&r)
            ),
        )),
    }
}

/// A sugestão para um `==` com um `Frame` ou um `Lazy`; `None` se nenhum lado o é. Um
/// `Frame` compara-se com `nil` (o `gather` devolve-o fora da raiz).
fn table_eq_hint(l: &Value, r: &Value) -> Option<&'static str> {
    let is = |v: &Value, t: &str| matches!(v, Value::Object { type_name, .. } if type_name.as_str() == t);
    let frame = |v: &Value| is(v, "Frame") || is(v, "Lazy");
    ((frame(l) || frame(r)) && !matches!((l, r), (Value::Nil, _) | (_, Value::Nil)))
        .then_some("\n  hint: compare their rows: a.to_rows() == b.to_rows()")
}

fn int_binop(op: &BinOp, a: i64, b: i64) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    // Overflow de inteiros é um ERRO explícito (não um panic do Rust nem um
    // wrap silencioso) — a classe de bug "Ariane 5" apanhada com causa raiz.
    let overflow = |sym: &str| rt(Code::E0521, format!("integer overflow: {a} {sym} {b}"));
    Ok(match op {
        Add => Int(a.checked_add(b).ok_or_else(|| overflow("+"))?),
        Sub => Int(a.checked_sub(b).ok_or_else(|| overflow("-"))?),
        Mul => Int(a.checked_mul(b).ok_or_else(|| overflow("*"))?),
        // Falha silenciosa anterior: `a / 0 == 0`. Agora aponta a causa raiz.
        // `checked_div` também apanha o overflow de `i64::MIN / -1`.
        Div => {
            if b == 0 {
                return Err(rt(Code::E0501, format!("division by zero: {a} / 0")));
            }
            Int(a.checked_div(b).ok_or_else(|| overflow("/"))?)
        }
        Mod => {
            if b == 0 {
                return Err(rt(Code::E0501, format!("modulo by zero: {a} % 0")));
            }
            Int(a.checked_rem(b).ok_or_else(|| overflow("%"))?)
        }
        // Expoente negativo em inteiros dava `0` em silêncio; agora é explícito.
        Pow => {
            if b < 0 {
                return Err(rt(Code::E0512,
                    format!("negative exponent ({b}) in an integer power: use floats (e.g. {a}.0 ** {b}.0)"),
                ));
            }
            let exp = u32::try_from(b).map_err(|_| overflow("**"))?;
            Int(a.checked_pow(exp).ok_or_else(|| overflow("**"))?)
        }
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        Lt => Bool(a < b),
        Gt => Bool(a > b),
        Le => Bool(a <= b),
        Ge => Bool(a >= b),
        BitAnd | BitOr | BitXor | Shl | Shr => return num::int_bitwise(op, a, b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between integers", op_sym(op)),
            ))
        }
    })
}

fn float_binop(op: &BinOp, a: f64, b: f64) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    // Nota: a divisão de floats por 0.0 segue a norma IEEE-754 (±inf/NaN), que é
    // um valor bem-definido — ao contrário da divisão inteira, que é um erro.
    Ok(match op {
        Add => Float(a + b),
        Sub => Float(a - b),
        Mul => Float(a * b),
        Div => Float(a / b),
        Pow => Float(a.powf(b)),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        Lt => Bool(a < b),
        Gt => Bool(a > b),
        Le => Bool(a <= b),
        Ge => Bool(a >= b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between floats", op_sym(op)),
            ))
        }
    })
}

fn bool_binop(op: &BinOp, a: bool, b: bool) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    Ok(match op {
        And => Bool(a && b),
        Or => Bool(a || b),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between booleans", op_sym(op)),
            ))
        }
    })
}

fn str_binop(op: &BinOp, a: &str, b: &str) -> EvalResult<Value> {
    use BinOp::*;
    use Value::*;
    Ok(match op {
        Add => Str(Rc::new(format!("{a}{b}"))),
        Eq => Bool(a == b),
        Ne => Bool(a != b),
        // Por ponto de código, que é a ordem dos bytes UTF-8 e a do `sort` (`cmp_values`).
        Lt => Bool(a < b),
        Gt => Bool(a > b),
        Le => Bool(a <= b),
        Ge => Bool(a >= b),
        _ => {
            return Err(rt(Code::E0510,
                format!("invalid operation `{}` between strings", op_sym(op)),
            ))
        }
    })
}

/// Símbolo textual de um operador binário (para mensagens de erro legíveis).
pub(crate) use ayize_parser::show::symbol as op_sym;
