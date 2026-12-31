//! As chamadas à biblioteca, verificadas contra as assinaturas de `ayize_parser::stdlib` (AEP-0043, F3).
//!
//! Quando o resultado pode ser de mais de um tipo (`T | U`), quem o guarda numa variável tem de dizer qual espera.

use crate::check::{propagable, ty_of_annotation, TypeEnv};
use crate::infer::{Infer, LambdaRet, TypeError};
use crate::ty::{display_ty, generic_object, NumKind, Ty, Why, OPEN};
use ayize_parser::ast::{CallArg, Expr, Type};
use ayize_parser::stdlib::{place, stdlib, Group, Sig};
use std::collections::HashMap;

/// O que cada parâmetro de tipo é nesta chamada.
type Bound = HashMap<String, Ty>;

/// O tipo de uma assinatura. Um parâmetro de tipo fica `Named`.
fn lower(t: &Type) -> Ty {
    let b = |t: &Type| Box::new(lower(t));
    match t {
        Type::Applied(n, ts) if n == "Result" && ts.len() == 2 => Ty::Result(b(&ts[0]), b(&ts[1])),
        Type::Applied(n, ts) if n == "map" && ts.len() == 2 => Ty::Dict(Box::new(Ty::Str), b(&ts[1])),
        Type::List(t) => Ty::List(b(t)),
        Type::Set(t) => Ty::Set(b(t)),
        Type::Applied(n, ts) => {
            generic_object(n, &ts.iter().map(lower).collect::<Vec<_>>()).unwrap_or_else(|| ty_of_annotation(t))
        }
        Type::Chan(t) => Ty::Chan(b(t)),
        Type::Optional(t) => Ty::Optional(b(t)),
        Type::Tuple(ts) => Ty::Tuple(ts.iter().map(lower).collect()),
        Type::Func(ps, r) => {
            Ty::Func(ps.iter().map(lower).collect(), Box::new(r.as_deref().map_or(Ty::Tuple(vec![]), lower)))
        }
        t => ty_of_annotation(t),
    }
}

/// `t` com cada parâmetro de tipo trocado pelo que é (por saber, se nada o disse). Um tipo que o programa declara
/// com o nome de um da biblioteca não é o dela.
fn instantiate(t: &Ty, generics: &[&[String]], bound: &Bound, env: &TypeEnv) -> Ty {
    match t {
        Ty::Named(n) => match bound.get(n) {
            Some(t) => t.clone(),
            None if generics.iter().any(|g| g.contains(n)) => OPEN,
            None if env.is_declared(n) => Ty::Dyn,
            None => t.clone(),
        },
        Ty::Obj(n, _) if env.is_declared(n) => Ty::Dyn,
        t => t.map(&mut |t| instantiate(t, generics, bound, env)),
    }
}

/// Descobre os parâmetros de tipo da função pelo argumento. Dois tipos diferentes para o mesmo não dão nenhum.
fn bind(pat: &Ty, found: &Ty, generics: &[String], bound: &mut Bound) {
    match (pat, found) {
        (Ty::Named(n), f) if generics.contains(n) => {
            let t = bound.get(n).unwrap_or(&OPEN).joined(f);
            bound.insert(n.clone(), t);
        }
        (Ty::Optional(p), Ty::Optional(f)) => bind(p, f, generics, bound),
        (Ty::Optional(p), f) => bind(p, f, generics, bound),
        (Ty::List(p), Ty::List(f)) | (Ty::Set(p), Ty::Set(f)) | (Ty::Chan(p), Ty::Chan(f)) | (Ty::Obj(_, p), Ty::Obj(_, f)) => {
            bind(p, f, generics, bound)
        }
        (Ty::Dict(_, p), Ty::Dict(_, f)) => bind(p, f, generics, bound),
        (Ty::Result(p, q), Ty::Result(f, g)) => {
            bind(p, f, generics, bound);
            bind(q, g, generics, bound);
        }
        (Ty::Tuple(ps), Ty::Tuple(fs)) if ps.len() == fs.len() => {
            ps.iter().zip(fs).for_each(|(p, f)| bind(p, f, generics, bound));
        }
        (Ty::Func(ps, p), Ty::Func(fs, f)) => {
            if ps.len() == fs.len() {
                ps.iter().zip(fs).for_each(|(p, f)| bind(p, f, generics, bound));
            }
            bind(p, f, generics, bound)
        }
        _ => {}
    }
}

