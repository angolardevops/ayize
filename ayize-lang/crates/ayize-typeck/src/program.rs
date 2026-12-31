//! Verificação de tipos ao nível do programa (AEP-0043).
//!
//! Cada corpo é verificado com o tipo de cada nome: o anotado, ou o do valor de um `let`. Um nome guarda
//! sempre o mesmo tipo. O de `let xs = []` vem do que se faz com `xs`: por isso os corpos percorrem-se até não se
//! saber mais nada, e o que sobra é E0628. `Ty::Dyn` é sempre um `dyn` que alguém escreveu, ou um caso que o
//! AEP-0043 lista como por fazer: passa aqui, e o runtime confere-o.
//!
//! `==` entre tipos diferentes dá `false` em runtime, e não é erro.

use crate::check::{propagable, Run, TypeEnv};
use crate::patterns;
use crate::infer::{Infer, LambdaBody, LambdaRet, TypeError};
use crate::ty::{display_ty, Ty, Why};
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Expr, Function, MatchArm, Pattern, Program, SelectOp, Spanned, Stmt};
use std::collections::{HashMap, HashSet};

/// Um diagnóstico de tipo com código (estático), mensagem e o span (bytes) do
/// **statement** onde o mismatch foi provado. `None` = AST sintética (span `0..0`)
/// — o renderer degrada honestamente para uma mensagem sem caret.
#[derive(Debug, Clone)]
pub struct TypeDiag {
    pub code: &'static str,
    pub msg: String,
    pub span: Option<Span>,
}

impl TypeDiag {
    /// `true` para um aviso (`W…`): não bloqueia o `run`.
    pub fn is_warning(&self) -> bool {
        self.code.starts_with('W')
    }
}

/// As reatribuições do programa, por nome: os valores de `x = e` e os nomes alvo de
/// uma atribuição composta (`x += e`, cujo tipo não se conhece aqui).
#[derive(Default)]
pub(crate) struct Assigns<'a> {
    pub(crate) values: HashMap<String, Vec<&'a Expr>>,
    pub(crate) compound: HashSet<String>,
    /// Há algum `?` no corpo (também dentro de closures: conservador). Usado pela
    /// `table`: um `?` faz a função devolver um `Err`, por isso o retorno não é um primitivo.
    pub(crate) has_try: bool,
    /// Há alguma `@pure fn` local.
    pub(crate) has_pure: bool,
}

/// Marca interna de `scan_matches`: `nome.bytes()` com `nome` provado `str`. Não é um
/// diagnóstico: `check_program_with_receivers` separa-as dos restantes.
const STR_BYTES: &str = "str.bytes";

/// Verifica um programa inteiro e devolve os mismatches demonstráveis.
pub fn check_program(prog: &Program) -> Vec<TypeDiag> {
    check_program_with_receivers(prog).0
}

/// Os spans dos nomes `x` em `x.bytes()` que são `str` (anotado ou propagado). Não olha
/// para reatribuições: quem usa isto tem de excluir os nomes reatribuídos (AEP-0041 F3).
pub fn str_bytes_receivers(prog: &Program) -> Vec<Span> {
    check_program_with_receivers(prog).1
}

/// `check_program` e `str_bytes_receivers` numa só passagem.
pub fn check_program_with_receivers(prog: &Program) -> (Vec<TypeDiag>, Vec<Span>) {
    let (marks, diags): (Vec<_>, Vec<_>) = check_all(prog, None).into_iter().partition(|d| d.code == STR_BYTES);
    (diags, marks.into_iter().filter_map(|d| d.span).collect())
}

/// O que se vê de cada função ao verificar `prog`.
pub(crate) fn observed(prog: &Program) -> crate::signatures::Observed {
    let by = crate::signatures::Observer::default();
    // A segunda volta já sabe o que se envia por cada canal e o que se junta a cada lista vazia.
    check_all(prog, Some(by.clone()));
    check_all(prog, Some(by.clone()));
    by.take()
}

/// O ambiente das funções de `prog`: tudo o que elas vêem de fora de si.
pub(crate) fn global_env(prog: &Program) -> TypeEnv {
    // Ambiente permissivo: todo o nome conhecido → Dyn (nunca "desconhecido").
    let mut names = HashSet::new();
    for f in &prog.functions {
        collect_names_fn(f, &mut names);
        names.insert(f.name.clone());
    }
    for t in &prog.types {
        names.insert(t.name.clone());
        for m in &t.methods {
            collect_names_fn(m, &mut names);
        }
    }
    // v0.3: impl blocks, models, structs, datasets
    for blk in &prog.impl_blocks {
        names.insert(blk.for_type.clone());
        for m in &blk.methods { collect_names_fn(m, &mut names); }
    }
    for mdl in &prog.models  { names.insert(mdl.name.clone()); }
    for s   in &prog.structs { names.insert(s.name.clone()); }
    for ds  in &prog.datasets { names.insert(ds.name.clone()); }
    for g   in &prog.graphs  { names.insert(g.name.clone()); }
    for ck  in &prog.checkpoints { names.insert(ck.name.clone()); }
    for b in [
        "print",
        "Ok",
        "Err",
        "is_ok",
        "is_err",
        "unwrap_or",
        "assert",
        "assert_eq",
        "assert_ne",
        "assert_err",
        "assert_close",
        "len",
        "close",
        "self",
        "nil",
    ] {
        names.insert(b.to_string());
    }
    let own: HashSet<&str> = prog
        .types
        .iter()
        .map(|t| &t.name)
        .chain(prog.structs.iter().map(|s| &s.name))
        .chain(prog.functions.iter().map(|f| &f.name))
        .chain(prog.enums.iter().flat_map(|e| e.variants.iter().map(|v| &v.name)))
        .map(String::as_str)
        .collect();
    let conversions: HashSet<&'static str> =
        ayize_parser::num::CONVERSIONS.iter().copied().filter(|c| !own.contains(c)).collect();
    names.extend(conversions.iter().map(|c| c.to_string()));
    let mut env = TypeEnv::new();
    env.set_conversions(conversions);
    let library = &ayize_parser::stdlib::stdlib().modules;
    let modules = prog.imports.iter().filter(|i| library.contains_key(&i.module));
    let declared = own.iter().map(|n| n.to_string()).chain(prog.contracts.iter().map(|c| c.name.clone()));
    env.set_library(
        modules.map(|i| (i.binding.clone(), i.module.clone())).collect(),
        declared.chain(prog.enums.iter().map(|e| e.name.clone())).chain(prog.models.iter().map(|m| m.name.clone())).collect(),
    );
    for n in &names {
        env.define(n, Ty::Dyn);
    }
    // Tipos nominais que o runtime verifica (structs, `type` e enums declarados) e as
    // variantes de enum sem ambiguidade (um nome que é também função, tipo ou variante
    // de outro enum fica de fora: o construtor não se distingue).
    let mut taken: HashSet<&str> = prog.functions.iter().map(|f| f.name.as_str()).collect();
    for s in &prog.structs {
        taken.insert(&s.name);
    }
    for t in &prog.types {
        taken.insert(&t.name);
    }
    for c in &prog.contracts {
        taken.insert(&c.name);
    }
    // `Tensor`/`Var` são objectos da stdlib com aritmética própria: nunca nominais.
    let nominal_ok = |n: &str| !matches!(n, "Tensor" | "Var") && !prog.contracts.iter().any(|c| c.name == n);
    for n in prog.structs.iter().map(|s| &s.name).chain(prog.types.iter().map(|t| &t.name)) {
        if nominal_ok(n) {
            env.define_nominal(n);
        }
    }
    let mut variant_count: HashMap<&str, usize> = HashMap::new();
    for e in &prog.enums {
        for v in &e.variants {
            *variant_count.entry(v.name.as_str()).or_default() += 1;
        }
    }
    for e in &prog.enums {
        if !nominal_ok(&e.name) || taken.contains(e.name.as_str()) {
            continue;
        }
        env.define_enum(&e.name, e.variants.iter().map(|v| (v.name.clone(), v.fields.len())).collect());
        let tps: Vec<String> = e.type_params.iter().map(|t| t.name.clone()).collect();
        for v in &e.variants {
            if variant_count.get(v.name.as_str()) == Some(&1) && !taken.contains(v.name.as_str()) {
                let fields = v
                    .fields
                    .iter()
                    .map(|t| crate::check::erase_generics(&crate::check::ty_of_annotation(t), &tps))
                    .collect();
                env.define_ctor(&v.name, &e.name, fields);
            }
        }
    }
    // Assinaturas anotadas das funções de topo (verificação conservadora de
    // primitivos nas chamadas diretas — ver `check::prim_conflict`).
    for f in &prog.functions {
        let ps = f.params.iter().map(|p| p.ty.as_ref().map(crate::check::ty_of_annotation)).collect();
        if f.type_params.is_empty() {
            env.define_fn(&f.name, ps, ret_of(f.ret.as_ref(), &[]).or_else(|| gives_nothing(&f.body)));
        } else {
            let generics = f.type_params.iter().map(|tp| (tp.name.clone(), !tp.bounds.is_empty())).collect();
            env.define_generic_fn(
                &f.name,
                crate::check::FnSig {
                    params: ps,
                    ret: f.ret.as_ref().map(crate::check::ty_of_annotation),
                    generics,
                    assoc: false,
                },
            );
        }
    }

    define_structs(prog, &mut env);
    env.share_globals();
    env
}

fn check_all(prog: &Program, observer: Option<crate::signatures::Observer>) -> Vec<TypeDiag> {
    let mut env = global_env(prog);
    observer.into_iter().for_each(|o| env.observe(o));
    let mut bodies = Bodies::new(prog, &env);
    if !bodies.learn() {
        bodies.round(true, true);
    }
    bodies.checked.into_iter().flatten().flat_map(|(_, out)| out).collect()
}

/// Descobre em `env` o tipo de cada `let xs = []`, que vem do que se faz com ele mais abaixo.
pub(crate) fn learn_lets(prog: &Program, env: &TypeEnv) {
    let mut bodies = Bodies::new(prog, env);
    bodies.learn();
    env.learned().keep_lambdas(bodies.loose, bodies.checked.into_iter().flatten().map(|(run, _)| run));
}

