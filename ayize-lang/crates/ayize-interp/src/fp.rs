//! Programação funcional: iteradores preguiçosos (`import iter`) e combinadores de
//! funções (`import func`: `compose`, `partial`).
//!
//! PORQUÊ vivem no interpretador e não no `ayize-stdlib`: ambos existem para CHAMAR
//! closures do utilizador, e só o avaliador sabe fazê-lo (`crate::eval::call`).
//!
//! **Iteradores.** As listas continuam a ser avaliadas de imediato (`xs.map(f)` devolve
//! uma lista). Um `Iter` é a alternativa preguiçosa: `iter.from(xs).map(f).filter(g)`
//! não corre nada; cada elemento atravessa o pipeline inteiro só quando um terminal o
//! pede (`collect`, `reduce`, `first`, `for x in it`, …). Isso permite fontes infinitas
//! (`iter.count()`), parar cedo (`take`, `find`, `any`) e não alocar listas intermédias.
//!
//! Regras escolhidas para não haver surpresas silenciosas:
//! - **Passagem única**, como em Python/Rust: um `Iter` consumido fica vazio. `map`/
//!   `filter`/… constroem um iterador novo que puxa do anterior (partilhado).
//! - **Fontes fazem snapshot**: `iter.from(xs)` copia os elementos no momento da criação;
//!   mutar `xs` depois não muda o que o iterador produz (determinismo).
//! - **Infinito detectado**: `collect`/`reduce`/`count` sobre um iterador que se SABE
//!   infinito (`iter.count()`/`iter.repeat(x)` sem `take`) dão E0546 em vez de
//!   pendurarem o programa. `take_while` conta como "pode acabar".
//! - **Reentrância**: uma closure que avança o próprio iterador que a está a chamar dá
//!   E0546 (um `RefCell` já emprestado), nunca um pânico.
//! - Os terminais cedem ao escalonador (`maybe_yield`) a cada elemento, como o `for`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::codes::{err, Code};
use crate::gc::Edge;
use crate::value::{type_name, NativeClosure, Value};

// ── Iter ────────────────────────────────────────────────────────────────────

/// O conteúdo de um `Value::Object("Iter")`.
pub(crate) struct IterObj {
    node: RefCell<Node>,
    /// Sabe-se que o iterador nunca acaba (fonte infinita sem `take`/`take_while`)?
    infinite: bool,
}

type IterRef = Rc<IterObj>;

/// O máximo de elementos que o `collect` reserva à cabeça.
const COLLECT_RESERVE_MAX: u64 = 1 << 20;

enum Node {
    Items { items: Vec<Value>, pos: usize },
    Count { next: i64, step: i64 },
    Range { next: i64, end: i64, step: i64 },
    Repeat { value: Value, left: Option<u64> },
    Map { up: IterRef, f: Value },
    Filter { up: IterRef, f: Value },
    Take { up: IterRef, left: u64 },
    Skip { up: IterRef, n: u64 },
    TakeWhile { up: IterRef, f: Value, done: bool },
    Enumerate { up: IterRef, i: i64 },
    Zip { a: IterRef, b: IterRef },
    Chain { a: IterRef, b: IterRef },
    /// `acc = f(acc, x)`, a dar cada `acc`.
    Scan { up: IterRef, f: Value, acc: Value },
    /// Os elementos de cada `f(x)`; `cur` é o que está a ser percorrido.
    FlatMap { up: IterRef, f: Value, cur: Option<IterRef> },
    /// `cur`, `f(cur)`, `f(f(cur))`, …; `started` = o `cur` já foi dado.
    Iterate { f: Value, cur: Value, started: bool },
    /// Uma fonte nativa (ex.: os lotes de `data.scan_*`): cada `next` chama `pull`.
    Source { pull: Box<dyn FnMut() -> Result<Option<Value>, String>> },
}

fn call(f: &Value, args: Vec<Value>) -> Result<Value, String> {
    crate::eval::call(f.clone(), args).map_err(|c| c.into_message())
}

fn truthy(v: Value, what: &str) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(b),
        other => Err(err(
            Code::E0531,
            format!(
                "{what}: the predicate must return a bool, got {}",
                type_name(&other)
            ),
        )),
    }
}

impl IterObj {
    fn new(node: Node, infinite: bool) -> IterRef {
        Rc::new(IterObj {
            node: RefCell::new(node),
            infinite,
        })
    }

