//! Ponte `.az` das estruturas de dados `deque` e `heap` (núcleo em
//! `ayize_stdlib::{deque, heap}`).
//!
//! PORQUÊ um ficheiro à parte do `modules.rs`: aqui vivem as regras que só existem do
//! lado dos `Value` — a ORDEM TOTAL das chaves da heap (rejeitar `NaN` e chaves de
//! tipos misturados, em vez de as ordenar de forma arbitrária e silenciosa) e a
//! chamada da função de chave do utilizador. O `modules.rs` só regista os construtores
//! e despacha os métodos para cá.
//!
//! Ambas as estruturas são contentores mutáveis com semântica de REFERÊNCIA, como as
//! listas: `let b = a` partilha a mesma deque. Não atravessam `spawn`/`parallel`
//! (guardam `Value`s com `Rc`); a regra geral do `to_send` já as rejeita.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use ayize_stdlib::deque::Deque;
use ayize_stdlib::heap::Heap;

use crate::codes::{err, Code};
use crate::value::{type_name, Value};

/// O conteúdo de um `Value::Object("Deque")`.
pub(crate) type DequeCell = RefCell<Deque<Value>>;

/// O conteúdo de um `Value::Object("Heap")`.
pub(crate) struct HeapObj {
    heap: Heap<HeapKey, Value>,
    /// Função de chave dada no construtor (`heap.min(fn(t) => t.prio)`), se houver.
    key_fn: Option<Value>,
    /// A "forma" da primeira chave: todas as seguintes têm de ter a mesma, para que a
    /// ordem seja total e previsível.
    shape: Option<Shape>,
}
pub(crate) type HeapCell = RefCell<HeapObj>;

/// Para o colector de ciclos (`gc`): visita os `Value`s que um heap segura (os itens e a função
/// de chave). As chaves já validadas (`HeapKey`) não têm `Value`s.
pub(crate) fn heap_gc_visit(h: &HeapObj, f: &mut dyn FnMut(&Value)) {
    h.heap.items().for_each(&mut *f);
    if let Some(k) = &h.key_fn {
        f(k);
    }
}

/// Para o colector de ciclos: esvazia um heap de um ciclo recolhido e devolve o que tirou.
pub(crate) fn heap_gc_take(h: &mut HeapObj) -> (Heap<HeapKey, Value>, Option<Value>) {
    let empty = if h.heap.is_max() { Heap::max() } else { Heap::min() };
    (std::mem::replace(&mut h.heap, empty), h.key_fn.take())
}

// ── Chaves da heap ────────────────────────────────────────────────────────────

/// Uma chave de heap já validada: número (sem `NaN`), string, ou tuplo de chaves
/// (ordem lexicográfica, como os tuplos do Python: `(prioridade, nome)`).
#[derive(Debug, Clone)]
pub(crate) enum HeapKey {
    Int(i64),
    Float(f64),
    Str(Rc<String>),
    Tuple(Vec<HeapKey>),
}

/// A forma de uma chave: `int` e `float` são ambos `Num` (comparam entre si).
#[derive(Debug, Clone, PartialEq)]
enum Shape {
    Num,
    Str,
    Tuple(Vec<Shape>),
}

impl Shape {
    fn describe(&self) -> String {
        match self {
            Shape::Num => "number".into(),
            Shape::Str => "str".into(),
            Shape::Tuple(xs) => {
                let inner: Vec<String> = xs.iter().map(Shape::describe).collect();
                format!("({})", inner.join(", "))
            }
        }
    }
}

impl HeapKey {
    fn from_value(v: &Value) -> Result<HeapKey, String> {
        match v {
            Value::Int(n) => Ok(HeapKey::Int(*n)),
            Value::Float(f) if f.is_nan() => Err(err(
                Code::E0534,
                "heap: a priority cannot be NaN (it has no order); filter or replace NaN first",
            )),
            Value::Float(f) => Ok(HeapKey::Float(*f)),
            Value::Str(s) => Ok(HeapKey::Str(s.clone())),
            Value::Tuple(xs) => Ok(HeapKey::Tuple(
                xs.iter()
                    .map(HeapKey::from_value)
                    .collect::<Result<_, _>>()?,
            )),
            other => Err(err(
                Code::E0531,
                format!(
                    "heap: a priority must be an int, float, str or a tuple of those, got {}",
                    type_name(other)
                ),
            )),
        }
    }

