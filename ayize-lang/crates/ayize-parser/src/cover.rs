//! Cobertura de um `match` (AEP-0055 §3): o que falta casar e que braços nunca correm.
//!
//! É o algoritmo de Maranget («Warnings for pattern matching», 2007) sobre matrizes de padrões. Os tipos
//! ficam de fora: quem chama diz, por [`Space`], que construtores tem cada um. O verificador responde com
//! os tipos que conhece; o lint W0007 responde que não conhece nenhum.

use crate::ast::Pattern;

/// Um construtor: a forma de um valor, sem o que ele tem dentro.
#[derive(Debug, Clone, PartialEq)]
pub enum Con {
    Bool(bool),
    Int(i64),
    Str(String),
    Nil,
    /// O valor de um `?T` que não é `nil`.
    Some,
    /// Uma variante de enum, `Ok` ou `Err`, com o nº de campos.
    Ctor(String, usize),
    Tuple(usize),
    /// Um struct, com os campos por ordem de declaração.
    Struct(String, Vec<String>),
    /// Uma lista com este tamanho; o maior de todos quer dizer «este ou mais».
    Len(usize),
}

/// O que quem chama sabe dos tipos.
pub trait Space {
    type Ty: Clone;
    /// O tipo de que não se sabe nada.
    fn unknown(&self) -> Self::Ty;
    /// `T`, se o tipo é `?T`.
    fn optional(&self, t: &Self::Ty) -> Option<Self::Ty>;
    /// O tipo dos elementos, se o tipo é uma lista.
    fn list(&self, t: &Self::Ty) -> Option<Self::Ty>;
    /// Todos os construtores do tipo, com os tipos dos campos. `None` se são infinitos ou não se sabe.
    fn cons(&self, t: &Self::Ty) -> Option<Vec<(Con, Vec<Self::Ty>)>>;
    /// Os campos do struct `name`, por ordem de declaração.
    fn fields(&self, name: &str) -> Option<Vec<String>>;
}

#[derive(Debug, Clone)]
enum P {
    Any,
    Con(Con, Vec<P>),
    Or(Vec<P>),
}

/// O problema é exponencial no pior caso; passado este nº de passos desiste-se, sem avisos.
const BUDGET: u32 = 200_000;
/// Mais do que isto não ajuda a ler o aviso.
const MAX_SHOWN: usize = 8;

struct Cover<'a, S: Space> {
    space: &'a S,
    /// Listas com este tamanho ou mais já não se distinguem.
    longest: usize,
    /// Os campos que os padrões mencionam, para um struct cuja declaração não se conhece.
    seen: Vec<(String, Vec<String>)>,
    steps: u32,
}

/// Exemplos do que `arms` não cobre num valor de tipo `t` (vazio = está tudo coberto). Os braços com
/// guarda não contam, porque podem não correr: quem chama deixa-os de fora.
pub fn missing<S: Space>(space: &S, t: &S::Ty, arms: &[&Pattern]) -> Vec<String> {
    let mut c = Cover::new(space, arms);
    let rows = arms.iter().map(|p| vec![c.lower(p, t)]).collect();
    match c.missing(rows, std::slice::from_ref(t)) {
        Some(ws) => ws.into_iter().filter_map(|mut w| w.pop()).collect(),
        None => Vec::new(),
    }
}

/// Os índices dos braços que nunca correm: os anteriores já casam tudo o que eles casam.
/// Cada braço é `(padrão, tem guarda)`.
pub fn unreachable<S: Space>(space: &S, arms: &[(&Pattern, bool)]) -> Vec<usize> {
    let mut c = Cover::new(space, &arms.iter().map(|(p, _)| *p).collect::<Vec<_>>());
    let t = space.unknown();
    let mut rows: Vec<Vec<P>> = Vec::new();
    let mut out = Vec::new();
    for (i, (p, guarded)) in arms.iter().enumerate() {
        let row = vec![c.lower(p, &t)];
        if c.useful(&rows, &row) == Some(false) {
            out.push(i);
        }
        if !guarded {
            rows.push(row);
        }
    }
    out
}

