//! Baixar (lower) a AST aritmética para a IR SSA.

use crate::ir::{Inst, IrFunction, IrOp, ValueId};
use ayeze_parser::ast::{BinOp, Expr};

/// Baixa uma expressão para IR, devolvendo o `ValueId` do resultado.
/// (Nesta fase tratamos a aritmética inteira; o resto expande-se depois.)
pub fn lower_expr(e: &Expr, f: &mut IrFunction) -> Option<ValueId> {
    match e {
        Expr::Int(n) => Some(f.push(Inst::ConstInt(*n))),
        Expr::Binary { op, left, right } => {
            let lhs = lower_expr(left, f)?;
            let rhs = lower_expr(right, f)?;
            let op = match op {
                BinOp::Add => IrOp::Add,
                BinOp::Sub => IrOp::Sub,
                BinOp::Mul => IrOp::Mul,
                BinOp::Div => IrOp::Div,
                BinOp::Mod => IrOp::Mod,
                BinOp::Pow => IrOp::Pow,
                _ => return None, // operadores não-aritméticos: fora de âmbito desta fase
            };
            Some(f.push(Inst::Bin { op, lhs, rhs }))
        }
        _ => None,
    }
}
