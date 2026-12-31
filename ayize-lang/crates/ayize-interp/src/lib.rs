//! Interpretador da Ayize: motor de bytecode (Parte 8).
// Sem threads nem corrotinas (AEP-0034, Fase 3), o que só elas usam não tem quem o chame.
#![cfg_attr(target_family = "wasm", allow(dead_code))]
use crate::codes::{err, Code};

pub mod codes;
pub(crate) mod named;
pub(crate) mod num;
#[cfg(debug_assertions)]
pub(crate) mod sigcheck;
mod arity;
mod assertions;
pub mod bytes;
pub mod conc;
mod crossing;
pub(crate) mod ds;
mod crypto;
pub(crate) mod decimal;
pub mod env;
pub mod gc;
pub mod bench;
pub mod items;
pub mod mem;
pub mod eval;
#[cfg_attr(target_family = "wasm", path = "green_none.rs")]
mod green;
mod ffi;
pub use ffi::type_constant as ffi_type_name;
pub(crate) mod fp;
#[cfg_attr(target_family = "wasm", path = "http_reactor_none.rs")]
pub(crate) mod http_reactor;
pub(crate) mod http_serve;
pub(crate) mod router;
mod model;
mod modeltest;
pub mod modules;
pub mod parallel;
mod optim;
mod params;
mod pprof;
pub mod profile;
pub mod queue;
mod ready;
pub mod sources;
pub mod sched;
pub(crate) mod stats;
mod turn;
pub mod trace;
pub mod task_ctx;
mod testrun;
pub mod timing;
mod train;
mod weights;
pub(crate) mod typing;
pub(crate) mod typed_json;
mod tensor_index;
pub mod vm;
pub mod value;
pub mod debug;

pub use env::{assign, child, global, lookup, Env};
pub use eval::{call, Control, RunError, RuntimeError};
pub use vm::eval_expr;
pub use value::Value;

use ayize_parser::Parser;
use std::rc::Rc;

/// Função nativa `print(...)`: escreve os argumentos no stdout, separados por espaço.
fn ayize_print(args: &[Value]) -> Value {
    let parts: Vec<String> = args.iter().map(value::display).collect();
    println!("{}", parts.join(" "));
    Value::Nil
}

/// `Ok(v)` / `Err(e)` — construtores de Result (erros como valores).
fn ayize_ok(args: &[Value]) -> Value {
    Value::Result(true, Rc::new(args.first().cloned().unwrap_or(Value::Nil)))
}
fn ayize_err(args: &[Value]) -> Value {
    Value::Result(false, Rc::new(args.first().cloned().unwrap_or(Value::Nil)))
}
/// `is_ok(r)` / `is_err(r)` — predicados sobre um Result.
fn ayize_is_ok(args: &[Value]) -> Value {
    Value::Bool(matches!(args.first(), Some(Value::Result(true, _))))
}
fn ayize_is_err(args: &[Value]) -> Value {
    Value::Bool(matches!(args.first(), Some(Value::Result(false, _))))
}
/// `unwrap_or(r, default)` — o valor de `Ok`, ou `default` se for `Err`.
/// Estrito (auditoria 2026-12): um 1.º argumento que NÃO é um Result era tratado
/// como `Err` e devolvia o default em silêncio (`unwrap_or(5, 0)` → 0), e o default
/// em falta virava `nil`. Agora ambos são erros explícitos.
fn ayize_unwrap_or(args: &[Value]) -> Result<Value, String> {
    let default = || {
        args.get(1).cloned().ok_or_else(|| err(Code::E0533, "unwrap_or(r, default) is missing the default value"))
    };
    match args.first() {
        Some(Value::Result(true, v)) => {
            default()?;
            Ok((**v).clone())
        }
        Some(Value::Result(false, _)) => default(),
        Some(other) => Err(format!(
            "{}: unwrap_or expects a Result (Ok/Err) as its first argument, got {}",
            Code::E0531.as_str(),
            value::type_name(other)
        )),
        None => Err(err(Code::E0533, "unwrap_or(r, default) is missing its arguments")),
    }
}

/// Regista os nativos embutidos no environment global. Os nomes têm de constar
/// dos BUILTINS do `ayize-sema` (senão a análise reporta-os como fora de scope).
/// Builtins que ficam SEMPRE no token do escalonador, mesmo sobre dados grandes: os O(1)
/// (`len` de uma lista, `unwrap_or`, `assert`) — que num ciclo seriam um ponto de troca de
/// tarefa por chamada — e os de concorrência (`close`, `recv_ok`), que precisam do token.
pub(crate) type NativeFnPtr = fn(&[Value]) -> Result<Value, String>;

pub(crate) fn is_token_bound_builtin(f: NativeFnPtr) -> bool {
    let bound: [NativeFnPtr; 9] = [
        ayize_len,
        ayize_unwrap_or,
        assertions::assert,
        assertions::assert_eq,
        assertions::assert_ne,
        assertions::assert_err,
        assertions::assert_close,
        ayize_close,
        ayize_recv_ok,
    ];
    bound.iter().any(|b| std::ptr::fn_addr_eq(*b, f))
}

/// Se `f` é o `assert` embutido.
pub(crate) fn is_assert(f: NativeFnPtr) -> bool {
    std::ptr::fn_addr_eq(f, assertions::assert as NativeFnPtr)
}

/// Os builtins (`print`, `Ok`, `len`, …): o último escopo de todos os `lookup`.
///
/// PORQUÊ uma tabela e não entradas no env global: cada tarefa `spawn` constrói o seu
/// env, e ~16 entradas de `HashMap` (com a `String` de cada nome) eram ~2,8 KiB por
/// tarefa viva (AEP-0029: 100 000 tarefas). Os valores são ponteiros para funções
/// nativas, por isso servi-los daqui não aloca nada. Um nome definido no programa
/// (um `fn print`, ou o `reflect` que `define_program_into` regista) sombreia-os como
/// antes, porque o env é sempre consultado primeiro.
pub(crate) fn builtin(name: &str) -> Option<Value> {
    Some(match name {
        "print" => Value::Native(ayize_print),
        "Ok" => Value::Native(ayize_ok),
        "Err" => Value::Native(ayize_err),
        "is_ok" => Value::Native(ayize_is_ok),
        "is_err" => Value::Native(ayize_is_err),
        "unwrap_or" => Value::NativeFn(ayize_unwrap_or),
        "assert" => Value::NativeFn(assertions::assert), // falha o teste/programa se falso
        "assert_eq" => Value::NativeFn(assertions::assert_eq),
        "assert_ne" => Value::NativeFn(assertions::assert_ne),
        "assert_err" => Value::NativeFn(assertions::assert_err),
        "assert_close" => Value::NativeFn(assertions::assert_close),
        "len" => Value::NativeFn(ayize_len), // tamanho de lista/string/tuplo/mapa
        "str" => Value::NativeFn(ayize_str), // qualquer valor → a sua string de display
        "bytes" => Value::NativeFn(ayize_bytes), // string → lista de bytes UTF-8
        "from_bytes" => Value::NativeFn(ayize_from_bytes), // lista de bytes UTF-8 → string (Result)
        "close" => Value::NativeFn(ayize_close), // fecha um canal de concorrência
        "recv_ok" => Value::NativeFn(ayize_recv_ok), // recv honesto: (valor, ok)
        "reflect" => Value::NativeFn(reflect_builtin),
        "__reflect__" => Value::NativeFn(reflect_builtin),
        _ => return num::conversion(name), // `u8(x)`, `int(x)`
    })
}

// Reflexão: servida pela tabela de builtins (e não por define_program_into) para que a sema
// a conheça via BUILTINS e `ayize check` não reporte E0426 para reflect(T).
// Este é o FALLBACK sem programa registado (env nu): devolve um TypeInfo com
// listas vazias — honesto (não há tipos declarados neste contexto). Quando um
// programa corre, define_program_into sobrepõe com a versão que conhece os
// types/structs/impl reais.
fn reflect_builtin(args: &[Value]) -> Result<Value, String> {
    let type_name = match args.first() {
        Some(Value::Str(s)) => s.as_ref().clone(),
        Some(Value::Struct { type_name, .. }) => type_name.as_ref().clone(),
        Some(Value::Enum { enum_name, .. }) => enum_name.as_ref().clone(),
        Some(other) => crate::value::type_name(other).to_string(),
        None => return Err(crate::codes::err(crate::codes::Code::E0533,
            "reflect: expects a type or value")),
    };
    Ok(type_info_value(&type_name, Vec::new(), Vec::new(), Vec::new()))
}

/// O valor `TypeInfo { name, fields, methods }` devolvido por `reflect(T)` —
/// reflexão REAL sobre o programa (nada de strings-placebo: a doc promete
/// introspecção e é isto que entrega).
fn type_info_value(name: &str, fields: Vec<String>, methods: Vec<String>, properties: Vec<String>) -> Value {
    let list = |v: Vec<String>| {
        Value::list(
            v.into_iter().map(|s| Value::Str(Rc::new(s))).collect(),
        )
    };
    let mut m = std::collections::HashMap::new();
    m.insert("name".to_string(), Value::Str(Rc::new(name.to_string())));
    m.insert("fields".to_string(), list(fields));
    m.insert("methods".to_string(), list(methods));
    // As propriedades vêm à parte: não são campos (não estão no literal) nem métodos
    // (não se chamam com `()`).
    m.insert("properties".to_string(), list(properties));
    Value::Struct {
        type_name: Rc::new("TypeInfo".to_string()),
        fields: Rc::new(std::cell::RefCell::new(m)),
    }
}

/// Os `impl` de cada tipo, pela ordem de fonte (os tipos pela ordem do 1.º `impl`).
///
/// PORQUÊ: procurar os `impl` de um tipo percorrendo todos era quadrático no número de
/// tipos, e corria em cada `spawn` (cada tarefa constrói o seu env): com 50 `struct` e os
/// seus `impl`, ~2500 comparações de nomes por tarefa.
struct ImplIndex<'a> {
    prog: &'a ayize_parser::ast::Program,
    order: Vec<&'a str>,
    by_type: std::collections::HashMap<&'a str, Vec<&'a ayize_parser::ast::ImplBlock>>,
}

impl<'a> ImplIndex<'a> {
    fn new(prog: &'a ayize_parser::ast::Program) -> Self {
        let mut idx = ImplIndex { prog, order: Vec::new(), by_type: std::collections::HashMap::new() };
        for b in &prog.impl_blocks {
            let blocks = idx.by_type.entry(b.for_type.as_str()).or_default();
            if blocks.is_empty() {
                idx.order.push(&b.for_type);
            }
            blocks.push(b);
        }
        idx
    }

    fn of(&self, ty: &str) -> &[&'a ayize_parser::ast::ImplBlock] {
        self.by_type.get(ty).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Os nomes das propriedades (`@property`) de `ty`, pela ordem de declaração.
fn property_names(impls: &ImplIndex, ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    for blk in impls.of(ty) {
        for (i, m) in blk.methods.iter().enumerate() {
            if blk.kind(i) == ayize_parser::ast::MethodKind::Getter && !out.contains(&m.name) {
                out.push(m.name.clone());
            }
        }
    }
    out
}

/// Valida as propriedades de cada tipo (E0611): um getter por nome, no máximo um
/// setter e só com getter, e nenhum campo ou método normal com o mesmo nome (o acesso
/// `x.nome` tem de ter um único significado).
fn check_properties(prog: &ayize_parser::ast::Program, impls: &ImplIndex) -> Result<(), String> {
    use ayize_parser::ast::MethodKind;
    let e = |msg: String| Err(err(Code::E0611, msg));
    // Ordem de fonte: o 1.º erro é sempre o mesmo.
    for &ty in &impls.order {
        let mut getters: Vec<&str> = Vec::new();
        let mut setters: Vec<&str> = Vec::new();
        let mut plain: Vec<&str> = Vec::new();
        for blk in impls.of(ty) {
            for (i, m) in blk.methods.iter().enumerate() {
                let (list, what) = match blk.kind(i) {
                    MethodKind::Getter => (&mut getters, "@property"),
                    MethodKind::Setter => (&mut setters, "@setter"),
                    MethodKind::Plain => {
                        plain.push(&m.name);
                        continue;
                    }
                };
                if list.contains(&m.name.as_str()) {
                    return e(format!("`{ty}.{}` has two `{what}` declarations", m.name));
                }
                list.push(&m.name);
            }
        }
        if getters.is_empty() && setters.is_empty() {
            continue;
        }
        let inline: Vec<&str> = prog
            .types
            .iter()
            .filter(|t| t.name == ty)
            .flat_map(|t| t.methods.iter().map(|m| m.name.as_str()))
            .collect();
        let fields: Vec<&str> = prog
            .structs
            .iter()
            .filter(|s| s.name == ty)
            .flat_map(|s| s.fields.iter().map(|f| f.name.as_str()))
            .chain(prog.types.iter().filter(|t| t.name == ty).flat_map(|t| t.fields.iter().map(|f| f.name.as_str())))
            .collect();
        for s in &setters {
            if !getters.contains(s) {
                return e(format!(
                    "`@setter fn {s}` in `{ty}` has no matching `@property fn {s}(self)` — a property is read first"
                ));
            }
        }
        for g in &getters {
            if fields.contains(g) {
                return e(format!("`{ty}.{g}` is both a field and a `@property` — rename one of them"));
            }
            if plain.contains(g) || inline.contains(g) {
                return e(format!("`{ty}.{g}` is both a method and a `@property` — rename one of them"));
            }
        }
    }
    Ok(())
}

/// `close(c)` — fecha um canal: os `recv` pendentes/futuros devolvem `nil`; `send`
/// num canal fechado é erro (`E0572`).
fn ayize_close(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(c) => {
            conc::close(c)?;
            Ok(Value::Nil)
        }
        None => Err(err(Code::E0577, "close expects a channel argument")),
    }
}

/// `recv_ok(c)` → `(valor, ok)`: a forma **honesta** (estilo comma-ok do Go) de
/// receber. `ok == false` significa "canal fechado", distinguindo-o sem ambiguidade
/// de um `nil` recebido como valor (que `<- c` sozinho não consegue distinguir).
fn ayize_recv_ok(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(c) => match conc::recv_opt(c)? {
            Some(v) => Ok(Value::Tuple(Rc::new(vec![v, Value::Bool(true)]))),
            None => Ok(Value::Tuple(Rc::new(vec![Value::Nil, Value::Bool(false)]))),
        },
        None => Err(err(Code::E0582, "recv_ok expects a channel argument")),
    }
}

/// `len(x)` — número de elementos de uma lista/tuplo/mapa, ou de caracteres de uma string.
/// Erro (E0545) noutros tipos: nada de "tamanho" silencioso.
/// `str(x)` — qualquer valor → a sua representação de display (a mesma da interpolação).
fn ayize_str(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(v) => Ok(Value::Str(std::rc::Rc::new(value::display(v)))),
        None => Err(err(Code::E0545, "str is missing an argument")),
    }
}

/// `bytes(s)` — string → lista de bytes UTF-8 (para hash/crypto/net).
fn ayize_bytes(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(Value::Str(s)) => Ok(Value::list(
            s.bytes().map(|b| Value::Int(b as i64)).collect(),
        )),
        Some(other) => Err(format!("{}: bytes expects a string, got {}", Code::E0545.as_str(), value::type_name(other))),
        None => Err(err(Code::E0545, "bytes is missing an argument")),
    }
}

/// `from_bytes(list)` — lista de bytes (0–255) → string UTF-8 (Result; usa `?`).
fn ayize_from_bytes(args: &[Value]) -> Result<Value, String> {
    let xs = match args.first() {
        Some(Value::List(xs)) => xs,
        Some(Value::Bytes(b)) => return bytes::method(b, "to_str", &[]),
        Some(other) => return Err(format!("{}: from_bytes expects bytes or a byte list, got {}", Code::E0545.as_str(), value::type_name(other))),
        None => return Err(err(Code::E0545, "from_bytes is missing an argument")),
    };
    let mut bytes = Vec::with_capacity(xs.borrow().len());
    for v in xs.borrow().iter() {
        match v {
            Value::Int(n) if (0..=255).contains(n) => bytes.push(*n as u8),
            Value::Num(ayize_parser::num::NumKind::U8, n) => bytes.push(*n as u8),
            _ => return Ok(Value::Result(false, std::rc::Rc::new(Value::Str(std::rc::Rc::new("from_bytes: values must be bytes 0-255".into()))))),
        }
    }
    Ok(match String::from_utf8(bytes) {
        Ok(s) => Value::Result(true, std::rc::Rc::new(Value::Str(std::rc::Rc::new(s)))),
        Err(_) => Value::Result(false, std::rc::Rc::new(Value::Str(std::rc::Rc::new("from_bytes: not valid UTF-8".into())))),
    })
}

fn ayize_len(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(Value::List(xs)) => Ok(Value::Int(xs.borrow().len() as i64)),
        Some(Value::Tuple(xs)) => Ok(Value::Int(xs.len() as i64)),
        Some(Value::Str(s)) => Ok(Value::Int(s.chars().count() as i64)),
        Some(Value::Bytes(b)) => Ok(Value::Int(b.len() as i64)),
        Some(Value::Map(m)) => Ok(Value::Int(m.borrow().len() as i64)),
        Some(Value::Set(s)) => Ok(Value::Int(s.borrow().len() as i64)),
        Some(other) => Err(format!("{}: len expects a list, string, bytes, tuple, map or set, got {}", Code::E0545.as_str(),
            value::type_name(other)
        )),
        None => Err(err(Code::E0545, "len is missing an argument")),
    }
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Faz o parse de uma string para um `Program`, com erro legível (linha:coluna).
///
/// Usa **modo script** (`parse_script`): statements de topo-nível (fora de `fn`)
/// são automaticamente envolvidos num `fn main() { ... }` sintético, exactamente
/// como o Python. Um ficheiro com `fn main()` explícito funciona como antes.
pub(crate) fn parse_src(src: &str) -> Result<ayize_parser::ast::Program, String> {
    parse_named(src, "<source>")
}

/// Como [`parse_src`], com o nome do ficheiro que aparece no erro.
fn parse_named(src: &str, file: &str) -> Result<ayize_parser::ast::Program, String> {
    let toks = ayize_lexer::tokenize(src).map_err(|e| {
        let ctx = ayize_lexer::fmt_source_context(src, e.span.start, e.span.end, file);
        format!("{ctx}\nLexError: {}", e.message())
    })?;
    Parser::new(toks)
        .with_src(src)
        .parse_script()
        .map_err(|e| {
            let ctx = ayize_lexer::fmt_source_context(src, e.span.start, e.span.end, file);
            let msg = ayize_lexer::improve_parse_msg(&e.msg);
            format!("{ctx}\nSyntaxError: {msg}")
        })
}

/// Define os `import`s, funções e métodos de um `prog` num environment. `base`, se
/// presente, é a directoria para resolver imports de **ficheiros `.az` do utilizador**
/// (não-stdlib); `visited` são os módulos que se estão a carregar, do primeiro ao actual, e
/// deteta importações circulares.
/// Corre `f` no contexto em que o programa de `lz` foi carregado (o módulo e o ficheiro):
/// o que construir um nome no primeiro uso precisa para dar o mesmo que a construção
/// imediata. Os nomes de tipo (`lz.names()`) só se calculam dentro deste contexto.
fn with_lazy_ctx<T>(lz: &env::LazyGlobal, f: impl FnOnce(&env::LazyGlobal) -> T) -> T {
    let run = || f(lz);
    let run = || match &lz.module {
        Some(m) => typing::with_module(m, run),
        None => run(),
    };
    match &lz.file {
        Some(p) => debug::with_loading_file(p, run),
        None => run(),
    }
}

