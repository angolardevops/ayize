//! Verificação de tipos ao nível do PROGRAMA — gradual e sem falsos positivos.
//!
//! O interpretador é dinâmico e o sistema é gradual (`dyn`). Para apanhar erros de
//! tipo *demonstráveis* em compile time sem inundar de falsos positivos, mapeamos
//! **todos os identificadores para `Dyn`** (permissivo nos nomes) e deixamos a
//! unificação reportar só conflitos entre tipos **concretos** — ex.: `1 + "x"`,
//! `let t: int = nil`, `"a" - "b"`. Chamadas, campos e structs são `Dyn` (não se
//! inferem aqui), por isso código dinâmico legítimo passa sem ruído.
//!
//! **Propagação local (AEP-0039 F1).** Um `let x = e` sem anotação fica com o tipo de
//! `e` quando esse tipo é *conhecido*: um literal, uma chamada a uma função com retorno
//! anotado (genérica incluída, já instanciada), um construtor de struct/enum, ou um
//! operador sobre operandos conhecidos — e só se for um primitivo ou um struct/enum
//! declarado (tipos que o runtime verifica). O resto continua `Dyn`. Um nome que é
//! reatribuído em algum ponto do programa só mantém o tipo se TODAS as atribuições
//! tiverem esse mesmo tipo conhecido; caso contrário fica `Dyn` desde o `let`, e um
//! `let mut` reatribuído com outro tipo conhecido dá o aviso W0024 (nunca erro: a
//! regra gradual do AEP-0039). Os tipos propagados só alimentam diagnósticos de
//! operações que o runtime garantidamente recusa; `==` entre tipos diferentes (que
//! em runtime dá `false`) não dispara sobre eles.

use crate::check::{propagable, TypeEnv};
use crate::patterns;
use crate::infer::{Infer, LambdaBody, LambdaRet, TypeError};
use crate::ty::{display_ty, Ty};
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Expr, Function, MatchArm, Pattern, Program, SelectOp, Stmt};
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

/// Contexto partilhado pelos blocos de uma verificação: o ambiente global (sem locais,
/// para tipar as reatribuições) e as reatribuições do programa.
struct Ctx<'a> {
    global: TypeEnv,
    assigns: Assigns<'a>,
}

impl Assigns<'_> {
    /// `true` se alguma atribuição muda `name`.
    pub(crate) fn changes(&self, name: &str) -> bool {
        self.compound.contains(name) || self.values.contains_key(name)
    }
}

impl Ctx<'_> {
    /// `true` se um `let` de `name` com o tipo `t` o mantém: cada reatribuição de
    /// `name` (em qualquer ponto do programa) tem esse mesmo tipo conhecido.
    fn keeps_type(&self, name: &str, t: &Ty) -> bool {
        if self.assigns.compound.contains(name) {
            return false;
        }
        let Some(vals) = self.assigns.values.get(name) else { return true };
        vals.iter().all(|v| {
            if !self.global.is_known_expr(v) {
                return false;
            }
            let mut inf = Infer::new();
            match inf.check_expr(v, &self.global) {
                Ok(found) => inf.zonk(&found) == *t,
                Err(_) => false,
            }
        })
    }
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
    let (marks, diags): (Vec<_>, Vec<_>) = check_all(prog).into_iter().partition(|d| d.code == STR_BYTES);
    (diags, marks.into_iter().filter_map(|d| d.span).collect())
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
            env.define_fn(&f.name, ps, ret_of(f.ret.as_ref(), &[]));
            if let Some((ok, err)) = result_args(f.ret.as_ref(), &[]) {
                env.set_ret_result(&f.name, ok, err);
            }
        } else {
            let generics = f.type_params.iter().map(|tp| (tp.name.clone(), !tp.bounds.is_empty())).collect();
            env.define_generic_fn(
                &f.name,
                crate::check::FnSig {
                    params: ps,
                    ret: f.ret.as_ref().map(crate::check::ty_of_annotation),
                    generics,
                    ret_result: None,
                },
            );
        }
    }

    define_structs(prog, &mut env);
    env.share_globals();
    env
}