/// Os métodos de um valor de tipo `t`: o nome do tipo na biblioteca, e o que são os seus parâmetros.
pub(crate) fn methods_of(t: &Ty, env: &TypeEnv) -> Option<(&'static str, &'static Group, Bound)> {
    const DYN: Ty = Ty::Dyn;
    let (name, params): (_, Vec<&Ty>) = match t {
        Ty::List(t) => ("list", vec![t]),
        Ty::Set(t) => ("set", vec![t]),
        Ty::Dict(k, v) => ("map", vec![k, v]),
        Ty::Result(t, e) => ("Result", vec![t, e]),
        Ty::Obj(n, t) if !env.is_declared(n) => (*n, vec![t]),
        Ty::Str | Ty::Char => ("string", vec![]),
        Ty::Decimal => ("decimal", vec![]),
        Ty::Float | Ty::Num(NumKind::F32) => ("float", vec![]),
        Ty::Tuple(ts) if !ts.is_empty() => ("tuple", vec![]),
        Ty::Named(n) if n == "bytes" || env.is_native(n) => (n.as_str(), vec![]),
        _ => return None,
    };
    let (name, group) = stdlib().types.get_key_value(name)?;
    // `Iter`, escrito sem dizer de quê.
    let params = if params.is_empty() { vec![&DYN; group.generics.len()] } else { params };
    let bound = group.generics.iter().cloned().zip(params.into_iter().cloned()).collect();
    Some((name, group, bound))
}

/// Uma chamada que nenhuma assinatura aceita.
enum Reject {
    /// O número de argumentos, ou um nome que não existe.
    Shape(String),
    Type(TypeError),
}

/// Uma chamada à biblioteca.
struct Call<'a> {
    /// O nome para as mensagens: `fs.exists`, `list.push`.
    label: String,
    outer: &'a [String],
    bound: Bound,
    args: &'a [CallArg],
}

impl Infer {
    /// O módulo da biblioteca que `e` nomeia: `fs`, `time.Duration`.
    pub(crate) fn module_of(e: &Expr, env: &TypeEnv) -> Option<(&'static str, &'static Group)> {
        let path = match e {
            Expr::Ident(n, _) => env.module(n)?.to_string(),
            Expr::Field { base, name } => format!("{}.{name}", Self::module_of(base, env)?.0),
            _ => return None,
        };
        stdlib().modules.get_key_value(path.as_str()).map(|(k, g)| (k.as_str(), g))
    }

    /// `base.name(args)`, se `base` é um módulo ou um valor da biblioteca. Verifica também os argumentos.
    pub(crate) fn native_method(
        &mut self,
        base: &Expr,
        found: &Ty,
        name: &str,
        args: &[CallArg],
        env: &TypeEnv,
    ) -> Result<Option<Ty>, TypeError> {
        let module = Self::module_of(base, env);
        let (owner, group, bound) = match module {
            Some((m, g)) => (m, g, Bound::new()),
            None => match methods_of(found, env) {
                Some(x) => x,
                None => return Ok(None),
            },
        };
        let Some(sigs) = group.fns.get(name) else {
            return match module {
                Some(_) => self.native_field(base, found, name, env).map(|_| None),
                None => Err(TypeError::Coded { code: "E0542", msg: format!("{owner} has no method `{name}`") }),
            };
        };
        if module.is_none() && (env.is_watched(base) || env.observing()) {
            self.learn_from(base, found, sigs, group, args, env);
        }
        let call = Call { label: format!("{owner}.{name}"), outer: &group.generics, bound, args };
        let t = self.native_call(sigs, call, env)?;
        // A média de uma lista é do tipo dos elementos, o que a assinatura não sabe dizer.
        Ok(Some(match (found, name) {
            (Ty::List(e), "mean") if !e.is_open() => Ty::Optional(Box::new(if **e == Ty::Decimal { Ty::Decimal } else { Ty::Float })),
            _ => t,
        }))
    }

