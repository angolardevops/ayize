//! Os tipos nos padrões (AEP-0055): o que falta a um `match`, o padrão que nunca casa, e o tipo de cada
//! nome que um padrão liga.

use crate::check::{conflict, reliable, solid, TypeEnv};
use crate::ty::{display_ty, Ty};
use ayize_parser::ast::{MatchArm, Pattern};
use ayize_parser::cover::{self, Con, Space};
use ayize_parser::name::Name;

struct Types<'a>(&'a TypeEnv);

impl Space for Types<'_> {
    type Ty = Ty;
    fn unknown(&self) -> Ty {
        Ty::Dyn
    }
    fn optional(&self, t: &Ty) -> Option<Ty> {
        match t {
            Ty::Optional(t) => Some((**t).clone()),
            _ => None,
        }
    }
    fn list(&self, t: &Ty) -> Option<Ty> {
        match t {
            Ty::List(t) => Some((**t).clone()),
            _ => None,
        }
    }
    fn cons(&self, t: &Ty) -> Option<Vec<(Con, Vec<Ty>)>> {
        let ctor = |n: &str, ts: Vec<Ty>| (Con::Ctor(n.to_string(), ts.len()), ts);
        match t {
            Ty::Bool => Some(vec![(Con::Bool(true), vec![]), (Con::Bool(false), vec![])]),
            Ty::Tuple(ts) if !ts.is_empty() => Some(vec![(Con::Tuple(ts.len()), ts.clone())]),
            Ty::Result(o, e) => Some(vec![ctor("Ok", vec![(**o).clone()]), ctor("Err", vec![(**e).clone()])]),
            Ty::Named(n) => match (self.0.enum_of(t), self.0.struct_of(t)) {
                (Some((_, vs)), _) => Some(vs.iter().map(|(v, a)| ctor(v, self.0.variant_fields(n, v, *a))).collect()),
                (_, Some((n, info))) => {
                    let (names, ts) = info.fields.iter().cloned().unzip();
                    Some(vec![(Con::Struct(n.to_string(), names), ts)])
                }
                _ => None,
            },
            _ => None,
        }
    }
    fn fields(&self, name: &str) -> Option<Vec<String>> {
        let (_, info) = self.0.struct_of(&Ty::Named(name.to_string()))?;
        Some(info.fields.iter().map(|(f, _)| f.clone()).collect())
    }
}

/// O que os braços não cobrem num valor de tipo `t`. Um tipo que não se conhece não dá aviso.
pub fn missing(t: &Ty, arms: &[MatchArm], env: &TypeEnv) -> Vec<String> {
    let known = match t {
        Ty::Optional(t) => solid(t, env) || matches!(**t, Ty::Result(..)),
        Ty::Result(..) => true,
        t => solid(t, env),
    };
    // Outros tipos não têm padrões próprios: só `_` ou um nome os cobre.
    if !known {
        return Vec::new();
    }
    let ps: Vec<&Pattern> = arms.iter().filter(|a| a.guard.is_none()).map(|a| &a.pattern).collect();
    let mut out = cover::missing(&Types(env), t, &ps);
    // Um valor diferente de todos os que os padrões nomeiam.
    out.iter_mut().filter(|w| *w == "_").for_each(|w| *w = "any other value".to_string());
    out
}

/// O tipo do que chega aos braços depois de `arm`: passado um `nil`, um `?T` é um `T`.
pub(crate) fn after(arm: &MatchArm, t: Ty) -> Ty {
    match t {
        Ty::Optional(some) if arm.guard.is_none() && takes_nil(&arm.pattern) => *some,
        t => t,
    }
}

/// `Vazio`, `Circulo(_)`, `Rect(_, _)`.
fn show_variant(name: &str, arity: usize) -> String {
    if arity == 0 { name.to_string() } else { format!("{name}({})", vec!["_"; arity].join(", ")) }
}

