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
    /// Só num env global preguiçoso: o programa cujos nomes ainda não foram todos
    /// construídos (ver [`global_lazy`]).
    lazy: Option<Rc<LazyGlobal>>,
}

/// O que um env global preguiçoso precisa para construir um nome no primeiro uso: o
/// programa, e o contexto em que o teria construído logo (o módulo, que qualifica os
/// tipos das anotações, e o ficheiro, para o depurador).
pub(crate) struct LazyGlobal {
    pub(crate) prog: Arc<ayize_parser::ast::Program>,
    /// O módulo `.az` que o programa é (`lib`), ou `None` no programa principal.
    pub(crate) module: Option<String>,
    /// O ficheiro do módulo, ou `None` no programa principal.
    pub(crate) file: Option<std::path::PathBuf>,
    /// `true` no env de uma tarefa `spawn`: a `main` já carregou e validou este programa
    /// (as propriedades, E0611), e não se repete a validação em cada tarefa.
    pub(crate) checked: bool,
    /// Os nomes de tipo do programa, resolvidos uma vez por env (ver `typing::NameCtx`).
    names: std::cell::OnceCell<Rc<crate::typing::NameCtx>>,
}

impl LazyGlobal {
    /// Os nomes de tipo do programa. Só se chama dentro do contexto do módulo (ver
    /// `crate::with_lazy_ctx`), que é o que a qualificação dos tipos lê.
    pub(crate) fn names(&self) -> Rc<crate::typing::NameCtx> {
        self.names.get_or_init(|| Rc::new(crate::typing::NameCtx::from_program(&self.prog))).clone()
    }
}

/// Cria o environment global (sem pai).
pub fn global() -> Env {
    Rc::new(RefCell::new(Scope { vars: HashMap::new(), parent: None, lazy: None }))
}

/// De quem é um env global preguiçoso (ver [`global_lazy`]).
#[derive(Clone, Copy)]
pub(crate) enum Origin<'a> {
    /// O programa principal, na `main` de uma corrida.
    Main,
    /// O programa principal, numa tarefa `spawn` (a `main` já o carregou e validou).
    Task,
    /// Um módulo `.az`: o nome com que é importado e o ficheiro.
    Module(&'a str, &'a std::path::Path),
}

/// Um env global preguiçoso para `prog` (ver [`Origin`]). Os imports da stdlib, as
/// funções de topo, os métodos e os tipos só são construídos (e definidos aqui) quando
/// o programa os lê pela primeira vez.
///
/// PORQUÊ: cada tarefa constrói o seu env (os valores são `Rc`, não se partilham entre
/// tarefas), e construir um módulo é um `HashMap` com uma `String` por função: só o
/// `import time` custava ~3,7 KiB por tarefa, mesmo numa tarefa que não o usa (AEP-0029).
/// Os módulos da stdlib não têm estado (`modules::load_module` só junta ponteiros para
/// funções), por isso construí-lo mais tarde não muda o que o programa vê. A `main` já
/// validou os imports (os erros E0426 saem lá).
pub(crate) fn global_lazy(prog: Arc<ayize_parser::ast::Program>, origin: Origin) -> Env {
    let (module, file) = match origin {
        Origin::Module(m, f) => (Some(m.to_string()), Some(f.to_path_buf())),
        Origin::Main | Origin::Task => (None, None),
    };
    let lazy = LazyGlobal {
        prog,
        module,
        file,
        checked: matches!(origin, Origin::Task),
        names: std::cell::OnceCell::new(),
    };
    Rc::new(RefCell::new(Scope { vars: HashMap::new(), parent: None, lazy: Some(Rc::new(lazy)) }))
}

/// Se `env` é um global preguiçoso (ver [`global_lazy`]).
pub(crate) fn is_lazy(env: &Env) -> bool {
    env.borrow().lazy.is_some()
}

/// Se `env` é um global preguiçoso, o valor de `name` ainda por construir, já
/// construído e definido em `env`: um import da stdlib, ou uma função de topo do
/// programa (ver [`defers_fn`]).
fn lazy_import(env: &Env, name: &str) -> Option<Value> {
    let lz = env.borrow().lazy.clone()?;
    let prog = &lz.prog;
    // Um método (`Tipo#metodo`, `Tipo#@get:nome`): nenhum import ou função tem `#`.
    let value = if let Some((ty, key)) = name.split_once('#') {
        crate::lazy_method(&lz, env, ty, key)?
    } else if let Some(proxy) = crate::lazy_type_proxy(&lz, name) {
        proxy // um `struct`/`type` redefine uma função homónima
    } else if let Some(f) = prog.functions.iter().rfind(|f| f.name == name) {
        // A última declaração ganha, como na construção imediata (que redefine).
        crate::lazy_fn(&lz, env, f)
    } else {
        let imp = prog.imports.iter().rfind(|i| i.binding == name)?;
        if !crate::modules::is_stdlib_module(&imp.module) {
            return None; // um `.az` foi construído logo
        }
        crate::modules::load_module(&imp.module)?
    };
    env.borrow_mut().vars.insert(name.to_string(), value.clone());
    Some(value)
}

/// Se a função de topo `name` pode esperar pelo primeiro uso em `env` (ver
/// [`lazy_import`]).
///
/// PORQUÊ: construir o env de uma tarefa `spawn` criava uma closure e resolvia as
/// anotações de tipo de TODAS as funções do programa, e o custo do `spawn` crescia com
/// o programa (~0,1 µs por função: 25 µs com 200 funções, mesmo que a tarefa só chame
/// uma). Uma função de topo é uma closure sobre o env global sem estado próprio, por
/// isso criá-la no primeiro uso não muda o que o programa vê. Uma função com o nome de
/// um builtin fica imediata: tem de o sombrear (o `lookup` procura os builtins antes).
/// O mesmo para uma função com o nome de um import: a função redefine-o.
pub(crate) fn defers_fn(env: &Env, name: &str) -> bool {
    match &env.borrow().lazy {
        Some(lz) => crate::builtin(name).is_none() && !lz.prog.imports.iter().any(|i| i.binding == name),
        None => false,
    }
}

/// Se o nome do `struct`/`type` `name` (o valor que permite `Tipo.metodo(...)`) pode
/// esperar pelo primeiro uso em `env`. Fica imediato quando outra coisa com o mesmo nome
/// tem de ficar por baixo dele: um builtin, um import, ou uma variante de `enum` (que a
/// construção imediata define antes dos `struct`).
pub(crate) fn defers_type(env: &Env, name: &str, is_struct: bool) -> bool {
    match &env.borrow().lazy {
        Some(lz) => {
            defers_fn(env, name)
                && !(is_struct && lz.prog.enums.iter().any(|e| e.variants.iter().any(|v| v.name == name)))
        }
        None => false,
    }
}

/// O `LazyGlobal` de `env`, se for um global preguiçoso.
pub(crate) fn lazy_of(env: &Env) -> Option<Rc<LazyGlobal>> {
    env.borrow().lazy.clone()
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
        let track = crate::gc::tracks_env(env, &v); // `x = <contentor>` pode fechar um ciclo
        env.borrow_mut().vars.insert(name.to_string(), v);
        if track {
            crate::gc::note_env(env);
        }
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
