//! A ponte stdlib → `.az`: expõe módulos da `ayeze-stdlib` (escritos em Rust) como
//! valores `Module` chamáveis do interpretador. `import log` em `.az` resolve aqui.
//!
//! Cada função nativa converte os `Value` do interpretador para os tipos Rust da
//! stdlib, chama a implementação real e testada, e converte o resultado de volta.
//! É o mecanismo que fará a superfície migrar de Rust para `.az` ao longo do tempo.

use crate::value::Value;
use std::collections::HashMap;
use std::rc::Rc;

/// Uma função nativa de módulo: recebe os args avaliados, devolve um valor ou erro.
type NativeFnPtr = fn(&[Value]) -> Result<Value, String>;

/// Carrega um módulo da stdlib pelo nome (de um `import`). `None` se não existir.
pub fn load_module(name: &str) -> Option<Value> {
    match name {
        "log" => Some(module("log", &[("info", log_info), ("warn", log_warn), ("error", log_error)])),
        "crypto" => Some(module(
            "crypto",
            &[
                ("rand_bytes", crypto_rand_bytes),
                ("rand_u64", crypto_rand_u64),
                ("rand_below", crypto_rand_below),
                ("token_hex", crypto_token_hex),
            ],
        )),
        "hash" => Some(module("hash", &[("sha256_hex", hash_sha256_hex), ("sha256", hash_sha256)])),
        "path" => Some(module(
            "path",
            &[
                ("join", path_join),
                ("parent", path_parent),
                ("basename", path_basename),
                ("ext", path_ext),
                ("stem", path_stem),
                ("is_absolute", path_is_absolute),
            ],
        )),
        _ => None,
    }
}

/// Constrói um `Value::Module` a partir de pares (nome, função nativa falível).
fn module(name: &str, items: &[(&str, NativeFnPtr)]) -> Value {
    let map: HashMap<String, Value> =
        items.iter().map(|(k, f)| (k.to_string(), Value::NativeFn(*f))).collect();
    Value::Module { name: Rc::new(name.to_string()), items: Rc::new(map) }
}

// ── Helpers de conversão Value → Rust ───────────────────────────────────────

fn as_str<'a>(v: &'a Value, what: &str) -> Result<&'a str, String> {
    match v {
        Value::Str(s) => Ok(s.as_str()),
        other => Err(format!("E0531: expected a string for {what}, got {}", crate::value::type_name(other))),
    }
}

fn as_int(v: &Value, what: &str) -> Result<i64, String> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(format!("E0531: expected an integer for {what}, got {}", crate::value::type_name(other))),
    }
}

/// Embrulha um valor num `Ok(...)` da Ayeze (para o `?` no `.az`).
fn ok(v: Value) -> Value {
    Value::Result(true, Rc::new(v))
}
/// Embrulha uma mensagem num `Err(...)` da Ayeze (erro recuperável, ex.: I/O).
fn err(msg: impl Into<String>) -> Value {
    Value::Result(false, Rc::new(Value::Str(Rc::new(msg.into()))))
}

/// Extrai uma lista de campos `[(k, v), ...]` (tuplos de duas strings).
fn as_fields(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let Some(v) = v else { return Ok(Vec::new()) };
    match v {
        Value::List(xs) => {
            let mut out = Vec::new();
            for item in xs.borrow().iter() {
                match item {
                    Value::Tuple(t) if t.len() == 2 => {
                        out.push((as_str(&t[0], "field key")?.to_string(), as_str(&t[1], "field value")?.to_string()));
                    }
                    _ => return Err("E0531: log fields must be a list of (key, value) string tuples".to_string()),
                }
            }
            Ok(out)
        }
        other => Err(format!("E0531: log fields must be a list, got {}", crate::value::type_name(other))),
    }
}

// ── log ─────────────────────────────────────────────────────────────────────

fn emit(level: ayeze_stdlib::log::Level, args: &[Value]) -> Result<Value, String> {
    if args.is_empty() {
        return Err("E0531: log expects a message".to_string());
    }
    let msg = as_str(&args[0], "log message")?;
    let fields = as_fields(args.get(1))?;
    let refs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    ayeze_stdlib::log::log(level, msg, &refs);
    Ok(Value::Nil)
}

fn log_info(args: &[Value]) -> Result<Value, String> {
    emit(ayeze_stdlib::log::Level::Info, args)
}
fn log_warn(args: &[Value]) -> Result<Value, String> {
    emit(ayeze_stdlib::log::Level::Warn, args)
}
fn log_error(args: &[Value]) -> Result<Value, String> {
    emit(ayeze_stdlib::log::Level::Error, args)
}

// ── crypto (CSPRNG do SO) — funções falíveis → devolvem Ok/Err da Ayeze ──────