    /// Quantos elementos faltam, se se souber sem os puxar (`None` = não se sabe).
    fn remaining(&self) -> Option<u64> {
        let node = self.node.try_borrow().ok()?;
        match &*node {
            Node::Items { items, pos } => Some(items.len().saturating_sub(*pos) as u64),
            Node::Range { next, end, step } => {
                let (span, step_abs) = (next.abs_diff(*end), step.unsigned_abs());
                let empty = if *step > 0 { next >= end } else { next <= end };
                Some(if empty { 0 } else { span.div_ceil(step_abs.max(1)) })
            }
            Node::Repeat { left, .. } => *left,
            Node::Map { up, .. } | Node::Enumerate { up, .. } | Node::Scan { up, .. } => up.remaining(),
            Node::Take { up, left } => match up.remaining() {
                Some(n) => Some(n.min(*left)),
                // de uma fonte finita de tamanho desconhecido, o `take` pode trazer menos.
                None => up.infinite.then_some(*left),
            },
            Node::Skip { up, n } => up.remaining().map(|r| r.saturating_sub(*n)),
            Node::Zip { a, b } => match (a.remaining(), b.remaining()) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (Some(x), None) if b.infinite => Some(x),
                (None, Some(y)) if a.infinite => Some(y),
                _ => None,
            },
            Node::Chain { a, b } => a.remaining()?.checked_add(b.remaining()?),
            Node::Count { .. }
            | Node::Filter { .. }
            | Node::TakeWhile { .. }
            | Node::FlatMap { .. }
            | Node::Iterate { .. }
            | Node::Source { .. } => None,
        }
    }

    /// Puxa o próximo elemento: `Ok(None)` quando acabou.
    fn next(&self) -> Result<Option<Value>, String> {
        let mut node = self.node.try_borrow_mut().map_err(|_| {
            err(
                Code::E0546,
                "iterator: this iterator is already being advanced — a function in its own \
                 pipeline tried to pull from it",
            )
        })?;
        match &mut *node {
            Node::Items { items, pos } => {
                let v = items.get(*pos).cloned();
                if v.is_some() {
                    *pos += 1;
                }
                Ok(v)
            }
            Node::Count { next, step } => {
                let v = *next;
                *next = v.checked_add(*step).ok_or_else(|| {
                    err(
                        Code::E0521,
                        "iter.count: the counter overflowed int (64 bits)",
                    )
                })?;
                Ok(Some(Value::Int(v)))
            }
            Node::Range { next, end, step } => {
                let more = if *step > 0 {
                    *next < *end
                } else {
                    *next > *end
                };
                if !more {
                    return Ok(None);
                }
                let v = *next;
                // Saturar no fim evita overflow perto de i64::MAX sem mudar o resultado.
                *next = v.checked_add(*step).unwrap_or(*end);
                Ok(Some(Value::Int(v)))
            }
            Node::Repeat { value, left } => match left {
                Some(0) => Ok(None),
                Some(n) => {
                    *n -= 1;
                    Ok(Some(value.clone()))
                }
                None => Ok(Some(value.clone())),
            },
            Node::Map { up, f } => match up.next()? {
                Some(x) => Ok(Some(call(f, vec![x])?)),
                None => Ok(None),
            },
            Node::Filter { up, f } => {
                while let Some(x) = up.next()? {
                    crate::conc::maybe_yield()?;
                    if truthy(call(f, vec![x.clone()])?, "filter")? {
                        return Ok(Some(x));
                    }
                }
                Ok(None)
            }
            Node::Take { up, left } => {
                if *left == 0 {
                    return Ok(None);
                }
                *left -= 1;
                up.next()
            }
            Node::Skip { up, n } => {
                while *n > 0 {
                    *n -= 1;
                    if up.next()?.is_none() {
                        return Ok(None);
                    }
                }
                up.next()
            }
            Node::TakeWhile { up, f, done } => {
                if *done {
                    return Ok(None);
                }
                match up.next()? {
                    Some(x) if truthy(call(f, vec![x.clone()])?, "take_while")? => Ok(Some(x)),
                    _ => {
                        *done = true;
                        Ok(None)
                    }
                }
            }
            Node::Enumerate { up, i } => match up.next()? {
                Some(x) => {
                    let k = *i;
                    *i += 1;
                    Ok(Some(Value::Tuple(Rc::new(vec![Value::Int(k), x]))))
                }
                None => Ok(None),
            },
            Node::Zip { a, b } => match a.next()? {
                Some(x) => match b.next()? {
                    Some(y) => Ok(Some(Value::Tuple(Rc::new(vec![x, y])))),
                    None => Ok(None),
                },
                None => Ok(None),
            },
            Node::Chain { a, b } => match a.next()? {
                Some(x) => Ok(Some(x)),
                None => b.next(),
            },
            Node::Scan { up, f, acc } => match up.next()? {
                Some(x) => {
                    *acc = call(f, vec![acc.clone(), x])?;
                    Ok(Some(acc.clone()))
                }
                None => Ok(None),
            },
            Node::FlatMap { up, f, cur } => loop {
                if let Some(inner) = cur {
                    if let Some(x) = inner.next()? {
                        return Ok(Some(x));
                    }
                    *cur = None;
                }
                crate::conc::maybe_yield()?;
                let Some(x) = up.next()? else { return Ok(None) };
                // Como o `flat_map` das listas: o que não é uma sequência conta como um elemento.
                match call(f, vec![x])? {
                    v @ Value::List(_) => *cur = Some(to_iter(&v, "flat_map")?),
                    v => match as_iter(&v) {
                        Some(it) => *cur = Some(it),
                        None => return Ok(Some(v)),
                    },
                }
            },
            // Só calcula o seguinte quando alguém o pede.
            Node::Iterate { f, cur, started } => {
                if *started {
                    *cur = call(f, vec![cur.clone()])?;
                }
                *started = true;
                Ok(Some(cur.clone()))
            }
            Node::Source { pull } => pull(),
        }
    }
}

