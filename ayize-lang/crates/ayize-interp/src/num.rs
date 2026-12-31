//! Os números de tamanho fixo em runtime (AEP-0043, F2): `u8`, `i32`, `f32`…
//!
//! Cada valor é um [`Value::Num`]: o tipo e 64 bits (um inteiro com o sinal estendido, ou os bits do `f32`),
//! para o `Value` não crescer. As contas fazem-se em `i128`, onde nenhuma de 64 bits transborda, e só depois
//! se pergunta se o resultado cabe. O `int` e o `float` não passam por aqui: têm o caminho rápido deles (`vm::ops`).

use crate::codes::{err, Code};
use crate::eval::{op_sym, rt, EvalResult};
use crate::typing::Check;
use crate::value::{display, type_name, Value};
use ayize_parser::ast::BinOp;
use ayize_parser::num::{self, IntArg, NumKind};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

/// `n` como `k`, se couber.
pub(crate) fn int(k: NumKind, n: i128) -> Option<Value> {
    k.fits(n).then_some(Value::Num(k, n as u64))
}

pub(crate) fn f32(x: f32) -> Value {
    Value::Num(NumKind::F32, x.to_bits().into())
}

fn int_bits(k: NumKind, bits: u64) -> i128 {
    if k == NumKind::U64 { bits.into() } else { (bits as i64).into() }
}

fn f32_bits(bits: u64) -> f32 {
    f32::from_bits(bits as u32)
}

/// O valor de um inteiro de qualquer tipo.
pub(crate) fn as_int(v: &Value) -> Option<i128> {
    match v {
        Value::Int(n) => Some((*n).into()),
        Value::Num(k, bits) if k.is_int() => Some(int_bits(*k, *bits)),
        _ => None,
    }
}

/// O valor de qualquer número, arredondado se for preciso.
pub(crate) fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Float(x) => Some(*x),
        Value::Num(NumKind::F32, bits) => Some(f32_bits(*bits).into()),
        v => as_int(v).map(|n| n as f64),
    }
}

/// O `float` que se escreve como `x`: `0.1`, e não `0.10000000149011612`.
pub(crate) fn shortest(x: f32) -> f64 {
    x.to_string().parse().unwrap_or(x.into())
}

pub(crate) fn text(k: NumKind, bits: u64) -> String {
    if k.is_int() {
        return int_bits(k, bits).to_string();
    }
    let x = f32_bits(bits);
    if x.is_finite() && x.fract() == 0.0 { format!("{x:.1}") } else { x.to_string() }
}

/// Um índice de qualquer tipo inteiro, como `int`. Um que não caiba está fora de qualquer lista.
pub(crate) fn index(v: &Value) -> Option<Value> {
    match v {
        Value::Num(..) => as_int(v).map(|n| Value::Int(n.try_into().unwrap_or(i64::MAX))),
        _ => None,
    }
}

/// A igualdade de dois números de que um, pelo menos, tem tamanho fixo. Entre inteiros conta o valor; um
/// inteiro nunca é igual a um decimal, como dentro das listas (`[1] != [1.0]`).
pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (as_int(a), as_int(b)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => matches!((as_f64(a), as_f64(b)), (Some(a), Some(b)) if a == b),
        _ => false,
    }
}

pub(crate) fn cmp(a: &Value, b: &Value) -> Option<Ordering> {
    match (as_int(a), as_int(b)) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => as_f64(a)?.partial_cmp(&as_f64(b)?),
    }
}

/// `v` é o valor de um literal: passa ao tipo que `want` pede. `None` se `want` não pede outro tipo de
/// número, ou se um inteiro e um decimal se trocaram (quem chama dá o erro de tipos).
pub(crate) fn adapt(v: &Value, want: &Check) -> Option<EvalResult<Value>> {
    match (want, v) {
        (Check::Optional(c), v) => adapt(v, c),
        (Check::Num(k), v) => literal(v, *k),
        (Check::Int, Value::Num(..)) => as_int(v).and_then(|n| i64::try_from(n).ok()).map(|n| Ok(Value::Int(n))),
        (Check::Float, Value::Num(NumKind::F32, bits)) => Some(Ok(Value::Float(shortest(f32_bits(*bits))))),
        _ => None,
    }
}