fn longest(p: &Pattern) -> usize {
    match p {
        Pattern::List { before, after, .. } => {
            (before.len() + after.len()).max(before.iter().chain(after).map(longest).max().unwrap_or(0))
        }
        Pattern::Ctor(_, ps) | Pattern::Tuple(ps) | Pattern::Or(ps) => ps.iter().map(longest).max().unwrap_or(0),
        Pattern::Struct { fields, .. } => fields.iter().map(|(_, p)| longest(p)).max().unwrap_or(0),
        _ => 0,
    }
}

/// Junta a `out` os campos que `p` menciona de cada struct.
fn fields_of(p: &Pattern, out: &mut Vec<(String, Vec<String>)>) {
    match p {
        Pattern::Ctor(_, ps) | Pattern::Tuple(ps) | Pattern::Or(ps) => ps.iter().for_each(|p| fields_of(p, out)),
        Pattern::List { before, after, .. } => before.iter().chain(after).for_each(|p| fields_of(p, out)),
        Pattern::Struct { name, fields, .. } => {
            let at = out.iter().position(|(n, _)| n == name).unwrap_or_else(|| {
                out.push((name.clone(), Vec::new()));
                out.len() - 1
            });
            for (f, p) in fields {
                if !out[at].1.contains(f) {
                    out[at].1.push(f.clone());
                }
                fields_of(p, out);
            }
        }
        _ => {}
    }
}

/// `row` sem alternativas na primeira coluna.
fn split(row: Vec<P>, out: &mut Vec<Vec<P>>) {
    match row.first() {
        Some(P::Or(ps)) => {
            for p in ps {
                let mut r = vec![p.clone()];
                r.extend_from_slice(&row[1..]);
                split(r, out);
            }
        }
        _ => out.push(row),
    }
}

fn arity(c: &Con) -> usize {
    match c {
        Con::Some => 1,
        Con::Ctor(_, n) | Con::Tuple(n) | Con::Len(n) => *n,
        Con::Struct(_, fs) => fs.len(),
        Con::Bool(_) | Con::Int(_) | Con::Str(_) | Con::Nil => 0,
    }
}

/// As linhas que casam com `con`, com os campos dele no lugar da primeira coluna.
fn specialize(rows: &[Vec<P>], con: &Con) -> Vec<Vec<P>> {
    rows.iter()
        .filter_map(|r| {
            let mut head = match &r[0] {
                P::Any => vec![P::Any; arity(con)],
                P::Con(c, args) if c == con => args.clone(),
                _ => return None,
            };
            head.extend_from_slice(&r[1..]);
            Some(head)
        })
        .collect()
}

/// As linhas que casam com qualquer construtor na primeira coluna, sem ela.
fn default(rows: &[Vec<P>]) -> Vec<Vec<P>> {
    rows.iter().filter(|r| matches!(r[0], P::Any)).map(|r| r[1..].to_vec()).collect()
}

impl<'a, S: Space> Cover<'a, S> {
    fn new(space: &'a S, arms: &[&Pattern]) -> Self {
        let mut seen = Vec::new();
        arms.iter().for_each(|p| fields_of(p, &mut seen));
        Cover { space, longest: arms.iter().map(|p| longest(p)).max().unwrap_or(0) + 1, seen, steps: 0 }
    }

    fn step(&mut self) -> Option<()> {
        self.steps += 1;
        (self.steps <= BUDGET).then_some(())
    }

    /// Os construtores do tipo, contando com os que valem para qualquer lista ou opcional.
    fn cons(&self, t: &S::Ty) -> Option<Vec<(Con, Vec<S::Ty>)>> {
        if let Some(inner) = self.space.optional(t) {
            return Some(vec![(Con::Nil, vec![]), (Con::Some, vec![inner])]);
        }
        if let Some(e) = self.space.list(t) {
            return Some((0..=self.longest).map(|n| (Con::Len(n), vec![e.clone(); n])).collect());
        }
        self.space.cons(t)
    }

    /// Os tipos dos campos de `con` num valor de tipo `t`.
    fn args(&self, t: &S::Ty, con: &Con) -> Vec<S::Ty> {
        self.cons(t)
            .and_then(|cs| cs.into_iter().find(|(c, _)| c == con))
            .map_or_else(|| vec![self.space.unknown(); arity(con)], |(_, ts)| ts)
    }

