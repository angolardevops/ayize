//! A representação interna dos tipos da Ayize.

pub use ayize_parser::ast::Dim;
pub use ayize_parser::num::NumKind;
use ayize_parser::num;

/// Um tipo da Ayize. `Var` é o "buraco" da inferência; `Dyn` é o escape gradual.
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
    Dyn,
    Var(u32),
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
