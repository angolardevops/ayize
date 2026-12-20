//! Tipagem **gradual verificada em runtime** + identidade de tipos por módulo.
//!
//! PORQUÊ: antes desta camada, as anotações (`fn f(a: int) -> int`, `struct P { x: int }`,
//! `fn g(x: Area)`) eram só documentação: `add("x", "y")` devolvia `"xy"`, um `-> int`
//! devolvia uma string, e `P { x: "s", bogus: 5 }` passava. Uma anotação que não é
//! verificada é uma promessa falsa (pilar Graydon: sem falha silenciosa). Aqui:
//!
//! - cada função/método com anotações ganha uma [`Sig`] (resolvida UMA vez, na definição),
//!   verificada em cada chamada (E0554 argumento, E0555 retorno);
//! - cada `struct`/`type` regista um [`TypeInfo`] (campos tipados, métodos, env do módulo
//!   que o DEFINE) — usado para validar literais/atribuições de campo (E0556) e para o
//!   despacho de métodos no módulo de origem (sem *hijack* por um `struct P` homónimo);
//! - os tipos declarados num módulo importado têm identidade qualificada (`lib.P`).
//!
//! Gradual: código sem anotações não paga nada além de um lookup; nomes de tipo que
//! não são primitivos nem tipos/contratos/enums declarados no módulo NÃO são verificados.
//! Verificação SUPERFICIAL de contentores: `[int]` exige uma lista, não percorre os
//! elementos (O(1) por chamada — percorrer seria O(n) em cada chamada).
//!
//! Os registos são por-thread (`thread_local`): o interpretador usa `Rc` e cada tarefa
//! (`spawn`) reconstrói o seu env (e portanto os seus registos) na sua thread.

use crate::env::Env;
use crate::value::{type_name, Value};
use ayize_parser::ast::{Block, Program, Type};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// O que um valor tem de ser para satisfazer uma anotação (resolvida na definição).
#[derive(Debug, Clone)]
pub(crate) enum Check {
    Any,
    Int,
    /// `float` aceita também `int` (alargamento numérico sem perda de sentido).
    Float,
    Str,
    /// `char`: uma string de exactamente 1 carácter.
    Char,
    Bool,
    Nil,
    List,
    Map,
    Set,
    Tuple,
    Fn,
    Result,
    Chan,
    /// Instância de um struct/type declarado: identidade QUALIFICADA (`P` ou `lib.P`).
    Struct(Rc<str>),
    /// Qualquer struct cujo tipo tenha TODOS os métodos do contrato (estrutural, como
    /// as interfaces de Go — um `impl Area for R` declarado também o garante).
    Contract { name: Rc<str>, methods: Rc<Vec<String>> },
    /// Valor de um `enum` declarado (pelo nome do enum).
    Enum(Rc<str>),
    /// `?T`: `nil` ou `T`.
    Optional(Box<Check>),
}

impl Check {
    pub(crate) fn describe(&self) -> String {
        match self {
            Check::Any => "any".into(),
            Check::Int => "int".into(),
            Check::Float => "float".into(),
            Check::Str => "string".into(),
            Check::Char => "char".into(),
            Check::Bool => "bool".into(),
            Check::Nil => "nil".into(),
            Check::List => "list".into(),
            Check::Map => "map".into(),
            Check::Set => "set".into(),
            Check::Tuple => "tuple".into(),
            Check::Fn => "function".into(),
            Check::Result => "Result".into(),
            Check::Chan => "chan".into(),
            Check::Struct(q) => q.to_string(),
            Check::Contract { name, .. } => format!("contract {name}"),
            Check::Enum(n) => n.to_string(),
            Check::Optional(c) => format!("?{}", c.describe()),
        }
    }

