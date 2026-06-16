//! Funções e statements via recursive descent.

use crate::ast::*;
use crate::{ParseError, Parser};
use ayeze_lexer::Token;

impl Parser {
    /// `[/// doc]* fn nome(params) [-> tipo] { ... }`
    pub fn parse_function(&mut self) -> Result<Function, ParseError> {
        let doc = self.collect_doc(); // doc-comments que precedem a função
        self.expect(Token::Fn)?;
        let name = self.ident()?;
        self.expect(Token::LParen)?;

        let mut params = Vec::new();
        while self.peek() != Some(&Token::RParen) {
            let pname = self.ident()?;
            let ty = if self.eat(&Token::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            params.push(Param { name: pname, ty });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RParen)?;

        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(Function {
            name,
            params,
            ret,
            body,
            doc,
        })
    }

    /// `if let nome = expr { ... } [else { ... }]`  ou  `if cond { ... } [else ...]`
    fn parse_if(&mut self) -> Result<Stmt, ParseError> {
        self.expect(Token::If)?;
        // `if let nome = expr { ... }` — desempacotamento seguro de um opcional.
        if self.eat(&Token::Let) {
            let name = self.ident()?;
            self.expect(Token::Eq)?;
            let expr = self.parse_expr(0)?;
            let then_block = self.parse_block()?;
            let else_block = self.parse_else()?;
            return Ok(Stmt::IfLet { name, expr, then_block, else_block });
        }
        let cond = self.parse_expr(0)?;
        let then_block = self.parse_block()?;
        let else_block = self.parse_else()?;
        Ok(Stmt::If { cond, then_block, else_block })
    }

    /// O `else` opcional (com encadeamento `else if`), partilhado por `if` e `if let`.
    fn parse_else(&mut self) -> Result<Option<Block>, ParseError> {
        if self.eat(&Token::Else) {
            if self.peek() == Some(&Token::If) {
                Ok(Some(vec![self.parse_if()?])) // else if → bloco com um único if
            } else {
                Ok(Some(self.parse_block()?))
            }
        } else {
            Ok(None)
        }
    }

    pub fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        match self.peek() {
            Some(Token::If) => self.parse_if(),
            Some(Token::For) => {
                self.advance();
                let var = self.ident()?;
                self.expect(Token::In)?;
                let iter = self.parse_expr(0)?;
                let body = self.parse_block()?;
                Ok(Stmt::For { var, iter, body })
            }
            Some(Token::While) => {
                self.advance();
                let cond = self.parse_expr(0)?;
                let body = self.parse_block()?;
                Ok(Stmt::While { cond, body })
            }
            Some(Token::Loop) => {
                self.advance();
                let body = self.parse_block()?;
                Ok(Stmt::Loop { body })
            }
            Some(Token::Break) => {
                self.advance();
                Ok(Stmt::Break)
            }
            Some(Token::Continue) => {
                self.advance();
                Ok(Stmt::Continue)
            }
            Some(Token::Let) => {
                self.advance();
                let mutable = self.eat(&Token::Mut);
                let name = self.ident()?;
                let ty = if self.eat(&Token::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(Token::Eq)?;
                let value = self.parse_expr(0)?;
                Ok(Stmt::Let {
                    name,
                    mutable,
                    ty,
                    value,
                })
            }
            Some(Token::Return) => {
                self.advance();
                let e = if self.peek() == Some(&Token::RBrace) || self.peek().is_none() {
                    None
                } else {
                    Some(self.parse_expr(0)?)
                };
                Ok(Stmt::Return(e))
            }
            Some(Token::Defer) => {
                self.advance();
                Ok(Stmt::Defer(self.parse_expr(0)?))
            }
            Some(Token::Spawn) => {
                self.advance();
                Ok(Stmt::Spawn(self.parse_expr(0)?))
            }
            _ => {
                let e = self.parse_expr(0)?;
                // Atribuição: `nome = valor` (o alvo tem de ser um identificador).
                if self.eat(&Token::Eq) {
                    if let Expr::Ident(name) = e {
                        let value = self.parse_expr(0)?;
                        Ok(Stmt::Assign { name, value })
                    } else {
                        Err(self.error("the left-hand side of '=' must be a name"))
                    }
                } else {
                    Ok(Stmt::Expr(e))
                }
            }
        }
    }

    /// Parseia um programa inteiro: `import`s (ignorados nesta fase) + funções.
    pub fn parse_program(&mut self) -> Result<Vec<Function>, ParseError> {
        let mut fns = Vec::new();
        while let Some(tok) = self.peek() {
            if *tok == Token::Import {
                // `import nome` ou `import pacote.modulo` — consumido e ignorado por agora.
                self.advance();
                self.ident()?;
                while self.eat(&Token::Dot) {
                    self.ident()?;
                }
                continue;
            }
            fns.push(self.parse_function()?);
        }
        Ok(fns)
    }
}
