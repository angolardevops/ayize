//! Verificação de que todos os caminhos de uma função retornam.

use crate::diag::Diagnostic;
use ayize_parser::ast::{Block, Function, Stmt};

/// Será que ESTE bloco garante um `return` em todos os caminhos?
pub fn always_returns(block: &Block) -> bool {
    for stmt in block {
        match &stmt.node {
            Stmt::Return(_) => return true,
            // Um `if` só garante se AMBOS os ramos garantirem.
            Stmt::If {
                then_block,
                else_block: Some(eb),
                ..
            } if always_returns(then_block) && always_returns(eb) => {
                return true;
            }
            // Idem para `if let` (com ambos os ramos).
            Stmt::IfLet {
                then_block,
                else_block: Some(eb),
                ..
            } if always_returns(then_block) && always_returns(eb) => {
                return true;
            }
            // Um `loop` sem `break` diverge (nunca cai para o statement seguinte):
            // conta como "retorna sempre" e silencia falsos E0317.
            Stmt::Loop { body } if !has_break(body) => return true,
            _ => {}
        }
    }
    false
}

/// Há um `break` que termina ESTE ciclo? (não desce a ciclos aninhados, cujos
/// `break` pertencem ao ciclo interno).
fn has_break(block: &Block) -> bool {
    block.iter().any(|s| match &s.node {
        Stmt::Break => true,
        Stmt::If {
            then_block,
            else_block,
            ..
        } => has_break(then_block) || else_block.as_ref().is_some_and(has_break),
        _ => false,
    })
}

/// Se a função declara um tipo de retorno, todos os caminhos têm de retornar.
/// O E0317 aponta ao NOME da função (o contrato quebrado está na assinatura).
pub fn check_function(f: &Function) -> Option<Diagnostic> {
    if f.ret.is_some() && !always_returns(&f.body) {
        Some(Diagnostic::error_span(
            "E0317",
            format!("function `{}` may finish without returning a value", f.name),
            &f.name_span,
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    #[test]
    fn e0317_span_no_nome_da_funcao() {
        let src = "fn f() -> int { let _x = 1 }";
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        let d = check_function(&prog.functions[0]).expect("esperava E0317");
        assert_eq!(d.code, "E0317");
        let (s, e) = (d.span_start.unwrap(), d.span_end.unwrap());
        assert_eq!(&src[s..e], "f");
    }
}
