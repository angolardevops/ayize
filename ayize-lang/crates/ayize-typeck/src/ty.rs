//! A representação interna dos tipos da Ayize.

pub use ayize_parser::ast::Dim;
pub use ayize_parser::num::NumKind;
use ayize_parser::num;

/// Um tipo da Ayize. `Var` é o "buraco" da inferência; `Dyn` é o escape gradual.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
    Dyn,
    Var(u32),
}

impl Ty {
    /// Este tipo com cada nome `n` trocado por `f(n)`, se o der.
    pub(crate) fn map_named(&self, f: &dyn Fn(&str) -> Option<Ty>) -> Ty {
        let b = |t: &Ty| Box::new(t.map_named(f));
        match self {
            Ty::Named(n) => f(n).unwrap_or_else(|| self.clone()),
            Ty::Tensor(t, d) => Ty::Tensor(b(t), d.clone()),
            Ty::Chan(t) => Ty::Chan(b(t)),
            Ty::List(t) => Ty::List(b(t)),
            Ty::Set(t) => Ty::Set(b(t)),
            Ty::Optional(t) => Ty::Optional(b(t)),
            Ty::Dict(k, v) => Ty::Dict(b(k), b(v)),
            Ty::Result(t, e) => Ty::Result(b(t), b(e)),
            Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| t.map_named(f)).collect()),
            Ty::Func(ps, r) => Ty::Func(ps.iter().map(|t| t.map_named(f)).collect(), b(r)),
            Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Char | Ty::Num(_) | Ty::Decimal | Ty::Dyn | Ty::Var(_) => self.clone(),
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
        Ty::Var(_) => "_".into(), // variável de tipo livre (inferência)
    }
}
