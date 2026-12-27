//! Environment: cadeia de escopos partilhados e mutáveis (`Rc<RefCell<…>>`).

use crate::value::Value;
use ayize_parser::name::Name;
use smallvec::SmallVec;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

pub type Env = Rc<RefCell<Scope>>;

/// Quantas variáveis cabem no escopo sem alocar. A maioria das funções e dos blocos tem menos.
const INLINE_VARS: usize = 4;

/// A partir de quantas variáveis um escopo local passa a mapa: percorrer a lista deixa de compensar (com
/// 300 variáveis numa função, um ciclo ficava 1,5 vezes mais lento do que com o mapa).
const MANY_VARS: usize = 32;

/// As variáveis de um escopo.
///
/// PORQUÊ duas formas: um escopo local tem poucas variáveis e nasce em cada chamada e em cada volta de um
/// ciclo. Uma lista com comparação de ponteiros ([`Name`]) é mais rápida do que um `HashMap`, e não aloca
/// (LE-016: metade do tempo do `fib` ia para isto). O mapa serve um local com muitas variáveis
/// ([`MANY_VARS`]) e o global, que tem uma entrada por função do programa e
/// também se procura por texto feito na hora (`Tipo#metodo`).
enum Vars {
    Local(SmallVec<[(Name, Value); INLINE_VARS]>),
    Map(VarMap),
}

type VarMap = HashMap<String, Value, std::hash::BuildHasherDefault<NameHasher>>;

/// Hasher dos nomes: o SipHash da std é caro, e aqui não há entrada hostil (os nomes são os do
/// próprio programa).
#[derive(Default)]
struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    fn finish(&self) -> u64 {
        // O `HashMap` usa os bits altos e os baixos: espalha os altos para baixo.
        self.0 ^ (self.0 >> 32)
    }
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
}

impl Vars {
    #[inline]
    fn get(&self, name: Name) -> Option<&Value> {
        match self {
            // Do fim para o princípio: num ciclo, o que se usa mais é o que se declarou por último.
            Vars::Local(v) => v.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| v),
            Vars::Map(m) => m.get(name.as_str()),
        }
    }
    #[inline]
    fn get_mut(&mut self, name: Name) -> Option<&mut Value> {
        match self {
            Vars::Local(v) => v.iter_mut().rev().find(|(n, _)| *n == name).map(|(_, v)| v),
            Vars::Map(m) => m.get_mut(name.as_str()),
        }
    }
    fn get_text(&self, name: &str) -> Option<&Value> {
        match self {
            Vars::Local(v) => v.iter().rev().find(|(n, _)| *n == *name).map(|(_, v)| v),
            Vars::Map(m) => m.get(name),
        }
    }
}

pub struct Scope {
    vars: Vars,
    parent: Option<Env>,
    /// Só num env global preguiçoso: o programa cujos nomes ainda não foram todos
    /// construídos (ver [`global_lazy`]).
    lazy: Option<Rc<LazyGlobal>>,
    /// Só num env global: os envs dos módulos `.az` que importa (ver [`Self::keep_module`]).
    /// Numa `Box`, para não pesar no escopo de cada chamada.
    modules: Option<Box<Modules>>,
    /// Muda sempre que uma variável do escopo muda de valor. Começa em 1 (ver [`Self::root_version`]).
    version: u64,
}

#[derive(Default)]
struct Modules(Vec<(String, Env)>);

/// O que um env global preguiçoso precisa para construir um nome no primeiro uso: o
/// programa, e o contexto em que o teria construído logo (o módulo, que qualifica os
/// tipos das anotações, e o ficheiro, para o depurador).
pub(crate) struct LazyGlobal {
    pub(crate) prog: Arc<ayize_parser::ast::Program>,
    /// A etiqueta do módulo `.az` que o programa é (`lib`: ver `typing::module_label`), ou `None` no programa principal.
    pub(crate) module: Option<String>,
    /// O ficheiro do módulo, ou `None` no programa principal.
    pub(crate) file: Option<std::path::PathBuf>,
    /// `true` no env de uma tarefa `spawn`: a `main` já carregou e validou este programa
    /// (as propriedades, E0611), e não se repete a validação em cada tarefa.
    pub(crate) checked: bool,
    /// Os nomes de tipo do programa, resolvidos uma vez por env (ver `typing::NameCtx`).
    names: std::cell::OnceCell<Rc<crate::typing::NameCtx>>,
    /// Os módulos `.az` que importa, pelo nome a que os ligou (AEP-0075: `lib.P`).
    imported: RefCell<Imported>,
}

/// (nome ligado pelo `import`, o módulo).
pub(crate) type Imported = Vec<(String, Rc<LazyGlobal>)>;

