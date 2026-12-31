//! A representação interna dos tipos da Ayize.

pub use ayize_parser::ast::Dim;
pub use ayize_parser::num::NumKind;
use ayize_parser::num;

/// Um tipo da Ayize. `Var` é o "buraco" da inferência; `Dyn` é a saída da tipagem, sempre escrita.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    // Primitivos
    Int,
    Float,
    Bool,
    Str,
    Char,
    /// Um número de tamanho fixo (`u8`, `i32`, `f32`…).
    Num(NumKind),
    /// Um número de base 10 (AEP-0074).
    Decimal,
    /// Tensor com tipo de elemento + forma opcional (`Vec<Dim>` vazio = sem forma).
    /// A forma alimenta a verificação de `@` (matmul) em compile time.
    Tensor(Box<Ty>, Vec<Dim>),
    Chan(Box<Ty>),

    // Compostos
    List(Box<Ty>),
    Set(Box<Ty>),
    Dict(Box<Ty>, Box<Ty>),
    Tuple(Vec<Ty>),
    Optional(Box<Ty>),
    Result(Box<Ty>, Box<Ty>),
    Func(Vec<Ty>, Box<Ty>),
    Named(String),

    // Especiais
    /// `dyn`, porque alguém o escreveu: o programa, ou uma assinatura da biblioteca.
    Dyn,
    /// Um objecto genérico da biblioteca: `Iter<int>`, `Task<string>`.
    Obj(&'static str, Box<Ty>),
    /// Um tipo que falta saber. Serve onde quer que se peça outro, mas uma variável não pode ficar com ele.
    Unknown(Why),
    Var(u32),
}

/// Porque é que um tipo não se sabe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Why {
    /// Nada o disse ainda (`[]`, `nil`, um parâmetro de closure): pode vir do uso.
    Open,
    /// Valores de tipos diferentes no mesmo sítio (`[1, "a"]`).
    Mixed,
    /// O resultado pode ser de mais de um tipo.
    Either,
}

/// Os objectos da biblioteca que têm um parâmetro de tipo.
const GENERIC_OBJECTS: &[&str] = &["Iter", "Task"];

/// `Iter<args…>`, se `name` é um objecto genérico da biblioteca.
pub(crate) fn generic_object(name: &str, args: &[Ty]) -> Option<Ty> {
    let [t] = args else { return None };
    let n = GENERIC_OBJECTS.iter().find(|n| **n == name)?;
    Some(Ty::Obj(n, Box::new(t.clone())))
}

/// O que falta saber, por o uso o poder dizer.
pub const OPEN: Ty = Ty::Unknown(Why::Open);

impl Ty {
    /// Este tipo com cada nome `n` trocado por `f(n)`, se o der.
    pub(crate) fn map_named(&self, f: &dyn Fn(&str) -> Option<Ty>) -> Ty {
        match self {
            Ty::Named(n) => f(n).unwrap_or_else(|| self.clone()),
            t => t.map(&mut |t| t.map_named(f)),
        }
    }

    /// `true` se este tipo não diz nada: `dyn`, ou por saber.
    pub fn is_open(&self) -> bool {
        matches!(self, Ty::Dyn | Ty::Unknown(_) | Ty::Var(_))
    }

    /// Os tipos de que este se compõe.
    pub(crate) fn parts(&self) -> Vec<&Ty> {
        match self {
            Ty::Tensor(t, _) | Ty::Chan(t) | Ty::List(t) | Ty::Set(t) | Ty::Obj(_, t) | Ty::Optional(t) => vec![t],
            Ty::Dict(a, b) | Ty::Result(a, b) => vec![a, b],
            Ty::Tuple(ts) => ts.iter().collect(),
            Ty::Func(ps, r) => ps.iter().chain(std::iter::once(&**r)).collect(),
            _ => Vec::new(),
        }
    }

    /// Quantos tipos há uns dentro dos outros.
    pub fn depth(&self) -> usize {
        1 + self.parts().into_iter().map(Ty::depth).max().unwrap_or(0)
    }

