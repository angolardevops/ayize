//! `t[i]`, `t[a..b]` e `t[i, a..b, ..]` sobre um `Tensor` ou um `Var` (AEP-0047 §1).
//!
//! PORQUÊ aqui e não no `index_value`: as três formas da sintaxe (um índice, uma fatia, vários
//! componentes) chegam a uma só regra, que confere os limites eixo a eixo
//! (`linalg::resolve_subs`) e copia os elementos (`linalg::pick`). Num `Var`, a cópia é a operação
//! diferenciável `autograd::pick`.

use crate::codes::Code;
use crate::eval::{native_err, rt, EvalResult};
use crate::value::{type_name, Value};
use ayize_stdlib::autograd::{self as ag, Var};
use ayize_stdlib::linalg::{self, Sub, Tensor};
use std::rc::Rc;

/// Se `v` é um `Tensor` ou um `Var`, os únicos que aceitam índices de tensor.
pub(crate) fn is_indexable_tensor(v: &Value) -> bool {
    matches!(v, Value::Object { type_name, .. } if matches!(type_name.as_str(), "Tensor" | "Var"))
}

/// `base[subs]`. Num `Tensor`, com todos os eixos indexados o resultado é um `float`; num `Var`,
/// um `Var` de forma `[1]` (o escalar do autograd).
pub(crate) fn subscript(base: &Value, subs: &[Sub]) -> EvalResult<Value> {
    let Value::Object { type_name: ty, data } = base else {
        return Err(not_a_tensor(base, subs.len()));
    };
    if let Some(t) = data.downcast_ref::<Tensor>() {
        let picks = linalg::resolve_subs(&t.shape, subs).map_err(native_err)?;
        let out = linalg::pick(t, &picks);
        return Ok(if out.shape.is_empty() {
            Value::Float(out.data.first().copied().unwrap_or(f64::NAN))
        } else {
            object(ty, out)
        });
    }
    if let Some(v) = data.downcast_ref::<Var>() {
        let picks = linalg::resolve_subs(&v.shape(), subs).map_err(native_err)?;
        return Ok(object(ty, ag::pick(v, &picks)));
    }
    Err(not_a_tensor(base, subs.len()))
}

fn object<T: std::any::Any>(ty: &Rc<String>, value: T) -> Value {
    Value::Object { type_name: ty.clone(), data: Rc::new(value) }
}

/// `xs[i, j]` sobre o que não é um tensor.
pub(crate) fn not_a_tensor(base: &Value, n: usize) -> crate::eval::Control {
    rt(
        Code::E0503,
        format!(
            "a {} takes one index, not {n}: `t[i, j]` is for a Tensor or a Var; for a list of lists, write `xs[i][j]`",
            type_name(base)
        ),
    )
}

/// O inteiro de um componente: um `int` (os `u8`, `i32`, … convertem-se com `int(x)`).
pub(crate) fn sub_int(v: &Value) -> EvalResult<i64> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(rt(Code::E0503, format!("the index of a tensor is int, got {}", type_name(other)))),
    }
}
