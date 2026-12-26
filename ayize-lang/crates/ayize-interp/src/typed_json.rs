//! JSON com tipos (AEP-0050, F1): escrever structs e enums, e ler um texto para um tipo
//! declarado com `json.parse(texto, T)`.
//!
//! PORQUÊ aqui e não na stdlib: a leitura precisa do registo dos tipos do programa (os
//! campos pela ordem, com a anotação de cada um), que vive no interpretador
//! ([`crate::typing::type_info`], [`crate::typing::enum_info`]).
//!
//! As regras são as do AEP: um campo `int` só aceita um inteiro JSON, um `float` aceita
//! qualquer número, e nada mais se converte. O primeiro erro pára a leitura e diz o
//! caminho, o esperado e o recebido (`$.items[2].preco: expected float, got string "12"`).
//! Um campo desconhecido é ignorado, salvo com `strict: true`.

use crate::typing::{self, Shape};
use crate::value::{OrderedMap, Value};
use ayize_stdlib::json::Json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// Os campos de um struct, pela ordem em que se escrevem em JSON: a da declaração, se o
/// tipo estiver registado; senão (structs da stdlib, como o `TypeInfo`), por nome, para a
/// saída não depender da ordem de um `HashMap` (determinismo). Os campos internos
/// (`__kind__`) ficam de fora.
pub(crate) fn struct_fields_in_order(type_name: &str, fields: &HashMap<String, Value>) -> Result<Vec<(String, Value)>, String> {
    match typing::type_info(type_name) {
        Some(info) => {
            if fields.is_empty() && !info.fields.is_empty() {
                return Err(crate::codes::err(
                    crate::codes::Code::E0535,
                    format!("`{type_name}` is a type, not a value: build one first (`{type_name} {{ ... }}`)"),
                ));
            }
            Ok(info.fields.iter().map(|(f, _)| (f.clone(), fields.get(f).cloned().unwrap_or(Value::Nil))).collect())
        }
        None => {
            let mut keys: Vec<&String> = fields.keys().filter(|k| !k.starts_with("__")).collect();
            keys.sort();
            Ok(keys.into_iter().map(|k| (k.clone(), fields[k].clone())).collect())
        }
    }
}

/// O tipo que o segundo argumento de `json.parse(texto, T)` nomeia: um struct ou um enum.
pub(crate) enum Target {
    Struct(Arc<str>),
    Enum(Arc<str>),
}

impl Target {
    /// `T` é o valor do nome de um tipo (`User`, `Forma`), como no `reflect(T)`.
    pub(crate) fn from_value(v: &Value, what: &str) -> Result<Target, String> {
        let name = match v {
            Value::Struct { type_name, .. } => type_name.as_ref().clone(),
            other => {
                return Err(crate::codes::err(
                    crate::codes::Code::E0531,
                    format!(
                        "{what}: the second argument must be a struct or enum type, like `{what}(text, User)`; got {}",
                        crate::value::type_name(other)
                    ),
                ))
            }
        };
        if typing::type_info(&name).is_some() {
            Ok(Target::Struct(Arc::from(name.as_str())))
        } else if typing::enum_info(&name).is_some() {
            Ok(Target::Enum(Arc::from(name.as_str())))
        } else {
            Err(crate::codes::err(
                crate::codes::Code::E0531,
                format!("{what}: `{name}` is not a struct or enum declared in this program"),
            ))
        }
    }

    pub(crate) fn shape(&self) -> Shape {
        match self {
            Target::Struct(q) => Shape::Struct(q.clone()),
            Target::Enum(q) => Shape::Enum(q.clone()),
        }
    }
}

