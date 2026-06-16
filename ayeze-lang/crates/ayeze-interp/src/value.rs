//! Os valores de runtime do interpretador.

use crate::env::Env;
use ayeze_parser::ast::Block;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Rc<String>),
    Nil,
    List(Rc<RefCell<Vec<Value>>>),
    /// Uma closure: a função + o environment onde foi definida (captura).
    Closure {
        params: Vec<String>,
        body: Rc<Block>,
        env: Env,
    },
    /// Função nativa (implementada em Rust): print, len, ...
    Native(fn(&[Value]) -> Value),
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
        Value::Closure { .. } => "function",
        Value::Native(_) => "native function",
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
        Value::Closure { .. } => "<fn>".to_string(),
        Value::Native(_) => "<native>".to_string(),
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
            Closure { .. } => write!(f, "<closure>"),
            Native(_) => write!(f, "<native>"),
        }
    }
}