    fn build(&self, con: Con, ps: &[Pattern], t: &S::Ty) -> P {
        let ts = self.args(t, &con);
        P::Con(con, ps.iter().zip(&ts).map(|(p, t)| self.lower(p, t)).collect())
    }

    fn lower(&self, p: &Pattern, t: &S::Ty) -> P {
        if let Some(inner) = self.space.optional(t) {
            return match p {
                Pattern::Wildcard | Pattern::Binding(_) => P::Any,
                Pattern::Nil => P::Con(Con::Nil, vec![]),
                Pattern::Or(ps) => P::Or(ps.iter().map(|p| self.lower(p, t)).collect()),
                p => P::Con(Con::Some, vec![self.lower(p, &inner)]),
            };
        }
        match p {
            Pattern::Wildcard | Pattern::Binding(_) => P::Any,
            Pattern::Int(n) => P::Con(Con::Int(*n), vec![]),
            Pattern::Str(s) => P::Con(Con::Str(s.clone()), vec![]),
            Pattern::Bool(b) => P::Con(Con::Bool(*b), vec![]),
            Pattern::Nil => P::Con(Con::Nil, vec![]),
            Pattern::Or(ps) => P::Or(ps.iter().map(|p| self.lower(p, t)).collect()),
            Pattern::Tuple(ps) => self.build(Con::Tuple(ps.len()), ps, t),
            Pattern::Ctor(n, ps) => self.build(Con::Ctor(n.clone(), ps.len()), ps, t),
            Pattern::Struct { name, fields, .. } => {
                let order = self
                    .space
                    .fields(name)
                    .or_else(|| self.seen.iter().find(|(n, _)| n == name).map(|(_, fs)| fs.clone()))
                    .unwrap_or_default();
                let ps: Vec<Pattern> = order
                    .iter()
                    .map(|f| fields.iter().find(|(k, _)| k == f).map_or(Pattern::Wildcard, |(_, p)| p.clone()))
                    .collect();
                self.build(Con::Struct(name.clone(), order), &ps, t)
            }
            Pattern::List { before, rest, after } => {
                let e = self.space.list(t).unwrap_or_else(|| self.space.unknown());
                let one = |n: usize| {
                    let mut ps: Vec<P> = before.iter().map(|p| self.lower(p, &e)).collect();
                    ps.resize(n - after.len(), P::Any);
                    ps.extend(after.iter().map(|p| self.lower(p, &e)));
                    P::Con(Con::Len(n), ps)
                };
                let least = before.len() + after.len();
                match rest {
                    None => one(least),
                    // `[..]` casa qualquer lista, mas só listas: não é o mesmo que `_`.
                    Some(_) => P::Or((least..=self.longest).map(one).collect()),
                }
            }
        }
    }

    /// Exemplos de valores que nenhuma linha casa. `None` se passou do limite de passos.
    fn missing(&mut self, rows: Vec<Vec<P>>, ts: &[S::Ty]) -> Option<Vec<Vec<String>>> {
        self.step()?;
        let Some(t) = ts.first() else {
            return Some(if rows.is_empty() { vec![vec![]] } else { vec![] });
        };
        let mut flat = Vec::new();
        rows.into_iter().for_each(|r| split(r, &mut flat));
        let any = |ws: Vec<Vec<String>>| {
            ws.into_iter()
                .map(|mut w| {
                    w.insert(0, "_".to_string());
                    w
                })
                .collect::<Vec<_>>()
        };
        let cons = self.cons(t).filter(|_| flat.iter().any(|r| matches!(r[0], P::Con(..))));
        let Some(cons) = cons else {
            // Sem construtores à vista, ou infinitos: um valor diferente de todos serve de exemplo.
            return Some(any(self.missing(default(&flat), &ts[1..])?));
        };
        let mut out: Vec<Vec<String>> = Vec::new();
        for (con, mut args) in cons {
            let n = args.len();
            args.extend_from_slice(&ts[1..]);
            for mut w in self.missing(specialize(&flat, &con), &args)? {
                let tail = w.split_off(n);
                let mut full = vec![self.show(&con, w)];
                full.extend(tail);
                if !out.contains(&full) {
                    out.push(full);
                }
            }
            if out.len() >= MAX_SHOWN {
                break;
            }
        }
        out.truncate(MAX_SHOWN);
        Some(out)
    }

