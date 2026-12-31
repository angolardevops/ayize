//! O módulo `ffi` da Ayize (AEP-0037): `ffi.open` → `lib.fn` → uma função chamável, e a memória que
//! atravessa a fronteira (`ffi.buffer`, `lib.handle`).
//!
//! Só converte valores e escolhe códigos de erro. A autorização e a chamada vivem no `ayize-ffi`.
//! O que depende do sistema (a biblioteca não está autorizada, não existe, não tem a função) é um
//! `Err`, que o programa pode tratar; um argumento errado é um erro do programa, como em qualquer
//! função nativa.

use crate::codes::{err, Code};
use crate::value::{type_name, NativeClosure, Value};
use ayize_ffi::{Arg, Buffer, Error, Func, Lib, Ptr, Ret, Ty};
use std::collections::HashMap;
use std::rc::Rc;

/// O nome do tipo opaco de uma biblioteca aberta.
pub(crate) const LIB: &str = "FfiLib";
/// O de um buffer que o C pode escrever.
pub(crate) const BUFFER: &str = "FfiBuffer";
/// O de um ponteiro do C.
pub(crate) const PTR: &str = "FfiPtr";

/// Os tipos (`ffi.i32`, …) são strings com o seu nome: imprimem-se, comparam-se e atravessam tarefas
/// sem um tipo novo na linguagem.
pub(crate) fn module() -> Value {
    let mut items: HashMap<String, Value> =
        Ty::ALL.iter().map(|t| (t.name().to_string(), Value::Str(Rc::new(t.name().to_string())))).collect();
    items.insert("open".to_string(), Value::NativeFn(open));
    items.insert("buffer".to_string(), Value::NativeFn(buffer));
    Value::Module { name: Rc::new("ffi".to_string()), items: Rc::new(items) }
}

/// O valor de `ffi.<name>` se for um tipo, para o compilador o tratar como constante.
pub fn type_constant(name: &str) -> Option<&'static str> {
    Ty::parse(name).map(Ty::name)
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

fn object<T: 'static>(name: &str, v: T) -> Value {
    Value::Object { type_name: Rc::new(name.to_string()), data: Rc::new(v) }
}

/// `ffi.buffer(n)` (a zero) ou `ffi.buffer(bytes)` (com esse conteúdo).
fn buffer(args: &[Value]) -> Result<Value, String> {
    let b = match args {
        [Value::Int(n)] => {
            let n = usize::try_from(*n)
                .map_err(|_| err(Code::E0534, format!("`ffi.buffer` size cannot be negative, got {n}")))?;
            Buffer::zeroed(n)
        }
        [Value::Bytes(b)] => Buffer::from_bytes(b),
        [other] => {
            return Err(err(Code::E0531, format!("`ffi.buffer` expects a size (int) or bytes, got {}", type_name(other))))
        }
        _ => return Err(err(Code::E0581, format!("`ffi.buffer` expects 1 argument, got {}", args.len()))),
    };
    b.map(|b| object(BUFFER, b)).map_err(coded)
}

/// `buf.len()`, `buf.bytes(n?)`, `buf.get(tipo, posição)`, `buf.set(tipo, posição, valor)`.
pub(crate) fn buffer_method(b: &Buffer, method: &str, args: &[Value]) -> Result<Value, String> {
    let at = |v: &Value| match v {
        Value::Int(n) => usize::try_from(*n)
            .map_err(|_| err(Code::E0534, format!("`{method}`: a position cannot be negative, got {n}"))),
        v => Err(err(Code::E0531, format!("`{method}` expects a position (int), got {}", type_name(v)))),
    };
    match (method, args) {
        ("len", []) => Ok(Value::Int(b.len() as i64)),
        ("bytes", []) => b.bytes(None).map(crate::bytes::value).map_err(coded),
        ("bytes", [n]) => b.bytes(Some(at(n)?)).map(crate::bytes::value).map_err(coded),
        ("get", [t, i]) => b.get(ty(t)?, at(i)?).map(value).map_err(coded),
        ("set", [t, i, v]) => b.set(ty(t)?, at(i)?, &arg(v)).map(|()| Value::Nil).map_err(coded),
        ("len" | "bytes" | "get" | "set", _) => {
            Err(err(Code::E0581, format!("wrong number of arguments to `{method}`: got {}", args.len())))
        }
        _ => Err(err(Code::E0542, format!("{BUFFER} has no method `{method}`"))),
    }
}

