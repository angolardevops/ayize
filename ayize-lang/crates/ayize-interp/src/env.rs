//! Environment: cadeia de escopos partilhados e mutáveis (`Rc<RefCell<…>>`).

use crate::value::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

pub type Env = Rc<RefCell<Scope>>;

pub struct Scope {
    vars: HashMap<String, Value>,
    parent: Option<Env>,
    /// Só no env global de uma tarefa `spawn`: o programa cujos imports da stdlib ainda
    /// não foram construídos (ver [`global_lazy`]).
    lazy: Option<Arc<ayize_parser::ast::Program>>,
}

/// Cria o environment global (sem pai).
pub fn global() -> Env {
    Rc::new(RefCell::new(Scope { vars: HashMap::new(), parent: None, lazy: None }))
}

/// O env global de uma tarefa `spawn`, com os imports da stdlib de `prog` preguiçosos:
/// o módulo só é construído (e definido aqui) quando a tarefa lê o nome pela primeira vez.
///
/// PORQUÊ: cada tarefa constrói o seu env (os valores são `Rc`, não se partilham entre
/// tarefas), e construir um módulo é um `HashMap` com uma `String` por função: só o
/// `import time` custava ~3,7 KiB por tarefa, mesmo numa tarefa que não o usa (AEP-0029).
/// Os módulos da stdlib não têm estado (`modules::load_module` só junta ponteiros para
/// funções), por isso construí-lo mais tarde não muda o que o programa vê. A `main` já
/// validou os imports (os erros E0426 saem lá).
pub fn global_lazy(prog: Arc<ayize_parser::ast::Program>) -> Env {
    Rc::new(RefCell::new(Scope { vars: HashMap::new(), parent: None, lazy: Some(prog) }))
}

/// Se `env` é um global preguiçoso, o módulo da stdlib importado como `name`, já
/// construído e definido em `env`.
fn lazy_import(env: &Env, name: &str) -> Option<Value> {
    let module = {
        let scope = env.borrow();
        let prog = scope.lazy.as_ref()?;
        let imp = prog.imports.iter().find(|i| i.binding == name)?;
        if !crate::modules::is_stdlib_module(&imp.module) {
            return None;
        }
        crate::modules::load_module(&imp.module)?
    };
    env.borrow_mut().vars.insert(name.to_string(), module.clone());
    Some(module)
}

/// Se o import da stdlib ligado a `binding` pode esperar pelo primeiro uso em `env`.
/// Um import com o nome de um builtin fica imediato: tem de o sombrear.
pub(crate) fn defers_import(env: &Env, module: &str, binding: &str) -> bool {
    env.borrow().lazy.is_some()
        && crate::builtin(binding).is_none()
        && crate::modules::is_stdlib_module(module)
}

/// Cria um environment filho (novo escopo).
pub fn child(parent: &Env) -> Env {
    Rc::new(RefCell::new(Scope {
        vars: HashMap::new(),
        parent: Some(parent.clone()),
        lazy: None,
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
        // Depois do global: os builtins (ver `crate::builtin`) e, numa tarefa, os imports
        // da stdlib ainda por construir (ver `global_lazy`).
        None => {
            drop(scope);
            crate::builtin(name).or_else(|| lazy_import(env, name))
        }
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
        // `print = …` sem `let` substituía o builtin no global; continua a substituir
        // (sombreia-o no global, que é onde ele estava).
        // O mesmo para um import ainda por construir: `time = …` substitui o módulo.
        None if crate::builtin(name).is_some() || lazy_import(env, name).is_some() => {
            env.borrow_mut().vars.insert(name.to_string(), v);
            true
        }
        None => false,
    }
}
