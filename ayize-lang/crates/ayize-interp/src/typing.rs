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
//! não são primitivos, nem tipos/contratos/enums declarados no módulo, nem tipos da
//! stdlib ([`STDLIB_OBJECTS`]/[`STDLIB_STRUCTS`]) NÃO são verificados.
//!
//! Verificação PROFUNDA de contentores (auditoria 2026-12, item aberto): `[int]` exige
//! uma lista E percorre os elementos (`[[int]]`, `set<string>`, `?[float]` aninham).
//! Custo: O(n) por verificação (um teste de etiqueta por elemento, sem alocação) — é o
//! preço de uma anotação que não mente; `[any]`/`list` continuam O(1). Não há
//! amostragem: um único elemento errado é sempre apanhado. A recursão é limitada pela
//! profundidade da ANOTAÇÃO (não do valor), por isso um valor cíclico não a faz
//! divergir. De `Result<…>` só a forma exterior é verificada.
//!
//! Os registos são por-thread (`thread_local`): o interpretador usa `Rc` e cada tarefa
//! (`spawn`) reconstrói o seu env (e portanto os seus registos) na sua thread.

use crate::env::Env;
use crate::task_ctx;
use crate::value::{type_name, Value};
use ayize_parser::ast::{Block, CallArg, Expr, InterpPart, LambdaTypes, Program, SelectOp, Stmt, Type};
use ayize_parser::name::Name;
use ayize_parser::num::NumKind;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// O que um valor tem de ser para satisfazer uma anotação (resolvida na definição).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Check {
    Any,
    Int,
    /// `float` aceita também `int` (alargamento numérico sem perda de sentido).
    Float,
    /// Um número de tamanho fixo. Não há alargamento: `u8` não serve um `u32`.
    Num(NumKind),
    /// `decimal` (AEP-0074). Também sem alargamento: um `int` converte-se com `to_decimal()`.
    Decimal,
    Str,
    Bytes,
    /// `char`: uma string de exactamente 1 carácter.
    Char,
    Bool,
    Nil,
    List,
    /// `[T]` / `list<T>` com `T` verificável: uma lista cujos elementos TODOS casam `T`.
    ListOf(Box<Check>),
    Map,
    Set,
    /// `set<T>` com `T` verificável.
    SetOf(Box<Check>),
    Tuple,
    /// `(A, B)`: a aridade e cada posição.
    TupleOf(Vec<Check>),
    /// `map<string, V>` com `V` verificável (as chaves são sempre strings, E0548).
    MapOf(Box<Check>),
    /// Com `fn(A, B)`, o número de parâmetros. Os tipos são verificados pela própria função, ao ser chamada.
    Fn(Option<usize>),
    Result,
    /// Um `Result<T, E>` em que o `T` tem um `decimal`. Os outros verificam-se como `Result`.
    ResultOf(Box<Check>),
    Chan,
    /// `tensor<T>[…]`: um `Tensor` ou um `Var` (a forma/dtype é verificada estaticamente
    /// pelo typeck; em runtime verifica-se o KIND do objecto).
    Tensor,
    /// Um objecto opaco da stdlib pelo seu kind (`Frame`, `Tensor`, `Regex`, …).
    Object(Arc<str>),
    /// Instância de um struct/type declarado: identidade QUALIFICADA (`P` ou `lib.P`).
    Struct(Arc<str>),
    /// Qualquer struct cujo tipo tenha TODOS os métodos do contrato (estrutural, como
    /// as interfaces de Go — um `impl Area for R` declarado também o garante).
    /// Um tipo da biblioteca também o cumpre, pelas suas assinaturas (AEP-0069).
    Contract { name: Arc<str>, methods: Arc<Vec<Wanted>> },
    /// Valor de um `enum` declarado (pelo nome do enum).
    Enum(Arc<str>),
    /// `?T`: `nil` ou `T`.
    Optional(Box<Check>),
    /// Parâmetro de tipo com vários bounds (`T: A + B`): o valor casa TODOS.
    AllOf(Arc<Vec<Check>>),
}

/// Um método que um contrato exige.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wanted {
    pub name: String,
    /// O número de argumentos, sem o `self`.
    pub args: usize,
    pub pure: bool,
}

impl Wanted {
    /// Porque é que `v` não tem este método. `None` se o tem.
    fn missing_in(&self, v: &Value) -> Option<String> {
        let m = &self.name;
        let (found, pure) = match v {
            Value::Struct { type_name, .. } => match type_info(type_name) {
                Some(info) => (info.methods.get(m).copied(), info.pure.contains(m)),
                None => (None, false),
            },
            Value::Object { type_name, .. } => {
                let effect = || {
                    ayize_parser::stdlib::stdlib()
                        .types
                        .get(type_name.as_str())?
                        .effect(m)
                };
                (
                    native_arity(type_name, m, self.args),
                    effect() == Some(ayize_parser::stdlib::Effect::Pure),
                )
            }
            _ => (None, false),
        };
        match found {
            None => Some(format!("which has no method `{m}`")),
            Some(n) if n != self.args => Some(format!(
                "whose method `{m}` takes {n} argument(s), not {}",
                self.args
            )),
            Some(_) if self.pure && !pure => Some(format!("whose method `{m}` is not `@pure`")),
            Some(_) => None,
        }
    }
}

impl Check {
    pub(crate) fn describe(&self) -> String {
        match self {
            Check::Any => "any".into(),
            Check::Int => "int".into(),
            Check::Float => "float".into(),
            Check::Num(k) => k.name().into(),
            Check::Decimal => "decimal".into(),
            Check::Str => "string".into(),
            Check::Bytes => "bytes".into(),
            Check::Char => "char".into(),
            Check::Bool => "bool".into(),
            Check::Nil => "nil".into(),
            Check::List => "list".into(),
            Check::ListOf(c) => format!("[{}]", c.describe()),
            Check::Map => "map".into(),
            Check::Set => "set".into(),
            Check::SetOf(c) => format!("set<{}>", c.describe()),
            Check::Tuple => "tuple".into(),
            Check::TupleOf(cs) => {
                format!("({})", cs.iter().map(Check::describe).collect::<Vec<_>>().join(", "))
            }
            Check::MapOf(c) => format!("map<string, {}>", c.describe()),
            Check::Fn(None) => "function".into(),
            Check::Fn(Some(n)) => format!("function of {n} parameter(s)"),
            Check::Result => "Result".into(),
            Check::ResultOf(c) => format!("Result<{}, _>", c.describe()),
            Check::Chan => "chan".into(),
            Check::Tensor => "tensor".into(),
            Check::Object(k) => k.to_string(),
            Check::Struct(q) => q.to_string(),
            Check::Contract { name, .. } => format!("contract {name}"),
            Check::Enum(n) => n.to_string(),
            Check::Optional(c) => format!("?{}", c.describe()),
            Check::AllOf(cs) => cs.iter().map(Check::describe).collect::<Vec<_>>().join(" + "),
        }
    }

