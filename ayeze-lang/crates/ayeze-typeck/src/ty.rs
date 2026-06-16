//! A representação interna dos tipos da Ayeze.

pub use ayeze_parser::ast::Dim;

/// Um tipo da Ayeze. `Var` é o "buraco" da inferência; `Dyn` é o escape gradual.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    // Primitivos
    Int,
    Float,
    Bool,
    Str,
    Char,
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
