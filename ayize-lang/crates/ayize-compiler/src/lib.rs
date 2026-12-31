//! Compilador da Ayize — IR própria (SSA) + avaliador da IR (Parte 9), e um
//! **JIT LLVM opcional** (módulo `llvm`, feature `llvm`) que compila um subset
//! numérico para código nativo via `inkwell`.
//!
//! O build base não depende do LLVM (a IR é sempre compilável/testável); a feature
//! `llvm` liga o backend compilado de verdade.

mod escape;
pub mod eval_mir;
pub mod ir;
pub mod liveness;
pub mod lower;
pub mod mir;
pub mod native_link;
pub mod stdlib_allow;
pub mod returned;
mod tail;

#[cfg(feature = "llvm")]
pub mod llvm;

pub use eval_mir::{eval_mir, MirValue};
pub use ir::{Inst, IrFunction, IrOp, ValueId};
pub use lower::{lower_expr, lower_to_mir};
pub use mir::{verify, MirProgram};

use ayize_parser::Parser;

/// Baixa um programa-fonte para a MIR tipada (AEP-0019 Fase 2). `None` se não fizer
/// *parse*; caso contrário devolve sempre uma `MirProgram` (o que não compila vira
/// `Dynamic` — a decisão de fallback é localizada, não um `None` global).
pub fn compile_to_mir(src: &str) -> Option<MirProgram> {
    let toks = ayize_lexer::tokenize(src).ok()?;
    let prog = Parser::new(toks).with_src(src).parse_program().ok()?;
    Some(lower_to_mir(&prog))
}

/// Compila uma expressão-fonte para uma `IrFunction` (com `ret`).
pub fn compile_expr(src: &str) -> Option<IrFunction> {
    let toks = ayize_lexer::tokenize(src).ok()?;
    let expr = Parser::new(toks).parse_expr(0).ok()?;
    let mut f = IrFunction::new();
    let ret = lower_expr(&expr, &mut f)?;
    f.ret = Some(ret);
    Some(f)
}

/// Avalia a IR (interpreta o SSA) — prova que a baixagem está correcta.
/// Numa só passagem: cada valor é calculado a partir dos anteriores.
pub fn eval_ir(f: &IrFunction) -> i64 {
    let mut vals = vec![0i64; f.insts.len()];
    for (i, inst) in f.insts.iter().enumerate() {
        vals[i] = match inst {
            Inst::ConstInt(n) => *n,
            Inst::Bin { op, lhs, rhs } => {
                let a = vals[lhs.0 as usize];
                let b = vals[rhs.0 as usize];
                match op {
                    IrOp::Add => a + b,
                    IrOp::Sub => a - b,
                    IrOp::Mul => a * b,
                    IrOp::Div => if b != 0 { a / b } else { 0 },
                    IrOp::Mod => if b != 0 { a % b } else { 0 },
                    IrOp::Pow => a.pow(b.max(0) as u32),
                }
            }
        };
    }
    match f.ret {
        Some(r) => vals[r.0 as usize],
        None => *vals.last().unwrap_or(&0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baixa_e_avalia_precedencia() {
        // 2 + 3 * 4 deve dar 14 (a precedência veio do parser).
        let f = compile_expr("2 + 3 * 4").unwrap();
        assert_eq!(eval_ir(&f), 14);
    }

    #[test]
    fn power_pela_ir() {
        let f = compile_expr("2 ** 3 ** 2").unwrap();
        assert_eq!(eval_ir(&f), 512);
    }

    #[test]
    fn ssa_uma_definicao_por_valor() {
        // "a + b" onde a,b são constantes → 3 instruções: %0, %1, %2.
        let f = compile_expr("10 + 20").unwrap();
        assert_eq!(f.insts.len(), 3);
        assert_eq!(f.ret, Some(ValueId(2)));
        // cada ValueId é único por construção (é o índice).
    }

    #[test]
    fn ir_textual_legivel() {
        let f = compile_expr("2 * 3").unwrap();
        let dump = f.to_string();
        assert_eq!(dump, "%0 = const 2\n%1 = const 3\n%2 = mul %0, %1\nret %2");
    }

    #[test]
    fn expressao_grande() {
        let f = compile_expr("(2 + 3) * (4 + 5)").unwrap();
        assert_eq!(eval_ir(&f), 45);
    }
}