    /// O [`matches`](Self::matches), com os casos comuns resolvidos em quem chama.
    #[inline]
    pub(crate) fn accepts(&self, v: &Value) -> bool {
        match (self, v) {
            (Check::Int, Value::Int(_)) | (Check::Float, Value::Float(_)) | (Check::Bool, Value::Bool(_)) => true,
            _ => self.matches(v),
        }
    }

    /// Se é, ou guarda, um número de tamanho fixo ou um `decimal`: só então um literal tem de se adaptar.
    pub(crate) fn has_num(&self) -> bool {
        match self {
            Check::Num(_) | Check::Decimal => true,
            Check::ListOf(c) | Check::SetOf(c) | Check::MapOf(c) | Check::Optional(c) | Check::ResultOf(c) => c.has_num(),
            Check::TupleOf(cs) => cs.iter().any(Check::has_num),
            _ => false,
        }
    }

    pub(crate) fn matches(&self, v: &Value) -> bool {
        match self {
            Check::Any => true,
            Check::Int => matches!(v, Value::Int(_)),
            Check::Float => matches!(v, Value::Float(_) | Value::Int(_)),
            Check::Num(k) => matches!(v, Value::Num(j, _) if j == k),
            Check::Decimal => matches!(v, Value::Decimal(_)),
            Check::Str => matches!(v, Value::Str(_)),
            Check::Bytes => matches!(v, Value::Bytes(_)),
            Check::Char => matches!(v, Value::Str(s) if s.chars().count() == 1),
            Check::Bool => matches!(v, Value::Bool(_)),
            Check::Nil => matches!(v, Value::Nil),
            Check::List => matches!(v, Value::List(_)),
            Check::ListOf(c) => match v {
                Value::List(xs) => all_match(c, xs.borrow().iter()),
                _ => false,
            },
            Check::Map => matches!(v, Value::Map(_)),
            Check::Set => matches!(v, Value::Set(_)),
            Check::SetOf(c) => match v {
                Value::Set(xs) => all_match(c, xs.borrow().iter()),
                _ => false,
            },
            Check::Tuple => matches!(v, Value::Tuple(_)),
            Check::TupleOf(cs) => match v {
                Value::Tuple(xs) => xs.len() == cs.len() && cs.iter().zip(xs.iter()).all(|(c, x)| c.matches(x)),
                _ => false,
            },
            Check::MapOf(c) => match v {
                Value::Map(m) => all_match(c, m.borrow().iter().map(|(_, x)| x)),
                _ => false,
            },
            Check::Fn(Some(n)) if matches!(v, Value::Closure(_) | Value::EnumCtor { .. }) => arity(v) == Some(*n),
            Check::Fn(_) => matches!(
                v,
                Value::Closure { .. }
                    | Value::Native(_)
                    | Value::NativeFn(_)
                    | Value::NativeClosure(_)
                    | Value::EnumCtor { .. }
            ) || crate::num::callable(v).is_some(),
            Check::Result => matches!(v, Value::Result(..)),
            Check::ResultOf(c) => matches!(v, Value::Result(ok, v) if !ok || c.accepts(v)),
            Check::Chan => match v {
                Value::Channel(_) => true,
                Value::Object { type_name, .. } => type_name.as_str() == "Queue",
                _ => false,
            },
            Check::Tensor => {
                matches!(v, Value::Object { type_name, .. } if matches!(type_name.as_str(), "Tensor" | "Var"))
            }
            Check::Object(k) => matches!(v, Value::Object { type_name, .. } if type_name.as_str() == &**k),
            Check::Struct(q) => matches!(v, Value::Struct { type_name, .. } if type_name.as_str() == &**q),
            Check::Contract { methods, .. } => {
                matches!(v, Value::Struct { .. } | Value::Object { .. })
                    && methods.iter().all(|m| m.missing_in(v).is_none())
            }
            Check::Enum(n) => matches!(v, Value::Enum { enum_name, .. } if enum_name.as_str() == &**n),
            Check::Optional(c) => matches!(v, Value::Nil) || c.matches(v),
            Check::AllOf(cs) => cs.iter().all(|c| c.matches(v)),
        }
    }
}

/// O número de parâmetros de uma função escrita em Ayize, ou de campos de uma variante.
fn arity(v: &Value) -> Option<usize> {
    match v {
        Value::Closure(c) => Some(c.params.len()),
        Value::EnumCtor { arity, .. } => Some(*arity),
        _ => None,
    }
}

/// Todos os elementos casam `c`? Caminho quente: as verificações de folha mais comuns
/// (`[int]`, `[float]`, `[string]`, `[bool]`) são um teste de etiqueta por elemento.
#[inline]
fn all_match<'a>(c: &Check, mut it: impl Iterator<Item = &'a Value>) -> bool {
    match c {
        Check::Any => true,
        Check::Int => it.all(|x| matches!(x, Value::Int(_))),
        Check::Float => it.all(|x| matches!(x, Value::Float(_) | Value::Int(_))),
        Check::Str => it.all(|x| matches!(x, Value::Str(_))),
        Check::Bool => it.all(|x| matches!(x, Value::Bool(_))),
        _ => it.all(|x| c.matches(x)),
    }
}