    /// Este tipo com cada parte trocada por `f` dela.
    pub fn map(&self, f: &mut dyn FnMut(&Ty) -> Ty) -> Ty {
        let mut b = |t: &Ty| Box::new(f(t));
        match self {
            Ty::Tensor(t, d) => Ty::Tensor(b(t), d.clone()),
            Ty::Chan(t) => Ty::Chan(b(t)),
            Ty::List(t) => Ty::List(b(t)),
            Ty::Set(t) => Ty::Set(b(t)),
            Ty::Obj(n, t) => Ty::Obj(n, b(t)),
            Ty::Optional(t) => Ty::Optional(b(t)),
            Ty::Dict(k, v) => Ty::Dict(b(k), b(v)),
            Ty::Result(t, e) => Ty::Result(b(t), b(e)),
            Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(f).collect()),
            Ty::Func(ps, r) => {
                let ps = ps.iter().map(&mut *f).collect();
                Ty::Func(ps, Box::new(f(r)))
            }
            t => t.clone(),
        }
    }

    /// A primeira parte por saber, se houver.
    pub fn missing(&self) -> Option<Why> {
        match self {
            Ty::Unknown(w) => Some(*w),
            t => t.parts().into_iter().find_map(Ty::missing),
        }
    }

    /// Este tipo com `dyn` no que falta saber.
    pub fn settled(&self) -> Ty {
        match self {
            Ty::Unknown(_) => Ty::Dyn,
            t => t.map(&mut Ty::settled),
        }
    }

    /// Este tipo com o que `seen` diz das partes que ainda estão por saber.
    pub fn filled(&self, seen: &Ty) -> Ty {
        match (self, seen) {
            (Ty::Unknown(Why::Open), t) => t.clone(),
            (Ty::Optional(t), Ty::Optional(u)) => Ty::Optional(Box::new(t.filled(u))),
            (Ty::Optional(t), u) if !u.is_open() => Ty::Optional(Box::new(t.filled(u))),
            (Ty::Tensor(t, d), Ty::Tensor(u, _)) => Ty::Tensor(Box::new(t.filled(u)), d.clone()),
            (Ty::Chan(t), Ty::Chan(u)) => Ty::Chan(Box::new(t.filled(u))),
            (Ty::List(t), Ty::List(u)) => Ty::List(Box::new(t.filled(u))),
            (Ty::Set(t), Ty::Set(u)) => Ty::Set(Box::new(t.filled(u))),
            (Ty::Obj(n, t), Ty::Obj(m, u)) if n == m => Ty::Obj(n, Box::new(t.filled(u))),
            (Ty::Dict(k, v), Ty::Dict(_, u)) => Ty::Dict(k.clone(), Box::new(v.filled(u))),
            (Ty::Result(t, e), Ty::Result(u, f)) => Ty::Result(Box::new(t.filled(u)), Box::new(e.filled(f))),
            (Ty::Tuple(ts), Ty::Tuple(us)) if ts.len() == us.len() => {
                Ty::Tuple(ts.iter().zip(us).map(|(t, u)| t.filled(u)).collect())
            }
            (Ty::Func(ps, r), Ty::Func(qs, s)) if ps.len() == qs.len() => {
                Ty::Func(ps.iter().zip(qs).map(|(p, q)| p.filled(q)).collect(), Box::new(r.filled(s)))
            }
            (t, _) => t.clone(),
        }
    }

    /// O tipo de um sítio onde tanto pode estar um `self` como um `other`.
    pub fn joined(&self, other: &Ty) -> Ty {
        let j = |a: &Ty, b: &Ty| Box::new(a.joined(b));
        match (self, other) {
            (a, b) if a == b => a.clone(),
            (Ty::Unknown(Why::Open), t) | (t, Ty::Unknown(Why::Open)) => t.clone(),
            (Ty::Unknown(w), _) | (_, Ty::Unknown(w)) => Ty::Unknown(*w),
            (Ty::Dyn, _) | (_, Ty::Dyn) => Ty::Dyn,
            (Ty::Optional(a), b) | (b, Ty::Optional(a)) => {
                let b = if let Ty::Optional(b) = b { b } else { b };
                match a.joined(b) {
                    t @ Ty::Unknown(Why::Mixed) => t,
                    t => Ty::Optional(Box::new(t)),
                }
            }
            (Ty::List(a), Ty::List(b)) => Ty::List(j(a, b)),
            (Ty::Set(a), Ty::Set(b)) => Ty::Set(j(a, b)),
            (Ty::Obj(n, a), Ty::Obj(m, b)) if n == m => Ty::Obj(n, j(a, b)),
            (Ty::Chan(a), Ty::Chan(b)) => Ty::Chan(j(a, b)),
            (Ty::Dict(k, a), Ty::Dict(_, b)) => Ty::Dict(k.clone(), j(a, b)),
            (Ty::Result(a, b), Ty::Result(c, d)) => Ty::Result(j(a, c), j(b, d)),
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
                Ty::Tuple(xs.iter().zip(ys).map(|(x, y)| x.joined(y)).collect())
            }
            (Ty::Func(ps, r), Ty::Func(qs, s)) if ps.len() == qs.len() => {
                Ty::Func(ps.iter().zip(qs).map(|(p, q)| p.joined(q)).collect(), j(r, s))
            }
            _ => Ty::Unknown(Why::Mixed),
        }
    }
}

/// Nome amigável de um tipo, para mensagens de erro limpas (sem Debug do Rust).
pub fn display_ty(t: &Ty) -> String {
    match t {
        Ty::Int => "int".into(),
        Ty::Float => "float".into(),
        Ty::Bool => "bool".into(),
        Ty::Str => "string".into(),
        Ty::Char => "char".into(),
        Ty::Num(k) => k.name().into(),
        Ty::Decimal => num::DECIMAL.into(),
        Ty::Tensor(e, _) => format!("tensor<{}>", display_ty(e)),
        Ty::Chan(e) => format!("chan<{}>", display_ty(e)),
        Ty::List(e) => format!("list<{}>", display_ty(e)),
        Ty::Set(e) => format!("set<{}>", display_ty(e)),
        Ty::Dict(k, v) => format!("map<{}, {}>", display_ty(k), display_ty(v)),
        Ty::Tuple(ts) => {
            let parts: Vec<String> = ts.iter().map(display_ty).collect();
            format!("({})", parts.join(", "))
        }
        Ty::Optional(e) => format!("?{}", display_ty(e)),
        Ty::Result(o, e) => format!("Result<{}, {}>", display_ty(o), display_ty(e)),
        Ty::Func(ps, r) => {
            let parts: Vec<String> = ps.iter().map(display_ty).collect();
            format!("fn({}) -> {}", parts.join(", "), display_ty(r))
        }
        Ty::Named(n) => n.clone(),
        Ty::Dyn => "dyn".into(),
        Ty::Obj(n, t) => format!("{n}<{}>", display_ty(t)),
        Ty::Unknown(_) => "_".into(),
        Ty::Var(_) => "_".into(), // variável de tipo livre (inferência)
    }
}