/// O valor de um literal, como `k`.
pub(crate) fn literal(v: &Value, k: NumKind) -> Option<EvalResult<Value>> {
    match v {
        Value::Float(x) if !k.is_int() => Some(Ok(f32(*x as f32))),
        v if k.is_int() => as_int(v).map(|n| int(k, n).ok_or_else(|| rt(Code::E0521, k.does_not_fit(n)))),
        _ => None,
    }
}

/// O tipo de um número.
pub(crate) fn check_of(v: &Value) -> Check {
    match v {
        Value::Int(_) => Check::Int,
        Value::Float(_) => Check::Float,
        Value::Num(k, _) => Check::Num(*k),
        _ => Check::Any,
    }
}

/// O operando literal `v`, com o tipo do outro. `None` se fica como está.
pub(crate) fn operand(op: &BinOp, v: &Value, other: &Value, left: bool) -> Option<EvalResult<Value>> {
    // Um deslocamento é uma contagem, e o expoente de um inteiro também.
    let count = matches!(op, BinOp::Shl | BinOp::Shr) || *op == BinOp::Pow && as_int(if left { v } else { other }).is_some();
    if count {
        return None;
    }
    let r = adapt(v, &check_of(other))?;
    // `x == 300` com um `u8` é falso, e não um erro.
    if r.is_err() && matches!(op, BinOp::Eq | BinOp::Ne) { None } else { Some(r) }
}

fn mixed(op: &BinOp, a: &Value, b: &Value) -> crate::eval::Control {
    rt(
        Code::E0510,
        format!(
            "invalid operation `{}` between {} and {} (convert one of them: `{}(x)`)",
            op_sym(op),
            type_name(a),
            type_name(b),
            match a {
                Value::Num(k, _) => k.name(),
                Value::Float(_) => "float",
                _ => "int",
            }
        ),
    )
}

/// Uma operação entre dois números de que um, pelo menos, tem tamanho fixo.
pub(crate) fn binop(op: &BinOp, a: &Value, b: &Value) -> EvalResult<Value> {
    match op {
        BinOp::Eq => Ok(Value::Bool(cmp(a, b) == Some(Ordering::Equal))),
        BinOp::Ne => Ok(Value::Bool(cmp(a, b) != Some(Ordering::Equal))),
        BinOp::Shl | BinOp::Shr | BinOp::Pow if as_int(a).is_some() => match (a, as_int(a), as_int(b)) {
            (Value::Num(k, _), Some(x), Some(y)) => ints(op, Width::Num(*k), x, y),
            (_, Some(x), Some(y)) => ints(op, Width::Int, x, y),
            _ => Err(mixed(op, a, b)),
        },
        _ => match (a, b) {
            (Value::Num(NumKind::F32, x), Value::Num(NumKind::F32, y)) => floats(op, f32_bits(*x), f32_bits(*y)),
            (Value::Num(k, x), Value::Num(j, y)) if k == j => ints(op, Width::Num(*k), int_bits(*k, *x), int_bits(*j, *y)),
            _ => Err(mixed(op, a, b)),
        },
    }
}

/// `min`, `max`, `sum` e `mean` de uma lista cujo primeiro elemento é um `k`. Os outros têm de o ser também.
pub(crate) fn aggregate(xs: &[Value], k: NumKind, op: &str) -> EvalResult<Value> {
    if k.is_int() && xs.iter().any(|v| matches!(v, Value::Decimal(_))) {
        return crate::decimal::aggregate(xs, op);
    }
    if let Some(v) = xs.iter().find(|v| !matches!(v, Value::Num(j, _) if *j == k)) {
        return Err(rt(Code::E0546, format!("`{op}` needs numbers of one type: found {} in a list of {}", type_name(v), k.name())));
    }
    let nan = |v: &&Value| as_f64(v).is_some_and(f64::is_nan);
    let best = |want: Ordering| {
        // Como numa lista de `float`, um NaN propaga-se.
        let v = xs.iter().find(nan).or_else(|| xs.iter().reduce(|a, b| if cmp(b, a) == Some(want) { b } else { a }));
        Ok(v.cloned().unwrap_or(Value::Nil))
    };
    match op {
        "min" => best(Ordering::Less),
        "max" => best(Ordering::Greater),
        "sum" => xs.iter().skip(1).try_fold(xs.first().cloned().unwrap_or(Value::Nil), |a, b| binop(&BinOp::Add, &a, b)),
        _ => Ok(Value::Float(xs.iter().filter_map(as_f64).sum::<f64>() / xs.len() as f64)),
    }
}

/// O tipo inteiro de uma conta.
#[derive(Clone, Copy)]
enum Width {
    Int,
    Num(NumKind),
}