fn wrap(it: IterRef) -> Value {
    Value::Object {
        type_name: Rc::new("Iter".into()),
        data: it,
    }
}

/// Se `v` já é um `Iter`, devolve-o (partilhado).
fn as_iter(v: &Value) -> Option<IterRef> {
    match v {
        Value::Object { type_name, data } if type_name.as_str() == "Iter" => {
            data.clone().downcast::<IterObj>().ok()
        }
        _ => None,
    }
}

/// Converte qualquer iterável num `Iter` (os contentores por snapshot).
fn to_iter(v: &Value, what: &str) -> Result<IterRef, String> {
    if let Some(it) = as_iter(v) {
        return Ok(it);
    }
    let items: Vec<Value> = match v {
        Value::List(xs) => xs.borrow().clone(),
        Value::Tuple(xs) => xs.as_ref().clone(),
        Value::Set(s) => s.borrow().to_vec(),
        // Como o `for`: um mapa itera as chaves.
        Value::Map(m) => m
            .borrow()
            .keys()
            .map(|k| Value::Str(Rc::new(k.clone())))
            .collect(),
        Value::Str(s) => s
            .chars()
            .map(|c| Value::Str(Rc::new(c.to_string())))
            .collect(),
        // Um byte de cada vez: um snapshot em `Value`s gastava 50× o buffer.
        Value::Bytes(b) => {
            let (b, mut i) = (b.clone(), 0);
            let next = move || {
                let v = b.get(i).map(|x| Value::Int(*x as i64));
                i += 1;
                Ok(v)
            };
            return Ok(IterObj::new(Node::Source { pull: Box::new(next) }, false));
        }
        Value::Object { type_name, data } if type_name.as_str() == "Deque" => {
            match data.downcast_ref::<crate::ds::DequeCell>() {
                Some(d) => crate::ds::deque_items(d),
                None => return Err(err(Code::E0531, format!("{what}: bad Deque"))),
            }
        }
        other => {
            return Err(err(
                Code::E0531,
                format!(
                    "{what} expects a list, tuple, set, map, str, bytes, deque or Iter, got {}",
                    type_name(other)
                ),
            ))
        }
    };
    Ok(IterObj::new(Node::Items { items, pos: 0 }, false))
}

pub(crate) fn callable(v: Option<&Value>, what: &str) -> Result<Value, String> {
    match v {
        Some(
            f @ (Value::Closure { .. }
            | Value::Native(_)
            | Value::NativeFn(_)
            | Value::NativeClosure(_)),
        ) => Ok(f.clone()),
        Some(Value::EnumCtor { .. }) => Ok(v.cloned().unwrap_or(Value::Nil)),
        Some(other) => Err(err(
            Code::E0531,
            format!("{what} expects a function, got {}", type_name(other)),
        )),
        None => Err(err(
            Code::E0533,
            format!("{what} is missing its function argument"),
        )),
    }
}

