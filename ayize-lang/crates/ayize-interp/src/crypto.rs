//! As chaves do `crypto` como valores da linguagem (AEP-0063 §1).
//!
//! PORQUÊ aqui não se vê o conteúdo: uma chave é um `Value::Object`, que o `print`, os erros, o depurador e o
//! rasto mostram pelo nome do tipo, e que o JSON recusa. Só `export_secret` a transforma em `bytes`.

use crate::codes::{err, Code};
use crate::value::{type_name, Value};
use ayize_stdlib::kem::{self, KemPublic};
use ayize_stdlib::seal::KDF_MAX;
use ayize_stdlib::secret::{self, Key, Secret};
use ayize_stdlib::sign::{Alg, SignSecret, VerifyKey};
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
    let Some(Key::Seal(key)) = key_of(&args[0]) else {
        return Err(err(Code::E0531, format!("crypto.{what} expects a SealKey first, got {}", named(&args[0]))));
    };
    Ok((key, bytes_arg(what, &args[1])?, optional_bytes(what, args.get(2))?))
}

fn key_of(v: &Value) -> Option<&Key> {
    match v {
        Value::Object { data, .. } => data.downcast_ref(),
        _ => None,
    }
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
                (Some(a), Some(b)) => a.equal(b),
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

fn no_args(what: &str, args: &[Value]) -> Result<(), String> {
    match args.len() {
        0 => Ok(()),
        n => Err(err(Code::E0581, format!("`{what}` takes no arguments, got {n}"))),
    }
}

/// O único argumento de uma função, que tem de ser `bytes`.
fn one_bytes<'a>(what: &str, args: &'a [Value]) -> Result<&'a [u8], String> {
    match args {
        [v] => bytes_arg(what, v),
        _ => Err(err(Code::E0581, format!("crypto.{what} expects 1 argument, got {}", args.len()))),
    }
}

fn pair(a: Value, b: Value) -> Value {
    Value::Tuple(Rc::new(vec![a, b]))
}

/// `crypto.kem_keypair()`: `(pública, secreta)`.
pub(crate) fn kem_keypair(args: &[Value]) -> Result<Value, String> {
    no_args("crypto.kem_keypair", args)?;
    Ok(result(kem::keypair().map(|(p, s)| pair(value(Key::KemPublic(p)), value(Key::KemSecret(s))))))
}

pub(crate) fn kem_public(args: &[Value]) -> Result<Value, String> {
    Ok(result(KemPublic::from_slice(one_bytes("kem_public", args)?).map(|k| value(Key::KemPublic(k)))))
}

pub(crate) fn kem_secret(args: &[Value]) -> Result<Value, String> {
    let b = one_bytes("kem_secret", args)?;
    let key = Secret::from_slice(b).ok_or_else(|| format!("a KemSecret has 32 bytes, got {}", b.len()));
    Ok(result(key.map(|k| value(Key::KemSecret(k)))))
}

/// `crypto.derive(shared, info, transcript)`: a chave de cifra que sai de um segredo combinado.
pub(crate) fn derive(args: &[Value]) -> Result<Value, String> {
    if !(2..=3).contains(&args.len()) {
        return Err(err(Code::E0581, format!("crypto.derive expects 2 or 3 arguments, got {}", args.len())));
    }
    let (Some(Key::Shared(shared)), Value::Str(info)) = (key_of(&args[0]), &args[1]) else {
        let (a, b) = (named(&args[0]), named(&args[1]));
        return Err(err(Code::E0531, format!("crypto.derive expects a SharedSecret and a string, got {a} and {b}")));
    };
    kem::derive(shared, info, optional_bytes("derive", args.get(2))?)
        .map(|k| value(Key::Seal(k)))
        .map_err(|e| err(Code::E0562, format!("crypto.derive: {e}")))
}

/// O algoritmo pedido, ou a híbrida. Um nome desconhecido é um erro do programa.
fn alg(what: &str, v: Option<&Value>) -> Result<Alg, String> {
    match v {
        None => Ok(Alg::Hybrid),
        Some(Value::Str(s)) => Alg::parse(s).map_err(|e| err(Code::E0562, format!("crypto.{what}: {e}"))),
        Some(v) => Err(err(Code::E0531, format!("crypto.{what} expects the algorithm as a string, got {}", named(v)))),
    }
}

/// `crypto.sign_keypair(alg)`: `(pública, secreta)`.
pub(crate) fn sign_keypair(args: &[Value]) -> Result<Value, String> {
    if args.len() > 1 {
        return Err(err(Code::E0581, format!("crypto.sign_keypair expects 0 or 1 arguments, got {}", args.len())));
    }
    let secret = SignSecret::random(alg("sign_keypair", args.first())?);
    let made = secret.and_then(|s| Ok(pair(value(Key::Verify(s.verify_key()?)), value(Key::Sign(s)))));
    Ok(result(made))
}

/// `(bytes, algoritmo)` de `verify_key` e `sign_secret`.
fn key_and_alg<'a>(what: &str, args: &'a [Value]) -> Result<(&'a [u8], Alg), String> {
    if !(1..=2).contains(&args.len()) {
        return Err(err(Code::E0581, format!("crypto.{what} expects 1 or 2 arguments, got {}", args.len())));
    }
    Ok((bytes_arg(what, &args[0])?, alg(what, args.get(1))?))
}

pub(crate) fn verify_key(args: &[Value]) -> Result<Value, String> {
    let (b, alg) = key_and_alg("verify_key", args)?;
    Ok(result(VerifyKey::from_slice(alg, b).map(|k| value(Key::Verify(k)))))
}