    /// `xs.push(1)` diz que `xs` é uma `list<int>`.
    fn learn_from(&mut self, base: &Expr, found: &Ty, sigs: &[Sig], group: &Group, args: &[CallArg], env: &TypeEnv) {
        // O dos valores de um mapa, ou o dos elementos.
        let ([sig], Some(t)) = (sigs, group.generics.last()) else { return };
        let mut bound = Bound::new();
        for (a, p) in args.iter().zip(&sig.params) {
            let ([ty], CallArg::Positional(e)) = (&p.types[..], a) else { continue };
            let mark = self.lambdas.len();
            if let Ok(f) = self.check_expr(e, env) {
                bind(&lower(ty), &self.zonk(&f), std::slice::from_ref(t), &mut bound);
            }
            self.lambdas.truncate(mark);
        }
        let Some(elem) = bound.remove(t) else { return };
        let elem = Box::new(elem);
        match found {
            Ty::List(_) => env.saw_use(base, Ty::List(elem)),
            Ty::Set(_) => env.saw_use(base, Ty::Set(elem)),
            Ty::Dict(k, _) => env.saw_use(base, Ty::Dict(k.clone(), elem)),
            _ => {}
        }
    }

    /// `print(x)`: uma função global, se o programa não tiver outra com esse nome.
    pub(crate) fn builtin_call(&mut self, name: &str, args: &[CallArg], env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        let Some(sigs) = env.builtin(name) else { return Ok(None) };
        let call = Call { label: name.to_string(), outer: &[], bound: Bound::new(), args };
        self.native_call(sigs, call, env).map(Some)
    }

    /// `base.name` sem chamada: uma constante de um módulo, ou um campo de um struct da biblioteca.
    pub(crate) fn native_field(&self, base: &Expr, found: &Ty, name: &str, env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        if let Some((module, group)) = Self::module_of(base, env) {
            let inner = || stdlib().modules.contains_key(format!("{module}.{name}").as_str());
            return match group.lets.get(name) {
                Some(c) => Ok(Some(lower(&c.ty))),
                None if group.fns.contains_key(name) || inner() => Ok(None),
                None => Err(TypeError::Coded { code: "E0544", msg: format!("module `{module}` has no member `{name}`") }),
            };
        }
        let Some((owner, group, _)) = methods_of(found, env) else { return Ok(None) };
        match group.lets.get(name) {
            Some(c) => Ok(Some(instantiate(&lower(&c.ty), &[], &Bound::new(), env))),
            None if group.lets.is_empty() => Ok(None),
            None => Err(TypeError::Coded {
                code: "E0541",
                msg: format!(
                    "struct `{owner}` has no field `{name}` (fields: {})",
                    group.lets.keys().map(String::as_str).collect::<Vec<_>>().join(", ")
                ),
            }),
        }
    }

    fn native_call(&mut self, sigs: &[Sig], call: Call<'_>, env: &TypeEnv) -> Result<Ty, TypeError> {
        // Cada tentativa volta a encontrar os lambdas dos argumentos. Ficam os da forma que serviu, porque
        // são os que sabem o tipo dos parâmetros.
        let mark = self.lambdas.len();
        let (mut rejects, mut rets, mut bodies) = (Vec::new(), Vec::new(), None);
        for sig in sigs {
            let r = self.try_sig(sig, &call, env);
            let found = self.lambdas.split_off(mark);
            match r {
                Ok(t) => {
                    rets.push(t);
                    bodies.get_or_insert(found);
                }
                Err(r) => rejects.push(r),
            }
        }
        let open = if rets.len() < 2 { None } else { self.first_open(call.args, env)? };
        self.lambdas.truncate(mark);
        match bodies {
            Some(mut found) => {
                if rets.len() > 1 {
                    // Outra forma pode aceitar o que o lambda devolve.
                    found.iter_mut().for_each(|l| l.ret = l.ret.take().filter(|r| !matches!(r, LambdaRet::Expected(_))));
                }
                self.lambdas.append(&mut found);
            }
            // A chamada já é um erro; os corpos verificam-se na mesma.
            None => _ = self.check_args(call.args, env),
        }
        if let Some((first, rest)) = rets.split_first() {
            // Várias formas servem: a primeira é a mais precisa, mas só conta se os argumentos a escolhem.
            return Ok(match open {
                Some(t) if rest.iter().any(|t| t != first) => t,
                _ => first.clone(),
            });
        }
        let recorded = self.lambdas.len();
        // De várias formas, conta o erro da que tem o número de argumentos certo, se for só uma.
        let shaped = rejects.iter().filter(|r| matches!(r, Reject::Type(_))).count();
        if shaped > 1 || shaped == 0 && sigs.len() > 1 {
            let forms: Vec<&str> = sigs.iter().map(|s| s.text.as_str()).collect();
            let found: Vec<String> = call
                .args
                .iter()
                .map(|a| self.check_expr(a.expr(), env).map(|t| display_ty(&self.zonk(&t))))
                .collect::<Result<_, _>>()?;
            self.lambdas.truncate(recorded);
            let msg = format!("`{}` does not accept ({}); it is: {}", call.label, found.join(", "), forms.join(" or "));
            return Err(TypeError::Annotated { msg });
        }
        rejects.sort_by_key(|r| matches!(r, Reject::Shape(_)));
        match rejects.into_iter().next() {
            Some(Reject::Type(e)) => Err(e),
            Some(Reject::Shape(msg)) => Err(TypeError::Coded { code: "E0581", msg }),
            None => Ok(Ty::Dyn),
        }
    }

