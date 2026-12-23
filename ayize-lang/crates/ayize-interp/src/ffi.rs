//! O módulo `ffi` da Ayize (AEP-0037 F1): `ffi.open` → `lib.fn` → uma função chamável.
//!
//! Só converte valores e escolhe códigos de erro. A autorização e a chamada vivem no `ayize-ffi`.
//! O que depende do sistema (a biblioteca não está autorizada, não existe, não tem a função) é um
//! `Err`, que o programa pode tratar; um argumento errado é um erro do programa, como em qualquer
//! função nativa.

use crate::codes::{err, Code};
use crate::value::{type_name, NativeClosure, Value};
use ayize_ffi::{Arg, Error, Func, Lib, Ret, Ty};
use std::collections::HashMap;
use std::rc::Rc;

/// O nome do tipo opaco de uma biblioteca aberta.
pub(crate) const LIB: &str = "FfiLib";

/// Os tipos (`ffi.i32`, …) são strings com o seu nome: imprimem-se, comparam-se e atravessam tarefas
/// sem um tipo novo na linguagem.
pub(crate) fn module() -> Value {
    let mut items: HashMap<String, Value> =
        Ty::ALL.iter().map(|t| (t.name().to_string(), Value::Str(Rc::new(t.name().to_string())))).collect();
    items.insert("open".to_string(), Value::NativeFn(open));
    Value::Module { name: Rc::new("ffi".to_string()), items: Rc::new(items) }
}

fn coded(e: Error) -> String {
    match e {
        Error::NotAllowed(m) => err(Code::E0614, format!("ffi: {m}")),
        Error::Load(m) | Error::Signature(m) => err(Code::E0615, format!("ffi: {m}")),
        Error::Arity(m) => err(Code::E0581, m),
        Error::Type(m) => err(Code::E0531, m),
        Error::Range(m) => err(Code::E0534, m),
    }
}

fn result(r: Result<Value, Error>) -> Value {
    match r {
        Ok(v) => Value::Result(true, Rc::new(v)),
        Err(e) => Value::Result(false, Rc::new(Value::Str(Rc::new(coded(e))))),
    }
}

/// `ffi.open(nome, {"concurrent": true}?)` → `Result<FfiLib>`.
fn open(args: &[Value]) -> Result<Value, String> {
    let (name, opts) = match args {
        [Value::Str(n)] => (n, None),
        [Value::Str(n), Value::Map(m)] => (n, Some(m)),
        [] => return Err(err(Code::E0533, "`ffi.open` is missing the library name")),
        [Value::Str(_), other] => {
            return Err(err(Code::E0531, format!("`ffi.open` options must be a map, got {}", type_name(other))))
        }
        [other] | [other, _] => {
            return Err(err(Code::E0531, format!("`ffi.open` expects a library name (string), got {}", type_name(other))))
        }
        _ => return Err(err(Code::E0581, format!("`ffi.open` expects 1 or 2 arguments, got {}", args.len()))),
    };
    let mut concurrent = false;
    if let Some(m) = opts {
        for (k, v) in m.borrow().iter() {
            match (k.as_str(), v) {
                ("concurrent", Value::Bool(b)) => concurrent = *b,
                ("concurrent", v) => {
                    return Err(err(Code::E0531, format!("`ffi.open`: `concurrent` must be a bool, got {}", type_name(v))))
                }
                _ => return Err(err(Code::E0534, format!("`ffi.open`: unknown option `{k}` (only `concurrent` exists)"))),
            }
        }
    }
    // Fora do escalonador: abrir lê o disco e corre os construtores da biblioteca.
    let lib = crate::conc::blocking(|| ayize_ffi::open(name, concurrent));
    Ok(result(lib.map(|l| Value::Object { type_name: Rc::new(LIB.to_string()), data: Rc::new(l) })))
}

fn ty(v: &Value) -> Result<Ty, String> {
    let Value::Str(s) = v else {
        return Err(err(Code::E0531, format!("`fn` types must be `ffi.` types (e.g. ffi.i32), got {}", type_name(v))));
    };
    Ty::parse(s).ok_or_else(|| {
        let all: Vec<&str> = Ty::ALL.iter().map(|t| t.name()).collect();
        err(Code::E0534, format!("`{s}` is not an FFI type (expected one of: {})", all.join(", ")))
    })
}

/// Os métodos de uma biblioteca: `lib.fn(nome, [tipos], retorno)` → `Result<função>`.
pub(crate) fn lib_method(lib: &Lib, method: &str, args: &[Value]) -> Result<Value, String> {
    if method != "fn" {
        return Err(err(Code::E0542, format!("{LIB} has no method `{method}`")));
    }
    let [name, types, ret] = args else {
        return Err(err(
            Code::E0581,
            format!("`fn` expects 3 arguments (name, [argument types], return type), got {}", args.len()),
        ));
    };
    let Value::Str(name) = name else {
        return Err(err(Code::E0531, format!("`fn` expects the function name (string), got {}", type_name(name))));
    };
    let Value::List(types) = types else {
        return Err(err(Code::E0531, format!("`fn` expects a list of argument types, got {}", type_name(types))));
    };
    let types = types.borrow().iter().map(ty).collect::<Result<Vec<_>, _>>()?;
    let ret = ty(ret)?;
    Ok(result(lib.func(name, &types, ret).map(callable)))
}

/// Uma função C como valor chamável. `fn_ptr: 0` diz ao `parallel.*` que não a pode copiar para outra
/// thread.
fn callable(f: Func) -> Value {
    let arity = f.arity() as i64;
    let thunk = Box::new(move |args: &[Value]| call(&f, args));
    Value::NativeClosure(Rc::new(NativeClosure { thunk, fn_ptr: 0, captures: Vec::new(), arity }))
}

fn call(f: &Func, args: &[Value]) -> Result<Value, String> {
    let args: Vec<Arg> = args
        .iter()
        .map(|v| match v {
            Value::Int(n) => Arg::Int(*n),
            Value::Float(x) => Arg::Float(*x),
            Value::Bool(b) => Arg::Bool(*b),
            Value::Str(s) => Arg::Str(s),
            other => Arg::Other(type_name(other)),
        })
        .collect();
    let ready = f.prepare(&args).map_err(coded)?;
    // Fora do escalonador: não sabemos quanto demora, e as outras tarefas não têm de esperar.
    let r = crate::conc::blocking(|| f.invoke(ready)).map_err(coded)?;
    Ok(match r {
        Ret::Int(n) => Value::Int(n),
        Ret::Float(x) => Value::Float(x),
        Ret::Bool(b) => Value::Bool(b),
        Ret::Str(Some(s)) => Value::Str(Rc::new(s)),
        Ret::Str(None) | Ret::Void => Value::Nil,
    })
}