impl Width {
    fn name(self) -> &'static str {
        match self {
            Width::Int => "int",
            Width::Num(k) => k.name(),
        }
    }

    fn bits(self) -> u32 {
        match self {
            Width::Int | Width::Num(NumKind::U64) => 64,
            Width::Num(NumKind::I8 | NumKind::U8) => 8,
            Width::Num(NumKind::I16 | NumKind::U16) => 16,
            Width::Num(_) => 32,
        }
    }

    fn bytes(self) -> usize {
        self.bits() as usize / 8
    }

    fn make(self, n: i128) -> Option<Value> {
        match self {
            Width::Int => i64::try_from(n).ok().map(Value::Int),
            Width::Num(k) => int(k, n),
        }
    }

    /// Só os bits que cabem.
    fn wrap(self, n: i128) -> Value {
        let k = match self {
            Width::Int => return Value::Int(n as i64),
            Width::Num(k) => k,
        };
        let bits = match k {
            NumKind::I8 => n as i8 as u64,
            NumKind::I16 => n as i16 as u64,
            NumKind::I32 => n as i32 as u64,
            NumKind::U8 => n as u8 as u64,
            NumKind::U16 => n as u16 as u64,
            NumKind::U32 => n as u32 as u64,
            NumKind::U64 | NumKind::F32 => n as u64,
        };
        Value::Num(k, bits)
    }
}

/// Os operadores de bits do `int`.
pub(crate) fn int_bitwise(op: &BinOp, a: i64, b: i64) -> EvalResult<Value> {
    ints(op, Width::Int, a.into(), b.into())
}

fn ints(op: &BinOp, w: Width, a: i128, b: i128) -> EvalResult<Value> {
    let sym = op_sym(op);
    let overflow = || rt(Code::E0521, format!("integer overflow: {a} {sym} {b} does not fit in {}", w.name()));
    let by_zero = |what: &str| rt(Code::E0501, format!("{what} by zero: {a} {sym} 0"));
    let n = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div if b == 0 => return Err(by_zero("division")),
        BinOp::Mod if b == 0 => return Err(by_zero("modulo")),
        BinOp::Div => a.checked_div(b),
        // Como no `int`: o resto do mínimo por -1 é um overflow, porque a divisão também o é.
        BinOp::Mod => a.checked_div(b).filter(|q| w.make(*q).is_some()).and_then(|_| a.checked_rem(b)),
        BinOp::Pow if b < 0 => {
            return Err(rt(
                Code::E0512,
                format!("negative exponent ({b}) in an integer power: use floats (e.g. {a}.0 ** {b}.0)"),
            ))
        }
        BinOp::Pow => u32::try_from(b).ok().and_then(|e| a.checked_pow(e)),
        BinOp::BitAnd => Some(a & b),
        BinOp::BitOr => Some(a | b),
        BinOp::BitXor => Some(a ^ b),
        BinOp::Shl | BinOp::Shr => {
            let by = u32::try_from(b).ok().filter(|b| *b < w.bits()).ok_or_else(|| {
                rt(Code::E0521, format!("shift out of range: {a} {sym} {b} ({} has {} bits)", w.name(), w.bits()))
            })?;
            // Os bits que saem pela esquerda perdem-se, como no Rust e no Go.
            return Ok(if *op == BinOp::Shl { w.wrap(a << by) } else { w.wrap(a >> by) });
        }
        BinOp::Lt => return Ok(Value::Bool(a < b)),
        BinOp::Gt => return Ok(Value::Bool(a > b)),
        BinOp::Le => return Ok(Value::Bool(a <= b)),
        BinOp::Ge => return Ok(Value::Bool(a >= b)),
        _ => return Err(rt(Code::E0510, format!("invalid operation `{sym}` between {}s", w.name()))),
    };
    n.and_then(|n| w.make(n)).ok_or_else(overflow)
}

fn floats(op: &BinOp, a: f32, b: f32) -> EvalResult<Value> {
    Ok(match op {
        BinOp::Add => f32(a + b),
        BinOp::Sub => f32(a - b),
        BinOp::Mul => f32(a * b),
        BinOp::Div => f32(a / b),
        BinOp::Pow => f32(a.powf(b)),
        BinOp::Lt => Value::Bool(a < b),
        BinOp::Gt => Value::Bool(a > b),
        BinOp::Le => Value::Bool(a <= b),
        BinOp::Ge => Value::Bool(a >= b),
        _ => return Err(rt(Code::E0510, format!("invalid operation `{}` between f32s", op_sym(op)))),
    })
}