    pub(crate) fn matches(&self, v: &Value) -> bool {
        match self {
            Check::Any => true,
            Check::Int => matches!(v, Value::Int(_)),
            Check::Float => matches!(v, Value::Float(_) | Value::Int(_)),
            Check::Str => matches!(v, Value::Str(_)),
            Check::Char => matches!(v, Value::Str(s) if s.chars().count() == 1),
            Check::Bool => matches!(v, Value::Bool(_)),
            Check::Nil => matches!(v, Value::Nil),
            Check::List => matches!(v, Value::List(_)),
            Check::Map => matches!(v, Value::Map(_)),
            Check::Set => matches!(v, Value::Set(_)),
            Check::Tuple => matches!(v, Value::Tuple(_)),
            Check::Fn => matches!(
                v,
                Value::Closure { .. }
                    | Value::Native(_)
                    | Value::NativeFn(_)
                    | Value::NativeClosure(_)
                    | Value::EnumCtor { .. }
            ),
            Check::Result => matches!(v, Value::Result(..)),
            Check::Chan => match v {
                Value::Channel(_) => true,
                Value::Object { type_name, .. } => type_name.as_str() == "Queue",
                _ => false,
            },
            Check::Struct(q) => matches!(v, Value::Struct { type_name, .. } if type_name.as_str() == &**q),
            Check::Contract { methods, .. } => match v {
                Value::Struct { type_name, .. } => match type_info(type_name) {
                    Some(info) => methods.iter().all(|m| info.methods.contains(m)),
                    None => false,
                },
                _ => false,
            },
            Check::Enum(n) => matches!(v, Value::Enum { enum_name, .. } if enum_name.as_str() == &**n),
            Check::Optional(c) => matches!(v, Value::Nil) || c.matches(v),
        }
    }
}

/// Descrição curta de um valor para as mensagens (`string`, `struct P`, `enum Forma`).
pub(crate) fn describe_value(v: &Value) -> String {
    match v {
        Value::Struct { type_name, .. } => format!("struct {type_name}"),
        Value::Enum { enum_name, .. } => format!("enum {enum_name}"),
        Value::Object { type_name, .. } => type_name.to_string(),
        other => type_name(other).to_string(),
    }
}

/// Resolve nomes de tipo no contexto de UM módulo (os seus structs/types/contratos/enums).
pub(crate) struct NameCtx {
    names: HashMap<String, Check>,
}

impl NameCtx {
    pub(crate) fn from_program(prog: &Program) -> NameCtx {
        let mut names = HashMap::new();
        for s in &prog.structs {
            names.insert(s.name.clone(), Check::Struct(Rc::from(qualify(&s.name).as_str())));
        }
        for t in &prog.types {
            names.insert(t.name.clone(), Check::Struct(Rc::from(qualify(&t.name).as_str())));
        }
        for e in &prog.enums {
            names.insert(e.name.clone(), Check::Enum(Rc::from(e.name.as_str())));
        }
        for c in &prog.contracts {
            names.insert(
                c.name.clone(),
                Check::Contract {
                    name: Rc::from(c.name.as_str()),
                    methods: Rc::new(c.methods.iter().map(|m| m.name.clone()).collect()),
                },
            );
        }
        NameCtx { names }
    }

    pub(crate) fn resolve(&self, t: &Type) -> Check {
        match t {
            Type::Named(n) => match n.as_str() {
                "int" => Check::Int,
                "float" => Check::Float,
                "string" | "str" => Check::Str,
                "char" => Check::Char,
                "bool" => Check::Bool,
                "nil" => Check::Nil,
                "list" => Check::List,
                "map" | "dict" => Check::Map,
                "set" => Check::Set,
                "tuple" => Check::Tuple,
                "fn" | "function" => Check::Fn,
                "Result" => Check::Result,
                other => self.names.get(other).cloned().unwrap_or(Check::Any),
            },
            Type::List(_) => Check::List,
            Type::Set(_) => Check::Set,
            Type::Chan(_) => Check::Chan,
            Type::Optional(inner) => match self.resolve(inner) {
                Check::Any => Check::Any,
                c => Check::Optional(Box::new(c)),
            },
            // Tensores: a forma é verificada estaticamente (typeck); em runtime gradual.
            Type::Tensor(..) | Type::Dyn => Check::Any,
        }
    }

