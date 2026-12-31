//! Os argumentos com nome de uma função nativa, postos na sua posição pela assinatura.
//!
//! PORQUÊ: quase todas as nativas lêem os argumentos por posição, e um com nome passava por elas em silêncio:
//! `stats.var(xs, sample: true)` dava a variância da população. As que os lêem elas próprias são as `named fn`
//! da assinatura, e recebem-nos tal como vieram.

use crate::codes::Code;
use crate::modules::{load_module, MODULE_NAMES};
use crate::value::Value;
use ayize_parser::stdlib::{place, stdlib, Sig};
use std::collections::HashMap;
use std::sync::OnceLock;

/// Os globais que têm assinatura. Os tipos numéricos (`u8(x)`) são do verificador, que os conhece à parte.
const BUILTINS: &[&str] = &[
    "print", "Ok", "Err", "is_ok", "is_err", "unwrap_or", "assert", "assert_eq", "assert_ne",
    "assert_err", "assert_close", "len", "str", "bytes", "from_bytes", "close", "recv_ok", "reflect",
];

/// Cada função nativa registada: `(módulo, nome, valor)`. Um módulo dentro de outro é `time.Duration`.
pub(crate) fn registered() -> Vec<(String, String, Value)> {
    fn walk(path: &str, v: &Value, out: &mut Vec<(String, String, Value)>) {
        let Value::Module { items, .. } = v else { return };
        for (name, v) in items.iter() {
            match v {
                Value::Module { .. } => walk(&format!("{path}.{name}"), v, out),
                v => out.push((path.to_string(), name.clone(), v.clone())),
            }
        }
    }
    let mut out = Vec::new();
    for name in MODULE_NAMES {
        if let Some(m) = load_module(name) {
            walk(name, &m, &mut out);
        }
    }
    let builtins = BUILTINS.iter().filter_map(|n| Some(("builtins".to_string(), n.to_string(), crate::builtin(n)?)));
    out.extend(builtins);
    out
}

/// Os nomes de uma função nativa: mais do que um se for registada duas vezes, ou se o compilador juntou
/// funções iguais.
pub(crate) fn names_of(f: &Value) -> &'static [(String, String)] {
    static NAMES: OnceLock<HashMap<usize, Vec<(String, String)>>> = OnceLock::new();
    let address = |v: &Value| match v {
        Value::NativeFn(f) => Some(*f as usize),
        Value::Native(f) => Some(*f as usize),
        _ => None,
    };
    let names = NAMES.get_or_init(|| {
        let mut m: HashMap<usize, Vec<(String, String)>> = HashMap::new();
        for (module, name, v) in registered() {
            if let Some(a) = address(&v) {
                m.entry(a).or_default().push((module, name));
            }
        }
        m
    });
    address(f).and_then(|a| names.get(&a)).map_or(&[], Vec::as_slice)
}

/// `true` se a chamada traz argumentos com nome.
#[inline]
pub(crate) fn has_names(args: &[Value]) -> bool {
    matches!(args.last(), Some(Value::KwArgs(_)))
}

/// Os argumentos de `f`, todos por posição.
#[cold]
pub(crate) fn function(f: &Value, args: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut refused = None;
    for (module, name) in names_of(f) {
        let label = if module == "builtins" { name.clone() } else { format!("{module}.{name}") };
        let Some(sigs) = stdlib().modules.get(module).and_then(|g| g.fns.get(name)) else { continue };
        match by_position(&label, sigs, &args) {
            Ok(args) => return Ok(args),
            Err(e) => refused = refused.or(Some(e)),
        }
    }
    refused.map_or(Ok(args), Err)
}

/// Os argumentos do método `name` do tipo `ty`, todos por posição.
#[cold]
pub(crate) fn method(ty: &str, name: &str, args: &[Value]) -> Result<Vec<Value>, String> {
    match stdlib().types.get(ty).and_then(|g| g.fns.get(name)) {
        Some(sigs) => by_position(&format!("{ty}.{name}"), sigs, args),
        None => Ok(args.to_vec()),
    }
}

fn by_position(label: &str, sigs: &[Sig], args: &[Value]) -> Result<Vec<Value>, String> {
    let Some((Value::KwArgs(kw), given)) = args.split_last() else { return Ok(args.to_vec()) };
    if sigs.iter().any(|s| s.reads_names) {
        return Ok(args.to_vec());
    }
    let mut refused = None;
    let names: Vec<Option<&str>> = given.iter().map(|_| None).chain(kw.iter().map(|(k, _)| Some(k.as_str()))).collect();
    for sig in sigs {
        match place(label, sig, &names) {
            Ok(placed) => {
                let mut out = given.to_vec();
                // `place` garante que não fica nenhum buraco antes do último.
                for p in &sig.params {
                    let at = placed.iter().skip(given.len()).position(|q| q.name == p.name);
                    out.extend(at.and_then(|i| kw.get(i)).map(|(_, v)| v.clone()));
                }
                return Ok(out);
            }
            Err(m) => refused = refused.or(Some(m)),
        }
    }
    Err(crate::codes::err(Code::E0581, refused.unwrap_or_default()))
}
