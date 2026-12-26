//! A verificação de `@pure` e de `@file:pure` (AEP-0058).
//!
//! É um passo à parte do `program`, e corre depois dele, porque aqui não saber conta como erro: o verificador
//! de tipos cala-se perante um `dyn`, e uma promessa de pureza não pode. Por isso leva também um ambiente
//! mais rico (contratos, parâmetros de tipo e structs dos módulos importados), que só serve para saber que
//! método é que uma chamada chama.
//!
//! O percurso é um só para todas as funções. Nas que não são puras não regista nada: passa por lá à procura
//! das `@pure fn` locais, que precisam do escopo onde estão.

use crate::check::{covers, erase_generics, join, item_ty, ty_of_annotation, FnSig, StructInfo, TypeEnv};
use crate::infer::Infer;
use crate::native::methods_of;
use crate::program::{collect_assigns, global_env, Assigns};
use crate::ty::{display_ty, Ty};
use ayize_lexer::Span;
use ayize_parser::ast::{
    BinOp, Block, CallArg, Contract, Expr, Function, InterpPart, LambdaTypes, LocalFn, MatchArm, MethodKind,
    MethodSig, Param, Pattern, Program, SelectOp, Stmt, Type, TypeParam,
};
use ayize_parser::name::Name;
use ayize_parser::pattern::takes_pairs;
use ayize_parser::stdlib::{place, stdlib, Effect, Group};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// Um ficheiro do programa.
pub struct Source {
    /// Como se escreve numa mensagem (`src/lib.az`); vazio se não se sabe.
    pub file: String,
    pub src: String,
    pub prog: Program,
    /// Os módulos do utilizador que importa: o nome a que ficam ligados, o do módulo, e a posição dele na
    /// lista (`None` se não foi lido: as chamadas a ele ficam por verificar).
    pub imports: Vec<(String, String, Option<usize>)>,
}

/// Uma promessa que não se cumpre (E0623).
#[derive(Debug, Clone)]
pub struct PurityDiag {
    /// A posição do ficheiro na lista.
    pub source: usize,
    pub msg: String,
    pub hint: String,
    pub span: Span,
}

/// Verifica todas as funções puras de `sources`. A lista vem vazia, sem custo, se nenhum prometer nada.
pub fn check_purity(sources: &[Source]) -> Vec<PurityDiag> {
    if !sources.iter().any(|s| promises(&s.prog)) {
        return Vec::new();
    }
    let units: Vec<Unit> = (0..sources.len()).map(|i| Unit::new(sources, i)).collect();
    let mut out = Vec::new();
    for (i, u) in units.iter().enumerate() {
        for (f, owner, tps) in functions(&u.source.prog) {
            let mut w = Walk::new(&units, i, false);
            w.settled(|w| w.function(f, owner, tps, u.source.prog.is_pure(f)));
            for v in w.found {
                let d = v.report(&units);
                if !out.iter().any(|o: &PurityDiag| o.source == i && o.span == d.span && o.msg == d.msg) {
                    out.push(d);
                }
            }
        }
    }
    out
}

/// `true` se há alguma promessa no ficheiro. As funções locais só se vêem percorrendo os corpos.
fn promises(prog: &Program) -> bool {
    prog.file_pure.is_some() || functions(prog).any(|(f, ..)| f.pure || local_promise(&f.body))
}

fn local_promise(b: &Block) -> bool {
    let mut seen = Assigns::default();
    collect_assigns(b, &mut seen);
    seen.has_pure
}

/// Todas as funções com corpo, com o tipo de quem são métodos e os parâmetros de tipo dele.
fn functions(prog: &Program) -> impl Iterator<Item = (&Function, Option<&str>, &[TypeParam])> {
    let methods = prog.types.iter().flat_map(|t| t.methods.iter().map(|m| (m, Some(t.name.as_str()), &[][..])));
    let impls = prog
        .impl_blocks
        .iter()
        .flat_map(|b| b.methods.iter().map(|m| (m, Some(b.for_type.as_str()), b.type_params.as_slice())));
    prog.functions.iter().map(|f| (f, None, &[][..])).chain(methods).chain(impls)
}

/// O método `name` do tipo `ty`, declarado em `prog`.
fn method<'a>(prog: &'a Program, ty: &str, name: &str) -> Option<(&'a Function, MethodKind)> {
    let inline = prog.types.iter().filter(|t| t.name == ty).flat_map(|t| t.methods.iter().map(|m| (m, MethodKind::Plain)));
    let impls = prog
        .impl_blocks
        .iter()
        .filter(|b| b.for_type == ty)
        .flat_map(|b| b.methods.iter().enumerate().map(|(i, m)| (m, b.kind(i))));
    inline.chain(impls).filter(|(m, k)| m.name == name && *k != MethodKind::Setter).last()
}

/// Uma função do programa: o ficheiro e ela.
#[derive(Clone, Copy)]
struct Callee<'a> {
    unit: usize,
    f: &'a Function,
    owner: Option<&'a str>,
    tps: &'a [TypeParam],
}

/// Um ficheiro, com o ambiente de tipos das suas funções.
struct Unit<'a> {
    source: &'a Source,
    env: TypeEnv,
    /// Um tipo com métodos, como aparece neste ficheiro (`P`, `lib.P`) → onde está declarado.
    types: HashMap<String, (usize, &'a str)>,
    contracts: HashMap<&'a str, &'a Contract>,
}

/// O nome do tipo de um módulo importado: nenhum tipo do programa o pode ter.
fn module_type(binding: &str) -> String {
    format!("module {binding}")
}

impl<'a> Unit<'a> {
    fn new(sources: &'a [Source], me: usize) -> Self {
        let source = &sources[me];
        let mut env = global_env(&source.prog);
        env.trust_all();
        let mut types: HashMap<String, (usize, &str)> = HashMap::new();
        let own = |p: &'a Program| {
            let structs = p.structs.iter().map(|s| s.name.as_str()).chain(p.types.iter().map(|t| t.name.as_str()));
            structs.chain(p.enums.iter().map(|e| e.name.as_str()))
        };
        types.extend(own(&source.prog).map(|n| (n.to_string(), (me, n))));
        let contracts: HashMap<&str, &Contract> = source.prog.contracts.iter().map(|c| (c.name.as_str(), c)).collect();
        for c in source.prog.contracts.iter() {
            env.define_open(&c.name, sigs(&c.methods));
        }
        for (binding, _, unit) in &source.imports {
            let Some(at) = *unit else { continue };
            let lib = &sources[at].prog;
            // Os tipos do módulo não têm nome aqui, mas os valores deles chegam pelas funções.
            let names: HashSet<&str> = own(lib).collect();
            let seen = |t: &Ty| renamed(t, &names, binding);
            let lib_env = global_env(lib);
            for n in &names {
                types.insert(format!("{binding}.{n}"), (at, n));
                let info = lib_env.struct_of(&Ty::Named(n.to_string())).map(|(_, i)| i.clone()).unwrap_or_default();
                env.define_nominal(&format!("{binding}.{n}"));
                env.define_struct(&format!("{binding}.{n}"), info.map_types(&seen));
            }
            let fns = lib.functions.iter().filter_map(|f| Some((f.name.clone(), lib_env.fn_sig(&f.name)?.map_types(&seen))));
            let name = module_type(binding);
            env.define_nominal(&name);
            env.define_struct(&name, StructInfo { methods: fns.collect(), ..StructInfo::default() });
            env.define(binding, Ty::Named(name));
        }
        Unit { source, env, types, contracts }
    }

    fn is_module(&self, name: &str) -> Option<Option<usize>> {
        self.source.imports.iter().find(|(b, ..)| b == name).map(|(.., at)| *at)
    }

    /// `ficheiro:linha:coluna`.
    fn at(&self, offset: usize) -> String {
        let (l, c) = ayize_lexer::line_col(&self.source.src, offset);
        if self.source.file.is_empty() { format!("line {l}:{c}") } else { format!("{}:{l}:{c}", self.source.file) }
    }
}

