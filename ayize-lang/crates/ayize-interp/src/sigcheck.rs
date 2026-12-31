//! Confronta as assinaturas da biblioteca (`ayize_parser::stdlib`) com o que as funções nativas fazem.
//!
//! PORQUÊ: uma assinatura errada faz o `check` recusar um programa certo, e nenhuma leitura do código o
//! garante. Com `AYIZE_SIGCHECK=<ficheiro>`, cada chamada nativa de um programa é comparada com a sua
//! assinatura, e o que não bater certo é acrescentado ao ficheiro. Só existe em compilações de desenvolvimento.

use crate::value::{display, methods_of, type_name, Value};
use ayize_parser::ast::Type;
use ayize_parser::stdlib::{place, stdlib, Group, Param, Sig};
use std::io::Write;
use std::sync::OnceLock;

/// O ficheiro onde se escreve, se o verificador estiver ligado.
fn target() -> Option<&'static str> {
    static T: OnceLock<Option<String>> = OnceLock::new();
    T.get_or_init(|| std::env::var("AYIZE_SIGCHECK").ok()).as_deref()
}

fn report(line: &str) {
    let Some(path) = target() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// Uma função nativa acabou de responder.
pub(crate) fn function(f: &Value, args: &[Value], result: Result<&Value, &str>) {
    if target().is_none() {
        return;
    }
    let names = crate::named::names_of(f);
    // O compilador pode juntar funções iguais: basta que uma das assinaturas sirva.
    let wrong: Vec<String> = names
        .iter()
        .map_while(|(module, name)| compare(module, stdlib().modules.get(module), name, args, result))
        .collect();
    if let (Some(m), true) = (wrong.first(), wrong.len() == names.len()) {
        report(m);
    }
}

/// Um método nativo acabou de responder.
pub(crate) fn method(recv: &Value, name: &str, args: &[Value], result: Result<&Value, &str>) {
    if target().is_none() {
        return;
    }
    let Some(ty) = methods_of(recv) else { return };
    if let Some(m) = compare(ty, stdlib().types.get(ty), name, args, result) {
        report(&m);
    }
}

/// O que está errado, se algo estiver.
fn compare(
    owner: &str,
    group: Option<&Group>,
    name: &str,
    args: &[Value],
    result: Result<&Value, &str>,
) -> Option<String> {
    let shown = || args.iter().map(brief).collect::<Vec<_>>().join(", ");
    // Um método que não existe não precisa de assinatura.
    let missing = matches!(result, Err(m) if m.contains("has no method") || m.contains("E0542"));
    let Some(sigs) = group.and_then(|g| g.fns.get(name)) else {
        return (!missing).then(|| format!("{owner}.{name}: no signature ({})", shown()));
    };
    let env = Env { group };
    let accepting: Vec<&Sig> = sigs.iter().filter(|s| env.accepts(s, args)).collect();
    match result {
        Ok(_) if accepting.is_empty() => Some(format!("{owner}.{name}: works with ({}), but the signature is {}", shown(), sigs[0].text)),
        Ok(v) if !accepting.iter().any(|s| s.ret.iter().any(|t| env.fits(v, t, s, false))) => {
            Some(format!("{owner}.{name}: returns {}, but the signature is {}", brief(v), accepting[0].text))
        }
        // Um erro de tipo ou de número de argumentos que a assinatura deixou passar.
        Err(m) if !accepting.is_empty() && ["E0531", "E0533", "E0545", "E0546", "E0581"].iter().any(|c| m.contains(c)) => {
            Some(format!("{owner}.{name}: refuses ({}) with `{m}`, but the signature is {}", shown(), accepting[0].text))
        }
        _ => None,
    }
}

/// O valor, com o tipo e cortado.
fn brief(v: &Value) -> String {
    let text: String = display(v).chars().take(60).collect();
    format!("{} {}", methods_of(v).unwrap_or_else(|| type_name(v)), text.replace('\n', " "))
}

struct Env<'a> {
    group: Option<&'a Group>,
}