/// O corpo de uma função ou de um método.
struct Body<'a> {
    /// `f`, ou `Tipo.metodo`.
    name: String,
    f: &'a Function,
    /// Os parâmetros de tipo em escopo (da função e, nos métodos, do `impl Caixa<T>`): genéricos apagados, ficam
    /// `Dyn` dentro do corpo.
    tps: Vec<String>,
}

/// Os corpos do programa, cada um com a sua última verificação e os erros que deu.
struct Bodies<'a> {
    env: &'a TypeEnv,
    all: Vec<Body<'a>>,
    checked: Vec<Option<(Run, Vec<TypeDiag>)>>,
    /// Ver `Run::loose`.
    loose: bool,
}

impl<'a> Bodies<'a> {
    fn new(prog: &'a Program, env: &'a TypeEnv) -> Self {
        let names = |tps: &[ayize_parser::ast::TypeParam]| tps.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        let mut all: Vec<Body<'a>> =
            prog.functions.iter().map(|f| Body { name: f.name.clone(), f, tps: names(&f.type_params) }).collect();
        for t in &prog.types {
            all.extend(t.methods.iter().map(|f| Body { name: format!("{}.{}", t.name, f.name), f, tps: names(&f.type_params) }));
        }
        // v0.3: impl block methods
        for blk in &prog.impl_blocks {
            all.extend(blk.methods.iter().map(|f| {
                let mut tps = names(&blk.type_params);
                tps.extend(names(&f.type_params));
                Body { name: format!("{}.{}", blk.for_type, f.name), f, tps }
            }));
        }
        let checked = all.iter().map(|_| None).collect();
        Bodies { env, all, checked, loose: false }
    }

    /// Repete até não se saber mais nada. `false` se alguma coisa ficou por saber.
    fn learn(&mut self) -> bool {
        loop {
            let changed = self.round(self.loose, false);
            if !self.checked.iter().flatten().any(|(run, _)| run.missing) {
                return true;
            }
            if !changed && self.loose {
                return false;
            }
            self.loose |= !changed;
        }
    }

    /// Verifica os corpos que ainda podem dar outra coisa. `true` se se soube mais algum tipo.
    fn round(&mut self, loose: bool, last: bool) -> bool {
        let mut changed = false;
        for (b, checked) in self.all.iter().zip(&mut self.checked) {
            // O observador junta o que vê em cada volta: aí todas contam.
            let done = !self.env.observing() && checked.as_ref().is_some_and(|(run, _)| !self.env.learned().is_stale(run, loose, last));
            if done {
                continue;
            }
            self.env.learned().begin(loose, last);
            let mut out = Vec::new();
            // Cada função vê os seus parâmetros com o TIPO ANOTADO (não Dyn) — é isto que torna o shape-check de
            // tensores EXIGÍVEL: um `a @ b` com formas anotadas incompatíveis falha em compile time.
            check_block(&b.f.body, &fn_env(&b.name, self.env, &b.f.params, &b.tps), ret_of(b.f.ret.as_ref(), &b.tps).as_ref(), &mut out);
            let run = self.env.learned().finish();
            changed |= run.changed;
            *checked = Some((run, out));
        }
        changed
    }
}

/// Regista os campos, propriedades e métodos de cada struct e `type` do módulo.
fn define_structs(prog: &Program, env: &mut TypeEnv) {
    use crate::check::{erase_generics, ty_of_annotation, FnSig, StructInfo};
    use ayize_parser::ast::{Field, MethodKind, TypeParam};
    let ty = |t: Option<&ayize_parser::ast::Type>, tps: &[String]| {
        t.map_or(Ty::Dyn, |t| erase_generics(&ty_of_annotation(t), tps))
    };
    let names = |tps: &[TypeParam]| tps.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let fields = |fs: &[Field], tps: &[String]| {
        fs.iter().map(|f| (f.name.clone(), ty(f.ty.as_ref(), tps))).collect::<Vec<_>>()
    };
    let sig = |owner: &str, m: &Function, outer: &[String]| {
        let mut tps = names(&m.type_params);
        tps.extend_from_slice(outer);
        // Uma função sem receptor (`fn novo(lado: float) -> Rect`) só se chama pelo nome do tipo. O receptor pode
        // ter outro nome, com o tipo escrito.
        let own = |t: &ayize_parser::ast::Type| {
            matches!(t, ayize_parser::ast::Type::Named(n) | ayize_parser::ast::Type::Applied(n, _) if n == owner)
        };
        let me = m.params.first().is_some_and(|p| p.is_self() || p.ty.as_ref().is_none_or(own));
        let params = m.params.iter().skip(usize::from(me));
        FnSig {
            params: params.map(|p| p.ty.as_ref().map(|t| ty(Some(t), &tps))).collect(),
            ret: m.ret.as_ref().map(|t| ty(Some(t), &tps)).or_else(|| gives_nothing(&m.body)),
            assoc: !me,
            ..FnSig::default()
        }
    };
    let mut infos: HashMap<&str, StructInfo> = HashMap::new();
    let mut twice: HashSet<&str> = HashSet::new();
    for s in &prog.structs {
        let info = StructInfo { fields: fields(&s.fields, &names(&s.type_params)), ..StructInfo::default() };
        if infos.insert(&s.name, info).is_some() {
            twice.insert(&s.name);
        }
    }
    for t in &prog.types {
        let methods = t.methods.iter().map(|m| (m.name.clone(), sig(&t.name, m, &[]))).collect();
        let info = StructInfo { fields: fields(&t.fields, &[]), methods, ..StructInfo::default() };
        if infos.insert(&t.name, info).is_some() {
            twice.insert(&t.name);
        }
    }
    for blk in &prog.impl_blocks {
        let Some(info) = infos.get_mut(blk.for_type.as_str()) else { continue };
        let tps = names(&blk.type_params);
        for (i, m) in blk.methods.iter().enumerate() {
            match blk.kind(i) {
                MethodKind::Plain => {
                    info.methods.insert(m.name.clone(), sig(&blk.for_type, m, &tps));
                }
                MethodKind::Getter => {
                    info.props.insert(m.name.clone(), ty(m.ret.as_ref(), &tps));
                }
                MethodKind::Setter => {}
            }
        }
    }
    for (name, info) in infos {
        if !twice.contains(name) {
            env.define_struct(name, info);
        }
    }
}

/// Ambiente de uma função: o global, com os parâmetros por cima. Um parâmetro sem anotação já deu E0626, e fica
/// `Dyn`.
fn fn_env(name: &str, global: &TypeEnv, params: &[ayize_parser::ast::Param], tps: &[String]) -> TypeEnv {
    let mut env = global.clone();
    env.enter(name);
    for p in params {
        match &p.ty {
            Some(t) => env.bind_annotated(&p.name, crate::check::erase_generics(&crate::check::ty_of_annotation(t), tps)),
            None => env.bind_dyn(&p.name),
        }
    }
    // O receptor de um método é do tipo do `impl`.
    if let (Some((owner, _)), Some(p)) = (name.split_once('.'), params.first().filter(|p| p.is_self())) {
        let t = Ty::Named(owner.to_string());
        if env.is_nominal(&t) {
            env.bind_annotated(&p.name, t);
        }
    }
    env
}

/// `()`, para uma função sem `->` que não devolve nada. As outras têm a assinatura incompleta (E0626).
fn gives_nothing(b: &Block) -> Option<Ty> {
    fn value(b: &Block) -> bool {
        b.iter().any(|s| {
            let mut found = matches!(&s.node, Stmt::Return(Some(e)) if *e != Expr::Nil);
            ayize_parser::visit::stmt_parts(&s.node, &mut |p| {
                found |= matches!(p, ayize_parser::visit::Part::Block(b) if value(b));
            });
            found
        })
    }
    (!value(b)).then_some(Ty::Tuple(vec![]))
}

/// O tipo de retorno anotado (se houver), no tipo interno.
fn ret_of(t: Option<&ayize_parser::ast::Type>, tps: &[String]) -> Option<Ty> {
    t.map(|t| crate::check::erase_generics(&crate::check::ty_of_annotation(t), tps))
}

/// Corre a verificação `f` sobre `env`, regista os erros e devolve o tipo.
fn checked(
    env: &TypeEnv,
    sp: &Span,
    fn_ret: Option<&Ty>,
    out: &mut Vec<TypeDiag>,
    f: impl Fn(&mut Infer, &TypeEnv) -> Result<Ty, TypeError>,
) -> Option<Ty> {
    let mut inf = Infer::new();
    let r = f(&mut inf, env);
    let t = r.as_ref().ok().map(|t| inf.zonk(t));
    record(r, sp, out);
    for LambdaBody { body, env, open, ret } in std::mem::take(&mut inf.lambdas) {
        if !open.is_empty() && env.learned().is_last() {
            for p in open {
                let msg = format!("cannot infer the type of the parameter `{p}`: write it (`{p}: …`)");
                out.push(TypeDiag { code: "E0628", msg, span: span_of(sp) });
            }
        }
        let ret = match ret {
            Some(LambdaRet::Declared(t, tps)) => ret_of(Some(&t), &tps),
            Some(LambdaRet::Expected(t)) => Some(t),
            Some(LambdaRet::Enclosing) => fn_ret.cloned(),
            None => None,
        };
        check_block(&body, &env, ret.as_ref(), out);
    }
    t
}

/// `return e` numa função com retorno primitivo anotado: um `e` de primitivo
/// CONHECIDO diferente (ou `nil`) é um erro demonstrável — o runtime falharia (E0555).
fn check_return(e: Option<&Expr>, ret: Option<&Ty>, env: &TypeEnv, inf: &mut Infer) -> Result<Ty, TypeError> {
    let found = match e {
        Some(e) => {
            let t = inf.expr_for(ret, e, env)?;
            inf.zonk(&t)
        }
        None => Ty::Optional(Box::new(Ty::Dyn)), // `return` sem valor devolve nil
    };
    let Some(expected) = ret else { return Ok(found) };
    let wrong = |what: String| TypeError::Annotated {
        msg: format!(
            "return type mismatch: the function is declared to return {}, but this returns {what}",
            display_ty(expected)
        ),
    };
    match e {
        Some(e) => {
            let mark = inf.lambdas.len();
            match inf.fits(expected, e, env) {
                Err(TypeError::Mismatch { .. }) => return Err(wrong(display_ty(&found))),
                r => r?,
            }
            // Os lambdas já apareceram uma vez; ficam os que sabem o que se espera deles.
            if inf.lambdas.len() > mark {
                inf.lambdas.drain(..mark);
            }
        }
        None if crate::check::conflict(expected, &found, env) => return Err(wrong("nothing (nil)".into())),
        None => {}
    }
    Ok(found)
}