fn int_arg(args: &[Value], i: usize, what: &str) -> Result<i64, String> {
    match args.get(i) {
        Some(Value::Int(n)) => Ok(*n),
        Some(other) => Err(err(
            Code::E0531,
            format!("{what} expects an int, got {}", type_name(other)),
        )),
        None => Err(err(Code::E0533, format!("{what} is missing an argument"))),
    }
}

fn count_arg(args: &[Value], i: usize, what: &str) -> Result<u64, String> {
    let n = int_arg(args, i, what)?;
    u64::try_from(n).map_err(|_| {
        err(
            Code::E0534,
            format!("{what}: the count must be >= 0, got {n}"),
        )
    })
}

// Construtores do módulo `iter`.

/// Um `Iter` (finito) cujos elementos vêm de `pull`, chamado só quando um terminal os pede.
pub(crate) fn iter_source(pull: impl FnMut() -> Result<Option<Value>, String> + 'static) -> Value {
    wrap(IterObj::new(Node::Source { pull: Box::new(pull) }, false))
}

/// Consome `v` (um `Iter` ou um contentor) elemento a elemento, para quem o escreve algures
/// (`data.sink_*`). Um iterador infinito é recusado (E0546), como no `collect`.
pub(crate) fn drain(
    v: &Value,
    what: &str,
    mut each: impl FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    let it = to_iter(v, what)?;
    refuse_infinite(&it, what)?;
    while let Some(x) = it.next()? {
        crate::conc::maybe_yield()?;
        each(x)?;
    }
    Ok(())
}

/// `iter.from(xs)` — iterador sobre um contentor (snapshot) ou o próprio `Iter`.
pub(crate) fn iter_from(args: &[Value]) -> Result<Value, String> {
    let v = args
        .first()
        .ok_or_else(|| err(Code::E0533, "iter.from is missing its argument"))?;
    Ok(wrap(to_iter(v, "iter.from")?))
}

/// `iter.count(start = 0, step = 1)` — inteiros sem fim.
pub(crate) fn iter_count(args: &[Value]) -> Result<Value, String> {
    let start = if args.is_empty() {
        0
    } else {
        int_arg(args, 0, "iter.count")?
    };
    let step = if args.len() < 2 {
        1
    } else {
        int_arg(args, 1, "iter.count")?
    };
    if step == 0 {
        return Err(err(
            Code::E0534,
            "iter.count: step must not be 0 (use iter.repeat(x))",
        ));
    }
    Ok(wrap(IterObj::new(Node::Count { next: start, step }, true)))
}

/// `iter.range(end)` · `iter.range(start, end, step = 1)` — como `range`, mas preguiçoso.
pub(crate) fn iter_range(args: &[Value]) -> Result<Value, String> {
    let (start, end) = match args.len() {
        1 => (0, int_arg(args, 0, "iter.range")?),
        2 | 3 => (
            int_arg(args, 0, "iter.range")?,
            int_arg(args, 1, "iter.range")?,
        ),
        0 => {
            return Err(err(
                Code::E0533,
                "iter.range expects (end) or (start, end, step?)",
            ))
        }
        _ => return Err(err(Code::E0533, "iter.range takes at most 3 arguments")),
    };
    let step = if args.len() == 3 {
        int_arg(args, 2, "iter.range")?
    } else {
        1
    };
    if step == 0 {
        return Err(err(Code::E0534, "iter.range: step must not be 0"));
    }
    Ok(wrap(IterObj::new(
        Node::Range {
            next: start,
            end,
            step,
        },
        false,
    )))
}

/// `iter.repeat(x)` (sem fim) · `iter.repeat(x, n)`.
pub(crate) fn iter_repeat(args: &[Value]) -> Result<Value, String> {
    let value = args
        .first()
        .cloned()
        .ok_or_else(|| err(Code::E0533, "iter.repeat is missing its value"))?;
    let left = if args.len() >= 2 {
        Some(count_arg(args, 1, "iter.repeat")?)
    } else {
        None
    };
    Ok(wrap(IterObj::new(
        Node::Repeat { value, left },
        left.is_none(),
    )))
}

