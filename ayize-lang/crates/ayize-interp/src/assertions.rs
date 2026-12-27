//! As asserções dos testes, e como uma falha mostra os valores (AEP-0073, §4 e §5).
//!
//! `assert(a == b)` tem uma instrução própria no motor ([`crate::vm`]): só ele conhece os dois lados da
//! condição. As outras são funções normais. Todas falham com E0550.

use crate::codes::{err, Code};
use crate::value::{display, display_quoted, type_name, Value};
use ayize_parser::ast::BinOp;
use std::rc::Rc;

type Native = Result<Value, String>;

/// Os nomes dos dois lados numa falha.
struct Sides {
    a: &'static str,
    b: &'static str,
    /// Onde está um elemento que só existe de um lado.
    only_a: &'static str,
    only_b: &'static str,
}

const LEFT_RIGHT: Sides = Sides { a: "left", b: "right", only_a: "only on the left", only_b: "only on the right" };
const ACTUAL: Sides =
    Sides { a: "actual", b: "expected", only_a: "only in the actual value", only_b: "only in the expected value" };

// ── As funções ──

/// `assert(cond, [message])`, quando a condição não chega ao motor (`x |> assert`, `let f = assert`).
pub(crate) fn assert(args: &[Value]) -> Native {
    count("assert", args, 1, 2)?;
    match &args[0] {
        Value::Bool(true) => Ok(Value::Nil),
        Value::Bool(false) => Err(failure(args.get(1), &[])),
        other => Err(err(Code::E0550, format!("assert expects a boolean, got {}", type_name(other)))),
    }
}

/// A falha de `assert(condition)`: `text` é a condição, e `sides` os valores da comparação, se for uma.
pub(crate) fn condition_failed(text: &str, sides: Option<(&BinOp, &Value, &Value)>, message: Option<&Value>) -> String {
    let mut lines = vec![text.to_string()];
    if let Some((op, a, b)) = sides {
        show_both(a, b, &LEFT_RIGHT, *op == BinOp::Eq, &mut lines);
        if !matches!(op, BinOp::Eq | BinOp::Ne) && (is_nan(a) || is_nan(b)) {
            lines.push("every comparison with NaN is false".into());
        }
    }
    let error = failure(message, &lines);
    remember(&error, sides.map(|(_, a, b)| (a, b)));
    error
}

pub(crate) fn assert_eq(args: &[Value]) -> Native {
    count("assert_eq", args, 2, 3)?;
    if same(&args[0], &args[1])? { Ok(Value::Nil) } else { Err(not_equal(&args[0], &args[1], args.get(2), None)) }
}

pub(crate) fn assert_ne(args: &[Value]) -> Native {
    count("assert_ne", args, 2, 3)?;
    if same(&args[0], &args[1])? { Err(both_equal(&args[0], &args[1], args.get(2), None)) } else { Ok(Value::Nil) }
}

/// `assert_err(result, [contains])` devolve o erro, para o continuar a verificar.
pub(crate) fn assert_err(args: &[Value]) -> Native {
    count("assert_err", args, 1, 2)?;
    let part = match args.get(1) {
        None => None,
        Some(Value::Str(s)) => Some(s),
        Some(other) => {
            return Err(err(Code::E0531, format!("assert_err: `contains` must be a string, got {}", type_name(other))))
        }
    };
    match &args[0] {
        Value::Result(false, e) => match part {
            Some(p) if !display(e).contains(p.as_str()) => {
                Err(failure(None, &[format!("the error {} does not contain {}", shown(e), display_quoted(&args[1]))]))
            }
            _ => Ok((**e).clone()),
        },
        ok @ Value::Result(true, _) => Err(failure(None, &[format!("expected an Err, got {}", shown(ok))])),
        other => Err(err(Code::E0531, format!("assert_err expects a Result (Ok/Err), got {}", type_name(other)))),
    }
}

