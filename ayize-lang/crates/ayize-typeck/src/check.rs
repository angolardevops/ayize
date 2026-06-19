//! Verificação de tipos das expressões, sobre a AST do `ayize-parser`.

use crate::infer::{Infer, TypeError};
use crate::ty::Ty;
use ayize_parser::ast::{BinOp, Expr, Type, UnOp};
use std::collections::HashMap;

/// Converte uma anotação de tipo da sintaxe (`ast::Type`) no tipo interno (`Ty`).
/// Os nomes primitivos conhecidos viram tipos concretos; o resto fica `Named`.
pub fn ty_of_annotation(t: &Type) -> Ty {
    match t {
        Type::Named(n) => match n.as_str() {
            "int" => Ty::Int,
            "float" => Ty::Float,
            "bool" => Ty::Bool,
            "string" => Ty::Str,
            "char" => Ty::Char,
            _ => Ty::Named(n.clone()),
        },
        Type::Tensor(inner, shape) => Ty::Tensor(Box::new(ty_of_annotation(inner)), shape.clone()),
        Type::Chan(inner) => Ty::Chan(Box::new(ty_of_annotation(inner))),
        Type::List(inner) => Ty::List(Box::new(ty_of_annotation(inner))),
        // `set<T>` é verificado dinamicamente (valor opaco) — tratado como gradual.
        Type::Set(_) => Ty::Dyn,
        Type::Optional(inner) => Ty::Optional(Box::new(ty_of_annotation(inner))),
        Type::Dyn => Ty::Dyn,
    }
}

/// O ambiente de tipos: nome → tipo (escopo simples).
#[derive(Default, Clone)]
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
    /// Verifica um `let nome [: tipo] = valor`. Se houver anotação, unifica-a com o
    /// tipo do valor — é aqui que `let t: int = nil` é rejeitado (Optional≠Int).
    pub fn check_let(
        &mut self,
        annotation: Option<&Type>,
        value: &Expr,
        env: &TypeEnv,
    ) -> Result<Ty, TypeError> {
        let t_val = self.check_expr(value, env)?;
        match annotation {
            Some(a) => {
                let t_ann = ty_of_annotation(a);
                self.unify(&t_ann, &t_val)?;
                Ok(self.resolve(&t_ann))
            }
            None => Ok(t_val),
        }
    }

    /// Calcula o tipo de uma expressão (ou um `TypeError`).
    pub fn check_expr(&mut self, e: &Expr, env: &TypeEnv) -> Result<Ty, TypeError> {
        match e {
            Expr::Int(_) => Ok(Ty::Int),
            Expr::Float(_) => Ok(Ty::Float),
            Expr::Str(_) => Ok(Ty::Str),
            Expr::Bool(_) => Ok(Ty::Bool),
            // `nil` é o valor de um opcional: tipo `?T` com T fresco. Como `Optional`
            // só unifica com `Optional`, `let t: int = nil` é REJEITADO (mismatch) —
            // o "erro de mil milhões" apanhado em compile time. Um valor só pode ser
            // `nil` se o seu tipo for `?T`.
            Expr::Nil => Ok(Ty::Optional(Box::new(self.fresh()))),
            Expr::Ident(n) => env.lookup(n).ok_or_else(|| TypeError::Unknown(n.clone())),

            Expr::Unary { op, expr } => {
                let t = self.check_expr(expr, env)?;
                match op {
                    // `-x` só faz sentido em numéricos. `-true`/`-"s"` é erro (o runtime
                    // também o rejeita). Var/Dyn ficam permissivos (gradual, sem falsos +).
                    UnOp::Neg => {
                        let r = self.resolve(&t);
                        match r {
                            Ty::Int | Ty::Float | Ty::Dyn | Ty::Var(_) | Ty::Tensor(..) => Ok(r),
                            other => Err(TypeError::Mismatch {
                                expected: Ty::Float,
                                found: other,
                            }),
                        }
                    }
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
                    // @ exige tensores (mesmo elemento) dos dois lados; valida a forma
                    // (matmul 2D `[m,k] @ [k,n] -> [m,n]`) de modo gradual.
                    BinOp::MatMul => {
                        let elem = self.fresh();
                        // forma vazia aqui → o unify não compara formas (gradual).
                        self.unify(&lt, &Ty::Tensor(Box::new(elem.clone()), vec![]))?;
                        self.unify(&rt, &Ty::Tensor(Box::new(elem.clone()), vec![]))?;
                        let lt_r = self.resolve(&lt);
                        let rt_r = self.resolve(&rt);
                        let shape = crate::shape::matmul_shape(&lt_r, &rt_r)?;
                        Ok(Ty::Tensor(Box::new(self.resolve(&elem)), shape))
                    }
                    // `+`: numéricos OU concatenação de strings (como o runtime). Só
                    // `bool + bool` é que é erro.
                    BinOp::Add => {
                        self.unify(&lt, &rt)?;
                        let r = self.resolve(&lt);
                        if matches!(r, Ty::Bool) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: r });
                        }
                        Ok(r)
                    }
                    // `-`/`*`/`/`/`%`/`**`: só numéricos. `"a" - "b"` e `true * false`
                    // são erro (o runtime também os rejeita). Var/Dyn ficam permissivos.
                    BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                        self.unify(&lt, &rt)?;
                        let r = self.resolve(&lt);
                        if matches!(r, Ty::Bool | Ty::Str) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: r });
                        }
                        Ok(r)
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