/// `-x`.
pub(crate) fn neg(k: NumKind, bits: u64) -> EvalResult<Value> {
    if !k.is_int() {
        return Ok(f32(-f32_bits(bits)));
    }
    if k.range().0 == 0 {
        return Err(rt(Code::E0511, format!("cannot negate (`-`) a value of type {}, which has no negative values", k.name())));
    }
    let n = int_bits(k, bits);
    int(k, -n).ok_or_else(|| rt(Code::E0521, format!("integer overflow: -({n}) does not fit in {}", k.name())))
}

/// `~x`.
pub(crate) fn not(v: &Value) -> EvalResult<Value> {
    match v {
        Value::Int(n) => Ok(Value::Int(!n)),
        Value::Num(k, bits) if k.is_int() => Ok(Width::Num(*k).wrap(!int_bits(*k, *bits))),
        other => Err(rt(Code::E0511, format!("`~` expects an integer, but received {}", type_name(other)))),
    }
}

/// Os métodos dos inteiros ([`num::int_method`]).
///
/// Nenhum corre em tempo constante: servem para checksums, tabelas e números de sequência, e não para escrever
/// criptografia.
pub(crate) fn method(recv: &Value, name: &str, args: &[Value]) -> Option<EvalResult<Value>> {
    let w = match recv {
        Value::Int(_) => Width::Int,
        Value::Num(k, _) if k.is_int() => Width::Num(*k),
        _ => return None,
    };
    let params = num::int_method(name)?;
    Some(int_method(w, as_int(recv)?, name, params, args))
}

fn int_method(w: Width, x: i128, name: &str, params: &[IntArg], args: &[Value]) -> EvalResult<Value> {
    if args.len() != params.len() {
        return Err(rt(Code::E0581, format!("`{name}` expects {} argument(s), got {}", params.len(), args.len())));
    }
    let mut given = [0; 2];
    for ((slot, p), v) in given.iter_mut().zip(params).zip(args) {
        let same_type = match (w, v) {
            (Width::Int, Value::Int(_)) => true,
            (Width::Num(k), Value::Num(j, _)) => k == *j,
            _ => false,
        };
        *slot = as_int(v).filter(|_| same_type || *p == IntArg::Count).ok_or_else(|| {
            let want = if *p == IntArg::T { w.name() } else { "an integer" };
            rt(Code::E0546, format!("`{name}` on {} expects {want}, got {}", w.name(), type_name(v)))
        })?;
    }
    let [a, b] = given;
    let bits = w.bits();
    // Os bits de `x`, sem o sinal estendido.
    let raw = x as u64 & (u64::MAX >> (64 - bits));
    let count = |n: u32| Ok(Value::Int(n.into()));
    Ok(match name {
        // Em complemento para dois, os bytes de baixo de um `i128` são os do tipo mais estreito.
        "to_be" => crate::bytes::value(x.to_le_bytes()[..w.bytes()].iter().rev().copied().collect()),
        "to_le" => crate::bytes::value(x.to_le_bytes()[..w.bytes()].to_vec()),
        "wrapping_add" => w.wrap(x.wrapping_add(a)),
        "wrapping_sub" => w.wrap(x.wrapping_sub(a)),
        "wrapping_mul" => w.wrap(x.wrapping_mul(a)),
        "add_mod" => w.wrap((x + a).rem_euclid(modulus(name, b)?)),
        "sub_mod" => w.wrap((x - a).rem_euclid(modulus(name, b)?)),
        "mul_mod" => w.wrap(mul_mod(x, a, modulus(name, b)?)),
        "pow_mod" => {
            let m = modulus(name, b)?;
            if a < 0 {
                return Err(rt(Code::E0534, format!("pow_mod: the exponent must be >= 0, got {a}")));
            }
            let (mut base, mut e, mut r) = (x.rem_euclid(m), a, 1 % m);
            while e > 0 {
                if e & 1 == 1 {
                    r = mul_mod(r, base, m);
                }
                base = mul_mod(base, base, m);
                e >>= 1;
            }
            w.wrap(r)
        }
        "rotate_left" | "rotate_right" => {
            let n = a.rem_euclid(bits.into()) as u32;
            let left = if name == "rotate_left" { n } else { (bits - n) % bits };
            let wide = u128::from(raw) << left;
            w.wrap((wide | wide >> bits) as i128)
        }
        "count_ones" => return count(raw.count_ones()),
        "leading_zeros" => return count(raw.leading_zeros() - (64 - bits)),
        "trailing_zeros" => return count(raw.trailing_zeros().min(bits)),
        _ => return Err(rt(Code::E0543, format!("cannot call method `{name}` on {}", w.name()))),
    })
}

