//! O `decimal` em runtime (AEP-0074): as contas, os métodos e o valor exacto dos literais.
//!
//! PORQUÊ calcular o literal ao compilar: `x * 0.1` numa closure só descobre a correr que `x` é um `decimal`, e
//! nessa altura o literal já é um `float`, que não é `0.1`. Por isso o compilador guarda, ao lado da instrução, o
//! que o literal vale em base 10 ([`exact`]).

use crate::codes::{err, Code};
use crate::eval::{op_sym, rt, EvalResult};
use crate::num;
use crate::typing::Check;
use crate::value::{type_name, Value};
use ayize_decimal::{Decimal, Inexact, Mode, ParseError, PowError, MAX_SCALE};
use ayize_parser::ast::{BinOp, Expr, UnOp};
use std::cmp::Ordering;
use std::rc::Rc;

/// O código e a mensagem de um erro, antes de haver um lugar no programa.
pub(crate) type Exact = Result<Decimal, (Code, String)>;

pub(crate) fn value(d: Decimal) -> Value {
    Value::Decimal(Rc::new(d))
}

/// Se `want` pede um `decimal`.
pub(crate) fn wanted(want: &Check) -> bool {
    match want {
        Check::Decimal => true,
        Check::Optional(c) => wanted(c),
        _ => false,
    }
}

/// `v` como `decimal`, se a conversão for sempre exacta: um `decimal`, ou um inteiro de qualquer tipo.
fn whole(v: &Value) -> Option<Decimal> {
    match v {
        Value::Decimal(d) => Some(**d),
        v => Decimal::from_int(num::as_int(v)?).ok(),
    }
}

/// Se o método `name` de um `decimal` dá outro.
pub(crate) fn returns_decimal(name: &str) -> bool {
    matches!(name, "round" | "mul" | "div" | "pow" | "abs" | "trunc")
}

/// Um literal inteiro, onde se quer um `decimal`.
pub(crate) fn from_literal(v: &Value) -> Option<Value> {
    if matches!(v, Value::Decimal(_)) { None } else { whole(v).map(value) }
}

fn too_long(what: std::fmt::Arguments<'_>) -> (Code, String) {
    (
        Code::E0640,
        format!("{what} does not fit in a decimal without rounding (up to 28 digits; use `.mul`, `.div` or `.round` with `dp:` to choose where to round)"),
    )
}

/// O que um literal, ou uma conta só com literais, vale em base 10. `None` se não é uma conta de `decimal`.
pub(crate) fn exact(e: &Expr) -> Option<Exact> {
    match e {
        Expr::Int(n) => Decimal::from_int((*n).into()).ok().map(Ok),
        Expr::Float(x) => {
            Some(Decimal::parse_literal(&x.text).map_err(|_| (Code::E0640, ayize_decimal::literal_too_long(&x.text))))
        }
        Expr::Unary { op: UnOp::Neg, expr } => Some(exact(expr)?.map(Decimal::neg)),
        Expr::Binary { op, left, right } if arithmetic(op) => Some(match (exact(left)?, exact(right)?) {
            (Ok(a), Ok(b)) => compute(op, a, b),
            (Err(e), _) | (_, Err(e)) => Err(e),
        }),
        _ => None,
    }
}

fn arithmetic(op: &BinOp) -> bool {
    matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod)
}

fn compute(op: &BinOp, a: Decimal, b: Decimal) -> Exact {
    let sym = op_sym(op);
    let zero = b.is_zero() && matches!(op, BinOp::Div | BinOp::Mod);
    if zero {
        let what = if *op == BinOp::Div { "division" } else { "modulo" };
        return Err((Code::E0501, format!("{what} by zero: {a} {sym} {b}")));
    }
    let r = match op {
        BinOp::Add => a.add(b),
        BinOp::Sub => a.sub(b),
        BinOp::Mul => a.mul(b),
        BinOp::Div => a.div(b),
        _ => a.rem(b),
    };
    r.map_err(|Inexact| too_long(format_args!("{a} {sym} {b}")))
}

/// A ordem entre um `decimal` e um `decimal` ou inteiro.
pub(crate) fn cmp(a: &Value, b: &Value) -> Option<Ordering> {
    Some(whole(a)?.cmp(&whole(b)?))
}

