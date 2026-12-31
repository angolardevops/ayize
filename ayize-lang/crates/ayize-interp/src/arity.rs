//! Quantos argumentos aceita cada método embutido, num só sítio.
//!
//! PORQUÊ: cada método lê os argumentos de que precisa e não olha para os outros, por isso um a mais
//! desaparecia em silêncio: `[3, 1].max(f)` respondia sem chamar `f`, e `t.softmax(0)` ignorava o
//! eixo. Aqui só se recusam os que SOBRAM; os que faltam já dão erro no próprio método, que sabe
//! dizer o que falta. Um método sem entrada (desconhecido, ou `bytes`, que conta os seus) passa.

use crate::codes::{err, Code};
use crate::value::{type_name, Value};

fn list(method: &str) -> Option<usize> {
    Some(match method {
        "pop" | "first" | "last" | "reverse" | "sort" | "sort_desc" | "sum" | "min" | "max" | "mean" | "is_empty"
        | "unique" | "flatten" | "enumerate" | "clear" => 0,
        "push" | "contains" | "index_of" | "join" | "map" | "any" | "all" | "filter" | "find" | "position"
        | "count" | "sort_by" | "flat_map" | "try_map" | "group_by" | "partition" | "zip" | "take" | "drop"
        | "remove_at" | "extend" | "without" => 1,
        "get" | "reduce" | "slice" | "insert" | "with" => 2,
        _ => return None,
    })
}

fn set(method: &str) -> Option<usize> {
    Some(match method {
        "clear" | "is_empty" | "to_list" => 0,
        "add" | "remove" | "contains" | "union" | "inter" | "diff" | "with" | "without" => 1,
        _ => return None,
    })
}

fn map(method: &str) -> Option<usize> {
    Some(match method {
        "keys" | "values" | "entries" | "is_empty" => 0,
        "contains" | "remove" | "merge" | "without" | "with_all" => 1,
        "get" | "with" => 2,
        _ => return None,
    })
}

fn string(method: &str) -> Option<usize> {
    Some(match method {
        "to_bytes" | "bytes" | "upper" | "lower" | "trim" | "trim_start" | "trim_end" | "chars" | "to_int"
        | "to_float" | "to_decimal" | "is_empty" | "reverse" | "lines" | "capitalize" => 0,
        "contains" | "starts_with" | "ends_with" | "split" | "index_of" | "rfind" | "count" | "repeat" => 1,
        "replace" | "slice" | "pad_start" | "pad_end" => 2,
        _ => return None,
    })
}

fn decimal(method: &str) -> Option<usize> {
    Some(match method {
        "abs" | "sign" | "trunc" | "scale" | "to_float" | "to_int" => 0,
        "round" => 2,
        "mul" | "div" | "pow" => 3,
        _ => return None,
    })
}

fn result(method: &str) -> Option<usize> {
    Some(match method {
        "is_ok" | "is_err" => 0,
        "unwrap_or" | "map" | "and_then" | "map_err" => 1,
        _ => return None,
    })
}

fn iter(method: &str) -> Option<usize> {
    Some(match method {
        "enumerate" | "next" | "collect" | "to_list" | "count" | "first" => 0,
        "map" | "filter" | "take" | "skip" | "take_while" | "flat_map" | "try_map" | "zip" | "chain" | "find" | "any"
        | "all" => 1,
        "reduce" | "scan" => 2,
        _ => return None,
    })
}

fn tensor(method: &str) -> Option<usize> {
    Some(match method {
        "shape" | "to_list" | "exp" | "log" | "sqrt" | "abs" | "sin" | "cos" | "neg" | "var" | "std" | "ndim"
        | "transpose" | "relu" | "softmax" | "argmax" | "is_finite" | "dtype" => 0,
        "matmul" | "matmul_f16" | "matmul_bf16" | "to_frame" | "add" | "sub" | "mul" | "div" | "scale" | "pow"
        | "sum" | "mean" | "max" | "min" | "reshape" | "permute" | "bmm" | "dot" | "tril" | "triu" => 1,
        "matmul_parallel" => 2,
        "slice" => 3,
        _ => return None,
    })
}

/// Recusa argumentos a mais num método de um valor nativo.
#[inline]
pub(crate) fn check(recv: &Value, method: &str, args: &[Value]) -> Result<(), String> {
    if args.is_empty() {
        return Ok(()); // o caso comum: nada a mais
    }
    verdict(of(recv, method), method, args)
}

