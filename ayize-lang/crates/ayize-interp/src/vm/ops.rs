//! Os operadores aritméticos e de comparação: o caminho rápido de cada um, sobre dois `int` ou dois `float`.

use crate::eval::EvalResult;
use crate::num;
use crate::value::Value;
use ayize_parser::ast::BinOp;

/// Copiar um número não passa pelo `clone` geral, que tem de olhar para cada variante com `Rc`.
#[inline(always)]
pub(crate) fn copy(v: &Value) -> Value {
    match v {
        Value::Int(n) => Value::Int(*n),
        Value::Float(f) => Value::Float(*f),
        v => v.clone(),
    }
}

/// Um operador conhecido ao compilar: cada um é um tipo, e o motor gera código próprio para ele.
pub(crate) trait Op: Copy + 'static {
    const OP: BinOp;
    fn int(a: i64, b: i64) -> Option<Value>;
    fn float(a: f64, b: f64) -> Option<Value>;
    /// O caminho rápido. `None` = outros tipos, overflow ou divisão por zero: é com o [`slow`].
    #[inline(always)]
    fn fast(a: &Value, b: &Value) -> Option<Value> {
        match (a, b) {
            (Value::Int(a), Value::Int(b)) => Self::int(*a, *b),
            (Value::Float(a), Value::Float(b)) => Self::float(*a, *b),
            _ => None,
        }
    }
}

#[inline(never)]
pub(super) fn slow(c: &super::Code, pc: usize, op: &BinOp, a: &Value, b: &Value) -> EvalResult<Value> {
    if let (Value::Num(..), Value::Num(..)) = (a, b) {
        return num::binop(op, a, b);
    }
    if matches!(a, Value::Num(..)) || matches!(b, Value::Num(..)) {
        let sides = c.literals(pc);
        let like = if sides & 1 != 0 { num::operand(op, a, b, true) } else { None };
        if let Some(a) = like {
            return crate::eval::apply_binop(op, a?, b.clone());
        }
        let like = if sides & 2 != 0 { num::operand(op, b, a, false) } else { None };
        if let Some(b) = like {
            return crate::eval::apply_binop(op, a.clone(), b?);
        }
    }
    if matches!(a, Value::Decimal(_)) || matches!(b, Value::Decimal(_)) {
        match c.literals(pc) {
            1 => {
                if let Some(a) = c.exact(pc, 0) {
                    return crate::eval::apply_binop(op, a?, b.clone());
                }
            }
            2 => {
                if let Some(b) = c.exact(pc, 0) {
                    return crate::eval::apply_binop(op, a.clone(), b?);
                }
            }
            _ => {}
        }
    }
    crate::eval::apply_binop(op, a.clone(), b.clone())
}

macro_rules! arith {
    ($($t:ident $op:ident $int:ident $float:expr;)*) => {$(
        #[derive(Clone, Copy)]
        pub(crate) struct $t;
        impl Op for $t {
            const OP: BinOp = BinOp::$op;
            #[inline(always)]
            fn int(a: i64, b: i64) -> Option<Value> { a.$int(b).map(Value::Int) }
            #[inline(always)]
            fn float(a: f64, b: f64) -> Option<Value> { let f: Option<fn(f64, f64) -> f64> = $float; f.map(|f| Value::Float(f(a, b))) }
        }
    )*};
}
arith! {
    OpAdd Add checked_add Some(|a, b| a + b);
    OpSub Sub checked_sub Some(|a, b| a - b);
    OpMul Mul checked_mul Some(|a, b| a * b);
    OpDiv Div checked_div Some(|a, b| a / b);
    OpMod Mod checked_rem None;
}
macro_rules! cmp {
    ($($t:ident $op:ident $e:expr, $f:expr;)*) => {$(
        #[derive(Clone, Copy)]
        pub(crate) struct $t;
        impl Op for $t {
            const OP: BinOp = BinOp::$op;
            #[inline(always)]
            fn int(a: i64, b: i64) -> Option<Value> { let f: fn(&i64, &i64) -> bool = $e; Some(Value::Bool(f(&a, &b))) }
            #[inline(always)]
            fn float(a: f64, b: f64) -> Option<Value> { let f: fn(&f64, &f64) -> bool = $f; Some(Value::Bool(f(&a, &b))) }
        }
    )*};
}
cmp! {
    OpEq Eq |a, b| a == b, |a, b| a == b;
    OpNe Ne |a, b| a != b, |a, b| a != b;
    OpLt Lt |a, b| a < b, |a, b| a < b;
    OpGt Gt |a, b| a > b, |a, b| a > b;
    OpLe Le |a, b| a <= b, |a, b| a <= b;
    OpGe Ge |a, b| a >= b, |a, b| a >= b;
}