/// `assert_close(actual, expected, rel: 1e-9, abs: 0.0, message: "…")`.
pub(crate) fn assert_close(args: &[Value]) -> Native {
    let (args, kw) = crate::modules::extract_kwargs(args);
    crate::modules::kw_check(&kw, &["rel", "abs", "message"], "assert_close")?;
    count("assert_close", args, 2, 2)?;
    let tolerance = |name: &str, default: f64| match kw.get(name) {
        None => Ok(default),
        Some(v) => match crate::num::as_f64(v) {
            // `>=` é falso com NaN.
            Some(x) if x >= 0.0 => Ok(x),
            Some(_) => Err(err(Code::E0531, format!("assert_close: `{name}` must be zero or more, got {}", display(v)))),
            None => Err(err(Code::E0531, format!("assert_close: `{name}` must be a number, got {}", type_name(v)))),
        },
    };
    let mut c = Close { rel: tolerance("rel", 1e-9)?, abs: tolerance("abs", 0.0)?, checked: 0, far: 0, worst: None };
    if let Some(lines) = c.values(&args[0], &args[1], &mut Vec::new())? {
        return Err(failure(kw.get("message"), &[lines]));
    }
    let Some(w) = &c.worst else { return Ok(Value::Nil) };
    let error = failure(kw.get("message"), &c.explain(w));
    remember(&error, Some((&Value::Float(w.a), &Value::Float(w.b))));
    Err(error)
}

fn count(name: &str, args: &[Value], min: usize, max: usize) -> Result<(), String> {
    if (min..=max).contains(&args.len()) {
        return Ok(());
    }
    let want = if min == max { min.to_string() } else { format!("{min} or {max}") };
    Err(err(Code::E0581, format!("`{name}` expects {want} argument(s), got {}", args.len())))
}

/// O `==` da linguagem.
pub(crate) fn same(a: &Value, b: &Value) -> Result<bool, String> {
    match crate::eval::dispatch_binop(&BinOp::Eq, a.clone(), b.clone())? {
        Value::Bool(b) => Ok(b),
        // Uma `Column` compara-se elemento a elemento, e não há um só resultado.
        other => Err(err(Code::E0531, format!("`==` between {} and {} gives {}, not a boolean", kind(a), kind(b), kind(&other)))),
    }
}

// ── A mensagem ──

fn failure(message: Option<&Value>, lines: &[String]) -> String {
    let mut out = match message {
        Some(m) => err(Code::E0550, format!("assertion failed: {}", display(m))),
        None => err(Code::E0550, "assertion failed"),
    };
    for l in lines.iter().flat_map(|l| l.split('\n')) {
        out.push_str("\n  ");
        out.push_str(l);
    }
    out
}

/// `actual` e `expected` tinham de ser iguais. `title` substitui o «assertion failed» (no `test.expect`).
pub(crate) fn not_equal(a: &Value, b: &Value, message: Option<&Value>, title: Option<&str>) -> String {
    let mut lines = Vec::new();
    show_both(a, b, &ACTUAL, true, &mut lines);
    finish(a, b, message, title, &lines)
}

pub(crate) fn both_equal(a: &Value, b: &Value, message: Option<&Value>, title: Option<&str>) -> String {
    let (x, y) = (shown(a), shown(b));
    let line = if x == y { format!("both are {x}") } else { format!("{x} == {y}") };
    finish(a, b, message, title, &[line])
}

fn finish(a: &Value, b: &Value, message: Option<&Value>, title: Option<&str>, lines: &[String]) -> String {
    let error = failure(message, lines);
    let error = match title {
        Some(t) => error.replacen("assertion failed", t, 1),
        None => error,
    };
    remember(&error, Some((a, b)));
    error
}

/// Guarda os dois valores para o relatório, que os leva em campos próprios.
fn remember(error: &str, sides: Option<(&Value, &Value)>) {
    if let (Some((a, b)), Some(case)) = (sides, crate::testrun::current_case()) {
        case.compared(error, shown(a), shown(b));
    }
}

/// Até onde se mostra um valor.
const MAX_SHOWN: usize = 2000;

fn cut(s: String) -> String {
    match s.char_indices().nth(MAX_SHOWN) {
        Some((at, _)) => format!("{}… ({} more characters)", &s[..at], s[at..].chars().count()),
        None => s,
    }
}

/// Um valor numa mensagem: os textos com aspas, e cortado se for enorme.
pub(crate) fn shown(v: &Value) -> String {
    let table = match v {
        Value::Object { data, .. } => crate::modules::table_text(data),
        _ => None,
    };
    cut(table.unwrap_or_else(|| display_quoted(v)))
}

