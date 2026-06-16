//! Verificação de que todos os caminhos de uma função retornam.

use crate::diag::Diagnostic;
use ayeze_parser::ast::{Block, Function, Stmt};

/// Será que ESTE bloco garante um `return` em todos os caminhos?
pub fn always_returns(block: &Block) -> bool {
    for stmt in block {
        match stmt {
            Stmt::Return(_) => return true,
            // Um `if` só garante se AMBOS os ramos garantirem.
            Stmt::If { then_block, else_block: Some(eb), .. }
                if always_returns(then_block) && always_returns(eb) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Se a função declara um tipo de retorno, todos os caminhos têm de retornar.
pub fn check_function(f: &Function) -> Option<Diagnostic> {
    if f.ret.is_some() && !always_returns(&f.body) {
        Some(Diagnostic::error(
            "E0317",
            format!("função `{}` pode terminar sem retornar um valor", f.name),
        ))
    } else {
        None
    }
}