/// `iter.iterate(f, x)` — `x`, `f(x)`, `f(f(x))`, … sem fim.
pub(crate) fn iter_iterate(args: &[Value]) -> Result<Value, String> {
    no_extra(args, 2, "iter.iterate")?;
    let f = callable(args.first(), "iter.iterate")?;
    let cur = args
        .get(1)
        .cloned()
        .ok_or_else(|| err(Code::E0533, "iter.iterate expects (f, start)"))?;
    Ok(wrap(IterObj::new(Node::Iterate { f, cur, started: false }, true)))
}

/// Recusa argumentos a mais numa função de módulo (E0581): um a mais nunca desaparece em silêncio.
fn no_extra(args: &[Value], max: usize, what: &str) -> Result<(), String> {
    if args.len() > max || matches!(args.last(), Some(Value::KwArgs(_))) {
        return Err(err(
            Code::E0581,
            format!("{what} takes {max} positional arguments, got {}", args.len()),
        ));
    }
    Ok(())
}

// ── opt ─────────────────────────────────────────────────────────────────────
//
// Um `?T` não tem marca em execução: é o próprio valor, ou `nil`. Um método `o.map(f)` sobre uma
// `?[int]` seria o `map` da lista, por isso são funções de módulo, a usar com `|>`.

fn opt_args<'a>(args: &'a [Value], what: &str, second: &str) -> Result<(&'a Value, &'a Value), String> {
    no_extra(args, 2, what)?;
    match args {
        [o, x] => Ok((o, x)),
        _ => Err(err(Code::E0533, format!("{what} expects (optional, {second})"))),
    }
}

/// `opt.map(o, f)` — `f(o)`, ou `nil` se `o` for `nil`.
pub(crate) fn opt_map(args: &[Value]) -> Result<Value, String> {
    let (o, f) = opt_args(args, "opt.map", "function")?;
    let f = callable(Some(f), "opt.map")?;
    match o {
        Value::Nil => Ok(Value::Nil),
        v => call(&f, vec![v.clone()]),
    }
}

/// `opt.unwrap_or(o, d)` — `o`, ou `d` se `o` for `nil`.
pub(crate) fn opt_unwrap_or(args: &[Value]) -> Result<Value, String> {
    let (o, d) = opt_args(args, "opt.unwrap_or", "default")?;
    Ok(if matches!(o, Value::Nil) { d } else { o }.clone())
}

/// `opt.ok_or(o, e)` — `Ok(o)`, ou `Err(e)` se `o` for `nil`.
pub(crate) fn opt_ok_or(args: &[Value]) -> Result<Value, String> {
    let (o, e) = opt_args(args, "opt.ok_or", "error")?;
    Ok(match o {
        Value::Nil => Value::Result(false, Rc::new(e.clone())),
        v => Value::Result(true, Rc::new(v.clone())),
    })
}

fn refuse_infinite(it: &IterObj, method: &str) -> Result<(), String> {
    if it.infinite {
        return Err(err(
            Code::E0546,
            format!(
                "Iter.{method}: this iterator never ends (it comes from iter.count/iter.repeat/iter.iterate without \
                 a limit), so `{method}` would never return — add `.take(n)` or `.take_while(f)` first"
            ),
        ));
    }
    Ok(())
}