fn collect_names_fn(f: &Function, names: &mut HashSet<String>) {
    for p in &f.params {
        names.insert(p.name.to_string());
    }
    collect_names_block(&f.body, names);
}

fn collect_names_block(b: &Block, names: &mut HashSet<String>) {
    for s in b {
        match &s.node {
            Stmt::Let { name, value, .. } => {
                names.insert(name.to_string());
                collect_names_expr(value, names);
            }
            Stmt::LetPat { pattern, value, .. } => {
                names.extend(pattern.names().iter().map(|n| n.to_string()));
                collect_names_expr(value, names);
            }
            Stmt::Assign { name, value } => {
                names.insert(name.to_string());
                collect_names_expr(value, names);
            }
            Stmt::SetField { object, value, .. } => {
                collect_names_expr(object, names);
                collect_names_expr(value, names);
            }
            Stmt::SetIndex { base, index, value } => {
                collect_names_expr(base, names);
                collect_names_expr(index, names);
                collect_names_expr(value, names);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                if let ayize_parser::ast::Expr::Ident(n, _) = target {
                    names.insert(n.to_string());
                } else {
                    collect_names_expr(target, names);
                }
                collect_names_expr(value, names);
            }
            Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => {
                collect_names_expr(e, names)
            }
            Stmt::Send { chan, value } => {
                collect_names_expr(chan, names);
                collect_names_expr(value, names);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    match &c.op {
                        SelectOp::Recv { var, chan } => {
                            collect_names_expr(chan, names);
                            if let Some(v) = var {
                                names.insert(v.to_string());
                            }
                        }
                        SelectOp::Send { chan, value } => {
                            collect_names_expr(chan, names);
                            collect_names_expr(value, names);
                        }
                    }
                    collect_names_block(&c.body, names);
                }
                if let Some(b) = default {
                    collect_names_block(b, names);
                }
            }
            Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_names_expr(cond, names);
                collect_names_block(then_block, names);
                if let Some(eb) = else_block {
                    collect_names_block(eb, names);
                }
            }
            Stmt::IfLet {
                name,
                expr,
                then_block,
                else_block,
            } => {
                names.insert(name.to_string());
                collect_names_expr(expr, names);
                collect_names_block(then_block, names);
                if let Some(eb) = else_block {
                    collect_names_block(eb, names);
                }
            }
            Stmt::For { vars, iter, body } => {
                for v in vars {
                    names.insert(v.to_string());
                }
                collect_names_expr(iter, names);
                collect_names_block(body, names);
            }
            Stmt::While { cond, body } => {
                collect_names_expr(cond, names);
                collect_names_block(body, names);
            }
            Stmt::Loop { body } => collect_names_block(body, names),
            Stmt::Match { scrutinee, arms } => {
                collect_names_expr(scrutinee, names);
                for arm in arms {
                    names.extend(arm.pattern.names().iter().map(|n| n.to_string()));
                    arm.guard.iter().for_each(|g| collect_names_expr(g, names));
                    collect_names_block(&arm.body, names);
                }
            }
        }
    }
}

fn collect_names_expr(e: &Expr, names: &mut HashSet<String>) {
    match e {
        Expr::Ident(n, _) => {
            names.insert(n.to_string());
        }
        Expr::Train { model, config, .. } => {
            collect_names_expr(model, names);
            for (_, e) in config { collect_names_expr(e, names); }
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            collect_names_expr(model, names);
            collect_names_expr(input, names);
        }
        Expr::Unary { expr, .. } | Expr::Try { expr } | Expr::Recv(expr) | Expr::Go(expr) | Expr::Spawn(expr) => {
            collect_names_expr(expr, names)
        }
        Expr::MakeChan(cap) => {
            if let Some(c) = cap {
                collect_names_expr(c, names);
            }
        }
        Expr::If { cond, then_block, else_block } => {
            collect_names_expr(cond, names);
            collect_names_block(then_block, names);
            if let Some(eb) = else_block {
                collect_names_block(eb, names);
            }
        }
        Expr::Match { scrutinee, arms } => {
            collect_names_expr(scrutinee, names);
            for arm in arms {
                names.extend(arm.pattern.names().iter().map(|n| n.to_string()));
                arm.guard.iter().for_each(|g| collect_names_expr(g, names));
                collect_names_block(&arm.body, names);
            }
        }
        Expr::Binary { left, right, .. } => {
            collect_names_expr(left, names);
            collect_names_expr(right, names);
        }
        Expr::Range { start, end, .. } => {
            collect_names_expr(start, names);
            collect_names_expr(end, names);
        }
        Expr::Call { callee, args } => {
            collect_names_expr(callee, names);
            for a in args {
                collect_names_expr(a.expr(), names);
            }
        }
        Expr::Lambda { params, body, .. } => {
            for p in params.iter() {
                names.insert(p.to_string());
            }
            collect_names_block(body, names);
        }
        Expr::Index { base, index } => {
            collect_names_expr(base, names);
            collect_names_expr(index, names);
        }
        Expr::Slice { base, start, end, .. } => {
            collect_names_expr(base, names);
            for e in [start, end].into_iter().flatten() {
                collect_names_expr(e, names);
            }
        }
        Expr::MultiIndex { base, items } => {
            collect_names_expr(base, names);
            for e in items.iter().flat_map(|s| s.exprs()) {
                collect_names_expr(e, names);
            }
        }
        Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
            for it in items {
                collect_names_expr(it, names);
            }
        }
        Expr::ListComp { expr, pattern, iter, cond, .. } => {
            names.extend(pattern.names().iter().map(|n| n.to_string()));
            collect_names_expr(iter, names);
            if let Some(c) = cond {
                collect_names_expr(c, names);
            }
            collect_names_expr(expr, names);
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                collect_names_expr(k, names);
                collect_names_expr(v, names);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let ayize_parser::ast::InterpPart::Expr(e, _) = p {
                    collect_names_expr(e, names);
                }
            }
        }
        Expr::Field { base, .. } => collect_names_expr(base, names),
        Expr::StructLit { name, base, fields } => {
            names.insert(name.clone());
            base.iter().for_each(|b| collect_names_expr(b, names));
            for (_, v) in fields {
                collect_names_expr(v, names);
            }
        }
        Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil => {}
    }
}