/// O módulo de uma conta `*_mod`, que tem de ser positivo.
fn modulus(name: &str, m: i128) -> EvalResult<i128> {
    match m {
        0 => Err(rt(Code::E0501, format!("{name}: modulo by zero"))),
        m if m < 0 => Err(rt(Code::E0534, format!("{name}: the modulus must be > 0, got {m}"))),
        m => Ok(m),
    }
}

/// `x * y` módulo `m`, em `0..m`. Com `m` até 64 bits, o produto dos restos cabe sempre num `u128` (e não num
/// `i128`).
fn mul_mod(x: i128, y: i128, m: i128) -> i128 {
    let of = |n: i128| n.rem_euclid(m).unsigned_abs();
    (of(x) * of(y) % m.unsigned_abs()) as i128
}

// ── Os tipos como funções: `u8(x)`, `u8.try_from(x)`, `u8.wrapping(x)` ──

/// A chave da função que um módulo é, quando se chama. Não é um nome que se possa escrever.
pub(crate) const CALL: &str = "()";

/// Para onde se converte.
#[derive(Clone, Copy, PartialEq)]
enum To {
    Int,
    Float,
    Num(NumKind),
}

impl To {
    fn name(self) -> &'static str {
        match self {
            To::Int => "int",
            To::Float => "float",
            To::Num(k) => k.name(),
        }
    }

    fn width(self) -> Option<Width> {
        match self {
            To::Int => Some(Width::Int),
            To::Num(k) if k.is_int() => Some(Width::Num(k)),
            _ => None,
        }
    }

    fn only<'a>(self, args: &'a [Value], how: &str) -> Result<&'a Value, String> {
        match args {
            [v] if !matches!(v, Value::KwArgs(_)) => Ok(v),
            _ => Err(err(Code::E0533, format!("{}{how} expects 1 argument, got {}", self.name(), args.len()))),
        }
    }

    /// Um inteiro, de um número inteiro. Só o `u32` aceita um carácter, e dá o código dele: `u8("5")` parece
    /// ler o número 5.
    fn whole(self, v: &Value) -> Result<i128, String> {
        let wrong = |hint: &str| {
            err(Code::E0531, format!("{} expects a number, got {} {}{hint}", self.name(), type_name(v), display(v)))
        };
        match v {
            Value::Decimal(_) => Err(wrong(": use `x.to_int()?`")),
            Value::Str(s) => {
                let mut cs = s.chars();
                match (self, cs.next(), cs.next()) {
                    (To::Num(NumKind::U32), Some(c), None) => Ok(u32::from(c).into()),
                    (_, Some(_), None) => Err(wrong(" (the code of a character is `u32(c)`)")),
                    _ => Err(wrong("")),
                }
            }
            v => as_int(v).map_or_else(
                || {
                    let x = as_f64(v).ok_or_else(|| wrong(""))?;
                    // Acima disto nenhum inteiro da linguagem serve, e o `as` saturava.
                    if x.fract() == 0.0 && x.abs() < 1e30 {
                        Ok(x as i128)
                    } else {
                        Err(err(Code::E0521, format!("{} is not an integer: round it first (`math.floor`, `math.round`)", display(v))))
                    }
                },
                Ok,
            ),
        }
    }

    fn convert(self, args: &[Value]) -> Result<Value, String> {
        let v = self.only(args, "")?;
        if let Some(w) = self.width() {
            let n = self.whole(v)?;
            return w.make(n).ok_or_else(|| {
                err(
                    Code::E0521,
                    match w {
                        Width::Num(k) => k.does_not_fit(n),
                        Width::Int => format!("{n} does not fit in int ({} to {})", i64::MIN, i64::MAX),
                    },
                )
            });
        }
        let x = as_f64(v).ok_or_else(|| {
            let hint = if matches!(v, Value::Decimal(_)) { ": use `x.to_float()`" } else { "" };
            err(Code::E0531, format!("{} expects a number, got {}{hint}", self.name(), type_name(v)))
        })?;
        if self == To::Float {
            return Ok(Value::Float(x));
        }
        // Arredonda, mas não passa em silêncio de um número para infinito.
        let y = match as_int(v) {
            Some(n) => n as f32,
            None => x as f32,
        };
        if x.is_finite() && !y.is_finite() {
            return Err(err(Code::E0521, format!("{} does not fit in f32", display(v))));
        }
        Ok(f32(y))
    }

    fn try_from(self, args: &[Value]) -> Result<Value, String> {
        self.only(args, ".try_from")?;
        Ok(match self.convert(args) {
            Ok(v) => Value::Result(true, Rc::new(v)),
            Err(m) => Value::Result(false, Rc::new(Value::Str(Rc::new(m)))),
        })
    }

    fn wrapping(self, args: &[Value]) -> Result<Value, String> {
        let v = self.only(args, ".wrapping")?;
        let n = self.whole(v)?;
        self.width().map(|w| w.wrap(n)).ok_or_else(|| err(Code::E0531, format!("{} does not wrap", self.name())))
    }

    /// `u16.from_be(b, at: 2)`: o inteiro que começa no byte `at`. Fora dos limites é o E0502 de `b[i]`.
    fn read_int(self, args: &[Value], big: bool) -> Result<Value, String> {
        let name = format!("{}.{}", self.name(), if big { "from_be" } else { "from_le" });
        let count = |n: usize| err(Code::E0581, format!("`{name}` expects 1 to 2 argument(s), got {n}"));
        let (b, at) = match args {
            [b, Value::KwArgs(kw)] => match kw.as_slice() {
                [(k, at)] if k == "at" => (b, Some(at)),
                [(k, _)] => return Err(err(Code::E0581, format!("`{name}` has no parameter `{k}` (parameters: b, at)"))),
                kw => return Err(count(1 + kw.len())),
            },
            [b] => (b, None),
            [b, at] => (b, Some(at)),
            _ => return Err(count(args.len())),
        };
        let Value::Bytes(b) = b else {
            return Err(err(Code::E0531, format!("{name} expects bytes, got {} (`bytes.from(x)` converts)", type_name(b))));
        };
        let at = match at {
            None => 0,
            Some(v) => as_int(v).ok_or_else(|| err(Code::E0531, format!("{name}: `at` expects an int, got {}", type_name(v))))?,
        };
        let w = self.width().ok_or_else(|| err(Code::E0531, format!("{} is not an integer type", self.name())))?;
        let size = w.bytes();
        let part = usize::try_from(at).ok().and_then(|a| b.get(a..a.checked_add(size)?)).ok_or_else(|| {
            err(Code::E0502, format!("{name} reads {size} byte(s) at index {at}, but the bytes have {} elements", b.len()))
        })?;
        let push = |n: i128, x: &u8| n << 8 | i128::from(*x);
        Ok(w.wrap(if big { part.iter().fold(0, push) } else { part.iter().rev().fold(0, push) }))
    }
}