/// Lê `j` com a forma `shape`; `path` é o caminho até aqui (`$`, `$.a[2]`).
pub(crate) fn decode(j: &Json, shape: &Shape, path: &mut String, strict: bool) -> Result<Value, String> {
    let mismatch = |path: &str, expected: &str| format!("{path}: expected {expected}, got {}", describe_json(j));
    Ok(match (shape, j) {
        (Shape::Any, _) => crate::modules::json_to_value(j.clone()),
        (Shape::Int, Json::Int(n)) => Value::Int(*n),
        (Shape::Float, Json::Int(n)) => Value::Float(*n as f64),
        (Shape::Float, Json::Num(x)) => Value::Float(*x),
        (Shape::Str, Json::Str(s)) => Value::Str(Rc::new(s.clone())),
        (Shape::Char, Json::Str(s)) if s.chars().count() == 1 => Value::Str(Rc::new(s.clone())),
        (Shape::Bool, Json::Bool(b)) => Value::Bool(*b),
        (Shape::Nil, Json::Null) => Value::Nil,
        (Shape::Optional(_), Json::Null) => Value::Nil,
        (Shape::Optional(inner), _) => decode(j, inner, path, strict)?,
        (Shape::List(inner), Json::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                out.push(with_segment(path, &format!("[{i}]"), |p| decode(item, inner, p, strict))?);
            }
            Value::List(Rc::new(RefCell::new(out)))
        }
        (Shape::Map(inner), Json::Object(pairs)) => {
            let mut out = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                out.push((k.clone(), with_segment(path, &key_segment(k), |p| decode(v, inner, p, strict))?));
            }
            Value::Map(Rc::new(RefCell::new(out.into_iter().collect::<OrderedMap<Value>>())))
        }
        (Shape::Tuple(None), Json::Array(items)) => {
            Value::Tuple(Rc::new(items.iter().cloned().map(crate::modules::json_to_value).collect()))
        }
        (Shape::Tuple(Some(shapes)), Json::Array(items)) => {
            if items.len() != shapes.len() {
                return Err(format!(
                    "{path}: expected {} (an array of {}), got an array of {}",
                    shape.describe(),
                    shapes.len(),
                    items.len()
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for (i, (item, s)) in items.iter().zip(shapes).enumerate() {
                out.push(with_segment(path, &format!("[{i}]"), |p| decode(item, s, p, strict))?);
            }
            Value::Tuple(Rc::new(out))
        }
        (Shape::Struct(q), Json::Object(pairs)) => decode_struct(q, pairs, path, strict)?,
        (Shape::Struct(q), _) => return Err(mismatch(path, &format!("an object for {q}"))),
        (Shape::Enum(q), _) => decode_enum(q, j, path, strict)?,
        (Shape::Unsupported(what), _) => {
            return Err(format!("{path}: a field of type {what} cannot be read from JSON"));
        }
        (s, _) => return Err(mismatch(path, &s.describe())),
    })
}

fn decode_struct(q: &str, pairs: &[(String, Json)], path: &mut String, strict: bool) -> Result<Value, String> {
    let info = typing::type_info(q).ok_or_else(|| format!("{path}: `{q}` is not a declared struct"))?;
    if strict {
        if let Some((k, _)) = pairs.iter().find(|(k, _)| !info.fields.iter().any(|(f, _)| f == k)) {
            let names: Vec<&str> = info.fields.iter().map(|(f, _)| f.as_str()).collect();
            return Err(format!("{path}: unknown field `{k}` in {q} (fields: {})", names.join(", ")));
        }
    }
    let mut fields = HashMap::with_capacity(info.fields.len());
    for ((name, _), shape) in info.fields.iter().zip(&info.shapes) {
        // Uma chave repetida: ganha a última, como no `json.parse(texto)` dinâmico.
        let value = match pairs.iter().rfind(|(k, _)| k == name) {
            Some((_, v)) => with_segment(path, &key_segment(name), |p| decode(v, shape, p, strict))?,
            None if matches!(shape, Shape::Optional(_)) => Value::Nil,
            None => return Err(format!("{path}: missing field `{name}` of {q} (type {})", shape.describe())),
        };
        fields.insert(name.clone(), value);
    }
    Ok(Value::Struct { type_name: Rc::new(q.to_string()), fields: Rc::new(RefCell::new(fields)) })
}

fn decode_enum(q: &str, j: &Json, path: &mut String, strict: bool) -> Result<Value, String> {
    let info = typing::enum_info(q).ok_or_else(|| format!("{path}: `{q}` is not a declared enum"))?;
    let names = || info.variants.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>().join(", ");
    let (variant, payload) = match j {
        Json::Str(s) => (s.as_str(), None),
        Json::Object(pairs) if pairs.len() == 1 => (pairs[0].0.as_str(), Some(&pairs[0].1)),
        _ => {
            return Err(format!(
                "{path}: expected {q} (a string like \"Name\" or an object like {{\"Name\": value}}), got {}",
                describe_json(j)
            ))
        }
    };
    let Some((name, shapes)) = info.variants.iter().find(|(v, _)| v == variant) else {
        return Err(format!("{path}: `{variant}` is not a variant of {q} (variants: {})", names()));
    };
    let values = match (shapes.as_slice(), payload) {
        ([], None) => Vec::new(),
        ([], Some(_)) => return Err(format!("{path}: variant {name} of {q} has no data: write it as \"{name}\"")),
        (_, None) => {
            return Err(format!("{path}: variant {name} of {q} carries data: write it as {{\"{name}\": …}}"));
        }
        ([one], Some(p)) => vec![with_segment(path, &key_segment(name), |pth| decode(p, one, pth, strict))?],
        (many, Some(Json::Array(items))) if items.len() == many.len() => {
            let mut out = Vec::with_capacity(many.len());
            for (i, (item, s)) in items.iter().zip(many).enumerate() {
                out.push(with_segment(path, &format!("{}[{i}]", key_segment(name)), |pth| decode(item, s, pth, strict))?);
            }
            out
        }
        (many, Some(p)) => {
            return Err(format!(
                "{path}{}: expected an array of {} values for {name}, got {}",
                key_segment(name),
                many.len(),
                describe_json(p)
            ))
        }
    };
    Ok(Value::Enum { enum_name: Rc::new(info.bare.clone()), variant: Rc::new(name.clone()), payload: Rc::new(values) })
}

/// Corre `f` com `seg` acrescentado ao caminho, e repõe-no depois.
fn with_segment<T>(path: &mut String, seg: &str, f: impl FnOnce(&mut String) -> T) -> T {
    let len = path.len();
    path.push_str(seg);
    let r = f(path);
    path.truncate(len);
    r
}

/// `.nome`, ou `["outra chave"]` quando a chave não é um identificador.
fn key_segment(k: &str) -> String {
    let ident = k.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && k.chars().all(|c| c.is_alphanumeric() || c == '_');
    if ident {
        format!(".{k}")
    } else {
        format!("[{}]", ayize_stdlib::json::to_string(&Json::Str(k.to_string())))
    }
}

/// O valor recebido, para a mensagem de erro: o tipo JSON e, nos escalares, o valor.
fn describe_json(j: &Json) -> String {
    match j {
        Json::Null => "null".into(),
        Json::Bool(b) => format!("bool {b}"),
        Json::Int(n) => format!("int {n}"),
        Json::Num(x) if x.abs() >= 1e16 || (*x != 0.0 && x.abs() < 1e-6) => format!("float {x:e}"),
        Json::Num(x) => format!("float {x}"),
        Json::Str(s) => {
            let short: String = s.chars().take(24).collect();
            let more = if s.chars().count() > 24 { "…" } else { "" };
            format!("string {}{more}", ayize_stdlib::json::to_string(&Json::Str(short)))
        }
        Json::Array(xs) => format!("an array of {}", xs.len()),
        Json::Object(_) => "an object".into(),
    }
}
