//! Os valores de runtime do interpretador.

use crate::env::Env;
use ayize_parser::ast::Block;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Rc<String>),
    Nil,
    List(Rc<RefCell<Vec<Value>>>),
    /// Tuplo imutável de tamanho fixo: `(a, b, ...)`. Heterogéneo.
    Tuple(Rc<Vec<Value>>),
    /// Mapa de chaves string → valores, com ordem de inserção preservada (como os
    /// objetos JSON). Partilhado e mutável.
    Map(Rc<RefCell<Vec<(String, Value)>>>),
    /// Instância de um `type` (struct): nome do tipo + campos mutáveis partilhados.
    Struct {
        type_name: Rc<String>,
        fields: Rc<RefCell<HashMap<String, Value>>>,
    },
    /// Um `Result`: `true` = `Ok(v)`, `false` = `Err(v)`. Erros como VALORES
    /// (estilo Rust); o operador `?` desempacota `Ok` e propaga `Err`.
    Result(bool, Rc<Value>),
    /// Uma closure: a função + o environment onde foi definida (captura). O `name`
    /// é o nome da função/método de origem — usado para os tracebacks de runtime.
    Closure {
        name: Rc<str>,
        params: Vec<String>,
        body: Rc<Block>,
        env: Env,
    },
    /// Função nativa (implementada em Rust): print, len, ...
    Native(fn(&[Value]) -> Value),
    /// Função nativa **falível** de um módulo da stdlib — pode devolver um erro
    /// (ex.: argumentos do tipo errado, parse inválido).
    NativeFn(fn(&[Value]) -> Result<Value, String>),
    /// Um módulo da stdlib importado (`import log`) — um namespace de funções
    /// nativas acessíveis por `log.info(...)`.
    Module {
        name: Rc<String>,
        items: Rc<HashMap<String, Value>>,
    },
    /// Um objeto **opaco** da stdlib (ex.: `Duration`, `Stopwatch`) — guarda um
    /// valor Rust qualquer com um rótulo de tipo; os métodos de instância
    /// (`dt.millis()`) são despachados pela ponte (`modules::call_method`).
    Object {
        type_name: Rc<String>,
        data: Rc<dyn std::any::Any>,
    },
    /// Um canal de concorrência: guarda o **id** no `Scheduler` partilhado. Criado
    /// por `chan()`, usado com `c <- v` (send) e `<- c` (recv).
    Channel(usize),
    /// Um valor de um `enum` (tipo-soma): a variante + os seus campos.
    Enum {
        enum_name: Rc<String>,
        variant: Rc<String>,
        payload: Rc<Vec<Value>>,
    },
    /// Um construtor de variante com campos (`Circle`) — chamável: `Circle(2.0)`.
    /// As variantes nulárias (`Empty`) resolvem diretamente para `Value::Enum`.
    EnumCtor {
        enum_name: Rc<String>,
        variant: Rc<String>,
        arity: usize,
    },
}

/// Nome legível do tipo de um valor — para mensagens de erro que apontam a causa
/// (ex.: "operação `+` inválida entre inteiro e booleano").
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Int(_) => "integer",
        Value::Float(_) => "float",
        Value::Bool(_) => "boolean",
        Value::Str(_) => "string",
        Value::Nil => "nil",
        Value::List(_) => "list",
        Value::Tuple(_) => "tuple",
        Value::Map(_) => "map",
        Value::Struct { .. } => "struct",
        Value::Result(..) => "result",
        Value::Closure { .. } => "function",
        Value::Native(_) | Value::NativeFn(_) => "native function",
        Value::Module { .. } => "module",
        Value::Object { .. } => "object",
        Value::Channel(_) => "channel",
        Value::Enum { .. } => "enum",
        Value::EnumCtor { .. } => "enum constructor",
    }
}

