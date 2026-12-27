//! As chaves do `crypto` como valores da linguagem (AEP-0063 §1).
//!
//! PORQUÊ aqui não se vê o conteúdo: uma chave é um `Value::Object`, que o `print`, os erros, o depurador e o
//! rasto mostram pelo nome do tipo, e que o JSON recusa. Só `export_secret` a transforma em `bytes`.

use crate::codes::{err, Code};
use crate::value::{type_name, Value};
use ayize_stdlib::secret::{self, Key, Secret};
use std::rc::Rc;

pub(crate) fn value(k: Key) -> Value {
    Value::Object { type_name: Rc::new(k.type_name().to_string()), data: Rc::new(k) }
}

fn result(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => Value::Result(true, Rc::new(v)),
        Err(e) => Value::Result(false, Rc::new(Value::Str(Rc::new(e)))),
    }
}

/// `crypto.seal_key()` faz uma chave nova; `crypto.seal_key(b)` lê a que os 32 bytes guardam.
pub(crate) fn seal_key(args: &[Value]) -> Result<Value, String> {
    let key = match args {
        [] => Secret::random().map_err(|e| format!("crypto.seal_key failed: {e}")),
        [Value::Bytes(b)] => {
            Secret::from_slice(b).ok_or_else(|| format!("a SealKey has 32 bytes, got {}", b.len()))
        }
        [other] => {
            return Err(err(Code::E0531, format!("crypto.seal_key expects bytes, got {}", type_name(other))));
        }
        _ => return Err(err(Code::E0581, format!("crypto.seal_key expects 0 or 1 arguments, got {}", args.len()))),
    };
    Ok(result(key.map(|k| value(Key::Seal(k)))))
}

/// `crypto.equal(a, b)`: dois `bytes`, ou duas chaves do mesmo tipo, em tempo constante.
pub(crate) fn equal(args: &[Value]) -> Result<Value, String> {
    let [a, b] = args else {
        return Err(err(Code::E0581, format!("crypto.equal expects 2 arguments, got {}", args.len())));
    };
    let same = match (a, b) {
        (Value::Bytes(a), Value::Bytes(b)) => Some(secret::equal(a, b)),
        (Value::Object { data: a, .. }, Value::Object { data: b, .. }) => {
            match (a.downcast_ref::<Key>(), b.downcast_ref::<Key>()) {
                (Some(a), Some(b)) if a.type_name() == b.type_name() => Some(secret::equal(a.expose(), b.expose())),
                _ => None,
            }
        }
        _ => None,
    };
    same.map(Value::Bool).ok_or_else(|| {
        let (a, b) = (named(a), named(b));
        err(Code::E0531, format!("crypto.equal expects two bytes or two keys of the same type, got {a} and {b}"))
    })
}

/// Como o `type_name`, mas com o nome do tipo de um objecto.
fn named(v: &Value) -> &str {
    match v {
        Value::Object { type_name, .. } => type_name,
        v => type_name(v),
    }
}

pub(crate) fn key_method(k: &Key, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "export_secret" if args.is_empty() => Ok(crate::bytes::value(k.expose().to_vec())),
        "export_secret" => Err(err(Code::E0581, format!("`export_secret` takes no arguments, got {}", args.len()))),
        other => Err(err(Code::E0542, format!("{} has no method `{other}` (try export_secret)", k.type_name()))),
    }
}
