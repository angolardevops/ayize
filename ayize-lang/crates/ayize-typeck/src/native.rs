//! As chamadas à biblioteca, verificadas contra as assinaturas de `ayize_parser::stdlib` (AEP-0043, F3).
//!
//! O que uma assinatura não garante fica `Dyn`: uma união de tipos diferentes, e um `?T`, que precisa de
//! estreitamento em `if x != nil` para se usar como `T` (F4).

use crate::check::{propagable, ty_of_annotation, TypeEnv};
use crate::infer::{Infer, LambdaRet, TypeError};
use crate::ty::{display_ty, NumKind, Ty};
use ayize_parser::ast::{CallArg, Expr, Type};
use ayize_parser::stdlib::{place, stdlib, Group, Sig};
use std::collections::HashMap;

/// O que cada parâmetro de tipo é nesta chamada.
type Bound = HashMap<String, Ty>;

/// O tipo de uma assinatura. Um parâmetro de tipo fica `Named`; `Iter<T>` é o objecto `Iter`.
fn lower(t: &Type) -> Ty {
    let b = |t: &Type| Box::new(lower(t));
    match t {
        Type::Applied(n, ts) if n == "Result" && ts.len() == 2 => Ty::Result(b(&ts[0]), b(&ts[1])),
        Type::Applied(n, ts) if n == "map" && ts.len() == 2 => Ty::Dict(Box::new(Ty::Str), b(&ts[1])),
        Type::List(t) => Ty::List(b(t)),
        Type::Set(t) => Ty::Set(b(t)),
        Type::Chan(t) => Ty::Chan(b(t)),
        Type::Optional(t) => Ty::Optional(b(t)),
        Type::Tuple(ts) => Ty::Tuple(ts.iter().map(lower).collect()),
        Type::Func(ps, r) => {
            Ty::Func(ps.iter().map(lower).collect(), Box::new(r.as_deref().map_or(Ty::Tuple(vec![]), lower)))
        }
        t => ty_of_annotation(t),
    }
}

/// `t` com cada parâmetro de tipo trocado pelo que é (`Dyn` se não se sabe). Um tipo que o programa declara
/// com o nome de um da biblioteca não é o dela.
fn instantiate(t: &Ty, generics: &[&[String]], bound: &Bound, env: &TypeEnv) -> Ty {
    let go = |t: &Ty| instantiate(t, generics, bound, env);
    let b = |t: &Ty| Box::new(go(t));
    match t {
        Ty::Named(n) => match bound.get(n) {
            Some(t) => t.clone(),
            None if generics.iter().any(|g| g.contains(n)) || env.is_declared(n) => Ty::Dyn,
            None => t.clone(),
        },
        Ty::Chan(t) => Ty::Chan(b(t)),
        Ty::List(t) => Ty::List(b(t)),
        Ty::Set(t) => Ty::Set(b(t)),
        Ty::Optional(t) => Ty::Optional(b(t)),
        Ty::Dict(k, v) => Ty::Dict(b(k), b(v)),
        Ty::Result(x, e) => Ty::Result(b(x), b(e)),
        Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(go).collect()),
        Ty::Func(ps, r) => Ty::Func(ps.iter().map(go).collect(), b(r)),
        t => t.clone(),
    }
}

/// Descobre os parâmetros de tipo da função pelo argumento. Dois tipos diferentes para o mesmo dão `Dyn`.
fn bind(pat: &Ty, found: &Ty, generics: &[String], bound: &mut Bound) {
    match (pat, found) {
        (_, Ty::Dyn | Ty::Var(_)) => {}
        (Ty::Named(n), f) if generics.contains(n) => {
            let t = match bound.get(n) {
                Some(was) if was != f => Ty::Dyn,
                _ => f.clone(),
            };
            bound.insert(n.clone(), t);
        }
        (Ty::Optional(p), Ty::Optional(f)) => bind(p, f, generics, bound),
        (Ty::Optional(p), f) => bind(p, f, generics, bound),
        (Ty::List(p), Ty::List(f)) | (Ty::Set(p), Ty::Set(f)) | (Ty::Chan(p), Ty::Chan(f)) => bind(p, f, generics, bound),
        (Ty::Dict(_, p), Ty::Dict(_, f)) => bind(p, f, generics, bound),
        (Ty::Result(p, q), Ty::Result(f, g)) => {
            bind(p, f, generics, bound);
            bind(q, g, generics, bound);
        }
        (Ty::Tuple(ps), Ty::Tuple(fs)) if ps.len() == fs.len() => {
            ps.iter().zip(fs).for_each(|(p, f)| bind(p, f, generics, bound));
        }
        (Ty::Func(_, p), Ty::Func(_, f)) => bind(p, f, generics, bound),
        _ => {}
    }
}