type Native = fn(&[Value]) -> Result<Value, String>;

/// As funções de um tipo. São ponteiros, e não closures, para poderem ir para outra thread.
macro_rules! natives {
    ($to:expr) => {{
        let f: [Native; 5] = [
            |a| $to.convert(a),
            |a| $to.try_from(a),
            |a| $to.wrapping(a),
            |a| $to.read_int(a, true),
            |a| $to.read_int(a, false),
        ];
        ($to, f)
    }};
}

thread_local! {
    /// Os mesmos valores em todas as procuras: fazê-los de novo era um mapa por conversão.
    static TYPES: HashMap<&'static str, Value> = [
        natives!(To::Int),
        natives!(To::Float),
        natives!(To::Num(NumKind::I8)),
        natives!(To::Num(NumKind::I16)),
        natives!(To::Num(NumKind::I32)),
        natives!(To::Num(NumKind::U8)),
        natives!(To::Num(NumKind::U16)),
        natives!(To::Num(NumKind::U32)),
        natives!(To::Num(NumKind::U64)),
        natives!(To::Num(NumKind::F32)),
    ]
    .into_iter()
    .map(|(to, [convert, try_from, wrapping, from_be, from_le])| {
        let mut items = HashMap::from([
            (CALL.to_string(), Value::NativeFn(convert)),
            ("try_from".to_string(), Value::NativeFn(try_from)),
        ]);
        if to.width().is_some() {
            for (name, f) in [("wrapping", wrapping), ("from_be", from_be), ("from_le", from_le)] {
                items.insert(name.to_string(), Value::NativeFn(f));
            }
        }
        (to.name(), Value::Module { name: Rc::new(to.name().to_string()), items: Rc::new(items) })
    })
    .collect();
}