/// Explica PORQUE é que `v` não casa `c` (só no caminho de erro): para contentores,
/// aponta o primeiro elemento errado — `list whose element [2] is string`.
pub(crate) fn explain_mismatch(c: &Check, v: &Value) -> String {
    fn first_bad<'a>(
        mut items: impl Iterator<Item = (usize, &'a Value)>,
        inner: &Check,
        what: &str,
    ) -> Option<String> {
        items
            .find(|(_, x)| !inner.matches(x))
            .map(|(i, x)| format!("{what} whose element [{i}] is {}", explain_mismatch(inner, x)))
    }
    let inner_c = match c {
        Check::Optional(inner) => inner.as_ref(),
        other => other,
    };
    match (inner_c, v) {
        (Check::AllOf(cs), v) => match cs.iter().find(|c| !c.matches(v)) {
            Some(c) => explain_mismatch(c, v),
            None => describe_value(v),
        },
        (Check::Contract { methods, .. }, Value::Struct { .. } | Value::Object { .. }) => {
            match methods.iter().find_map(|m| m.missing_in(v)) {
                Some(why) => format!("{}, {why}", describe_value(v)),
                None => describe_value(v),
            }
        }
        (Check::ResultOf(inner), Value::Result(true, x)) => format!("an `Ok` with {}", explain_mismatch(inner, x)),
        (Check::ListOf(inner), Value::List(xs)) => {
            let xs = xs.borrow();
            first_bad(xs.iter().enumerate(), inner, "list").unwrap_or_else(|| describe_value(v))
        }
        (Check::SetOf(inner), Value::Set(xs)) => {
            let xs = xs.borrow();
            first_bad(xs.iter().enumerate(), inner, "set").unwrap_or_else(|| describe_value(v))
        }
        (Check::TupleOf(cs), Value::Tuple(xs)) if cs.len() != xs.len() => {
            format!("a tuple of {} element(s)", xs.len())
        }
        (Check::TupleOf(cs), Value::Tuple(xs)) => cs
            .iter()
            .zip(xs.iter())
            .enumerate()
            .find(|(_, (c, x))| !c.matches(x))
            .map(|(i, (c, x))| format!("tuple whose element [{i}] is {}", explain_mismatch(c, x)))
            .unwrap_or_else(|| describe_value(v)),
        (Check::Fn(Some(_)), _) if arity(v).is_some() => {
            format!("a function of {} parameter(s)", arity(v).unwrap_or_default())
        }
        (Check::MapOf(c), Value::Map(m)) => m
            .borrow()
            .iter()
            .find(|(_, x)| !c.matches(x))
            .map(|(k, x)| format!("map whose value for key `{k}` is {}", explain_mismatch(c, x)))
            .unwrap_or_else(|| describe_value(v)),
        _ => describe_value(v),
    }
}

pub(crate) use ayize_parser::builtin_types::{STDLIB_OBJECTS, STDLIB_STRUCTS};
use ayize_parser::model::native_arity;

/// Descrição curta de um valor para as mensagens (`string`, `struct P`, `enum Forma`).
pub(crate) fn describe_value(v: &Value) -> String {
    match v {
        Value::Struct { type_name, .. } => format!("struct {type_name}"),
        Value::Enum { enum_name, .. } => format!("enum {enum_name}"),
        Value::Object { type_name, .. } => type_name.to_string(),
        other => type_name(other).to_string(),
    }
}

/// A verificação do contrato `c`, com o nome por que se conhece aqui. `all_pure`: o ficheiro dele tem `@file:pure`.
fn contract_check(c: &ayize_parser::ast::Contract, name: &str, all_pure: bool) -> Check {
    let wanted = |m: &ayize_parser::ast::MethodSig| Wanted {
        name: m.name.clone(),
        args: m.params.len().saturating_sub(1),
        pure: m.pure || all_pure,
    };
    Check::Contract {
        name: Arc::from(name),
        methods: Arc::new(c.methods.iter().map(wanted).collect()),
    }
}

/// A verificação de um contrato builtin (`Predictor`).
fn builtin_contract(name: &str) -> Check {
    let found = ayize_parser::model::contracts()
        .iter()
        .find(|c| c.name == name);
    found.map_or(Check::Any, |c| contract_check(c, name, false))
}

/// Resolve nomes de tipo no contexto de UM módulo (os seus structs/types/contratos/enums).
#[derive(Clone)]
pub(crate) struct NameCtx {
    names: HashMap<String, Check>,
    /// Os módulos importados: `lib.P` resolve-se quando alguém o escreve.
    imported: Rc<crate::env::Imported>,
}

impl NameCtx {
    pub(crate) fn from_program(prog: &Program, imported: crate::env::Imported) -> NameCtx {
        let mut names = HashMap::new();
        for s in &prog.structs {
            names.insert(s.name.clone(), Check::Struct(Arc::from(qualify(&s.name).as_str())));
        }
        for t in &prog.types {
            names.insert(t.name.clone(), Check::Struct(Arc::from(qualify(&t.name).as_str())));
        }
        for e in &prog.enums {
            names.insert(e.name.clone(), Check::Enum(Arc::from(qualify(&e.name).as_str())));
        }
        for c in &prog.contracts {
            names.insert(c.name.clone(), contract_check(c, &c.name, prog.file_pure.is_some()));
        }
        NameCtx { names, imported: Rc::new(imported) }
    }

    /// O que `name` declara: um tipo deste ficheiro (`P`), ou de um módulo que ele importa (`lib.P`).
    fn declared(&self, name: &str) -> Option<Check> {
        let Some((binding, bare)) = name.split_once('.') else { return self.names.get(name).cloned() };
        let (_, lz) = self.imported.iter().rev().find(|(b, _)| b == binding)?;
        let id = Arc::from(format!("{}.{bare}", lz.module.as_deref()?).as_str());
        let p = &lz.prog;
        if p.structs.iter().any(|s| s.name == bare) || p.types.iter().any(|t| t.name == bare) {
            return Some(Check::Struct(id));
        }
        if p.enums.iter().any(|e| e.name == bare) {
            return Some(Check::Enum(id));
        }
        p.contracts.iter().find(|c| c.name == bare).map(|c| contract_check(c, &id, p.file_pure.is_some()))
    }

