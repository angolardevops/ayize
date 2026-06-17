//! Environment: cadeia de escopos partilhados e mutáveis (`Rc<RefCell<…>>`).

use crate::value::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub type Env = Rc<RefCell<Scope>>;

pub struct Scope {
    vars: HashMap<String, Value>,
    parent: Option<Env>,
}

/// Cria o environment global (sem pai).
pub fn global() -> Env {
    Rc::new(RefCell::new(Scope { vars: HashMap::new(), parent: None }))
}

/// Cria um environment filho (novo escopo).
pub fn child(parent: &Env) -> Env {
    Rc::new(RefCell::new(Scope {
        vars: HashMap::new(),
        parent: Some(parent.clone()),
    }))
}

impl Scope {
    pub fn define(&mut self, name: &str, v: Value) {
        self.vars.insert(name.to_string(), v);
    }
}

/// Procura um nome subindo a cadeia de environments.
pub fn lookup(env: &Env, name: &str) -> Option<Value> {
    let scope = env.borrow();
    if let Some(v) = scope.vars.get(name) {
        return Some(v.clone());
    }
    match &scope.parent {
        Some(p) => lookup(p, name),
        None => None,
    }
}

/// Atribui a um nome JÁ existente (procura o escopo onde foi declarado).
/// Devolve `false` se o nome não existir em lado nenhum.
pub fn assign(env: &Env, name: &str, v: Value) -> bool {
    if env.borrow().vars.contains_key(name) {
        env.borrow_mut().vars.insert(name.to_string(), v);
        return true;
    }
    let parent = env.borrow().parent.clone();
    match parent {
        Some(p) => assign(&p, name, v),
        None => false,
    }
}