/// `t` com os tipos `names` de um módulo vistos de quem o importa.
fn renamed(t: &Ty, names: &HashSet<&str>, binding: &str) -> Ty {
    t.map_named(&|n| names.contains(n).then(|| Ty::Named(format!("{binding}.{n}"))))
}

/// Os métodos de um contrato, como os de um struct.
fn sigs(ms: &[MethodSig]) -> StructInfo {
    let ty = |t: &Option<Type>| t.as_ref().map(ty_of_annotation);
    let sig = |m: &MethodSig| FnSig {
        params: m.params.iter().skip(1).map(|p| ty(&p.ty)).collect(),
        ret: ty(&m.ret),
        ret_result: crate::program::result_args(m.ret.as_ref(), &[]),
        ..FnSig::default()
    };
    StructInfo { methods: ms.iter().map(|m| (m.name.clone(), sig(m))).collect(), ..StructInfo::default() }
}

/// O que acontece ao chamar o valor de uma variável.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Gives {
    /// Uma função que já se verificou, ou de que responde quem a passou (AEP-0058 §6).
    Checked,
    /// Uma função local sem `@pure`.
    Unmarked,
    /// Não se sabe: não é uma função, ou veio de um campo ou de uma lista.
    Unknown,
}

#[derive(Clone)]
struct Var {
    /// Quantos lambdas há à volta de quem a declarou.
    depth: usize,
    mutable: bool,
    gives: Gives,
    /// Onde foi declarada, se for uma `let mut`.
    at: usize,
}

#[derive(Clone)]
struct Scope {
    env: TypeEnv,
    vars: HashMap<Name, Var>,
}

impl Scope {
    fn bind(&mut self, name: Name, ty: Ty, var: Var) {
        match strip(ty) {
            Ty::Dyn => self.env.bind_dyn(&name),
            t => self.env.bind_propagated(&name, t),
        }
        self.vars.insert(name, var);
    }
}

/// `?T` conta como `T`: usar um `nil` falha, mas falhar não é um efeito.
fn strip(t: Ty) -> Ty {
    match t {
        Ty::Optional(t) => strip(*t),
        Ty::Var(_) => Ty::Dyn,
        t => t,
    }
}

/// Uma operação que uma função pura não pode ter.
struct Violation<'a> {
    unit: usize,
    who: String,
    span: Span,
    /// O nome curto, para a cadeia: `print`, `xs.push`.
    op: String,
    /// O que se segue a «`f` is @pure but …».
    msg: String,
    /// Vazia se só há a saída do costume (ver [`outside`]).
    hint: String,
    /// A função sem `@pure`, para lhe seguir os passos.
    callee: Option<Callee<'a>>,
}

/// A mensagem na língua de `AYIZE_LANG`.
fn say(en: String, pt: String) -> String {
    if std::env::var("AYIZE_LANG").is_ok_and(|v| v == "pt") { pt } else { en }
}

/// O que fazer a uma operação que nunca pode ser pura: `who` é a função que promete.
fn outside(who: &str) -> String {
    say(
        format!("return the value and do this in `main`, or remove `@pure` from `{who}`"),
        format!("devolve o valor e faz isto no `main`, ou tira o `@pure` de `{who}`"),
    )
}

impl<'a> Violation<'a> {
    fn report(self, units: &[Unit<'a>]) -> PurityDiag {
        let Violation { unit, who, span, op, msg, hint, callee } = self;
        let (msg, hint) = match callee.map(|c| (c, chain(units, c, &mut HashSet::new()))) {
            None => (say(format!("`{who}` is @pure but {msg}"), format!("`{who}` é @pure mas {msg}")), hint),
            Some((_, None)) => {
                let how = say(
                    format!("nothing in `{op}` is impure: write `@pure` before its `fn`"),
                    format!("nada em `{op}` é impuro: escreve `@pure` antes do `fn`"),
                );
                (say(format!("`{who}` is @pure but {msg}"), format!("`{who}` é @pure mas {msg}")), how)
            }
            Some((_, Some((path, leaf)))) => {
                let end = &leaf.op;
                let steps: Vec<&str> =
                    [who.as_str(), op.as_str()].into_iter().chain(path.iter().map(String::as_str)).chain([end.as_str()]).collect();
                let steps = steps.join(" → ");
                let at = units[leaf.unit].at(leaf.span.start);
                let msg = say(
                    format!("`{who}` is @pure but {msg}, and it reaches an impure operation: `{end}`\n  chain: {steps} ({at})"),
                    format!("`{who}` é @pure mas {msg}, e chega a uma operação impura: `{end}`\n  cadeia: {steps} ({at})"),
                );
                (msg, leaf.hint)
            }
        };
        let hint = if hint.is_empty() { outside(&who) } else { hint };
        PurityDiag { source: unit, msg, hint, span }
    }
}

/// Os passos desde `c` até à primeira operação impura, e ela. `None` se não há nenhuma: só falta a marca.
fn chain<'a>(units: &[Unit<'a>], c: Callee<'a>, seen: &mut HashSet<*const Function>) -> Option<(Vec<String>, Violation<'a>)> {
    if !seen.insert(c.f) {
        return None;
    }
    let mut w = Walk::new(units, c.unit, true);
    w.settled(|w| w.function(c.f, c.owner, c.tps, true));
    for v in w.found {
        match v.callee {
            None => return Some((Vec::new(), v)),
            Some(next) => {
                if let Some((mut path, leaf)) = chain(units, next, seen) {
                    path.insert(0, v.op);
                    return Some((path, leaf));
                }
            }
        }
    }
    None
}

struct Walk<'a, 'u> {
    units: &'u [Unit<'a>],
    me: usize,
    /// A função pura em que se está. `None` fora de uma: não se regista nada.
    who: Option<String>,
    /// Quantos lambdas há à volta, contados desde a função de topo.
    depth: usize,
    /// O statement corrente: onde procurar o que a AST não localiza.
    stmt: Span,
    /// A seguir uma cadeia: as `@pure fn` locais têm a sua própria verificação.
    exploring: bool,
    /// O ambiente de cada lambda, já com o tipo dos parâmetros que quem o recebe lhe dá.
    lambdas: HashMap<*const Block, (TypeEnv, Rc<Infer>)>,
    found: Vec<Violation<'a>>,
    /// As variáveis a que se dá, algures, um valor de outro tipo, pelo sítio da declaração: o que têm em
    /// comum todos os valores. Uma leitura pode vir antes da atribuição, num ciclo, ou depois de um `if`.
    widened: HashMap<usize, (Ty, Gives)>,
}