    /// A [`Shape`] de uma anotação (AEP-0050). Chama-se no módulo que declara o tipo,
    /// para os nomes saírem qualificados como os valores.
    pub(crate) fn shape(&self, t: &Type) -> Shape {
        let unsupported = |t: &Type| Shape::Unsupported(Arc::from(format!("{t:?}").as_str()));
        match t {
            Type::Applied(n, args) => match (n.as_str(), args.as_slice()) {
                ("list", [inner]) => Shape::List(Box::new(self.shape(inner))),
                ("map" | "dict", [k, v]) => match self.shape(k) {
                    Shape::Str | Shape::Any => Shape::Map(Box::new(self.shape(v))),
                    other => Shape::Unsupported(Arc::from(
                        format!("map<{}, …> (JSON keys are strings)", other.describe()).as_str(),
                    )),
                },
                ("tuple", ts) => Shape::Tuple(Some(ts.iter().map(|t| self.shape(t)).collect())),
                // Os outros genéricos são apagados, como no `resolve`.
                (other, _) => self.shape(&Type::Named(other.to_string())),
            },
            Type::Named(n) => match n.as_str() {
                "int" => Shape::Int,
                "float" => Shape::Float,
                "string" | "str" => Shape::Str,
                "char" => Shape::Char,
                "bool" => Shape::Bool,
                "nil" => Shape::Nil,
                "list" => Shape::List(Box::new(Shape::Any)),
                "map" | "dict" => Shape::Map(Box::new(Shape::Any)),
                "tuple" => Shape::Tuple(None),
                _ => match self.resolve(t) {
                    Check::Any => Shape::Any,
                    Check::Struct(q) => Shape::Struct(q),
                    Check::Enum(q) => Shape::Enum(q),
                    other => Shape::Unsupported(Arc::from(other.describe().as_str())),
                },
            },
            Type::List(inner) => Shape::List(Box::new(self.shape(inner))),
            Type::Optional(inner) => match self.shape(inner) {
                Shape::Any => Shape::Any,
                s => Shape::Optional(Box::new(s)),
            },
            Type::Dyn => Shape::Any,
            // `()` não tem valores a ler; `(A, B)` é um array JSON com o comprimento certo.
            Type::Tuple(ts) if ts.is_empty() => Shape::Nil,
            Type::Tuple(ts) => Shape::Tuple(Some(ts.iter().map(|t| self.shape(t)).collect())),
            Type::Set(_) | Type::Chan(_) | Type::Tensor(..) | Type::Func(..) => unsupported(t),
        }
    }

    pub(crate) fn resolve(&self, t: &Type) -> Check {
        match t {
            Type::Applied(n, args) if matches!(n.as_str(), "map" | "dict") && args.len() == 2 => {
                match self.resolve(&args[1]) {
                    Check::Any => Check::Map,
                    c => Check::MapOf(Box::new(c)),
                }
            }
            Type::Tuple(ts) if ts.is_empty() => Check::Nil,
            Type::Tuple(ts) => Check::TupleOf(ts.iter().map(|t| self.resolve(t)).collect()),
            Type::Func(ps, _) => Check::Fn(Some(ps.len())),
            // `return Ok(0.10)` tem de dar um `decimal`, e não um `float` em silêncio.
            Type::Applied(n, args) if n == "Result" && args.first().is_some_and(ayize_parser::num::has_decimal) => {
                Check::ResultOf(Box::new(self.resolve(&args[0])))
            }
            // Genéricos apagados: `Caixa<int>` verifica-se como `Caixa`.
            Type::Applied(n, _) => self.resolve(&Type::Named(n.clone())),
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
                "fn" | "function" => Check::Fn(None),
                "Result" => Check::Result,
                other => match self.declared(other) {
                    Some(c) => c,
                    None if other == "bytes" => Check::Bytes,
                    None if other == ayize_parser::num::DECIMAL => Check::Decimal,
                    None if STDLIB_OBJECTS.contains(&other) => Check::Object(Arc::from(other)),
                    None if STDLIB_STRUCTS.contains(&other) => Check::Struct(Arc::from(other)),
                    None if ayize_parser::model::CONTRACTS.contains(&other) => {
                        builtin_contract(other)
                    }
                    None => NumKind::from_name(other).map_or(Check::Any, Check::Num),
                },
            },
            Type::List(inner) => match self.resolve(inner) {
                Check::Any => Check::List,
                c => Check::ListOf(Box::new(c)),
            },
            Type::Set(inner) => match self.resolve(inner) {
                Check::Any => Check::Set,
                c => Check::SetOf(Box::new(c)),
            },
            // O conteúdo de um canal não é inspeccionável na fronteira (as mensagens
            // vivem no escalonador): só o kind.
            Type::Chan(_) => Check::Chan,
            Type::Optional(inner) => match self.resolve(inner) {
                Check::Any => Check::Any,
                c => Check::Optional(Box::new(c)),
            },
            // Tensores: a forma/dtype é verificada estaticamente (typeck); em runtime, o kind.
            Type::Tensor(..) => Check::Tensor,
            Type::Dyn => Check::Any,
        }
    }

    /// O contexto com os parâmetros de tipo de uma declaração genérica em escopo: `T`
    /// SOMBREIA um tipo homónimo do módulo e resolve para os seus bounds (os genéricos
    /// são apagados em runtime — não há monomorfização). Sem bounds, `T` aceita tudo;
    /// com `T: A + B`, o valor tem de satisfazer cada contrato. Um bound que não é um
    /// contrato conhecido é recusado antes de correr (sema, E0613); aqui fica gradual.
    pub(crate) fn with_type_params<'a>(
        &'a self,
        tps: &[ayize_parser::ast::TypeParam],
    ) -> std::borrow::Cow<'a, NameCtx> {
        if tps.is_empty() {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut ctx = self.clone();
        for tp in tps {
            let mut bounds: Vec<Check> = tp
                .bounds
                .iter()
                .filter_map(|b| match self.resolve(&Type::Named(b.clone())) {
                    c @ Check::Contract { .. } => Some(c),
                    _ => None,
                })
                .collect();
            let c = match bounds.len() {
                0 => Check::Any,
                1 => bounds.remove(0),
                _ => Check::AllOf(Arc::new(bounds)),
            };
            ctx.names.insert(tp.name.clone(), c);
        }
        std::borrow::Cow::Owned(ctx)
    }

    /// [`with_type_params`](Self::with_type_params) sobre um `Rc`, sem empréstimo: o
    /// mesmo `Rc` quando não há parâmetros de tipo.
    pub(crate) fn with_type_params_rc(self: Rc<Self>, tps: &[ayize_parser::ast::TypeParam]) -> Rc<NameCtx> {
        if tps.is_empty() {
            return self;
        }
        Rc::new(self.with_type_params(tps).into_owned())
    }

    /// Sem nomes declarados (só primitivos, contentores e tipos da stdlib) — para os
    /// anotações que não foram pré-resolvidas (REPL, workers): aí os nomes de tipos do UTILIZADOR ficam graduais.
    pub(crate) fn empty() -> NameCtx {
        NameCtx { names: HashMap::new(), imported: Rc::default() }
    }

    /// `None` se nada na anotação é verificável (evita registar assinaturas vazias).
    pub(crate) fn resolve_opt(&self, t: Option<&Type>) -> Option<Check> {
        match t.map(|t| self.resolve(t)) {
            None | Some(Check::Any) => None,
            Some(c) => Some(c),
        }
    }
}