/// Verifica um bloco, e devolve o que se sabe no fim dele.
pub(crate) fn check_block(b: &Block, env: &TypeEnv, ret: Option<&Ty>, out: &mut Vec<TypeDiag>) -> TypeEnv {
    // Escopo próprio do bloco: os `let` deste bloco ficam visíveis aos statements
    // SEGUINTES (o tipo flui entre linhas), sem vazar para o bloco exterior.
    let mut scope = env.clone();
    scope.enter_body(b);
    for s in b {
        // O span do STATEMENT corrente (precisão de statement, fase 3 dos spans):
        // todo o diagnóstico provado dentro deste `s` ancora aqui.
        let sp = &s.span;
        match &s.node {
            // `let nome [: tipo] = valor` — usa check_let (apanha `let t: int = nil`).
            Stmt::Let { name, ty, value, mutable, .. } => {
                scan_matches(value, &scope, sp, out);
                let used = scope.learned().seen(sp.start);
                let found = checked(&scope, sp, ret, out, |inf, env| match ty {
                    None => inf.expr_for(used.as_ref(), value, env),
                    ty => inf.check_let(ty.as_ref(), value, env),
                });
                match (ty, found.map(|t| scope.completed(name, t))) {
                    // Anotação explícita: o tipo anotado (como antes do AEP-0039).
                    (Some(a), _) => {
                        let t = crate::check::ty_of_annotation(a);
                        scope.bind_annotated(name, t.clone());
                        if *mutable && propagable(&t, &scope) {
                            scope.declare_mut(name, t);
                        }
                    }
                    // O tipo do valor, que a variável mantém.
                    (None, Some(t)) => {
                        let t = scope.recalled(sp.start, t);
                        let t = complete_or_report(name, t, Some(value), sp, &scope, out);
                        let open = t.missing().is_some();
                        scope.bind_value(name, t.clone());
                        if *mutable && t != Ty::Dyn {
                            scope.declare_mut(name, t);
                        }
                        if open {
                            scope.watch(name, sp.start);
                        }
                    }
                    (None, None) => scope.bind_dyn(name),
                }
            }
            // Um tuplo de tipo conhecido dá o tipo a cada nome; o resto é dinâmico (a
            // aridade é validada em runtime).
            Stmt::LetPat { pattern, ty, value } => {
                scan_matches(value, &scope, sp, out);
                let found = checked(&scope, sp, ret, out, |inf, env| inf.check_let(ty.as_ref(), value, env));
                let t = ty.as_ref().map(crate::check::ty_of_annotation).or(found).unwrap_or(Ty::Dyn);
                if let Some(msg) = patterns::never(pattern, &t, &scope, true) {
                    out.push(TypeDiag { code: "E0515", msg, span: span_of(sp) });
                }
                bind_pattern(pattern, &t, sp, &mut scope, out);
            }
            Stmt::Assign { name, value } => {
                scan_matches(value, &scope, sp, out);
                let want = scope.mut_type(name).cloned();
                let found = checked(&scope, sp, ret, out, |inf, env| inf.expr_for(want.as_ref(), value, env));
                if let Some(t) = &found {
                    scope.saw_use(&Expr::Ident(*name, sp.clone()), t.clone());
                }
                let assigned = found.clone();
                if let (Expr::Nil, Some(decl)) = (value, scope.mut_type(name).filter(|t| !matches!(t, Ty::Optional(_) | Ty::Dyn | Ty::Unknown(_)))) {
                    out.push(TypeDiag {
                        code: "E0510",
                        msg: format!(
                            "`{name}` is declared as {}, but is assigned nil; only an optional (`?{}`) holds nil (declare it `let mut {name}: ?{}`)",
                            display_ty(decl),
                            display_ty(decl),
                            display_ty(decl)
                        ),
                        span: span_of(sp),
                    });
                }
                else if let (Some(t), Some(decl)) = (found, scope.mut_type(name)) {
                    match Infer::new().fits(decl, value, &scope) {
                        Err(TypeError::Mismatch { .. }) => out.push(TypeDiag {
                            code: "E0510",
                            msg: format!(
                                "`{name}` is declared as {}, but is reassigned a value of type {}; a variable keeps one type (use a new `let`, or declare it `let mut {name}: dyn`)",
                                display_ty(decl),
                                display_ty(&t)
                            ),
                            span: span_of(sp),
                        }),
                        r => record(r.map(|()| Ty::Dyn), sp, out),
                    }
                }
                // Só agora: em `x = f(x)`, o `x` da direita ainda é o de antes.
                if let Some(t) = &assigned {
                    scope.reassigned(name, t);
                }
            }
            Stmt::SetField { object, field, value } => {
                let t = check_typed(object, sp, &scope, ret, out);
                let mut inf = Infer::new();
                let want = inf.field_ty(&t, field, &scope).ok().flatten();
                check_for(want.as_ref(), value, sp, &scope, ret, out);
                match inf.field_ty(&t, field, &scope) {
                    Ok(Some(decl)) => {
                        let r = inf.fits(&decl, value, &scope);
                        if let Err(e @ TypeError::Coded { code: "E0521" | "E0640", .. }) = r {
                            record(Err(e), sp, out);
                        } else if let Err(TypeError::Mismatch { expected, found }) = r {
                            out.push(TypeDiag {
                                code: "E0556",
                                msg: format!(
                                    "field `{}.{field}` expects {}, got {}",
                                    display_ty(&t),
                                    display_ty(&expected),
                                    display_ty(&found)
                                ),
                                span: span_of(sp),
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(e) => record(Err(e), sp, out),
                }
            }
            Stmt::SetIndex { base, index, value } => {
                let t = check_typed(base, sp, &scope, ret, out);
                check_one(index, sp, &scope, ret, out);
                let want = if let Ty::List(e) | Ty::Dict(_, e) = &t { Some(&**e) } else { None };
                let v = check_for(want, value, sp, &scope, ret, out);
                scope.saw_use(&Expr::Index { base: Box::new(base.clone()), index: Box::new(index.clone()) }, v);
                if let Ty::List(_) | Ty::Dict(..) = &t {
                    let r = Infer::new().store(&t, value, &scope);
                    // Os outros erros de `value` já saíram acima.
                    if let Err(e @ (TypeError::Annotated { .. } | TypeError::Coded { code: "E0521" | "E0640", .. })) = r {
                        if !out.last().is_some_and(|d| d.span == span_of(sp)) {
                            record(Err(e), sp, out);
                        }
                    }
                }
            }
            Stmt::CompoundAssign { target, op, value } => {
                let t = check_typed(target, sp, &scope, ret, out);
                if matches!(t, Ty::Num(_) | Ty::Decimal | Ty::Int | Ty::Float | Ty::Str) {
                    let sum = Expr::Binary { op: op.clone(), left: Box::new(target.clone()), right: Box::new(value.clone()) };
                    check_one(&sum, sp, &scope, ret, out);
                } else {
                    check_one(value, sp, &scope, ret, out);
                }
            }
            Stmt::Return(e) => {
                if let Some(e) = e {
                    scan_matches(e, &scope, sp, out);
                }
                let t = checked(&scope, sp, ret, out, |inf, env| check_return(e.as_ref(), ret, env, inf));
                if e.is_some() {
                    scope.gave(t.as_ref().unwrap_or(&crate::ty::OPEN));
                }
                if let (Some(t), Some(_)) = (t, e) {
                    scope.saw_return(&t);
                }
            }
            Stmt::Expr(e) => {
                check_one(e, sp, &scope, ret, out);
                if let Expr::Call { callee, args } = e {
                    if matches!(&**callee, Expr::Ident(n, _) if n.as_str() == "assert") {
                        args.iter().take(1).for_each(|a| scope.assume(a.expr(), true));
                    }
                }
            }
            Stmt::Defer(e) | Stmt::Spawn(e) => check_one(e, sp, &scope, ret, out),
            Stmt::Send { chan, value } => {
                let c = check_typed(chan, sp, &scope, ret, out);
                let v = check_for(if let Ty::Chan(t) = &c { Some(t) } else { None }, value, sp, &scope, ret, out);
                scope.saw_use(chan, Ty::Chan(Box::new(v)));
                check_send(&c, value, sp, &scope, out);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    let mut inner = scope.clone();
                    match &c.op {
                        SelectOp::Recv { chan, var } => {
                            let t = check_typed(chan, sp, &scope, ret, out);
                            if let Some(v) = var {
                                let t = match t {
                                    Ty::Chan(t) => *t,
                                    t @ Ty::Unknown(_) => t,
                                    _ => Ty::Dyn,
                                };
                                bind_items(&[v.as_str()], &Ty::Tuple(vec![t]), sp, &mut inner, out);
                            }
                        }
                        SelectOp::Send { chan, value } => {
                            let c = check_typed(chan, sp, &scope, ret, out);
                            let v = check_typed(value, sp, &scope, ret, out);
                            scope.saw_use(chan, Ty::Chan(Box::new(v)));
                            check_send(&c, value, sp, &scope, out);
                        }
                    }
                    check_block(&c.body, &inner, ret, out);
                }
                if let Some(b) = default {
                    check_block(b, &scope, ret, out);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                check_one(cond, sp, &scope, ret, out);
                let then_end = check_block(then_block, &scope.assuming(cond, true), ret, out);
                let other = scope.assuming(cond, false);
                let else_end = else_block.as_ref().map_or_else(|| other.clone(), |eb| check_block(eb, &other, ret, out));
                scope.widen_assigned(std::slice::from_ref(s));
                // Daqui para baixo sabe-se o que os dois lados sabem; o que sai da função (`if x == nil { return }`) não conta.
                let mut ends = Vec::new();
                if !exits(then_block) {
                    ends.push((then_end, Some(then_block)));
                }
                if !else_block.as_ref().is_some_and(exits) {
                    ends.push((else_end, else_block.as_ref()));
                }
                scope.narrow_common(&ends);
            }
            Stmt::IfLet {
                name,
                expr,
                then_block,
                else_block,
            } => {
                let mut inner = scope.clone();
                match check_typed(expr, sp, &scope, ret, out) {
                    Ty::Optional(t) => bind_items(&[name.as_str()], &Ty::Tuple(vec![*t]), sp, &mut inner, out),
                    t => inner.bind_value(name, t),
                }
                check_block(then_block, &inner, ret, out);
                if let Some(eb) = else_block {
                    check_block(eb, &scope, ret, out);
                }
            }
            Stmt::For { vars, iter, body } => {
                let t = check_typed(iter, sp, &scope, ret, out);
                if let Some(e) = crate::check::may_be_nil(iter, &t, &scope) {
                    record(Err(e), sp, out);
                }
                let names: Vec<&str> = vars.iter().map(|v| v.as_str()).collect();
                let item = match (&t, names.len()) {
                    (Ty::Dict(k, v), 1) if ayize_parser::pattern::takes_pairs(vars) => {
                        Ty::Tuple(vec![Ty::Tuple(vec![(**k).clone(), (**v).clone()])])
                    }
                    (_, 1) => Ty::Tuple(vec![crate::check::item_ty(&t, &scope)]),
                    (Ty::Dict(k, v), 2) => Ty::Tuple(vec![(**k).clone(), (**v).clone()]),
                    (Ty::List(x) | Ty::Set(x) | Ty::Obj("Iter", x), _) => (**x).clone(),
                    (Ty::Unknown(_), _) => t.clone(),
                    _ => Ty::Dyn,
                };
                scope.widen_assigned(body);
                let mut inner = scope.clone();
                bind_items(&names, &item, sp, &mut inner, out);
                check_block(body, &inner, ret, out);
            }
            Stmt::While { cond, body } => {
                scope.widen_assigned(body);
                check_one(cond, sp, &scope, ret, out);
                check_block(body, &scope.assuming(cond, true), ret, out);
            }
            Stmt::Loop { body } => {
                scope.widen_assigned(body);
                check_block(body, &scope, ret, out);
            }
            Stmt::Match { scrutinee, arms } => {
                let mut t = check_typed(scrutinee, sp, &scope, ret, out);
                check_match(scrutinee, arms, &scope, sp, out);
                for arm in arms {
                    let mut inner = scope.clone();
                    bind_pattern(&arm.pattern, &t, sp, &mut inner, out);
                    if let Some(g) = &arm.guard {
                        check_one(g, sp, &inner, ret, out);
                    }
                    check_block(&arm.body, &inner, ret, out);
                    t = patterns::after(arm, t);
                }
            }
        }
        // O `if` e a atribuição já trataram do que se sabe a seguir a eles.
        if !matches!(&s.node, Stmt::If { .. } | Stmt::Assign { .. } | Stmt::Expr(_)) {
            scope.widen_assigned(std::slice::from_ref(s));
        }
    }
    scope
}

/// `true` se a execução nunca passa do fim de `b`.
fn exits(b: &Block) -> bool {
    ayize_sema::always_returns(b)
        || b.iter().any(|s| match &s.node {
            Stmt::Break | Stmt::Continue | Stmt::Return(_) => true,
            Stmt::If { then_block, else_block: Some(eb), .. } => exits(then_block) && exits(eb),
            _ => false,
        })
}

/// O tipo de uma variável nova. O que nenhum uso disse é um erro (E0628), e fica `dyn` para não dar outros.
fn complete_or_report(name: &str, t: Ty, value: Option<&Expr>, sp: &Span, env: &TypeEnv, out: &mut Vec<TypeDiag>) -> Ty {
    let Some(why) = t.missing().filter(|_| env.learned().is_last()) else { return t };
    // O erro de uma closure é o dos parâmetros ou o do corpo, que já saiu.
    if let (Some(Expr::Lambda { .. }), Ty::Func(ps, _)) = (value, &t) {
        if ps.iter().any(|p| p.missing().is_some()) || out.iter().any(|d| d.span.as_ref().is_some_and(|s| s.start >= sp.start && s.end <= sp.end)) {
            return t.settled();
        }
    }
    let shown = display_ty(&t);
    let like = display_ty(&t.settled());
    let msg = match why {
        Why::Open if t.depth() >= crate::check::MAX_DEPTH => {
            format!("`{name}` would hold itself, and no type says that: use a struct, or write it with `dyn` inside")
        }
        Why::Open if t.is_open() => format!("cannot infer the type of `{name}`: write it (`let {name}: …`)"),
        Why::Open => format!("cannot infer the type of `{name}` ({shown}): nothing says what goes in the `_`; write it (`let {name}: …`)"),
        Why::Mixed if value.is_none() => {
            format!("`{name}` takes values of different types: keep them in a variable that says so (`let xs: list<dyn> = …`)")
        }
        Why::Mixed => format!("`{name}` mixes values of different types: use a struct or an enum, or write `let {name}: {like}`"),
        Why::Either => format!("the value of `{name}` can be of more than one type: write the one you expect (`let {name}: …`)"),
    };
    out.push(TypeDiag { code: "E0628", msg, span: span_of(sp) });
    t.settled()
}

/// `c <- v`: o valor tem o tipo dos elementos do canal. Um valor com um erro próprio já o deu.
fn check_send(chan: &Ty, value: &Expr, sp: &Span, env: &TypeEnv, out: &mut Vec<TypeDiag>) {
    let Ty::Chan(elem) = chan else { return };
    if let Err(TypeError::Mismatch { expected, found }) = Infer::new().fits(elem, value, env) {
        let msg = format!("the channel carries {}, but this sends {}", display_ty(&expected), display_ty(&found));
        out.push(TypeDiag { code: "E0510", msg, span: span_of(sp) });
    }
}

/// Liga os nomes de um padrão com os tipos que o valor lhes dá.
fn bind_pattern(p: &Pattern, t: &Ty, sp: &Span, scope: &mut TypeEnv, out: &mut Vec<TypeDiag>) {
    let bound = patterns::bindings(p, t, scope).unwrap_or_else(|msg| {
        out.push(TypeDiag { code: "E0625", msg, span: span_of(sp) });
        p.names().into_iter().map(|n| (n, Ty::Dyn)).collect()
    });
    let (names, ts): (Vec<&str>, Vec<Ty>) = bound.into_iter().map(|(n, t)| (n.as_str(), t)).unzip();
    bind_items(&names, &Ty::Tuple(ts), sp, scope, out);
}

/// Liga cada nome à posição correspondente do tuplo `t` (`Dyn` se não se conhece, ou se o
/// nome é reatribuído com outro tipo).
fn bind_items(names: &[&str], t: &Ty, sp: &Span, scope: &mut TypeEnv, out: &mut Vec<TypeDiag>) {
    let items: &[Ty] = match t {
        Ty::Tuple(ts) if ts.len() == names.len() => ts,
        // `for a, b in [[1, 2]]`.
        Ty::List(t) => &vec![(**t).clone(); names.len()],
        Ty::Unknown(_) => &vec![t.clone(); names.len()],
        _ => &[],
    };
    for (i, n) in names.iter().enumerate() {
        match items.get(i) {
            Some(t) => {
                let t = crate::check::reliable(t, scope);
                let t = complete_or_report(n, t, None, sp, scope, out);
                if t.missing().is_some() {
                    scope.learned().miss();
                }
                scope.bind_value(n, t);
            }
            None => scope.bind_dyn(n),
        }
    }
}

/// Recolhe as reatribuições de um bloco, incluindo as que estão dentro de closures e
/// de expressões `if`/`match` (uma closure pode reatribuir uma variável de fora).
pub(crate) fn collect_assigns<'a>(b: &'a [Spanned<Stmt>], acc: &mut Assigns<'a>) {
    for s in b {
        match &s.node {
            Stmt::Let { value, .. } | Stmt::LetPat { value, .. } => assigns_expr(value, acc),
            Stmt::Assign { name, value } => {
                acc.values.entry(name.to_string()).or_default().push(value);
                assigns_expr(value, acc);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                if let Expr::Ident(n, _) = target {
                    acc.compound.insert(n.to_string());
                }
                assigns_expr(target, acc);
                assigns_expr(value, acc);
            }
            Stmt::SetField { object, value, .. } => {
                assigns_expr(object, acc);
                assigns_expr(value, acc);
            }
            Stmt::SetIndex { base, index, value } => {
                assigns_expr(base, acc);
                assigns_expr(index, acc);
                assigns_expr(value, acc);
            }
            Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => assigns_expr(e, acc),
            Stmt::Send { chan, value } => {
                assigns_expr(chan, acc);
                assigns_expr(value, acc);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    match &c.op {
                        SelectOp::Recv { chan, .. } => assigns_expr(chan, acc),
                        SelectOp::Send { chan, value } => {
                            assigns_expr(chan, acc);
                            assigns_expr(value, acc);
                        }
                    }
                    collect_assigns(&c.body, acc);
                }
                if let Some(b) = default {
                    collect_assigns(b, acc);
                }
            }
            Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
            Stmt::If { cond, then_block, else_block } => {
                assigns_expr(cond, acc);
                collect_assigns(then_block, acc);
                if let Some(eb) = else_block {
                    collect_assigns(eb, acc);
                }
            }
            Stmt::IfLet { expr, then_block, else_block, .. } => {
                assigns_expr(expr, acc);
                collect_assigns(then_block, acc);
                if let Some(eb) = else_block {
                    collect_assigns(eb, acc);
                }
            }
            Stmt::For { iter, body, .. } => {
                assigns_expr(iter, acc);
                collect_assigns(body, acc);
            }
            Stmt::While { cond, body } => {
                assigns_expr(cond, acc);
                collect_assigns(body, acc);
            }
            Stmt::Loop { body } => collect_assigns(body, acc),
            Stmt::Match { scrutinee, arms } => {
                assigns_expr(scrutinee, acc);
                for arm in arms {
                    arm.guard.iter().for_each(|g| assigns_expr(g, acc));
                    collect_assigns(&arm.body, acc);
                }
            }
        }
    }
}

/// Chama `f` com cada expressão de `s`, também dentro de blocos e de closures.
pub(crate) fn visit_exprs(s: &Stmt, f: &mut dyn FnMut(&Expr)) {
    use ayize_parser::visit::{expr_parts, stmt_parts, Part};
    fn part(p: Part<'_>, f: &mut dyn FnMut(&Expr)) {
        match p {
            Part::Expr(e) => {
                f(e);
                expr_parts(e, &mut |p| part(p, f));
            }
            Part::Block(b) => b.iter().for_each(|s| visit_exprs(&s.node, f)),
        }
    }
    stmt_parts(s, &mut |p| part(p, f));
}

/// As variáveis de fora que as closures de `b` mudam.
pub(crate) fn changed_by_closures(b: &Block) -> HashSet<String> {
    let mut found = HashSet::new();
    for s in b {
        visit_exprs(&s.node, &mut |e| {
            let Expr::Lambda { params, body, .. } = e else { return };
            let mut acc = Assigns::default();
            collect_assigns(body, &mut acc);
            let own = |n: &String| {
                let declared = |s: &Spanned<Stmt>| matches!(&s.node, Stmt::Let { name, .. } if name.as_str() == n);
                params.iter().any(|p| p.as_str() == n) || body.iter().any(declared)
            };
            found.extend(acc.values.into_keys().chain(acc.compound).filter(|n| !own(n)));
        });
    }
    found
}

/// Desce às sub-expressões à procura de blocos (closures, `if`/`match` em expressão).
fn assigns_expr<'a>(e: &'a Expr, acc: &mut Assigns<'a>) {
    match e {
        Expr::Lambda { body, def, .. } => {
            acc.has_pure |= def.as_ref().is_some_and(|d| d.pure);
            collect_assigns(body, acc)
        }
        Expr::If { cond, then_block, else_block } => {
            assigns_expr(cond, acc);
            collect_assigns(then_block, acc);
            if let Some(eb) = else_block {
                collect_assigns(eb, acc);
            }
        }
        Expr::Match { scrutinee, arms } => {
            assigns_expr(scrutinee, acc);
            for arm in arms {
                arm.guard.iter().for_each(|g| assigns_expr(g, acc));
                collect_assigns(&arm.body, acc);
            }
        }
        Expr::Train { model, config, .. } => {
            assigns_expr(model, acc);
            for (_, e) in config {
                assigns_expr(e, acc);
            }
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            assigns_expr(model, acc);
            assigns_expr(input, acc);
        }
        Expr::Try { expr } => {
            acc.has_try = true;
            assigns_expr(expr, acc)
        }
        Expr::Unary { expr, .. } | Expr::Recv(expr) | Expr::Go(expr) | Expr::Spawn(expr) => assigns_expr(expr, acc),
        Expr::MakeChan(Some(c)) => assigns_expr(c, acc),
        Expr::Binary { left, right, .. } => {
            assigns_expr(left, acc);
            assigns_expr(right, acc);
        }
        Expr::Range { start, end, .. } => {
            assigns_expr(start, acc);
            assigns_expr(end, acc);
        }
        Expr::Call { callee, args } => {
            assigns_expr(callee, acc);
            for a in args {
                assigns_expr(a.expr(), acc);
            }
        }
        Expr::Index { base, index } => {
            assigns_expr(base, acc);
            assigns_expr(index, acc);
        }
        Expr::Slice { base, start, end, .. } => {
            assigns_expr(base, acc);
            for e in [start, end].into_iter().flatten() {
                assigns_expr(e, acc);
            }
        }
        Expr::MultiIndex { base, items } => {
            assigns_expr(base, acc);
            for e in items.iter().flat_map(|s| s.exprs()) {
                assigns_expr(e, acc);
            }
        }
        Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
            for it in items {
                assigns_expr(it, acc);
            }
        }
        Expr::ListComp { expr, iter, cond, .. } => {
            assigns_expr(iter, acc);
            if let Some(c) = cond {
                assigns_expr(c, acc);
            }
            assigns_expr(expr, acc);
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                assigns_expr(k, acc);
                assigns_expr(v, acc);
            }
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let ayize_parser::ast::InterpPart::Expr(e, _) = p {
                    assigns_expr(e, acc);
                }
            }
        }
        Expr::Field { base, .. } => assigns_expr(base, acc),
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| assigns_expr(b, acc));
            for (_, v) in fields {
                assigns_expr(v, acc);
            }
        }
        Expr::MakeChan(None) | Expr::Ident(..) | Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil => {}
    }
}