impl LazyGlobal {
    /// Os nomes de tipo do programa. Só se chama dentro do contexto do módulo (ver
    /// `crate::with_lazy_ctx`), que é o que a qualificação dos tipos lê.
    pub(crate) fn names(&self) -> Rc<crate::typing::NameCtx> {
        self.names.get_or_init(|| Rc::new(crate::typing::NameCtx::from_program(&self.prog, self.imported.borrow().clone()))).clone()
    }
}

/// Cria o environment global (sem pai).
pub fn global() -> Env {
    Rc::new(RefCell::new(Scope { vars: Vars::Map(VarMap::default()), parent: None, lazy: None, modules: None, version: 1 }))
}

/// De quem é um env global preguiçoso (ver [`global_lazy`]).
#[derive(Clone, Copy)]
pub(crate) enum Origin<'a> {
    /// O programa principal, na `main` de uma corrida.
    Main,
    /// O programa principal, numa tarefa `spawn` (a `main` já o carregou e validou).
    Task,
    /// Um módulo `.az`: a etiqueta (ver `typing::module_label`) e o ficheiro.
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
        imported: RefCell::new(Vec::new()),
    };
    Rc::new(RefCell::new(Scope { vars: Vars::Map(VarMap::default()), parent: None, lazy: Some(Rc::new(lazy)), modules: None, version: 1 }))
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
    env.borrow_mut().define(name, value.clone());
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

/// Nos escopos de um worker do `parallel` não há módulos carregados: a etiqueta do módulo da função e a de cada
/// módulo que ele importa (prefixadas por isto) vão com ela, com nomes que nenhum programa pode escrever.
const LABEL: &str = "@module ";

/// O que [`home`] e [`import_label`] precisam num worker, para uma função definida em `scope`.
pub(crate) fn labels(scope: &Env) -> Vec<(String, String)> {
    let root = root(scope);
    if lazy_of(&root).is_none() {
        // Já num worker: as que vieram com a função passam ao seguinte.
        let sent: Vec<(String, String)> = locals(scope)
            .into_iter()
            .filter_map(|(name, v)| match v {
                Value::Str(l) if name.starts_with(LABEL) => Some((name, l.as_ref().clone())),
                _ => None,
            })
            .collect();
        if !sent.is_empty() {
            return sent;
        }
    }
    let own = lazy_of(&root).and_then(|lz| lz.module.clone()).map(|m| (LABEL.to_string(), m));
    let imported = root.borrow().imported();
    own.into_iter().chain(imported.into_iter().filter_map(|(b, lz)| Some((format!("{LABEL}{b}"), lz.module.clone()?)))).collect()
}

fn sent_label(scope: &Env, binding: &str) -> Option<String> {
    match crate::lookup(scope, &format!("{LABEL}{binding}")) {
        Some(Value::Str(s)) => Some(s.as_ref().clone()),
        _ => None,
    }
}

/// A etiqueta do módulo a que o código em `scope` pertence (ver `typing::module_label`); vazia no programa.
pub(crate) fn home(scope: &Env) -> String {
    match lazy_of(&root(scope)) {
        Some(lz) => lz.module.clone().unwrap_or_default(),
        None => sent_label(scope, "").unwrap_or_default(),
    }
}

/// Se o código em `scope` pertence ao módulo com a etiqueta `module`: o `home(scope) == module`, sem cópias.
pub(crate) fn is_home(scope: &Env, module: &str) -> bool {
    let e = scope.borrow();
    match (&e.parent, &e.lazy) {
        (Some(p), _) => is_home(p, module),
        (None, Some(lz)) => lz.module.as_deref().unwrap_or_default() == module,
        (None, None) => {
            drop(e);
            sent_label(scope, "").unwrap_or_default() == module
        }
    }
}

/// O env do módulo que `scope` importa com o nome `binding`.
pub(crate) fn import_env(scope: &Env, binding: &str) -> Option<Env> {
    let root = root(scope);
    let found = root.borrow().modules.iter().flat_map(|m| &m.0).rev().find(|(b, _)| b == binding).map(|(_, e)| e.clone());
    found
}

/// A etiqueta do módulo que `scope` importa com o nome `binding`.
pub(crate) fn import_label(scope: &Env, binding: &str) -> Option<String> {
    match import_env(scope, binding) {
        Some(e) => lazy_of(&e)?.module.clone(),
        None => sent_label(scope, binding),
    }
}

/// O env global onde `scope` assenta (o do programa, ou o do módulo da função que corre).
pub(crate) fn root(scope: &Env) -> Env {
    let mut e = scope.clone();
    loop {
        let parent = e.borrow().parent.clone();
        match parent {
            Some(p) => e = p,
            None => return e,
        }
    }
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
        vars: Vars::Local(SmallVec::new()),
        parent: Some(parent.clone()),
        lazy: None,
        modules: None,
        version: 1,
    }))
}