pub(crate) fn iter_method(
    data: &Rc<dyn std::any::Any>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    crate::arity::check_object("Iter", method, args)?;
    let it: IterRef = data
        .clone()
        .downcast::<IterObj>()
        .map_err(|_| err(Code::E0531, "bad Iter"))?;
    let inf = it.infinite;
    let new = |node: Node, infinite: bool| Ok(wrap(IterObj::new(node, infinite)));
    match method {
        // ── adaptadores (preguiçosos) ──
        "map" => new(Node::Map { up: it.clone(), f: callable(args.first(), "map")? }, inf),
        "filter" => new(Node::Filter { up: it.clone(), f: callable(args.first(), "filter")? }, inf),
        "take" => new(Node::Take { up: it.clone(), left: count_arg(args, 0, "take")? }, false),
        "skip" => new(Node::Skip { up: it.clone(), n: count_arg(args, 0, "skip")? }, inf),
        "take_while" => new(
            Node::TakeWhile { up: it.clone(), f: callable(args.first(), "take_while")?, done: false },
            false,
        ),
        "enumerate" => new(Node::Enumerate { up: it.clone(), i: 0 }, inf),
        "zip" => {
            let other = to_iter(args.first().ok_or_else(|| err(Code::E0533, "zip is missing its argument"))?, "zip")?;
            let both = inf && other.infinite;
            new(Node::Zip { a: it.clone(), b: other }, both)
        }
        "chain" => {
            let other =
                to_iter(args.first().ok_or_else(|| err(Code::E0533, "chain is missing its argument"))?, "chain")?;
            let any = inf || other.infinite;
            new(Node::Chain { a: it.clone(), b: other }, any)
        }
        // `scan(f, inicial)` → o acumulador depois de cada elemento (sem o inicial).
        "scan" => {
            let f = callable(args.first(), "scan")?;
            let acc = args
                .get(1)
                .cloned()
                .ok_or_else(|| err(Code::E0533, "`scan` needs an initial value: scan(f, init)"))?;
            new(Node::Scan { up: it.clone(), f, acc }, inf)
        }
        "flat_map" => new(Node::FlatMap { up: it.clone(), f: callable(args.first(), "flat_map")?, cur: None }, inf),
        // ── terminais (consomem) ──
        // `try_map(f)` → `Ok` com a lista toda, ou o primeiro `Err` (e pára aí de ler).
        "try_map" => {
            refuse_infinite(&it, method)?;
            let f = callable(args.first(), "try_map")?;
            let mut out = Vec::new();
            while let Some(x) = it.next()? {
                crate::conc::maybe_yield()?;
                match crate::eval::try_map_step(call(&f, vec![x])?)? {
                    Ok(v) => out.push(v),
                    Err(e) => return Ok(e),
                }
            }
            Ok(Value::Result(true, Rc::new(Value::List(Rc::new(RefCell::new(out))))))
        }
        "next" => Ok(it.next()?.unwrap_or(Value::Nil)),
        "collect" | "to_list" => {
            refuse_infinite(&it, method)?;
            // Reserva o tamanho conhecido: poupa as cópias do crescimento por duplicação e, em macOS,
            // os blocos largados por ele, que o alocador guarda (listas de 100 mil elementos em
            // série chegavam a 360 MB de RSS). Com tecto, porque uma função do pipeline pode falhar
            // no primeiro elemento; sem memória para a reserva, cresce como antes.
            let mut out = Vec::new();
            if let Some(n) = it.remaining() {
                let _ = out.try_reserve_exact(n.min(COLLECT_RESERVE_MAX) as usize);
            }
            while let Some(x) = it.next()? {
                crate::conc::maybe_yield()?;
                out.push(x);
            }
            Ok(Value::List(Rc::new(RefCell::new(out))))
        }
        "count" => {
            refuse_infinite(&it, method)?;
            let mut n: i64 = 0;
            while it.next()?.is_some() {
                crate::conc::maybe_yield()?;
                n += 1;
            }
            Ok(Value::Int(n))
        }
        "reduce" => {
            refuse_infinite(&it, method)?;
            let f = callable(args.first(), "reduce")?;
            let mut acc = match args.get(1) {
                Some(init) => init.clone(),
                None => match it.next()? {
                    Some(x) => x,
                    None => {
                        return Err(err(
                            Code::E0546,
                            "Iter.reduce: empty iterator and no initial value — pass one: .reduce(f, init)",
                        ))
                    }
                },
            };
            while let Some(x) = it.next()? {
                crate::conc::maybe_yield()?;
                acc = call(&f, vec![acc, x])?;
            }
            Ok(acc)
        }
        "first" => Ok(it.next()?.unwrap_or(Value::Nil)),
        "find" => {
            let f = callable(args.first(), "find")?;
            while let Some(x) = it.next()? {
                crate::conc::maybe_yield()?;
                if truthy(call(&f, vec![x.clone()])?, "find")? {
                    return Ok(x);
                }
            }
            Ok(Value::Nil)
        }
        "any" | "all" => {
            let f = callable(args.first(), method)?;
            let want = method == "any";
            while let Some(x) = it.next()? {
                crate::conc::maybe_yield()?;
                if truthy(call(&f, vec![x])?, method)? == want {
                    return Ok(Value::Bool(want));
                }
            }
            Ok(Value::Bool(!want))
        }
        other => Err(err(
            Code::E0542,
            format!(
                "Iter has no method `{other}` (adapters: map/filter/flat_map/scan/take/skip/take_while/enumerate/zip/chain; \
                 terminals: next/collect/try_map/count/reduce/first/find/any/all)"
            ),
        )),
    }
}