/// Um span vazio (`0..0`, AST sintética) degrada para `None`.
fn span_of(sp: &Span) -> Option<Span> {
    if sp.end > sp.start { Some(sp.clone()) } else { None }
}

fn check_one(e: &Expr, sp: &Span, env: &TypeEnv, ret: Option<&Ty>, out: &mut Vec<TypeDiag>) {
    check_typed(e, sp, env, ret, out);
}

/// [`check_one`] que devolve o tipo de `e` (`Dyn` se não se conhece ou houve erro).
fn check_typed(e: &Expr, sp: &Span, env: &TypeEnv, ret: Option<&Ty>, out: &mut Vec<TypeDiag>) -> Ty {
    check_for(None, e, sp, env, ret, out)
}

/// [`check_typed`] de um valor que vai para um sítio de tipo `want`.
fn check_for(want: Option<&Ty>, e: &Expr, sp: &Span, env: &TypeEnv, ret: Option<&Ty>, out: &mut Vec<TypeDiag>) -> Ty {
    scan_matches(e, env, sp, out);
    checked(env, sp, ret, out, |inf, env| inf.expr_for(want, e, env)).unwrap_or(Ty::Dyn)
}

/// Procura `match` em expressão dentro de `e` e verifica-os com o escopo do statement.
/// Não entra em blocos (closures, `if`/`match` em expressão): aí o escopo é outro, e
/// este passe não o segue — sem diagnóstico em vez de um diagnóstico errado.
fn scan_matches(e: &Expr, env: &TypeEnv, sp: &Span, out: &mut Vec<TypeDiag>) {
    match e {
        Expr::Match { scrutinee, arms } => {
            scan_matches(scrutinee, env, sp, out);
            check_match(scrutinee, arms, env, sp, out);
        }
        Expr::If { cond, .. } => scan_matches(cond, env, sp, out),
        Expr::Unary { expr, .. } | Expr::Try { expr } | Expr::Recv(expr) | Expr::Go(expr) | Expr::Spawn(expr) => {
            scan_matches(expr, env, sp, out)
        }
        Expr::Binary { left, right, .. } => {
            scan_matches(left, env, sp, out);
            scan_matches(right, env, sp, out);
        }
        Expr::Call { callee, args } => {
            if let Expr::Field { base, name } = callee.as_ref() {
                if let (Expr::Ident(n, at), "bytes", true) = (base.as_ref(), name.as_str(), args.is_empty()) {
                    // `str` é, para o runtime, o mesmo que `string`; aqui fica `Named`.
                    let is_str = match env.lookup(n) {
                        Some(Ty::Str) => true,
                        Some(Ty::Named(t)) => t == "str",
                        _ => false,
                    };
                    if is_str {
                        out.push(TypeDiag { code: STR_BYTES, msg: String::new(), span: span_of(at) });
                    }
                }
            }
            scan_matches(callee, env, sp, out);
            for a in args {
                scan_matches(a.expr(), env, sp, out);
            }
        }
        Expr::Index { base, index } => {
            scan_matches(base, env, sp, out);
            scan_matches(index, env, sp, out);
        }
        Expr::Slice { base, start, end, .. } => {
            scan_matches(base, env, sp, out);
            for e in [start, end].into_iter().flatten() {
                scan_matches(e, env, sp, out);
            }
        }
        Expr::MultiIndex { base, items } => {
            scan_matches(base, env, sp, out);
            for e in items.iter().flat_map(|s| s.exprs()) {
                scan_matches(e, env, sp, out);
            }
        }
        Expr::Field { base, .. } => scan_matches(base, env, sp, out),
        Expr::List(items) | Expr::Tuple(items) | Expr::SetLit(items) => {
            for it in items {
                scan_matches(it, env, sp, out);
            }
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                scan_matches(k, env, sp, out);
                scan_matches(v, env, sp, out);
            }
        }
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| scan_matches(b, env, sp, out));
            for (_, v) in fields {
                scan_matches(v, env, sp, out);
            }
        }
        _ => {}
    }
}

