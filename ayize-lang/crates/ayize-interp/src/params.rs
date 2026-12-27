//! Os parâmetros de um modelo escrito como `struct` (AEP-0046 §2): `nn.params`,
//! `nn.named_params`, `nn.state` e `nn.load_params`.
//!
//! PORQUÊ aqui e não na stdlib: a ordem dos parâmetros é a da DECLARAÇÃO dos campos, e só o
//! interpretador conhece o registo dos tipos do programa
//! ([`crate::typed_json::struct_fields_in_order`]). Um `HashMap` de campos daria outra ordem a
//! cada execução, e o optimizador e o checkpoint dependem dela (invariante 2).
//!
//! Regras escolhidas:
//! - Um parâmetro é um `Var`. Um `Tensor` num campo não é parâmetro: é um valor fixo (a tabela
//!   do RoPE, uma máscara), e fica fora do `nn.params` sem anotação nenhuma.
//! - Percorre-se em profundidade: structs (pela declaração), listas e tuplos (`campo.0`), mapas
//!   (`campo.<chave>`, pela inserção). Os outros valores são ignorados.
//! - O mesmo `Var` alcançado por dois caminhos (pesos partilhados) conta uma vez, com o primeiro
//!   nome: senão o optimizador dava-lhe dois passos.
//! - Um contentor que se contém a si próprio não pendura o percurso: é saltado na segunda visita.
//! - `nn.load_params` valida tudo antes de escrever: ou muda todos os parâmetros, ou nenhum.

use std::collections::HashSet;
use std::rc::Rc;

use ayize_stdlib::autograd::Var;
use ayize_stdlib::linalg::Tensor;

use crate::codes::{err, Code};
use crate::value::{type_name, OrderedMap, Value};

/// Os parâmetros com nome, pela ordem do percurso, sem repetidos.
fn walk(model: &Value, what: &str) -> Result<Vec<(String, Value, Var)>, String> {
    match model {
        Value::Struct { .. } | Value::List(_) | Value::Map(_) | Value::Tuple(_) => {}
        other => {
            return Err(err(
                Code::E0531,
                format!(
                    "{what} expects a model: a struct (or a list or map) whose fields hold Var, got {}",
                    type_name(other)
                ),
            ))
        }
    }
    let mut out = Vec::new();
    let mut seen_vars = HashSet::new();
    let mut path = Vec::new();
    visit(model, String::new(), &mut out, &mut seen_vars, &mut path)?;
    Ok(out)
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    }
}

fn visit(
    v: &Value,
    name: String,
    out: &mut Vec<(String, Value, Var)>,
    seen_vars: &mut HashSet<usize>,
    path: &mut Vec<*const ()>,
) -> Result<(), String> {
    let container = match v {
        Value::Object { type_name: t, data } if t.as_str() == "Var" => {
            if let Some(var) = data.downcast_ref::<Var>() {
                if seen_vars.insert(var.id()) {
                    out.push((name, v.clone(), var.clone()));
                }
            }
            return Ok(());
        }
        Value::Struct { fields, .. } => Rc::as_ptr(fields) as *const (),
        Value::List(xs) => Rc::as_ptr(xs) as *const (),
        Value::Map(m) => Rc::as_ptr(m) as *const (),
        Value::Tuple(xs) => Rc::as_ptr(xs) as *const (),
        _ => return Ok(()),
    };
    if path.contains(&container) {
        return Ok(());
    }
    path.push(container);
    let children: Vec<(String, Value)> = match v {
        Value::Struct { type_name: t, fields } => {
            crate::typed_json::struct_fields_in_order(t, &fields.borrow())?
        }
        Value::List(xs) => xs.borrow().iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
        Value::Tuple(xs) => xs.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
        Value::Map(m) => m.borrow().iter().map(|(k, x)| (k.clone(), x.clone())).collect(),
        _ => Vec::new(),
    };
    for (child, x) in children {
        visit(&x, join(&name, &child), out, seen_vars, path)?;
    }
    path.pop();
    Ok(())
}

fn tensor_of(v: &Value) -> Option<&Tensor> {
    match v {
        Value::Object { type_name: t, data } if t.as_str() == "Tensor" => data.downcast_ref::<Tensor>(),
        _ => None,
    }
}

fn list(items: Vec<Value>) -> Value {
    Value::List(Rc::new(std::cell::RefCell::new(items)))
}