    fn shape(&self) -> Shape {
        match self {
            HeapKey::Int(_) | HeapKey::Float(_) => Shape::Num,
            HeapKey::Str(_) => Shape::Str,
            HeapKey::Tuple(xs) => Shape::Tuple(xs.iter().map(HeapKey::shape).collect()),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            HeapKey::Int(n) => Value::Int(*n),
            HeapKey::Float(f) => Value::Float(*f),
            HeapKey::Str(s) => Value::Str(s.clone()),
            HeapKey::Tuple(xs) => Value::Tuple(Rc::new(xs.iter().map(HeapKey::to_value).collect())),
        }
    }
}

/// Compara `i64` com `f64` sem perder precisão em inteiros grandes (um cast directo
/// `i as f64` arredondaria 2^53+1 para 2^53 e daria `Equal`).
fn cmp_int_float(i: i64, f: f64) -> Ordering {
    // `f` não é NaN (validado). Fora do alcance de i64, o sinal de `f` decide.
    if f >= 9_223_372_036_854_775_808.0 {
        return Ordering::Less;
    }
    if f < -9_223_372_036_854_775_808.0 {
        return Ordering::Greater;
    }
    let t = f.trunc();
    match i.cmp(&(t as i64)) {
        Ordering::Equal => {
            // Mesma parte inteira: decide a parte fraccionária de `f`.
            if f > t {
                Ordering::Less
            } else if f < t {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        o => o,
    }
}

impl Ord for HeapKey {
    fn cmp(&self, other: &Self) -> Ordering {
        use HeapKey::*;
        match (self, other) {
            (Int(a), Int(b)) => a.cmp(b),
            // Sem NaN (validado na entrada), `total_cmp` coincide com a ordem numérica
            // excepto em -0.0 < 0.0 — o que é determinístico e inofensivo.
            (Float(a), Float(b)) => a.total_cmp(b),
            (Int(a), Float(b)) => cmp_int_float(*a, *b),
            (Float(a), Int(b)) => cmp_int_float(*b, *a).reverse(),
            (Str(a), Str(b)) => a.cmp(b),
            (Tuple(a), Tuple(b)) => a.cmp(b),
            // Formas diferentes nunca chegam aqui (a heap rejeita-as no `push`); uma
            // ordem fixa por tipo mantém o `Ord` total em vez de entrar em pânico.
            _ => self.rank().cmp(&other.rank()),
        }
    }
}
impl HeapKey {
    fn rank(&self) -> u8 {
        match self {
            HeapKey::Int(_) | HeapKey::Float(_) => 0,
            HeapKey::Str(_) => 1,
            HeapKey::Tuple(_) => 2,
        }
    }
}
impl PartialOrd for HeapKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for HeapKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for HeapKey {}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn new_list(items: Vec<Value>) -> Value {
    Value::List(Rc::new(RefCell::new(items)))
}

fn opt(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Nil)
}

/// Posicionais + kwargs (nome, valor) pela ordem da chamada.
type SplitArgs<'a> = (&'a [Value], Vec<(String, Value)>);

/// Separa os posicionais do envelope de kwargs e valida os nomes.
fn split_kwargs<'a>(
    args: &'a [Value],
    allowed: &[&str],
    what: &str,
) -> Result<SplitArgs<'a>, String> {
    match args.last() {
        Some(Value::KwArgs(kw)) => {
            for (k, _) in kw.iter() {
                if !allowed.contains(&k.as_str()) {
                    return Err(err(
                        Code::E0581,
                        format!(
                            "`{what}` has no parameter `{k}` (parameters: {})",
                            allowed.join(", ")
                        ),
                    ));
                }
            }
            Ok((&args[..args.len() - 1], kw.as_ref().clone()))
        }
        _ => Ok((args, Vec::new())),
    }
}