/// Assinatura verificável de uma função, método ou lambda. É `Send`: atravessa com a função para um worker
/// de `parallel`.
pub(crate) struct Sig {
    pub fn_name: Arc<str>,
    /// `(nome do parâmetro, verificação)` — só os parâmetros com anotação verificável.
    pub params: Vec<(Name, Check)>,
    pub ret: Option<Check>,
}

impl Sig {
    /// A mesma, sem o parâmetro `name`.
    pub(crate) fn without(&self, name: Name) -> Sig {
        let params = self.params.iter().filter(|(n, _)| *n != name).cloned().collect();
        Sig { fn_name: self.fn_name.clone(), params, ret: self.ret.clone() }
    }
}

/// Informação de um struct/type declarado.
pub(crate) struct TypeInfo {
    /// Nome como declarado (sem qualificação) — chave dos métodos (`P#m`) no `env`.
    pub bare: String,
    /// Env do módulo que DEFINE o tipo: os métodos resolvem-se aqui, nunca no chamador.
    pub env: Env,
    /// Campos declarados (por ordem), com a verificação do tipo de cada um.
    pub fields: Vec<(String, Check)>,
    /// Só os métodos normais (sem os getters/setters de propriedades), com o número de argumentos sem o `self`.
    pub methods: HashMap<String, usize>,
    /// Os que prometem ser puros: um contrato pode exigi-lo (AEP-0058).
    pub pure: HashSet<String>,
    /// Os nomes das propriedades (`@property`), pela ordem de declaração.
    pub properties: Vec<String>,
    /// A forma de cada campo (pela ordem de `fields`) para ler um valor de fora, como o
    /// `json.parse(texto, T)` (AEP-0050). Ao contrário do [`Check`], guarda o interior de
    /// `map<string, T>` e de `tuple<…>`.
    pub shapes: Vec<Shape>,
}

/// Um `enum` declarado: as variantes, pela ordem, com a forma de cada campo (AEP-0050).
pub(crate) struct EnumInfo {
    pub variants: Vec<(String, Vec<Shape>)>,
}

/// A forma que um valor lido de fora (JSON) tem de ter para um campo anotado (AEP-0050).
/// Resolve-se da anotação, como o [`Check`], mas sem apagar o interior dos genéricos que
/// a leitura precisa: o tipo dos valores de um `map` e dos elementos de um tuplo.
#[derive(Debug, Clone)]
pub(crate) enum Shape {
    /// Sem anotação (ou um parâmetro de tipo sem bounds): o valor dinâmico.
    Any,
    Int,
    Float,
    Str,
    Char,
    Bool,
    Nil,
    List(Box<Shape>),
    /// `map<string, T>`; um `map` sem argumentos é `Map(Any)`.
    Map(Box<Shape>),
    /// `tuple<A, B>` com o comprimento certo; `tuple` sem argumentos aceita qualquer array.
    Tuple(Option<Vec<Shape>>),
    Optional(Box<Shape>),
    /// Um struct/type declarado, pela identidade qualificada.
    Struct(Arc<str>),
    /// Um enum declarado, pela identidade qualificada.
    Enum(Arc<str>),
    /// Um tipo que não tem leitura a partir de JSON (tensor, canal, função, contrato, …).
    Unsupported(Arc<str>),
}

impl Shape {
    pub(crate) fn describe(&self) -> String {
        match self {
            Shape::Any => "any".into(),
            Shape::Int => "int".into(),
            Shape::Float => "float".into(),
            Shape::Str => "string".into(),
            Shape::Char => "char".into(),
            Shape::Bool => "bool".into(),
            Shape::Nil => "nil".into(),
            Shape::List(s) => format!("list<{}>", s.describe()),
            Shape::Map(s) => format!("map<string, {}>", s.describe()),
            Shape::Tuple(None) => "tuple".into(),
            Shape::Tuple(Some(ts)) => format!("tuple<{}>", ts.iter().map(Shape::describe).collect::<Vec<_>>().join(", ")),
            Shape::Optional(s) => format!("?{}", s.describe()),
            Shape::Struct(q) | Shape::Enum(q) | Shape::Unsupported(q) => q.to_string(),
        }
    }
}

/// A verificação de um `let` + o corpo que o contém (mantido vivo: ver `TaskCtx::lets`).
pub(crate) type LetEntry = (Rc<Check>, Arc<Block>);

/// A assinatura de um lambda anotado + as anotações (mantidas vivas: a chave é o endereço delas).
pub(crate) type LambdaEntry = (Option<Arc<Sig>>, Arc<LambdaTypes>);

// Os registos da tipagem são estado DA TAREFA e vivem no `TaskCtx` (AEP-0029 F1):
// - `lets`: os `let x: T = …` anotados, pré-resolvidos por endereço do `Stmt` (dentro de
//   um corpo registado, que o `Arc<Block>` guardado mantém vivo: o endereço não é
//   reutilizado);
// - `types`: os tipos declarados;
// - `module`: a pilha de módulos em carregamento (`import lib` → "lib"), que qualifica
//   os tipos.