fn one_arg<'a>(args: &'a [Value], what: &str) -> Result<&'a Value, String> {
    match args {
        [m] => Ok(m),
        _ => Err(err(Code::E0533, format!("{what} takes 1 argument (the model), got {}", args.len()))),
    }
}

/// `nn.params(modelo)` → `list<Var>`, pronto para `nn.adam(nn.params(m), lr)`.
pub(crate) fn nn_params(args: &[Value]) -> Result<Value, String> {
    let m = one_arg(args, "nn.params")?;
    Ok(list(walk(m, "nn.params")?.into_iter().map(|(_, v, _)| v).collect()))
}

/// `nn.named_params(modelo)` → `list<(string, Var)>`.
pub(crate) fn nn_named_params(args: &[Value]) -> Result<Value, String> {
    let m = one_arg(args, "nn.named_params")?;
    Ok(list(
        walk(m, "nn.named_params")?
            .into_iter()
            .map(|(n, v, _)| Value::Tuple(Rc::new(vec![Value::Str(Rc::new(n)), v])))
            .collect(),
    ))
}

/// `nn.state(modelo)` → `map<string, Tensor>`: o valor de cada parâmetro, numa cópia.
pub(crate) fn nn_state(args: &[Value]) -> Result<Value, String> {
    let m = one_arg(args, "nn.state")?;
    let mut map = OrderedMap::new();
    for (n, _, var) in walk(m, "nn.state")? {
        map.insert(
            n,
            Value::Object { type_name: Rc::new("Tensor".into()), data: Rc::new(var.value()) },
        );
    }
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(map))))
}

/// Quantos problemas a mensagem de `nn.load_params` enumera, antes de dizer "e mais N".
const SHOWN: usize = 5;

/// `nn.load_params(modelo, tensores, strict: true)` → `Result<(), string>`. Valida primeiro (cada
/// parâmetro tem um tensor com a mesma forma; com `strict`, não sobram nomes) e só depois escreve.
pub(crate) fn nn_load_params(args: &[Value]) -> Result<Value, String> {
    const WHAT: &str = "nn.load_params";
    let (pos, kw) = crate::modules::extract_kwargs(args);
    for k in kw.keys() {
        if k != "strict" {
            return Err(err(Code::E0581, format!("`{WHAT}` has no parameter `{k}` (parameters: model, tensors, strict)")));
        }
    }
    let strict = match kw.get("strict") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(err(Code::E0531, format!("{WHAT}: `strict` is a bool, got {}", type_name(other)))),
    };
    let [model, tensors] = pos else {
        return Err(err(
            Code::E0533,
            format!("{WHAT} takes the model and a map of tensors, as in {WHAT}(m, state), got {} arguments", pos.len()),
        ));
    };
    let Value::Map(tensors) = tensors else {
        return Err(err(Code::E0531, format!("{WHAT}: the tensors are a map<string, Tensor>, got {}", type_name(tensors))));
    };
    let params = walk(model, WHAT)?;
    let tensors = tensors.borrow();
    let mut problems = Vec::new();
    let mut writes: Vec<(&Var, Tensor)> = Vec::new();
    for (name, _, var) in &params {
        match tensors.get(name) {
            None => problems.push(format!("`{name}` is missing")),
            Some(v) => match tensor_of(v) {
                Some(t) if t.shape != var.shape() => {
                    problems.push(format!("`{name}` has shape {:?}, but the model has {:?}", t.shape, var.shape()))
                }
                Some(t) => writes.push((var, t.clone())),
                None => problems.push(format!("`{name}` is a {}, not a Tensor", type_name(v))),
            },
        }
    }
    if strict {
        let names: HashSet<&str> = params.iter().map(|(n, _, _)| n.as_str()).collect();
        for (k, _) in tensors.iter() {
            if !names.contains(k.as_str()) {
                problems.push(format!("`{k}` is not a parameter of the model (pass strict: false to ignore it)"));
            }
        }
    }
    if !problems.is_empty() {
        let more = problems.len().saturating_sub(SHOWN);
        let mut msg = format!("{WHAT}: nothing was changed: {}", problems[..problems.len().min(SHOWN)].join("; "));
        if more > 0 {
            msg.push_str(&format!("; and {more} more"));
        }
        return Ok(Value::Result(false, Rc::new(Value::Str(Rc::new(msg)))));
    }
    for (var, t) in writes {
        var.set_value(t);
    }
    Ok(Value::Result(true, Rc::new(Value::Nil)))
}