/// Os elementos de um iterável aceite por `deque.new`/`extend`: lista, tuplo, set ou
/// outra deque (lida por snapshot, por isso `d.extend(d)` é seguro).
fn iter_items(v: &Value, what: &str) -> Result<Vec<Value>, String> {
    match v {
        Value::List(xs) => Ok(xs.borrow().clone()),
        Value::Tuple(xs) => Ok(xs.as_ref().clone()),
        Value::Set(s) => Ok(s.borrow().to_vec()),
        Value::Object { type_name, data } if type_name.as_str() == "Deque" => {
            match data.downcast_ref::<DequeCell>() {
                Some(d) => Ok(d.borrow().iter().cloned().collect()),
                None => Err(err(Code::E0531, format!("{what}: bad Deque"))),
            }
        }
        other => Err(err(
            Code::E0531,
            format!(
                "{what} expects a list, tuple, set or deque, got {}",
                type_name(other)
            ),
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

fn one_arg<'a>(args: &'a [Value], what: &str) -> Result<&'a Value, String> {
    args.first()
        .ok_or_else(|| err(Code::E0533, format!("{what} is missing an argument")))
}

// ── deque ─────────────────────────────────────────────────────────────────────

/// `deque.new([items], maxlen: n)` → `Deque`.
pub(crate) fn deque_new(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = split_kwargs(args, &["maxlen"], "deque.new")?;
    if pos.len() > 1 {
        return Err(err(
            Code::E0533,
            "deque.new takes at most 1 positional argument (the initial items)",
        ));
    }
    let mut maxlen = None;
    for (k, v) in &kw {
        if k == "maxlen" {
            maxlen = match v {
                Value::Nil => None,
                Value::Int(n) if *n >= 0 => Some(
                    usize::try_from(*n)
                        .map_err(|_| err(Code::E0534, "deque.new: maxlen too large"))?,
                ),
                Value::Int(n) => {
                    return Err(err(
                        Code::E0534,
                        format!("deque.new: maxlen must be >= 0, got {n}"),
                    ))
                }
                other => {
                    return Err(err(
                        Code::E0531,
                        format!("deque.new: maxlen must be an int, got {}", type_name(other)),
                    ))
                }
            };
        }
    }
    let mut d = Deque::new(maxlen);
    if let Some(init) = pos.first() {
        // Com `maxlen`, os primeiros itens a mais são descartados (ficam os ÚLTIMOS),
        // como o Python. É o comportamento documentado de uma janela limitada.
        for x in iter_items(init, "deque.new")? {
            d.push_back(x);
        }
    }
    Ok(Value::Object {
        type_name: Rc::new("Deque".into()),
        data: Rc::new(RefCell::new(d)),
    })
}

pub(crate) fn deque_method(d: &DequeCell, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // push_* devolvem o item DESCARTADO por `maxlen` (ou nil): nada some em silêncio.
        "push_back" => {
            let x = one_arg(args, "push_back")?.clone();
            Ok(opt(d.borrow_mut().push_back(x)))
        }
        "push_front" => {
            let x = one_arg(args, "push_front")?.clone();
            Ok(opt(d.borrow_mut().push_front(x)))
        }
        "pop_back" => Ok(opt(d.borrow_mut().pop_back())),
        "pop_front" => Ok(opt(d.borrow_mut().pop_front())),
        "front" => Ok(opt(d.borrow().front().cloned())),
        "back" => Ok(opt(d.borrow().back().cloned())),
        "get" => {
            let i = int_arg(args, 0, "get")?;
            Ok(opt(d.borrow().get(i).cloned()))
        }
        "extend" => {
            let items = iter_items(one_arg(args, "extend")?, "extend")?; // snapshot antes do borrow_mut
            let mut b = d.borrow_mut();
            for x in items {
                b.push_back(x);
            }
            Ok(Value::Nil)
        }
        "rotate" => {
            let n = if args.is_empty() { 1 } else { int_arg(args, 0, "rotate")? };
            d.borrow_mut().rotate(n);
            Ok(Value::Nil)
        }
        "clear" => {
            d.borrow_mut().clear();
            Ok(Value::Nil)
        }
        "contains" => {
            let v = one_arg(args, "contains")?;
            Ok(Value::Bool(d.borrow().iter().any(|x| x == v)))
        }
        "len" => Ok(Value::Int(d.borrow().len() as i64)),
        "is_empty" => Ok(Value::Bool(d.borrow().is_empty())),
        "maxlen" => Ok(d.borrow().maxlen().map(|n| Value::Int(n as i64)).unwrap_or(Value::Nil)),
        "to_list" => Ok(new_list(deque_items(d))),
        other => Err(err(
            Code::E0542,
            format!(
                "Deque has no method `{other}` (try push_back/push_front/pop_back/pop_front/front/back/get/\
                 extend/rotate/clear/contains/len/is_empty/maxlen/to_list)"
            ),
        )),
    }
}

/// Snapshot dos elementos, da frente para trás (para `for x in d` e `to_list`).
pub(crate) fn deque_items(d: &DequeCell) -> Vec<Value> {
    d.borrow().iter().cloned().collect()
}

// ── heap ──────────────────────────────────────────────────────────────────────

fn heap_new(args: &[Value], max: bool) -> Result<Value, String> {
    let what = if max { "heap.max" } else { "heap.min" };
    if args.len() > 1 {
        return Err(err(
            Code::E0533,
            format!("{what} takes at most 1 argument (a key function)"),
        ));
    }
    let key_fn = match args.first() {
        None | Some(Value::Nil) => None,
        Some(
            f @ (Value::Closure { .. }
            | Value::Native(_)
            | Value::NativeFn(_)
            | Value::NativeClosure(_)),
        ) => Some(f.clone()),
        Some(other) => {
            return Err(err(
                Code::E0531,
                format!("{what} expects a key function, got {}", type_name(other)),
            ));
        }
    };
    let heap = if max { Heap::max() } else { Heap::min() };
    let obj = HeapObj {
        heap,
        key_fn,
        shape: None,
    };
    Ok(Value::Object {
        type_name: Rc::new("Heap".into()),
        data: Rc::new(RefCell::new(obj)),
    })
}

/// `heap.min([key])` → heap mínima.
pub(crate) fn heap_min(args: &[Value]) -> Result<Value, String> {
    heap_new(args, false)
}

/// `heap.max([key])` → heap máxima.
pub(crate) fn heap_max(args: &[Value]) -> Result<Value, String> {
    heap_new(args, true)
}

pub(crate) fn heap_method(h: &HeapCell, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .push(item) — a prioridade é `key(item)` (ou o próprio item, sem key);
        // .push(item, prioridade) — prioridade explícita (só sem key function).
        "push" => {
            let item = one_arg(args, "push")?.clone();
            if args.len() > 2 {
                return Err(err(
                    Code::E0533,
                    "push takes 1 or 2 arguments: (item) or (item, priority)",
                ));
            }
            // A função de chave do utilizador corre SEM o heap emprestado: pode, por
            // exemplo, ler `h.len()` sem um `already borrowed`.
            let key_fn = h.borrow().key_fn.clone();
            let prio = match (&key_fn, args.get(1)) {
                (Some(_), Some(_)) => {
                    return Err(err(
                        Code::E0546,
                        "push: this heap already has a key function; pass only the item, \
                         or create the heap without a key to give explicit priorities",
                    ))
                }
                (Some(f), None) => crate::eval::call(f.clone(), vec![item.clone()])
                    .map_err(|c| c.into_message())?,
                (None, Some(p)) => p.clone(),
                (None, None) => item.clone(),
            };
            let key = HeapKey::from_value(&prio)?;
            let shape = key.shape();
            let mut b = h.borrow_mut();
            match &b.shape {
                Some(s) if *s != shape => {
                    return Err(err(
                        Code::E0546,
                        format!(
                            "push: priority `{}` is a {} but this heap holds {} priorities; \
                             all priorities in one heap must have the same type so their order is defined",
                            crate::value::display(&prio),
                            shape.describe(),
                            s.describe()
                        ),
                    ))
                }
                Some(_) => {}
                None => b.shape = Some(shape),
            }
            b.heap.push(key, item);
            Ok(Value::Nil)
        }
        "pop" => {
            let mut b = h.borrow_mut();
            let out = b.heap.pop().map(|(_, x)| x);
            if b.heap.is_empty() {
                b.shape = None; // vazia: pode voltar a receber outro tipo de prioridade
            }
            Ok(opt(out))
        }
        // .pop_with_priority() → (prioridade, item), ou nil se vazia.
        "pop_with_priority" => {
            let mut b = h.borrow_mut();
            let out = b
                .heap
                .pop()
                .map(|(k, x)| Value::Tuple(Rc::new(vec![k.to_value(), x])));
            if b.heap.is_empty() {
                b.shape = None;
            }
            Ok(opt(out))
        }
        "peek" => Ok(opt(h.borrow().heap.peek().map(|(_, x)| x.clone()))),
        "peek_priority" => Ok(opt(h.borrow().heap.peek().map(|(k, _)| k.to_value()))),
        "len" => Ok(Value::Int(h.borrow().heap.len() as i64)),
        "is_empty" => Ok(Value::Bool(h.borrow().heap.is_empty())),
        "clear" => {
            let mut b = h.borrow_mut();
            b.heap.clear();
            b.shape = None;
            Ok(Value::Nil)
        }
        "contains" => {
            let v = one_arg(args, "contains")?;
            Ok(Value::Bool(
                h.borrow().heap.sorted().iter().any(|(_, x)| *x == v),
            ))
        }
        // .to_list() → os itens pela ordem em que `pop` os daria; NÃO esvazia a heap.
        "to_list" => Ok(new_list(
            h.borrow()
                .heap
                .sorted()
                .into_iter()
                .map(|(_, x)| x.clone())
                .collect(),
        )),
        other => Err(err(
            Code::E0542,
            format!(
                "Heap has no method `{other}` (try push/pop/pop_with_priority/peek/peek_priority/\
                 len/is_empty/clear/contains/to_list)"
            ),
        )),
    }
}