    fn show(&self, con: &Con, args: Vec<String>) -> String {
        let list = args.join(", ");
        match con {
            Con::Bool(b) => b.to_string(),
            Con::Int(n) => n.to_string(),
            Con::Str(s) => format!("{s:?}"),
            Con::Nil => "nil".to_string(),
            Con::Some => list,
            Con::Ctor(n, 0) => n.clone(),
            Con::Ctor(n, _) => format!("{n}({list})"),
            Con::Tuple(1) => format!("({list},)"),
            Con::Tuple(_) => format!("({list})"),
            Con::Len(n) if *n == self.longest => format!("[{list}, ..]"),
            Con::Len(_) => format!("[{list}]"),
            Con::Struct(n, fs) => {
                let mut shown: Vec<String> =
                    fs.iter().zip(&args).filter(|(_, a)| *a != "_").map(|(f, a)| format!("{f}: {a}")).collect();
                if shown.len() < fs.len() {
                    shown.push("..".to_string());
                }
                format!("{n} {{ {} }}", shown.join(", "))
            }
        }
    }

    /// Se `row` casa algum valor que `rows` não casam. `None` se passou do limite de passos.
    fn useful(&mut self, rows: &[Vec<P>], row: &[P]) -> Option<bool> {
        self.step()?;
        let Some(head) = row.first() else { return Some(rows.is_empty()) };
        let mut flat = Vec::new();
        rows.iter().for_each(|r| split(r.clone(), &mut flat));
        match head {
            P::Or(ps) => {
                for p in ps {
                    let mut r = vec![p.clone()];
                    r.extend_from_slice(&row[1..]);
                    if self.useful(&flat, &r)? {
                        return Some(true);
                    }
                }
                Some(false)
            }
            P::Con(c, args) => {
                let mut r = args.clone();
                r.extend_from_slice(&row[1..]);
                self.useful(&specialize(&flat, c), &r)
            }
            P::Any => self.useful(&default(&flat), &row[1..]),
        }
    }
}

/// O que se sabe sem tipos: nada.
pub struct Untyped;

impl Space for Untyped {
    type Ty = ();
    fn unknown(&self) {}
    fn optional(&self, _: &()) -> Option<()> {
        None
    }
    fn list(&self, _: &()) -> Option<()> {
        None
    }
    fn cons(&self, _: &()) -> Option<Vec<(Con, Vec<()>)>> {
        None
    }
    fn fields(&self, _: &str) -> Option<Vec<String>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    enum T {
        Bool,
        Opt(Box<T>),
        List(Box<T>),
        Pair(Box<T>, Box<T>),
        Unknown,
    }
    struct Small;
    impl Space for Small {
        type Ty = T;
        fn unknown(&self) -> T {
            T::Unknown
        }
        fn optional(&self, t: &T) -> Option<T> {
            if let T::Opt(t) = t { Some((**t).clone()) } else { None }
        }
        fn list(&self, t: &T) -> Option<T> {
            if let T::List(t) = t { Some((**t).clone()) } else { None }
        }
        fn cons(&self, t: &T) -> Option<Vec<(Con, Vec<T>)>> {
            match t {
                T::Bool => Some(vec![(Con::Bool(true), vec![]), (Con::Bool(false), vec![])]),
                T::Pair(a, b) => Some(vec![(Con::Tuple(2), vec![(**a).clone(), (**b).clone()])]),
                _ => None,
            }
        }
        fn fields(&self, _: &str) -> Option<Vec<String>> {
            None
        }
    }

    #[derive(Clone, Debug)]
    enum V {
        Nil,
        Bool(bool),
        Tuple(Vec<V>),
        List(Vec<V>),
    }

    /// Todos os valores do tipo, com listas até 4 elementos: mais do que qualquer padrão daqui distingue.
    fn values(t: &T) -> Vec<V> {
        match t {
            T::Bool => vec![V::Bool(true), V::Bool(false)],
            T::Opt(t) => std::iter::once(V::Nil).chain(values(t)).collect(),
            T::Pair(a, b) => {
                let bs = values(b);
                values(a).iter().flat_map(|a| bs.iter().map(|b| V::Tuple(vec![a.clone(), b.clone()]))).collect()
            }
            T::List(t) => {
                let mut all: Vec<Vec<V>> = vec![vec![]];
                let mut last = all.clone();
                for _ in 0..4 {
                    last = last.iter().flat_map(|xs| values(t).into_iter().map(|v| [xs.clone(), vec![v]].concat())).collect();
                    all.extend(last.clone());
                }
                all.into_iter().map(V::List).collect()
            }
            T::Unknown => vec![],
        }
    }