fn need_count(args: &[Value], what: &str) -> Result<usize, String> {
    let n = as_int(args.first().ok_or_else(|| format!("E0531: {what} expects a count"))?, what)?;
    if n < 0 {
        return Err(format!("E0531: {what} count must be non-negative"));
    }
    Ok(n as usize)
}

fn crypto_rand_bytes(args: &[Value]) -> Result<Value, String> {
    let n = need_count(args, "rand_bytes")?;
    Ok(match ayeze_stdlib::crypto::rand_bytes(n) {
        Ok(bytes) => ok(Value::List(Rc::new(std::cell::RefCell::new(
            bytes.into_iter().map(|b| Value::Int(b as i64)).collect(),
        )))),
        Err(e) => err(format!("crypto.rand_bytes failed: {e}")),
    })
}

fn crypto_rand_u64(_args: &[Value]) -> Result<Value, String> {
    Ok(match ayeze_stdlib::crypto::rand_u64() {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(format!("crypto.rand_u64 failed: {e}")),
    })
}

fn crypto_rand_below(args: &[Value]) -> Result<Value, String> {
    let max = need_count(args, "rand_below")?;
    if max == 0 {
        return Ok(err("crypto.rand_below: bound must be > 0"));
    }
    Ok(match ayeze_stdlib::crypto::rand_below(max as u64) {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(format!("crypto.rand_below failed: {e}")),
    })
}

fn crypto_token_hex(args: &[Value]) -> Result<Value, String> {
    let n = need_count(args, "token_hex")?;
    Ok(match ayeze_stdlib::crypto::token_hex(n) {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("crypto.token_hex failed: {e}")),
    })
}

// ── hash (SHA-256) ───────────────────────────────────────────────────────────

/// Converte um argumento de bytes (lista de inteiros `0..=255`) num `Vec<u8>`.
fn as_bytes(v: Option<&Value>) -> Result<Vec<u8>, String> {
    match v {
        Some(Value::List(xs)) => {
            let mut out = Vec::with_capacity(xs.borrow().len());
            for item in xs.borrow().iter() {
                let n = as_int(item, "byte")?;
                if !(0..=255).contains(&n) {
                    return Err(format!("E0531: byte out of range (0..=255): {n}"));
                }
                out.push(n as u8);
            }
            Ok(out)
        }
        Some(other) => Err(format!("E0531: expected a byte list, got {}", crate::value::type_name(other))),
        None => Err("E0531: expected a byte list argument".to_string()),
    }
}

fn hash_sha256_hex(args: &[Value]) -> Result<Value, String> {
    let bytes = as_bytes(args.first())?;
    Ok(Value::Str(Rc::new(ayeze_stdlib::hash::sha256_hex(&bytes))))
}

fn hash_sha256(args: &[Value]) -> Result<Value, String> {
    let bytes = as_bytes(args.first())?;
    let digest = ayeze_stdlib::hash::sha256(&bytes);
    Ok(Value::List(Rc::new(std::cell::RefCell::new(
        digest.iter().map(|b| Value::Int(*b as i64)).collect(),
    ))))
}

// ── path (manipulação de caminhos, puro) ─────────────────────────────────────

fn arg_str(args: &[Value], i: usize, method: &str) -> Result<String, String> {
    Ok(as_str(args.get(i).ok_or_else(|| format!("E0531: {method} is missing an argument"))?, method)?.to_string())
}

/// `Option<String>` da stdlib → `Str` ou `nil` na Ayeze.
fn opt_str(o: Option<String>) -> Value {
    match o {
        Some(s) => Value::Str(Rc::new(s)),
        None => Value::Nil,
    }
}

fn path_join(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayeze_stdlib::path::join(&arg_str(args, 0, "join")?, &arg_str(args, 1, "join")?))))
}
fn path_parent(args: &[Value]) -> Result<Value, String> {
    Ok(opt_str(ayeze_stdlib::path::parent(&arg_str(args, 0, "parent")?)))
}
fn path_basename(args: &[Value]) -> Result<Value, String> {
    Ok(opt_str(ayeze_stdlib::path::basename(&arg_str(args, 0, "basename")?)))
}
fn path_ext(args: &[Value]) -> Result<Value, String> {
    Ok(opt_str(ayeze_stdlib::path::ext(&arg_str(args, 0, "ext")?)))
}
fn path_stem(args: &[Value]) -> Result<Value, String> {
    Ok(opt_str(ayeze_stdlib::path::stem(&arg_str(args, 0, "stem")?)))
}
fn path_is_absolute(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Bool(ayeze_stdlib::path::is_absolute(&arg_str(args, 0, "is_absolute")?)))
}
