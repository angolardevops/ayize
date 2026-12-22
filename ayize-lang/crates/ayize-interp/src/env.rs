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

    /// Esvazia o escopo e devolve os valores retirados (quem chama larga-os DEPOIS de
    /// soltar o `borrow_mut`, para que um `Drop` nunca encontre esta célula emprestada).
    ///
    /// PORQUÊ: as funções de topo são closures que capturam o env onde vivem
    /// (env → closure → env): um ciclo `Rc` que nunca se liberta. Uma tarefa `spawn`
    /// que termina esvazia o seu env global — e o de cada módulo importado — para
    /// partir esses ciclos (auditoria 2026-12: cada `spawn` vazava o env inteiro).
    pub fn clear(&mut self) -> Vec<Value> {
        self.vars.drain().map(|(_, v)| v).collect()
    }

    /// Para o colector de ciclos (`gc`): visita os valores (`f`) e o pai (`p`) deste escopo.
    /// Devolve `false` no escopo global, que está vivo por definição e não se explora.
    pub(crate) fn gc_visit(&self, f: &mut dyn FnMut(&Value), p: &mut dyn FnMut(&Env)) -> bool {
        let Some(parent) = &self.parent else { return false };
        self.vars.values().for_each(f);
        p(parent);
        true
    }

    /// Para o colector de ciclos: esvazia o escopo (variáveis e pai) de um ciclo recolhido.
    pub(crate) fn gc_take(&mut self) -> (HashMap<String, Value>, Option<Env>) {
        (std::mem::take(&mut self.vars), self.parent.take())
    }
}

/// As variáveis LOCAIS visíveis a partir de `env` (para o depurador): sobe a cadeia
/// sem incluir o escopo global (as funções de topo e os builtins), o mais interno
/// sombreia o externo, e cada escopo sai ordenado por nome (vista estável).
pub fn locals(env: &Env) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur = Some(env.clone());
    while let Some(e) = cur {
        let scope = e.borrow();
        if scope.parent.is_none() {
            break; // o global: funções de topo, imports e builtins
        }
        let mut vars: Vec<(&String, &Value)> = scope.vars.iter().collect();
        vars.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in vars {
            if seen.insert(k.clone()) {
                out.push((k.clone(), v.clone()));
            }
        }
        cur = scope.parent.clone();
    }
    out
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
        let track = crate::gc::tracks(&v); // `x = <contentor>` pode fechar um ciclo
        env.borrow_mut().vars.insert(name.to_string(), v);
        if track {
            crate::gc::note_env(env);
        }
        return true;
    }
    let parent = env.borrow().parent.clone();
    match parent {
        Some(p) => assign(&p, name, v),
        None => false,
    }
}
