//! Verificação de que todos os caminhos de uma função retornam.

use crate::diag::Diagnostic;
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Function, LocalFn, Stmt, Type};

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
            // Um `match` corre sempre um braço, ou é um erro (E0547).
            Stmt::Match { arms, .. } if !arms.is_empty() && arms.iter().all(|a| always_returns(&a.body)) => {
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
        Stmt::Match { arms, .. } => arms.iter().any(|a| has_break(&a.body)),
        _ => false,
    })
}

/// Se a função declara um tipo de retorno, todos os caminhos têm de retornar.
/// O E0317 aponta ao NOME da função (o contrato quebrado está na assinatura).
pub fn check_function(f: &Function) -> Option<Diagnostic> {
    // `-> ()` diz que não há valor: chegar ao fim do corpo é o normal.
    may_finish(f.ret.as_ref(), &f.body)
        .then(|| Diagnostic::error_span("E0317", message(&format!("function `{}`", f.name)), &f.name_span))
}

/// O mesmo para um lambda ou uma `fn` local, que começa em `at`.
pub(crate) fn check_lambda(ret: Option<&Type>, body: &Block, def: Option<&LocalFn>, at: &Span) -> Option<Diagnostic> {
    let who = def.map_or("the lambda".to_string(), |d| format!("function `{}`", d.name));
    may_finish(ret, body).then(|| Diagnostic::error_span("E0317", message(&who), at))
}

fn may_finish(ret: Option<&Type>, body: &Block) -> bool {
    ret.is_some_and(|t| !t.is_unit()) && !always_returns(body)
}

fn message(who: &str) -> String {
    format!("{who} may finish without returning a value")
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

    #[test]
    fn retorno_vazio_dispensa_o_return() {
        let toks = ayize_lexer::tokenize("fn f() -> () { print(1) }").unwrap();
        let prog = Parser::new(toks).parse_program().unwrap();
        assert!(check_function(&prog.functions[0]).is_none());
    }
}