/// A função de topo `f`, construída no primeiro uso (ver [`env::defers_fn`]).
pub(crate) fn lazy_fn(lz: &env::LazyGlobal, env: &Env, f: &ayize_parser::ast::Function) -> Value {
    with_lazy_ctx(lz, |lz| fn_closure(f, env, || lz.names().with_type_params_rc(&f.type_params)))
}

/// O método `ty#key` (`key` = o nome, ou `@get:`/`@set:` + o nome de uma propriedade),
/// construído no primeiro uso. Procura-se pela ordem inversa da construção imediata, que
/// define os métodos de cada `type` e depois os dos `impl`, e em que o último ganha.
pub(crate) fn lazy_method(lz: &env::LazyGlobal, env: &Env, ty: &str, key: &str) -> Option<Value> {
    let prog = &lz.prog;
    for blk in prog.impl_blocks.iter().rev().filter(|b| b.for_type == ty) {
        if let Some((_, m)) = blk.methods.iter().enumerate().rev().find(|(i, m)| method_key(blk, *i, m) == key) {
            return Some(with_lazy_ctx(lz, |lz| {
                let ctx = || lz.names().with_type_params_rc(&impl_type_params(prog, blk)).with_type_params_rc(&m.type_params);
                fn_closure_named(&format!("{}.{}", blk.for_type, m.name), m, env, ctx)
            }));
        }
    }
    let t = prog.types.iter().rev().find(|t| t.name == ty)?;
    let m = t.methods.iter().rfind(|m| m.name == key)?;
    Some(with_lazy_ctx(lz, |lz| fn_closure_named(&format!("{}.{}", t.name, m.name), m, env, || lz.names())))
}

/// A chave de env do método `i` de `blk` (sem o `Tipo#`): o nome; ou, numa propriedade,
/// `@get:` / `@set:` + o nome (o acesso a campos só os procura quando o campo falta).
fn method_key(blk: &ayize_parser::ast::ImplBlock, i: usize, m: &ayize_parser::ast::Function) -> String {
    match blk.kind(i) {
        ayize_parser::ast::MethodKind::Plain => m.name.clone(),
        ayize_parser::ast::MethodKind::Getter => format!("@get:{}", m.name),
        ayize_parser::ast::MethodKind::Setter => format!("@set:{}", m.name),
    }
}

/// Os parâmetros de tipo de `impl Caixa<T>`: os `T` herdam os bounds declarados no
/// `struct Caixa<T: ..>`.
fn impl_type_params(prog: &ayize_parser::ast::Program, blk: &ayize_parser::ast::ImplBlock) -> Vec<ayize_parser::ast::TypeParam> {
    let decl_tps = prog.structs.iter().find(|s| s.name == blk.for_type).map(|s| &s.type_params);
    blk.type_params
        .iter()
        .map(|tp| match decl_tps.and_then(|d| d.iter().find(|d| d.name == tp.name)) {
            Some(d) if tp.bounds.is_empty() => d.clone(),
            _ => tp.clone(),
        })
        .collect()
}

/// A closure da função de topo `f` sobre o env global `env`, com as anotações
/// registadas no contexto de nomes que `ctx` dá (já com os parâmetros de tipo de `f`;
/// só se pede se `f` tiver anotações).
fn fn_closure<C: std::ops::Deref<Target = typing::NameCtx>>(
    f: &ayize_parser::ast::Function,
    env: &Env,
    ctx: impl Fn() -> C,
) -> Value {
    fn_closure_named(&f.name, f, env, ctx)
}

/// O mesmo para um método, com o nome `Tipo.metodo` (o das mensagens de erro).
fn fn_closure_named<C: std::ops::Deref<Target = typing::NameCtx>>(
    name: &str,
    f: &ayize_parser::ast::Function,
    env: &Env,
    ctx: impl Fn() -> C,
) -> Value {
    let params = f.params.iter().map(|p| p.name).collect();
    let body = f.body.clone();
    debug::register_body(&body);
    let sig = typing::sig_for(name, &f.params, f.ret.as_ref(), &ctx);
    typing::register_body(&body, &ctx);
    Value::Closure(Rc::new(value::Closure { name: Rc::from(name), params, body, env: env.clone(), sig, code: Default::default() }))
}