/// Exaustividade de um `match` sobre um tipo conhecido (AEP-0055 §3). Alvo `Dyn`: nada (o runtime dá
/// E0547 se nenhum braço casar).
/// - um braço que nunca casa com o tipo: erro E0515;
/// - casos por cobrir: erro E0627, com exemplos.
fn check_match(scrutinee: &Expr, arms: &[MatchArm], env: &TypeEnv, sp: &Span, out: &mut Vec<TypeDiag>) {
    let mut inf = Infer::new();
    let Ok(t) = inf.check_expr(scrutinee, env) else { return };
    let t = inf.zonk(&t);
    for arm in arms {
        if let Some(msg) = patterns::never(&arm.pattern, &t, env, false) {
            out.push(TypeDiag { code: "E0515", msg, span: span_of(sp) });
        }
    }
    let missing = patterns::missing(&t, arms, env);
    if missing.is_empty() {
        return;
    }
    let on = match env.enum_of(&t) {
        Some((e, _)) => format!("enum `{e}`"),
        None => display_ty(&t),
    };
    out.push(TypeDiag {
        code: "E0627",
        msg: format!(
            "non-exhaustive match on {on}: not covered: {} (add the missing arms, or `_ =>`)",
            missing.join(", ")
        ),
        span: span_of(sp),
    });
}

/// Converte um erro de tipo num diagnóstico ancorado ao span do statement corrente
/// — ignorando `Unknown` (no modo gradual não deve acontecer, e seria um falso
/// positivo de nome). Um span vazio (`0..0`, AST sintética) degrada para `None`.
fn record(r: Result<Ty, TypeError>, sp: &Span, out: &mut Vec<TypeDiag>) {
    if let Err(err) = r {
        if let Some((code, msg)) = diag_of(err) {
            out.push(TypeDiag { code, msg, span: span_of(sp) });
        }
    }
}