/// O tipo `name`, como valor.
pub(crate) fn conversion(name: &str) -> Option<Value> {
    if !num::is_conversion(name) {
        return None;
    }
    TYPES.with(|t| t.get(num::canonical(name)).cloned())
}

/// A função que `v` é, se for um tipo numérico.
pub(crate) fn callable(v: &Value) -> Option<&Value> {
    match v {
        Value::Module { items, .. } => items.get(CALL),
        _ => None,
    }
}

/// O tipo de `v(x)`, se `v` for um tipo numérico.
pub(crate) fn converts_to(v: &Value) -> Option<Check> {
    callable(v)?;
    let Value::Module { name, .. } = v else { return None };
    Some(match NumKind::from_name(name) {
        Some(k) => Check::Num(k),
        None if name.as_str() == "int" => Check::Int,
        None => Check::Float,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Os bytes são os que o Rust dá, em cada largura e nas duas ordens, e voltam ao mesmo valor.
    #[test]
    fn inteiros_em_bytes_como_no_rust() {
        macro_rules! check {
            ($t:ty, $to:expr, $value:expr) => {
                for n in [<$t>::MIN, <$t>::MIN + 1, 0, 1, 0x5A, <$t>::MAX / 3, <$t>::MAX - 1, <$t>::MAX] {
                    let v: Value = $value(n);
                    for (name, want, big) in [("to_be", n.to_be_bytes(), true), ("to_le", n.to_le_bytes(), false)] {
                        let b = method(&v, name, &[]).unwrap().unwrap();
                        assert_eq!(b, crate::bytes::value(want.to_vec()), "{n}.{name}");
                        assert_eq!($to.read_int(&[b], big).unwrap(), v, "{n}.{name}");
                    }
                }
            };
        }
        let num = |k: NumKind| move |n: i128| int(k, n).unwrap();
        check!(i8, To::Num(NumKind::I8), |n: i8| num(NumKind::I8)(n.into()));
        check!(i16, To::Num(NumKind::I16), |n: i16| num(NumKind::I16)(n.into()));
        check!(i32, To::Num(NumKind::I32), |n: i32| num(NumKind::I32)(n.into()));
        check!(u8, To::Num(NumKind::U8), |n: u8| num(NumKind::U8)(n.into()));
        check!(u16, To::Num(NumKind::U16), |n: u16| num(NumKind::U16)(n.into()));
        check!(u32, To::Num(NumKind::U32), |n: u32| num(NumKind::U32)(n.into()));
        check!(u64, To::Num(NumKind::U64), |n: u64| num(NumKind::U64)(n.into()));
        check!(i64, To::Int, Value::Int);
    }

    /// 10 000 casos por tipo, com seed: a conta certa em 128 bits, e os métodos de bits do Rust.
    #[test]
    fn aritmetica_modular_e_bits_como_no_rust() {
        // SplitMix64
        let mut seed = 0x0062_0003_u64;
        let mut next = || {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let z = (seed ^ (seed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        macro_rules! check {
            ($t:ty, $value:expr) => {{
                // Um em cada quatro valores é um extremo, onde as contas transbordam.
                let mut pick = || match next() % 16 {
                    0 => <$t>::MAX,
                    1 => <$t>::MIN,
                    2 => <$t>::MAX - 1,
                    3 => 0,
                    _ => next() as $t,
                };
                for _ in 0..10_000 {
                    let (x, y, n) = (pick(), pick(), pick());
                    let m = match pick().checked_abs_or_self() {
                        0 => 1,
                        m => m,
                    };
                    let run = |name: &str, args: &[Value]| method(&$value(x), name, args).unwrap().unwrap();
                    // O resto de cada operando em `0..m`, antes de qualquer conta: nada disto passa de 128 bits.
                    let of = |v: $t| (v as i128).rem_euclid(m as i128) as u128;
                    let (a, b, wide) = (of(x), of(y), m as u128);
                    let args = [$value(y), $value(m)];
                    assert_eq!(run("add_mod", &args), $value(((a + b) % wide) as $t), "{x} + {y} mod {m}");
                    assert_eq!(run("sub_mod", &args), $value(((a + wide - b) % wide) as $t), "{x} - {y} mod {m}");
                    assert_eq!(run("mul_mod", &args), $value((a * b % wide) as $t), "{x} * {y} mod {m}");
                    let e = (n as u64 % 40) as u32;
                    let pow = (0..e).fold(1 % wide, |r, _| r * a % wide);
                    assert_eq!(run("pow_mod", &[Value::Int(e.into()), $value(m)]), $value(pow as $t), "{x} ^ {e} mod {m}");

                    let by = [Value::Int((n as i64).into())];
                    let turn = (n as i64).rem_euclid(<$t>::BITS.into()) as u32;
                    assert_eq!(run("rotate_left", &by), $value(x.rotate_left(turn)), "{x} rotate_left {n}");
                    assert_eq!(run("rotate_right", &by), $value(x.rotate_right(turn)), "{x} rotate_right {n}");
                    assert_eq!(run("count_ones", &[]), Value::Int(x.count_ones().into()), "{x}");
                    assert_eq!(run("leading_zeros", &[]), Value::Int(x.leading_zeros().into()), "{x}");
                    assert_eq!(run("trailing_zeros", &[]), Value::Int(x.trailing_zeros().into()), "{x}");
                }
            }};
        }
        /// Um módulo positivo a partir de qualquer valor.
        trait Modulus {
            fn checked_abs_or_self(self) -> Self;
        }
        macro_rules! modulus {
            ($($t:ty)*) => { $(impl Modulus for $t {
                fn checked_abs_or_self(self) -> Self {
                    #[allow(unused_comparisons)]
                    if self < 0 { !self } else { self }
                }
            })* };
        }
        modulus!(i8 i16 i32 i64 u8 u16 u32 u64);
        let num = |k: NumKind| move |n: i128| int(k, n).unwrap();
        check!(i8, |n: i8| num(NumKind::I8)(n.into()));
        check!(i16, |n: i16| num(NumKind::I16)(n.into()));
        check!(i32, |n: i32| num(NumKind::I32)(n.into()));
        check!(u8, |n: u8| num(NumKind::U8)(n.into()));
        check!(u16, |n: u16| num(NumKind::U16)(n.into()));
        check!(u32, |n: u32| num(NumKind::U32)(n.into()));
        check!(u64, |n: u64| num(NumKind::U64)(n.into()));
        check!(i64, Value::Int);
    }

    /// Expoentes grandes: o pequeno teorema de Fermat, com primos perto do limite de cada tipo.
    #[test]
    fn pow_mod_com_expoentes_grandes() {
        for (k, p) in [(NumKind::U8, 251), (NumKind::U32, 4_294_967_291), (NumKind::U64, 18_446_744_073_709_551_557)] {
            let v = |n: i128| int(k, n).unwrap();
            for x in [2, 3, 200, p - 1] {
                let pow = |e: i128| method(&v(x), "pow_mod", &[v(e), v(p)]).unwrap().unwrap();
                assert_eq!(pow(p - 1), v(1), "{x} ^ (p - 1) mod {p}");
                assert_eq!(pow(p), v(x), "{x} ^ p mod {p}");
            }
        }
    }

    /// O que o `check` não vê, porque o tipo é `dyn`.
    #[test]
    fn ler_bytes_com_argumentos_errados() {
        let b = || crate::bytes::value(vec![1, 2, 3]);
        let named = |k: &str, v| Value::KwArgs(Rc::new(vec![(k.to_string(), v)]));
        let u16s = To::Num(NumKind::U16);
        assert_eq!(u16s.read_int(&[b(), named("at", Value::Int(1))], true).unwrap(), int(NumKind::U16, 0x0203).unwrap());
        for (args, code) in [
            (vec![b(), Value::Int(2)], "E0502"),
            (vec![b(), Value::Int(-1)], "E0502"),
            (vec![b(), Value::Int(i64::MAX)], "E0502"),
            (vec![b(), Value::Num(NumKind::U64, u64::MAX)], "E0502"),
            (vec![b(), Value::Float(0.0)], "E0531"),
            (vec![Value::Int(1)], "E0531"),
            (vec![b(), named("start", Value::Int(0))], "E0581"),
            (vec![], "E0581"),
            (vec![b(), Value::Int(0), Value::Int(0)], "E0581"),
        ] {
            let e = u16s.read_int(&args, true).unwrap_err();
            assert!(e.starts_with(code), "{code}: {e}");
        }
        assert!(method(&Value::Int(1), "to_be", &[Value::Int(1)]).unwrap().is_err());
        assert!(method(&Value::Float(1.0), "to_be", &[]).is_none());
    }
}