/// Uma operação em que um dos lados é um `decimal`, e o outro um número.
pub(crate) fn binop(op: &BinOp, a: &Value, b: &Value) -> EvalResult<Value> {
    let (Some(x), Some(y)) = (whole(a), whole(b)) else {
        return Err(rt(
            Code::E0510,
            format!(
                "invalid operation `{}` between {} and {}: the result would not be exact (write the number as a literal, or convert it: `x.to_decimal(dp: 2)`)",
                op_sym(op),
                type_name(a),
                type_name(b)
            ),
        ));
    };
    let o = x.cmp(&y);
    Ok(Value::Bool(match op {
        BinOp::Eq => o == Ordering::Equal,
        BinOp::Ne => o != Ordering::Equal,
        BinOp::Lt => o == Ordering::Less,
        BinOp::Gt => o == Ordering::Greater,
        BinOp::Le => o != Ordering::Greater,
        BinOp::Ge => o != Ordering::Less,
        op if arithmetic(op) => return compute(op, x, y).map(value).map_err(|(c, m)| rt(c, m)),
        BinOp::Pow => {
            return Err(rt(Code::E0510, "invalid operation `**` on a decimal: use `x.pow(n, dp: 10)`, which says where to round"))
        }
        _ => return Err(rt(Code::E0510, format!("invalid operation `{}` on a decimal", op_sym(op)))),
    }))
}

/// Procurar um `float` entre `decimal`, ou o contrário, nunca acharia nada: é um erro, como o `==` entre os dois.
pub(crate) fn comparable<'a>(name: &str, needle: &Value, mut items: impl Iterator<Item = &'a Value>) -> EvalResult<()> {
    let float = |v: &Value| num::as_int(v).is_none() && num::as_f64(v).is_some();
    let clash = match needle {
        Value::Decimal(_) => items.any(float),
        v if float(v) => items.any(|v| matches!(v, Value::Decimal(_))),
        _ => false,
    };
    if !clash {
        return Ok(());
    }
    let (what, among) = if float(needle) { ("float", "decimal") } else { ("decimal", "float") };
    Err(rt(Code::E0510, format!("`{name}` looks for a {what} among {among} values: they are never equal (convert one side: `x.to_decimal(dp: 2)`)")))
}

/// `sum`, `min`, `max` e `mean` de uma lista em que há `decimal`.
pub(crate) fn aggregate(xs: &[Value], op: &str) -> EvalResult<Value> {
    if let Some(v) = xs.iter().find(|v| whole(v).is_none()) {
        return Err(rt(Code::E0546, format!("`{op}` needs numbers of one type: found {} in a list of decimal", type_name(v))));
    }
    let mut ds = xs.iter().filter_map(whole);
    let coded = |(c, m): (Code, String)| rt(c, m);
    Ok(match op {
        "min" => ds.min().map_or(Value::Nil, value),
        "max" => ds.max().map_or(Value::Nil, value),
        _ => {
            let sum = ds.try_fold(Decimal::ZERO, |a, b| compute(&BinOp::Add, a, b)).map_err(coded)?;
            if op == "sum" {
                return Ok(value(sum));
            }
            let n = Decimal::from_int(xs.len() as i128).unwrap_or(Decimal::ZERO);
            value(compute(&BinOp::Div, sum, n).map_err(coded)?)
        }
    })
}

// ── Os métodos ──

fn places(v: Option<&Value>, name: &str) -> Result<u32, String> {
    match v {
        Some(Value::Int(n)) => u32::try_from(*n)
            .ok()
            .filter(|n| *n <= MAX_SCALE)
            .ok_or_else(|| err(Code::E0534, format!("`{name}`: `dp` is the number of decimal places, from 0 to {MAX_SCALE}, got {n}"))),
        Some(v) => Err(err(Code::E0531, format!("`{name}`: `dp` expects an integer, got {}", type_name(v)))),
        None => Err(err(Code::E0533, format!("`{name}` needs `dp`, the number of decimal places to round to"))),
    }
}

fn mode(v: Option<&Value>, name: &str) -> Result<Mode, String> {
    let names = || Mode::NAMES.map(|(n, _)| n).join(", ");
    match v {
        None => Ok(Mode::HalfEven),
        Some(Value::Str(s)) => Mode::from_name(s)
            .ok_or_else(|| err(Code::E0534, format!("`{name}`: unknown rounding mode \"{s}\" (use one of: {})", names()))),
        Some(v) => Err(err(Code::E0531, format!("`{name}`: `mode` expects a string, got {}", type_name(v)))),
    }
}