/// Larga `scope`. Devolve-o, vazio, se mais ninguém o tinha: serve para o próximo [`child_in`].
pub(crate) fn retire(mut scope: Env) -> Option<Env> {
    let cell = Rc::get_mut(&mut scope)?.get_mut();
    match &mut cell.vars {
        Vars::Local(v) => v.clear(),
        Vars::Map(m) => m.clear(),
    }
    // Um escopo por usar não pode contar como mais um dono do pai.
    cell.parent = None;
    Some(scope)
}

/// O [`child`], num escopo que o [`retire`] devolveu, se houver um.
pub(crate) fn child_in(spare: Option<Env>, parent: &Env) -> Env {
    match spare {
        Some(mut scope) => match Rc::get_mut(&mut scope) {
            Some(cell) => {
                cell.get_mut().parent = Some(parent.clone());
                scope
            }
            None => child(parent),
        },
        None => child(parent),
    }
}

/// O valor de `name` neste escopo, sem subir aos de fora.
#[inline]
pub(crate) fn own(scope: &Env, name: Name) -> Option<Value> {
    scope.borrow().vars.get(name).cloned()
}

impl Scope {
    /// A versão do escopo global (`None` num local): enquanto não mudar, um nome que lá se procurou vale o
    /// mesmo. É o que deixa o bytecode não voltar a procurar uma função em cada chamada (`vm::Global`).
    #[inline]
    pub(crate) fn root_version(&self) -> Option<u64> {
        self.parent.is_none().then_some(self.version)
    }

    pub fn define(&mut self, name: &str, v: Value) {
        self.version += 1;
        match &mut self.vars {
            Vars::Local(_) => self.bind(Name::new(name), v),
            Vars::Map(m) => {
                m.insert(name.to_string(), v);
            }
        }
    }

    /// O [`define`](Self::define) do avaliador, que já tem o nome internado.
    #[inline]
    pub(crate) fn bind(&mut self, name: Name, v: Value) {
        self.version += 1;
        if let Some(slot) = self.vars.get_mut(name) {
            *slot = v; // `let x` outra vez no mesmo bloco
            return;
        }
        match &mut self.vars {
            Vars::Local(vars) if vars.len() >= MANY_VARS => {
                let mut m: VarMap = vars.drain(..).map(|(n, v)| (n.to_string(), v)).collect();
                m.insert(name.to_string(), v);
                self.vars = Vars::Map(m);
            }
            Vars::Local(vars) => vars.push((name, v)),
            Vars::Map(m) => {
                m.insert(name.to_string(), v);
            }
        }
    }

    /// Esvazia o escopo e devolve os valores retirados (quem chama larga-os DEPOIS de
    /// soltar o `borrow_mut`, para que um `Drop` nunca encontre esta célula emprestada).
    ///
    /// PORQUÊ: as funções de topo são closures que capturam o env onde vivem
    /// (env → closure → env): um ciclo `Rc` que nunca se liberta. Uma tarefa `spawn`
    /// que termina esvazia o seu env global — e o de cada módulo importado — para
    /// partir esses ciclos (auditoria 2026-12: cada `spawn` vazava o env inteiro).
    pub fn clear(&mut self) -> Vec<Value> {
        self.version += 1;
        match &mut self.vars {
            Vars::Local(v) => v.drain(..).map(|(_, v)| v).collect(),
            Vars::Map(m) => m.drain().map(|(_, v)| v).collect(),
        }
    }

    /// Os envs dos módulos que este escopo importa.
    pub(crate) fn modules(&self) -> Vec<Env> {
        self.modules.iter().flat_map(|m| &m.0).map(|(_, e)| e.clone()).collect()
    }

    /// Segura o env de um módulo que este escopo importa, enquanto o escopo viver.
    ///
    /// PORQUÊ: o registo de tipos só tem o env por uma referência fraca (ver
    /// `TaskCtx::lazy_types`). As funções exportadas também o seguram, mas um módulo pode só
    /// ter tipos: sem isto, `json.parse(texto, lib.User)` já não encontrava `lib.User`.
    pub(crate) fn keep_module(&mut self, binding: &str, module: Env) {
        if let (Some(me), Some(lz)) = (&self.lazy, lazy_of(&module)) {
            me.imported.borrow_mut().push((binding.to_string(), lz));
        }
        self.modules.get_or_insert_default().0.push((binding.to_string(), module));
    }

    /// Os módulos `.az` que este escopo importa, pelo nome a que os ligou.
    pub(crate) fn imported(&self) -> Imported {
        self.modules.iter().flat_map(|m| &m.0).filter_map(|(b, e)| Some((b.clone(), lazy_of(e)?))).collect()
    }