/// `p.close()` — corre já o destrutor.
pub(crate) fn ptr_method(p: &Ptr, method: &str, args: &[Value]) -> Result<Value, String> {
    match (method, args) {
        ("close", []) => crate::conc::blocking(|| p.close()).map(|()| Value::Nil).map_err(coded),
        ("close", _) => Err(err(Code::E0581, format!("`close` takes no arguments, got {}", args.len()))),
        _ => Err(err(Code::E0542, format!("{PTR} has no method `{method}`"))),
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
    Ok(result(lib.map(|l| object(LIB, l))))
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

/// `lib.handle(p, "nome_do_free")` → `Result<ponteiro>`: o MESMO ponteiro, agora com destrutor. Um nulo é
/// `Err`, para que `lib.handle(novo(), "free")?` trate a falha de quem o criou.
fn handle(lib: &Lib, args: &[Value]) -> Result<Value, String> {
    let (p, free) = match args {
        [p, Value::Str(free)] => (p, free),
        [_, other] => {
            return Err(err(Code::E0531, format!("`handle` expects the destructor's name (string), got {}", type_name(other))))
        }
        _ => {
            return Err(err(Code::E0581, format!("`handle` expects 2 arguments (pointer, destructor name), got {}", args.len())))
        }
    };
    if let Some(e) = moved(p) {
        return Err(e);
    }
    match arg(p) {
        Arg::Ptr(raw) => match lib.own(raw, free) {
            // Já ter destrutor é um erro do programa: seriam dois `free` da mesma memória.
            Err(e @ Error::Range(_)) => Err(coded(e)),
            r => Ok(result(r.map(|()| p.clone()))),
        },
        Arg::Nil => Ok(result(Err(Error::Load(format!("`handle` got a null pointer (`{free}` was not attached)"))))),
        _ => Err(err(Code::E0531, format!("`handle` expects a pointer, got {}", type_name(p)))),
    }
}

/// Os métodos de uma biblioteca: `lib.fn(nome, [tipos], retorno)` → `Result<função>`, e [`handle`].
pub(crate) fn lib_method(lib: &Lib, method: &str, args: &[Value]) -> Result<Value, String> {
    if method == "handle" {
        return handle(lib, args);
    }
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
    Value::NativeClosure(Rc::new(NativeClosure { thunk, fn_ptr: 0, captures: Vec::new(), arity, held: None }))
}

/// O erro de usar um ponteiro que já é de outra tarefa.
fn moved(v: &Value) -> Option<String> {
    match v {
        Value::Object { data, .. } => crate::crossing::moved_object(data),
        _ => None,
    }
}

fn arg(v: &Value) -> Arg<'_> {
    match v {
        Value::Int(n) => Arg::Int(*n),
        Value::Float(x) => Arg::Float(*x),
        Value::Bool(b) => Arg::Bool(*b),
        Value::Str(s) => Arg::Str(s),
        Value::Bytes(b) => Arg::Bytes(b),
        Value::Nil => Arg::Nil,
        Value::Object { data, type_name } => {
            if let Some(b) = data.downcast_ref::<Buffer>() {
                Arg::Buffer(b)
            } else if let Some(p) = data.downcast_ref::<Ptr>() {
                Arg::Ptr(p)
            } else {
                Arg::Other(type_name)
            }
        }
        other => Arg::Other(type_name(other)),
    }
}

fn call(f: &Func, args: &[Value]) -> Result<Value, String> {
    for a in args {
        if let Some(e) = moved(a) {
            return Err(e);
        }
    }
    let args: Vec<Arg> = args.iter().map(arg).collect();
    let ready = f.prepare(&args).map_err(coded)?;
    // Fora do escalonador: não sabemos quanto demora, e as outras tarefas não têm de esperar.
    crate::conc::blocking(|| f.invoke(ready)).map(value).map_err(coded)
}

fn value(r: Ret) -> Value {
    match r {
        Ret::Int(n) => Value::Int(n),
        Ret::Float(x) => Value::Float(x),
        Ret::Bool(b) => Value::Bool(b),
        Ret::Str(Some(s)) => Value::Str(Rc::new(s)),
        Ret::Ptr(Some(p)) => object(PTR, p),
        Ret::Str(None) | Ret::Ptr(None) | Ret::Void => Value::Nil,
    }
}