impl<'a, 'u> Walk<'a, 'u> {
    fn new(units: &'u [Unit<'a>], me: usize, exploring: bool) -> Self {
        Walk { units, me, who: None, depth: 0, stmt: 0..0, exploring, lambdas: HashMap::new(), found: Vec::new(), widened: HashMap::new() }
    }

    /// Percorre até não mudar o que se sabe de cada variável. Acaba, porque cada volta só perde tipos.
    fn settled(&mut self, mut walk: impl FnMut(&mut Self)) {
        loop {
            let before = self.widened.clone();
            self.found.clear();
            walk(self);
            if self.widened == before {
                return;
            }
        }
    }

    fn unit(&self) -> &'u Unit<'a> {
        &self.units[self.me]
    }

    fn prog(&self) -> &'a Program {
        &self.units[self.me].source.prog
    }

    fn refuse(&mut self, span: Span, op: impl Into<String>, msg: String, hint: String) {
        self.push(span, op.into(), msg, hint, None);
    }

    fn push(&mut self, span: Span, op: String, msg: String, hint: String, callee: Option<Callee<'a>>) {
        let Some(who) = self.who.clone() else { return };
        let span = if span.end > span.start { span } else { self.stmt.clone() };
        self.found.push(Violation { unit: self.me, who, span, op, msg, hint, callee });
    }

    /// Uma operação que nunca é pura: I/O, canais, estado.
    fn impure(&mut self, span: Span, op: String) {
        let msg = say(format!("calls an impure operation: `{op}`"), format!("chama uma operação impura: `{op}`"));
        self.refuse(span, op, msg, String::new());
    }

    /// `op` altera um valor que quem chamou pode ter com outro nome.
    fn mutates(&mut self, span: Span, op: String, instead: &str) {
        let msg = say(format!("changes a value in place: `{op}`"), format!("altera um valor: `{op}`"));
        let hint = say(format!("make a new value: {instead}"), format!("cria um valor novo: {instead}"));
        self.refuse(span, op, msg, hint);
    }

    /// Não se sabe o tipo de um valor de que depende o que vai correr.
    fn unknown(&mut self, span: Span, op: String, why: (&str, &str)) {
        let msg = say(
            format!("uses `{op}` on a value whose type is not known{}", why.0),
            format!("usa `{op}` num valor de tipo desconhecido{}", why.1),
        );
        let hint = say(
            "write its type: on the parameter, or `let x: T = …`".into(),
            "escreve o tipo: no parâmetro, ou `let x: T = …`".into(),
        );
        self.refuse(span, op, msg, hint);
    }

    /// Refere (ou chama) uma função do programa.
    fn uses(&mut self, span: Span, label: &str, c: Callee<'a>) {
        if self.units[c.unit].source.prog.is_pure(c.f) {
            return;
        }
        let msg = say(format!("uses `{label}`, which is not"), format!("usa `{label}`, que não o é"));
        self.push(span, label.to_string(), msg, String::new(), Some(c));
    }

    /// Usa uma função da biblioteca com o efeito `e`. `false` se não a deixa.
    fn native(&mut self, span: Span, label: String, e: Effect) -> bool {
        match e {
            Effect::Pure => return true,
            Effect::Impure => self.impure(span, label),
            Effect::Mut => {
                let instead = match label.rsplit('.').next().unwrap_or_default() {
                    "push" => "`xs + [x]`",
                    "extend" => "`xs + ys`",
                    "pop" => "`xs[..xs.len() - 1]`",
                    "insert" => "`xs[..i] + [x] + xs[i..]`",
                    "remove_at" => "`xs.without(i)`",
                    "clear" => "`[]`, `{}` or `set{}`",
                    "add" => "`s.with(x)`",
                    "remove" => "`.without(…)`",
                    "merge" => "`m.with_all(other)`",
                    _ => "`iter.from(…)` chained up to the end",
                };
                self.mutates(span, label, instead);
            }
        }
        false
    }

    // ── tipos ────────────────────────────────────────────────────────────

    fn ty(&self, e: &Expr, s: &Scope) -> Ty {
        let one = |b: &Block, s: &Scope| match b.stmts.as_slice() {
            [x] => match &x.node {
                Stmt::Expr(e) | Stmt::Return(Some(e)) => self.ty(e, s),
                _ => Ty::Dyn,
            },
            _ => Ty::Dyn,
        };
        let same = |ts: Vec<Ty>| match ts.split_first() {
            Some((t, rest)) if rest.iter().all(|x| x == t) => t.clone(),
            _ => Ty::Dyn,
        };
        match e {
            Expr::If { then_block, else_block: Some(b), .. } => return same(vec![one(then_block, s), one(b, s)]),
            Expr::Match { scrutinee, arms } => {
                let t = self.ty(scrutinee, s);
                return same(
                    arms.iter()
                        .map(|a| {
                            let mut inner = s.clone();
                            self.bind_pattern(&a.pattern, &t, &mut inner);
                            one(&a.body, &inner)
                        })
                        .collect(),
                );
            }
            _ => {}
        }
        let mut inf = Infer::new();
        let found = s.env.in_soft(|env| inf.check_expr(e, env).map(|t| inf.zonk(&t)));
        match found.map(strip) {
            Ok(t) if t != Ty::Dyn => t,
            // Um argumento que o verificador não aceita não muda o que a função declara devolver.
            _ => match e {
                Expr::Call { callee, .. } => match callee.as_ref() {
                    Expr::Ident(n, _) if !s.vars.contains_key(n) => {
                        let f = self.prog().functions.iter().find(|f| f.name == n.as_str());
                        let tps = |f: &Function| f.type_params.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
                        f.and_then(|f| Some(strip(erase_generics(&ty_of_annotation(f.ret.as_ref()?), &tps(f))))).unwrap_or(Ty::Dyn)
                    }
                    _ => Ty::Dyn,
                },
                _ => Ty::Dyn,
            },
        }
    }

    /// Guarda o ambiente dos lambdas que `e` tem nos argumentos.
    fn learn(&mut self, e: &Expr, s: &Scope) {
        let mut inf = Infer::new();
        _ = s.env.in_soft(|env| inf.check_expr(e, env).map(drop));
        let found = std::mem::take(&mut inf.lambdas);
        let inf = Rc::new(inf);
        for l in found {
            self.lambdas.insert(Arc::as_ptr(&l.body), (l.env, inf.clone()));
        }
    }

    /// Liga os nomes de `p`. Ao contrário do `patterns::bindings`, segue também os tipos declarados do
    /// interior de um `Result` e das variantes de um enum, que o runtime não verifica.
    fn bind_pattern(&self, p: &Pattern, t: &Ty, s: &mut Scope) {
        let var = Var { depth: self.depth, mutable: false, gives: Gives::Unknown, at: 0 };
        match p {
            Pattern::Binding(n) => s.bind(*n, t.clone(), var),
            Pattern::Tuple(ps) => {
                for (i, p) in ps.iter().enumerate() {
                    let t = match t {
                        Ty::Tuple(ts) if ts.len() == ps.len() => ts[i].clone(),
                        _ => Ty::Dyn,
                    };
                    self.bind_pattern(p, &t, s);
                }
            }
            Pattern::Ctor(name, ps) => {
                let ts = match (t, name.as_str(), ps.len()) {
                    (Ty::Result(ok, _), "Ok", 1) => vec![(**ok).clone()],
                    (Ty::Result(_, err), "Err", 1) => vec![(**err).clone()],
                    (Ty::Named(e), v, n) => s.env.variant_fields(e, v, n),
                    (_, _, n) => vec![Ty::Dyn; n],
                };
                for (p, t) in ps.iter().zip(&ts) {
                    self.bind_pattern(p, t, s);
                }
            }
            Pattern::List { before, rest, after } => {
                let e = match t {
                    Ty::List(e) => (**e).clone(),
                    _ => Ty::Dyn,
                };
                before.iter().chain(after).for_each(|p| self.bind_pattern(p, &e, s));
                for n in rest.iter().flatten() {
                    s.bind(*n, Ty::List(Box::new(e.clone())), var.clone());
                }
            }
            Pattern::Struct { name, fields, .. } => {
                for (f, p) in fields {
                    let me = Ty::Named(name.clone());
                    let t = s.env.struct_of(&me).and_then(|(_, i)| i.fields.iter().find(|(k, _)| k == f));
                    let t = t.map_or(Ty::Dyn, |(_, t)| t.clone());
                    self.bind_pattern(p, &t, s);
                }
            }
            Pattern::Or(ps) => ps.iter().for_each(|p| self.bind_pattern(p, t, s)),
            Pattern::Int(_) | Pattern::Str(_) | Pattern::Bool(_) | Pattern::Nil | Pattern::Wildcard => {}
        }
    }

    // ── funções e blocos ─────────────────────────────────────────────────

    fn function(&mut self, f: &'a Function, owner: Option<&str>, tps: &[TypeParam], pure: bool) {
        let mut s = Scope { env: self.unit().env.clone(), vars: HashMap::new() };
        self.type_params(tps.iter().chain(&f.type_params), &mut s);
        self.who = pure.then(|| owner.map_or(f.name.clone(), |o| format!("{o}.{}", f.name)));
        self.stmt = f.name_span.clone();
        self.params(&f.params, &mut s);
        if let (Some(o), Some(me)) = (owner, f.params.first().filter(|p| p.ty.is_none())) {
            let var = Var { depth: 0, mutable: false, gives: Gives::Unknown, at: 0 };
            s.bind(me.name, Ty::Named(o.to_string()), var);
        }
        self.no_iter(f.ret.as_ref(), &f.name_span);
        self.block(&f.body, &s);
    }

    /// Dentro da função, `T` é um tipo com os métodos dos seus contratos.
    fn type_params<'t>(&self, tps: impl Iterator<Item = &'t TypeParam>, s: &mut Scope) {
        for tp in tps {
            let mut info = StructInfo::default();
            for c in tp.bounds.iter().filter_map(|b| self.unit().contracts.get(b.as_str())) {
                info.methods.extend(sigs(&c.methods).methods);
            }
            s.env.define_open(&tp.name, info);
        }
    }

    fn params(&mut self, params: &[Param], s: &mut Scope) {
        for p in params {
            self.param(p.name, p.ty.as_ref(), &p.name_span, s);
        }
    }

    fn param(&mut self, name: Name, ty: Option<&Type>, span: &Span, s: &mut Scope) {
        self.no_iter(ty, span);
        let t = strip(ty.map_or(Ty::Dyn, ty_of_annotation));
        let gives = if matches!(t, Ty::Func(..)) { Gives::Checked } else { Gives::Unknown };
        s.bind(name, t, Var { depth: self.depth, mutable: false, gives, at: 0 });
    }

    /// Um iterador gasta-se ao ler: receber ou devolver um é partilhar estado.
    fn no_iter(&mut self, t: Option<&Type>, span: &Span) {
        if t.is_some_and(|t| strip(ty_of_annotation(t)) == iter_ty()) {
            self.keeps_iter(span.clone());
        }
    }

    fn keeps_iter(&mut self, span: Span) {
        let msg = say(
            "keeps an iterator, which is used up as it is read".into(),
            "guarda um iterador, que se gasta ao ser lido".into(),
        );
        let hint = say(
            "keep the list, or end the chain here with `.collect()`, `.reduce(…)` or a `for`".into(),
            "guarda a lista, ou acaba a cadeia aqui com `.collect()`, `.reduce(…)` ou um `for`".into(),
        );
        self.refuse(span, "Iter", msg, hint);
    }

    fn block(&mut self, b: &Block, s: &Scope) {
        let mut s = s.clone();
        for x in b {
            let outer = std::mem::replace(&mut self.stmt, x.span.clone());
            self.stmt(&x.node, &mut s);
            self.stmt = outer;
        }
    }

    fn stmt(&mut self, x: &Stmt, s: &mut Scope) {
        match x {
            Stmt::Let { name, value: Expr::Lambda { params, types, body, def: Some(def) }, .. } => {
                self.local_fn(*name, params, types.as_deref(), body, def, s);
            }
            Stmt::Let { name, ty, value, mutable, .. } => {
                self.value(value, s);
                let t = ty.as_ref().map(ty_of_annotation).filter(|t| *t != Ty::Dyn).unwrap_or_else(|| self.ty(value, s));
                let at = self.stmt.start;
                let (t, gives) = match self.widened.get(&at).filter(|_| *mutable) {
                    Some(w) => w.clone(),
                    None => (strip(t), self.gives(value, s)),
                };
                s.bind(*name, t, Var { depth: self.depth, mutable: *mutable, gives, at });
            }
            Stmt::LetPat { pattern, ty, value } => {
                self.value(value, s);
                let t = ty.as_ref().map_or_else(|| self.ty(value, s), ty_of_annotation);
                self.bind_pattern(pattern, &strip(t), s);
            }
            Stmt::Assign { name, value } => {
                self.value(value, s);
                self.rebinds(*name, s);
                self.widens(*name, self.ty(value, s), self.gives(value, s), s);
            }
            Stmt::CompoundAssign { target, op, value } => {
                self.expr(value, s);
                match target {
                    Expr::Ident(n, _) => {
                        self.rebinds(*n, s);
                        let sum = Expr::Binary { op: op.clone(), left: Box::new(target.clone()), right: Box::new(value.clone()) };
                        self.widens(*n, self.ty(&sum, s), Gives::Unknown, s);
                    }
                    Expr::Field { base, name } => self.sets_field(base, name, s),
                    Expr::Index { base, index } => self.sets_index(base, index, s),
                    _ => {}
                }
            }
            Stmt::SetField { object, field, value } => {
                self.value(value, s);
                self.sets_field(object, field, s);
            }
            Stmt::SetIndex { base, index, value } => {
                self.value(value, s);
                self.sets_index(base, index, s);
            }
            Stmt::Return(e) => e.iter().for_each(|e| self.value(e, s)),
            Stmt::Expr(e) | Stmt::Defer(e) => self.expr(e, s),
            Stmt::Spawn(e) => {
                self.impure(self.stmt.clone(), "spawn".into());
                self.expr(e, s);
            }
            Stmt::Send { chan, value } => {
                self.impure(self.stmt.clone(), "<-".into());
                self.expr(chan, s);
                self.expr(value, s);
            }
            Stmt::Select { cases, default } => {
                self.impure(self.stmt.clone(), "select".into());
                for c in cases {
                    let mut inner = s.clone();
                    match &c.op {
                        SelectOp::Recv { var, chan } => {
                            self.expr(chan, s);
                            let v = Var { depth: self.depth, mutable: false, gives: Gives::Unknown, at: 0 };
                            var.iter().for_each(|n| inner.bind(*n, Ty::Dyn, v.clone()));
                        }
                        SelectOp::Send { chan, value } => {
                            self.expr(chan, s);
                            self.expr(value, s);
                        }
                    }
                    self.block(&c.body, &inner);
                }
                default.iter().for_each(|b| self.block(b, s));
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::If { cond, then_block, else_block } => {
                self.expr(cond, s);
                self.block(then_block, s);
                else_block.iter().for_each(|b| self.block(b, s));
            }
            Stmt::IfLet { name, expr, then_block, else_block } => {
                self.value(expr, s);
                let mut inner = s.clone();
                inner.bind(*name, self.ty(expr, s), Var { depth: self.depth, mutable: false, gives: self.gives(expr, s), at: 0 });
                self.block(then_block, &inner);
                else_block.iter().for_each(|b| self.block(b, s));
            }
            Stmt::For { vars, iter, body } => {
                let t = self.iterates(iter, s);
                let mut inner = s.clone();
                let var = Var { depth: self.depth, mutable: false, gives: Gives::Unknown, at: 0 };
                let item = match &t {
                    Ty::Dict(k, v) if takes_pairs(vars) => Ty::Tuple(vec![(**k).clone(), (**v).clone()]),
                    t => item_ty(t, &s.env),
                };
                for (i, n) in vars.iter().enumerate() {
                    let t = match &item {
                        Ty::Tuple(ts) if vars.len() > 1 => ts.get(i).cloned().unwrap_or(Ty::Dyn),
                        _ if vars.len() > 1 => Ty::Dyn,
                        t => t.clone(),
                    };
                    inner.bind(*n, t, var.clone());
                }
                self.block(body, &inner);
            }
            Stmt::While { cond, body } => {
                self.expr(cond, s);
                self.block(body, s);
            }
            Stmt::Loop { body } => self.block(body, s),
            Stmt::Match { scrutinee, arms } => self.matches(scrutinee, arms, s),
        }
    }

    fn matches(&mut self, scrutinee: &Expr, arms: &[MatchArm], s: &Scope) {
        self.value(scrutinee, s);
        let t = self.ty(scrutinee, s);
        for a in arms {
            let mut inner = s.clone();
            self.bind_pattern(&a.pattern, &t, &mut inner);
            a.guard.iter().for_each(|g| self.expr(g, &inner));
            self.block(&a.body, &inner);
        }
    }

    /// A variável `name` recebe também um valor de tipo `now`.
    fn widens(&mut self, name: Name, now: Ty, gives: Gives, s: &Scope) {
        let Some(v) = s.vars.get(&name) else { return };
        let was = s.env.lookup(&name).unwrap_or(Ty::Dyn);
        if !covers(&was, &now) || gives != v.gives {
            let gives = if gives == v.gives { gives } else { Gives::Unknown };
            self.widened.insert(v.at, (join(&was, &now), gives));
        }
    }

    fn rebinds(&mut self, name: Name, s: &Scope) {
        if s.vars.get(&name).is_some_and(|v| v.depth < self.depth) {
            let msg = say(format!("assigns `{name}`, which is declared outside this function"), format!("muda `{name}`, que é de fora desta função"));
            let hint = say("return the new value instead".into(), "devolve antes o valor novo".into());
            self.refuse(self.stmt.clone(), format!("{name} = …"), msg, hint);
        }
    }

    fn sets_field(&mut self, object: &Expr, field: &str, s: &Scope) {
        self.expr(object, s);
        let t = match self.ty(object, s) {
            Ty::Named(n) => n,
            _ => "P".into(),
        };
        self.mutates(self.stmt.clone(), format!(".{field} = …"), &format!("`{t} {{ ..old, {field}: … }}`"));
    }

    fn sets_index(&mut self, base: &Expr, index: &Expr, s: &Scope) {
        self.expr(base, s);
        self.expr(index, s);
        self.mutates(self.stmt.clone(), "[…] = …".into(), "`xs.with(i, x)` or `m.with(k, v)`");
    }

    // ── lambdas ──────────────────────────────────────────────────────────

    fn local_fn(&mut self, name: Name, params: &[Name], types: Option<&LambdaTypes>, body: &Arc<Block>, def: &LocalFn, s: &mut Scope) {
        let as_value = Expr::Lambda {
            params: params.into(),
            types: types.cloned().map(Arc::new),
            body: body.clone(),
            def: Some(Arc::new(def.clone())),
        };
        let t = self.ty(&as_value, s);
        self.learn(&as_value, s);
        let outer = self.who.clone();
        if def.pure && !self.exploring {
            self.who = Some(name.to_string());
        } else if def.pure {
            self.who = None;
        }
        let gives = if self.who.is_some() || def.pure { Gives::Checked } else { Gives::Unmarked };
        let me = Var { depth: self.depth, mutable: false, gives, at: 0 };
        let mut inner = s.clone();
        inner.bind(name, t.clone(), me.clone());
        self.type_params(def.type_params.iter(), &mut inner);
        self.lambda(params, types, body, Some(def), &inner);
        self.who = outer;
        s.bind(name, t, me);
    }

    fn lambda(&mut self, params: &[Name], types: Option<&LambdaTypes>, body: &Arc<Block>, def: Option<&LocalFn>, s: &Scope) {
        let mut inner = s.clone();
        let known = self.lambdas.get(&Arc::as_ptr(body)).cloned();
        self.depth += 1;
        for (i, p) in params.iter().enumerate() {
            let span = def.and_then(|d| d.params.get(i)).cloned().unwrap_or(self.stmt.clone());
            match types.and_then(|t| t.params[i].as_ref()) {
                Some(t) => self.param(*p, Some(t), &span, &mut inner),
                None => {
                    let t = known.as_ref().and_then(|(e, inf)| Some(inf.zonk(&e.lookup(p)?))).unwrap_or(Ty::Dyn);
                    inner.bind(*p, t, Var { depth: self.depth, mutable: false, gives: Gives::Unknown, at: 0 });
                }
            }
        }
        self.no_iter(types.and_then(|t| t.ret.as_ref()), &self.stmt.clone());
        self.block(body, &inner);
        self.depth -= 1;
    }

    /// O que acontece ao chamar o valor de `e`.
    fn gives(&self, e: &Expr, s: &Scope) -> Gives {
        let all = |bs: &[&Block]| {
            let last = |b: &&Block| match b.last().map(|x| &x.node) {
                Some(Stmt::Expr(e) | Stmt::Return(Some(e))) => self.gives(e, s) == Gives::Checked,
                _ => false,
            };
            if bs.iter().all(last) { Gives::Checked } else { Gives::Unknown }
        };
        match e {
            Expr::Lambda { .. } if self.who.is_none() => Gives::Unmarked,
            Expr::Lambda { .. } => Gives::Checked,
            Expr::Ident(n, _) => match s.vars.get(n) {
                Some(v) => v.gives,
                // Uma função de topo, da biblioteca ou um construtor: referi-la já a verificou.
                None => Gives::Checked,
            },
            Expr::Field { base, name } => {
                let known = Infer::module_of(base, &s.env).is_some()
                    || self.module(base, s).is_some()
                    || s.env.type_method(base, name).is_some()
                    || self.member(&self.ty(base, s), name).is_some();
                if known { Gives::Checked } else { Gives::Unknown }
            }
            // Uma função pura só devolve o que recebeu ou o que fez, e as duas coisas já se verificaram.
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Field { base, .. } if Infer::module_of(base, &s.env).is_none() && self.module(base, s).is_none() => {
                    if matches!(self.ty(base, s), Ty::Named(n) if self.unit().types.contains_key(&n)) { Gives::Checked } else { Gives::Unknown }
                }
                Expr::Field { .. } => Gives::Checked,
                f => self.gives(f, s),
            },
            Expr::If { then_block, else_block: Some(b), .. } => all(&[then_block, b]),
            Expr::Match { arms, .. } => all(&arms.iter().map(|a| &a.body).collect::<Vec<_>>()),
            _ => Gives::Unknown,
        }
    }

    // ── expressões ───────────────────────────────────────────────────────

    /// Uma expressão cujo valor fica guardado, ou vai para outra função.
    fn value(&mut self, e: &Expr, s: &Scope) {
        self.expr(e, s);
        if self.who.is_some() && matches!(e, Expr::Call { .. } | Expr::Binary { .. }) && self.ty(e, s) == iter_ty() {
            self.keeps_iter(self.span(e));
        }
    }

    /// O que um `for` ou uma compreensão percorre. Devolve o tipo.
    fn iterates(&mut self, e: &Expr, s: &Scope) -> Ty {
        self.expr(e, s);
        let t = self.ty(e, s);
        match &t {
            Ty::Chan(_) => self.impure(self.span(e), "<-".into()),
            Ty::Dyn if self.who.is_some() => {
                self.unknown(self.span(e), "for".into(), (" (it could be a channel or an iterator)", " (podia ser um canal ou um iterador)"));
            }
            _ => {}
        }
        t
    }

    fn expr(&mut self, e: &Expr, s: &Scope) {
        match e {
            Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) => {}
            Expr::Bool(_) | Expr::Nil => {}
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPart::Expr(e) = p {
                        self.expr(e, s);
                    }
                }
            }
            Expr::Ident(n, at) => self.names(*n, at, s),
            Expr::Unary { expr, .. } | Expr::Try { expr } => self.expr(expr, s),
            // `x |> f(y)` é `f(x, y)`.
            Expr::Binary { op: BinOp::Pipe, left, right } => {
                let (callee, rest) = match right.as_ref() {
                    Expr::Call { callee, args } => (callee.clone(), args.as_slice()),
                    f => (Box::new(f.clone()), &[][..]),
                };
                let args = std::iter::once(CallArg::Positional((**left).clone())).chain(rest.iter().cloned()).collect();
                self.expr(&Expr::Call { callee, args }, s);
            }
            Expr::Binary { op, left, right } => {
                self.expr(left, s);
                self.expr(right, s);
                if *op == BinOp::In {
                    self.contains(right, s);
                }
            }
            Expr::Call { callee, args } => self.call(e, callee, args, s),
            Expr::Lambda { params, types, body, def } => {
                self.lambda(params, types.as_deref(), body, def.as_deref(), s);
            }
            Expr::Index { base, index } => {
                self.expr(base, s);
                self.expr(index, s);
            }
            Expr::Slice { base, start, end, .. } => {
                self.expr(base, s);
                start.iter().chain(end).for_each(|e| self.expr(e, s));
            }
            Expr::Range { start, end, .. } => {
                self.expr(start, s);
                self.expr(end, s);
            }
            Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => xs.iter().for_each(|x| self.value(x, s)),
            Expr::Map(kvs) => {
                for (k, v) in kvs {
                    self.expr(k, s);
                    self.value(v, s);
                }
            }
            Expr::StructLit { base, fields, .. } => {
                base.iter().for_each(|b| self.expr(b, s));
                fields.iter().for_each(|(_, v)| self.value(v, s));
            }
            Expr::ListComp { expr, pattern, iter, cond, .. } => {
                let t = self.iterates(iter, s);
                let item = match (&t, pattern) {
                    (Ty::Dict(k, v), Pattern::Tuple(_)) => Ty::Tuple(vec![(**k).clone(), (**v).clone()]),
                    (t, _) => item_ty(t, &s.env),
                };
                let mut inner = s.clone();
                self.bind_pattern(pattern, &item, &mut inner);
                cond.iter().for_each(|c| self.expr(c, &inner));
                self.value(expr, &inner);
            }
            Expr::Field { base, name } => self.field(base, name, s),
            Expr::If { cond, then_block, else_block } => {
                self.expr(cond, s);
                self.block(then_block, s);
                else_block.iter().for_each(|b| self.block(b, s));
            }
            Expr::Match { scrutinee, arms } => self.matches(scrutinee, arms, s),
            Expr::MakeChan(n) => {
                self.impure(self.stmt.clone(), "chan".into());
                n.iter().for_each(|n| self.expr(n, s));
            }
            Expr::Recv(e) | Expr::Go(e) | Expr::Spawn(e) => {
                let op = if matches!(**e, Expr::Recv(_)) || matches!(self.ty(e, s), Ty::Chan(_)) { "<-" } else { "spawn" };
                self.impure(self.stmt.clone(), op.into());
                self.expr(e, s);
            }
            Expr::Train { model, config, word, .. } => {
                self.impure(word.clone(), "train".into());
                self.expr(model, s);
                config.iter().for_each(|(_, e)| self.expr(e, s));
            }
            Expr::Infer { model, input } => self.model("infer", model, input, s),
            Expr::Embed { model, input } => self.model("embed", model, input, s),
        }
    }

    fn model(&mut self, op: &str, model: &Expr, input: &Expr, s: &Scope) {
        self.impure(self.stmt.clone(), op.into());
        self.expr(model, s);
        self.expr(input, s);
    }

    /// `x in c` chama o `contains` de um struct.
    fn contains(&mut self, c: &Expr, s: &Scope) {
        match self.ty(c, s) {
            Ty::Dyn => {
                let own = self.units.iter().any(|u| {
                    functions(&u.source.prog).any(|(f, o, _)| o.is_some() && f.name == "contains" && !u.source.prog.is_pure(f))
                });
                if own {
                    self.unknown(self.span(c), "in".into(), ("", ""));
                }
            }
            t => {
                if let Some(m) = self.member(&t, "contains") {
                    self.uses_member(self.span(c), "contains", m);
                }
            }
        }
    }

    /// Um nome usado como valor, ou chamado.
    fn names(&mut self, n: Name, at: &Span, s: &Scope) {
        if let Some(v) = s.vars.get(&n) {
            if v.mutable && v.depth < self.depth {
                let msg = say(
                    format!("reads `{n}`, a `let mut` declared outside this function"),
                    format!("lê `{n}`, uma `let mut` de fora desta função"),
                );
                let hint = say(
                    format!("pass `{n}` as an argument, or copy it to a `let` first"),
                    format!("passa `{n}` como argumento, ou copia-a antes para um `let`"),
                );
                self.refuse(at.clone(), n.to_string(), msg, hint);
            } else if v.gives == Gives::Unmarked {
                let msg = say(format!("uses `{n}`, a local function that is not"), format!("usa `{n}`, uma função local que não o é"));
                let hint = say(format!("declare it as `@pure fn {n}(…)`"), format!("declara-a como `@pure fn {n}(…)`"));
                self.refuse(at.clone(), n.to_string(), msg, hint);
            }
            return;
        }
        // Numa interpolação ou num programa com duas funções iguais, conta a última, que é a que corre.
        if let Some(f) = self.prog().functions.iter().rev().find(|f| f.name == n.as_str()) {
            self.uses(at.clone(), &n, Callee { unit: self.me, f, owner: None, tps: &[] });
        } else if s.env.builtin(&n).is_some() {
            let e = stdlib().modules.get("builtins").and_then(|g| g.effect(&n)).unwrap_or(Effect::Impure);
            self.native(at.clone(), n.to_string(), e);
        }
    }

    /// O módulo do utilizador que `e` nomeia (`Some(None)` se não foi lido).
    fn module(&self, e: &Expr, s: &Scope) -> Option<Option<usize>> {
        match e {
            Expr::Ident(n, _) if !s.vars.contains_key(n) => self.unit().is_module(n),
            _ => None,
        }
    }

    /// O método ou a propriedade `name` de um valor de tipo `t`, declarado no programa.
    fn member(&self, t: &Ty, name: &str) -> Option<Callee<'a>> {
        let Ty::Named(n) = t else { return None };
        let (unit, bare) = self.unit().types.get(n)?;
        let prog = &self.units[*unit].source.prog;
        let (f, _) = method(prog, bare, name)?;
        let tps = prog.impl_blocks.iter().find(|b| b.for_type == *bare).map_or(&[][..], |b| &b.type_params);
        Some(Callee { unit: *unit, f, owner: Some(bare), tps })
    }

    fn uses_member(&mut self, span: Span, label: &str, c: Callee<'a>) {
        self.uses(span, &format!("{}.{label}", c.owner.unwrap_or_default()), c);
    }

    /// Um método pedido a um contrato ou a um `T: Contrato`. `false` se `t` não é nenhum deles.
    fn promised(&mut self, span: Span, t: &Ty, name: &str, s: &Scope) -> bool {
        let Ty::Named(n) = t else { return false };
        if !s.env.is_open(n) {
            return false;
        }
        let all_pure = self.prog().file_pure.is_some();
        let sig = |c: &&'a Contract| c.methods.iter().find(|m| m.name == name).map(|m| (c.name.clone(), m.pure || all_pure));
        // Um parâmetro de tipo esconde um contrato com o mesmo nome, mas só os seus contratos lhe dão métodos.
        let has = s.env.struct_of(t).is_some_and(|(_, i)| i.methods.contains_key(name));
        let own = self.unit().contracts.get(n.as_str()).and_then(sig);
        let any = || self.unit().contracts.values().filter_map(|c| sig(c)).min_by_key(|(c, p)| (*p, c.clone()));
        match own.or_else(|| if has { any() } else { None }) {
            Some((_, true)) => {}
            Some((c, false)) => {
                let msg = say(
                    format!("calls `{name}`, which contract `{c}` does not declare @pure"),
                    format!("chama `{name}`, que o contrato `{c}` não declara @pure"),
                );
                let hint = say(
                    format!("write `@pure fn {name}(…)` in `{c}`: only types with a pure `{name}` will satisfy it"),
                    format!("escreve `@pure fn {name}(…)` em `{c}`: só os tipos com um `{name}` puro o satisfazem"),
                );
                self.refuse(span, format!("{c}.{name}"), msg, hint);
            }
            None => self.unknown(span, format!(".{name}"), ("", "")),
        }
        true
    }

    fn field(&mut self, base: &Expr, name: &str, s: &Scope) {
        if self.named_member(base, name, s) {
            return;
        }
        self.expr(base, s);
        let t = self.ty(base, s);
        let at = self.member_span(base, name);
        if let Some(m) = self.member(&t, name) {
            self.uses_member(at, name, m);
        } else if self.promised(at.clone(), &t, name, s) {
        } else if t == Ty::Dyn {
            self.unknown(at, format!(".{name}"), (" (it could be a `@property`, which runs code)", " (podia ser uma `@property`, que corre código)"));
        } else if let Some(e) = group_of(&t, &s.env).and_then(|(_, g)| g.effect(name)) {
            self.native(at, format!("{}.{name}", display_ty(&t)), e);
        }
    }

    /// `modulo.nome` ou `Tipo.metodo`: não há valor nenhum por baixo.
    fn named_member(&mut self, base: &Expr, name: &str, s: &Scope) -> bool {
        let at = self.member_span(base, name);
        if let Some(module) = self.module(base, s) {
            if let Some(unit) = module {
                let lib = &self.units[unit].source.prog;
                if let (Some(f), Expr::Ident(b, _)) = (lib.functions.iter().rev().find(|f| f.name == name), base) {
                    self.uses(at, &format!("{b}.{name}"), Callee { unit, f, owner: None, tps: &[] });
                }
            }
            return true;
        }
        if let Some((module, group)) = Infer::module_of(base, &s.env) {
            if let Some(e) = group.effect(name) {
                self.native(at, format!("{module}.{name}"), e);
            }
            return true;
        }
        let Expr::Ident(n, _) = base else { return false };
        if s.vars.contains_key(n) {
            return false;
        }
        if s.env.conversion(n).is_some() {
            return true;
        }
        if self.unit().types.contains_key(n.as_str()) {
            if let Some(m) = self.member(&Ty::Named(n.to_string()), name) {
                self.uses_member(at, name, m);
            }
            return true;
        }
        false
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[CallArg], s: &Scope) {
        if args.iter().any(|a| matches!(a.expr(), Expr::Lambda { .. })) || matches!(callee, Expr::Lambda { .. }) {
            self.learn(e, s);
        }
        // As formas de chamar a função, se é da biblioteca.
        let mut native = None;
        match callee {
            Expr::Ident(n, at) => {
                self.names(*n, at, s);
                match s.vars.get(n) {
                    Some(v) if v.gives == Gives::Unknown => self.calls_unknown(at.clone(), n.to_string(), self.ty(callee, s)),
                    Some(_) => {}
                    None => {
                        native = s.env.builtin(n);
                        let prog = self.prog();
                        let ai = prog.models.iter().map(|m| &m.name).chain(prog.graphs.iter().map(|g| &g.name));
                        let ai = ai.chain(prog.datasets.iter().map(|d| &d.name)).chain(prog.checkpoints.iter().map(|c| &c.name));
                        if ai.into_iter().any(|m| m == n.as_str()) {
                            self.impure(at.clone(), n.to_string());
                        }
                    }
                }
            }
            Expr::Field { base, name } => {
                let group = Infer::module_of(base, &s.env).map(|(_, g)| g);
                if !self.named_member(base, name, s) {
                    self.method(base, name, s);
                }
                let group = group.or_else(|| group_of(&self.ty(base, s), &s.env).map(|(_, g)| g));
                native = group.and_then(|g| g.fns.get(name.as_str())).map(Vec::as_slice);
                let iterates = Infer::module_of(base, &s.env).is_some_and(|(m, _)| m == "iter");
                for a in args.iter().filter(|_| iterates && name == "from") {
                    if self.ty(a.expr(), s) == Ty::Dyn {
                        self.unknown(self.span(a.expr()), "iter.from".into(), ("", ""));
                    }
                }
            }
            f => {
                self.expr(f, s);
                if self.gives(f, s) != Gives::Checked {
                    self.calls_unknown(self.span(f), "(…)(…)".into(), self.ty(f, s));
                }
            }
        }
        for a in args {
            match native {
                Some(_) => self.expr(a.expr(), s),
                None => self.value(a.expr(), s),
            }
        }
        if self.who.is_none() {
            return;
        }
        // Quem recebe uma função chama-a: tem de ser uma que se conheça.
        let takes = self.takes_functions(callee, args, native, s);
        for (a, takes) in args.iter().zip(takes) {
            let a = a.expr();
            if takes && self.gives(a, s) == Gives::Unknown {
                let t = self.ty(a, s);
                if matches!(t, Ty::Dyn | Ty::Func(..)) {
                    self.calls_unknown(self.span(a), first_name(a), t);
                }
            } else if matches!(self.ty(a, s), Ty::Chan(_)) && native.is_some() {
                self.impure(self.span(a), "<-".into());
            }
        }
    }

    /// Para cada argumento, se quem é chamado espera uma função.
    fn takes_functions(&self, callee: &Expr, args: &[CallArg], native: Option<&'static [ayize_parser::stdlib::Sig]>, s: &Scope) -> Vec<bool> {
        let is_fn = |t: &Type| match t {
            Type::Func(..) => true,
            Type::Named(n) => n == "function",
            Type::Optional(t) => matches!(**t, Type::Func(..)),
            _ => false,
        };
        let names: Vec<Option<&str>> =
            args.iter().map(|a| if let CallArg::Named(n, _) = a { Some(n.as_str()) } else { None }).collect();
        if let Some(sigs) = native {
            let mut out = vec![false; args.len()];
            for placed in sigs.iter().filter_map(|sig| place("", sig, &names).ok()) {
                placed.iter().zip(&mut out).for_each(|(p, o)| *o |= p.types.iter().any(is_fn));
            }
            return out;
        }
        let f = match callee {
            Expr::Ident(n, _) if !s.vars.contains_key(n) => self.prog().functions.iter().find(|f| f.name == n.as_str()).map(|f| (f, 0)),
            Expr::Field { base, name } => match self.module(base, s) {
                Some(Some(u)) => self.units[u].source.prog.functions.iter().find(|f| f.name == *name).map(|f| (f, 0)),
                _ => self.member(&self.ty(base, s), name).map(|c| (c.f, 1)),
            },
            _ => None,
        };
        let Some((f, skip)) = f else {
            // Uma variável com o tipo escrito.
            return match self.ty(callee, s) {
                Ty::Func(ps, _) => (0..args.len()).map(|i| matches!(ps.get(i), Some(Ty::Func(..)))).collect(),
                _ => vec![false; args.len()],
            };
        };
        let param = |i: usize, n: &Option<&str>| match n {
            Some(n) => f.params.iter().find(|p| p.name.as_str() == *n),
            None => f.params.get(i + skip),
        };
        names.iter().enumerate().map(|(i, n)| param(i, n).and_then(|p| p.ty.as_ref()).is_some_and(is_fn)).collect()
    }

    fn calls_unknown(&mut self, span: Span, name: String, t: Ty) {
        if t == Ty::Dyn {
            let msg = say(
                format!("calls `{name}`, and nothing says what function that is"),
                format!("chama `{name}`, e nada diz que função é"),
            );
            let hint = say(
                "give the parameter a function type: `f: fn(int) -> int`".into(),
                "dá ao parâmetro o tipo de uma função: `f: fn(int) -> int`".into(),
            );
            return self.refuse(span, name, msg, hint);
        }
        let msg = say(
            format!("calls `{name}`, a function that was stored in a value"),
            format!("chama `{name}`, uma função que estava guardada num valor"),
        );
        let hint = say(
            "nobody can tell where it came from: receive it as a parameter of type `fn(…)`".into(),
            "não se sabe de onde veio: recebe-a num parâmetro de tipo `fn(…)`".into(),
        );
        self.refuse(span, name, msg, hint);
    }

    /// `base.name(…)`, com um valor em `base`.
    fn method(&mut self, base: &Expr, name: &str, s: &Scope) {
        self.expr(base, s);
        let t = self.ty(base, s);
        let at = self.member_span(base, name);
        if let Some(m) = self.member(&t, name) {
            return self.uses_member(at, name, m);
        }
        if self.promised(at.clone(), &t, name, s) {
            return;
        }
        match &t {
            Ty::Dyn => self.unknown(at, format!(".{name}()"), ("", "")),
            Ty::Chan(_) => self.impure(at, format!("chan.{name}")),
            // Uma função guardada num campo.
            Ty::Named(n) if self.unit().types.contains_key(n) => {
                if s.env.struct_of(&t).is_some_and(|(_, i)| i.fields.iter().any(|(f, _)| f == name)) {
                    self.calls_unknown(at, format!(".{name}"), Ty::Func(Vec::new(), Box::new(Ty::Dyn)));
                }
            }
            t => {
                if let Some((owner, e)) = group_of(t, &s.env).and_then(|(o, g)| Some((o, g.effect(name)?))) {
                    self.native(at, format!("{owner}.{name}"), e);
                }
            }
        }
    }

    // ── posições ─────────────────────────────────────────────────────────

    /// Onde está `e`: o primeiro nome que lá houver, ou o statement.
    fn span(&self, e: &Expr) -> Span {
        match e {
            Expr::Ident(_, at) => at.clone(),
            Expr::Field { base, .. } | Expr::Index { base, .. } | Expr::Slice { base, .. } => self.span(base),
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Field { base, name } => self.member_span(base, name),
                f => self.span(f),
            },
            _ => self.stmt.clone(),
        }
    }

    /// Onde está `.name` depois de `base`. A AST não guarda a posição dos campos: procura-se no texto do
    /// statement, a seguir ao último nome de `base`.
    fn member_span(&self, base: &Expr, name: &str) -> Span {
        let from = self.end(base).filter(|e| self.stmt.contains(e)).unwrap_or(self.stmt.start);
        let Some(text) = self.unit().source.src.get(from..self.stmt.end) else { return self.stmt.clone() };
        let word = |c: char| c.is_alphanumeric() || c == '_';
        for (i, _) in text.match_indices(name) {
            let (before, after) = (text[..i].trim_end(), &text[i + name.len()..]);
            if before.ends_with('.') && !after.starts_with(word) {
                return from + i..from + i + name.len();
            }
        }
        self.stmt.clone()
    }

    /// O fim do último nome de `e`.
    fn end(&self, e: &Expr) -> Option<usize> {
        match e {
            Expr::Ident(_, at) if at.end > at.start => Some(at.end),
            Expr::Field { base, name } => Some(self.member_span(base, name).end),
            Expr::Index { base, .. } | Expr::Slice { base, .. } => self.end(base),
            Expr::Try { expr } => self.end(expr),
            Expr::Call { callee, args } => args.iter().filter_map(|a| self.end(a.expr())).max().or_else(|| self.end(callee)),
            _ => None,
        }
    }
}

fn iter_ty() -> Ty {
    Ty::Named("Iter".into())
}

/// O grupo da biblioteca com os métodos de `t`.
fn group_of(t: &Ty, env: &TypeEnv) -> Option<(&'static str, &'static Group)> {
    if matches!(t, Ty::Tensor(..)) {
        return stdlib().types.get_key_value("Tensor").map(|(k, g)| (k.as_str(), g));
    }
    methods_of(t, env).map(|(n, g, _)| (n, g))
}

/// O nome com que se fala de `e`.
fn first_name(e: &Expr) -> String {
    match e {
        Expr::Ident(n, _) => n.to_string(),
        Expr::Field { name, .. } => format!(".{name}"),
        Expr::Index { .. } => "[…]".into(),
        Expr::Call { callee, .. } => format!("{}(…)", first_name(callee)),
        _ => "…".into(),
    }
}
