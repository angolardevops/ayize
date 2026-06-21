//! Detecção de código inalcançável (após `return`, `break` ou `continue`).

use crate::diag::Diagnostic;
use ayize_parser::ast::{Block, Stmt};

/// Avisa sobre statements inalcançáveis depois de um `return`, `break` ou
/// `continue` (todos terminam o fluxo do bloco), recursivamente.
pub fn check_dead_code(block: &Block, out: &mut Vec<Diagnostic>) {
    let mut returned = false;
    for stmt in block {
        if returned {
            out.push(Diagnostic::warn("W0002", "unreachable code"));
            break; // um aviso por bloco basta
        }
        match &stmt.node {
            Stmt::Return(_) => returned = true,
            Stmt::If {
                then_block,
                else_block,
                ..
            }
            | Stmt::IfLet {
                then_block,
                else_block,
                ..
            } => {
                check_dead_code(then_block, out);
                if let Some(eb) = else_block {
                    check_dead_code(eb, out);
                }
            }
            Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Loop { body } => {
                check_dead_code(body, out)
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    check_dead_code(&arm.body, out);
                }
            }
            // `break`/`continue` tornam o resto do bloco inalcançável (tal como o
            // `return`): nada depois deles, no mesmo bloco, é executável.
            Stmt::Break | Stmt::Continue => returned = true,
            _ => {}
        }
    }
}