/// A identidade de um tipo declarado no módulo em carregamento: `P` no programa principal,
/// `lib.P` dentro do módulo `lib` (com a etiqueta do ficheiro: ver [`module_label`]).
pub(crate) fn qualify(bare: &str) -> String {
    task_ctx::with(|t| match t.module.borrow().last() {
        Some(module) => format!("{module}.{bare}"),
        None => bare.to_string(),
    })
}

/// Separa, numa etiqueta de módulo, o nome do número de ordem (ver [`module_label`]).
const HOMONYM: char = '\u{1}';

/// A etiqueta do módulo do ficheiro `file`, importado como `name`: é o prefixo da identidade dos seus tipos
/// (AEP-0075 §3), e por isso é uma só por ficheiro.
///
/// É o próprio nome (`util`), que é o que o programa mostra. Só quando OUTRO ficheiro já o tem é que leva um
/// número (`util` + [`HOMONYM`] + `2`), que [`shown`] e [`present`] tiram do que o utilizador vê. Um ficheiro
/// importado com dois nomes fica com o primeiro.
///
/// PORQUÊ: dois pacotes podem ter, cada um, o seu `util.az`. Com a identidade pelo nome, o `util.T` de um
/// respondia pelo do outro, e um programa correcto falhava com E0556.
///
/// A resposta depende da ordem de carga (`lazy_types`), que é a dos `import` do programa, igual em todas as
/// tarefas: um valor que muda de tarefa mantém o tipo.
pub(crate) fn module_label(name: &str, file: &std::path::Path) -> String {
    task_ctx::with(|t| {
        let loaded = t.lazy_types.borrow();
        let mut taken: Vec<&str> = Vec::new();
        for (lz, _) in loaded.iter() {
            let (Some(label), Some(f)) = (lz.module.as_deref(), lz.file.as_deref()) else { continue };
            if f == file {
                return label.to_string();
            }
            if shown(label) == name && !taken.contains(&label) {
                taken.push(label);
            }
        }
        match taken.len() {
            0 => name.to_string(),
            n => format!("{name}{HOMONYM}{}", n + 1),
        }
    })
}

/// A identidade `id` de um tipo (ou uma etiqueta de módulo) como se mostra: `util.T`, sem o número de ordem.
pub(crate) fn shown(id: &str) -> std::borrow::Cow<'_, str> {
    match id.split_once(HOMONYM) {
        None => id.into(),
        Some((module, rest)) => format!("{module}{}", rest.trim_start_matches(|c: char| c.is_ascii_digit())).into(),
    }
}

/// O texto de um erro, sem os números de ordem dos módulos homónimos. Se falar de dois tipos com o mesmo nome,
/// cada um leva o ficheiro que o declara: `util.T (a/util.az)`.
pub(crate) fn present(msg: String) -> String {
    if !msg.contains(HOMONYM) {
        return msg;
    }
    let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == HOMONYM;
    // Os `modulo.Tipo` do texto, pela ordem: (início, fim).
    let mut ids: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while let Some(dot) = msg[at..].find('.').map(|i| at + i) {
        at = dot + 1;
        let start = msg[..dot].char_indices().rev().take_while(|&(_, c)| is_name(c)).last().map_or(dot, |(i, _)| i);
        let end = msg[at..].find(|c| !is_name(c)).map_or(msg.len(), |i| at + i);
        if start < dot && at < end {
            ids.push((start, end));
            at = end;
        }
    }
    let clash = |id: &str| ids.iter().any(|&(s, e)| msg[s..e] != *id && shown(&msg[s..e]) == shown(id));
    let mut out = String::with_capacity(msg.len());
    let mut done = 0;
    for &(start, end) in &ids {
        let id = &msg[start..end];
        out.push_str(&msg[done..start]);
        out.push_str(&shown(id));
        if clash(id) {
            if let Some(file) = id.split_once('.').and_then(|(label, _)| module_file(label)) {
                out.push_str(&format!(" ({file})"));
            }
        }
        done = end;
    }
    out.push_str(&msg[done..]);
    out
}

/// O ficheiro do módulo com esta etiqueta, relativo à pasta actual quando está dentro dela.
fn module_file(label: &str) -> Option<String> {
    let file = task_ctx::with(|t| {
        t.lazy_types.borrow().iter().find(|(lz, _)| lz.module.as_deref() == Some(label)).and_then(|(lz, _)| lz.file.clone())
    })?;
    let here = std::env::current_dir().and_then(|d| d.canonicalize()).ok();
    let short = here.as_deref().and_then(|d| file.strip_prefix(d).ok()).unwrap_or(&file);
    Some(short.display().to_string())
}

/// Corre `f` com `module` como módulo corrente (para a qualificação dos tipos).
pub(crate) fn with_module<T>(module: &str, f: impl FnOnce() -> T) -> T {
    task_ctx::with(|t| t.module.borrow_mut().push(module.to_string()));
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            task_ctx::with(|t| {
                t.module.borrow_mut().pop();
            });
        }
    }
    let _pop = Pop;
    f()
}

/// A assinatura de uma função, se tiver alguma anotação verificável. Fica na closure dela.
///
/// `ctx` dá os nomes de tipo do módulo; só se pede se houver alguma anotação (num env
/// preguiçoso, calculá-los custa uma entrada por tipo do programa).
pub(crate) fn sig_for<C: std::ops::Deref<Target = NameCtx>>(
    fn_name: &str,
    params: &[ayize_parser::ast::Param],
    ret: Option<&Type>,
    ctx: impl FnOnce() -> C,
) -> Option<Arc<Sig>> {
    if ret.is_none() && params.iter().all(|p| p.ty.is_none()) {
        return None;
    }
    let ctx = ctx();
    sig_of(fn_name, params.iter().map(|p| (p.name, p.ty.as_ref())), ret, &ctx)
}