    /// O que não deixa escolher entre várias formas: um argumento `dyn`, ou por saber.
    fn first_open(&mut self, args: &[CallArg], env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        fn open(t: &Ty, env: &TypeEnv) -> Option<Ty> {
            match t {
                Ty::Func(..) => None,
                Ty::Unknown(_) => Some(t.clone()),
                t if propagable(t, env) => t.parts().into_iter().find_map(|t| open(t, env)),
                _ => Some(Ty::Dyn),
            }
        }
        for a in args {
            let t = self.check_expr(a.expr(), env)?;
            if let Some(t) = open(&self.zonk(&t), env) {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }

    /// O tipo do resultado, se `sig` aceita a chamada.
    fn try_sig(&mut self, sig: &Sig, call: &Call<'_>, env: &TypeEnv) -> Result<Ty, Reject> {
        let names: Vec<Option<&str>> = call
            .args
            .iter()
            .map(|a| match a {
                CallArg::Positional(_) => None,
                CallArg::Named(n, _) => Some(n.as_str()),
            })
            .collect();
        let placed = match place(&call.label, sig, &names) {
            Ok(p) => p,
            Err(m) => {
                // Quem passa uma função a `sort`/`max` quer ordenar por uma chave: há um método para isso.
                let sorts = ["list.sort", "list.sort_desc", "list.min", "list.max"].contains(&call.label.as_str());
                let by_key = sorts && matches!(call.args, [a] if matches!(a.expr(), Expr::Lambda { .. }));
                let hint = if by_key { " — to order by a key, use `sort_by(f)`" } else { "" };
                return Err(Reject::Shape(format!("{m}{hint}")));
            }
        };
        let start = self.lambdas.len();
        let mut bound = call.bound.clone();
        let generics = [call.outer, &sig.generics[..]];
        let mut order: Vec<_> = call.args.iter().zip(placed).enumerate().collect();
        // Os lambdas ficam para o fim: o tipo dos seus parâmetros pode vir de outro argumento (o `init` de `reduce`).
        order.sort_by_key(|(_, (a, _))| matches!(a.expr(), Expr::Lambda { .. }));
        for (i, (arg, param)) in order {
            let e = arg.expr();
            let mark = self.lambdas.len();
            let found = match e {
                // `accepts` volta a ele já com o tipo dos parâmetros.
                Expr::Lambda { params, .. } if env.trusts_all() => Ty::Func(vec![OPEN; params.len()], Box::new(OPEN)),
                e => self.check_expr(e, env).map_err(Reject::Type)?,
            };
            let mut untyped = self.lambdas.split_off(mark);
            let found = self.zonk(&found);
            let mut refused = None;
            let fits = param.types.iter().any(|t| {
                let pat = lower(t);
                match self.accepts(t, &pat, e, &found, &generics, &bound, env) {
                    Ok(()) => {
                        if self.lambdas.len() == mark {
                            self.lambdas.append(&mut untyped); // `function` não diz nada sobre eles
                        }
                        // O que um lambda devolve só se sabe com os tipos dos seus parâmetros.
                        let kept = self.lambdas.len();
                        let typed = match e {
                            Expr::Lambda { .. } => self.expr_for(Some(&instantiate(&pat, &generics, &bound, env)), e, env).ok(),
                            _ => None,
                        };
                        self.lambdas.truncate(kept);
                        bind(&pat, typed.as_ref().unwrap_or(&found), &sig.generics, &mut bound);
                        true
                    }
                    Err(err) => {
                        self.lambdas.truncate(mark);
                        refused.get_or_insert((instantiate(&pat, &generics, &bound, env), err));
                        false
                    }
                }
            });
            if let Some((full, err)) = refused.filter(|_| !fits) {
                // `xs.push(300)` numa `list<u8>` diz mais do que os tipos.
                let TypeError::Mismatch { found: inner, .. } = err else { return Err(Reject::Type(err)) };
                let own_elem = param.types.len() == 1 && matches!(&param.types[0], Type::Named(n) if call.outer.contains(n));
                let msg = if own_elem {
                    format!(
                        "`{}`: the elements are {}, but this is {} (for mixed elements declare `{}`)",
                        call.label.rsplit('.').next().unwrap_or(&call.label),
                        display_ty(&full),
                        display_ty(&found),
                        if call.label.starts_with("set") { "set<dyn>" } else { "list<dyn>" }
                    )
                } else {
                    let want: Vec<String> = match &param.types[..] {
                        [_] => vec![display_ty(&full)],
                        ts => ts.iter().map(|t| shown(t, &generics, &bound, env)).collect(),
                    };
                    format!(
                        "argument {} of `{}` expects {}, found {}",
                        i + 1,
                        call.label,
                        want.join(" or "),
                        crate::check::describe_found(&full, &inner, e)
                    )
                };
                return Err(Reject::Type(TypeError::Annotated { msg }));
            }
        }
        // Na pureza, um lambda não pode ter visto um tipo que afinal é outro: em `xs.reduce(f, p)`, o acumulador
        // só é do tipo de `p` se `f` o devolver. Repete-se até os tipos não mudarem.
        let lambdas = call.args.iter().any(|a| matches!(a.expr(), Expr::Lambda { .. }));
        if env.trusts_all() && lambdas && sig.generics.iter().any(|n| bound.get(n) != call.bound.get(n)) {
            self.lambdas.truncate(start);
            bound.values_mut().filter(|t| t.depth() > crate::check::MAX_DEPTH).for_each(|t| *t = Ty::Dyn);
            let again = Call { label: call.label.clone(), outer: call.outer, bound, args: call.args };
            return self.try_sig(sig, &again, env);
        }
        let mut rets = sig.ret.iter().map(|t| trusted(&instantiate(&lower(t), &generics, &bound, env), env));
        let first = rets.next().unwrap_or(Ty::Tuple(vec![]));
        Ok(rets.fold(first, |a, b| match a.joined(&b) {
            Ty::Unknown(Why::Mixed) => Ty::Unknown(Why::Either),
            t => t,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn accepts(
        &mut self,
        t: &Type,
        pat: &Ty,
        e: &Expr,
        found: &Ty,
        generics: &[&[String]],
        bound: &Bound,
        env: &TypeEnv,
    ) -> Result<(), TypeError> {
        let mismatch = |expected: Ty| Err(TypeError::Mismatch { expected, found: found.clone() });
        match t {
            // Sem um tipo próprio no verificador: qualquer tuplo, qualquer função.
            Type::Named(n) if n == "tuple" || n == "function" => {
                let ok = match found {
                    Ty::Tuple(ts) => n == "tuple" && !ts.is_empty(),
                    Ty::Func(..) => n == "function",
                    f => !propagable(f, env),
                };
                return if ok { Ok(()) } else { mismatch(Ty::Named(n.clone())) };
            }
            _ => {}
        }
        let want = instantiate(pat, generics, bound, env);
        // O `list<dyn>` de `len` aceita qualquer lista: não é um tipo que o programa tenha escrito.
        let was = std::mem::replace(&mut self.native, true);
        let r = self.fits(&want, e, env);
        self.native = was;
        r
    }
}

fn shown(t: &Type, generics: &[&[String]], bound: &Bound, env: &TypeEnv) -> String {
    match t {
        Type::Named(n) if n == "tuple" || n == "function" => n.clone(),
        t => display_ty(&instantiate(&lower(t), generics, bound, env)),
    }
}

/// O que se pode afirmar de um resultado. Um `?dyn` é um `dyn`, que também pode ser `nil`.
fn trusted(t: &Ty, env: &TypeEnv) -> Ty {
    match t {
        Ty::Optional(t) if **t == Ty::Dyn => Ty::Dyn,
        t => crate::check::reliable(&t.map(&mut |t| trusted(t, env)), env),
    }
}