pub(crate) fn method(d: Decimal, name: &str, args: &[Value]) -> Result<Value, String> {
    let other = || match args.first() {
        Some(v) => whole(v).ok_or_else(|| {
            err(Code::E0531, format!("`{name}` expects a decimal or an integer, got {} (convert it: `x.to_decimal(dp: 2)`)", type_name(v)))
        }),
        None => Err(err(Code::E0533, format!("`{name}` is missing an argument"))),
    };
    let fits = |r: Result<Decimal, Inexact>| {
        r.map(value).map_err(|Inexact| {
            let (c, m) = too_long(format_args!("the result of `{name}`"));
            err(c, m)
        })
    };
    match name {
        "round" => {
            fits(d.round(places(args.first(), name)?, mode(args.get(1), name)?))
        }
        "mul" => {
            fits(d.mul_round(other()?, places(args.get(1), name)?, mode(args.get(2), name)?))
        }
        "div" => {
            let (o, dp, mode) = (other()?, places(args.get(1), name)?, mode(args.get(2), name)?);
            if o.is_zero() {
                return Err(err(Code::E0501, format!("division by zero: {d} / {o}")));
            }
            fits(d.div_round(o, dp, mode))
        }
        "pow" => {
            let n = match args.first() {
                Some(Value::Int(n)) if *n < 0 => {
                    return Err(err(Code::E0512, format!("`pow`: negative exponent ({n}): compute the positive power and divide 1 by it")))
                }
                Some(Value::Int(n)) => u32::try_from(*n).unwrap_or(u32::MAX),
                Some(v) => return Err(err(Code::E0531, format!("`pow` expects an integer exponent, got {}", type_name(v)))),
                None => return Err(err(Code::E0533, "`pow` is missing the exponent")),
            };
            match d.pow_round(n, places(args.get(1), name)?, mode(args.get(2), name)?) {
                Err(PowError::TooLong) => {
                    Err(err(Code::E0534, format!("`pow`: {d} to the power {n} has too many digits to compute exactly")))
                }
                r => fits(r.map_err(|_| Inexact)),
            }
        }
        "abs" => Ok(value(d.abs())),
        "sign" => Ok(Value::Int(d.sign())),
        "trunc" => Ok(value(d.trunc())),
        "scale" => Ok(Value::Int(d.scale().into())),
        "to_float" => Ok(Value::Float(d.to_float())),
        "to_int" => {
            Ok(match d.to_int() {
                None => fail(format!("{d} is not an integer: round it first (`x.round(dp: 0)` or `x.trunc()`)")),
                Some(n) => match i64::try_from(n) {
                    Ok(n) => Value::Result(true, Rc::new(Value::Int(n))),
                    Err(_) => fail(format!("{d} does not fit in int")),
                },
            })
        }
        _ => Err(err(Code::E0542, format!("decimal has no method `{name}`"))),
    }
}

fn fail(m: String) -> Value {
    Value::Result(false, Rc::new(Value::Str(Rc::new(m))))
}

fn done(d: Decimal) -> Value {
    Value::Result(true, Rc::new(value(d)))
}

/// `x.to_decimal(…)` num número. `None` se `recv` não é um.
pub(crate) fn convert(recv: &Value, args: &[Value]) -> Option<Result<Value, String>> {
    if let Some(n) = num::as_int(recv) {
        return Some(Decimal::from_int(n).map(value).map_err(|_| err(Code::E0640, format!("{n} does not fit in a decimal"))));
    }
    let x = num::as_f64(recv)?;
    Some(places(args.first(), "to_decimal").map(|dp| {
        Decimal::from_float(x, dp).map_or_else(|| fail(format!("{x} does not fit in a decimal with {dp} decimal places")), done)
    }))
}

/// `s.to_decimal()`.
pub(crate) fn parse(s: &str) -> Value {
    let s = s.trim();
    match Decimal::parse(s) {
        Ok(d) => done(d),
        Err(ParseError::Syntax) => fail(format!("cannot parse `{s}` as decimal")),
        Err(ParseError::Inexact) => fail(format!("`{s}` does not fit in a decimal without rounding (up to 28 digits)")),
    }
}
