//! `train`, `infer` e `embed` sobre qualquer modelo (AEP-0069).
//!
//! PORQUÊ num sítio só: um `struct` do programa, um tipo de um pacote e um builtin passam pela mesma
//! escolha ([`ayize_parser::model::choose`]) e pela mesma regra para os erros. Trocar de modelo muda o
//! construtor, não o resto do programa.

use crate::codes::Code;
use crate::eval::{call, find_method_in, native_err, native_err_or, rt, EvalResult};
use crate::typing::{describe_value, type_info};
use crate::value::{display, type_name, Value};
use ayize_parser::model::{self as table, native_arity, Verb};
use ayize_parser::train::Model;

/// O `Gpt` ainda chama `features` ao seu `embed`.
fn native_method(ty: &str, v: Verb) -> &'static str {
    match (ty, v) {
        ("Gpt", Verb::Embed) => "features",
        _ => v.method(),
    }
}

/// O método que `word` chama em `recv`. Um valor que não é um modelo, ou a que falta o método, é E0543.
fn choose(
    word: &str,
    recv: &Value,
    candidates: &[Verb],
    declared: Option<Verb>,
) -> EvalResult<Verb> {
    let found = match recv {
        Value::Struct { type_name: tn, .. } => {
            let info = type_info(tn);
            let arity = |v: Verb| info.as_ref()?.methods.get(v.method()).copied();
            table::choose(word, tn, candidates, declared, arity)
        }
        Value::Object { type_name: tn, .. } => {
            let arity = |v: Verb| native_arity(tn, native_method(tn, v), v.args());
            table::choose(word, tn, candidates, declared, arity)
        }
        other => Err(("E0543", format!("cannot `{word}` on {}", type_name(other)))),
    };
    found.map_err(|(code, msg)| native_err(format!("{code}: {msg}")))
}

/// Chama o método, e tira o valor de um `Ok`. Um `Err` pára o programa com o erro do modelo: quem o quer
/// tratar usa o `task.guard`, ou chama o método.
fn run(recv: &Value, verb: Verb, args: Vec<Value>) -> EvalResult<Value> {
    let out = match recv {
        Value::Object {
            type_name: tn,
            data,
        } => {
            let method = native_method(tn, verb);
            crate::modules::call_method(tn, method, data, &args)
                .ok_or_else(|| rt(Code::E0542, format!("`{tn}` has no method `{method}`")))?
                .map_err(native_err)?
        }
        Value::Struct { type_name: tn, .. } => {
            let f = find_method_in(tn, verb.method()).ok_or_else(|| {
                rt(
                    Code::E0542,
                    format!("`{tn}` has no method `{}`", verb.method()),
                )
            })?;
            call(f, std::iter::once(recv.clone()).chain(args).collect())?
        }
        other => {
            return Err(rt(
                Code::E0543,
                format!("{} is not a model", type_name(other)),
            ))
        }
    };
    match out {
        Value::Result(true, v) => Ok((*v).clone()),
        Value::Result(false, e) => Err(native_err_or(message(&e), Code::E0631)),
        v => Ok(v),
    }
}

/// O texto de um `Err`: o de um `Error` é a mensagem dele, não `<Error>`.
fn message(e: &Value) -> String {
    match e {
        Value::Object { data, .. } => match data.downcast_ref::<ayize_stdlib::error::Error>() {
            Some(e) => e.to_string(),
            None => display(e),
        },
        e => display(e),
    }
}

/// `train m { ... }`. `config` são as opções, com nome. As do bloco verificam-se aqui, antes de chamar o
/// modelo, e ele recebe-as num `TrainConfig`.
#[inline(never)]
pub(crate) fn train(recv: &Value, config: Value) -> EvalResult<Value> {
    if let Value::Object { type_name: tn, .. } = recv {
        // Os três builtin lêem eles próprios as opções, que incluem o `from` e o `method`.
        if Model::from_name(tn).is_some() {
            return run(recv, Verb::Train, vec![config]);
        }
    }
    choose("train", recv, table::TRAIN, None)?;
    let (data, config) = crate::train::own_model(&config, "train").map_err(native_err)?;
    let out = run(recv, Verb::Train, vec![data, config])?;
    match &out {
        Value::Struct { type_name: tn, .. } if tn.as_str() == "TrainResult" => Ok(out),
        other => Err(rt(
            Code::E0555,
            format!(
                "`{}.train` must return a TrainResult, got {}",
                model_name(recv),
                describe_value(other)
            ),
        )),
    }
}

fn model_name(recv: &Value) -> String {
    match recv {
        Value::Struct { type_name, .. } | Value::Object { type_name, .. } => type_name.to_string(),
        other => type_name(other).to_string(),
    }
}

/// `infer m on x`. `declared` é o método que o tipo escrito no programa manda chamar.
///
/// Um gerador usa 64 tokens novos, temperatura 0 (determinístico) e seed 0. Para outros valores,
/// chama-se `m.generate(...)`.
#[inline(never)]
pub(crate) fn infer(recv: &Value, input: Value, declared: Option<Verb>) -> EvalResult<Value> {
    let verb = choose("infer", recv, table::INFER, declared)?;
    let args = match verb {
        Verb::Generate => vec![input, Value::Int(64), Value::Float(0.0), Value::Int(0)],
        _ => vec![input],
    };
    run(recv, verb, args)
}

/// `embed m on x`.
#[inline(never)]
pub(crate) fn embed(recv: &Value, input: Value) -> EvalResult<Value> {
    let verb = choose("embed", recv, table::EMBED, None)?;
    run(recv, verb, vec![input])
}