    fn casa(p: &Pattern, v: &V) -> bool {
        let all = |ps: &[Pattern], vs: &[V]| ps.len() == vs.len() && ps.iter().zip(vs).all(|(p, v)| casa(p, v));
        match (p, v) {
            (Pattern::Wildcard, _) | (Pattern::Nil, V::Nil) => true,
            (Pattern::Bool(a), V::Bool(b)) => a == b,
            (Pattern::Or(ps), v) => ps.iter().any(|p| casa(p, v)),
            (Pattern::Tuple(ps), V::Tuple(vs)) => all(ps, vs),
            (Pattern::List { before, rest, after }, V::List(vs)) => {
                let (b, a, n) = (before.len(), after.len(), vs.len());
                n >= a + b && (rest.is_some() || n == a + b) && all(before, &vs[..b]) && all(after, &vs[n - a..])
            }
            _ => false,
        }
    }

    /// Um gerador determinista (LCG).
    struct Rng(u64);
    impl Rng {
        fn upto(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
        fn pattern(&mut self, t: &T) -> Pattern {
            match (self.upto(6), t) {
                (0, _) => Pattern::Wildcard,
                (1, _) => Pattern::Or(vec![self.pattern(t), self.pattern(t)]),
                (2, T::Opt(_)) => Pattern::Nil,
                (_, T::Opt(t)) => self.pattern(t),
                (_, T::Bool) => Pattern::Bool(self.upto(2) == 0),
                (_, T::Pair(a, b)) => Pattern::Tuple(vec![self.pattern(a), self.pattern(b)]),
                (_, T::List(e)) => {
                    let rest = (self.upto(2) == 0).then_some(None);
                    let mut some = |n| (0..n).map(|_| self.pattern(e)).collect::<Vec<_>>();
                    let (b, a) = (some(1), some(1));
                    let (before, after) = match self.upto(4) {
                        0 => (vec![], vec![]),
                        1 => (b, vec![]),
                        2 => (vec![], a),
                        _ => (b, a),
                    };
                    let after = if rest.is_some() { after } else { vec![] };
                    Pattern::List { before, rest, after }
                }
                (_, T::Unknown) => Pattern::Wildcard,
            }
        }
    }

    /// Contra a força bruta: há casos por cobrir se e só se algum valor não casa, e um braço só se dá por
    /// inalcançável se nenhum valor chega a ele.
    #[test]
    fn igual_a_forca_bruta() {
        let b = || Box::new(T::Bool);
        let types = [
            T::Opt(b()),
            T::List(b()),
            T::Pair(b(), Box::new(T::Opt(b()))),
            T::Pair(Box::new(T::List(b())), b()),
            T::Opt(Box::new(T::Pair(b(), b()))),
        ];
        let mut rng = Rng(7);
        let (mut full, mut dead) = (0, 0);
        for i in 0..4000 {
            let t = &types[i % types.len()];
            let arms: Vec<Pattern> = (0..1 + rng.upto(5)).map(|_| rng.pattern(t)).collect();
            let refs: Vec<&Pattern> = arms.iter().collect();
            let vs = values(t);
            let covered = vs.iter().all(|v| arms.iter().any(|p| casa(p, v)));
            assert_eq!(missing(&Small, t, &refs).is_empty(), covered, "{}", Pattern::Or(arms.clone()));
            full += usize::from(covered);
            let pairs: Vec<(&Pattern, bool)> = arms.iter().map(|p| (p, false)).collect();
            for k in unreachable(&Untyped, &pairs) {
                dead += 1;
                let reached = vs.iter().find(|v| casa(&arms[k], v) && !arms[..k].iter().any(|p| casa(p, v)));
                assert!(reached.is_none(), "braço {k} de {} corre com {reached:?}", Pattern::Or(arms.clone()));
            }
        }
        assert!(full > 500 && dead > 500, "a amostra diz pouco: {full} completos, {dead} inalcançáveis");
    }
}