    /// Os envs dos módulos importados, que este escopo deixa de segurar.
    pub(crate) fn take_modules(&mut self) -> Vec<Env> {
        self.modules.take().map(|m| m.0.into_iter().map(|(_, e)| e).collect()).unwrap_or_default()
    }

    /// Para o colector de ciclos (`gc`): visita os valores (`f`) e o pai (`p`) deste escopo.
    /// Devolve `false` no escopo global, que está vivo por definição e não se explora.
    pub(crate) fn gc_visit(&self, f: &mut dyn FnMut(&Value), p: &mut dyn FnMut(&Env)) -> bool {
        let Some(parent) = &self.parent else { return false };
        match &self.vars {
            Vars::Local(v) => v.iter().for_each(|(_, v)| f(v)),
            Vars::Map(m) => m.values().for_each(f),
        }
        p(parent);
        true
    }

    /// Para o colector de ciclos: esvazia o escopo (variáveis e pai) de um ciclo recolhido.
    pub(crate) fn gc_take(&mut self) -> (Vec<Value>, Option<Env>) {
        (self.clear(), self.parent.take())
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
        let mut vars: Vec<(&str, &Value)> = match &scope.vars {
            Vars::Local(v) => v.iter().map(|(n, v)| (n.as_str(), v)).collect(),
            Vars::Map(m) => m.iter().map(|(n, v)| (n.as_str(), v)).collect(),
        };
        vars.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in vars {
            if seen.insert(k.to_string()) {
                out.push((k.to_string(), v.clone()));
            }
        }
        cur = scope.parent.clone();
    }
    out
}

/// O [`lookup`] do avaliador, que já tem o nome internado.
pub(crate) fn get(env: &Env, name: Name) -> Option<Value> {
    let scope = env.borrow();
    if let Some(v) = scope.vars.get(name) {
        return Some(v.clone());
    }
    match &scope.parent {
        Some(p) => get(p, name),
        None => {
            drop(scope);
            crate::builtin(&name).or_else(|| lazy_import(env, &name))
        }
    }
}

/// Procura um nome subindo a cadeia de environments.
pub fn lookup(env: &Env, name: &str) -> Option<Value> {
    let scope = env.borrow();
    if let Some(v) = scope.vars.get_text(name) {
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
pub fn assign(env: &Env, name: Name, v: Value) -> bool {
    let mut scope = env.borrow_mut();
    if let Some(slot) = scope.vars.get_mut(name) {
        let track = crate::gc::tracks_env(env, &v); // `x = <contentor>` pode fechar um ciclo
        let old = std::mem::replace(slot, v);
        scope.version += 1;
        // Solta o empréstimo antes de largar o valor antigo: o fim dele pode correr código que lê o escopo.
        drop(scope);
        drop(old);
        if track {
            crate::gc::note_env(env);
        }
        return true;
    }
    // Só se lê a partir daqui: um escopo de fora não precisa do empréstimo para escrita deste.
    drop(scope);
    let scope = env.borrow();
    match &scope.parent {
        Some(p) => assign(p, name, v),
        // `print = …` sem `let` substituía o builtin no global; continua a substituir
        // (sombreia-o no global, que é onde ele estava).
        // O mesmo para um import ainda por construir: `time = …` substitui o módulo.
        None => {
            drop(scope);
            let known = crate::builtin(&name).is_some() || lazy_import(env, &name).is_some();
            if known {
                env.borrow_mut().define(&name, v);
            }
            known
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(v: Option<Value>) -> Option<i64> {
        match v {
            Some(Value::Int(n)) => Some(n),
            _ => None,
        }
    }

    #[test]
    fn um_escopo_com_muitas_variaveis_passa_a_mapa_sem_perder_nenhuma() {
        let g = global();
        let e = child(&g);
        let names: Vec<Name> = (0..3 * MANY_VARS).map(|i| Name::new(&format!("v{i}"))).collect();
        for (i, n) in names.iter().enumerate() {
            e.borrow_mut().bind(*n, Value::Int(i as i64));
            e.borrow_mut().bind(names[0], Value::Int(-(i as i64))); // redefinir não acrescenta
        }
        assert!(matches!(e.borrow().vars, Vars::Map(_)));
        assert!(assign(&e, names[5], Value::Int(500)));
        assert_eq!(int(get(&e, names[0])), Some(1 - 3 * MANY_VARS as i64));
        assert_eq!(int(get(&e, names[5])), Some(500));
        assert_eq!(int(lookup(&e, "v40")), Some(40));
        assert_eq!(locals(&e).len(), names.len());
        assert_eq!(e.borrow_mut().clear().len(), names.len());
    }
}
