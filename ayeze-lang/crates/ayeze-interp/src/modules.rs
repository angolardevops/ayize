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