fn check_all(prog: &Program) -> Vec<TypeDiag> {
    let env = global_env(prog);
    // Percorre os corpos. Cada função vê os seus parâmetros com o TIPO ANOTADO
    //    (não Dyn) — é isto que torna o shape-check de tensores EXIGÍVEL: um
    //    `a @ b` com formas anotadas incompatíveis falha em compile time.
    let mut out = Vec::new();
    let mut assigns = Assigns::default();
    for f in &prog.functions {
        collect_assigns(&f.body, &mut assigns);
    }
    for t in &prog.types {
        for m in &t.methods {
            collect_assigns(&m.body, &mut assigns);
        }
    }
    for blk in &prog.impl_blocks {
        for m in &blk.methods {
            collect_assigns(&m.body, &mut assigns);
        }
    }
    let ctx = Ctx { global: env.clone(), assigns };
    // Os parâmetros de tipo em escopo (da função e, nos métodos, do `impl Caixa<T>`)
    // ficam `Dyn` dentro do corpo: genéricos apagados.
    let names = |tps: &[ayize_parser::ast::TypeParam]| tps.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    for f in &prog.functions {
        let tps = names(&f.type_params);
        check_block(&f.body, &fn_env(&env, &f.params, &tps), body_ret(f.ret.as_ref(), &tps, &env).as_ref(), &ctx, &mut out);
    }
    for t in &prog.types {
        for m in &t.methods {
            let tps = names(&m.type_params);
            check_block(&m.body, &fn_env(&env, &m.params, &tps), body_ret(m.ret.as_ref(), &tps, &env).as_ref(), &ctx, &mut out);
        }
    }
    // v0.3: impl block methods
    for blk in &prog.impl_blocks {
        for m in &blk.methods {
            let mut tps = names(&blk.type_params);
            tps.extend(names(&m.type_params));
            check_block(&m.body, &fn_env(&env, &m.params, &tps), body_ret(m.ret.as_ref(), &tps, &env).as_ref(), &ctx, &mut out);
        }
    }
    out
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
    let sig = |m: &Function, outer: &[String]| {
        let mut tps = names(&m.type_params);
        tps.extend_from_slice(outer);
        // O primeiro é quem recebe a chamada, chame-se `self` ou não.
        let params = m.params.iter().skip(1);
        FnSig {
            params: params.map(|p| p.ty.as_ref().map(|t| ty(Some(t), &tps))).collect(),
            ret: m.ret.as_ref().map(|t| ty(Some(t), &tps)),
            ret_result: result_args(m.ret.as_ref(), &tps),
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
        let methods = t.methods.iter().map(|m| (m.name.clone(), sig(m, &[]))).collect();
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
                    info.methods.insert(m.name.clone(), sig(m, &tps));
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

/// Ambiente de uma função: o global (tudo `Dyn`) + os parâmetros com o seu tipo
/// anotado por cima. Params sem anotação ficam `Dyn` (gradual).
fn fn_env(global: &TypeEnv, params: &[ayize_parser::ast::Param], tps: &[String]) -> TypeEnv {
    let mut env = global.clone();
    for p in params {
        match &p.ty {
            Some(t) => env.bind_annotated(&p.name, crate::check::erase_generics(&crate::check::ty_of_annotation(t), tps)),
            None => env.bind_dyn(&p.name),
        }
    }
    env
}

/// O tipo de retorno anotado (se houver), no tipo interno.
fn ret_of(t: Option<&ayize_parser::ast::Type>, tps: &[String]) -> Option<Ty> {
    t.map(|t| crate::check::erase_generics(&crate::check::ty_of_annotation(t), tps))
}

/// Os `T` e `E` de uma anotação `Result<T, E>` (com os parâmetros de tipo apagados).
pub(crate) fn result_args(t: Option<&ayize_parser::ast::Type>, tps: &[String]) -> Option<(Ty, Ty)> {
    match t {
        Some(ayize_parser::ast::Type::Applied(n, args)) if n == "Result" && args.len() == 2 => {
            let ty = |a| crate::check::erase_generics(&crate::check::ty_of_annotation(a), tps);
            Some((ty(&args[0]), ty(&args[1])))
        }
        _ => None,
    }
}

/// O retorno que o corpo de uma função vê: o anotado, e `Result<T, E>` com os seus
/// argumentos quando é o `Result` embutido (F3: `return Ok(..)`/`Err(..)` verificados).
fn body_ret(t: Option<&ayize_parser::ast::Type>, tps: &[String], env: &TypeEnv) -> Option<Ty> {
    let r = ret_of(t, tps)?;
    if env.is_result(&r) {
        let (ok, err) = result_args(t, tps).unwrap_or((Ty::Dyn, Ty::Dyn));
        return Some(Ty::Result(Box::new(ok), Box::new(err)));
    }
    Some(r)
}

/// A nota dos avisos W0026 que vêm de um `?` sobre um `Result<T, E>` anotado.
const SOFT_NOTE: &str = "the type comes from a `Result<T, E>` annotation, which the runtime does not check; this becomes an error in a later edition";

/// Corre a verificação `f` sobre `env`, regista os erros e os avisos e devolve o tipo.
/// Se não houve erro e `e` usa informação que só o modo "soft" tem (o `T` de um
/// `Result<T, E>` anotado), corre de novo nesse modo: um erro aí sai como aviso W0026.
fn checked(
    e: Option<&Expr>,
    env: &TypeEnv,
    sp: &Span,
    ctx: &Ctx,
    out: &mut Vec<TypeDiag>,
    f: impl Fn(&mut Infer, &TypeEnv) -> Result<Ty, TypeError>,
) -> Option<Ty> {
    let mut inf = Infer::new();
    let r = f(&mut inf, env);
    let t = r.as_ref().ok().map(|t| inf.zonk(t));
    for (code, msg) in &inf.warns {
        out.push(TypeDiag { code, msg: msg.clone(), span: span_of(sp) });
    }
    let failed = r.is_err();
    record(r, sp, out);
    for LambdaBody { body, env, ret } in std::mem::take(&mut inf.lambdas) {
        let ret = match ret {
            Some(LambdaRet::Declared(t, tps)) => body_ret(Some(&t), &tps, &env),
            Some(LambdaRet::Expected(t)) => Some(t),
            None => None,
        };
        check_block(&body, &env, ret.as_ref(), ctx, out);
    }
    if !failed && e.is_some_and(|e| env.has_soft(e)) {
        let mut inf2 = Infer::new();
        let r2 = env.in_soft(|soft| f(&mut inf2, soft));
        for (code, msg) in inf2.warns.iter().filter(|w| !inf.warns.contains(w)) {
            out.push(TypeDiag { code, msg: msg.clone(), span: span_of(sp) });
        }
        if let Err(err) = r2 {
            if let Some((_, msg)) = diag_of(err) {
                out.push(TypeDiag { code: "W0026", msg: format!("{msg} ({SOFT_NOTE})"), span: span_of(sp) });
            }
        }
    }
    t
}

/// `return e` numa função com retorno primitivo anotado: um `e` de primitivo
/// CONHECIDO diferente (ou `nil`) é um erro demonstrável — o runtime falharia (E0555).
fn check_return(e: Option<&Expr>, ret: Option<&Ty>, env: &TypeEnv, inf: &mut Infer) -> Result<Ty, TypeError> {
    let found = match e {
        Some(e) => {
            let t = inf.check_expr(e, env)?;
            inf.zonk(&t)
        }
        None => Ty::Optional(Box::new(Ty::Dyn)), // `return` sem valor devolve nil
    };
    // `-> Result<T, E>` (F3): um valor de tipo conhecido que não é um `Result` falha
    // sempre em runtime (E0555), por isso é erro; o interior de `Ok(..)`/`Err(..)` não é
    // verificado pelo runtime, por isso um conflito com `T`/`E` é o aviso W0026.
    if let Some(Ty::Result(ok, err)) = ret {
        if propagable(&found, env) && !matches!(found, Ty::Result(..)) && e.is_some_and(|e| env.is_known_expr(e)) {
            return Err(TypeError::Annotated {
                msg: format!(
                    "return type mismatch: the function is declared to return {}, but this returns {}",
                    display_ty(&Ty::Result(ok.clone(), err.clone())),
                    display_ty(&found)
                ),
            });
        }
        if let Some(Expr::Call { callee, args }) = e {
            if let (Expr::Ident(c, _), [ayize_parser::ast::CallArg::Positional(v)]) = (callee.as_ref(), args.as_slice()) {
                let decl = match c.as_str() {
                    "Ok" => Some(ok.as_ref()),
                    "Err" => Some(err.as_ref()),
                    _ => None,
                };
                if let Some(decl) = decl.filter(|t| c.as_str() == "Ok" && env.fn_sig(c).is_none() && crate::check::has_decimal(t)) {
                    inf.fits(decl, v, env)?;
                } else if let Some(decl) = decl.filter(|_| env.fn_sig(c).is_none() && env.is_known_expr(v)) {
                    if let Ok(t) = inf.check_expr(v, env) {
                        let t = inf.zonk(&t);
                        if propagable(&t, env)
                            && crate::check::conflict(decl, &t, env)
                        {
                            inf.warns.push((
                                "W0026",
                                format!(
                                    "the function is declared to return {}, but this `{c}` holds {} (the runtime does not check what is inside a Result; this becomes an error in a later edition)",
                                    display_ty(&Ty::Result(ok.clone(), err.clone())),
                                    display_ty(&t)
                                ),
                            ));
                        }
                    }
                }
            }
        }
        return Ok(found);
    }
    if let (Some(expected), Some(e)) = (ret, e) {
        if let Err(err @ TypeError::Coded { .. }) = inf.fits(expected, e, env) {
            return Err(err);
        }
    }
    match ret {
        Some(expected)
            if !e.is_some_and(ayize_parser::num::untyped) && crate::check::conflict(expected, &found, env)
                || e.is_some_and(|e| matches!(inf.fits(expected, e, env), Err(TypeError::Mismatch { .. }))) =>
        {
            Err(TypeError::Annotated {
            msg: format!(
                "return type mismatch: the function is declared to return {}, but this returns {}",
                display_ty(expected),
                if e.is_none() { "nothing (nil)".to_string() } else { display_ty(&found) }
            ),
            })
        }
        _ => Ok(found),
    }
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

fn check_block(b: &Block, env: &TypeEnv, ret: Option<&Ty>, ctx: &Ctx, out: &mut Vec<TypeDiag>) {
    check_block_with(b, env, &[], ret, ctx, out)
}

/// `check_block` com ligadores do bloco (`for x`, `if let x`, padrões de `match`, `select`):
/// ficam `Dyn` no escopo do bloco, sombreando o que houver por fora.
fn check_block_with(b: &Block, env: &TypeEnv, binders: &[&str], ret: Option<&Ty>, ctx: &Ctx, out: &mut Vec<TypeDiag>) {
    // Escopo próprio do bloco: os `let` deste bloco ficam visíveis aos statements
    // SEGUINTES (o tipo flui entre linhas), sem vazar para o bloco exterior.
    let mut scope = env.clone();
    for n in binders {
        scope.bind_dyn(n);
    }
    for s in b {
        // O span do STATEMENT corrente (precisão de statement, fase 3 dos spans):
        // todo o diagnóstico provado dentro deste `s` ancora aqui.
        let sp = &s.span;
        match &s.node {
            // `let nome [: tipo] = valor` — usa check_let (apanha `let t: int = nil`).
            Stmt::Let { name, ty, value, mutable, .. } => {
                scan_matches(value, &scope, sp, out);
                let found = checked(Some(value), &scope, sp, ctx, out, |inf, env| inf.check_let(ty.as_ref(), value, env));
                // Avaliado ANTES de ligar `name`: em `let v = v + 1` o `v` é o de fora.
                let known = scope.is_known_expr(value);
                // `let x = f()?` com `-> Result<T, E>`: `x` fica com `T`, mas só em modo
                // "soft" (o runtime não verifica o `T`): os diagnósticos sobre ele são avisos.
                let soft_t = if ty.is_none() && !known && scope.has_soft(value) {
                    scope.in_soft(|soft| {
                        let mut inf = Infer::new();
                        inf.check_expr(value, soft)
                            .ok()
                            .map(|t| inf.zonk(&t))
                            .filter(|t| soft.is_known_expr(value) && propagable(t, soft) && ctx.keeps_type(name, t))
                    })
                } else {
                    None
                };
                match (ty, found) {
                    // Anotação explícita: o tipo anotado (como antes do AEP-0039).
                    (Some(a), _) => {
                        let t = crate::check::ty_of_annotation(a);
                        scope.bind_annotated(name, t.clone());
                        if *mutable && propagable(&t, &scope) {
                            scope.declare_mut(name, t);
                        }
                    }
                    // Propagação local: o tipo do valor, se conhecido e estável.
                    (None, Some(t)) if known && propagable(&t, &scope) => {
                        if ctx.keeps_type(name, &t) {
                            scope.bind_propagated(name, t.clone());
                        } else {
                            scope.bind_dyn(name);
                        }
                        if *mutable {
                            scope.declare_mut(name, t);
                        }
                    }
                    (None, _) => match soft_t {
                        Some(t) => scope.bind_soft(name, t),
                        None => scope.bind_dyn(name),
                    },
                }
            }
            // Um tuplo de tipo conhecido dá o tipo a cada nome; o resto é dinâmico (a
            // aridade é validada em runtime).
            Stmt::LetPat { pattern, ty, value } => {
                scan_matches(value, &scope, sp, out);
                let found = checked(Some(value), &scope, sp, ctx, out, |inf, env| inf.check_let(ty.as_ref(), value, env));
                let t = ty.as_ref().map(crate::check::ty_of_annotation).or(found).unwrap_or(Ty::Dyn);
                if let Some(msg) = patterns::never(pattern, &t, &scope, true) {
                    out.push(TypeDiag { code: "E0515", msg, span: span_of(sp) });
                }
                bind_pattern(pattern, &t, sp, &mut scope, ctx, out);
            }
            Stmt::Assign { name, value } => {
                scan_matches(value, &scope, sp, out);
                let found = checked(Some(value), &scope, sp, ctx, out, |inf, env| inf.check_expr(value, env));
                // `nil` numa variável de tipo conhecido não-opcional (GAP R11): corre, mas
                // só um `?T` deve guardar `nil` — aviso W0027 (AEP-0039 F3).
                if let (Expr::Nil, Some(decl)) = (value, scope.mut_type(name)) {
                    out.push(TypeDiag {
                        code: "W0027",
                        msg: format!(
                            "`{name}` is declared as {}, but is assigned nil; only an optional (`?{}`) holds nil (declare it `let mut {name}: ?{}`; this becomes an error in a later edition)",
                            display_ty(decl),
                            display_ty(decl),
                            display_ty(decl)
                        ),
                        span: span_of(sp),
                    });
                }
                if let (Some(t), Some(decl)) = (found, scope.mut_type(name)) {
                    let fits = Infer::new().fits(decl, value, &scope);
                    if let Err(e @ TypeError::Coded { code: "E0521" | "E0640", .. }) = fits {
                        record(Err(e), sp, out);
                    } else if fits.is_err()
                        && scope.is_known_expr(value)
                        && propagable(&t, &scope)
                        && retyped(decl, &t, &scope)
                    {
                        out.push(TypeDiag {
                            code: "W0024",
                            msg: format!(
                                "`{name}` is declared as {}, but is reassigned a value of type {}; a variable keeps one type (use a new `let`, or declare it `let mut {name}: dyn`)",
                                display_ty(decl),
                                display_ty(&t)
                            ),
                            span: span_of(sp),
                        });
                    }
                }
            }
            Stmt::SetField { object, field, value } => {
                let t = check_typed(object, sp, &scope, ctx, out);
                check_one(value, sp, &scope, ctx, out);
                let mut inf = Infer::new();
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
                let t = check_typed(base, sp, &scope, ctx, out);
                check_one(index, sp, &scope, ctx, out);
                check_one(value, sp, &scope, ctx, out);
                if let Ty::List(elem) | Ty::Dict(_, elem) = &t {
                    let r = Infer::new().store(base, elem, value, &scope, "index assignment");
                    // Os outros erros de `value` já saíram acima.
                    if let Err(e @ (TypeError::Annotated { .. } | TypeError::Coded { code: "E0521" | "E0640", .. })) = r {
                        if !out.last().is_some_and(|d| d.span == span_of(sp)) {
                            record(Err(e), sp, out);
                        }
                    }
                }
            }
            Stmt::CompoundAssign { target, op, value } => {
                let t = check_typed(target, sp, &scope, ctx, out);
                if matches!(t, Ty::Num(_) | Ty::Decimal) {
                    let sum = Expr::Binary { op: op.clone(), left: Box::new(target.clone()), right: Box::new(value.clone()) };
                    check_one(&sum, sp, &scope, ctx, out);
                } else {
                    check_one(value, sp, &scope, ctx, out);
                }
            }
            Stmt::Return(e) => {
                if let Some(e) = e {
                    scan_matches(e, &scope, sp, out);
                }
                checked(e.as_ref(), &scope, sp, ctx, out, |inf, env| check_return(e.as_ref(), ret, env, inf));
            }
            Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => check_one(e, sp, &scope, ctx, out),
            Stmt::Send { chan, value } => {
                check_one(chan, sp, &scope, ctx, out);
                check_one(value, sp, &scope, ctx, out);
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    let mut binders = Vec::new();
                    match &c.op {
                        SelectOp::Recv { chan, var } => {
                            check_one(chan, sp, &scope, ctx, out);
                            binders.extend(var.as_deref());
                        }
                        SelectOp::Send { chan, value } => {
                            check_one(chan, sp, &scope, ctx, out);
                            check_one(value, sp, &scope, ctx, out);
                        }
                    }
                    check_block_with(&c.body, &scope, &binders, ret, ctx, out);
                }
                if let Some(b) = default {
                    check_block(b, &scope, ret, ctx, out);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                check_one(cond, sp, &scope, ctx, out);
                check_block(then_block, &scope, ret, ctx, out);
                if let Some(eb) = else_block {
                    check_block(eb, &scope, ret, ctx, out);
                }
            }
            Stmt::IfLet {
                name,
                expr,
                then_block,
                else_block,
            } => {
                let mut inner = scope.clone();
                match check_typed(expr, sp, &scope, ctx, out) {
                    Ty::Optional(t) => bind_items(&[name.as_str()], &Ty::Tuple(vec![*t]), &mut inner, ctx),
                    _ => inner.bind_dyn(name),
                }
                check_block(then_block, &inner, ret, ctx, out);
                if let Some(eb) = else_block {
                    check_block(eb, &scope, ret, ctx, out);
                }
            }
            Stmt::For { vars, iter, body } => {
                let t = check_typed(iter, sp, &scope, ctx, out);
                let names: Vec<&str> = vars.iter().map(|v| v.as_str()).collect();
                let item = match (&t, names.len()) {
                    (Ty::Dict(k, v), 1) if ayize_parser::pattern::takes_pairs(vars) => {
                        Ty::Tuple(vec![Ty::Tuple(vec![(**k).clone(), (**v).clone()])])
                    }
                    (_, 1) => Ty::Tuple(vec![crate::check::item_ty(&t, &scope)]),
                    (Ty::Dict(k, v), 2) => Ty::Tuple(vec![(**k).clone(), (**v).clone()]),
                    (Ty::List(x), _) => (**x).clone(),
                    _ => Ty::Dyn,
                };
                let mut inner = scope.clone();
                bind_items(&names, &item, &mut inner, ctx);
                check_block(body, &inner, ret, ctx, out);
            }
            Stmt::While { cond, body } => {
                check_one(cond, sp, &scope, ctx, out);
                check_block(body, &scope, ret, ctx, out);
            }
            Stmt::Loop { body } => check_block(body, &scope, ret, ctx, out),
            Stmt::Match { scrutinee, arms } => {
                let mut t = check_typed(scrutinee, sp, &scope, ctx, out);
                check_match(scrutinee, arms, &scope, sp, out);
                for arm in arms {
                    let mut inner = scope.clone();
                    // Depois de um braço `nil`, um nome já não pode ser `nil`.
                    let seen = if matches!(t, Ty::Optional(_)) { &Ty::Dyn } else { &t };
                    bind_pattern(&arm.pattern, seen, sp, &mut inner, ctx, out);
                    if let Some(g) = &arm.guard {
                        check_one(g, sp, &inner, ctx, out);
                    }
                    check_block(&arm.body, &inner, ret, ctx, out);
                    if let (Ty::Optional(some), true) = (&t, arm.guard.is_none() && patterns::takes_nil(&arm.pattern)) {
                        t = (**some).clone();
                    }
                }
            }
        }
    }
}

/// `true` se reatribuir um valor de tipo `now` a um `let mut` de tipo `decl` muda o
/// tipo da variável. `int` ↔ `float` não conta: o runtime alarga sem perda de sentido.
fn retyped(decl: &Ty, now: &Ty, env: &TypeEnv) -> bool {
    // Nos dois sentidos: `[int]` ↔ `[float]` também não conta.
    crate::check::conflict(decl, now, env) && crate::check::conflict(now, decl, env)
}

/// Liga os nomes de um padrão com os tipos que o valor lhes dá.
fn bind_pattern(p: &Pattern, t: &Ty, sp: &Span, scope: &mut TypeEnv, ctx: &Ctx, out: &mut Vec<TypeDiag>) {
    let bound = patterns::bindings(p, t, scope).unwrap_or_else(|msg| {
        out.push(TypeDiag { code: "E0625", msg, span: span_of(sp) });
        p.names().into_iter().map(|n| (n, Ty::Dyn)).collect()
    });
    let (names, ts): (Vec<&str>, Vec<Ty>) = bound.into_iter().map(|(n, t)| (n.as_str(), t)).unzip();
    bind_items(&names, &Ty::Tuple(ts), scope, ctx);
}

/// Liga cada nome à posição correspondente do tuplo `t` (`Dyn` se não se conhece, ou se o
/// nome é reatribuído com outro tipo).
fn bind_items(names: &[&str], t: &Ty, scope: &mut TypeEnv, ctx: &Ctx) {
    let items: &[Ty] = match t {
        Ty::Tuple(ts) if ts.len() == names.len() => ts,
        _ => &[],
    };
    for (i, n) in names.iter().enumerate() {
        match items.get(i) {
            Some(t) if propagable(t, scope) && ctx.keeps_type(n, t) => scope.bind_propagated(n, t.clone()),
            _ => scope.bind_dyn(n),
        }
    }
}

/// Recolhe as reatribuições de um bloco, incluindo as que estão dentro de closures e
/// de expressões `if`/`match` (uma closure pode reatribuir uma variável de fora).
pub(crate) fn collect_assigns<'a>(b: &'a Block, acc: &mut Assigns<'a>) {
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

fn check_one(e: &Expr, sp: &Span, env: &TypeEnv, ctx: &Ctx, out: &mut Vec<TypeDiag>) {
    check_typed(e, sp, env, ctx, out);
}

/// [`check_one`] que devolve o tipo de `e` (`Dyn` se não se conhece ou houve erro).
fn check_typed(e: &Expr, sp: &Span, env: &TypeEnv, ctx: &Ctx, out: &mut Vec<TypeDiag>) -> Ty {
    scan_matches(e, env, sp, out);
    checked(Some(e), env, sp, ctx, out, |inf, env| inf.check_expr(e, env)).unwrap_or(Ty::Dyn)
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
/// - casos por cobrir: aviso W0025, com exemplos (o programa corre enquanto eles não chegarem ao `match`).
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
        code: "W0025",
        msg: format!(
            "non-exhaustive match on {on}: not covered: {} (add the missing arms, or `_ =>`; otherwise E0547 at runtime when one of them arrives)",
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
    fn um_nome_reatribuido_com_outro_tipo_nao_mantem_o_do_contentor() {
        // `x` do `for` e os nomes de um destructuring seguem a mesma regra dos `let`.
        let ok = "fn main() { let mut xs = [1] xs = [\"a\"] let s: string = xs[0] return s }";
        assert!(diags(ok).iter().all(|d| d.is_warning()), "{:?}", diags(ok));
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
        assert!(diags(src).is_empty(), "{:?}", diags(src));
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
        assert!(codes(r#"fn f(t) { let a = 1 + t let b: string = a return b }"#).is_empty());
    }

    #[test]
    fn int_e_float_misturam_se_como_no_runtime() {
        let src = "fn main() { let a = 1 let b: float = a let c = a * 2.5 let d = a < 2.5 return c }";
        assert!(codes(src).is_empty(), "{:?}", diags(src));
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
    fn let_mut_reatribuido_com_outro_tipo_e_aviso_w0024() {
        let src = r#"fn main() { let mut x = 1 x = "s" return x + "y" }"#;
        let d = diags(src);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].code, "W0024");
        assert!(d[0].is_warning());
        // Depois da reatribuição o `x` é `Dyn`: o `x + "y"` não é erro.
    }

    #[test]
    fn reatribuicao_num_bloco_interior_ou_closure_tira_o_tipo() {
        let src = r#"fn main() {
            let mut x = 1
            if true { x = "s" }
            let mut y = 1
            let f = fn() { y = "t" }
            f()
            let a = x + "u"
            return y + "v"
        }"#;
        let c = codes(src);
        assert!(!c.contains(&"E0510"), "{:?}", diags(src));
        assert_eq!(c, ["W0024", "W0024"], "o `if` e a closure");
    }

    #[test]
    fn let_mut_com_o_mesmo_tipo_mantem_o_tipo() {
        let src = r#"fn main() { let mut n = 1 n = 2 return n + "x" }"#;
        assert_eq!(codes(src), ["E0510"]);
    }

    #[test]
    fn atribuicao_composta_tira_o_tipo_sem_aviso() {
        let src = r#"fn main() { let mut n = 1 n += 1 n = n * 2 return n }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn int_para_float_nao_e_mudanca_de_tipo() {
        let src = "fn main() { let mut x = 0 x = 2.5 return x }";
        assert!(codes(src).is_empty(), "{:?}", diags(src));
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
    fn match_nao_exaustivo_e_aviso_com_as_variantes() {
        let src = format!("{COR}fn f(c: Cor) -> int {{ return match c {{ Vermelho => 1 Verde => 2 }} }}");
        let d = diags(&src);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].code, "W0025");
        assert!(d[0].is_warning());
        assert!(d[0].msg.contains("not covered: Azul"), "{}", d[0].msg);
    }

    #[test]
    fn match_exaustivo_ou_com_curinga_nao_avisa() {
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
        assert_eq!(codes(src), ["W0025"], "{d:?}");
        assert!(d[0].msg.contains("not covered: L(_)"), "{}", d[0].msg);
    }

    #[test]
    fn alvo_dinamico_fica_para_o_runtime() {
        // `c` sem anotação é `Dyn`: como antes, E0547 em runtime se nenhum braço casar.
        let src = format!("{COR}fn g(c) {{ match c {{ Vermelho => print(1) }} }}");
        assert!(codes(&src).is_empty(), "{:?}", diags(&src));
    }

    #[test]
    fn match_dentro_de_closure_nao_usa_o_escopo_de_fora() {
        // O `c` da closure é o parâmetro dela (`Dyn`), não o `c` de fora (`Cor`).
        let src = format!(
            "{COR}fn main() {{ let c = Verde let f = fn(c) {{ return match c {{ Vermelho => 1 }} }} print(f(c)) }}"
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
    fn campo_de_construtor_com_tipo_errado_e_aviso_w0026() {
        let src = r#"enum F { C(float), V } fn main() { let x = C("s") let y = C(1) return x }"#;
        let d = diags(src);
        // `C(1)`: int serve um float (o runtime alarga); só o `C("s")` avisa.
        assert_eq!(codes(src), ["W0026"], "{d:?}");
        assert!(d[0].is_warning());
        assert!(d[0].msg.contains("declared float, but this is string"), "{}", d[0].msg);
    }

    #[test]
    fn campo_generico_nao_avisa() {
        let src = r#"enum Opcao<T> { Algum(T), Nenhum } fn main() { let a = Algum("s") let b = Algum(1) return a }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn ok_com_tipo_errado_e_aviso_w0026() {
        let src = r#"fn f() -> Result<int, string> { if 1 > 2 { return Err(3) } return Ok("x") }"#;
        assert_eq!(codes(src), ["W0026", "W0026"], "{:?}", diags(src));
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
    fn result_correcto_nao_avisa() {
        let src = r#"fn f(n: int) -> Result<int, string> { if n < 0 { return Err("negativo") } return Ok(n * 2) }
            fn g() -> Result<float, string> { return Ok(1) }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn interrogacao_da_t_so_para_avisos() {
        let src = r#"fn f() -> Result<int, string> { return Ok(1) }
            fn g() -> Result<int, string> { let x = f()? let s = x + "a" let t = f()? + "b" return Ok(x) }"#;
        let d = diags(src);
        assert_eq!(codes(src), ["W0026", "W0026"], "{d:?}");
        assert!(d.iter().all(|x| x.msg.contains("which the runtime does not check")), "{d:?}");
    }

    #[test]
    fn interrogacao_bem_usado_nao_avisa() {
        let src = r#"fn f() -> Result<int, string> { return Ok(1) }
            fn g() -> Result<int, string> { let x = f()? let y = f()? + 1 let r = f() let z = r == nil return Ok(x + y) }"#;
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }

    #[test]
    fn erro_real_sobre_result_continua_erro() {
        // O que já era erro (literais) não passa a aviso por haver um `?` por perto.
        let src = r#"fn f() -> Result<int, string> { return Ok(1) }
            fn g() -> Result<int, string> { let x = f()? + (1 - "a") return Ok(x) }"#;
        assert_eq!(codes(src), ["E0510"], "{:?}", diags(src));
    }

    #[test]
    fn nil_numa_variavel_de_tipo_conhecido_e_aviso_w0027() {
        let src = "fn main() { let mut a = 1 a = nil return a }";
        let d = diags(src);
        assert_eq!(codes(src), ["W0027"], "{d:?}");
        assert!(d[0].msg.contains("only an optional (`?int`) holds nil"), "{}", d[0].msg);
    }

    #[test]
    fn nil_numa_variavel_dinamica_nao_avisa() {
        let src = "fn main() { let mut best = nil best = 3 best = nil let mut d: dyn = 1 d = nil return best }";
        assert!(codes(src).is_empty(), "{:?}", diags(src));
    }
}