fn sig_of<'a>(
    fn_name: &str,
    params: impl Iterator<Item = (Name, Option<&'a Type>)>,
    ret: Option<&Type>,
    ctx: &NameCtx,
) -> Option<Arc<Sig>> {
    let checks: Vec<(Name, Check)> = params.filter_map(|(n, t)| Some((n, ctx.resolve_opt(t)?))).collect();
    let ret = ctx.resolve_opt(ret);
    if checks.is_empty() && ret.is_none() {
        return None;
    }
    Some(Arc::new(Sig { fn_name: Arc::from(fn_name), params: checks, ret }))
}

/// O nome de um lambda nas mensagens.
pub(crate) const LAMBDA: &str = "<lambda>";

fn lambda_sig_in(name: &str, params: &[Name], types: &LambdaTypes, ctx: &NameCtx) -> Option<Arc<Sig>> {
    let params = params.iter().copied().zip(types.params.iter().map(Option::as_ref));
    sig_of(name, params, types.ret.as_ref(), ctx)
}

/// A assinatura de um lambda: a pré-resolvida com o corpo que o contém (ver [`register_body`]) ou, se não
/// houver (REPL, corpo copiado para um worker), resolvida agora sem os nomes do módulo.
pub(crate) fn lambda_sig(name: &str, params: &[Name], types: &Arc<LambdaTypes>) -> Option<Arc<Sig>> {
    let key = Arc::as_ptr(types) as usize;
    match task_ctx::with(|t| t.lambdas.borrow().get(&key).map(|(s, _)| s.clone())) {
        Some(sig) => sig,
        None => lambda_sig_in(name, params, types, &NameCtx::empty()),
    }
}

/// Pré-resolve as anotações que estão dentro de um corpo de função/método: as dos `let` e as dos lambdas
/// (incl. blocos aninhados, `if`/`match` em expressão, `select` e corpos de lambda).
///
/// `ctx` como em [`sig_for`]: só se pede se o corpo tiver alguma anotação.
pub(crate) fn register_body<C: std::ops::Deref<Target = NameCtx>>(
    body: &Arc<Block>,
    ctx: impl FnOnce() -> C,
) {
    let mut annotated = Annotated::default();
    walk_block(body, &mut annotated);
    if annotated.lets.is_empty() && annotated.lambdas.is_empty() {
        return;
    }
    let ctx = ctx();
    task_ctx::with(|t| {
        let mut lets = t.lets.borrow_mut();
        for (k, ty) in annotated.lets {
            if let Some(c) = ctx.resolve_opt(Some(ty)) {
                lets.insert(k, (Rc::new(c), body.clone()));
            }
        }
        let mut lambdas = t.lambdas.borrow_mut();
        for (name, params, types) in annotated.lambdas {
            lambdas.insert(Arc::as_ptr(types) as usize, (lambda_sig_in(name, params, types, &ctx), types.clone()));
        }
    });
}

/// A verificação de um `let` anotado: a pré-resolvida (pelo endereço do statement) ou,
/// se não houver (REPL, corpo copiado para um worker), resolvida agora sem os nomes do módulo. `None` = nada a
/// verificar (`any`, nome desconhecido).
pub(crate) fn let_check(stmt: &Stmt, ty: &Type) -> Option<Rc<Check>> {
    let key = stmt as *const Stmt as usize;
    let pre = task_ctx::with(|t| {
        let l = t.lets.borrow();
        if l.is_empty() {
            None
        } else {
            l.get(&key).map(|(c, _)| Rc::clone(c))
        }
    });
    match pre {
        Some(c) => Some(c),
        None => NameCtx::empty().resolve_opt(Some(ty)).map(Rc::new),
    }
}

/// As anotações dentro de um corpo.
#[derive(Default)]
struct Annotated<'a> {
    /// O endereço do `Stmt::Let`, e o tipo.
    lets: Vec<(usize, &'a Type)>,
    /// O nome, os parâmetros e as anotações.
    lambdas: Vec<(&'a str, &'a [Name], &'a Arc<LambdaTypes>)>,
}

fn walk_block<'a>(b: &'a Block, out: &mut Annotated<'a>) {
    for st in b.iter() {
        walk_stmt(&st.node, out);
    }
}

fn walk_stmt<'a>(st: &'a Stmt, out: &mut Annotated<'a>) {
    match st {
        Stmt::Let { ty, value, .. } | Stmt::LetPat { ty, value, .. } => {
            if let Some(t) = ty {
                out.lets.push((st as *const Stmt as usize, t));
            }
            walk_expr(value, out);
        }
        Stmt::Assign { value, .. } => walk_expr(value, out),
        Stmt::CompoundAssign { target, value, .. } => {
            walk_expr(target, out);
            walk_expr(value, out);
        }
        Stmt::SetField { object, value, .. } => {
            walk_expr(object, out);
            walk_expr(value, out);
        }
        Stmt::SetIndex { base, index, value } => {
            walk_expr(base, out);
            walk_expr(index, out);
            walk_expr(value, out);
        }
        Stmt::Return(e) => {
            if let Some(e) = e {
                walk_expr(e, out);
            }
        }
        Stmt::If { cond, then_block, else_block } => {
            walk_expr(cond, out);
            walk_block(then_block, out);
            if let Some(b) = else_block {
                walk_block(b, out);
            }
        }
        Stmt::IfLet { expr, then_block, else_block, .. } => {
            walk_expr(expr, out);
            walk_block(then_block, out);
            if let Some(b) = else_block {
                walk_block(b, out);
            }
        }
        Stmt::For { iter, body, .. } => {
            walk_expr(iter, out);
            walk_block(body, out);
        }
        Stmt::While { cond, body } => {
            walk_expr(cond, out);
            walk_block(body, out);
        }
        Stmt::Loop { body } => walk_block(body, out),
        Stmt::Match { scrutinee, arms } => {
            walk_expr(scrutinee, out);
            for a in arms {
                a.guard.iter().for_each(|g| walk_expr(g, out));
                walk_block(&a.body, out);
            }
        }
        Stmt::Defer(e) | Stmt::Spawn(e) | Stmt::Expr(e) => walk_expr(e, out),
        Stmt::Send { chan, value } => {
            walk_expr(chan, out);
            walk_expr(value, out);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { chan, .. } => walk_expr(chan, out),
                    SelectOp::Send { chan, value } => {
                        walk_expr(chan, out);
                        walk_expr(value, out);
                    }
                }
                walk_block(&c.body, out);
            }
            if let Some(b) = default {
                walk_block(b, out);
            }
        }
        Stmt::Break | Stmt::Continue => {}
    }
}