fn show_both(a: &Value, b: &Value, sides: &Sides, equality: bool, lines: &mut Vec<String>) {
    if let (true, Value::Str(x), Value::Str(y)) = (equality, a, b) {
        if x.contains('\n') || y.contains('\n') {
            lines.push(format!("- {}, + {}", sides.b, sides.a));
            lines.push(cut(line_diff(y, x)));
            return;
        }
    }
    let width = sides.a.len().max(sides.b.len()) + 1;
    for (name, v) in [(sides.a, a), (sides.b, b)] {
        let text = shown(v);
        // Uma tabela começa na linha seguinte, para as colunas ficarem alinhadas.
        let text = if text.contains('\n') { format!("\n  {}", text.trim_end().replace('\n', "\n  ")) } else { text };
        lines.push(format!("{:<width$} {text}", format!("{name}:")).trim_end().to_string());
    }
    if !equality {
        return;
    }
    let mut d = Diff { sides, count: 0, first: None, reason: None, seen: Vec::new() };
    d.walk(a, b, "");
    if let Some(first) = d.first.take() {
        let more = if d.count > 1 { format!(" (and {} more)", d.count - 1) } else { String::new() };
        lines.push(format!("{first}{more}"));
    }
    lines.extend(d.reason);
}

/// O tipo de um valor como o utilizador o conhece: `Item`, `Tensor`, `integer`.
fn kind(v: &Value) -> &str {
    match v {
        Value::Struct { type_name, .. } | Value::Object { type_name, .. } => type_name,
        Value::Enum { enum_name, .. } => enum_name,
        v => type_name(v),
    }
}

fn is_nan(v: &Value) -> bool {
    crate::num::as_f64(v).is_some_and(f64::is_nan)
}

// ── Onde está a diferença ──

struct Diff<'a> {
    sides: &'a Sides,
    count: usize,
    /// A primeira, já escrita. Nenhuma se os valores não têm nada dentro: já se vêem inteiros.
    first: Option<String>,
    /// Porque não são iguais dois valores que se escrevem da mesma forma.
    reason: Option<String>,
    /// Os pares de contentores a comparar nesta cadeia (uma lista pode conter-se).
    seen: Vec<(*const (), *const ())>,
}

/// Até que profundidade se procura. Mais fundo, a diferença é o contentor inteiro.
const MAX_DEPTH: usize = 100;