/// Representação amigável de um valor (para `print`, ao contrário do `Debug`).
pub fn display(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Float(x) => x.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Str(s) => s.to_string(),
        Value::Nil => "nil".to_string(),
        Value::List(xs) => {
            let items: Vec<String> = xs.borrow().iter().map(display).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Tuple(xs) => {
            let items: Vec<String> = xs.iter().map(display).collect();
            format!("({})", items.join(", "))
        }
        Value::Map(m) => {
            let items: Vec<String> = m
                .borrow()
                .iter()
                .map(|(k, v)| format!("{k}: {}", display(v)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
        Value::Struct { type_name, fields } => {
            let f = fields.borrow();
            // ordem estável (alfabética) para uma saída determinística.
            let mut keys: Vec<&String> = f.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{k}: {}", display(&f[*k])))
                .collect();
            format!("{type_name} {{ {} }}", parts.join(", "))
        }
        Value::Result(true, v) => format!("Ok({})", display(v)),
        Value::Result(false, v) => format!("Err({})", display(v)),
        Value::Closure { .. } => "<fn>".to_string(),
        Value::Native(_) | Value::NativeFn(_) => "<native>".to_string(),
        Value::Module { name, .. } => format!("<module {name}>"),
        Value::Object { type_name, data } => {
            // O conjunto imprime-se como `set{a, b, c}` (não como `<Set>` opaco).
            if type_name.as_str() == "Set" {
                if let Some(s) = data.downcast_ref::<std::cell::RefCell<Vec<Value>>>() {
                    let items: Vec<String> = s.borrow().iter().map(display).collect();
                    return format!("set{{{}}}", items.join(", "));
                }
            }
            format!("<{type_name}>")
        }
        Value::Channel(id) => format!("<channel {id}>"),
        Value::Enum { variant, payload, .. } => {
            if payload.is_empty() {
                variant.to_string()
            } else {
                let parts: Vec<String> = payload.iter().map(display).collect();
                format!("{variant}({})", parts.join(", "))
            }
        }
        Value::EnumCtor { variant, .. } => format!("<ctor {variant}>"),
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Int(a), Int(b)) => a == b,
            (Float(a), Float(b)) => a == b,
            (Bool(a), Bool(b)) => a == b,
            (Str(a), Str(b)) => a == b,
            (Nil, Nil) => true,
            (List(a), List(b)) => *a.borrow() == *b.borrow(),
            (Tuple(a), Tuple(b)) => a == b,
            (Map(a), Map(b)) => *a.borrow() == *b.borrow(),
            (
                Struct {
                    type_name: ta,
                    fields: fa,
                },
                Struct {
                    type_name: tb,
                    fields: fb,
                },
            ) => ta == tb && *fa.borrow() == *fb.borrow(),
            (Result(oa, a), Result(ob, b)) => oa == ob && a == b,
            (Channel(a), Channel(b)) => a == b,
            (
                Enum { enum_name: ea, variant: va, payload: pa },
                Enum { enum_name: eb, variant: vb, payload: pb },
            ) => ea == eb && va == vb && pa == pb,
            // Dois conjuntos são iguais se contêm os mesmos elementos (sem ordem).
            (
                Object { type_name: ta, data: da },
                Object { type_name: tb, data: db },
            ) if ta.as_str() == "Set" && tb.as_str() == "Set" => {
                match (
                    da.downcast_ref::<std::cell::RefCell<Vec<Value>>>(),
                    db.downcast_ref::<std::cell::RefCell<Vec<Value>>>(),
                ) {
                    (Some(a), Some(b)) => {
                        let (a, b) = (a.borrow(), b.borrow());
                        a.len() == b.len() && a.iter().all(|x| b.contains(x))
                    }
                    _ => false,
                }
            }
            _ => false, // closures e nativas nunca são iguais
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Value::*;
        match self {
            Int(n) => write!(f, "Int({n})"),
            Float(x) => write!(f, "Float({x})"),
            Bool(b) => write!(f, "Bool({b})"),
            Str(s) => write!(f, "Str({s:?})"),
            Nil => write!(f, "Nil"),
            List(xs) => write!(f, "List({:?})", xs.borrow()),
            Tuple(xs) => write!(f, "Tuple({xs:?})"),
            Map(m) => write!(f, "Map({:?})", m.borrow()),
            Struct { type_name, fields } => write!(f, "Struct({type_name}, {:?})", fields.borrow()),
            Result(true, v) => write!(f, "Ok({v:?})"),
            Result(false, v) => write!(f, "Err({v:?})"),
            Closure { .. } => write!(f, "<closure>"),
            Native(_) | NativeFn(_) => write!(f, "<native>"),
            Module { name, .. } => write!(f, "<module {name}>"),
            Object { type_name, .. } => write!(f, "<{type_name}>"),
            Channel(id) => write!(f, "<channel {id}>"),
            Enum { variant, payload, .. } => write!(f, "Enum({variant}, {payload:?})"),
            EnumCtor { variant, .. } => write!(f, "<ctor {variant}>"),
        }
    }
}
