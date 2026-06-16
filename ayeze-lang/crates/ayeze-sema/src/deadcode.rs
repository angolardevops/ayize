//! Detecção de código inalcançável (após `return`).

use crate::diag::Diagnostic;
use ayeze_parser::ast::{Block, Stmt};

/// Avisa sobre statements inalcançáveis depois de um `return`, recursivamente.
pub fn check_dead_code(block: &Block, out: &mut Vec<Diagnostic>) {
    let mut returned = false;
    for stmt in block {
        if returned {
            out.push(Diagnostic::warn(
                "W0002",
                "código inalcançável (depois de `return`)",
            ));
            break; // um aviso por bloco basta
        }
        match stmt {
            Stmt::Return(_) => returned = true,
            Stmt::If { then_block, else_block, .. } => {
                check_dead_code(then_block, out);
                if let Some(eb) = else_block {
                    check_dead_code(eb, out);
                }
            }
            Stmt::For { body, .. } => check_dead_code(body, out),
            _ => {}
        }
    }
}