fn of(recv: &Value, method: &str) -> Option<usize> {
    match recv {
        Value::List(_) => list(method),
        Value::Str(_) => string(method),
        Value::Map(_) => map(method),
        Value::Set(_) => set(method),
        Value::Result(..) => result(method),
        Value::Decimal(_) => decimal(method),
        Value::Float(_) if method == "to_decimal" => Some(1),
        Value::Int(_) | Value::Num(..) if method == "to_decimal" => Some(usize::from(crate::num::as_int(recv).is_none())),
        _ => None,
    }
}

/// Se `method` é um método embutido de `recv`.
pub(crate) fn is_method(recv: &Value, method: &str) -> bool {
    of(recv, method).is_some()
}

/// O mesmo, para os objectos `Iter` e `Tensor`.
#[inline]
pub(crate) fn check_object(ty: &str, method: &str, args: &[Value]) -> Result<(), String> {
    if args.is_empty() {
        return Ok(());
    }
    let max = match ty {
        "Iter" => iter(method),
        "Tensor" => tensor(method),
        _ => None,
    };
    verdict(max, method, args)
}

#[inline]
fn verdict(max: Option<usize>, method: &str, args: &[Value]) -> Result<(), String> {
    match max {
        Some(max) if args.len() > max || matches!(args.last(), Some(Value::KwArgs(_))) => {
            Err(refusal(max, method, args))
        }
        _ => Ok(()),
    }
}

#[cold]
fn refusal(max: usize, method: &str, args: &[Value]) -> String {
    if let Some(Value::KwArgs(named)) = args.last() {
        let names: Vec<String> = named.iter().map(|(n, _)| format!("`{n}`")).collect();
        return err(Code::E0581, format!("`{method}` does not take named arguments ({})", names.join(", ")));
    }
    let takes = match max {
        0 => "no arguments".to_string(),
        1 => "at most 1 argument".to_string(),
        n => format!("at most {n} arguments"),
    };
    // Quem passa uma função a `sort`/`max` quer ordenar por uma chave: há um método para isso.
    let hint = match (method, args) {
        ("sort" | "sort_desc" | "min" | "max", [f]) if type_name(f) == "function" => {
            " — to order by a key, use `sort_by(f)`"
        }
        _ => "",
    };
    err(Code::E0581, format!("`{method}` takes {takes}, got {}{hint}", args.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Os nomes dos ramos (`"a" | "b" => …`, a 8 espaços) do `match` da função `name` em `src`.
    fn arms(src: &str, name: &str) -> Vec<String> {
        let from = src.find(&format!("fn {name}(")).expect("a função existe");
        let body = &src[from..];
        let body = &body[..body.find("\n}\n").expect("a função acaba")];
        let mut names = Vec::new();
        let mut open = String::new(); // um ramo pode ocupar várias linhas
        for l in body.lines() {
            let t = l.trim_start();
            let indent = l.len() - t.len();
            if (indent == 8 && t.starts_with('"')) || (!open.is_empty() && t.starts_with('|')) {
                open.push_str(t);
                if let Some((pat, _)) = open.split_once("=>") {
                    names.extend(pat.split('"').skip(1).step_by(2).map(String::from));
                    open.clear();
                }
            }
        }
        names
    }

    /// Um método novo sem entrada na tabela voltava a ignorar argumentos em silêncio.
    #[test]
    fn todos_os_metodos_estao_na_tabela() {
        let (eval, modules, fp) = (include_str!("eval.rs"), include_str!("modules.rs"), include_str!("fp.rs"));
        type Table = fn(&str) -> Option<usize>;
        let all: [(&str, &str, Table, usize); 7] = [
            (eval, "list_method", list, 35),
            (eval, "map_method", map, 7),
            (eval, "str_method", string, 25),
            (eval, "result_method", result, 6),
            (modules, "set_method", set, 9),
            (fp, "iter_method", iter, 15),
            (modules, "tensor_method_inner", tensor, 30),
        ];
        for (src, name, table, at_least) in all {
            let names = arms(src, name);
            assert!(names.len() >= at_least, "{name}: só encontrei {names:?}");
            let missing: Vec<_> = names.iter().filter(|m| table(m).is_none()).collect();
            assert!(missing.is_empty(), "{name}: sem entrada em arity.rs: {missing:?}");
        }
    }
}