/// Os métodos de um valor de tipo `t`: o nome do tipo na biblioteca, e o que são os seus parâmetros.
pub(crate) fn methods_of(t: &Ty, env: &TypeEnv) -> Option<(&'static str, &'static Group, Bound)> {
    let (name, params) = match t {
        Ty::List(t) => ("list", vec![t]),
        Ty::Set(t) => ("set", vec![t]),
        Ty::Dict(k, v) => ("map", vec![k, v]),
        Ty::Result(t, e) => ("Result", vec![t, e]),
        Ty::Str | Ty::Char => ("string", vec![]),
        Ty::Decimal => ("decimal", vec![]),
        Ty::Float | Ty::Num(NumKind::F32) => ("float", vec![]),
        Ty::Tuple(ts) if !ts.is_empty() => ("tuple", vec![]),
        Ty::Named(n) if n == "bytes" || env.is_native(n) => (n.as_str(), vec![]),
        _ => return None,
    };
    let (name, group) = stdlib().types.get_key_value(name)?;
    let bound = group.generics.iter().cloned().zip(params.into_iter().map(|t| (**t).clone())).collect();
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
    /// O contentor de um método, para as listas de tipo inferido.
    base: Option<&'a Expr>,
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
        let base = module.is_none().then_some(base);
        let call = Call { label: format!("{owner}.{name}"), base, outer: &group.generics, bound, args };
        self.native_call(sigs, call, env).map(Some)
    }

    /// `print(x)`: uma função global, se o programa não tiver outra com esse nome.
    pub(crate) fn builtin_call(&mut self, name: &str, args: &[CallArg], env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        let Some(sigs) = env.builtin(name) else { return Ok(None) };
        let call = Call { label: name.to_string(), base: None, outer: &[], bound: Bound::new(), args };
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
        let known = rets.len() < 2 || self.all_known(call.args, env)?;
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
            if known || rest.iter().all(|t| t == first) {
                return Ok(first.clone());
            }
            return Ok(Ty::Dyn);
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

    /// `true` se o tipo de cada argumento se conhece até ao fundo.
    fn all_known(&mut self, args: &[CallArg], env: &TypeEnv) -> Result<bool, TypeError> {
        fn known(t: &Ty, env: &TypeEnv) -> bool {
            match t {
                Ty::List(t) | Ty::Set(t) | Ty::Dict(_, t) => known(t, env),
                Ty::Tuple(ts) => ts.iter().all(|t| known(t, env)),
                Ty::Func(..) => true,
                t => propagable(t, env),
            }
        }
        for a in args {
            let t = self.check_expr(a.expr(), env)?;
            if !known(&self.zonk(&t), env) {
                return Ok(false);
            }
        }
        Ok(true)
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
        for (i, (arg, param)) in call.args.iter().zip(placed).enumerate() {
            let e = arg.expr();
            let mark = self.lambdas.len();
            let found = match e {
                // `accepts` volta a ele já com o tipo dos parâmetros.
                Expr::Lambda { params, .. } if env.trusts_all() => Ty::Func(vec![Ty::Dyn; params.len()], Box::new(Ty::Dyn)),
                e => self.check_expr(e, env).map_err(Reject::Type)?,
            };
            let mut untyped = self.lambdas.split_off(mark);
            let found = self.zonk(&found);
            let mut refused = None;
            let fits = param.types.iter().any(|t| {
                let pat = lower(t);
                match self.accepts(t, &pat, e, &found, call, &generics, &bound, env) {
                    Ok(()) => {
                        if self.lambdas.len() == mark {
                            self.lambdas.append(&mut untyped); // `function` não diz nada sobre eles
                        }
                        let seen = self.lambda_as(&instantiate(&pat, &generics, &bound, env), e, env);
                        bind(&pat, seen.as_ref().unwrap_or(&found), &sig.generics, &mut bound);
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
                        "`{}`: the elements are {}, but this is {} (for mixed elements declare `list<dyn>`)",
                        call.label.rsplit('.').next().unwrap_or(&call.label),
                        display_ty(&full),
                        display_ty(&found)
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
        // Um lambda escrito antes do argumento que diz o tipo de `A` ainda não o sabia.
        let late = |n: &&String| !call.bound.contains_key(*n) && bound.get(*n).is_some_and(|t| *t != Ty::Dyn);
        let lambdas = call.args.iter().any(|a| matches!(a.expr(), Expr::Lambda { .. }));
        if env.trusts_all() && lambdas && sig.generics.iter().any(|n| late(&n)) {
            self.lambdas.truncate(start);
            let again = Call { label: call.label.clone(), base: call.base, outer: call.outer, bound, args: call.args };
            return self.try_sig(sig, &again, env);
        }
        if let Some(loose) = self.loose_generics(sig, call, &generics, &bound, env) {
            // Volta a ligar os lambdas, já sem o tipo que não é certo.
            self.lambdas.truncate(start);
            let bound = call.bound.iter().chain(&loose).map(|(k, t)| (k.clone(), t.clone())).collect();
            let again = Call { label: call.label.clone(), base: call.base, outer: call.outer, bound, args: call.args };
            return self.try_sig(sig, &again, env);
        }
        let mut rets = sig.ret.iter().map(|t| trusted(&instantiate(&lower(t), &generics, &bound, env), env));
        let first = rets.next().unwrap_or(Ty::Dyn);
        Ok(if rets.all(|t| t == first) { first } else { Ty::Dyn })
    }

    /// Os parâmetros de tipo da função a que algum argumento dá outro tipo, ou um que não se conhece, quando
    /// se acredita em tudo: em `xs.reduce(f, p)`, o acumulador só é do tipo de `p` se `f` o devolver.
    fn loose_generics(&mut self, sig: &Sig, call: &Call<'_>, generics: &[&[String]], bound: &Bound, env: &TypeEnv) -> Option<Bound> {
        if !env.trusts_all() || sig.generics.is_empty() {
            return None;
        }
        let names: Vec<Option<&str>> =
            call.args.iter().map(|a| if let CallArg::Named(n, _) = a { Some(n.as_str()) } else { None }).collect();
        let mut loose = Bound::new();
        for (arg, param) in call.args.iter().zip(place(&call.label, sig, &names).ok()?) {
            for t in &param.types {
                let pat = lower(t);
                let want = instantiate(&pat, generics, bound, env);
                let found = match self.lambda_as(&want, arg.expr(), env) {
                    Some(t) => t,
                    None => {
                        let mark = self.lambdas.len();
                        let t = self.check_expr(arg.expr(), env).unwrap_or(Ty::Dyn);
                        self.lambdas.truncate(mark);
                        self.zonk(&t)
                    }
                };
                mismatched(&pat, &found, &sig.generics, bound, &mut loose);
            }
        }
        (!loose.is_empty()).then_some(loose)
    }

    #[allow(clippy::too_many_arguments)]
    fn accepts(
        &mut self,
        t: &Type,
        pat: &Ty,
        e: &Expr,
        found: &Ty,
        call: &Call<'_>,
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
        let mark = self.lambdas.len();
        let r = self.fits(&want, e, env);
        // Uma lista cujo tipo foi inferido ainda recebe um `float` entre os `int`: o runtime mistura-os.
        let inferred = matches!(call.base, Some(Expr::Ident(n, _)) if env.is_propagated(n));
        if r.is_err() && inferred && call.bound.values().any(|t| *t == Ty::Int) {
            let wide = call.bound.iter().map(|(k, t)| (k.clone(), if *t == Ty::Int { Ty::Float } else { t.clone() })).collect();
            let refused = self.lambdas.split_off(mark);
            if self.fits(&instantiate(pat, generics, &wide, env), e, env).is_ok() {
                return Ok(());
            }
            self.lambdas.truncate(mark);
            self.lambdas.extend(refused);
        }
        r
    }
}

fn shown(t: &Type, generics: &[&[String]], bound: &Bound, env: &TypeEnv) -> String {
    match t {
        Type::Named(n) if n == "tuple" || n == "function" => n.clone(),
        t => display_ty(&instantiate(&lower(t), generics, bound, env)),
    }
}

/// Junta a `loose` cada parâmetro de tipo de `pat` cujo tipo ligado não cobre o que está em `found`.
fn mismatched(pat: &Ty, found: &Ty, generics: &[String], bound: &Bound, loose: &mut Bound) {
    match (pat, found) {
        (Ty::Named(n), f) if generics.contains(n) => {
            if let Some(b) = bound.get(n).filter(|b| **b != Ty::Dyn && !crate::check::covers(b, f)) {
                let t = crate::check::join(b, f);
                loose.insert(n.clone(), t);
            }
        }
        (Ty::List(p), Ty::List(f)) | (Ty::Set(p), Ty::Set(f)) => mismatched(p, f, generics, bound, loose),
        (Ty::Optional(p), Ty::Optional(f)) => mismatched(p, f, generics, bound, loose),
        (Ty::Optional(p), f) => mismatched(p, f, generics, bound, loose),
        (Ty::Dict(_, p), Ty::Dict(_, f)) => mismatched(p, f, generics, bound, loose),
        (Ty::Tuple(ps), Ty::Tuple(fs)) if ps.len() == fs.len() => {
            ps.iter().zip(fs).for_each(|(p, f)| mismatched(p, f, generics, bound, loose));
        }
        (Ty::Func(_, p), Ty::Func(_, f)) => mismatched(p, f, generics, bound, loose),
        // De um valor desconhecido não sai nenhum tipo certo.
        (Ty::Dyn, _) => {}
        (p, Ty::Dyn) => {
            for n in generics {
                let has = p.map_named(&|m| (m == n).then_some(Ty::Dyn)) != *p;
                if has && bound.get(n).is_some_and(|b| *b != Ty::Dyn) {
                    loose.insert(n.clone(), Ty::Dyn);
                }
            }
        }
        _ => {}
    }
}

/// O que se pode afirmar de um resultado.
fn trusted(t: &Ty, env: &TypeEnv) -> Ty {
    match env.peel(t) {
        Ty::Result(t, e) => Ty::Result(Box::new(trusted(t, env)), Box::new(trusted(e, env))),
        t if propagable(t, env) => t.clone(),
        _ => Ty::Dyn,
    }
}