/// Porque é que `p` nunca casa com um valor de tipo `t` (E0515), se é certo. `loose`: fora de um `match`,
/// em que um padrão de tuplo também desfaz uma lista.
pub fn never(p: &Pattern, t: &Ty, env: &TypeEnv, loose: bool) -> Option<String> {
    let all = |ps: &[Pattern], ts: &[Ty]| ps.iter().zip(ts).find_map(|(p, t)| never(p, t, env, loose));
    let wrong = || Some(format!("the pattern `{p}` never matches a value of type {}", display_ty(t)));
    match (p, t) {
        (Pattern::Wildcard | Pattern::Binding(_) | Pattern::Nil, _) => None,
        (Pattern::Or(ps), _) => ps.iter().find_map(|p| never(p, t, env, loose)),
        (_, Ty::Optional(t)) => never(p, t, env, loose),
        (Pattern::Ctor(n, ps), Ty::Named(_)) => match env.enum_of(t) {
            Some((ename, variants)) => match variants.iter().find(|(v, _)| v == n) {
                None => Some(format!(
                    "`{n}` is not a variant of enum `{ename}`, so this arm never matches (variants: {})",
                    variants.iter().map(|(v, a)| show_variant(v, *a)).collect::<Vec<_>>().join(", ")
                )),
                Some((_, arity)) if *arity != ps.len() => Some(format!(
                    "variant `{n}` of enum `{ename}` has {arity} field(s), but the pattern has {}, so this arm never matches (use `{}`)",
                    ps.len(),
                    show_variant(n, *arity)
                )),
                Some(_) => all(ps, &env.variant_fields(ename, n, ps.len())),
            },
            None if env.is_nominal(t) => wrong(),
            None => None,
        },
        (Pattern::Ctor(n, ps), Ty::Result(..)) if !matches!(n.as_str(), "Ok" | "Err") || ps.len() != 1 => wrong(),
        (Pattern::Ctor(n, ps), Ty::Result(ok, err)) => never(&ps[0], if n == "Ok" { ok } else { err }, env, loose),
        (Pattern::Tuple(ps), Ty::Tuple(ts)) if ps.len() == ts.len() => all(ps, ts),
        (Pattern::Tuple(_), Ty::List(_)) if loose => None,
        (Pattern::List { before, after, .. }, Ty::List(e)) => {
            before.iter().chain(after).find_map(|p| never(p, e, env, loose))
        }
        (Pattern::Struct { name, fields, .. }, Ty::Named(n)) if name == n => {
            let (_, info) = env.struct_of(t)?;
            fields.iter().find_map(|(f, p)| {
                let (_, t) = info.fields.iter().find(|(k, _)| k == f)?;
                never(p, t, env, loose)
            })
        }
        // Um struct que não existe é E0617.
        (Pattern::Struct { name, .. }, _) if env.struct_of(&Ty::Named(name.clone())).is_none() => None,
        // `match x { 0 => … }` com um `float`: um padrão não tem literais decimais.
        (Pattern::Int(_), Ty::Int | Ty::Float | Ty::Decimal) | (Pattern::Bool(_), Ty::Bool) => None,
        // Um literal fora do alcance do tipo não casa.
        (Pattern::Int(n), Ty::Num(k)) if !k.is_int() || k.fits((*n).into()) => None,
        (Pattern::Str(_), Ty::Str | Ty::Char) => None,
        _ if solid(t, env) || matches!(t, Ty::Result(..)) => wrong(),
        _ => None,
    }
}

/// O tipo de cada nome que `p` liga num valor de tipo `t`, pela ordem de [`Pattern::names`]. `Err` é o
/// nome que duas alternativas ligam com tipos diferentes (E0625).
pub fn bindings(p: &Pattern, t: &Ty, env: &TypeEnv) -> Result<Vec<(Name, Ty)>, String> {
    let mut out = Vec::new();
    bind(p, t, env, &mut out)?;
    Ok(out)
}

fn bind(p: &Pattern, t: &Ty, env: &TypeEnv, out: &mut Vec<(Name, Ty)>) -> Result<(), String> {
    let t = env.peel(t);
    let at = |ts: &[Ty], i: usize| ts.get(i).map_or(Ty::Dyn, |t| reliable(t, env));
    match p {
        Pattern::Binding(n) => out.push((*n, t.clone())),
        Pattern::Tuple(ps) => {
            let each = |i| match t {
                Ty::Tuple(ts) if ts.len() == ps.len() => at(ts, i),
                Ty::Unknown(_) => t.clone(),
                _ => Ty::Dyn,
            };
            for (i, p) in ps.iter().enumerate() {
                bind(p, &each(i), env, out)?;
            }
        }
        Pattern::Ctor(n, ps) => {
            let ts = match t {
                Ty::Result(ok, _) if n == "Ok" => vec![(**ok).clone()],
                Ty::Result(_, err) if n == "Err" => vec![(**err).clone()],
                t => env.enum_of(t).map_or(vec![], |(e, _)| env.variant_fields(e, n, ps.len())),
            };
            for (i, p) in ps.iter().enumerate() {
                bind(p, &at(&ts, i), env, out)?;
            }
        }
        Pattern::List { before, rest, after } => {
            let e = match t {
                Ty::List(e) => reliable(e, env),
                _ => Ty::Dyn,
            };
            for p in before {
                bind(p, &e, env, out)?;
            }
            out.extend(rest.iter().flatten().map(|n| (*n, Ty::List(Box::new(e.clone())))));
            for p in after {
                bind(p, &e, env, out)?;
            }
        }
        Pattern::Struct { name, fields, .. } => {
            let nominal = Ty::Named(name.clone());
            let info = env.struct_of(&nominal).map(|(_, i)| &i.fields);
            for (f, p) in fields {
                let t = info.and_then(|fs| fs.iter().find(|(k, _)| k == f)).map_or(Ty::Dyn, |(_, t)| reliable(t, env));
                bind(p, &t, env, out)?;
            }
        }
        Pattern::Or(ps) => {
            let mut all: Vec<(Name, Ty)> = Vec::new();
            for (i, p) in ps.iter().enumerate() {
                for (n, t) in bindings(p, t, env)? {
                    match all.iter_mut().find(|(m, _)| *m == n) {
                        Some((_, u)) if *u == t => {}
                        Some((_, u)) if conflict(u, &t, env) && conflict(&t, u, env) => {
                            return Err(format!(
                                "the alternatives of `{}` bind `{n}` with different types ({} and {})",
                                Pattern::Or(ps.clone()),
                                display_ty(u),
                                display_ty(&t)
                            ));
                        }
                        Some((_, u)) => *u = u.joined(&t),
                        None if i == 0 => all.push((n, t)),
                        None => {}
                    }
                }
            }
            out.extend(all);
        }
        _ => {}
    }
    Ok(())
}

/// `true` se um braço com este padrão já apanhou o `nil`.
pub fn takes_nil(p: &Pattern) -> bool {
    match p {
        Pattern::Nil => true,
        Pattern::Or(ps) => ps.iter().any(takes_nil),
        _ => false,
    }
}