    /// `None` se nada na anotação é verificável (evita registar assinaturas vazias).
    pub(crate) fn resolve_opt(&self, t: Option<&Type>) -> Option<Check> {
        match t.map(|t| self.resolve(t)) {
            None | Some(Check::Any) => None,
            Some(c) => Some(c),
        }
    }
}

/// Assinatura verificável de uma função/método.
pub(crate) struct Sig {
    pub fn_name: Rc<str>,
    /// `(nome do parâmetro, verificação)` — só os parâmetros com anotação verificável.
    pub params: Vec<(String, Check)>,
    pub ret: Option<Check>,
    /// Mantém o corpo vivo: a chave do registo é o endereço do `Block`, que assim não
    /// pode ser reutilizado por outro bloco enquanto a assinatura existir.
    _body: Rc<Block>,
}

/// Informação de um struct/type declarado.
pub(crate) struct TypeInfo {
    /// Nome como declarado (sem qualificação) — chave dos métodos (`P#m`) no `env`.
    pub bare: String,
    /// Env do módulo que DEFINE o tipo: os métodos resolvem-se aqui, nunca no chamador.
    pub env: Env,
    /// Campos declarados (por ordem), com a verificação do tipo de cada um.
    pub fields: Vec<(String, Check)>,
    pub methods: HashSet<String>,
}

thread_local! {
    static SIGS: RefCell<HashMap<usize, Rc<Sig>>> = RefCell::new(HashMap::new());
    static TYPES: RefCell<HashMap<String, Rc<TypeInfo>>> = RefCell::new(HashMap::new());
    /// Pilha de módulos em carregamento (`import lib` → "lib"): qualifica os tipos.
    static MODULE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Nome qualificado de um tipo declarado no módulo em carregamento: `P` no programa
/// principal, `lib.P` dentro do módulo `lib`.
pub(crate) fn qualify(bare: &str) -> String {
    MODULE.with(|m| match m.borrow().last() {
        Some(module) => format!("{module}.{bare}"),
        None => bare.to_string(),
    })
}

/// Corre `f` com `module` como módulo corrente (para a qualificação dos tipos).
pub(crate) fn with_module<T>(module: &str, f: impl FnOnce() -> T) -> T {
    MODULE.with(|m| m.borrow_mut().push(module.to_string()));
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            MODULE.with(|m| {
                m.borrow_mut().pop();
            });
        }
    }
    let _pop = Pop;
    f()
}

/// Regista a assinatura de `body` se tiver alguma anotação verificável.
pub(crate) fn register_sig(
    fn_name: &str,
    params: &[ayize_parser::ast::Param],
    ret: Option<&Type>,
    body: &Rc<Block>,
    ctx: &NameCtx,
) {
    let checks: Vec<(String, Check)> = params
        .iter()
        .filter_map(|p| ctx.resolve_opt(p.ty.as_ref()).map(|c| (p.name.clone(), c)))
        .collect();
    let ret = ctx.resolve_opt(ret);
    if checks.is_empty() && ret.is_none() {
        return;
    }
    let sig = Sig { fn_name: Rc::from(fn_name), params: checks, ret, _body: body.clone() };
    SIGS.with(|s| s.borrow_mut().insert(Rc::as_ptr(body) as usize, Rc::new(sig)));
}

pub(crate) fn sig_of(body: &Rc<Block>) -> Option<Rc<Sig>> {
    SIGS.with(|s| {
        let s = s.borrow();
        if s.is_empty() {
            None
        } else {
            s.get(&(Rc::as_ptr(body) as usize)).cloned()
        }
    })
}

pub(crate) fn register_type(qualified: String, info: TypeInfo) {
    TYPES.with(|t| t.borrow_mut().insert(qualified, Rc::new(info)));
}

pub(crate) fn type_info(qualified: &str) -> Option<Rc<TypeInfo>> {
    TYPES.with(|t| t.borrow().get(qualified).cloned())
}
