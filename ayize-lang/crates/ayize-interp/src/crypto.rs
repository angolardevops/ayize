//! As chaves do `crypto` como valores da linguagem (AEP-0063 §1).
//!
//! PORQUÊ aqui não se vê o conteúdo: uma chave é um `Value::Object`, que o `print`, os erros, o depurador e o
//! rasto mostram pelo nome do tipo, e que o JSON recusa. Só `export_secret` a transforma em `bytes`.

use crate::codes::{err, Code};
use crate::value::{type_name, Value};
use ayize_stdlib::seal::KDF_MAX;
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

/// Os argumentos de `seal` e `open`: `(chave, dados, aad)`.
fn sealing<'a>(what: &str, args: &'a [Value]) -> Result<(&'a Secret<32>, &'a [u8], &'a [u8]), String> {
    if !(2..=3).contains(&args.len()) {
        return Err(err(Code::E0581, format!("crypto.{what} expects 2 or 3 arguments, got {}", args.len())));
    }
    let key = match &args[0] {
        Value::Object { data, .. } => data.downcast_ref::<Key>(),
        _ => None,
    };
    let Some(Key::Seal(key)) = key else {
        return Err(err(Code::E0531, format!("crypto.{what} expects a SealKey first, got {}", named(&args[0]))));
    };
    Ok((key, bytes_arg(what, &args[1])?, optional_bytes(what, args.get(2))?))
}

fn bytes_arg<'a>(what: &str, v: &'a Value) -> Result<&'a [u8], String> {
    match v {
        Value::Bytes(b) => Ok(b),
        v => Err(err(Code::E0531, format!("crypto.{what} expects bytes, got {}", named(v)))),
    }
}

fn optional_bytes<'a>(what: &str, v: Option<&'a Value>) -> Result<&'a [u8], String> {
    v.map_or(Ok(&[]), |v| bytes_arg(what, v))
}

pub(crate) fn seal(args: &[Value]) -> Result<Value, String> {
    let (key, data, aad) = sealing("seal", args)?;
    Ok(result(ayize_stdlib::seal::seal(key, data, aad).map(crate::bytes::value)))
}

pub(crate) fn open(args: &[Value]) -> Result<Value, String> {
    let (key, sealed, aad) = sealing("open", args)?;
    Ok(result(ayize_stdlib::seal::open(key, sealed, aad).map(crate::bytes::value)))
}

/// `crypto.kdf(secret, info, n, salt)`. Um `info` vazio ou um `n` impossível são erros do programa.
pub(crate) fn kdf(args: &[Value]) -> Result<Value, String> {
    if !(3..=4).contains(&args.len()) {
        return Err(err(Code::E0581, format!("crypto.kdf expects 3 or 4 arguments, got {}", args.len())));
    }
    let (Value::Str(info), Value::Int(n)) = (&args[1], &args[2]) else {
        let (a, b) = (named(&args[1]), named(&args[2]));
        return Err(err(Code::E0531, format!("crypto.kdf expects a string and an int after the secret, got {a} and {b}")));
    };
    // Um `n` negativo ou enorme também não serve: a mensagem é a do limite, com o que o programa pediu.
    let size = usize::try_from(*n).ok().filter(|n| (1..=KDF_MAX).contains(n));
    let size = size.ok_or_else(|| err(Code::E0562, format!("crypto.kdf: `n` must be from 1 to {KDF_MAX}, got {n}")))?;
    ayize_stdlib::seal::kdf(bytes_arg("kdf", &args[0])?, info, size, optional_bytes("kdf", args.get(3))?)
        .map(crate::bytes::value)
        .map_err(|e| err(Code::E0562, format!("crypto.kdf: {e}")))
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