/// Só interessa chegar aos BLOCOS dentro de expressões (`if`/`match` em expressão).
fn walk_expr<'a>(e: &'a Expr, out: &mut Annotated<'a>) {
    let mut w = |x: &'a Expr| walk_expr(x, out);
    match e {
        Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil | Expr::Ident(..) => {}
        Expr::Lambda { params, types, body, def } => {
            if let Some(types) = types {
                out.lambdas.push((def.as_ref().map_or(LAMBDA, |d| d.name.as_str()), params, types));
            }
            walk_block(body, out);
        }
        Expr::Range { start, end, .. } => {
            w(start);
            w(end);
        }
        Expr::Unary { expr, .. } | Expr::Try { expr } => w(expr),
        Expr::Binary { left, right, .. } => {
            w(left);
            w(right);
        }
        Expr::Call { callee, args } => {
            w(callee);
            for a in args {
                match a {
                    CallArg::Positional(x) | CallArg::Named(_, x) => w(x),
                }
            }
        }
        Expr::Index { base, index } => {
            w(base);
            w(index);
        }
        Expr::Slice { base, start, end, .. } => {
            w(base);
            [start, end].into_iter().flatten().for_each(|e| w(e));
        }
        Expr::MultiIndex { base, items } => {
            w(base);
            items.iter().flat_map(|s| s.exprs()).for_each(&mut w);
        }
        Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => xs.iter().for_each(w),
        Expr::ListComp { expr, iter, cond, .. } => {
            w(expr);
            w(iter);
            if let Some(c) = cond {
                w(c);
            }
        }
        Expr::Map(kv) => {
            for (k, v) in kv {
                w(k);
                w(v);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let InterpPart::Expr(x, _) = p {
                    w(x);
                }
            }
        }
        Expr::Field { base, .. } => w(base),
        Expr::StructLit { base, fields, .. } => base.iter().map(|b| &**b).chain(fields.iter().map(|(_, x)| x)).for_each(w),
        Expr::MakeChan(c) => {
            if let Some(c) = c {
                w(c);
            }
        }
        Expr::Recv(x) | Expr::Go(x) | Expr::Spawn(x) => w(x),
        Expr::If { cond, then_block, else_block } => {
            walk_expr(cond, out);
            walk_block(then_block, out);
            if let Some(b) = else_block {
                walk_block(b, out);
            }
        }
        Expr::Match { scrutinee, arms } => {
            walk_expr(scrutinee, out);
            for a in arms {
                a.guard.iter().for_each(|g| walk_expr(g, out));
                walk_block(&a.body, out);
            }
        }
        Expr::Train { model, config, .. } => {
            w(model);
            config.iter().for_each(|(_, x)| w(x));
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            w(model);
            w(input);
        }
    }
}

/// Regista um `enum` declarado (construção imediata do env).
pub(crate) fn register_enum(qualified: String, info: EnumInfo) {
    task_ctx::with(|t| t.enums.borrow_mut().insert(qualified, Some(Rc::new(info))));
}

/// O `enum` `qualified` (`E`, ou `lib.E` no módulo `lib`), como [`type_info`].
pub(crate) fn enum_info(qualified: &str) -> Option<Rc<EnumInfo>> {
    if let Some(known) = task_ctx::with(|t| t.enums.borrow().get(qualified).cloned()) {
        return known;
    }
    let pending = task_ctx::with(|t| t.lazy_types.borrow().iter().rev().cloned().collect::<Vec<_>>());
    let found = pending.iter().find_map(|(lz, _)| crate::lazy_enum_info(lz, qualified)).map(Rc::new);
    task_ctx::with(|t| t.enums.borrow_mut().insert(qualified.to_string(), found.clone()));
    found
}

pub(crate) fn register_type(qualified: String, info: TypeInfo) {
    task_ctx::with(|t| t.types.borrow_mut().insert(qualified, Some(Rc::new(info))));
}

/// Regista um programa carregado no env preguiçoso `env`: os seus tipos registam-se
/// quando [`type_info`] os pedir.
///
/// O programa principal (`lz.module` = `None`: a `main` de uma corrida, ou o env de uma
/// tarefa) regista-se antes dos seus módulos e começa um registo novo: os tipos de uma
/// corrida anterior na mesma thread (testes, `ayize test`) não podem responder por um
/// homónimo desta (o registo imediato reescrevia-os; o preguiçoso só os procura se
/// faltarem).
pub(crate) fn register_lazy_types(lz: Rc<crate::env::LazyGlobal>, env: Env) {
    task_ctx::with(|t| {
        let mut types = t.types.borrow_mut();
        let mut lazy = t.lazy_types.borrow_mut();
        let mut enums = t.enums.borrow_mut();
        if lz.module.is_none() {
            types.clear();
            enums.clear();
            lazy.clear();
        } else {
            // Um tipo que faltava pode ser deste programa: esquece as ausências.
            types.retain(|_, info| info.is_some());
            enums.retain(|_, info| info.is_some());
        }
        lazy.push((lz, Rc::downgrade(&env)));
    });
}

pub(crate) fn type_info(qualified: &str) -> Option<Rc<TypeInfo>> {
    if let Some(known) = task_ctx::with(|t| t.types.borrow().get(qualified).cloned()) {
        return known;
    }
    // O último programa carregado primeiro: na construção imediata, um módulo carregado
    // duas vezes registava os tipos outra vez, e o último ganhava.
    let pending = task_ctx::with(|t| t.lazy_types.borrow().iter().rev().cloned().collect::<Vec<_>>());
    // Um env que já foi largado (o programa acabou) não regista mais nada.
    let found = pending
        .iter()
        .find_map(|(lz, env)| crate::lazy_type_info(lz, &env.upgrade()?, qualified))
        .map(Rc::new);
    task_ctx::with(|t| t.types.borrow_mut().insert(qualified.to_string(), found.clone()));
    found
}
