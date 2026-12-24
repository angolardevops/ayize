//! Protótipo do passo 3 do LE-016: a mesma linguagem reduzida em dois motores, para escolher um.
//!
//! **Não é o avaliador da Ayize.** Existe para medir `fib`, `loop`, `floats` e `matmul`, atrás da feature
//! `proto`. O que não suporta é um erro ao compilar, nunca um resultado diferente.
//!
//! Os dois partilham a resolução de nomes ([`resolve`]) e o `Value`, e pagam as mesmas obrigações do
//! avaliador real: ceder a vez, limite de memória, depurador e perfil em cada volta e em cada chamada
//! ([`tick`]); limite de profundidade; posição para o traceback; anotações verificadas. Assim a diferença
//! entre eles é só a forma de executar.

pub mod bytecode;
pub mod closures;
pub mod resolve;

use crate::codes::Code;
use crate::eval::{rt, Control, EvalResult};
use crate::value::{type_name, Value};
pub(crate) use crate::vm::ops::*;
use ayize_parser::ast::BinOp;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Closures,
    Bytecode,
}

/// Corre `src` no motor escolhido, dentro do escalonador real.
pub fn run(src: &str, engine: Engine) -> Result<(), String> {
    let program = std::sync::Arc::new(crate::parse_src(src)?);
    crate::conc::run_with_exec(program.clone(), move || {
        let p = resolve::program(&program)?;
        match engine {
            Engine::Closures => closures::run(&p),
            Engine::Bytecode => bytecode::run(&p),
        }
        .map_err(|c| c.into_message())
    })
}

/// O que o avaliador faz em cada volta de um ciclo e em cada chamada.
#[inline]
pub(crate) fn tick() -> EvalResult<()> {
    crate::conc::maybe_yield().map_err(crate::eval::native_err)?;
    crate::mem::check().map_err(|m| rt(Code::E0585, m))?;
    if crate::debug::enabled() {
        return Err(rt(Code::E0510, "prototype: no debugger"));
    }
    Ok(())
}

pub(crate) const MAX_DEPTH: usize = 10_000;

#[cold]
#[inline(never)]
pub(crate) fn too_deep() -> Control {
    rt(Code::E0522, format!("recursion limit exceeded ({MAX_DEPTH}); possible infinite recursion"))
}

#[cold]
#[inline(never)]
pub(crate) fn not_bool(v: &Value) -> Control {
    rt(Code::E0505, format!("condition must be a boolean, but it is {}", type_name(v)))
}

/// Chama `$m!(Tipo)` com o tipo do operador, ou dá `$else`.
macro_rules! with_op {
    ($op:expr, $m:ident, $else:expr) => {
        match $op {
            BinOp::Add => $m!(OpAdd),
            BinOp::Sub => $m!(OpSub),
            BinOp::Mul => $m!(OpMul),
            BinOp::Div => $m!(OpDiv),
            BinOp::Mod => $m!(OpMod),
            BinOp::Eq => $m!(OpEq),
            BinOp::Ne => $m!(OpNe),
            BinOp::Lt => $m!(OpLt),
            BinOp::Gt => $m!(OpGt),
            BinOp::Le => $m!(OpLe),
            BinOp::Ge => $m!(OpGe),
            _ => $else,
        }
    };
}
pub(crate) use with_op;

/// `base[index]`, com o caminho rápido para listas.
#[inline(always)]
pub(crate) fn index(b: &Value, i: &Value) -> EvalResult<Value> {
    if let (Value::List(xs), Value::Int(n)) = (b, i) {
        if let Some(v) = usize::try_from(*n).ok().and_then(|n| xs.borrow().get(n).map(copy)) {
            return Ok(v);
        }
    }
    bad_index(b, i)
}

#[inline(always)]
pub(crate) fn set_index(b: &Value, i: &Value, v: Value) -> EvalResult<()> {
    if let (Value::List(xs), Value::Int(n)) = (b, i) {
        let mut xs = xs.borrow_mut();
        if let Some(slot) = usize::try_from(*n).ok().and_then(|n| xs.get_mut(n)) {
            *slot = v;
            return Ok(());
        }
    }
    bad_index(b, i).map(|_| ())
}

#[cold]
#[inline(never)]
fn bad_index(b: &Value, i: &Value) -> EvalResult<Value> {
    Err(rt(Code::E0502, format!("prototype: cannot index {} with {}", type_name(b), type_name(i))))
}

/// Os itens de um `for x in lista` (o avaliador também tira uma cópia).
pub(crate) fn items(v: Value) -> EvalResult<Vec<Value>> {
    match v {
        Value::List(xs) => Ok(xs.borrow().clone()),
        v => Err(rt(Code::E0504, format!("prototype: cannot iterate over {}", type_name(&v)))),
    }
}
