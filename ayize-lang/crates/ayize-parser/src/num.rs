//! Os números de tamanho fixo (AEP-0043, F2). Vivem aqui porque a sema, o typeck e o interpretador têm
//! de concordar nos nomes e nos limites. `int` (64 bits com sinal) e `float` (64 bits) não estão nesta
//! lista: são os tipos de um literal sem contexto.

use crate::ast::{BinOp, Expr, Type, UnOp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumKind {
    I8,
    I16,
    I32,
    U8,
    U16,
    U32,
    U64,
    F32,
}

impl NumKind {
    pub const ALL: [NumKind; 8] = [
        NumKind::I8,
        NumKind::I16,
        NumKind::I32,
        NumKind::U8,
        NumKind::U16,
        NumKind::U32,
        NumKind::U64,
        NumKind::F32,
    ];

    pub fn name(self) -> &'static str {
        match self {
            NumKind::I8 => "i8",
            NumKind::I16 => "i16",
            NumKind::I32 => "i32",
            NumKind::U8 => "u8",
            NumKind::U16 => "u16",
            NumKind::U32 => "u32",
            NumKind::U64 => "u64",
            NumKind::F32 => "f32",
        }
    }

    /// Pelo nome canónico (ver [`canonical`]).
    pub fn from_name(n: &str) -> Option<NumKind> {
        NumKind::ALL.into_iter().find(|k| k.name() == n)
    }

    pub fn is_int(self) -> bool {
        self != NumKind::F32
    }

    /// O menor e o maior valor de um tipo inteiro.
    pub fn range(self) -> (i128, i128) {
        match self {
            NumKind::I8 => (i8::MIN.into(), i8::MAX.into()),
            NumKind::I16 => (i16::MIN.into(), i16::MAX.into()),
            NumKind::I32 => (i32::MIN.into(), i32::MAX.into()),
            NumKind::U8 => (0, u8::MAX.into()),
            NumKind::U16 => (0, u16::MAX.into()),
            NumKind::U32 => (0, u32::MAX.into()),
            NumKind::U64 => (0, u64::MAX.into()),
            NumKind::F32 => (0, 0),
        }
    }

    /// A mensagem do E0521: a mesma no `check` e em runtime.
    pub fn does_not_fit(self, n: i128) -> String {
        let (lo, hi) = self.range();
        format!("{n} does not fit in {} ({lo} to {hi})", self.name())
    }

    pub fn fits(self, n: i128) -> bool {
        let (lo, hi) = self.range();
        self.is_int() && (lo..=hi).contains(&n)
    }
}

/// O nome de um tipo que tem mais do que um: `byte` é o `u8`, e não um tipo novo.
pub fn canonical(n: &str) -> &str {
    match n {
        "i64" | "isize" => "int",
        "f64" => "float",
        "byte" => "u8",
        "uint" | "usize" => "u64",
        "rune" => "char",
        n => n,
    }
}

/// O número de base 10 (AEP-0074). Não é um [`NumKind`] porque não cabe em 64 bits.
pub const DECIMAL: &str = "decimal";

/// `true` se `t` fala de um número a que um literal se adapta: um de tamanho fixo (`u8`, `list<u8>`, `?u8`) ou um
/// `decimal`. O elemento de um `tensor<f32>` é um dtype, e não conta.
pub fn in_type(t: &Type) -> bool {
    names(t, &|n| n == DECIMAL || NumKind::from_name(canonical(n)).is_some())
}

/// `true` se `t` fala de um `decimal`.
pub fn has_decimal(t: &Type) -> bool {
    names(t, &|n| n == DECIMAL)
}

/// Se algum nome em `t` satisfaz `p`.
fn names(t: &Type, p: &dyn Fn(&str) -> bool) -> bool {
    match t {
        Type::Named(n) => p(n),
        Type::Applied(_, ts) | Type::Tuple(ts) => ts.iter().any(|t| names(t, p)),
        Type::Chan(t) | Type::List(t) | Type::Set(t) | Type::Optional(t) => names(t, p),
        Type::Func(ps, r) => ps.iter().any(|t| names(t, p)) || r.as_deref().is_some_and(|t| names(t, p)),
        Type::Tensor(..) | Type::Dyn => false,
    }
}

/// `true` para um literal sem tipo próprio: um número, ou uma conta só com números. É ele que se adapta
/// ao tipo que o contexto pede.
pub fn untyped(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) => true,
        Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => untyped(expr),
        // O expoente e o deslocamento são contagens: não decidem o tipo.
        Expr::Binary { op: BinOp::Shl | BinOp::Shr | BinOp::Pow, left, .. } => untyped(left),
        Expr::Binary { op, left, right } => keeps_type(op) && untyped(left) && untyped(right),
        _ => false,
    }
}

/// Se há em `e` um literal que o contexto possa mudar de tipo.
pub fn adapts(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) => true,
        Expr::Unary { op: UnOp::Neg | UnOp::BitNot, expr } => adapts(expr),
        Expr::Binary { op, left, right } => keeps_type(op) && (adapts(left) || adapts(right)),
        Expr::List(_) | Expr::SetLit(_) | Expr::Tuple(_) | Expr::Map(_) => true,
        Expr::ListComp { .. } | Expr::If { .. } | Expr::Match { .. } => true,
        // Para `return Ok(0.10)`, onde se quer um `Result<decimal, E>`.
        Expr::Call { callee, args } => args.len() == 1 && matches!(callee.as_ref(), Expr::Ident(n, _) if n.as_str() == "Ok"),
        _ => false,
    }
}

/// Os operadores cujo resultado tem o tipo dos operandos.
pub fn keeps_type(op: &BinOp) -> bool {
    use BinOp::*;
    matches!(op, Add | Sub | Mul | Div | Mod | Pow | BitAnd | BitOr | BitXor | Shl | Shr)
}

/// `true` para um operador que só existe entre inteiros.
pub fn is_bitwise(op: &BinOp) -> bool {
    matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr)
}

/// O que um método de um inteiro recebe: `T` é o tipo do próprio inteiro, `Count` um inteiro qualquer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IntArg {
    T,
    Count,
}

/// Os métodos dos inteiros. O `check` e o interpretador lêem-nos daqui.
pub fn int_method(name: &str) -> Option<&'static [IntArg]> {
    use IntArg::*;
    Some(match name {
        "wrapping_add" | "wrapping_sub" | "wrapping_mul" => &[T],
        "add_mod" | "sub_mod" | "mul_mod" => &[T, T],
        "pow_mod" => &[Count, T],
        "rotate_left" | "rotate_right" => &[Count],
        "to_be" | "to_le" | "count_ones" | "leading_zeros" | "trailing_zeros" => &[],
        _ => return None,
    })
}

/// Os tipos que também são funções de conversão: `u8(x)`, `int(x)`, `u8.try_from(x)`.
pub fn is_conversion(n: &str) -> bool {
    let n = canonical(n);
    matches!(n, "int" | "float") || NumKind::from_name(n).is_some()
}

/// Os nomes que [`is_conversion`] aceita.
pub const CONVERSIONS: &[&str] = &[
    "int", "i64", "isize", "float", "f64", "i8", "i16", "i32", "u8", "byte", "u16", "u32", "u64", "uint", "usize", "f32",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lista_de_conversoes_bate_com_os_tipos() {
        assert!(CONVERSIONS.iter().all(|n| is_conversion(n)));
        assert!(NumKind::ALL.iter().all(|k| CONVERSIONS.contains(&k.name())));
        assert!(!is_conversion("char") && !is_conversion("string"));
    }
}