/// `<Heap min len=3>` — a heap não se imprime por extenso (a ordem interna não é a
/// de saída; mostrá-la enganaria). `to_list()` dá a ordem real.
pub(crate) fn heap_display(h: &HeapCell) -> String {
    let b = h.borrow();
    format!(
        "<Heap {} len={}>",
        if b.heap.is_max() { "max" } else { "min" },
        b.heap.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_float_sem_perda_de_precisao() {
        let big = (1i64 << 53) + 1;
        assert_eq!(cmp_int_float(big, (1i64 << 53) as f64), Ordering::Greater);
        assert_eq!(cmp_int_float(2, 2.0), Ordering::Equal);
        assert_eq!(cmp_int_float(2, 2.5), Ordering::Less);
        assert_eq!(cmp_int_float(-2, -2.5), Ordering::Greater);
        assert_eq!(cmp_int_float(i64::MAX, 1e30), Ordering::Less);
        assert_eq!(cmp_int_float(i64::MIN, -1e30), Ordering::Greater);
        assert_eq!(
            cmp_int_float(i64::MIN, -9_223_372_036_854_775_808.0),
            Ordering::Equal
        );
    }

    #[test]
    fn nan_e_tipos_invalidos_sao_rejeitados() {
        assert!(HeapKey::from_value(&Value::Float(f64::NAN))
            .unwrap_err()
            .starts_with("E0534"));
        assert!(HeapKey::from_value(&Value::Nil)
            .unwrap_err()
            .starts_with("E0531"));
        let t = Value::Tuple(Rc::new(vec![Value::Int(1), Value::Float(f64::NAN)]));
        assert!(HeapKey::from_value(&t).unwrap_err().starts_with("E0534"));
    }
}