impl Diff<'_> {
    fn found(&mut self, path: &str, what: impl FnOnce() -> String) {
        self.count += 1;
        if self.count == 1 {
            self.first = Some(if path.is_empty() { what() } else { format!("at {path}: {}", what()) });
        }
    }

    fn walk(&mut self, a: &Value, b: &Value, path: &str) {
        let pair = match (a, b) {
            (Value::List(x), Value::List(y)) => (Rc::as_ptr(x) as *const (), Rc::as_ptr(y) as *const ()),
            (Value::Map(x), Value::Map(y)) => (Rc::as_ptr(x) as *const (), Rc::as_ptr(y) as *const ()),
            (Value::Struct { fields: x, .. }, Value::Struct { fields: y, .. }) => {
                (Rc::as_ptr(x) as *const (), Rc::as_ptr(y) as *const ())
            }
            _ => return self.inside(a, b, path),
        };
        if std::ptr::eq(pair.0, pair.1) || self.seen.contains(&pair) {
            return; // o mesmo, ou já a ser comparado: não acrescenta diferenças
        }
        if self.seen.len() >= MAX_DEPTH {
            return self.leaf(a, b, path);
        }
        self.seen.push(pair);
        self.inside(a, b, path);
        self.seen.pop();
    }

    fn inside(&mut self, a: &Value, b: &Value, path: &str) {
        match (a, b) {
            (Value::List(x), Value::List(y)) => self.items(&x.borrow(), &y.borrow(), path, |i| format!("[{i}]")),
            (Value::Tuple(x), Value::Tuple(y)) => self.items(x, y, path, |i| format!("[{i}]")),
            (Value::Result(x, p), Value::Result(y, q)) if x == y => self.walk(p, q, path),
            (
                Value::Enum { enum_name: ea, variant: va, payload: x },
                Value::Enum { enum_name: eb, variant: vb, payload: y },
            ) if ea == eb && va == vb => self.items(x, y, path, |i| format!(".{i}")),
            (Value::Map(x), Value::Map(y)) => {
                let (x, y) = (x.borrow(), y.borrow());
                let at = |k: &str| format!("{path}[{}]", ayize_parser::show::quoted(k));
                for (k, v) in x.iter() {
                    match y.get(k) {
                        Some(w) => self.walk(v, w, &at(k)),
                        None => self.only(self.sides.only_a, v, &at(k)),
                    }
                }
                for (k, v) in y.iter().filter(|(k, _)| !x.contains_key(k)) {
                    self.only(self.sides.only_b, v, &at(k));
                }
            }
            (Value::Struct { type_name: ta, fields: x }, Value::Struct { type_name: tb, fields: y }) if ta == tb => {
                let (x, y) = (x.borrow(), y.borrow());
                let mut names: Vec<&String> = x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))).collect();
                names.sort(); // a ordem do `HashMap` muda de corrida para corrida
                for k in names {
                    let at = format!("{path}.{k}");
                    match (x.get(k), y.get(k)) {
                        (Some(v), Some(w)) => self.walk(v, w, &at),
                        (Some(v), None) => self.only(self.sides.only_a, v, &at),
                        (None, Some(w)) => self.only(self.sides.only_b, w, &at),
                        (None, None) => {}
                    }
                }
            }
            (Value::Set(x), Value::Set(y)) if !Rc::ptr_eq(x, y) => {
                let (x, y) = (x.borrow(), y.borrow());
                for v in x.iter().filter(|v| !y.contains(v)) {
                    self.only(self.sides.only_a, v, path);
                }
                for v in y.iter().filter(|v| !x.contains(v)) {
                    self.only(self.sides.only_b, v, path);
                }
            }
            _ => self.leaf(a, b, path),
        }
    }

    fn items(&mut self, x: &[Value], y: &[Value], path: &str, at: impl Fn(usize) -> String) {
        for i in 0..x.len().max(y.len()) {
            // O caminho só se escreve se fizer falta: numa lista grande quase tudo é igual.
            match (x.get(i), y.get(i)) {
                (Some(v), Some(w)) if plain(v) && plain(w) && v == w => {}
                (Some(v), Some(w)) => self.walk(v, w, &format!("{path}{}", at(i))),
                (Some(v), None) => self.only(self.sides.only_a, v, &format!("{path}{}", at(i))),
                (None, Some(w)) => self.only(self.sides.only_b, w, &format!("{path}{}", at(i))),
                (None, None) => {}
            }
        }
    }

    fn only(&mut self, side: &str, v: &Value, path: &str) {
        self.found(path, || format!("{side}: {}", shown(v)));
    }

    fn leaf(&mut self, a: &Value, b: &Value, path: &str) {
        if a == b {
            return;
        }
        if self.count == 0 {
            self.reason = never_equal(a, b);
        }
        let (x, y) = (shown(a), shown(b));
        let types = kind(a) != kind(b);
        if path.is_empty() {
            // O valor inteiro já se vê nas linhas de cima.
            if x == y && types {
                self.found(path, || format!("the types differ: {} and {}", kind(a), kind(b)));
            }
            return;
        }
        self.found(path, || if types { format!("{x} ({}) != {y} ({})", kind(a), kind(b)) } else { format!("{x} != {y}") });
    }
}

/// Um valor sem outros dentro.
fn plain(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::Float(_) | Value::Num(..) | Value::Bool(_) | Value::Str(_) | Value::Bytes(_) | Value::Nil)
}

/// Porque é que dois valores destes nunca são iguais, se for o caso.
fn never_equal(a: &Value, b: &Value) -> Option<String> {
    if is_nan(a) && is_nan(b) {
        return Some("NaN is never equal to anything, not even to itself".into());
    }
    if kind(a) != kind(b) {
        return None;
    }
    let hint = match (a, kind(a)) {
        (Value::Object { .. }, "Tensor") => "; compare their numbers with `assert_close`",
        (Value::Object { .. }, _) => "; compare what they contain",
        (Value::Closure(_) | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_), _) => "; compare what they return",
        _ => return None,
    };
    Some(format!("`==` never holds between two {} values{hint}", kind(a)))
}

// ── As diferenças entre dois textos, linha a linha ──

/// Quantas linhas iguais se mostram à volta de uma diferença.
const CONTEXT: usize = 2;
/// Acima disto não se procura o melhor alinhamento: o custo é o produto das linhas dos dois textos.
const MAX_CELLS: usize = 1_000_000;