impl IterObj {
    /// Para o colector de ciclos: as arestas deste iterador. `false` se está a ser avançado agora.
    pub(crate) fn gc_visit(&self, g: &mut dyn FnMut(Edge<'_>)) -> bool {
        let Ok(node) = self.node.try_borrow() else { return false };
        match &*node {
            Node::Items { items, .. } => items.iter().for_each(|v| g(Edge::Val(v))),
            // A fonte nativa é opaca: o que o seu `pull` prenda fica retido.
            Node::Count { .. } | Node::Range { .. } | Node::Source { .. } => {}
            Node::Repeat { value, .. } => g(Edge::Val(value)),
            Node::Map { up, f } | Node::Filter { up, f } | Node::TakeWhile { up, f, .. } => {
                g(Edge::Holder(up.clone()));
                g(Edge::Val(f));
            }
            Node::Scan { up, f, acc } => {
                g(Edge::Holder(up.clone()));
                g(Edge::Val(f));
                g(Edge::Val(acc));
            }
            Node::FlatMap { up, f, cur } => {
                g(Edge::Holder(up.clone()));
                g(Edge::Val(f));
                if let Some(inner) = cur {
                    g(Edge::Holder(inner.clone()));
                }
            }
            Node::Iterate { f, cur, .. } => {
                g(Edge::Val(f));
                g(Edge::Val(cur));
            }
            Node::Take { up, .. } | Node::Skip { up, .. } | Node::Enumerate { up, .. } => g(Edge::Holder(up.clone())),
            Node::Zip { a, b } | Node::Chain { a, b } => {
                g(Edge::Holder(a.clone()));
                g(Edge::Holder(b.clone()));
            }
        }
        true
    }
}

/// O próximo elemento de um `Iter` para o `for x in it` (puxado a cada volta).
pub(crate) fn for_next(data: &Rc<dyn std::any::Any>) -> Result<Option<Value>, String> {
    match data.clone().downcast::<IterObj>() {
        Ok(it) => it.next(),
        Err(_) => Err(err(Code::E0504, "bad Iter")),
    }
}

// ── func ────────────────────────────────────────────────────────────────────

/// Uma closure nativa sobre os valores `held`; `f(held, args)` é o corpo. Os valores ficam num
/// `Rc` partilhado com o colector de ciclos (ver `NativeClosure::held`). `f` é um `fn` simples de
/// propósito: não pode prender outros `Value`s às escondidas.
fn native_closure(held: Vec<Value>, f: fn(&[Value], &[Value]) -> Result<Value, String>) -> Value {
    let held = Rc::new(held);
    let inner = held.clone();
    Value::NativeClosure(Rc::new(NativeClosure {
        thunk: Box::new(move |args| f(&inner, args)),
        held: Some(held),
        // 0 = não atravessa para outra thread (`parallel`): fecha sobre `Value`s com `Rc`.
        fn_ptr: 0,
        captures: Vec::new(),
        arity: -1,
    }))
}

/// `func.compose(f, g, h)` → `fn(x) => f(g(h(x)))`: a ordem da matemática (a última
/// aplica-se primeiro). Para ler da esquerda para a direita há o `|>`.
pub(crate) fn func_compose(args: &[Value]) -> Result<Value, String> {
    if args.is_empty() {
        return Err(err(
            Code::E0533,
            "func.compose expects at least one function",
        ));
    }
    let fs: Vec<Value> = args
        .iter()
        .map(|f| callable(Some(f), "func.compose"))
        .collect::<Result<_, _>>()?;
    Ok(native_closure(fs, |fs, call_args| {
        let mut it = fs.iter().rev();
        // `fs` não é vazio (validado acima); a mais interior recebe todos os argumentos.
        let Some(inner) = it.next() else {
            return Ok(Value::Nil);
        };
        let mut v = call(inner, call_args.to_vec())?;
        for f in it {
            v = call(f, vec![v])?;
        }
        Ok(v)
    }))
}

/// `func.partial(f, a, b, k: v)` → uma função que chama `f(a, b, ...resto, k: v, ...)`.
/// Os argumentos nomeados da chamada final sobrepõem-se aos fixados (como no Python).
pub(crate) fn func_partial(args: &[Value]) -> Result<Value, String> {
    let f = callable(args.first(), "func.partial")?;
    let (fixed, fixed_kw): (Vec<Value>, Vec<(String, Value)>) = match args.get(1..).unwrap_or(&[]) {
        [rest @ .., Value::KwArgs(kw)] => (rest.to_vec(), kw.as_ref().clone()),
        rest => (rest.to_vec(), Vec::new()),
    };
    // `held` = [f, fixados..., KwArgs(nomeados fixados)], sempre com os dois extremos.
    let mut held = vec![f];
    held.extend(fixed);
    held.push(Value::KwArgs(Rc::new(fixed_kw)));
    Ok(native_closure(held, |held, call_args| {
        let [f, fixed @ .., Value::KwArgs(fixed_kw)] = held else {
            return Err("E0500: internal error: malformed `func.partial` closure".to_string());
        };
        let (pos, call_kw): (&[Value], Vec<(String, Value)>) = match call_args {
            [rest @ .., Value::KwArgs(kw)] => (rest, kw.as_ref().clone()),
            rest => (rest, Vec::new()),
        };
        let mut all: Vec<Value> = fixed.to_vec();
        all.extend(pos.iter().cloned());
        // kwargs: os fixados primeiro, pela ordem; os da chamada substituem os homónimos.
        let mut kw: Vec<(String, Value)> = fixed_kw.as_ref().clone();
        for (k, v) in call_kw {
            match kw.iter_mut().find(|(name, _)| *name == k) {
                Some(slot) => slot.1 = v,
                None => kw.push((k, v)),
            }
        }
        if !kw.is_empty() {
            all.push(Value::KwArgs(Rc::new(kw)));
        }
        call(f, all)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(next: i64, end: i64, step: i64) -> IterRef {
        IterObj::new(Node::Range { next, end, step }, false)
    }

    /// `remaining` tem de ser exactamente o número de elementos que o iterador ainda dá.
    #[test]
    fn remaining_e_o_numero_de_elementos_que_faltam() {
        let count = || IterObj::new(Node::Count { next: 0, step: 1 }, true);
        let zip = |a, b| IterObj::new(Node::Zip { a, b }, false);
        let cases: Vec<IterRef> = vec![
            range(0, 10, 3),
            range(10, 0, -3),
            range(5, 5, 1),
            range(5, 0, 1),
            range(0, 5, -1),
            IterObj::new(Node::Items { items: vec![Value::Nil; 4], pos: 1 }, false),
            IterObj::new(Node::Repeat { value: Value::Nil, left: Some(3) }, false),
            IterObj::new(Node::Take { up: count(), left: 6 }, false),
            IterObj::new(Node::Take { up: range(0, 4, 1), left: 6 }, false),
            IterObj::new(Node::Skip { up: range(0, 4, 1), n: 6 }, false),
            IterObj::new(Node::Skip { up: range(0, 9, 1), n: 6 }, false),
            IterObj::new(Node::Enumerate { up: range(0, 9, 2), i: 0 }, false),
            zip(range(0, 4, 1), count()),
            zip(count(), range(0, 4, 1)),
            zip(range(0, 4, 1), range(0, 2, 1)),
            IterObj::new(Node::Chain { a: range(0, 4, 1), b: range(0, 2, 1) }, false),
        ];
        for (i, it) in cases.iter().enumerate() {
            for skip in 0..2 {
                let said = it.remaining().unwrap_or_else(|| panic!("caso {i}: tamanho conhecido"));
                if skip == 0 {
                    // um `next` pelo meio tem de contar
                    let some = it.next().unwrap().is_some();
                    assert_eq!(it.remaining(), Some(said - some as u64), "caso {i} depois de um next");
                } else {
                    let mut n = 0;
                    while it.next().unwrap().is_some() {
                        n += 1;
                    }
                    assert_eq!(said, n, "caso {i}");
                }
            }
        }
        // extremos do int: sem overflow; e o que não se sabe é `None`.
        assert_eq!(range(i64::MIN, i64::MAX, 1).remaining(), Some(u64::MAX));
        assert_eq!(range(i64::MAX, i64::MIN, i64::MIN).remaining(), Some(2));
        assert_eq!(count().remaining(), None);
        let f = IterObj::new(Node::Filter { up: range(0, 4, 1), f: Value::Nil }, false);
        assert_eq!(IterObj::new(Node::Take { up: f, left: 2 }, false).remaining(), None);
    }
}