pub(crate) fn sign_secret(args: &[Value]) -> Result<Value, String> {
    let (b, alg) = key_and_alg("sign_secret", args)?;
    Ok(result(SignSecret::from_slice(alg, b).map(|k| value(Key::Sign(k)))))
}

fn text<'a>(what: &str, v: &'a Value) -> Result<&'a str, String> {
    match v {
        Value::Str(s) => Ok(s.as_str()),
        v => Err(err(Code::E0531, format!("crypto.{what} expects a string, got {}", named(v)))),
    }
}

/// Fora do escalonador, como `password_verify`: dezenas de milissegundos que não param as outras tarefas.
pub(crate) fn password_hash(args: &[Value]) -> Result<Value, String> {
    let [password] = args else {
        return Err(err(Code::E0581, format!("crypto.password_hash expects 1 argument, got {}", args.len())));
    };
    let password = text("password_hash", password)?;
    let made = crate::conc::computing(|| ayize_stdlib::password::hash(password));
    Ok(result(made.map(|h| Value::Str(Rc::new(h)))))
}

pub(crate) fn password_verify(args: &[Value]) -> Result<Value, String> {
    let [password, stored] = args else {
        return Err(err(Code::E0581, format!("crypto.password_verify expects 2 arguments, got {}", args.len())));
    };
    let (password, stored) = (text("password_verify", password)?, text("password_verify", stored)?);
    let checked = crate::conc::computing(|| ayize_stdlib::password::verify(password, stored));
    Ok(result(checked.map(Value::Bool)))
}

/// O contexto de `sign` e `verify`. Um que o algoritmo não leva é um erro do programa.
fn context<'a>(what: &str, alg: Alg, v: Option<&'a Value>) -> Result<&'a [u8], String> {
    let context = match v {
        None => &[],
        Some(Value::Str(s)) => s.as_bytes(),
        Some(v) => return Err(err(Code::E0531, format!("`{what}` expects the context as a string, got {}", named(v)))),
    };
    alg.check_context(context).map_err(|e| err(Code::E0562, format!("`{what}`: {e}")))?;
    Ok(context)
}

pub(crate) fn key_method(k: &Key, name: &str, args: &[Value]) -> Result<Value, String> {
    match k {
        Key::Seal(s) | Key::Shared(s) => secret_method(k.type_name(), s, name, args),
        Key::KemSecret(s) => kem_secret_method(s, name, args),
        Key::KemPublic(p) => kem_public_method(p, name, args),
        Key::Sign(s) => sign_secret_method(s, name, args),
        Key::Verify(k) => verify_key_method(k, name, args),
    }
}

fn no_method(ty: &str, name: &str, known: &str) -> Result<Value, String> {
    Err(err(Code::E0542, format!("{ty} has no method `{name}` (try {known})")))
}

fn secret_method(ty: &str, k: &Secret<32>, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "export_secret" => no_args(name, args).map(|()| crate::bytes::value(k.expose().to_vec())),
        _ => no_method(ty, name, "export_secret"),
    }
}

fn kem_secret_method(k: &Secret<32>, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "decapsulate" => Ok(result(kem::decapsulate(k, one_bytes(name, args)?).map(|s| value(Key::Shared(s))))),
        "export_secret" => secret_method("KemSecret", k, name, args),
        _ => no_method("KemSecret", name, "decapsulate/export_secret"),
    }
}

fn kem_public_method(k: &KemPublic, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "encapsulate" => {
            no_args(name, args)?;
            Ok(result(k.encapsulate().map(|(c, s)| pair(crate::bytes::value(c), value(Key::Shared(s))))))
        }
        "to_bytes" => no_args(name, args).map(|()| crate::bytes::value(k.to_bytes())),
        "fingerprint" => {
            no_args(name, args)?;
            Ok(Value::Str(Rc::new(ayize_stdlib::hash::sha256_hex(&k.to_bytes()))))
        }
        _ => no_method("KemPublic", name, "encapsulate/to_bytes/fingerprint"),
    }
}

fn sign_secret_method(k: &SignSecret, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "sign" => {
            if !(1..=2).contains(&args.len()) {
                return Err(err(Code::E0581, format!("`sign` expects 1 or 2 arguments, got {}", args.len())));
            }
            let (msg, context) = (bytes_arg(name, &args[0])?, context(name, k.alg(), args.get(1))?);
            Ok(result(k.sign(msg, context).map(crate::bytes::value)))
        }
        "export_secret" => no_args(name, args).map(|()| crate::bytes::value(k.expose().to_vec())),
        _ => no_method("SignSecret", name, "sign/export_secret"),
    }
}

fn verify_key_method(k: &VerifyKey, name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "verify" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err(Code::E0581, format!("`verify` expects 2 or 3 arguments, got {}", args.len())));
            }
            let (msg, sig) = (bytes_arg(name, &args[0])?, bytes_arg(name, &args[1])?);
            Ok(Value::Bool(k.verify(msg, sig, context(name, k.alg(), args.get(2))?)))
        }
        "to_bytes" => no_args(name, args).map(|()| crate::bytes::value(k.as_bytes().to_vec())),
        "fingerprint" => {
            no_args(name, args)?;
            Ok(Value::Str(Rc::new(ayize_stdlib::hash::sha256_hex(k.as_bytes()))))
        }
        _ => no_method("VerifyKey", name, "verify/to_bytes/fingerprint"),
    }
}