/// O que é preciso mudar em `old` para dar `new`: `- ` sai, `+ ` entra.
fn line_diff(old: &str, new: &str) -> String {
    let (x, y): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    let start = x.iter().zip(&y).take_while(|(a, b)| a == b).count();
    let end = x[start..].iter().rev().zip(y[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (mx, my) = (&x[start..x.len() - end], &y[start..y.len() - end]);

    let mut ops: Vec<(char, &str)> = x[..start].iter().map(|l| (' ', *l)).collect();
    if mx.len().saturating_mul(my.len()) > MAX_CELLS {
        ops.extend(mx.iter().map(|l| ('-', *l)));
        ops.extend(my.iter().map(|l| ('+', *l)));
    } else {
        // `common[i][j]`: quantas linhas têm em comum `mx[i..]` e `my[j..]`.
        let mut common = vec![vec![0u32; my.len() + 1]; mx.len() + 1];
        for i in (0..mx.len()).rev() {
            for j in (0..my.len()).rev() {
                common[i][j] =
                    if mx[i] == my[j] { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < mx.len() || j < my.len() {
            if i < mx.len() && j < my.len() && mx[i] == my[j] {
                ops.push((' ', mx[i]));
                (i, j) = (i + 1, j + 1);
            } else if j == my.len() || (i < mx.len() && common[i + 1][j] >= common[i][j + 1]) {
                ops.push(('-', mx[i]));
                i += 1;
            } else {
                ops.push(('+', my[j]));
                j += 1;
            }
        }
    }
    ops.extend(x[x.len() - end..].iter().map(|l| (' ', *l)));

    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| o.0 != ' ').map(|(i, _)| i).collect();
    let mut out: Vec<String> = Vec::new();
    let mut next = 0;
    let mut k = 0;
    for (i, (sign, line)) in ops.iter().enumerate() {
        while changed.get(k).is_some_and(|c| c + CONTEXT < i) {
            k += 1;
        }
        if changed.get(k).is_none_or(|c| c.abs_diff(i) > CONTEXT) {
            continue;
        }
        if i > next {
            out.push("…".into());
        }
        next = i + 1;
        // Um `\r` no fim é muitas vezes a única diferença, e não se vê.
        out.push(format!("{sign} {}", line.replace('\r', "\\r")).trim_end().to_string());
    }
    if next < ops.len() {
        out.push("…".into());
    }
    out.join("\n")
}

// ── assert_close ──

struct Close {
    rel: f64,
    abs: f64,
    checked: usize,
    far: usize,
    worst: Option<Far>,
}

/// Dois números que não estão perto, e onde.
struct Far {
    path: Vec<usize>,
    a: f64,
    b: f64,
}

impl Far {
    /// NaN é a maior diferença que há.
    fn size(&self) -> f64 {
        let d = (self.a - self.b).abs();
        if d.is_nan() { f64::INFINITY } else { d }
    }
}

impl Close {
    /// A mesma regra do `math.isclose` do Python.
    fn near(&self, a: f64, b: f64) -> bool {
        if a == b {
            return true; // também dois infinitos do mesmo sinal
        }
        if a.is_infinite() || b.is_infinite() {
            return false;
        }
        (a - b).abs() <= self.limit(a, b)
    }

    fn limit(&self, a: f64, b: f64) -> f64 {
        (self.rel * a.abs().max(b.abs())).max(self.abs)
    }

    fn number(&mut self, a: f64, b: f64, path: &[usize]) {
        self.checked += 1;
        if self.near(a, b) {
            return;
        }
        self.far += 1;
        let f = Far { path: Vec::new(), a, b };
        if self.worst.as_ref().is_none_or(|w| f.size() > w.size()) {
            self.worst = Some(Far { path: path.to_vec(), ..f });
        }
    }

    /// Compara os dois valores. `Some` se nem a forma deles é a mesma.
    fn values(&mut self, a: &Value, b: &Value, path: &mut Vec<usize>) -> Result<Option<String>, String> {
        if let (Some(x), Some(y)) = (crate::num::as_f64(a), crate::num::as_f64(b)) {
            self.number(x, y, path);
            return Ok(None);
        }
        if let (Some(x), Some(y)) = (tensor(a), tensor(b)) {
            if x.shape != y.shape {
                return Ok(Some(format!("the shapes differ: {:?} and {:?}", x.shape, y.shape)));
            }
            for (i, (p, q)) in x.data.iter().zip(&y.data).enumerate() {
                if !self.near(*p, *q) {
                    let mut at = path.clone();
                    at.extend(unravel(i, &x.shape));
                    self.number(*p, *q, &at);
                } else {
                    self.checked += 1;
                }
            }
            return Ok(None);
        }
        if let (Value::List(x), Value::List(y)) = (a, b) {
            let (x, y) = (x.borrow(), y.borrow());
            if x.len() != y.len() {
                let at = if path.is_empty() { String::new() } else { format!("at {}: ", place(path)) };
                return Ok(Some(format!("{at}the shapes differ: {} and {} elements", x.len(), y.len())));
            }
            if path.len() >= MAX_DEPTH {
                return Err(err(Code::E0531, "assert_close: the lists are nested too deeply"));
            }
            for (i, (v, w)) in x.iter().zip(y.iter()).enumerate() {
                path.push(i);
                let r = self.values(v, w, path)?;
                path.pop();
                if r.is_some() {
                    return Ok(r);
                }
            }
            return Ok(None);
        }
        let at = if path.is_empty() { String::new() } else { format!(" at {}", place(path)) };
        Err(err(
            Code::E0531,
            format!("assert_close compares two numbers, two lists of numbers or two tensors, got {} and {}{at}", kind(a), kind(b)),
        ))
    }

    fn explain(&self, w: &Far) -> Vec<String> {
        let show = |x: f64| display(&Value::Float(x));
        let (a, b) = (show(w.a), show(w.b));
        let mut lines = Vec::new();
        let place = if w.path.is_empty() { String::new() } else { format!("largest difference at {}: ", place(&w.path)) };
        if w.a.is_nan() || w.b.is_nan() {
            lines.push(format!("{place}{a} and {b}; NaN is not close to anything"));
        } else {
            let (d, limit) = ((w.a - w.b).abs(), self.limit(w.a, w.b));
            lines.push(format!("{place}{a} and {b} differ by {}, and the tolerance is {}", size(d), size(limit)));
        }
        if !w.path.is_empty() {
            lines.push(format!("{} of {} numbers are not close", self.far, self.checked));
        }
        if (w.a == 0.0 || w.b == 0.0) && self.abs == 0.0 && w.size().is_finite() {
            lines.push("`rel` cannot match a number with 0.0: pass `abs`, e.g. `abs: 1e-9`".into());
        }
        lines
    }
}

/// Uma diferença ou uma tolerância: `0.5`, mas `2.5e-9` em vez de uma fila de zeros.
fn size(x: f64) -> String {
    if x == 0.0 || (1e-4..1e6).contains(&x) { x.to_string() } else { format!("{x:e}") }
}

fn tensor(v: &Value) -> Option<&ayize_stdlib::linalg::Tensor> {
    let Value::Object { data, .. } = v else { return None };
    data.downcast_ref()
}

fn place(path: &[usize]) -> String {
    path.iter().map(|i| format!("[{i}]")).collect()
}

/// Os índices do elemento `i` de um tensor, que se guarda por linhas.
fn unravel(mut i: usize, shape: &[usize]) -> Vec<usize> {
    let mut at = vec![0; shape.len()];
    for (d, n) in shape.iter().enumerate().rev() {
        at[d] = i % (*n).max(1);
        i /= (*n).max(1);
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_diferencas_mostram_so_o_que_ha_a_volta() {
        let old: Vec<String> = (0..20).map(|i| format!("l{i}")).collect();
        let mut new = old.clone();
        new[10] = "x".into();
        assert_eq!(line_diff(&old.join("\n"), &new.join("\n")), "…\n  l8\n  l9\n- l10\n+ x\n  l11\n  l12\n…");
        assert_eq!(line_diff("a\nb", "a\nc\nb"), "  a\n+ c\n  b");
        assert_eq!(line_diff("a\r\n", "a\n"), "- a\\r\n+ a\n");
    }

    /// Dois textos sem nada em comum e com muitas linhas não gastam memória com o produto delas.
    #[test]
    fn textos_enormes_nao_se_alinham() {
        let x: Vec<String> = (0..5000).map(|i| format!("a{i}")).collect();
        let y: Vec<String> = (0..5000).map(|i| format!("b{i}")).collect();
        let d = line_diff(&x.join("\n"), &y.join("\n"));
        assert!(d.starts_with("- a0\n") && d.ends_with("+ b4999"));
    }

    #[test]
    fn o_indice_de_um_elemento_de_um_tensor() {
        assert_eq!(unravel(5, &[2, 3]), [1, 2]);
        assert_eq!(unravel(0, &[]), Vec::<usize>::new());
    }
}