impl Env<'_> {
    fn accepts(&self, sig: &Sig, args: &[Value]) -> bool {
        let (named, args) = match args.split_last() {
            Some((Value::KwArgs(kw), rest)) => (kw.as_slice(), rest),
            _ => (&[][..], args),
        };
        let names: Vec<Option<&str>> = args.iter().map(|_| None).chain(named.iter().map(|(k, _)| Some(k.as_str()))).collect();
        let values = args.iter().chain(named.iter().map(|(_, v)| v));
        let fits = |(v, p): (&Value, &Param)| p.types.iter().any(|t| self.fits(v, t, sig, true));
        place("", sig, &names).is_ok_and(|placed| values.zip(placed).all(fits))
    }

    /// Se `v` é um `t`. Um `int` serve onde se aceita um `float`, mas não é o que uma função `-> float` devolve.
    fn fits(&self, v: &Value, t: &Type, sig: &Sig, arg: bool) -> bool {
        let go = |v: &Value, t: &Type| self.fits(v, t, sig, arg);
        match (t, v) {
            (Type::Dyn, _) => true,
            (Type::Optional(_), Value::Nil) => true,
            (Type::Optional(t), v) => go(v, t),
            (Type::Named(n), v) if n == "function" => go(v, &Type::Func(Vec::new(), None)),
            (Type::Named(n), v) => {
                if sig.generics.contains(n) {
                    return true;
                }
                // O `T` de `list<T>`: um valor do tipo dos elementos, se ele for um só.
                if self.group.is_some_and(|g| g.generics.contains(n)) {
                    return true;
                }
                match (n.as_str(), v) {
                    ("int", Value::Int(_)) | ("float", Value::Float(_)) | ("bool", Value::Bool(_)) => true,
                    ("float", Value::Int(_)) => arg,
                    ("string", Value::Str(_)) | ("bytes", Value::Bytes(_)) | ("decimal", Value::Decimal(_)) | ("tuple", Value::Tuple(_)) => true,
                    (n, Value::Num(k, _)) => k.name() == n,
                    (n, Value::Object { type_name, .. }) => type_name.as_str() == n,
                    (n, Value::Struct { type_name, .. }) => type_name.as_str() == n,
                    _ => false,
                }
            }
            (Type::Applied(n, ts), Value::Result(ok, x)) if n == "Result" => {
                ts.get(usize::from(!ok)).is_none_or(|t| go(x, t))
            }
            (Type::Applied(n, ts), Value::Map(m)) if n == "map" => {
                ts.get(1).is_none_or(|t| m.borrow().iter().take(20).all(|(_, v)| go(v, t)))
            }
            (Type::Applied(n, _), v) => go(v, &Type::Named(n.clone())),
            (Type::List(t), Value::List(xs)) => xs.borrow().iter().take(20).all(|v| go(v, t)),
            (Type::Set(_), Value::Set(_)) | (Type::Chan(_), Value::Channel(_)) => true,
            (Type::Tuple(ts), Value::Nil) => ts.is_empty(),
            (Type::Tuple(ts), Value::Tuple(xs)) => ts.len() == xs.len() && ts.iter().zip(xs.iter()).all(|(t, v)| go(v, t)),
            (Type::Tensor(..), Value::Object { type_name, .. }) => type_name.as_str() == "Tensor",
            (Type::Func(..), v) => matches!(
                v,
                Value::Closure(_) | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_) | Value::EnumCtor { .. }
            ) || crate::num::callable(v).is_some(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::load_module;
    use crate::named::registered;
    use std::collections::{BTreeSet, HashMap};

    /// Onde está o despacho dos métodos de cada tipo: `(tipo, ficheiro, função)`.
    const METHODS: &[(&str, &str, &str)] = &[
        ("list", "eval.rs", "list_method"),
        ("map", "eval.rs", "map_method"),
        ("string", "eval.rs", "str_method"),
        ("set", "modules.rs", "set_method"),
        ("bytes", "bytes.rs", "method"),
        ("decimal", "decimal.rs", "method"),
        ("BytesBuilder", "bytes.rs", "builder_method"),
        ("BytesReader", "bytes.rs", "reader_method"),
        ("Deque", "ds.rs", "deque_method"),
        ("SealKey", "crypto.rs", "secret_method"),
        ("SharedSecret", "crypto.rs", "secret_method"),
        ("KemSecret", "crypto.rs", "kem_secret_method"),
        ("KemPublic", "crypto.rs", "kem_public_method"),
        ("SignSecret", "crypto.rs", "sign_secret_method"),
        ("VerifyKey", "crypto.rs", "verify_key_method"),
        ("Heap", "ds.rs", "heap_method"),
        ("Iter", "fp.rs", "iter_method"),
        ("FfiBuffer", "ffi.rs", "buffer_method"),
        ("FfiPtr", "ffi.rs", "ptr_method"),
        ("Duration", "modules.rs", "duration_method"),
        ("Timestamp", "modules.rs", "timestamp_method"),
        ("Router", "router.rs", "method"),
        ("Stopwatch", "modules.rs", "stopwatch_method"),
        ("Instant", "modules.rs", "instant_method"),
        ("Complex", "modules.rs", "complex_method"),
        ("Matrix", "modules.rs", "sci_method"),
        ("Error", "modules.rs", "error_method"),
        ("Context", "modules.rs", "ctx_method"),
        ("TcpStream", "modules.rs", "tcp_method"),
        ("TcpListener", "modules.rs", "tcp_listener_method"),
        ("UdpSocket", "modules.rs", "udp_method"),
        ("KvAttention", "modules.rs", "kvcache_method"),
        ("Image", "modules.rs", "image_method"),
        ("Args", "modules.rs", "args_method"),
        ("Regex", "modules.rs", "regex_method"),
        ("Rng", "modules.rs", "rng_method"),
        ("TcpTransport", "modules.rs", "transport_method"),
        ("Tensor", "modules.rs", "tensor_method_inner"),
        ("Frame", "modules.rs", "frame_dist_method"),
        ("Frame", "modules.rs", "frame_method_inner"),
        ("Lazy", "modules.rs", "lazy_method_inner"),
        ("Column", "modules.rs", "column_method_inner"),
        ("Column", "modules.rs", "column_func"),
        ("LazyColumn", "modules.rs", "column_func"),
        ("Rolling", "modules.rs", "rolling_method"),
        ("LazyRolling", "modules.rs", "rolling_method"),
        ("CharTokenizer", "modules.rs", "char_tok_method"),
        ("Bpe", "modules.rs", "bpe_method"),
        ("Task", "modules.rs", "task_method"),
        ("Queue", "modules.rs", "queue_method"),
        ("Spm", "modules.rs", "spm_method"),
        ("HfBpe", "modules.rs", "hf_bpe_method"),
        ("Llama", "modules.rs", "llama_method"),
        ("Gpt", "modules.rs", "gpt_method"),
        ("Classifier", "modules.rs", "classifier_method"),
        ("Prompt", "modules.rs", "prompt_method"),
        ("Dataset", "modules.rs", "dataset_method"),
        ("Loader", "modules.rs", "loader_method"),
        ("Plot", "modules.rs", "plot_method"),
        ("ChatSession", "modules.rs", "chat_session_method"),
        ("KnowledgeBase", "modules.rs", "kb_method"),
        ("RagChat", "modules.rs", "rag_chat_method"),
        ("Agent", "modules.rs", "agent_method"),
        ("Expectation", "modules.rs", "expect_method"),
        ("ProcessHandle", "modules.rs", "process_method"),
        ("Var", "modules.rs", "var_method"),
        ("Sgd", "optim.rs", "sgd_method"),
        ("Adam", "optim.rs", "adam_method"),
        ("AdamW", "optim.rs", "adam_method"),
        ("SqliteDb", "modules.rs", "sqlite_method"),
        ("PgConn", "modules.rs", "pgconn_method"),
        ("MyConn", "modules.rs", "myconn_method"),
    ];

    /// Os nomes que o `match` do método em `fn name` trata.
    fn arms(file: &str, name: &str) -> BTreeSet<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file);
        let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut lines = src.lines().skip_while(|l| {
            let l = l.trim_start_matches("pub(crate) ").trim_start_matches("pub(super) ");
            !(l.starts_with(&format!("fn {name}(")) || l.starts_with(&format!("fn {name}<")))
        });
        let mut out = BTreeSet::new();
        let mut depth: Option<usize> = None;
        let indent = |l: &str| l.len() - l.trim_start().len();
        for l in lines.by_ref().take_while(|l| *l != "}") {
            let t = l.trim_start();
            if depth.is_none() && ["match method {", "match name {", "match (method, args) {"].iter().any(|m| t.contains(m)) {
                depth = Some(indent(l) + 4);
                continue;
            }
            // Um braço: `"a" | "b" =>`, que pode continuar na linha de baixo com `| "c"`.
            if depth == Some(indent(l)) && ["\"", "| \"", "(\""].iter().any(|s| t.starts_with(s)) {
                let head = t.split("=>").next().unwrap_or(t).split(" if ").next().unwrap_or(t);
                let head = if t.starts_with('(') { head.split(',').next().unwrap_or(head) } else { head };
                out.extend(head.split('"').skip(1).step_by(2).map(str::to_string));
            }
        }
        out
    }

    #[test]
    fn cada_funcao_registada_tem_assinatura_e_vice_versa() {
        let mut wrong = Vec::new();
        let real: BTreeSet<(String, String)> = registered().into_iter().map(|(m, n, _)| (m, n)).collect();
        let declared: BTreeSet<(String, String)> = stdlib()
            .modules
            .iter()
            .flat_map(|(m, g)| g.fns.keys().chain(g.lets.keys()).map(move |n| (m.clone(), n.clone())))
            .collect();
        wrong.extend(real.difference(&declared).map(|(m, n)| format!("{m}.{n}: registered, but has no signature")));
        // Um módulo que esta compilação não traz (`sql` sem a feature) não conta.
        let has = |m: &str| load_module(m.split('.').next().unwrap_or(m)).is_some() || m == "builtins";
        wrong.extend(declared.difference(&real).filter(|(m, _)| has(m)).map(|(m, n)| format!("{m}.{n}: has a signature, but does not exist")));

        let mut real: HashMap<&str, BTreeSet<String>> = HashMap::new();
        for (ty, file, f) in METHODS {
            let found = arms(file, f);
            if found.is_empty() {
                wrong.push(format!("{file}: no methods found in `{f}`"));
            }
            real.entry(ty).or_default().extend(found);
        }
        for (ty, names) in &real {
            let sigs = stdlib().types.get(*ty);
            let missing = names.iter().filter(|n| !sigs.is_some_and(|g| g.fns.contains_key(*n)));
            wrong.extend(missing.map(|n| format!("type {ty}: method `{n}` has no signature")));
        }
        wrong.sort();
        assert!(wrong.is_empty(), "{} problems:\n{}", wrong.len(), wrong.join("\n"));
    }
}