/// Um `type` ou um `struct` declarado.
#[derive(Clone, Copy)]
enum Decl<'a> {
    Type(&'a ayize_parser::ast::TypeDecl),
    Struct(&'a ayize_parser::ast::StructDecl),
}

/// O registo de um tipo declarado: os campos com a verificação do tipo de cada um, os
/// métodos normais (os do `type` e os dos `impl`), as propriedades e o env do módulo.
fn decl_type_info(d: Decl, impls: &ImplIndex, tctx: &typing::NameCtx, env: &Env) -> typing::TypeInfo {
    let (name, fields, tps, inline): (&str, _, &[ayize_parser::ast::TypeParam], &[ayize_parser::ast::Function]) = match d {
        Decl::Type(t) => (&t.name, &t.fields, &[], &t.methods),
        Decl::Struct(s) => (&s.name, &s.fields, &s.type_params, &[]),
    };
    let ctx = tctx.with_type_params(tps);
    let shapes = fields.iter().map(|f| f.ty.as_ref().map(|t| ctx.shape(t)).unwrap_or(typing::Shape::Any)).collect();
    let fields = fields
        .iter()
        .map(|f| (f.name.clone(), f.ty.as_ref().map(|t| ctx.resolve(t)).unwrap_or(typing::Check::Any)))
        .collect();
    let all = || inline.iter().chain(impls.of(name).iter().flat_map(|blk| blk.plain_methods()));
    let methods = all().map(|m| (m.name.clone(), m.params.len().saturating_sub(1))).collect();
    let pure = all().filter(|m| impls.prog.is_pure(m)).map(|m| m.name.clone()).collect();
    typing::TypeInfo { bare: name.to_string(), env: env.clone(), fields, methods, pure, properties: property_names(impls, name), shapes }
}

/// O registo de um `enum` declarado: a forma dos campos de cada variante (AEP-0050).
fn enum_decl_info(e: &ayize_parser::ast::EnumDecl, tctx: &typing::NameCtx) -> typing::EnumInfo {
    let ctx = tctx.with_type_params(&e.type_params);
    typing::EnumInfo {
        variants: e.variants.iter().map(|v| (v.name.clone(), v.fields.iter().map(|t| ctx.shape(t)).collect())).collect(),
    }
}

/// Se o nome do `enum` `e` fica em escopo como valor (`json.parse(s, Forma)`, `reflect(Forma)`):
/// não, quando uma variante ou um `struct`/`type` tem o mesmo nome, que ganham.
fn enum_name_is_value(prog: &ayize_parser::ast::Program, e: &ayize_parser::ast::EnumDecl) -> bool {
    !prog.enums.iter().any(|x| x.variants.iter().any(|v| v.name == e.name))
        && !prog.structs.iter().any(|s| s.name == e.name)
        && !prog.types.iter().any(|t| t.name == e.name)
}

/// O `enum` `qualified` do programa de `lz`, registado no primeiro pedido (ver `typing::enum_info`).
pub(crate) fn lazy_enum_info(lz: &env::LazyGlobal, qualified: &str) -> Option<typing::EnumInfo> {
    let bare = match &lz.module {
        Some(m) => qualified.strip_prefix(m.as_str())?.strip_prefix('.')?,
        None => qualified,
    };
    let e = lz.prog.enums.iter().rfind(|e| e.name == bare)?;
    Some(with_lazy_ctx(lz, |lz| enum_decl_info(e, &lz.names())))
}

/// O tipo `qualified` (`P`, ou `lib.P` no módulo `lib`) do programa de `lz`, registado
/// no primeiro pedido (ver `typing::type_info`). Um `struct` ganha a um `type` homónimo,
/// como na construção imediata (que regista os `struct` depois).
pub(crate) fn lazy_type_info(lz: &env::LazyGlobal, env: &Env, qualified: &str) -> Option<typing::TypeInfo> {
    let bare = match &lz.module {
        Some(m) => qualified.strip_prefix(m.as_str())?.strip_prefix('.')?,
        None => qualified,
    };
    let prog = &lz.prog;
    let decl = match prog.structs.iter().rfind(|s| s.name == bare) {
        Some(s) => Decl::Struct(s),
        None => Decl::Type(prog.types.iter().rfind(|t| t.name == bare)?),
    };
    Some(with_lazy_ctx(lz, |lz| decl_type_info(decl, &ImplIndex::new(prog), &lz.names(), env)))
}

/// O valor com o nome de um tipo declarado (`P`), que permite `P.metodo(...)`: um
/// struct vazio com a identidade qualificada do tipo.
fn type_proxy(name: &str) -> Value {
    Value::Struct {
        type_name: Rc::new(typing::qualify(name)),
        fields: Rc::new(std::cell::RefCell::new(std::collections::HashMap::new())),
    }
}

/// O mesmo, construído no primeiro uso (ver [`env::defers_type`]).
pub(crate) fn lazy_type_proxy(lz: &env::LazyGlobal, name: &str) -> Option<Value> {
    let prog = &lz.prog;
    if !prog.structs.iter().any(|s| s.name == name)
        && !prog.types.iter().any(|t| t.name == name)
        && !prog.enums.iter().any(|e| e.name == name && enum_name_is_value(prog, e))
    {
        return None;
    }
    Some(with_lazy_ctx(lz, |_| type_proxy(name)))
}

/// Por tipo: os campos, os métodos normais e as propriedades (o que `reflect` mostra).
type ReflectRegistry = std::collections::HashMap<String, (Vec<String>, Vec<String>, Vec<String>)>;

fn reflect_registry(prog: &ayize_parser::ast::Program, impls: &ImplIndex) -> ReflectRegistry {
    let mut registry = ReflectRegistry::new();
    for t in &prog.types {
        let e = registry.entry(t.name.clone()).or_default();
        e.0 = t.fields.iter().map(|f| f.name.clone()).collect();
        e.1.extend(t.methods.iter().map(|m| m.name.clone()));
    }
    for s in &prog.structs {
        let e = registry.entry(s.name.clone()).or_default();
        e.0 = s.fields.iter().map(|f| f.name.clone()).collect();
    }
    for blk in &prog.impl_blocks {
        let e = registry.entry(blk.for_type.clone()).or_default();
        for m in blk.plain_methods() {
            if !e.1.contains(&m.name) {
                e.1.push(m.name.clone());
            }
        }
        if e.2.is_empty() {
            e.2 = property_names(impls, &blk.for_type);
        }
    }
    registry
}

pub(crate) fn define_program_into(
    prog: &ayize_parser::ast::Program,
    env: &Env,
    base: Option<&Path>,
    visited: &mut Vec<PathBuf>,
) -> Result<(), String> {
    // As constantes já são literais em todos os usos; no REPL, cada entrada é lida à parte,
    // e é por este nome que as linhas seguintes as encontram.
    for c in &prog.consts {
        use ayize_parser::ast::Expr;
        let v = match &c.value {
            Expr::Int(n) => Value::Int(*n),
            Expr::Float(x) => Value::Float(x.value),
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Str(s) => Value::Str(Rc::new(s.clone())),
            _ => continue,
        };
        env.borrow_mut().define(&c.name, v);
    }
    // Num env preguiçoso, os tipos registam-se no primeiro pedido. O registo faz-se antes
    // dos imports: o do programa principal recomeça o registo da thread, e os dos seus
    // módulos vêm depois.
    if let Some(lz) = env::lazy_of(env) {
        typing::register_lazy_types(lz, env.clone());
    }
    for imp in &prog.imports {
        let (module, binding) = (&imp.module, &imp.binding);
        if env::defers_import(env, module, binding) {
            continue; // construído no primeiro uso (ver `env::global_lazy`)
        }
        if let Some(m) = modules::load_module(module) {
            env.borrow_mut().define(binding, m); // módulo da stdlib (ligado a `binding`)
        } else if let Some(why) = feature_gated_msg(module) {
            return Err(format!("{}: {why}", Code::E0426.as_str()));
        } else if let Some(base) = base {
            let (m, menv) = load_user_module(module, base, visited)?; // ficheiro `<base>/<module>.az`
            let mut scope = env.borrow_mut();
            scope.define(binding, m);
            scope.keep_module(binding, menv);
        } else if let Some(why) = modules::removed_module(module) {
            return Err(format!("{}: module `{module}` was removed: {why}", Code::E0426.as_str()));
        } else {
            return Err(format!("{}: unknown module `{module}` (a stdlib module, or run from a file for local `.az` imports)", Code::E0426.as_str()
            ));
        }
    }
    // Contexto de nomes de tipo DESTE módulo (structs/types/contratos/enums), para
    // resolver as anotações uma só vez (ver `typing`).
    // Num env preguiçoso, só se calcula se algum nome for construído já (e fica no env,
    // para os construídos no primeiro uso).
    let lazy = env::lazy_of(env);
    let tctx_cell = std::cell::OnceCell::new();
    let tctx = || -> &typing::NameCtx {
        tctx_cell.get_or_init(|| match &lazy {
            Some(lz) => lz.names(),
            None => Rc::new(typing::NameCtx::from_program(prog, env.borrow().imported())),
        })
    };
    for f in &prog.functions {
        if env::defers_fn(env, &f.name) {
            continue; // construída no primeiro uso (ver `env::defers_fn`)
        }
        let fctx = tctx().with_type_params(&f.type_params);
        let cl = fn_closure(f, env, || &*fctx);
        env.borrow_mut().define(&f.name, cl);
    }
    // Métodos de cada `type` ficam no env sob a chave "Tipo#metodo" (ver o despacho
    // de `obj.metodo(...)` em `eval::find_callee`).
    // O tipo em si é registado como um struct vazio (`Type { }`) para permitir
    // chamadas estáticas `Tipo.metodo(args)` — o recv é o proxy, 1º param = self.
    for t in &prog.types {
        if !env::defers_type(env, &t.name, false) {
            env.borrow_mut().define(&t.name, type_proxy(&t.name));
        }
        if env::is_lazy(env) {
            continue; // os métodos constroem-se no primeiro uso (ver `lazy_method`)
        }
        for m in &t.methods {
            let cl = fn_closure_named(&format!("{}.{}", t.name, m.name), m, env, tctx);
            env.borrow_mut().define(&format!("{}#{}", t.name, m.name), cl);
        }
    }
    // Variantes de cada `enum`: nulárias → o valor directamente; com campos → um
    // construtor chamável. Ficam no env pelo nome da variante (`Circle`, `Empty`).
    for e in &prog.enums {
        let ename = Rc::new(typing::qualify(&e.name));
        for v in &e.variants {
            let variant = Rc::new(v.name.clone());
            let val = if v.fields.is_empty() {
                Value::Enum { enum_name: ename.clone(), variant, payload: Rc::new(Vec::new()) }
            } else {
                Value::EnumCtor { enum_name: ename.clone(), variant, arity: v.fields.len() }
            };
            env.borrow_mut().define(&v.name, val);
        }
        // O nome do enum é um valor, como o de um struct: o tipo que `json.parse(s, Forma)` lê.
        if enum_name_is_value(prog, e) && !env::defers_type(env, &e.name, false) {
            env.borrow_mut().define(&e.name, type_proxy(&e.name));
        }
        if lazy.is_none() {
            typing::register_enum(typing::qualify(&e.name), enum_decl_info(e, tctx()));
        }
    }

    // ── v0.3: novos construtos ────────────────────────────────────────────

    // `struct Nome { ... }` — semelhante a `type` mas dados puros; os métodos
    // chegam por `impl` blocks abaixo. Tal como os `type` (acima), o nome é
    // registado como um struct vazio para permitir chamadas estáticas
    // `Nome.metodo(args)` — sem isto, structs ficavam sem paridade com os types
    // (o proxy só existia para `type`).
    for s in &prog.structs {
        if !env::defers_type(env, &s.name, true) {
            env.borrow_mut().define(&s.name, type_proxy(&s.name));
        }
    }

    // Propriedades (`@property`/`@setter`): valida ANTES de registar, com a vista de
    // TODOS os impl blocks do tipo (o getter e o setter podem estar em blocos diferentes).
    // Numa tarefa, a `main` já validou o programa.
    let impls = (!lazy.as_ref().is_some_and(|l| l.checked)).then(|| ImplIndex::new(prog));
    if let Some(impls) = &impls {
        check_properties(prog, impls)?;
    }

    // `impl [Contract for] Type { fn method() {} }` — regista métodos como `Type#method`.
    // Um getter regista-se como `Type#@get:nome` e um setter como `Type#@set:nome`: não
    // são métodos chamáveis com `x.nome()`, e o acesso a campos só os procura quando o
    // campo NÃO existe (o caminho rápido de uma struct sem propriedades não muda).
    for blk in prog.impl_blocks.iter().filter(|_| !env::is_lazy(env)) {
        let bctx = tctx().with_type_params(&impl_type_params(prog, blk));
        for (i, m) in blk.methods.iter().enumerate() {
            let mctx = bctx.with_type_params(&m.type_params);
            let cl = fn_closure_named(&format!("{}.{}", blk.for_type, m.name), m, env, || &*mctx);
            env.borrow_mut().define(&format!("{}#{}", blk.for_type, method_key(blk, i, m)), cl);
        }
    }

    // Registo dos structs/types declarados: campos tipados + métodos + o env DESTE
    // módulo. O despacho `v.metodo()` e a validação de literais usam-no pela
    // identidade QUALIFICADA do valor (`lib.P`), por isso um `struct P` homónimo do
    // chamador não pode sequestrar os métodos de um P importado. Num env preguiçoso,
    // cada tipo regista-se quando alguém o pede (ver `typing::type_info`).
    match (&lazy, &impls) {
        (Some(_), _) => {} // registado no início (ver `typing::register_lazy_types`)
        (None, Some(impls)) => {
            for t in &prog.types {
                typing::register_type(typing::qualify(&t.name), decl_type_info(Decl::Type(t), impls, tctx(), env));
            }
            for st in &prog.structs {
                typing::register_type(typing::qualify(&st.name), decl_type_info(Decl::Struct(st), impls, tctx(), env));
            }
        }
        (None, None) => {} // `impls` só falta num env preguiçoso
    }

    // `model Nome { campo: val, ... }` — cria um struct com a configuração do modelo
    // e auto-registra uma função construtora `Nome(...)`.
    for mdl in &prog.models {
        // Avaliar os campos de configuração e criar um struct Value
        let mut fields_map = std::collections::HashMap::new();
        for (k, v_expr) in &mdl.fields {
            // Avaliação simples dos valores literais (int, float, string)
            let v = crate::vm::eval_expr(v_expr, env).map_err(|e| e.into_message())?;
            fields_map.insert(k.clone(), v);
        }
        // Adicionar metadado de tipo
        fields_map.insert("__kind__".to_string(), Value::Str(Rc::new("model".to_string())));
        fields_map.insert("__name__".to_string(), Value::Str(Rc::new(mdl.name.clone())));
        let model_val = Value::Struct {
            type_name: Rc::new(mdl.name.clone()),
            fields: Rc::new(std::cell::RefCell::new(fields_map)),
        };
        env.borrow_mut().define(&mdl.name, model_val);
    }

    // `graph Nome { n1 -> n2 -> n3 }` — cria uma lista de nomes de nós.
    for g in &prog.graphs {
        let nodes: Vec<Value> = g.nodes.iter()
            .map(|n| Value::Str(Rc::new(n.name.clone())))
            .collect();
        let graph_val = Value::Struct {
            type_name: Rc::new(format!("Graph<{}>", g.name)),
            fields: Rc::new(std::cell::RefCell::new({
                let mut m = std::collections::HashMap::new();
                m.insert("name".to_string(), Value::Str(Rc::new(g.name.clone())));
                m.insert("nodes".to_string(), Value::list(nodes));
                m
            })),
        };
        env.borrow_mut().define(&g.name, graph_val);
    }

    // `dataset Nome { source: "...", ... }` — cria um struct de configuração.
    for ds in &prog.datasets {
        let mut fields_map = std::collections::HashMap::new();
        for (k, v_expr) in &ds.fields {
            let v = crate::vm::eval_expr(v_expr, env).map_err(|e| e.into_message())?;
            fields_map.insert(k.clone(), v);
        }
        fields_map.insert("__kind__".to_string(), Value::Str(Rc::new("dataset".to_string())));
        let ds_val = Value::Struct {
            type_name: Rc::new(ds.name.clone()),
            fields: Rc::new(std::cell::RefCell::new(fields_map)),
        };
        env.borrow_mut().define(&ds.name, ds_val);
    }

    // `checkpoint Nome { model: ..., path: "...", every: n }`.
    for ckpt in &prog.checkpoints {
        let mut fields_map = std::collections::HashMap::new();
        for (k, v_expr) in &ckpt.fields {
            let v = crate::vm::eval_expr(v_expr, env).map_err(|e| e.into_message())?;
            fields_map.insert(k.clone(), v);
        }
        fields_map.insert("__kind__".to_string(), Value::Str(Rc::new("checkpoint".to_string())));
        let ckpt_val = Value::Struct {
            type_name: Rc::new(ckpt.name.clone()),
            fields: Rc::new(std::cell::RefCell::new(fields_map)),
        };
        env.borrow_mut().define(&ckpt.name, ckpt_val);
    }

    // `reflect(Tipo)` / `__reflect__` — reflexão REAL sobre o programa: devolve
    // `TypeInfo { name, fields, methods }` construído do registo de types, structs
    // e impl blocks (a união que o dispatch `Tipo#metodo` vê). Antes devolvia a
    // string-placebo `<reflect(Nome)>` — um overclaim vs a doc ("reflexão em tempo
    // de execução"). Aceita um type-proxy (Struct), um nome (string) ou qualquer
    // valor (dá o nome do tipo nativo, com listas vazias).
    // Num env preguiçoso, o registo só se calcula na primeira chamada.
    let registry: std::cell::OnceCell<ReflectRegistry> = std::cell::OnceCell::new();
    if let (None, Some(impls)) = (&lazy, &impls) {
        let _ = registry.set(reflect_registry(prog, impls));
    }
    let reflect_impl = move |args: &[Value]| -> Result<Value, String> {
        let reg = registry.get_or_init(|| match &lazy {
            Some(lz) => reflect_registry(&lz.prog, &ImplIndex::new(&lz.prog)),
            None => ReflectRegistry::new(),
        });
        // (a identidade, se é o nome de um tipo escrito numa string)
        let (name, written) = match args.first() {
            Some(Value::Struct { type_name, .. }) => (type_name.as_ref().clone(), false),
            Some(Value::Enum { enum_name, .. }) => (enum_name.as_ref().clone(), false),
            Some(Value::Str(s)) => (s.as_ref().clone(), true),
            Some(other) => (crate::value::type_name(other).to_string(), true),
            None => return Err(crate::codes::err(crate::codes::Code::E0533,
                "reflect: expects a type or value")),
        };
        // O registo deste programa usa o nome declarado, e só responde pelos SEUS tipos: o `P` de
        // outro módulo não é o `P` daqui (AEP-0075 §3).
        let own = lazy.as_ref().and_then(|lz| lz.module.as_deref());
        let declared = match name.rsplit_once('.') {
            Some((module, bare)) => (own == Some(module)).then_some(bare),
            None => (written || own.is_none()).then_some(name.as_str()),
        };
        let shown = typing::shown(&name);
        match declared.and_then(|bare| reg.get(bare)) {
            Some((fields, methods, props)) => {
                Ok(type_info_value(&shown, fields.clone(), methods.clone(), props.clone()))
            }
            // Tipo de OUTRO módulo (`lib.P`): o registo de tipos sabe os seus campos/métodos.
            None => match typing::type_info(&name) {
                Some(info) => {
                    let mut methods: Vec<String> = info.methods.keys().cloned().collect();
                    methods.sort();
                    let fields = info.fields.iter().map(|(f, _)| f.clone()).collect();
                    Ok(type_info_value(&shown, fields, methods, info.properties.clone()))
                }
                None => Ok(type_info_value(&shown, Vec::new(), Vec::new(), Vec::new())),
            },
        }
    };
    let ncl = Rc::new(crate::value::NativeClosure {
        thunk: Box::new(reflect_impl),
        fn_ptr: 0, // não-snapshotável: a reflexão vive na thread do programa
        captures: Vec::new(),
        arity: 1,
        held: None,
    });
    env.borrow_mut().define("reflect", Value::NativeClosure(ncl.clone()));
    env.borrow_mut().define("__reflect__", Value::NativeClosure(ncl));

    Ok(())
}

/// Resolve o ficheiro `.az` de um módulo do utilizador. Primeiro tenta o ficheiro
/// irmão `<base>/<name>.az` (módulo local simples). Se não existir, sobe a árvore
/// a partir de `base` e, em cada ancestral, procura uma dependência instalada por
/// `ayize add`: `ayize_modules/<name>/src/<name>.az`, `.../src/lib.az` ou
/// `ayize_modules/<name>.az`. Assim `import <name>` encontra um pacote de um
/// projecto sem o interpretador ler o `Ayize.toml`: o `ayize add` já materializou
/// o pacote em `ayize_modules/`.
fn resolve_module_file(name: &str, base: &Path) -> Option<PathBuf> {
    let sibling = base.join(format!("{name}.az"));
    if sources::is_file(&sibling) {
        return Some(sibling);
    }
    // Um executável do `ayize build` só importa o que traz: nem o ambiente nem a pasta actual de quem o
    // corre lhe mudam os módulos.
    if sources::mounted() {
        return sources::dependency(name);
    }
    // Um teste do projecto (`tests/`) importa os módulos de `src/` como se lá estivesse.
    if let Some(p) = source_dir_for_test(base).map(|d| d.join(format!("{name}.az"))).filter(|p| p.is_file()) {
        return Some(p);
    }
    // Dependências git/path resolvidas pelo `ayize` (lockfile → cache): a CLI
    // exporta `AYIZE_MODULE_PATH` com entradas `nome=caminho` (uma por linha)
    // apontando ao ficheiro de entrada `.az` de cada dependência. Assim um
    // programa que usa uma dependência git corre, resolvendo via o lock+cache.
    if let Some(p) = resolve_from_module_path_env(name) {
        return Some(p);
    }
    // Sobe a árvore (limite generoso para evitar ciclos em FS estranhos).
    let mut dir = Some(base);
    for _ in 0..64 {
        let Some(d) = dir else { break };
        let pkg = d.join("ayize_modules").join(name);
        for cand in [
            pkg.join("src").join(format!("{name}.az")),
            pkg.join("src").join("lib.az"),
            d.join("ayize_modules").join(format!("{name}.az")),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
        dir = d.parent();
    }
    None
}

/// Se `base` está dentro de `<projecto>/tests/`, a pasta do ficheiro de entrada desse projecto
/// (`src/`, por omissão). O projecto é o `Ayize.toml` mais próximo, não o do directório actual: o
/// resultado não depende de onde se chama o `ayize`.
fn source_dir_for_test(base: &Path) -> Option<PathBuf> {
    let base = base.canonicalize().ok()?;
    let root = base.ancestors().find(|d| d.join("Ayize.toml").is_file())?;
    if !base.strip_prefix(root).ok()?.starts_with("tests") {
        return None;
    }
    let toml = std::fs::read_to_string(root.join("Ayize.toml")).ok()?;
    let toml = ayize_stdlib::toml::parse(&toml).ok()?;
    let field = |k: &str| match toml.get("package").and_then(|p| p.get(k)) {
        Some(ayize_stdlib::json::Json::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let entry = field("entry").or_else(|| field("lib")).unwrap_or_else(|| "src/main.az".to_string());
    Some(root.join(entry).parent()?.to_path_buf())
}

/// Consulta o env-var `AYIZE_MODULE_PATH` (exportado pela CLI `ayize`) por uma
/// entrada `name=caminho`. Permite a `import <name>` resolver dependências git/path
/// fixadas pelo `Ayize.lock` (materializadas na cache `~/.ayize/cache/git/...`),
/// sem o interpretador ler manifestos. Cada linha é `nome=caminho-absoluto.az`.
fn resolve_from_module_path_env(name: &str) -> Option<PathBuf> {
    let raw = std::env::var("AYIZE_MODULE_PATH").ok()?;
    for line in raw.lines() {
        if let Some((n, path)) = line.split_once('=') {
            if n == name {
                let p = PathBuf::from(path);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Carrega um ficheiro `.az` do utilizador (`<base>/<name>.az` ou um pacote
/// instalado em `ayize_modules/`) como um `Module`: as suas funções de topo
/// ficam acessíveis por `name.funcao(...)`. Tem o seu próprio environment
/// (builtins + as suas funções/imports), isolado do importador, que o recebe também:
/// é ele que o segura (ver `Scope::keep_module`).
fn load_user_module(
    name: &str,
    base: &Path,
    visited: &mut Vec<PathBuf>,
) -> Result<(Value, Env), String> {
    // Já lido nesta corrida (a `main`, ou outra tarefa): nem se procura nem se lê o ficheiro.
    let cache = conc::module_cache();
    let cached = cache.as_ref().and_then(|c| c.get(base, name));
    let (canon, prog) = match cached {
        Some((canon, prog)) => {
            enter_module(name, &canon, visited)?;
            (canon, prog)
        }
        None => {
            let (canon, prog) = read_user_module(name, base, visited)?;
            let prog = std::sync::Arc::new(prog);
            if let Some(c) = &cache {
                c.insert(base, name, canon.clone(), prog.clone());
            }
            (canon, prog)
        }
    };
    let fn_names: Vec<String> = prog.functions.iter().map(|f| f.name.clone()).collect();

    // environment próprio do módulo (builtins + as suas funções/imports); os imports da
    // stdlib do módulo também só se constroem no primeiro uso (ver `env::global_lazy`).
    let label = typing::module_label(name, &canon);
    let menv = env::global_lazy(prog.clone(), env::Origin::Module(&label, &canon));
    let mod_base = canon.parent().map(|p| p.to_path_buf());
    // Os tipos declarados no módulo ficam com a identidade do ficheiro (`name.P`).
    debug::with_loading_file(&canon, || {
        typing::with_module(&label, || define_program_into(&prog, &menv, mod_base.as_deref(), visited))
    })?;
    visited.pop(); // permite diamantes (mesmo módulo via dois caminhos)

    // expõe as funções de topo como itens do módulo.
    use std::collections::HashMap;
    let mut items: HashMap<String, Value> = HashMap::new();
    // Visibilidade (mínima, estilo Python/Go): nomes de topo começados por `_` são
    // PRIVADOS ao módulo — não são exportados (`lib._x` dá E0557).
    for fname in fn_names.into_iter().filter(|n| !n.starts_with('_')) {
        if let Some(v) = lookup(&menv, &fname) {
            items.insert(fname, v);
        }
    }
    // As constantes (AEP-0048, §2): o parser já as dobrou num literal.
    use ayize_parser::ast::Expr;
    for c in prog.consts.iter().filter(|c| !c.name.starts_with('_')) {
        let v = match &c.value {
            Expr::Int(n) => Value::Int(*n),
            Expr::Float(x) => Value::Float(x.value),
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Str(s) => Value::Str(Rc::new(s.clone())),
            _ => continue,
        };
        items.insert(c.name.clone(), v);
    }
    // Os nomes dos tipos também (AEP-0050): `json.parse(texto, lib.User)` precisa do valor
    // do tipo, com a identidade qualificada (`lib.User`) que os valores do módulo têm.
    let type_names = prog
        .structs
        .iter()
        .map(|s| &s.name)
        .chain(prog.types.iter().map(|t| &t.name))
        .chain(prog.enums.iter().filter(|e| enum_name_is_value(&prog, e)).map(|e| &e.name));
    for tname in type_names.filter(|n| !n.starts_with('_')) {
        if items.contains_key(tname) {
            continue; // uma função homónima já está exportada
        }
        if let Some(v @ Value::Struct { .. }) = lookup(&menv, tname) {
            items.insert(tname.clone(), v);
        }
    }
    // As variantes (AEP-0075): `lib.Tom(3)`. As de um enum privado também são privadas.
    let variants = prog.enums.iter().filter(|e| !e.name.starts_with('_')).flat_map(|e| &e.variants);
    for v in variants.filter(|v| !v.name.starts_with('_')) {
        if let (false, Some(val)) = (items.contains_key(&v.name), lookup(&menv, &v.name)) {
            items.insert(v.name.clone(), val);
        }
    }
    Ok((Value::Module { name: Rc::new(name.to_string()), items: Rc::new(items) }, menv))
}

/// Um módulo da stdlib que existe, mas ficou fora deste binário por uma feature desligada.
fn feature_gated_msg(name: &str) -> Option<String> {
    modules::feature_gated_module(name)
        .map(|feature| format!("module `{name}` not available: built without the '{feature}' feature"))
}

fn missing_module_msg(name: &str) -> String {
    match modules::removed_module(name) {
        Some(why) => format!("module `{name}` was removed: {why}"),
        None => format!(
            "module `{name}`: not found (looked for `{name}.az` next to the file \
             and `ayize_modules/{name}/src/{name}.az`; did you run `ayize add {name}`?)"
        ),
    }
}

/// A mensagem do E0426 que o `import name` de um ficheiro da pasta `base` daria a correr, ou `None` se o
/// módulo existe. É o que o `ayize check` usa: não lê nem carrega o módulo.
pub fn import_error(name: &str, base: &Path) -> Option<String> {
    if modules::is_stdlib_module(name) {
        return None;
    }
    feature_gated_msg(name).or_else(|| resolve_module_file(name, base).is_none().then(|| missing_module_msg(name)))
}

/// Se `name` é um módulo da biblioteca.
pub fn is_library_module(name: &str) -> bool {
    modules::is_stdlib_module(name)
}

/// O ficheiro que o `import name` de um ficheiro da pasta `base` carrega, ou `None` se `name` é da biblioteca
/// (mesmo que este binário não a traga) ou não existe.
pub fn user_module_file(name: &str, base: &Path) -> Option<PathBuf> {
    if modules::is_stdlib_module(name) || modules::feature_gated_module(name).is_some() {
        return None;
    }
    resolve_module_file(name, base).and_then(|p| sources::canonicalize(&p).ok())
}

/// Um ficheiro como se escreve numa mensagem: a partir da pasta actual, se estiver lá dentro.
pub fn shown_path(p: &Path) -> String {
    let here = std::env::current_dir().and_then(|d| d.canonicalize()).ok();
    here.and_then(|d| p.strip_prefix(d).ok()).unwrap_or(p).display().to_string()
}

/// A mensagem do E0427, a mesma a correr e no `ayize check`. `cycle` são os ficheiros do ciclo, por ordem:
/// o último importa `name`, que é o primeiro.
pub fn circular_import_msg(name: &str, cycle: &[String]) -> String {
    match cycle {
        [own] => format!("circular import of module `{name}`: `{own}` imports itself"),
        _ => {
            let path: Vec<&str> = cycle.iter().chain(cycle.first()).map(String::as_str).collect();
            format!("circular import of module `{name}`: {}", path.join(" -> "))
        }
    }
}

/// Começa a carregar o módulo `name`, do ficheiro `canon`. Se já se estava a carregá-lo, é um ciclo.
fn enter_module(name: &str, canon: &Path, visited: &mut Vec<PathBuf>) -> Result<(), String> {
    if let Some(at) = visited.iter().position(|p| p == canon) {
        let cycle: Vec<String> = visited[at..].iter().map(|p| shown_path(p)).collect();
        return Err(format!("{}: {}", Code::E0427.as_str(), circular_import_msg(name, &cycle)));
    }
    visited.push(canon.to_path_buf());
    Ok(())
}

/// Procura, lê e analisa o módulo `.az` `name` (visto de `base`), e marca-o em `visited`.
fn read_user_module(
    name: &str,
    base: &Path,
    visited: &mut Vec<PathBuf>,
) -> Result<(PathBuf, ayize_parser::ast::Program), String> {
    let path = resolve_module_file(name, base)
        .ok_or_else(|| format!("{}: {}", Code::E0426.as_str(), missing_module_msg(name)))?;
    let canon = sources::canonicalize(&path).map_err(|_| {
        format!("{}: module `{name}`: file `{}` not found", Code::E0426.as_str(),
            path.display()
        )
    })?;
    enter_module(name, &canon, visited)?;
    let src = sources::read(&canon)
        .map_err(|e| format!("could not read `{}`: {e}", canon.display()))?;
    let prog = parse_named(&src, &path.display().to_string())?;
    Ok((canon, prog))
}

/// Analisa os módulos `.az` que `src` (o ficheiro `path`) importa, directa e indirectamente,
/// sem os correr. O primeiro erro de sintaxe volta com o ficheiro do módulo e a linha do
/// `import` que o pediu (AEP-0061 §4).
///
/// Só vê a sintaxe: um módulo que não existe (E0426) ou um ciclo (E0427) são erros do
/// carregamento, com o seu código, e aqui passam à frente.
pub fn check_imports(src: &str, path: &Path) -> Result<(), String> {
    let mut seen: HashSet<PathBuf> = path.canonicalize().into_iter().collect();
    let mut pending = vec![(path.to_path_buf(), src.to_string(), parse_named(src, &path.display().to_string())?)];
    while let Some((file, src, prog)) = pending.pop() {
        let base = file.parent().unwrap_or_else(|| Path::new("."));
        for imp in &prog.imports {
            if modules::is_stdlib_module(&imp.module) || modules::feature_gated_module(&imp.module).is_some() {
                continue;
            }
            let Some(found) = resolve_module_file(&imp.module, base) else { continue };
            let Ok(canon) = found.canonicalize() else { continue };
            if !seen.insert(canon) {
                continue;
            }
            let text = std::fs::read_to_string(&found).map_err(|e| format!("could not read `{}`: {e}", found.display()))?;
            let module = parse_named(&text, &found.display().to_string()).map_err(|e| {
                let line = ayize_lexer::line_col(&src, imp.span.start).0;
                format!("{e}\n  imported from \"{}\", line {line}", file.display())
            })?;
            pending.push((found, text, module));
        }
    }
    Ok(())
}

/// Carrega um programa num environment global (com nativos + imports). `base`, se
/// presente, permite `import` de ficheiros `.az` locais.
fn try_load_base(src: &str, base: Option<&Path>) -> Result<Env, String> {
    let prog = parse_src(src)?;
    let g = global();
    let mut visited = Vec::new();
    define_program_into(&prog, &g, base, &mut visited)?;
    Ok(g)
}

/// Carrega as funções de um programa (string, sem imports de ficheiros locais).
pub fn try_load(src: &str) -> Result<Env, String> {
    try_load_base(src, None)
}

pub(crate) fn run_loaded(g: Env) -> Result<Value, String> {
    let main = lookup(&g, "main").ok_or_else(|| "missing the `fn main` function".to_string())?;
    call(main, vec![]).map_err(|e| e.into_message())
}

/// Como `run_loaded`, mas preserva o erro ESTRUTURADO (`RunError`, com o span real)
/// em vez de o achatar para `String` — para o caminho do CLI que desenha o caret.
pub(crate) fn run_loaded_diag(g: Env) -> Result<Value, RunError> {
    let main = lookup(&g, "main").ok_or_else(|| RunError {
        code: "E0526".to_string(),
        msg: "missing the `fn main` function".to_string(),
        span: (0, 0),
        trace: Vec::new(),
    })?;
    timing::main_starts();
    call(main, vec![]).map_err(RunError::from)
}

/// Corre um programa sem entrar em pânico: carrega-o e chama `main()`.
/// Um erro de execução (ex.: divisão por zero) volta como `String` legível com o
/// código e a causa raiz — em vez de produzir um resultado errado em silêncio.
pub fn try_run(src: &str) -> Result<Value, String> {
    conc::run_program(src, None)
}

/// Corre um ficheiro `.az` resolvendo `import`s locais relativos à sua directoria.
pub fn try_run_file(path: &Path) -> Result<Value, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read '{}': {e}", path.display()))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    conc::run_program(&src, Some(base))
}

/// Como `try_run`, mas devolve o erro ESTRUTURADO (`RunError`) — o CLI usa-o para
/// o caret a partir do span real. Um deadlock da própria `main` vira um `RunError`.
pub fn try_run_diag(src: &str) -> Result<Value, RunError> {
    conc::run_program_diag(src, None)
}

/// Como `try_run_file`, mas com o erro ESTRUTURADO (`RunError`).
pub fn try_run_file_diag(path: &Path) -> Result<Value, RunError> {
    let src = sources::read(path).map_err(|e| RunError {
        code: "E0536".to_string(),
        msg: format!("could not read '{}': {e}", path.display()),
        span: (0, 0),
        trace: Vec::new(),
    })?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    conc::run_program_diag(&src, Some(base))
}

/// Constrói o environment do REPL (sem correr `main`); os builtins vêm de [`builtin`].
pub fn repl_env() -> Env {
    global()
}

/// `true` se o buffer ainda tem chavetas/parênteses/parênteses rectos por fechar
/// (o REPL continua a ler linhas até estar equilibrado).
pub fn needs_more(src: &str) -> bool {
    use ayize_lexer::Token;
    let Ok(toks) = ayize_lexer::tokenize(src) else {
        return false; // erro de lexing → deixa o eval reportá-lo, não pendures à espera
    };
    let mut depth = 0i32;
    for (t, _) in &toks {
        match t {
            Token::LBrace | Token::LParen | Token::LBracket => depth += 1,
            Token::RBrace | Token::RParen | Token::RBracket => depth -= 1,
            _ => {}
        }
    }
    depth > 0
}

/// Avalia uma entrada do REPL no environment persistente `g`. Declarações de topo
/// (`fn`/`type`/`import`) registam-se em `g`; os statements/expressões executam-se.
/// Devolve o valor da última expressão (para imprimir), ou `None`.
pub fn repl_eval(g: &Env, input: &str, base: Option<&Path>) -> Result<Option<Value>, String> {
    use ayize_parser::ast::{Program, Spanned, Stmt};
    // Processa a entrada **item-a-item, na ordem**: declarações (`fn`/`type`/`enum`/
    // `import`) registam-se em `g`; statements/expressões executam-se. Intercalar os
    // dois é suportado e NADA é descartado (ex.: `fn dobro(n){...}` seguido de
    // `dobro(21)` define e depois imprime — pilar "nunca falhar em silêncio").
    // Os erros do REPL usam o MESMO renderer do `ayize run` (contexto + caret +
    // mensagem melhorada) — o REPL é onde os principiantes encontram erros, e era
    // exactamente onde a mensagem saía pior (chegava a vazar `Some(Token)`).
    let fmt_parse_err = |e: &ayize_parser::ParseError| {
        let ctx = ayize_lexer::fmt_source_context(input, e.span.start, e.span.end, "<repl>");
        format!("{ctx}\nSyntaxError: {}", ayize_lexer::improve_parse_msg(&e.msg))
    };
    let toks = ayize_lexer::tokenize(input).map_err(|e| {
        let ctx = ayize_lexer::fmt_source_context(input, e.span.start, e.span.end, "<repl>");
        format!("{ctx}\nLexError: {}", e.message())
    })?;
    let mut p = Parser::new(toks).with_src(input);
    let mut visited = Vec::new();
    let mut last = None;
    while !p.at_end() {
        if p.at_decl() {
            // Uma declaração de topo: parse + regista (e limpa o eco anterior).
            let mut prog = Program::default();
            p.parse_item_into(&mut prog).map_err(|e| fmt_parse_err(&e))?;
            ayize_parser::fold_consts(&mut prog).map_err(|e| fmt_parse_err(&e))?;
            define_program_into(&prog, g, base, &mut visited)?;
            last = None;
            continue;
        }
        let spanned = p.parse_spanned_stmt().map_err(|e| fmt_parse_err(&e))?;
        let span = spanned.span.clone();
        let stmt_span = span.clone(); // cópia owned p/ o fallback do renderer
        // Erro de RUNTIME no REPL: rende o caret contra o BUFFER de entrada (fase 5
        // dos spans), com o mesmo fmt_source_context dos erros de parse. Usa o span
        // do erro (frame interno); se vazio (ex.: expressão de topo, sem frame), cai
        // ao span do STATEMENT corrente. Propagate degrada para a mensagem simples.
        let fmt_run_err = move |c: Control| -> String {
            let err_span = match &c {
                Control::Error(e) if e.span.end > e.span.start => e.span.clone(),
                _ => stmt_span.clone(),
            };
            if err_span.end > err_span.start {
                let ctx = ayize_lexer::fmt_source_context(input, err_span.start, err_span.end, "<repl>");
                return format!("{ctx}\n{}", c.into_message());
            }
            c.into_message()
        };
        match spanned.node {
            Stmt::Expr(e) => {
                let v = eval_expr(&e, g).map_err(fmt_run_err)?;
                last = if matches!(v, Value::Nil) { None } else { Some(v) };
            }
            other => {
                // `line: 1` preservado (comportamento do REPL); o span é o real.
                let block = vec![Spanned { line: 1, span, node: other }];
                vm::run_top(block.into(), g).map_err(fmt_run_err)?;
                last = None;
            }
        }
    }
    Ok(last)
}

/// Resultado de um teste individual (Ayize Test Suite 2.0).
#[derive(Debug, Clone)]
pub struct TestOutcomeV2 {
    /// Caminho hierárquico — `["Suite A", "it deve fazer X"]` ou `["test_name"]`.
    pub path: Vec<String>,
    pub passed: bool,
    pub error: Option<String>,
    pub duration_ms: u64,
    /// "unit" | "fuzz" | "e2e" | "model" | "skip" | "todo"
    pub kind: String,
    /// Casos testados (apenas para fuzz).
    pub fuzz_cases: Option<u64>,
    /// O que um teste que passou mediu.
    pub note: Option<String>,
    /// Passou, mas só ao repetir (`--retries`).
    pub flaky: Option<Flaky>,
}

/// Um teste que falhou e passou ao repetir, sem nada mudar.
#[derive(Debug, Clone, PartialEq)]
pub struct Flaky {
    /// A tentativa que passou (a primeira é a 1).
    pub attempt: u32,
    /// O erro da primeira.
    pub error: String,
}

/// Compatibilidade retroactiva com código que usa `(String, Result<(), String>)`.
pub type TestOutcome = (String, Result<(), String>);

/// O que `ayize test` encontrou num ficheiro.
#[derive(Debug, Clone, Default)]
pub struct TestRun {
    pub outcomes: Vec<TestOutcomeV2>,
    /// O ficheiro importa `test`/`e2e`/`fuzz` e tem uma `fn main()` escrita na fonte: ela não corre,
    /// e as suites que lá estejam também não. Quem chama tem de o dizer.
    pub ignored_main: bool,
    /// O ficheiro importa `test`/`e2e`/`fuzz` e tem instruções de topo ou `main()`: propõe-se registar
    /// testes, e não registar nenhum é um engano. Um módulo auxiliar, só com funções, não conta.
    pub is_suite: bool,
    /// As instruções de topo correm: só ao corrê-las se sabe que testes registam.
    pub top_level: bool,
    /// As `fn test_*()`, pela ordem da fonte.
    pub functions: Vec<String>,
    /// As funções `@model`, pela ordem da fonte.
    pub models: Vec<String>,
    /// Um dos testes é `@serial`: o ficheiro não corre ao lado de outros.
    pub serial: bool,
}

/// Corre os testes de um ficheiro (AEP-0067 §2):
/// - as instruções de topo, se o ficheiro importa `test`, `e2e` ou `fuzz`
///   (`test.describe(...)`, `test.it(...)`, …);
/// - cada `fn test_*()`, pela ordem da fonte;
/// - as verificações de cada função `@model` (AEP-0069 §7).
///
/// A `fn main()` nunca corre: é o programa, não um teste.
pub fn try_run_tests(path: &Path) -> Result<Vec<TestOutcome>, String> {
    let results = try_run_tests_v2(path)?;
    Ok(results.outcomes.into_iter().map(|r| {
        let name = r.path.join(" › ");
        let outcome = if r.passed { Ok(()) } else { Err(r.error.unwrap_or_default()) };
        (name, outcome)
    }).collect())
}

pub use ayize_stdlib::testkit::TestSession;

/// O que há para correr num ficheiro, sem correr nada.
struct TestPlan {
    program: ayize_parser::ast::Program,
    info: TestRun,
}

impl TestPlan {
    fn of(src: &str) -> Result<TestPlan, String> {
        let program = parse_src(src)?;
        let imports_test = program.imports.iter().any(|i| matches!(i.module.as_str(), "test" | "e2e" | "fuzz"));
        let has_main = program.functions.iter().any(|f| f.name == "main");
        let functions = program.functions.iter().map(|f| f.name.clone()).filter(|n| n.starts_with("test_")).collect();
        let info = TestRun {
            outcomes: Vec::new(),
            // As instruções de topo são o corpo de uma `main` sintética (modo script).
            top_level: imports_test && program.synthetic_main,
            functions,
            models: program
                .functions
                .iter()
                .filter(|f| f.annotations.iter().any(|a| a == ayize_parser::model::CASE))
                .map(|f| f.name.clone())
                .collect(),
            serial: program.functions.iter().any(|f| f.annotations.iter().any(|a| a == "serial")),
            ignored_main: imports_test && has_main && !program.synthetic_main,
            is_suite: imports_test && has_main,
        };
        Ok(TestPlan { info, program })
    }

    /// Sem nada para correr, nem se carrega: a descoberta passa por todos os ficheiros do projecto.
    fn is_empty(&self) -> bool {
        !self.info.top_level && self.info.functions.is_empty() && self.info.models.is_empty()
    }
}

fn read_source(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("could not read '{}': {e}", path.display()))
}

/// O que `ayize test` diz de um ficheiro antes de o correr: o [`TestRun`] ainda sem resultados, e se
/// há alguma coisa a correr.
pub fn scan_tests(path: &Path) -> Result<(TestRun, bool), String> {
    let plan = TestPlan::of(&read_source(path)?)?;
    let runs = !plan.is_empty();
    Ok((plan.info, runs))
}

/// Versão rica — devolve `TestOutcomeV2` com timing, kind e nested path. Corre neste processo: um
/// `os.exit` num teste termina-o. O `ayize test` usa [`run_tests_reporting`].
pub fn try_run_tests_v2(path: &Path) -> Result<TestRun, String> {
    run_tests_in(path, std::sync::Arc::default())
}

/// Corre os testes de um ficheiro num processo só para ele, e escreve em `session` cada passo.
pub fn run_tests_reporting(path: &Path, session: std::sync::Arc<TestSession>) {
    use ayize_stdlib::testkit::TestEvent;
    let end = match run_tests_in(path, session.clone()) {
        Ok(_) => TestEvent::End,
        Err(e) => TestEvent::Error(e),
    };
    session.emit(&end);
}

fn run_tests_in(path: &Path, session: std::sync::Arc<ayize_stdlib::testkit::TestSession>) -> Result<TestRun, String> {
    let src = read_source(path)?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let plan = TestPlan::of(&src)?;
    check_imports(&src, path)?;
    if plan.is_empty() {
        return Ok(plan.info);
    }
    let TestPlan { program, info } = plan;
    let models = info.models.clone();
    let (top_level, functions) = match session.models_only() {
        true => (false, Vec::new()),
        false => (info.top_level, info.functions.clone()),
    };

    // Uma sessão por corrida, partilhada pelas instruções de topo e pelas tarefas `spawn` (que herdam
    // o caminho dos `describe` de quem as cria). Corre DENTRO do escalonador, como o
    // `ayize run`: um `spawn` num teste funciona, e as tarefas registam na mesma sessão.
    let fail = |name: &str, error: String| ayize_stdlib::testkit::TestResult {
        path: vec![name.to_string()],
        passed: false,
        error: Some(error),
        duration_ms: 0,
        kind: "unit",
        fuzz_cases: None,
        note: None,
        values: None,
    };
    let base_buf = base.to_path_buf();
    let run = conc::run_with_test_session(
        std::sync::Arc::new(program),
        Some(base.to_path_buf()),
        session.clone(),
        move || -> Result<(), String> {
            let base = base_buf.as_path();
            let g = try_load_base(&src, Some(base))?;

            // 1. As instruções de topo: registam as suites. Um erro nelas é uma falha visível,
            //    senão os testes que faltavam registar sumiam sem aviso.
            if top_level {
                testrun::run_case(testrun::TOP_LEVEL.to_string(), "unit", Vec::new(), || {
                    let main = testrun::check_expects(|| {
                        repl_eval(&g, "main()", Some(base)).and_then(|v| fail_on_err(v.unwrap_or(Value::Nil)))
                    });
                    (main.map(|_| ()), None)
                });
            }

            // 2. As funções `fn test_*()`.
            for name in functions {
                testrun::run_case(name.clone(), "unit", Vec::new(), || {
                    let r = match lookup(&g, &name) {
                        Some(f) => call_test(f, vec![]).map(|_| ()),
                        None => Err("test function vanished".to_string()),
                    };
                    (r, None)
                });
            }

            // 3. Os casos `@model`.
            for name in models {
                modeltest::run_suite(&name, lookup(&g, &name));
            }
            Ok(())
        },
    );
    let mut deadlocked = None;
    match run {
        Ok((Ok(()), 0)) => {}
        // Uma tarefa que falhou depois de o teste dela acabar.
        Ok((Ok(()), n)) => session.record(fail("spawn", codes::err(Code::E0583, conc::failed_tasks_msg(n)))),
        // O ficheiro nem carregou (erro de tipos, de topo, …): é o erro do comando.
        Ok((Err(e), _)) => return Err(e),
        Err(deadlock) => deadlocked = Some(deadlock),
    }

    // 4. Todos os resultados (describe/it, fn test_* e @model)
    let mut raw = session.drain();
    // Um deadlock já está, em regra, no teste em que aconteceu.
    if let Some(e) = deadlocked.filter(|_| !raw.iter().any(|r| r.error.as_ref().is_some_and(|e| e.contains("E0576")))) {
        raw.push(fail(testrun::TOP_LEVEL, e));
    }
    Ok(TestRun { outcomes: raw.into_iter().map(TestOutcomeV2::from).collect(), ..info })
}

impl From<ayize_stdlib::testkit::TestResult> for TestOutcomeV2 {
    fn from(r: ayize_stdlib::testkit::TestResult) -> Self {
        TestOutcomeV2 {
            path: r.path,
            passed: r.passed,
            error: r.error,
            duration_ms: r.duration_ms,
            kind: r.kind.to_string(),
            fuzz_cases: r.fuzz_cases,
            note: r.note,
            flaky: None,
        }
    }
}

/// Chama o corpo de um teste ou de um benchmark. Um `?` que se propagou até ao topo volta
/// como `Ok(Err(e))`: é uma falha, como numa tarefa `spawn` ou na `main` do `ayize run`.
/// Sem isto, um teste interrompido a meio contava como passado.
pub(crate) fn call_test(f: Value, args: Vec<Value>) -> Result<Value, String> {
    testrun::check_expects(|| call(f, args).map_err(|e| e.into_message()).and_then(fail_on_err))
}

fn fail_on_err(v: Value) -> Result<Value, String> {
    match v {
        Value::Result(false, e) => Err(format!("uncaught Err({})", value::display(&e))),
        v => Ok(v),
    }
}

/// Corre um teste; com `ayize test --leaks` (AEP-0032 F2), um teste que passou mas deixou
/// contentores em ciclos falha com E0584.
pub(crate) fn with_leak_check(run: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if !gc::leak_check() {
        return run();
    }
    match gc::count_leaks(run) {
        (Ok(()), n) if n > 0 => Err(gc::leak_message(n)),
        (r, _) => r,
    }
}

/// Carrega um programa (versão de conveniência que entra em pânico em erro — testes).
pub fn load(src: &str) -> Env {
    try_load(src).expect("invalid Ayize program")
}

/// Corre um programa (versão de conveniência que entra em pânico em erro — testes).
pub fn run(src: &str) -> Value {
    try_run(src).expect("invalid Ayize program")
}

#[cfg(test)]
mod expr_tests {
    use super::*;

    fn int(src: &str) -> i64 {
        match try_run(src).unwrap() {
            Value::Int(n) => n,
            v => panic!("expected int, got {v:?}"),
        }
    }

    #[test]
    fn if_expression() {
        assert_eq!(int("fn main(){ return if true { 1 } else { 2 } }"), 1);
        assert_eq!(int("fn main(){ return if false { 1 } else { 2 } }"), 2);
        assert_eq!(
            int("fn main(){ let n=7  return if n>0 { 10 } else if n<0 { 20 } else { 30 } }"),
            10
        );
    }

    #[test]
    fn if_expr_block_with_trailing_value() {
        assert_eq!(int("fn main(){ return if true { let t = 20  t + 1 } else { 0 } }"), 21);
    }

    #[test]
    fn if_expr_no_else_is_nil() {
        assert_eq!(try_run("fn main(){ return if false { 1 } }").unwrap(), Value::Nil);
    }

    #[test]
    fn match_expression() {
        let src = "enum E { A(int), B } \
                   fn main(){ return match A(5) { A(n) => n * n  B => 0 } }";
        assert_eq!(int(src), 25);
        let src2 = r#"fn p(n){ if n < 0 { return Err("x") }  return Ok(n) }
                      fn main(){ return match p(9) { Ok(v) => v  Err(e) => 0 - 1 } }"#;
        assert_eq!(int(src2), 9);
    }

    #[test]
    fn nested_if_match_in_branch_tail() {
        // um if/match-statement na cauda de um ramo produz o seu valor (estilo Rust).
        assert_eq!(
            int(r#"fn main(){ return if true { match 5 { 5 => 50  _ => 0 } } else { 1 } }"#),
            50
        );
        assert_eq!(int("fn main(){ return if true { if false { 1 } else { 2 } } else { 3 } }"), 2);
    }

    #[test]
    fn control_flow_in_expr_branch_is_an_error() {
        // E0580 — `return`/`break` num ramo de if/match-expressão.
        assert!(try_run("fn main(){ let x = if true { return 5 } else { 0 }  return x }").is_err());
    }
}

#[cfg(test)]
mod short_circuit_tests {
    use super::*;

    fn boolean(src: &str) -> bool {
        match try_run(src).unwrap() {
            Value::Bool(b) => b,
            v => panic!("expected bool, got {v:?}"),
        }
    }
    fn int(src: &str) -> i64 {
        match try_run(src).unwrap() {
            Value::Int(n) => n,
            v => panic!("expected int, got {v:?}"),
        }
    }

    #[test]
    fn and_or_basic_truth_table_unchanged() {
        assert!(!boolean("fn main()->bool{ return true && false }"));
        assert!(boolean("fn main()->bool{ return true && true }"));
        assert!(boolean("fn main()->bool{ return false || true }"));
        assert!(!boolean("fn main()->bool{ return false || false }"));
    }

    #[test]
    fn and_does_not_evaluate_rhs_when_lhs_false() {
        // `(10 / 0)` no lado direito JAMAIS é avaliado → sem E0501, devolve false.
        assert!(!boolean("fn main()->bool{ return false && (10 / 0 > 1) }"));
    }

    #[test]
    fn or_does_not_evaluate_rhs_when_lhs_true() {
        // `(10 / 0)` no lado direito JAMAIS é avaliado → sem E0501, devolve true.
        assert!(boolean("fn main()->bool{ return true || (10 / 0 > 1) }"));
    }

    #[test]
    fn guard_idiom_no_division_by_zero() {
        // O footgun clássico: `x != 0 && 10 / x > 1` com x==0 deve ser SEGURO.
        let src = "fn main()->int{\n  let x = 0\n  if x != 0 && 10 / x > 1 { return 1 }\n  return 7\n}\n";
        assert_eq!(int(src), 7);
    }

    #[test]
    fn rhs_is_evaluated_when_lhs_does_not_decide() {
        // `true && <rhs>` ⇒ avalia o rhs; `false || <rhs>` ⇒ avalia o rhs.
        assert!(boolean("fn main()->bool{ return true && (2 > 1) }"));
        assert!(!boolean("fn main()->bool{ return false || (2 < 1) }"));
        // efeito lateral do rhs deve disparar quando o lhs NÃO curto-circuita.
        assert!(try_run("fn main()->bool{ return true && (10 / 0 > 1) }").is_err());
        assert!(try_run("fn main()->bool{ return false || (10 / 0 > 1) }").is_err());
    }

    #[test]
    fn type_rules_preserved_when_both_sides_evaluated() {
        // Operandos não-bool quando AMBOS os lados são avaliados ⇒ E0510 (como hoje).
        assert!(try_run("fn main()->bool{ return true && 5 }").is_err());
        assert!(try_run("fn main()->bool{ return false || 5 }").is_err());
    }
}

#[cfg(test)]
mod enum_tests {
    use super::*;

    fn int(src: &str) -> i64 {
        match try_run(src).unwrap() {
            Value::Int(n) => n,
            v => panic!("expected int, got {v:?}"),
        }
    }

    #[test]
    fn enum_construct_and_match() {
        let src = "enum Shape { Circle(int), Rect(int, int), Empty } \
                   fn area(s) { match s { \
                       Circle(r) => { return r * r } \
                       Rect(w, h) => { return w * h } \
                       Empty => { return 0 } } } \
                   fn main() { return area(Rect(3, 4)) + area(Circle(2)) + area(Empty) }";
        assert_eq!(int(src), 16); // Rect 12 + Circle 4 + Empty 0
    }

    #[test]
    fn ok_err_constructor_patterns() {
        let src = r#"fn parse(n) { if n < 0 { return Err("neg") } return Ok(n * 2) }
                     fn main() { match parse(21) { Ok(v) => { return v } Err(e) => { return 0 - 1 } } }"#;
        assert_eq!(int(src), 42);
        let src2 = r#"fn parse(n) { if n < 0 { return Err("neg") } return Ok(n * 2) }
                      fn main() { match parse(0 - 5) { Ok(v) => { return v } Err(e) => { return 0 - 7 } } }"#;
        assert_eq!(int(src2), -7);
    }

    #[test]
    fn non_exhaustive_match_is_an_error() {
        // sem `_` nem cobrir B → E0547 (nunca falha em silêncio). Fixa o CÓDIGO, não
        // só "deu erro": E0547 é exclusivo de match não-exaustivo (map-miss é E0553).
        let e = try_run("enum E { A, B } fn main() { match B { A => { return 1 } } }").unwrap_err();
        assert!(e.contains("E0547"), "esperava E0547, veio: {e}");
    }

    #[test]
    fn wrong_arity_construction_errors() {
        // Pair tem aridade 2; chamar com 1 → E0579
        assert!(try_run("enum E { Pair(int, int) } fn main() { return Pair(1) }").is_err());
    }
}

#[cfg(test)]
mod repl_tests {
    use super::*;

    #[test]
    fn persiste_e_avalia() {
        let g = repl_env();
        assert_eq!(repl_eval(&g, "let x = 21", None).unwrap(), None);
        assert_eq!(repl_eval(&g, "fn dobro(n) { return n * 2 }", None).unwrap(), None);
        assert_eq!(repl_eval(&g, "dobro(x)", None).unwrap(), Some(Value::Int(42)));
        assert_eq!(repl_eval(&g, "2 + 3 * 4", None).unwrap(), Some(Value::Int(14)));
    }

    #[test]
    fn erro_nao_envenena_o_estado() {
        let g = repl_env();
        repl_eval(&g, "let x = 99", None).unwrap();
        assert!(repl_eval(&g, "y + 1", None).is_err());
        assert_eq!(repl_eval(&g, "x", None).unwrap(), Some(Value::Int(99)));
    }

    #[test]
    fn statement_devolve_none() {
        let g = repl_env();
        assert_eq!(repl_eval(&g, "let mut s = 0", None).unwrap(), None);
        assert_eq!(repl_eval(&g, "for i in 0..5 { s += i }", None).unwrap(), None);
        assert_eq!(repl_eval(&g, "s", None).unwrap(), Some(Value::Int(10)));
    }

    #[test]
    fn needs_more_deteta_desequilibrio() {
        assert!(needs_more("fn f() {"));
        assert!(!needs_more("fn f() {}"));
        assert!(needs_more("foo(1, "));
        assert!(!needs_more("foo(1, 2)"));
    }

    #[test]
    fn entrada_mista_declaracao_e_statement_nao_descarta() {
        // R1: colar uma declaração SEGUIDA de um statement, num só input, executa
        // ambos na ordem — o `dobro(21)` não pode ser descartado em silêncio.
        let g = repl_env();
        let out = repl_eval(&g, "fn dobro(n) { return n * 2 }\ndobro(21)", None).unwrap();
        assert_eq!(out, Some(Value::Int(42)));
    }

    #[test]
    fn declaracoes_e_statements_intercalados() {
        let g = repl_env();
        let out = repl_eval(
            &g,
            "let base = 10\nfn add(n) { return n + base }\nadd(5)",
            None,
        )
        .unwrap();
        assert_eq!(out, Some(Value::Int(15)));
    }
}

#[cfg(test)]
mod p15_lang_tests {
    use super::*;

    fn list_ints(src: &str) -> Vec<i64> {
        match try_run(src).unwrap() {
            Value::List(xs) => xs
                .borrow()
                .iter()
                .map(|v| match v {
                    Value::Int(n) => *n,
                    other => panic!("esperava int, veio {other:?}"),
                })
                .collect(),
            other => panic!("esperava lista, veio {other:?}"),
        }
    }

    #[test]
    fn pipe_injeta_primeiro_argumento() {
        assert_eq!(try_run("fn d(n){return n*2} fn main(){return 21 |> d}").unwrap(), Value::Int(42));
        assert_eq!(
            try_run("fn s(a,b){return a+b} fn main(){return 10 |> s(5)}").unwrap(),
            Value::Int(15)
        );
        assert_eq!(
            try_run("fn d(n){return n*2} fn s(a,b){return a+b} fn main(){return 3 |> d |> s(1)}")
                .unwrap(),
            Value::Int(7)
        );
        assert_eq!(try_run("fn main(){return [1,2,3,4] |> len}").unwrap(), Value::Int(4));
    }

    #[test]
    fn comprehension_de_lista() {
        assert_eq!(list_ints("fn main(){return [x*x for x in 0..5]}"), vec![0, 1, 4, 9, 16]);
        assert_eq!(list_ints("fn main(){return [x for x in 0..10 if x % 2 == 0]}"), vec![0, 2, 4, 6, 8]);
        assert_eq!(
            list_ints("fn main(){let xs=[1,2,3,4,5] return [n*10 for n in xs if n > 2]}"),
            vec![30, 40, 50]
        );
        assert_eq!(list_ints("fn main(){return []}"), Vec::<i64>::new());
    }

    #[test]
    fn comprehension_mais_pipe() {
        assert_eq!(
            list_ints("fn main(){let w=[\"ab\",\"cde\",\"f\"] return [s |> len for s in w]}"),
            vec![2, 3, 1]
        );
    }

    #[test]
    fn stats_modulo() {
        assert_eq!(
            try_run("import stats fn main(){return stats.mean([1,2,3,4,5])}").unwrap(),
            Value::Float(3.0)
        );
        assert_eq!(
            try_run("import stats fn main(){return stats.median([1,2,3,4])}").unwrap(),
            Value::Float(2.5)
        );
        // pipe para função de módulo + comprehension
        assert_eq!(
            try_run("import stats fn main(){return [x*x for x in 1..6] |> stats.mean}").unwrap(),
            Value::Float(11.0)
        );
        // vazio → nil
        assert_eq!(try_run("import stats fn main(){return stats.mean([])}").unwrap(), Value::Nil);
    }
}

#[cfg(test)]
mod r7_data_tests {
    use super::*;

    #[test]
    fn lista_reduce_e_agregacoes() {
        assert_eq!(
            try_run("fn main() { return [1,2,3,4].reduce(fn(a,b){return a+b}, 0) }").unwrap(),
            Value::Int(10)
        );
        assert_eq!(try_run("fn main() { return [3,1,4].min() }").unwrap(), Value::Int(1));
        assert_eq!(try_run("fn main() { return [3,1,4].max() }").unwrap(), Value::Int(4));
        assert_eq!(try_run("fn main() { return [1,2,3,4].mean() }").unwrap(), Value::Float(2.5));
        assert_eq!(
            try_run("fn main() { return [true, false, true].any() }").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(try_run("fn main() { return [].min() }").unwrap(), Value::Nil);
    }

    #[test]
    fn import_com_alias() {
        // `import X as Y` liga o módulo ao alias.
        assert_eq!(
            try_run("import stats as st fn main(){ return st.mean([1, 2, 3]) }").unwrap(),
            Value::Float(2.0)
        );
        // o nome canónico deixa de estar em scope quando há alias.
        assert!(try_run("import stats as st fn main(){ return stats.mean([1]) }").is_err());
    }

    #[test]
    fn set_nativo() {
        // literal + dedup + len
        assert_eq!(try_run("fn main(){ return len(set{1,2,2,3,1}) }").unwrap(), Value::Int(3));
        // pertença (`in` ≡ contains) e has
        assert_eq!(try_run("fn main(){ return 2 in set{1,2,3} }").unwrap(), Value::Bool(true));
        assert_eq!(try_run("fn main(){ return set{1,2,3}.contains(9) }").unwrap(), Value::Bool(false));
        // add devolve true só se novo; remove devolve true se existia
        assert_eq!(try_run("fn main(){ let s=set{1} return s.add(1) }").unwrap(), Value::Bool(false));
        assert_eq!(try_run("fn main(){ let s=set{1,2} return s.remove(2) }").unwrap(), Value::Bool(true));
        // operações de conjunto (via len para um valor escalar)
        assert_eq!(try_run("fn main(){ return len(set{1,2,3}.union(set{3,4})) }").unwrap(), Value::Int(4));
        assert_eq!(try_run("fn main(){ return len(set{1,2,3}.inter(set{2,3,9})) }").unwrap(), Value::Int(2));
        assert_eq!(try_run("fn main(){ return len(set{1,2,3}.diff(set{2,3})) }").unwrap(), Value::Int(1));
        // igualdade independente da ordem
        assert_eq!(try_run("fn main(){ return set{1,2,3} == set{3,2,1} }").unwrap(), Value::Bool(true));
        assert_eq!(try_run("fn main(){ return set{1,2} == set{1,2,3} }").unwrap(), Value::Bool(false));
        // iteração (for-in): a dedup deixa {5,7}, cuja soma é 12
        assert_eq!(
            try_run("fn main(){ let mut t=0 for x in set{5,5,7} { t = t + x } return t }").unwrap(),
            Value::Int(12)
        );
    }

    #[test]
    fn frame_from_csv_inferencia_e_agg_ignora_null() {
        // CSV → inferência de tipos → agregação global; o null (linha "b,") é ignorado.
        let g = "import data \
            fn main() { \
              let df = data.from_csv(\"k,v\\na,10\\nb,20\\na,30\\nb,\\n\") \
              return df.mean(\"v\") }";
        assert_eq!(try_run(g).unwrap(), Value::Float(20.0)); // (10+20+30)/3, null ignorado
    }

    #[test]
    fn frame_left_join_e_multi_chave() {
        // left join preserva linhas sem match (4 linhas); group_by multi-chave.
        let lj = "import data \
            fn main() { \
              let df = data.from_csv(\"r,v\\nn,1\\ns,2\\nn,3\\ns,4\\n\") \
              let m = data.from_csv(\"r,meta\\nn,9\\n\") \
              return df.join(m, \"r\", \"left\").nrows() }";
        assert_eq!(try_run(lj).unwrap(), Value::Int(4));
        let mk = "import data \
            fn main() { \
              let df = data.from_csv(\"a,b,v\\nx,p,1\\nx,p,3\\nx,q,9\\n\") \
              return df.group_by([\"a\",\"b\"], {\"v\":\"sum\"}).nrows() }";
        assert_eq!(try_run(mk).unwrap(), Value::Int(2));
    }

    #[test]
    fn frame_sort_e_coluna() {
        let s = "import data \
            fn main() { \
              let df = data.from_csv(\"v\\n3\\n1\\n2\\n\") \
              return df.sort(\"v\", false)[\"v\"].to_list() }";
        match try_run(s).unwrap() {
            Value::List(xs) => assert_eq!(
                *xs.borrow(),
                vec![Value::Int(1), Value::Int(2), Value::Int(3)].into()
            ),
            other => panic!("esperava lista, veio {other:?}"),
        }
    }

    #[test]
    fn frame_filter_por_mascara() {
        let src = "import data \
            fn main() { \
              let df = data.from_csv(\"k,v\\na,10\\nb,20\\nc,30\\n\") \
              let m = df[\"v\"] > 15 \
              return df.filter(m).nrows() }";
        assert_eq!(try_run(src).unwrap(), Value::Int(2));
    }
}

#[cfg(test)]
mod r5_ergonomics_tests {
    use super::*;

    #[test]
    fn get_unificado_negativo_e_fora_limites() {
        // `.get` = suave: negativos contam do fim (igual a `[]`), fora dos limites → nil.
        assert_eq!(
            try_run("fn main() { return [10,20,30].get(-1) }").unwrap(),
            Value::Int(30)
        );
        assert_eq!(
            try_run("fn main() { return [10,20,30].get(99) }").unwrap(),
            Value::Nil
        );
        // `[]` continua estrito (erro fora dos limites).
        assert!(try_run("fn main() { return [1,2,3][99] }").is_err());
    }

    #[test]
    fn result_metodos_fluentes() {
        assert_eq!(
            try_run("fn main() { return Ok(7).unwrap_or(0) }").unwrap(),
            Value::Int(7)
        );
        assert_eq!(
            try_run("fn main() { return Err(\"x\").unwrap_or(-1) }").unwrap(),
            Value::Int(-1)
        );
        assert_eq!(
            try_run("fn main() { return Ok(1).is_ok() }").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            try_run("fn main() { return Err(\"e\").is_err() }").unwrap(),
            Value::Bool(true)
        );
    }
}

#[cfg(test)]
mod r4_concurrency_tests {
    use super::*;

    #[test]
    fn chan_unbuffered_faz_rendezvous() {
        // `chan()` é unbuffered: o produtor bloqueia em cada `<-` até o consumidor
        // receber. Soma 0+1+2+3+4 = 10, sem perder nem duplicar mensagens.
        let src = "fn prod(c) { for i in 0..5 { c <- i } close(c) } \
                   fn main() { let c = chan() spawn prod(c) \
                   let mut s = 0 for v in c { s = s + v } return s }";
        assert_eq!(try_run(src).unwrap(), Value::Int(10));
    }

    #[test]
    fn select_send_em_canal_unbuffered_faz_rendezvous() {
        // R5.1: um `case c <- v` num canal unbuffered completa o rendezvous (espera o
        // recetor), igual a `c <- v` — sem assimetria. O valor 42 chega ao `done`.
        let src = "fn recetor(c, done) { let v = <- c  done <- v } \
                   fn main() { let c = chan() let done = chan(1) \
                   spawn recetor(c, done) \
                   select { case c <- 42: { } } \
                   return <- done }";
        assert_eq!(try_run(src).unwrap(), Value::Int(42));
    }

    #[test]
    fn recv_ok_distingue_fechado_de_nil_valor() {
        // Envia `nil` como VALOR e depois fecha. `recv_ok` devolve (nil,true) para o
        // valor e (nil,false) para o fecho — distinção que o `<- c` sozinho não faz.
        let src = "fn prod(c) { c <- nil close(c) } \
                   fn main() { let c = chan(1) spawn prod(c) \
                   let (v1, ok1) = recv_ok(c) let (v2, ok2) = recv_ok(c) \
                   if ok1 && !ok2 { return 1 } return 0 }";
        assert_eq!(try_run(src).unwrap(), Value::Int(1));
    }
}

#[cfg(test)]
mod r1_safety_tests {
    use super::*;

    #[test]
    fn aridade_de_funcao_e_erro_nao_silencio() {
        // Poucos args: E0581 (antes, `zip` deixava `b` por ligar em silêncio).
        let e = try_run("fn f(a, b) { return a } fn main() { return f(1) }").unwrap_err();
        assert!(e.contains("E0581"), "esperava E0581, veio: {e}");
        // Args a mais: também erro.
        let e2 = try_run("fn g(a) { return a } fn main() { return g(1, 2) }").unwrap_err();
        assert!(e2.contains("E0581"), "esperava E0581, veio: {e2}");
        // Aridade certa continua a funcionar.
        assert_eq!(
            try_run("fn f(a, b) { return a + b } fn main() { return f(2, 3) }").unwrap(),
            Value::Int(5)
        );
    }

    #[test]
    fn if_com_condicao_nao_bool_e_erro() {
        // R1: `if 5 { ... }` deixava de coagir para `false` em silêncio → E0505,
        // consistente com o `while`.
        let e = try_run("fn main() { if 5 { return 1 } return 0 }").unwrap_err();
        assert!(e.contains("E0505"), "esperava E0505, veio: {e}");
        // if-expressão idem.
        let e2 = try_run("fn main() { let x = if 5 { 1 } else { 0 } return x }").unwrap_err();
        assert!(e2.contains("E0505"), "esperava E0505, veio: {e2}");
    }

    #[test]
    fn spawn_de_funcao_inexistente_falha_de_imediato_nao_deadlock() {
        // R1: nome errado no `spawn` resolve-se no pai (E0575), em vez de a tarefa
        // não-correr e mascarar a causa num deadlock a jusante.
        let e = try_run("fn main() { let c = chan() spawn naoexiste(c) }").unwrap_err();
        assert!(e.contains("E0575"), "esperava E0575, veio: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: Vec<Value>) -> Value {
        Value::list(items)
    }

    // Função nativa de teste: empurra um valor para uma lista (observa o `defer`).
    fn log_push(args: &[Value]) -> Value {
        if let [Value::List(xs), v] = args {
            xs.borrow_mut().push(v.clone());
        }
        Value::Nil
    }

    #[test]
    fn aritmetica_e_precedencia() {
        assert_eq!(run("fn main() { return 2 + 3 * 4 }"), Value::Int(14));
    }

    #[test]
    fn power_associa_a_direita() {
        assert_eq!(run("fn main() { return 2 ** 3 ** 2 }"), Value::Int(512));
    }

    #[test]
    fn chamada_de_funcao() {
        assert_eq!(
            run("fn add(a, b) { return a + b } fn main() { return add(40, 2) }"),
            Value::Int(42)
        );
    }

    #[test]
    fn recursao_factorial() {
        let src =
            "fn fac(n) { if n < 2 { return 1 } return n * fac(n - 1) } fn main() { return fac(5) }";
        assert_eq!(run(src), Value::Int(120));
    }

    #[test]
    fn if_else() {
        assert_eq!(
            run("fn main() { if 1 < 2 { return 10 } else { return 20 } }"),
            Value::Int(10)
        );
    }

    #[test]
    fn concat_de_strings() {
        assert_eq!(
            run(r#"fn main() { return "a" + "b" }"#),
            Value::Str(Rc::new("ab".to_string()))
        );
    }

    #[test]
    fn for_loop_com_mutacao() {
        // soma dos quadrados de [1..5] = 55 — testa for + assign + aritmética.
        let g = load(
            "fn soma_quadrados(nums) { let mut total = 0 for n in nums { total = total + n * n } return total }",
        );
        let f = lookup(&g, "soma_quadrados").unwrap();
        let nums = list(vec![
            Value::Int(1),
            Value::Int(2),
            Value::Int(3),
            Value::Int(4),
            Value::Int(5),
        ]);
        assert_eq!(call(f, vec![nums]).unwrap(), Value::Int(55));
    }

    #[test]
    fn defer_corre_em_lifo() {
        let g =
            load("fn run(log) { defer log_push(log, 1) defer log_push(log, 2) log_push(log, 3) }");
        g.borrow_mut().define("log_push", Value::Native(log_push));
        let f = lookup(&g, "run").unwrap();
        let log = list(vec![]);
        call(f, vec![log.clone()]).unwrap();
        // 3 corre primeiro; os defers correm em LIFO: 2, depois 1.
        assert_eq!(log, list(vec![Value::Int(3), Value::Int(2), Value::Int(1)]));
    }

    #[test]
    fn closure_captura_o_environment() {
        // a função `dobro` usa `add`, que está no environment global capturado.
        let src = "fn add(a, b) { return a + b } fn dobro(x) { return add(x, x) } fn main() { return dobro(21) }";
        assert_eq!(run(src), Value::Int(42));
    }

    // ─── Falhas que ANTES eram silenciosas, agora apontam a causa raiz ───

    #[test]
    fn divisao_por_zero_e_erro_nao_zero_silencioso() {
        let err = try_run("fn main() { return 10 / 0 }").unwrap_err();
        assert!(err.contains("E0501"), "esperava E0501, veio: {err}");
        assert!(err.contains("division by zero"));
    }

    #[test]
    fn resto_por_zero_e_erro() {
        assert!(try_run("fn main() { return 7 % 0 }")
            .unwrap_err()
            .contains("E0501"));
    }

    // ─── Hardening H1: overflow de inteiros é erro limpo, não panic ───

    #[test]
    fn overflow_de_soma_e_erro_nao_panic() {
        let err = try_run("fn main() { return 9223372036854775807 + 1 }").unwrap_err();
        assert!(err.contains("E0521"), "veio: {err}");
        assert!(err.contains("integer overflow"));
    }

    #[test]
    fn overflow_de_multiplicacao_e_erro() {
        assert!(try_run("fn main() { return 9223372036854775807 * 2 }")
            .unwrap_err()
            .contains("E0521"));
    }

    #[test]
    fn overflow_de_potencia_e_erro() {
        assert!(try_run("fn main() { return 10 ** 100 }")
            .unwrap_err()
            .contains("E0521"));
    }

    #[test]
    fn negar_int_min_e_erro_nao_panic() {
        // -(i64::MIN) transborda; tem de ser erro, não panic.
        let err = try_run("fn main() { let x = 0 - 9223372036854775807 return -x - 1 }");
        // (-9223372036854775807 - 1) = i64::MIN; depois -(i64::MIN) → overflow
        // construímos i64::MIN e negamo-lo:
        let err2 = try_run("fn main() { return -(0 - 9223372036854775807 - 1) }").unwrap_err();
        assert!(err2.contains("E0521"), "veio: {err2}");
        let _ = err;
    }

    #[test]
    fn aritmetica_normal_continua_a_funcionar() {
        assert_eq!(
            run("fn main() { return 1000 * 1000 }"),
            Value::Int(1_000_000)
        );
    }

    // ─── Hardening H3: Result real + `?` que propaga ───

    #[test]
    fn try_desempacota_ok() {
        assert_eq!(
            run("fn f() { let x = Ok(5)? return x } fn main() { return f() }"),
            Value::Int(5)
        );
    }

    #[test]
    fn try_propaga_err_ate_a_funcao() {
        // o `?` em f encontra Err → f retorna Err("boom"); main devolve-o.
        let v = run(r#"fn f() { let x = Err("boom")? return x } fn main() { return f() }"#);
        match v {
            Value::Result(false, e) => assert_eq!(*e, Value::Str(Rc::new("boom".to_string()))),
            other => panic!("esperava Err(\"boom\"), veio {other:?}"),
        }
    }

    #[test]
    fn try_sobre_nao_result_e_erro_nao_no_op() {
        // ANTES: `5?` devolvia 5 (no-op). Agora é um erro explícito.
        assert!(try_run("fn main() { return 5? }")
            .unwrap_err()
            .contains("E0523"));
    }

    #[test]
    fn ok_err_e_helpers() {
        assert_eq!(
            run("fn main() { return unwrap_or(Err(0), 99) }"),
            Value::Int(99)
        );
        assert_eq!(
            run("fn main() { return unwrap_or(Ok(7), 99) }"),
            Value::Int(7)
        );
        assert_eq!(run("fn main() { return is_ok(Ok(1)) }"), Value::Bool(true));
        assert_eq!(
            run("fn main() { return is_err(Err(1)) }"),
            Value::Bool(true)
        );
    }

    #[test]
    fn cadeia_de_propagacao() {
        // g chama f; o Err propaga por ambas as fronteiras de função.
        let src = r#"
            fn f(n) { if n < 0 { return Err("negativo") } return Ok(n) }
            fn g(n) { let v = f(n)? return Ok(v + 1) }
            fn main() { return g(0 - 5) }
        "#;
        match run(src) {
            Value::Result(false, e) => assert_eq!(*e, Value::Str(Rc::new("negativo".to_string()))),
            other => panic!("veio {other:?}"),
        }
    }

    // ─── type / structs: construção, campo, método, self, mutação ───

    #[test]
    fn struct_constroi_e_le_campo() {
        let src = "type P { x: int y: int } fn main() { let p = P { x: 3, y: 4 } return p.x }";
        assert_eq!(run(src), Value::Int(3));
    }

    #[test]
    fn funcao_livre_le_campos() {
        let src = "type P { x: int y: int } \
                   fn dist2(p) { return p.x * p.x + p.y * p.y } \
                   fn main() { let p = P { x: 3, y: 4 } return dist2(p) }";
        assert_eq!(run(src), Value::Int(25)); // 9 + 16
    }

    #[test]
    fn dispatch_de_metodo_com_self() {
        let src = "type Counter { n: int \
                       fn get(self) { return self.n } \
                       fn bumped(self) { return self.n + 1 } } \
                   fn main() { let c = Counter { n: 41 } return c.bumped() }";
        assert_eq!(run(src), Value::Int(42));
    }

    #[test]
    fn mutacao_de_campo() {
        let src = "type Box { v: int } \
                   fn main() { let b = Box { v: 1 } b.v = 99 return b.v }";
        assert_eq!(run(src), Value::Int(99));
    }

    #[test]
    fn campo_inexistente_e_erro() {
        let src = "type P { x: int } fn main() { let p = P { x: 1 } return p.y }";
        assert!(try_run(src).unwrap_err().contains("E0541"));
    }

    #[test]
    fn metodo_inexistente_e_erro() {
        let src = "type P { x: int } fn main() { let p = P { x: 1 } return p.foo() }";
        assert!(try_run(src).unwrap_err().contains("E0542"));
    }

    #[test]
    fn indice_fora_de_alcance_aponta_tamanho() {
        let g = load("fn at(xs, i) { return xs[i] }");
        let f = lookup(&g, "at").unwrap();
        let xs = list(vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
        let err = call(f, vec![xs, Value::Int(5)]).unwrap_err();
        assert_eq!(err.code(), "E0502");
        assert!(err.into_message().contains("3 elements"));
    }

    #[test]
    fn indice_negativo_conta_do_fim() {
        // `-1` é o último elemento; um negativo fora dos limites continua a ser erro E0502.
        let g = load("fn at(xs, i) { return xs[i] }");
        let f = lookup(&g, "at").unwrap();
        let xs = list(vec![Value::Int(10), Value::Int(20), Value::Int(30)]);
        assert_eq!(call(f.clone(), vec![xs.clone(), Value::Int(-1)]).unwrap(), Value::Int(30));
        assert_eq!(call(f.clone(), vec![xs.clone(), Value::Int(-3)]).unwrap(), Value::Int(10));
        assert_eq!(call(f, vec![xs, Value::Int(-9)]).unwrap_err().code(), "E0502");
    }

    #[test]
    fn operacao_entre_tipos_incompativeis_e_erro() {
        // antes: 1 + true devolvia Nil em silêncio.
        let err = try_run(r#"fn main() { return 1 + "x" }"#).unwrap_err();
        assert!(err.contains("E0510"), "veio: {err}");
    }

    #[test]
    fn coercao_int_float_funciona() {
        // operação numérica mista é válida (não é erro): 1 + 2.5 == 3.5
        assert_eq!(run("fn main() { return 1 + 2.5 }"), Value::Float(3.5));
    }

    #[test]
    fn expoente_negativo_inteiro_e_erro_explicito() {
        assert!(try_run("fn main() { return 2 ** -1 }")
            .unwrap_err()
            .contains("E0512"));
    }

    #[test]
    fn atribuir_a_nao_declarado_e_erro() {
        let err = try_run("fn main() { x = 5 return x }").unwrap_err();
        assert!(err.contains("E0426"), "veio: {err}");
    }

    // ─── nil + if let (desempacotamento seguro de opcionais) ───

    #[test]
    fn if_let_desempacota_quando_nao_e_nil() {
        let src =
            "fn first_or(xs, d) { if let v = xs[0] { return v } return d } fn main() { return 0 }";
        let g = load(src);
        let f = lookup(&g, "first_or").unwrap();
        let xs = list(vec![Value::Int(7), Value::Int(8)]);
        assert_eq!(call(f, vec![xs, Value::Int(-1)]).unwrap(), Value::Int(7));
    }

    #[test]
    fn if_let_corre_else_quando_nil() {
        let src = "fn unwrap_or(o, d) { if let v = o { return v } else { return d } } fn main() { return 0 }";
        let g = load(src);
        let f = lookup(&g, "unwrap_or").unwrap();
        assert_eq!(
            call(f.clone(), vec![Value::Nil, Value::Int(42)]).unwrap(),
            Value::Int(42)
        );
        assert_eq!(
            call(f, vec![Value::Int(9), Value::Int(42)]).unwrap(),
            Value::Int(9)
        );
    }

    #[test]
    fn nil_e_um_literal() {
        assert_eq!(run("fn main() { return nil }"), Value::Nil);
    }

    // ─── Controlo de fluxo: while / loop / break / continue ───

    #[test]
    fn while_conta_ate_um_limite() {
        // soma 0+1+2+3+4 = 10 com while
        let src = "fn main() { let mut i = 0 let mut s = 0 while i < 5 { s = s + i i = i + 1 } return s }";
        assert_eq!(run(src), Value::Int(10));
    }

    #[test]
    fn loop_com_break_termina() {
        let src = "fn main() { let mut i = 0 loop { if i == 7 { break } i = i + 1 } return i }";
        assert_eq!(run(src), Value::Int(7));
    }

    #[test]
    fn continue_salta_a_iteracao() {
        // soma só os pares de [0..6): 0+2+4 = 6
        let src = "fn main() { let mut i = 0 let mut s = 0 while i < 6 { let cur = i i = i + 1 if cur % 2 == 1 { continue } s = s + cur } return s }";
        assert_eq!(run(src), Value::Int(6));
    }

    #[test]
    fn break_dentro_de_for() {
        let g = load("fn ate(xs, alvo) { let mut achou = 0 for x in xs { if x == alvo { achou = 1 break } } return achou }");
        let f = lookup(&g, "ate").unwrap();
        let xs = list(vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
        assert_eq!(call(f, vec![xs, Value::Int(2)]).unwrap(), Value::Int(1));
    }

    #[test]
    fn condicao_nao_booleana_e_erro() {
        assert!(try_run("fn main() { while 1 { return 0 } }")
            .unwrap_err()
            .contains("E0505"));
    }

    #[test]
    fn divisao_float_por_zero_segue_ieee_nao_e_erro() {
        // floats: 1.0 / 0.0 = inf (valor bem-definido), não é erro.
        match run("fn main() { return 1.0 / 0.0 }") {
            Value::Float(x) => assert!(x.is_infinite()),
            other => panic!("esperava float inf, veio {other:?}"),
        }
    }

    // ─── Auditoria 2026-12 (achados ALTOS #4/#6/#9/#10) ───

    fn err_of(src: &str) -> String {
        try_run(src).unwrap_err()
    }

    #[test]
    fn anotacao_de_parametro_e_verificada_na_chamada() {
        let e = err_of(r#"fn add(a: int, b: int) -> int { return a + b } fn main() { return add("x", "y") }"#);
        assert!(e.contains("E0554") && e.contains("parameter `a` expects int, got string"), "veio: {e}");
        // int alarga para float; sem anotação continua gradual.
        assert_eq!(try_run("fn f(x: float) -> float { return x } fn main() { return f(2) }").unwrap(), Value::Int(2));
        assert_eq!(try_run(r#"fn g(x) { return x } fn main() { return g("s") }"#).unwrap(), Value::Str(Rc::new("s".into())));
        // `?T` aceita nil; named args também são verificados.
        assert_eq!(try_run("fn h(x: ?int) { return x } fn main() { return h(nil) }").unwrap(), Value::Nil);
        let e = err_of(r#"fn k(n: int) { return n } fn main() { return k(n: "z") }"#);
        assert!(e.contains("E0554"), "veio: {e}");
    }

    // ─── Auditoria 2026-12, item aberto: verificação de tipos PROFUNDA ───

    /// AEP-0057: os erros que só se vêem a correr.
    #[test]
    fn dados_sem_mutacao_erros_em_execucao() {
        let cases = [
            (r#"P { ..dyn_(1) }"#, "E0556", "`P { ..base }` needs a `P` as base, got integer"),
            (r#"P { ..dyn_(Q { x: 1 }) }"#, "E0556", "`P { ..base }` needs a `P` as base, got a `Q`"),
            (r#"P { ..p, x: dyn_("a") }"#, "E0556", "field `P.x` expects int, got string"),
            (r#"[1][dyn_(2)..]"#, "E0502", "slice 2.. out of range: the list has 1 elements"),
            (r#"[1][1..dyn_(0)]"#, "E0502", "slice 1..0 starts after it ends: the list has 1 elements"),
            (r#"[1][-1..]"#, "E0502", "slice -1.. out of range"),
            (r#""abc"[..=3]"#, "E0502", "slice ..=3 out of range: the string has 3 characters"),
            (r#"b"abc"[..4]"#, "E0502", "slice ..4 out of range: the bytes have 3 elements"),
            (r#"[1].with(dyn_(3), 1)"#, "E0502", "index 3 out of range: the list has 1 elements"),
            (r#"[1].without(dyn_(1))"#, "E0502", "index 1 out of range"),
            (r#"[1].with(dyn_("a"), 1)"#, "E0546", "`with` expects (index, value), with an integer index"),
            (r#"{"a": 1}.with(dyn_(1), 1)"#, "E0546", "`with` expects a string key, got integer"),
            (r#"{"a": 1}.with_all(dyn_(1))"#, "E0546", "`with_all` expects a map"),
            (r#"{k: 1 for k in dyn_([1])}"#, "E0548", "map keys must be strings, got integer"),
            (r#"dyn_([1]) + dyn_(1)"#, "E0510", "invalid operation `+` between list and integer"),
            (r#"dyn_(5)[1..]"#, "E0503", "a integer cannot be sliced: `[a..b]` is for list, string, bytes, Tensor and Var"),
        ];
        for (e, code, text) in cases {
            let src = format!(
                "struct P {{ x: int }}\nstruct Q {{ x: int }}\nfn dyn_(x) {{ return x }}\n\
                 fn main() {{ let p = P {{ x: 1 }}  return (p, {e}) }}"
            );
            let got = crate::try_run(&src).unwrap_err().to_string();
            assert!(got.contains(code) && got.contains(text), "{e}: {got}");
        }
    }

    #[test]
    fn anotacao_de_lista_percorre_os_elementos() {
        let id = "fn id(v) { return v } ";
        // parâmetro: o 2.º elemento é string
        let e = err_of(&format!(r#"{id} fn f(xs: [int]) {{ return 0 }} fn main() {{ return f([1, id("a")]) }}"#));
        assert!(e.contains("E0554") && e.contains("expects [int], got list whose element [1] is string"), "veio: {e}");
        // aninhado: aponta o caminho até ao elemento errado
        let e = err_of(&format!("{id} fn f(xs: [[int]]) {{ return 0 }} fn main() {{ return f([[1], [2, id(2.5)]]) }}"));
        assert!(e.contains("got list whose element [1] is list whose element [1] is float"), "veio: {e}");
        // retorno
        let e = err_of(&format!(r#"{id} fn f() -> [string] {{ return ["a", id(1)] }} fn main() {{ return f() }}"#));
        assert!(e.contains("E0555") && e.contains("returned list whose element [1] is integer"), "veio: {e}");
        // set<T> e ?[T]
        let e = err_of(&format!(r#"{id} fn f(s: set<int>) {{ return 0 }} fn main() {{ return f(set{{1, id("x")}}) }}"#));
        assert!(e.contains("E0554") && e.contains("set<int>"), "veio: {e}");
        let e = err_of(&format!("{id} fn f(o: ?[int]) {{ return 0 }} fn main() {{ return f([id(nil)]) }}"));
        assert!(e.contains("E0554") && e.contains("element [0] is nil"), "veio: {e}");
        // o que casa continua a passar (int alarga para float; lista vazia; nil num ?[T])
        assert_eq!(try_run("fn f(xs: [float]) -> int { return len(xs) } fn main() { return f([1, 2.5]) }").unwrap(), Value::Int(2));
        assert_eq!(try_run("fn f(xs: [[int]]) -> int { return len(xs) } fn main() { return f([]) }").unwrap(), Value::Int(0));
        assert_eq!(try_run("fn f(o: ?[int]) { return o } fn main() { return f(nil) }").unwrap(), Value::Nil);
        // campo de struct anotado com [int] (E0556)
        let e = err_of(&format!(r#"{id} struct P {{ xs: [int] }} fn main() {{ return P {{ xs: [1, id("z")] }} }}"#));
        assert!(e.contains("E0556") && e.contains("element [1] is string"), "veio: {e}");
    }

    #[test]
    fn anotacao_de_let_e_verificada_em_runtime() {
        let id = "fn id(v) { return v } ";
        let e = err_of(&format!(r#"{id} fn main() {{ let x: int = id("s")  return x }}"#));
        assert!(e.contains("E0566") && e.contains("`let x` is annotated as int, but the value is string"), "veio: {e}");
        let e = err_of(&format!(r#"{id} fn main() {{ let ys: [int] = [1, id("a")]  return ys }}"#));
        assert!(e.contains("E0566") && e.contains("element [1] is string"), "veio: {e}");
        // dentro de blocos aninhados e de lambdas (corpo clonado: resolvido no momento)
        let e = err_of(&format!(r#"{id} fn main() {{ if true {{ for i in 0..1 {{ let z: bool = id(i) }} }} }}"#));
        assert!(e.contains("E0566"), "veio: {e}");
        let e = err_of(&format!(r#"{id} fn main() {{ let g = fn(x) {{ let z: [int] = x  return z }}  return g([id("q")]) }}"#));
        assert!(e.contains("E0566"), "veio: {e}");
        // tipo do utilizador num let
        let e = err_of(&format!("{id} struct P {{ x: int }} fn main() {{ let p: P = id(3)  return p }}"));
        assert!(e.contains("E0566") && e.contains("annotated as P"), "veio: {e}");
        assert_eq!(try_run("fn main() { let x: ?int = nil  let ys: [int] = [1, 2]  return len(ys) }").unwrap(), Value::Int(2));
    }

    #[test]
    fn nomes_de_tipos_da_stdlib_sao_verificados_pelo_kind() {
        let id = "import linalg fn id(v) { return v } ";
        let e = err_of(&format!("{id} fn f(t: Tensor) {{ return 1 }} fn main() {{ return f(id([1.0])) }}"));
        assert!(e.contains("E0554") && e.contains("expects Tensor, got list"), "veio: {e}");
        let e = err_of(&format!("{id} fn f(t: Frame) {{ return 1 }} fn main() {{ return f(linalg.zeros([2])) }}"));
        assert!(e.contains("E0554") && e.contains("expects Frame, got Tensor"), "veio: {e}");
        let e = err_of(&format!("{id} fn f(t: tensor<f32>) {{ return 1 }} fn main() {{ return f(id(3)) }}"));
        assert!(e.contains("E0554") && e.contains("expects tensor"), "veio: {e}");
        assert_eq!(try_run(&format!("{id} fn f(t: Tensor) {{ return 1 }} fn main() {{ return f(linalg.zeros([2])) }}")).unwrap(), Value::Int(1));
        // um `struct` homónimo declarado no módulo tem precedência sobre o kind da stdlib
        assert_eq!(try_run("struct Tensor { x: int } fn f(t: Tensor) { return t.x } fn main() { return f(Tensor { x: 4 }) }").unwrap(), Value::Int(4));
    }

    /// Tuplos e mapas anotados são verificados por dentro, e a mensagem diz onde (AEP-0043).
    #[test]
    fn anotacoes_de_tuplo_mapa_e_funcao_verificadas_por_dentro() {
        let e = try_run("fn f(t: (int, string)) { return t } fn main() { return f((1, 2)) }").unwrap_err();
        assert!(e.contains("E0554") && e.contains("tuple whose element [1] is integer"), "veio: {e}");
        let e = try_run("fn f(t: (int, int)) { return t } fn main() { return f((1, 2, 3)) }").unwrap_err();
        assert!(e.contains("a tuple of 3 element(s)"), "veio: {e}");
        let e = try_run("fn f(m: map<string, [int]>) { return m } fn main() { return f({\"k\": [1, \"a\"]}) }").unwrap_err();
        assert!(e.contains("key `k` is list whose element [1] is string"), "veio: {e}");
        let e = try_run("fn f(g: fn(int) -> int) { return g } fn main() { return f(1) }").unwrap_err();
        assert!(e.contains("expects function"), "veio: {e}");
        assert_eq!(
            try_run("fn f(g: fn(int) -> int, t: (int, ?int)) -> int { return g(t[0]) } fn main() { return f(fn(x) => x + 1, (1, nil)) }").unwrap(),
            Value::Int(2)
        );
    }

    /// A lista de kinds da stdlib não fica para trás da ponte: todo o `obj("Kind", …)`
    /// de `modules.rs` tem de estar em `STDLIB_OBJECTS`.
    #[test]
    fn stdlib_objects_cobre_os_kinds_da_ponte() {
        let src = include_str!("modules.rs");
        let mut missing = Vec::new();
        for part in src.split("obj(\"").skip(1) {
            if let Some(end) = part.find('"') {
                let kind = &part[..end];
                if kind.chars().all(|c| c.is_ascii_alphanumeric())
                    && !typing::STDLIB_OBJECTS.contains(&kind)
                    && !missing.contains(&kind)
                {
                    missing.push(kind);
                }
            }
        }
        assert!(missing.is_empty(), "kinds da stdlib em falta em typing::STDLIB_OBJECTS: {missing:?}");
    }

    // ─── Auditoria 2026-12, item aberto: computação nativa longa não segura o token ───

    /// Uma tarefa pronta quando um `@` grande começa corre ANTES de `main` retomar
    /// (o matmul corre fora do token). Determinista: o token é entregue por
    /// round-robin no início do matmul — não depende do tempo que o matmul demora.
    #[test]
    fn matmul_grande_nao_segura_o_token() {
        let src = "import linalg \
                   fn vigia(go, feito) { let n = <- go  feito <- n + 1 } \
                   fn main() { linalg.set_gpu_threshold(1073741824) \
                     let go = chan(1)  let feito = chan(1)  spawn vigia(go, feito) \
                     let a = linalg.full([256, 256], 1.0) \
                     go <- 41  let _c = a @ a \
                     let mut r = -1 \
                     select { case v = <- feito: { r = v } default: { r = 0 } } \
                     return r }";
        for _ in 0..5 {
            assert_eq!(try_run(src).unwrap(), Value::Int(42));
        }
        // abaixo do limiar, continua no token (a vigia ainda não correu)
        let small = src.replace("[256, 256]", "[8, 8]");
        assert_eq!(try_run(&small).unwrap(), Value::Int(0));
    }

    /// `gpt.train` (puro Rust, sem callbacks) também corre fora do token.
    #[test]
    fn treino_gpt_nao_segura_o_token() {
        let src = "import gpt \
                   fn vigia(go, feito) { let n = <- go  feito <- n + 1 } \
                   fn main() { let go = chan(1)  let feito = chan(1)  spawn vigia(go, feito) \
                     let g = gpt.new(8, 8, 8, 16, 2, 7) \
                     go <- 1  let _t = train g { data: [1, 2, 3, 4, 1, 2, 3, 4], steps: 2, lr: 0.1 } \
                     let mut r = -1 \
                     select { case v = <- feito: { r = v } default: { r = 0 } } \
                     return r }";
        assert_eq!(try_run(src).unwrap(), Value::Int(2));
    }

    /// Item aberto (canais): 100k canais criados e largados — o registo recicla.
    #[test]
    fn canais_largados_sao_reciclados_ao_nivel_da_linguagem() {
        let src = "fn main() { for i in 0..100000 { let c = chan(1)  c <- i }  let d = chan(1)  return \"${d}\" }";
        assert_eq!(try_run(src).unwrap(), Value::Str(Rc::new("<channel 0>".into())));
    }

    #[test]
    fn anotacao_de_retorno_e_verificada() {
        let e = err_of(r#"fn f() -> int { return "s" } fn main() { return f() }"#);
        assert!(e.contains("E0555") && e.contains("declared to return int, but returned string"), "veio: {e}");
        // cair do fim de uma função `-> int` devolve nil — também é apanhado.
        let e = err_of("fn g() -> int { let _x = 1 } fn main() { return g() }");
        assert!(e.contains("E0555"), "veio: {e}");
        let e = err_of("fn r() -> Result { return 5 } fn main() { return r() }");
        assert!(e.contains("E0555") && e.contains("Result"), "veio: {e}");
        assert!(matches!(try_run("fn r() -> Result { return Ok(1) } fn main() { return r() }").unwrap(), Value::Result(true, _)));
    }

    #[test]
    fn literal_de_struct_e_validado_contra_a_declaracao() {
        let base = "struct P { x: int  y: string } ";
        let e = err_of(&format!(r#"{base} fn main() {{ return P {{ x: 1, y: "a", bogus: 5 }} }}"#));
        assert!(e.contains("E0556") && e.contains("no field `bogus`"), "veio: {e}");
        let e = err_of(&format!("{base} fn main() {{ return P {{ x: 1 }} }}"));
        assert!(e.contains("E0556") && e.contains("missing field(s): y"), "veio: {e}");
        let e = err_of(&format!(r#"{base} fn main() {{ return P {{ x: "s", y: "a" }} }}"#));
        assert!(e.contains("E0556") && e.contains("`P.x` expects int, got string"), "veio: {e}");
        let e = err_of(&format!(r#"{base} fn main() {{ let p = P {{ x: 1, y: "a" }}  p.x = "s" }}"#));
        assert!(e.contains("E0556"), "veio: {e}");
        let e = err_of(&format!(r#"{base} fn main() {{ let p = P {{ x: 1, y: "a" }}  p.y += 1 }}"#));
        assert!(e.contains("E0510") || e.contains("E0556"), "veio: {e}");
    }

    #[test]
    fn parametro_de_contrato_rejeita_quem_nao_o_implementa() {
        let src = r#"
            contract Area { fn area(self) -> int }
            struct R { w: int }
            struct Q { w: int }
            impl Area for R { fn area(self) -> int { return self.w } }
            fn total(x: Area) -> int { return x.area() }
        "#;
        assert_eq!(try_run(&format!("{src} fn main() {{ return total(R {{ w: 3 }}) }}")).unwrap(), Value::Int(3));
        for bad in ["Q { w: 1 }", "42"] {
            let e = err_of(&format!("{src} fn main() {{ return total({bad}) }}"));
            assert!(e.contains("E0554") && e.contains("contract Area"), "veio: {e}");
        }
    }

    #[test]
    fn callbacks_que_mutam_a_lista_nao_dao_panico() {
        // Antes: double-borrow do RefCell → E0500 (bug interno).
        for m in ["find(fn(x) { xs.push(9)  return false })",
                  "position(fn(x) { xs.push(9)  return false })",
                  "sort_by(fn(x) { xs.push(9)  return x })",
                  "flat_map(fn(x) { xs.push(9)  return [x] })"] {
            let r = try_run(&format!("fn main() {{ let xs = [1, 2, 3]  let _r = xs.{m}  return len(xs) }}"));
            assert_eq!(r, Ok(Value::Int(6)), "{m}");
        }
    }

    #[test]
    fn atribuicao_composta_reverifica_o_lugar_depois_do_rhs() {
        let e = err_of("fn main() { let xs = [1]  xs[0] += xs.pop()  return xs }");
        assert!(e.contains("E0502") && e.contains("shrank"), "veio: {e}");
        assert!(!e.contains("E0500"), "veio: {e}");
        // a escrita no mapa não desaparece em silêncio: a chave é re-inserida.
        let src = r#"fn main() { let m = {"a": 1}  m["a"] += m.remove("a")  return m["a"] }"#;
        assert_eq!(try_run(src).unwrap(), Value::Int(2));
    }

    /// Escreve um módulo `lib.az` numa directoria temporária e corre `main_src` lá.
    fn run_with_lib(tag: &str, lib_src: &str, main_src: &str) -> Result<Value, String> {
        let dir = std::env::temp_dir().join(format!("ayize-modtest-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lib.az"), lib_src).unwrap();
        let main = dir.join("main.az");
        std::fs::write(&main, main_src).unwrap();
        let r = try_run_file(&main);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    const LIB: &str = r#"
        struct P { x: int }
        impl P { fn get(self) -> int { return self.x } }
        fn mk() { return P { x: 7 } }
        fn _secret() { return "s" }
    "#;

    #[test]
    fn metodos_de_tipo_importado_resolvem_no_modulo_que_o_define() {
        let r = run_with_lib("ok", LIB, "import lib\nfn main() { return lib.mk().get() }");
        assert_eq!(r, Ok(Value::Int(7)));
    }

    #[test]
    fn struct_homonimo_do_chamador_nao_sequestra_o_tipo_importado() {
        let main = r#"import lib
            struct P { x: int }
            impl P { fn get(self) -> int { return 999 } }
            fn main() { let mine = P { x: 1 }  return [lib.mk().get(), mine.get()] }"#;
        let r = run_with_lib("hijack", LIB, main).unwrap();
        assert_eq!(crate::value::display(&r), "[7, 999]");
        // e o tipo importado tem identidade qualificada.
        let r = run_with_lib("qual", LIB, "import lib\nfn main() { return str(lib.mk()) }").unwrap();
        assert_eq!(crate::value::display(&r), "lib.P { x: 7 }");
        // um parâmetro `p: P` do chamador NÃO aceita o `lib.P` (tipos distintos).
        let main = "import lib\nstruct P { x: int }\nfn f(p: P) { return 1 }\nfn main() { return f(lib.mk()) }";
        let e = run_with_lib("distinct", LIB, main).unwrap_err();
        assert!(e.contains("E0554") && e.contains("lib.P"), "veio: {e}");
    }

    #[test]
    fn unwrap_or_e_estrito() {
        assert_eq!(try_run("fn main() { return unwrap_or(Ok(7), 0) }").unwrap(), Value::Int(7));
        assert_eq!(try_run(r#"fn main() { return unwrap_or(Err("e"), 0) }"#).unwrap(), Value::Int(0));
        let e = err_of("fn main() { return unwrap_or(5, 0) }");
        assert!(e.contains("E0531") && e.contains("expects a Result"), "veio: {e}");
        let e = err_of("fn main() { return Ok(1).unwrap_or() }");
        assert!(e.contains("E0533"), "veio: {e}");
    }

    #[test]
    fn membros_com_underscore_sao_privados_ao_modulo() {
        let e = run_with_lib("priv", LIB, "import lib\nfn main() { return lib._secret() }").unwrap_err();
        assert!(e.contains("E0557") && e.contains("private"), "veio: {e}");
    }

    // ─── Auditoria 2026-12 (achados MÉDIOS do núcleo) ───

    #[test]
    fn parallel_rejeita_mutacao_por_metodo_de_captura() {
        // #8: `xs.push(v)` sobre uma lista capturada corria numa CÓPIA no worker — a
        // mutação perdia-se em silêncio. Agora é E0558 (com o caminho certo na mensagem).
        for (src, nome) in [
            ("import parallel\nfn main() { let seen = []  return parallel.map([1, 2], fn(x) { seen.push(x)  return x }) }", "seen"),
            ("import parallel\nfn main() { let m = {}  let t = parallel.go(fn() { m.merge({\"a\": 1})  return 1 })  return t.wait() }", "m"),
            ("import parallel\nfn main() { let s = set{}  return parallel.map([1], fn(x) { s.add(x)  return x }) }", "s"),
            ("import parallel\nfn main() { let o = {\"xs\": []}  return parallel.map([1], fn(x) { o[\"xs\"].push(x)  return x }) }", "o"),
        ] {
            let e = err_of(src);
            assert!(e.contains("E0558") && e.contains(nome) && e.contains("queue"), "veio: {e}");
        }
        // locais da função, métodos NÃO-mutantes e handles partilhados (queue) são OK.
        let v = try_run("import parallel\nfn main() { let base = [3, 1]  return parallel.map([1, 2], fn(x) { let a = []  a.push(x)  return len(a) + base.sort()[0] }) }").unwrap();
        assert_eq!(value::display(&v), "[2, 2]");
        let v = try_run("import parallel\nimport queue\nfn main() { let q = queue.new()  let t = parallel.go(fn() { q.push(7)  return 0 })  t.wait()  return q.pop() }").unwrap();
        assert_eq!(v, Value::Int(7));
    }

    #[test]
    fn regex_orcamento_de_passos_e_erro_com_codigo() {
        // `.*b|a` sobre "aaaa…" re-varre o texto a cada procura de `find_all` (O(n²·m)):
        // o orçamento global esgota e o método falha com E0588 — nunca uma lista truncada.
        for metodo in ["find_all(t)", "replace_all(t, \"#\")", "split(t)"] {
            let src = format!(
                "import regex\nfn main() {{ let re = regex.new(\".*b|a\")?  let t = \"a\".repeat(200000)  return re.{metodo} }}"
            );
            let e = err_of(&src);
            assert!(e.contains("E0588") && e.contains("budget"), "{metodo}: veio {e}");
        }
        // uma só procura é linear: o mesmo padrão e texto com `find` não esgota nada.
        let v = try_run("import regex\nfn main() { let re = regex.new(\".*b|a\")?  return re.find(\"a\".repeat(200000)) }").unwrap();
        assert_eq!(value::display(&v), "a");
    }

    #[test]
    fn limites_de_alocacao_sao_erros_valor() {
        let e = err_of(r#"fn main() { return "ab".repeat(9000000000000000000) }"#);
        assert!(e.contains("E0559") && e.contains("limit"), "veio: {e}");
        let e = err_of(r#"fn main() { return "ab".repeat(1073741824) }"#);
        assert!(e.contains("E0559"), "veio: {e}");
        let e = err_of("fn main() { return 0..10000000000 }");
        assert!(e.contains("E0559") && e.contains("for"), "veio: {e}");
        let e = err_of("fn main() { return -9223372036854775807..9223372036854775807 }");
        assert!(e.contains("E0559"), "veio: {e}");
        // um `for` sobre um range enorme é preguiçoso: não materializa.
        assert_eq!(try_run("fn main() { let mut n = 0  for i in 0..10000000000 { n = n + 1  if i == 3 { break } }  return n }").unwrap(), Value::Int(4));
    }

    #[test]
    fn nan_ordena_para_o_fim_e_propaga_em_min_max() {
        let d = |s: &str| value::display(&try_run(s).unwrap());
        assert_eq!(d("import math\nfn main() { return [3.0, math.nan, 1.0, math.nan, 2.0].sort() }"), "[1.0, 2.0, 3.0, NaN, NaN]");
        assert_eq!(d("import math\nfn main() { return [math.nan, 3.0, 1.0].sort_desc() }"), "[3.0, 1.0, NaN]");
        assert_eq!(d("import math\nfn main() { return [1.0, math.nan].max() }"), "NaN");
        assert_eq!(d("import math\nfn main() { return [math.nan, 1.0].min() }"), "NaN");
        assert_eq!(d("fn main() { return [1.0, 3, 2.5].max() }"), "3.0");
    }

    /// Em cada largura, o que passa do limite é E0521 a correr, e nunca dá a volta (AEP-0043, F2).
    #[test]
    fn numeros_de_tamanho_fixo_nao_dao_a_volta() {
        for (t, min, max) in [
            ("i8", "-128", "127"),
            ("i16", "-32768", "32767"),
            ("i32", "-2147483648", "2147483647"),
            ("int", "-9223372036854775808", "9223372036854775807"),
            ("u8", "0", "255"),
            ("u16", "0", "65535"),
            ("u32", "0", "4294967295"),
            ("u64", "0", "18446744073709551615"),
        ] {
            let run = |e: &str| try_run(&format!("fn main() {{ let min: {t} = {min} let max: {t} = {max} return {e} }}"));
            for e in ["max + 1", "min - 1", "max * 2", "max ** 9", "1 << 64", "max >> 64", "1 << -1"] {
                let r = run(e).unwrap_err();
                assert!(r.contains("[E0521]"), "{t}: {e}: {r}");
            }
            for e in ["max / 0", "max % 0"] {
                let r = run(e).unwrap_err();
                assert!(r.contains("zero"), "{t}: {e}: {r}");
            }
            for (e, want) in [("max - 1 + 1", max), ("min + 1 - 1", min), ("max / 1", max), ("max ^ 0", max), ("~min", max), ("~max", min)] {
                assert_eq!(value::display(&run(e).unwrap()), want, "{t}: {e}");
            }
            if min != "0" {
                assert!(run("-min").unwrap_err().contains("[E0521]"), "{t}");
                assert!(run("min / -1").unwrap_err().contains("[E0521]"), "{t}");
                assert_eq!(value::display(&run("-max - 1").unwrap()), min, "{t}");
            }
            // Pelo valor da closure, onde o tipo do literal só se sabe a correr.
            assert!(run("(fn(x) => x + 1)(max)").unwrap_err().contains("[E0521]"), "{t}");
        }
    }

    #[test]
    fn literal_i64_min_e_valido() {
        assert_eq!(try_run("fn main() { return -9223372036854775808 }").unwrap(), Value::Int(i64::MIN));
        assert_eq!(try_run("fn main() { match -9223372036854775808 { -9223372036854775808 => { return 1 }, _ => { return 0 } } }").unwrap(), Value::Int(1));
        // sem o `-` (ou com um `**` a ligar mais forte) é um `u64`, que não tem negativos.
        assert_eq!(value::display(&try_run("fn main() { return 9223372036854775808 }").unwrap()), "9223372036854775808");
        let e = try_run("fn main() { return -9223372036854775808 ** 1 }").unwrap_err();
        assert!(e.contains("no negative values"), "veio: {e}");
        assert!(try_run("fn main() { return 92233720368547758080 }").is_err());
    }

    #[test]
    fn indexar_string_por_caracter() {
        let d = |s: &str| value::display(&try_run(s).unwrap());
        // ASCII grande (caminho rápido), não-ASCII grande (índice em cache), curta.
        assert_eq!(d(r#"fn main() { let a = "x".repeat(100) + "yz"  return a[0] + a[100] + a[-1] }"#), "xyz");
        assert_eq!(d(r#"fn main() { let u = "é".repeat(70) + "ñ"  let a = "x".repeat(80)  return u[70] + a[3] + u[-2] + u[0] }"#), "ñxéé");
        assert_eq!(d(r#"fn main() { return "ação"[1] + "ação"[-1] }"#), "ço");
        let e = err_of(r#"fn main() { let u = "é".repeat(70)  return u[70] }"#);
        assert!(e.contains("E0502") && e.contains("70 characters"), "veio: {e}");
    }

    #[test]
    #[cfg(feature = "sql")]
    fn sqlite_leitor_recusa_wal_nao_vazio() {
        let dir = std::env::temp_dir().join(format!("ayize-walread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("x.db");
        std::fs::write(&db, b"garbage").unwrap();
        std::fs::write(dir.join("x.db-wal"), b"walframes").unwrap();
        let src = format!("import sql\nfn main() {{ return sql.sqlite(\"{}\") }}", db.display());
        let v = try_run(&src).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        match v {
            Value::Result(false, e) => {
                let e = value::display(&e);
                assert!(e.contains("-wal") && e.contains("checkpoint"), "veio: {e}");
            }
            other => panic!("esperava Err, veio {}", value::display(&other)),
        }
    }

    #[test]
    fn e0531_nomeia_o_valor_capturado_que_nao_atravessa() {
        // Antes: `spawn go prod(c)` dava "go: a função é um canal" — errado (a função não é
        // um canal: USA um), em português sem AYIZE_LANG=pt, e sem dizer QUAL variável.
        let e = err_of("fn prod(c) { c <- 1 }\nfn main() { let c = chan(1)\nlet t = spawn go prod(c)\nreturn t.wait() }");
        assert!(e.contains("E0531") && e.contains("go: the task uses `c`, which is a channel"), "veio: {e}");
        assert!(e.contains("queue"), "a dica deve apontar a `queue`: {e}");
        assert!(!e.contains("a função"), "mensagem ainda em português: {e}");

        // Uma `Task` capturada: a dica aponta o `t.wait()`.
        let e = err_of("fn f() { return 1 }\nfn main() { let t = spawn go f()\nlet r = spawn go fn() { return t.wait() }()\nreturn r.wait() }");
        assert!(e.contains("uses `t`, which is a `Task`") && e.contains("t.wait()"), "veio: {e}");

        // Dentro de um contentor: diz ONDE está o valor (índice / chave).
        let e = err_of("fn main() { let xs = [1, chan(1)]\nlet t = spawn go fn() { return len(xs) }()\nreturn t.wait() }");
        assert!(e.contains("uses `xs`, which contains an element [1] that is a channel"), "veio: {e}");
        let e = err_of("fn main() { let m = {\"k\": chan(1)}\nlet t = spawn go fn() { return len(m) }()\nreturn t.wait() }");
        assert!(e.contains("uses `m`, which contains key `k` whose value is a channel"), "veio: {e}");

        // parallel.map: o elemento, pelo índice.
        let e = err_of("import parallel\nfn main() { return parallel.map([1, chan(1)], fn(x) => x) }");
        assert!(e.contains("E0531") && e.contains("parallel.map: element 1 is a channel"), "veio: {e}");

        // O E0558 mantém o código e passa a inglês.
        let e = err_of("fn main() { let mut n = 0\nlet t = spawn go fn() { n = n + 1 }()\nreturn t.wait() }");
        assert!(e.contains("E0558") && e.contains("go: the task mutates captured variable(s) {n}"), "veio: {e}");
    }

    // ─── deque / heap (F1) ───

    #[test]
    fn heap_rejeita_prioridades_sem_ordem_total() {
        for (src, code, frag) in [
            ("import heap\nfn main() { let h = heap.min()  h.push(\"x\", 0.0 / 0.0) }", "E0534", "NaN"),
            ("import heap\nfn main() { let h = heap.min()  h.push(\"a\", 1)  h.push(\"b\", \"z\") }", "E0546", "same type"),
            ("import heap\nfn main() { let h = heap.min()  h.push(\"a\", (1, 2))  h.push(\"b\", (1, \"z\")) }", "E0546", "(number, number)"),
            ("import heap\nfn main() { let h = heap.min()  h.push(\"a\", nil) }", "E0531", "nil"),
            ("import heap\nfn main() { let h = heap.min(fn(x) => x)  h.push(1, 2) }", "E0546", "key function"),
            ("import heap\nfn main() { heap.max(3) }", "E0531", "key function"),
            ("import heap\nfn main() { heap.min().popp() }", "E0542", "pop_with_priority"),
        ] {
            let e = err_of(src);
            assert!(e.contains(code) && e.contains(frag), "{src}\nveio: {e}");
        }
        // Esvaziada, a heap aceita outro tipo de prioridade (não há estado escondido).
        let v = try_run("import heap\nfn main() { let h = heap.min()  h.push(1)  h.pop()  h.push(\"s\")  return h.pop() }").unwrap();
        assert_eq!(value::display(&v), "s");
    }

    #[test]
    fn heap_key_fn_pode_ler_a_propria_heap() {
        // A função de chave corre sem a heap emprestada (senão: `already borrowed`).
        let v = try_run("import heap\nfn main() { let mut h = nil  h = heap.min(fn(x) => x - h.len())  h.push(5)  h.push(5)  return h.pop_with_priority() }").unwrap();
        assert_eq!(value::display(&v), "(4, 5)");
    }

    #[test]
    fn deque_erros_de_argumentos() {
        for (src, code) in [
            ("import deque\nfn main() { deque.new(maxlen: -1) }", "E0534"),
            ("import deque\nfn main() { deque.new(max: 2) }", "E0581"),
            ("import deque\nfn main() { deque.new(5) }", "E0531"),
            ("import deque\nfn main() { deque.new().get(\"0\") }", "E0531"),
            ("import deque\nfn main() { deque.new().push_back() }", "E0533"),
            ("import deque\nfn main() { deque.new().append(1) }", "E0542"),
        ] {
            let e = err_of(src);
            assert!(e.contains(code), "{src}\nveio: {e}");
        }
        // Uma deque que se contém a si própria imprime `<cycle>` em vez de rebentar a stack.
        let v = try_run("import deque\nfn main() { let d = deque.new()  d.push_back(d)  return str(d) }").unwrap();
        assert_eq!(value::display(&v), "deque([<cycle>])");
    }

    // ─── iter / func (F3) ───

    #[test]
    fn iter_erros_sao_valores_com_codigo_e_nunca_panico() {
        for (src, code, frag) in [
            ("import iter\nfn main() { return iter.count().collect() }", "E0546", "never ends"),
            ("import iter\nfn main() { return iter.repeat(1).map(fn(x) => x).count() }", "E0546", "take"),
            ("import iter\nfn main() { return iter.count().chain([1]).reduce(fn(a, b) => a + b, 0) }", "E0546", "never ends"),
            ("import iter\nfn main() { let mut m = nil  m = iter.range(3).map(fn(x) => m.next())  return m.collect() }", "E0546", "already being advanced"),
            ("import iter\nfn main() { return iter.count(9223372036854775806).take(3).collect() }", "E0521", "overflow"),
            ("import iter\nfn main() { return iter.count(0, 0) }", "E0534", "step"),
            ("import iter\nfn main() { return iter.range(1, 5, 0) }", "E0534", "step"),
            ("import iter\nfn main() { return iter.range(5).take(-1) }", "E0534", ">= 0"),
            ("import iter\nfn main() { return iter.range(5).filter(fn(x) => x).collect() }", "E0531", "bool"),
            ("import iter\nfn main() { return iter.range(0).reduce(fn(a, b) => a + b) }", "E0546", "initial value"),
            ("import iter\nfn main() { return iter.from(5) }", "E0531", "list"),
            ("import iter\nfn main() { return iter.range(3).map(3) }", "E0531", "function"),
            ("import iter\nfn main() { return iter.range(3).sum() }", "E0542", "terminals"),
            ("import func\nfn main() { return func.compose() }", "E0533", "at least one"),
            ("import func\nfn main() { return func.compose(fn(x) => x, 2) }", "E0531", "function"),
            ("import func\nfn main() { return func.partial(1, 2) }", "E0531", "function"),
        ] {
            let e = err_of(src);
            assert!(e.contains(code) && e.contains(frag), "{src}\nveio: {e}");
        }
    }

    #[test]
    fn iter_e_preguicoso_e_de_passagem_unica() {
        // Nada corre até ao terminal; depois de consumido, fica vazio.
        let v = try_run("import iter\nfn main() { let mut n = 0  let it = iter.from([1, 2, 3]).map(fn(x) { n = n + 1  return x })  let a = n  let b = it.collect()  return (a, b, n, it.collect()) }").unwrap();
        assert_eq!(value::display(&v), "(0, [1, 2, 3], 3, [])");
        // Snapshot: mutar a lista depois de criar o iterador não muda o que ele produz.
        let v = try_run("import iter\nfn main() { let xs = [1, 2]  let it = iter.from(xs)  xs.push(3)  return it.collect() }").unwrap();
        assert_eq!(value::display(&v), "[1, 2]");
        // `find`/`any` param cedo numa fonte infinita; `for` com `break` também.
        let v = try_run("import iter\nfn main() { let mut s = 0  for x in iter.count() { if x > 4 { break }  s += x }  return (s, iter.count(1).find(fn(x) => x % 7 == 0)) }").unwrap();
        assert_eq!(value::display(&v), "(10, 7)");
    }

    // ─── F5: genéricos apagados em runtime ───

    #[test]
    fn genericos_sem_bound_aceitam_tudo_e_sombreiam_structs() {
        // `T` sem bound aceita qualquer valor — mesmo com um `struct T` no módulo
        // (o parâmetro de tipo sombreia o nome; sem isto, `x: T` exigia o struct).
        let src = "struct T { a: int } fn id<T>(x: T) -> T { return x } fn main() { return (id(1), id(\"s\")) }";
        assert_eq!(value::display(&try_run(src).unwrap()), "(1, s)");
        let src = "struct Caixa<T> { v: T } impl Caixa<T> { fn get(self) -> T { return self.v } } \
                   fn main() { return (Caixa { v: 1 }.get(), Caixa { v: [2] }.get()) }";
        assert_eq!(value::display(&try_run(src).unwrap()), "(1, [2])");
    }

    #[test]
    fn genericos_com_bound_exigem_o_contrato() {
        let base = "contract Show { fn show(self) -> string } contract Eq2 { fn eq2(self, o) -> bool } \
                    struct P { x: int } impl Show for P { fn show(self) -> string { return \"P\" } } ";
        let ok = format!("{base} fn m<T: Show>(x: T) -> string {{ return x.show() }} fn main() {{ return m(P {{ x: 1 }}) }}");
        assert_eq!(value::display(&try_run(&ok).unwrap()), "P");
        let e = err_of(&format!("{base} fn m<T: Show>(x: T) {{ return 1 }} fn main() {{ return m(3) }}"));
        assert!(e.contains("E0554") && e.contains("expects contract Show"), "veio: {e}");
        // Vários bounds: o valor tem de satisfazer TODOS.
        let e = err_of(&format!("{base} fn m<T: Show + Eq2>(x: T) {{ return 1 }} fn main() {{ return m(P {{ x: 1 }}) }}"));
        assert!(e.contains("E0554") && e.contains("contract Show + contract Eq2"), "veio: {e}");
        // O bound do struct chega aos métodos do `impl Caixa<T>`.
        let e = err_of(&format!(
            "{base} struct Caixa<T: Show> {{ v: T }} impl Caixa<T> {{ fn com(self, n: T) {{ return 1 }} }} \
             fn main() {{ return Caixa {{ v: P {{ x: 1 }} }}.com(5) }}"
        ));
        assert!(e.contains("E0554") && e.contains("expects contract Show"), "veio: {e}");
    }

    // ─── @property / @setter (F4) ───

    #[test]
    fn property_declaracoes_invalidas_dao_e0611() {
        for (src, frag) in [
            ("struct C { r: int }\nimpl C { @property\nfn r(self) { return 1 } }\nfn main() { }", "both a field"),
            ("struct C { r: int }\nimpl C { @property\nfn a(self) { return 1 }\nfn a(self) { return 2 } }\nfn main() { }", "both a method"),
            ("struct C { r: int }\nimpl C { @setter\nfn a(self, v) { self.r = v } }\nfn main() { }", "no matching"),
            ("struct C { r: int }\nimpl C { @property\nfn a(self) { return 1 } }\nimpl C { @property\nfn a(self) { return 2 } }\nfn main() { }", "two `@property`"),
            ("struct C { r: int }\nimpl C { @property\nfn a(self, x) { return x } }\nfn main() { }", "takes only `self`"),
            ("struct C { r: int }\nimpl C { @property\nfn a(self) { return 1 }\n@setter\nfn a(self) { } }\nfn main() { }", "new value"),
            ("struct C { r: int }\nimpl C { @cached\nfn a(self) { return 1 } }\nfn main() { }", "unknown annotation"),
            ("struct C { r: int }\nimpl C { @property @setter\nfn a(self) { return 1 } }\nfn main() { }", "not both"),
        ] {
            let e = err_of(src);
            assert!(e.contains("E0611") && e.contains(frag), "{src}\nveio: {e}");
        }
    }

    #[test]
    fn property_uso_errado_da_e0612() {
        let base = "struct C { r: int }\nimpl C {\n@property\nfn dobro(self) { return self.r * 2 }\n@property\nfn pos(self) { return self.r }\n@setter\nfn pos(self, v) { if v < 0 { return Err(\"negativo\") }\nself.r = v\nreturn Ok(nil) }\n}\n";
        for (main, frag) in [
            ("fn main() { let c = C { r: 1 }  c.dobro = 3 }", "read-only"),
            ("fn main() { let c = C { r: 1 }  c.dobro += 3 }", "read-only"),
            ("fn main() { let c = C { r: 1 }  return c.dobro() }", "without parentheses"),
            ("fn main() { let c = C { r: 1 }  c.pos = -5 }", "returned Err(negativo)"),
        ] {
            let e = err_of(&format!("{base}{main}"));
            assert!(e.contains("E0612") && e.contains(frag), "{main}\nveio: {e}");
        }
        // O caminho feliz: leitura, escrita, composta; a propriedade não é um campo nem
        // entra no literal.
        let v = try_run(&format!("{base}fn main() {{ let c = C {{ r: 2 }}  c.pos = 5  c.pos += 1  return (c.dobro, c.r, c) }}")).unwrap();
        assert_eq!(value::display(&v), "(12, 6, C { r: 6 })");
        let e = err_of(&format!("{base}fn main() {{ return C {{ r: 1, dobro: 2 }} }}"));
        assert!(e.contains("E0556"), "veio: {e}");
    }

    #[test]
    fn property_aparece_no_reflect_e_nao_satisfaz_contratos() {
        let v = try_run("struct C { r: int }\nimpl C {\n@property\nfn d(self) { return self.r * 2 }\nfn m(self) { return 1 }\n}\nfn main() { let t = reflect(C)  return (t.fields, t.methods, t.properties) }").unwrap();
        assert_eq!(value::display(&v), "([r], [m], [d])");
    }
}
