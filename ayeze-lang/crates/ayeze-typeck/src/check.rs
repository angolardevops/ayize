//! Verificação de tipos das expressões, sobre a AST do `ayeze-parser`.

use crate::infer::{Infer, TypeError};
use crate::ty::Ty;
use ayeze_parser::ast::{BinOp, Expr, UnOp};
use std::collections::HashMap;

/// O ambiente de tipos: nome → tipo (escopo simples).
#[derive(Default)]
pub struct TypeEnv {
    vars: HashMap<String, Ty>,
}

impl TypeEnv {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn define(&mut self, name: &str, ty: Ty) {
        self.vars.insert(name.into(), ty);
    }
    pub fn lookup(&self, name: &str) -> Option<Ty> {
        self.vars.get(name).cloned()
    }
}

impl Infer {
    /// Calcula o tipo de uma expressão (ou um `TypeError`).
    pub fn check_expr(&mut self, e: &Expr, env: &TypeEnv) -> Result<Ty, TypeError> {
        match e {
            Expr::Int(_) => Ok(Ty::Int),
            Expr::Float(_) => Ok(Ty::Float),
            Expr::Str(_) => Ok(Ty::Str),
            Expr::Bool(_) => Ok(Ty::Bool),
            Expr::Ident(n) => env.lookup(n).ok_or_else(|| TypeError::Unknown(n.clone())),

            Expr::Unary { op, expr } => {
                let t = self.check_expr(expr, env)?;
                match op {
                    UnOp::Neg => Ok(t),
                    UnOp::Not => {
                        self.unify(&t, &Ty::Bool)?;
                        Ok(Ty::Bool)
                    }
                }
            }

            Expr::Binary { op, left, right } => {
                let lt = self.check_expr(left, env)?;
                let rt = self.check_expr(right, env)?;
                match op {
                    // @ exige tensores dos dois lados e devolve tensor.
                    BinOp::MatMul => {
                        let elem = self.fresh();
                        self.unify(&lt, &Ty::Tensor(Box::new(elem.clone())))?;
                        self.unify(&rt, &Ty::Tensor(Box::new(elem.clone())))?;
                        Ok(Ty::Tensor(Box::new(self.resolve(&elem))))
                    }
                    // Aritmética: ambos os lados iguais; resultado do mesmo tipo.
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                        self.unify(&lt, &rt)?;
                        Ok(self.resolve(&lt))
                    }
                    // Comparações devolvem bool.
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        self.unify(&lt, &rt)?;
                        Ok(Ty::Bool)
                    }
                    // Lógicos exigem bool dos dois lados.
                    BinOp::And | BinOp::Or => {
                        self.unify(&lt, &Ty::Bool)?;
                        self.unify(&rt, &Ty::Bool)?;
                        Ok(Ty::Bool)
                    }
                    // Pipeline: o tipo é o do destino (simplificado nesta fase).
                    BinOp::Pipe => Ok(self.resolve(&rt)),
                }
            }

            Expr::Await { expr } => self.check_expr(expr, env),

            // O operador `?`: o operando tem de ser um Result<T, E>; devolve T.
            Expr::Try { expr } => {
                let inner = self.check_expr(expr, env)?;
                let t = self.fresh();
                let e2 = self.fresh();
                self.unify(&inner, &Ty::Result(Box::new(t.clone()), Box::new(e2)))?;
                Ok(self.resolve(&t))
            }

            // Chamadas, índices e campos ficam dinâmicos nesta fase do tutor.
            _ => Ok(Ty::Dyn),
        }
    }
}