/// O código e a mensagem de um erro de tipo. `Unknown` (nome fora do env) não dá
/// diagnóstico: no modo gradual tudo está no env como `Dyn`, por isso seria ruído.
fn diag_of(err: TypeError) -> Option<(&'static str, String)> {
    Some(match err {
        TypeError::Mismatch { expected, found } => (
            "E0510",
            format!("type mismatch: expected {}, found {}", display_ty(&expected), display_ty(&found)),
        ),
        TypeError::ShapeMismatch { msg } => ("E0513", msg),
        TypeError::Infinite { msg } => ("E0514", msg),
        TypeError::Annotated { msg } => ("E0510", msg),
        TypeError::Coded { code, msg } => (code, msg),
        TypeError::NotCallable(t) => ("E0530", format!("value of type {} is not callable", display_ty(&t))),
        TypeError::Unknown(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn diags(src: &str) -> Vec<TypeDiag> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        check_program(&prog)
    }

    #[test]
    fn soma_int_string_e_erro() {
        let d = diags(r#"fn main() { return 1 + "x" }"#);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "E0510");
    }

    #[test]
    fn typediag_carrega_o_span_do_statement() {
        // Fase 3 dos spans: o diagnóstico ancora ao STATEMENT onde o mismatch foi
        // provado — linha e texto exactos, não uma posição inventada.
        let src = "fn main() {\n    let a = 1\n    let t: int = nil\n    return t + a\n}";
        let d = diags(src);
        let td = d.iter().find(|x| x.code == "E0510").expect("esperava E0510");
        let span = td.span.clone().expect("esperava span real no TypeDiag");
        let (line, _col) = ayize_lexer::line_col(src, span.start);
        assert_eq!(line, 3, "o caret deve apontar à linha do `let t: int = nil`");
        assert_eq!(&src[span], "let t: int = nil");
    }

    #[test]
    fn let_int_igual_nil_e_erro() {
        let d = diags("fn main() { let t: int = nil return t }");
        assert!(d.iter().any(|x| x.code == "E0510"), "esperava mismatch");
    }

    #[test]
    fn os_nomes_de_um_padrao_tambem_tem_o_seu_tipo() {
        let xs = "fn main() { let mut xs = [1] xs = [\"a\"] return xs }";
        assert_eq!(diags(xs).len(), 1, "{:?}", diags(xs));
        let bad = "fn main() { let (a, _b) = (1, 2) let s: string = a return s }";
        assert_eq!(diags(bad).len(), 1, "{:?}", diags(bad));
    }

    #[test]
    fn campos_genericos_e_propriedades_nao_dao_falsos_positivos() {
        let src = "struct C<T> { v: T } \
                   impl C<T> { fn get(self) -> T { return self.v } @property fn dobro(self) { return 2 } } \
                   fn main() { let c = C { v: 1 } let s: string = c.v let t: string = c.get() \
                   return [s, t, c.dobro] }";
        assert!(diags(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn variaveis_por_resolver_nao_passam_para_o_statement_seguinte() {
        // `[]` tem uma variável de tipo que só existe na inferência do seu statement.
        let src = "fn main() { let xs = [] let ys = [nil, xs] for y in ys { print(y) } return xs[0] + 1 }";
        assert_eq!(codes(src), ["E0628"], "{:?}", diags(src));
    }

    #[test]
    fn codigo_dinamico_legitimo_nao_da_falsos_positivos() {
        // fib: aritmética sobre parâmetros (Dyn) — sem ruído.
        let d = diags(
            "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } fn main() { return fib(10) }",
        );
        assert!(d.is_empty(), "falsos positivos: {}", d.len());
    }

    #[test]
    fn chamadas_e_campos_sao_permissivos() {
        let d = diags(
            "type P { x: int  fn get(self) { return self.x } } \
             fn main() { let p = P { x: 1 } return p.get() + 5 }",
        );
        assert!(d.is_empty(), "falsos positivos: {}", d.len());
    }

    // ── AEP-0039 F1: propagação local ─────────────────────────────────────────────

    fn codes(src: &str) -> Vec<&'static str> {
        diags(src).iter().map(|d| d.code).collect()
    }

    #[test]
    fn literal_propaga_para_o_uso() {
        // Sonda da auditoria do front-end: passava o check e falhava em runtime.
        assert_eq!(codes(r#"fn main() { let a = 1 return a + "x" }"#), ["E0510"]);
    }

    #[test]
    fn chamada_anotada_propaga_e_alimenta_prim_conflict() {
        let src = r#"fn add(a: int, b: int) -> int { return a + b }
            fn main() { let s = "x" let n = add(1, 2) return add(s, n) }"#;
        let d = diags(src);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].msg.contains("argument 1 of `add` expects int, found string"), "{}", d[0].msg);
    }

    #[test]
    fn construtores_de_struct_e_enum_propagam() {
        let src = "struct P { x: int } enum F { C(float), V } fn f(n: int) -> int { return n }
            fn main() { let p = P { x: 1 } let c = C(2.0) let v = V let a = f(p) let b = f(c) return f(v) }";
        assert_eq!(codes(src), ["E0510", "E0510", "E0510"]);
    }

    #[test]
    fn generico_instanciado_propaga() {
        let src = r#"fn id<T>(x: T) -> T { return x } fn main() { let a = id(3) return a + "x" }"#;
        assert_eq!(codes(src), ["E0510"]);
    }

    #[test]
    fn operador_sobre_conhecidos_propaga() {
        assert_eq!(codes(r#"fn main() { let a = 1 let b = a * 2 return b - "x" }"#), ["E0510"]);
    }

    #[test]
    fn operando_dinamico_nao_propaga() {
        // `t` pode ser um tensor: `1 + t` não tem tipo conhecido.
        assert!(codes(r#"fn f(t: dyn) { let a = 1 + t let b: string = a return b }"#).is_empty());
    }

    #[test]
    fn int_e_float_nao_se_misturam() {
        let src = "fn main() { let a = 1 let b: float = a let c = a * 2.5 let d = a < 2.5 let e: float = 1 return c }";
        assert_eq!(codes(src), ["E0510"; 4], "{:?}", diags(src));
        assert!(diags(src)[1].msg.contains("convert one side (`float(x)`)"), "{:?}", diags(src));
        let ok = "fn main() { let a = 1 let b: float = float(a) let c = float(a) * 2.5 let d = b < 2.5 return c }";
        assert!(codes(ok).is_empty(), "{:?}", diags(ok));
    }

    #[test]
    fn igualdade_entre_tipos_diferentes_nao_e_erro() {
        // `==` dá `false` em runtime, não falha: sem diagnóstico sobre tipos propagados.
        let src = r#"struct P { x: int } fn main() { let a = 1 let p = P { x: 1 } let r = a == "x" let s = p == nil return r && s }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn struct_serve_uma_anotacao_de_contrato() {
        let src = r#"contract Show { fn show(self) -> string }
            struct P { x: int }
            impl Show for P { fn show(self) -> string { return "p" } }
            fn main() { let p = P { x: 1 } let s: Show = p return s }"#;
        assert!(!codes(src).contains(&"E0510"), "{:?}", diags(src));
    }

    #[test]
    fn ligadores_sombreiam_com_dyn() {
        let src = r#"fn main() {
            let x = 1
            for x in ["a"] { print(x + "b") }
            if let x = nil { let y = x + "c" }
            match "m" { x => { let z = x + "d" } }
            return x
        }"#;
        assert!(!codes(src).contains(&"E0510"), "{:?}", diags(src));
    }

    #[test]
    fn let_mut_reatribuido_com_outro_tipo_e_erro() {
        let src = r#"fn main() { let mut x = 1 x = "s" return x }"#;
        let d = diags(src);
        assert_eq!(codes(src), ["E0510"], "{d:?}");
        assert!(d[0].msg.contains("a variable keeps one type"), "{}", d[0].msg);
    }

    #[test]
    fn reatribuicao_num_bloco_interior_ou_closure_mantem_o_tipo() {
        let src = r#"fn main() {
            let mut x = 1
            if true { x = "s" }
            let mut y = 1
            let f = fn() { y = "t" }
            f()
            return x + y
        }"#;
        assert_eq!(codes(src), ["E0510", "E0510"], "o `if` e a closure: {:?}", diags(src));
    }

    #[test]
    fn let_mut_com_o_mesmo_tipo_mantem_o_tipo() {
        let src = r#"fn main() { let mut n = 1 n = 2 return n + "x" }"#;
        assert_eq!(codes(src), ["E0510"]);
    }

    #[test]
    fn atribuicao_composta_mantem_o_tipo() {
        let src = r#"fn main() { let mut n = 1 n += 1 n = n * 2 return n }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn int_para_float_e_mudanca_de_tipo() {
        let src = "fn main() { let mut x = 0 x = 2.5 x += 1 return x }";
        assert_eq!(codes(src), ["E0510"], "{:?}", diags(src));
        let composta = "fn main() { let mut x = 0 x += 2.5 return x }";
        assert_eq!(codes(composta), ["E0510"], "{:?}", diags(composta));
    }

    #[test]
    fn let_mut_dyn_nao_avisa() {
        let src = r#"fn main() { let mut x: dyn = 1 x = "s" return x }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn nil_nao_propaga() {
        // `let x = nil` seguido de uma atribuição é o idioma "ainda sem valor".
        let src = "fn main() { let mut best = nil best = 3 return best + 1 }";
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    // ── AEP-0039 F2: exaustividade de `match` sobre enum ─────────────────────────

    const COR: &str = "enum Cor { Vermelho, Verde, Azul } ";

    #[test]
    fn match_nao_exaustivo_e_erro_com_as_variantes() {
        let src = format!("{COR}fn f(c: Cor) -> int {{ return match c {{ Vermelho => 1 Verde => 2 }} }}");
        let d = diags(&src);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].code, "E0627");
        assert!(d[0].msg.contains("not covered: Azul"), "{}", d[0].msg);
    }

    #[test]
    fn match_exaustivo_ou_com_curinga_nao_da_erro() {
        let todas = format!("{COR}fn f(c: Cor) -> int {{ return match c {{ Vermelho => 1 Verde => 2 Azul => 3 }} }}");
        let curinga = format!("{COR}fn f(c: Cor) -> int {{ return match c {{ Vermelho => 1 _ => 2 }} }}");
        let ligacao = format!("{COR}fn f(c: Cor) -> int {{ match c {{ Vermelho => print(1) outra => print(outra) }} return 0 }}");
        for src in [todas, curinga, ligacao] {
            assert!(codes(&src).is_empty(), "{:?}", diags(&src));
        }
    }

    #[test]
    fn variante_inexistente_e_erro_e0515() {
        let src = format!("{COR}fn main() {{ let c = Verde match c {{ Roxo => print(1) _ => print(2) }} }}");
        let d = diags(&src);
        assert_eq!(codes(&src), ["E0515"], "{d:?}");
        assert!(d[0].msg.contains("`Roxo` is not a variant of enum `Cor`"), "{}", d[0].msg);
        assert!(d[0].msg.contains("Vermelho, Verde, Azul"), "{}", d[0].msg);
    }

    #[test]
    fn aridade_errada_no_padrao_e_erro_e0515() {
        let src = "enum F { R(int, int), V } fn f(x: F) -> int { return match x { R(w) => w V => 0 } }";
        let d = diags(src);
        assert!(d.iter().any(|x| x.code == "E0515" && x.msg.contains("use `R(_, _)`")), "{d:?}");
    }

    #[test]
    fn payload_refutavel_cobre_so_em_parte() {
        let src = "enum F { L(int), V } fn f(x: F) -> int { return match x { L(0) => 0 V => 1 } }";
        let d = diags(src);
        assert_eq!(codes(src), ["E0627"], "{d:?}");
        assert!(d[0].msg.contains("not covered: L(_)"), "{}", d[0].msg);
    }

    #[test]
    fn alvo_dinamico_fica_para_o_runtime() {
        // `c` sem anotação já deu E0626: E0547 em runtime se nenhum braço casar.
        let src = format!("{COR}fn g(c) {{ match c {{ Vermelho => print(1) }} }}");
        assert!(codes(&src).is_empty(), "{:?}", diags(&src));
    }

    #[test]
    fn match_dentro_de_closure_nao_usa_o_escopo_de_fora() {
        // O `c` da closure é o parâmetro dela (`Dyn`), não o `c` de fora (`Cor`).
        let src = format!(
            "{COR}fn main() {{ let c = Verde let f = fn(c: dyn) {{ return match c {{ Vermelho => 1 }} }} print(f(c)) }}"
        );
        assert!(codes(&src).is_empty(), "{:?}", diags(&src));
    }

    // ── AEP-0039 F3: payloads, `Result` e `nil` ──────────────────────────────────

    #[test]
    fn construtor_com_aridade_errada_e_erro_e0579() {
        let src = "enum F { C(float), V } fn main() { let x = C(1.0, 2.0) return x }";
        let d = diags(src);
        assert_eq!(codes(src), ["E0579"], "{d:?}");
        assert!(d[0].msg.contains("expects 1 field(s), got 2"), "{}", d[0].msg);
    }

    #[test]
    fn campo_de_construtor_com_tipo_errado_e_erro() {
        let src = r#"enum F { C(float), V } fn main() { let x = C("s") let y = C(1) return x }"#;
        let d = diags(src);
        assert_eq!(codes(src), ["E0510", "E0510"], "{d:?}");
        assert!(d[0].msg.contains("declared float, but this is string"), "{}", d[0].msg);
        assert!(d[1].msg.contains("declared float, but this is int"), "{}", d[1].msg);
    }

    #[test]
    fn campo_generico_nao_avisa() {
        let src = r#"enum Opcao<T> { Algum(T), Nenhum } fn main() { let a = Algum("s") let b = Algum(1) return a }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn ok_com_tipo_errado_e_erro() {
        let src = r#"fn f() -> Result<int, string> { if 1 > 2 { return Err(3) } return Ok("x") }"#;
        assert_eq!(codes(src), ["E0510", "E0510"], "{:?}", diags(src));
    }

    #[test]
    fn retorno_que_nao_e_result_e_erro() {
        // O runtime verifica a forma exterior (E0555): `return 5` falha sempre.
        let src = "fn f() -> Result<int, string> { return 5 }";
        let d = diags(src);
        assert_eq!(codes(src), ["E0510"], "{d:?}");
        assert!(d[0].msg.contains("declared to return Result<int, string>, but this returns int"), "{}", d[0].msg);
    }

    #[test]
    fn result_correcto_passa() {
        let src = r#"fn f(n: int) -> Result<int, string> { if n < 0 { return Err("negativo") } return Ok(n * 2) }
            fn g() -> Result<float, string> { return Ok(1.0) }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn interrogacao_da_o_t() {
        let src = r#"fn f() -> Result<int, string> { return Ok(1) }
            fn g() -> Result<int, string> { let x = f()? let s = x + "a" let t = f()? + "b" return Ok(x) }"#;
        assert_eq!(codes(src), ["E0510", "E0510"], "{:?}", diags(src));
    }

    #[test]
    fn interrogacao_bem_usado_nao_avisa() {
        let src = r#"fn f() -> Result<int, string> { return Ok(1) }
            fn g() -> Result<int, string> { let x = f()? let y = f()? + 1 let r = f() let z = r == nil return Ok(x + y) }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn erro_real_sobre_result_continua_erro() {
        let src = r#"fn f() -> Result<int, string> { return Ok(1) }
            fn g() -> Result<int, string> { let x = f()? + (1 - "a") return Ok(x) }"#;
        assert_eq!(codes(src), ["E0510"], "{:?}", diags(src));
    }

    #[test]
    fn nil_numa_variavel_de_tipo_conhecido_e_erro() {
        let src = "fn main() { let mut a = 1 a = nil return a }";
        let d = diags(src);
        assert_eq!(codes(src), ["E0510"], "{d:?}");
        assert!(d[0].msg.contains("only an optional (`?int`) holds nil"), "{}", d[0].msg);
    }

    #[test]
    fn nil_numa_variavel_dinamica_nao_avisa() {
        let src = "fn main() { let mut best = nil best = 3 best = nil let mut d: dyn = 1 d = nil return best }";
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    // ── AEP-0043 F4: `dyn` nunca inferido ────────────────────────────────────────

    /// `body` no corpo da `main`, com uma `f` que pode dar `nil`.
    fn in_main(body: &str) -> Vec<TypeDiag> {
        diags(&format!("fn f(n: int) -> ?int {{ return if n > 0 {{ n }} else {{ nil }} }} fn g(c: chan<string>) {{ c <- \"a\" }} fn main() {{ {body} }}"))
    }

    /// Cada programa dá exactamente os erros `(código, parte da mensagem)`.
    fn expect(cases: &[(&str, &[(&str, &str)])]) {
        for (body, want) in cases {
            let d = in_main(body);
            let ok = d.len() == want.len() && d.iter().zip(*want).all(|(d, (code, msg))| d.code == *code && d.msg.contains(msg));
            assert!(ok, "{body}\n{d:#?}");
        }
    }

    #[test]
    fn o_uso_da_o_tipo() {
        expect(&[
            ("let xs = [] xs.push(1) print(xs[0] + 1)", &[]),
            ("let xs = [] xs.push(1) xs.push(\"a\")", &[("E0510", "the elements are int, but this is string")]),
            ("let xs = [] for i in 0..3 { xs.push([i]) } let s: string = xs[0][0]", &[("E0510", "expected string, found int")]),
            ("let m = {} m[\"a\"] = 1 m[\"b\"] = \"x\"", &[("E0510", "")]),
            ("let m = {} m[\"a\"] = [] m[\"a\"].push(1) let s: string = m[\"a\"][0]", &[("E0510", "expected string, found int")]),
            ("let c = chan(1) spawn g(c) let n: int = <- c", &[("E0510", "expected int, found string")]),
            ("let mut x = nil x = 3 x = \"a\"", &[("E0510", "declared as ?int")]),
            ("let h = fn(x) => x + 1 print(h(2)) h(\"a\")", &[("E0510", "expects int, found string")]),
            ("let s: string = 3 |> fn(x) => x + 1", &[("E0510", "expected string, found int")]),
            // O contentor de fora sabe-se numa volta, e o de dentro noutra.
            ("let a = [] let b = [] a.push(b) b.push(1) let s: string = a[0][0]", &[("E0510", "expected string, found int")]),
        ]);
    }

    #[test]
    fn o_que_ninguem_disse_e_e0624() {
        expect(&[
            ("let xs = [] print(len(xs))", &[("E0628", "`xs` (list<_>)")]),
            ("let c = chan(1) print(<- c)", &[("E0628", "`c` (chan<_>)")]),
            ("let x = nil print(x)", &[("E0628", "`x`")]),
            ("let h = fn(a) => a print(1)", &[("E0628", "parameter `a`")]),
            ("let h = fn(a: int) => fn(b) => a + b print(h(1))", &[("E0628", "parameter `b`")]),
            ("let xs = [1, \"a\"] print(xs)", &[("E0628", "write `let xs: list<dyn>`")]),
            ("let m = {\"a\": 1, \"b\": \"x\"} print(m)", &[("E0628", "write `let m: map<string, dyn>`")]),
            ("for x in [1, \"a\"] { print(x) }", &[("E0628", "`x` takes values of different types")]),
            // Um erro no corpo não dá outro por não se saber o que a closure devolve.
            ("let h = fn(a: int) => a + \"b\" print(h(1))", &[("E0510", "")]),
        ]);
    }

    #[test]
    fn um_contentor_de_si_proprio_nao_prende_o_check() {
        for body in ["let xs = [] xs.push(xs)", "let a = [] let b = [] a.push(b) b.push(a)", "let c = chan(1) c <- c", "let m = {} m[\"x\"] = m"] {
            let d = in_main(body);
            assert!(!d.is_empty() && d.iter().all(|d| d.code == "E0628" && d.msg.contains("would hold itself")), "{body}\n{d:#?}");
        }
    }

    #[test]
    fn o_dyn_escrito_passa() {
        expect(&[
            ("let xs: list<dyn> = [1, \"a\"] xs.push(2.5)", &[]),
            ("let d: dyn = 1 let y = d.a let z = d[\"b\"] print(y, z, d.map(fn(q) => q + 1))", &[]),
            ("let h: dyn = fn(a, b) => a + b print(h(1, 2))", &[]),
        ]);
    }

    #[test]
    fn um_opcional_verifica_se_antes_de_usar() {
        let nil: &[(&str, &str)] = &[("E0510", "`x` may be nil")];
        expect(&[
            ("let x = f(1) print(x + 1)", nil),
            ("print(f(1) + 1)", &[("E0510", "keep it in a `let`")]),
            ("let x = f(1) if x != nil { print(x + 1) }", &[]),
            ("let x = f(1) if x != nil { print(x) } else { print(x + 1) }", nil),
            ("let x = f(1) if x == nil { return } print(x + 1)", &[]),
            ("let x = f(1) if x == nil { print(0) } print(x + 1)", nil),
            ("let mut x = f(1) if x == nil { x = 2 } print(x + 1)", &[]),
            ("let x = f(1) print(x != nil && x > 0, x == nil || x > 0)", &[]),
            ("let x = f(1) if x != nil || true { print(x + 1) }", nil),
            ("let x = f(1) if !(x == nil) { print(x + 1) }", &[]),
            ("let x = f(1) assert(x != nil) print(x + 1)", &[]),
            ("let mut x = f(1) if x == nil { let x = 3 print(x) } print(x + 1)", nil),
        ]);
    }

    #[test]
    fn o_estreitamento_acaba_quando_a_variavel_muda() {
        let nil: &[(&str, &str)] = &[("E0510", "`x` may be nil")];
        expect(&[
            ("let mut x = f(3) while x != nil { print(x + 1) x = f(x - 1) }", &[]),
            ("let mut x = f(3) x = nil x = f(1)", &[]),
            ("let mut x = f(3) if x != nil { x = f(1) print(x + 1) }", nil),
            ("let mut x = f(3) if x == nil { return } for _i in 0..3 { print(x + 1) x = f(1) }", nil),
            ("let x = f(3) loop { if x == nil { break } print(x + 1) break } print(x + 1)", nil),
            // Uma closure corre mais tarde, e pode mudar o que é de fora.
            ("let mut x = f(3) if x == nil { return } let h = fn() => x + 1 x = f(0) print(h())", nil),
            ("let mut x = f(3) let z = fn() { x = nil } if x != nil { z() print(x + 1) }", &[("E0510", "a closure changes it")]),
            ("let x = f(3) if x == nil { return } let h = fn() => x + 1 print(h())", &[]),
            ("let z = fn() { let mut x = f(2) while x != nil { print(x + 1) x = f(x - 1) } } z()", &[]),
        ]);
    }

    #[test]
    fn tarefas_tem_tipo() {
        expect(&[
            ("let t = spawn f(1) let s: string = t.wait()?", &[("E0510", "found ?int")]),
            ("let t = spawn go f(1) let s: string = t.wait()", &[("E0510", "found ?int")]),
            ("let c = chan(1) c <- 1 select { case v = <- c: { print(v + \"a\") } }", &[("E0510", "int and string")]),
        ]);
    }

    #[test]
    fn so_se_repete_o_corpo_de_que_ainda_se_aprende() {
        // `ys` só se conhece na volta a seguir a `xs`, e `zs` nunca.
        let src = "fn sabida() -> int { return 1 }
fn aprende() { let xs = [] let ys = [] for x in xs { ys.push(x) } xs.push(1) print(ys) }
fn falta() { let zs = [] print(zs) }";
        let prog = Parser::new(ayize_lexer::tokenize(src).unwrap()).parse_program().unwrap();
        let env = global_env(&prog);
        let mut bodies = Bodies::new(&prog, &env);
        assert!(!bodies.learn());
        bodies.round(true, true);
        let runs: Vec<&Run> = bodies.checked.iter().flatten().map(|(run, _)| run).collect();
        assert_eq!((runs[0].since, runs[0].last), (0, false));
        assert!(runs[1].since > 0 && !runs[1].last);
        assert!(runs[2].last);
        let codes: Vec<_> = bodies.checked.iter().flatten().flat_map(|(_, out)| out).map(|d| d.code).collect();
        assert_eq!(codes, ["E0628"]);
    }
}
