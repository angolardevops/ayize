//! Verificação de tipos das expressões, sobre a AST do `ayize-parser`.

use crate::infer::{Infer, TypeError};
use crate::ty::Ty;
use ayize_parser::ast::{BinOp, CallArg, Expr, Type, UnOp};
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
    /// Assinaturas anotadas das funções de topo: `nome → (tipos dos params, retorno)`.
    /// Só alimentam a verificação CONSERVADORA de primitivos em chamadas diretas
    /// `f(args)` (ver [`prim_conflict`]); um nome local que sombreia a função sai daqui.
    fns: HashMap<String, (Vec<Option<Ty>>, Option<Ty>)>,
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
    /// Regista a assinatura anotada de uma função de topo.
    pub fn define_fn(&mut self, name: &str, params: Vec<Option<Ty>>, ret: Option<Ty>) {
        self.fns.insert(name.into(), (params, ret));
    }
    /// Um nome local (parâmetro, `let`) sombreia a função de topo homónima.
    pub fn shadow_fn(&mut self, name: &str) {
        self.fns.remove(name);
    }
    pub fn fn_sig(&self, name: &str) -> Option<&(Vec<Option<Ty>>, Option<Ty>)> {
        self.fns.get(name)
    }
}

/// `true` se `found` (já resolvido) CONTRADIZ a anotação primitiva `expected` — só
/// quando ambos são primitivos concretos (int/float/bool/string, ou `nil`). Conservador
/// (sem falsos positivos no modo gradual): `int` serve onde se pede `float` (o runtime
/// aceita o alargamento), e tudo o que não é primitivo conhecido fica de fora.
pub fn prim_conflict(expected: &Ty, found: &Ty) -> bool {
    let prim = |t: &Ty| matches!(t, Ty::Int | Ty::Float | Ty::Bool | Ty::Str);
    match expected {
        Ty::Optional(inner) => match found {
            Ty::Optional(_) => false,
            f => prim(inner) && prim(f) && prim_conflict(inner, f),
        },
        e if prim(e) => match found {
            Ty::Optional(_) => true, // `nil` onde se pede um primitivo não-opcional
            f if prim(f) => !(e == f || (*e == Ty::Float && *f == Ty::Int)),
            _ => false,
        },
        _ => false,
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
            Expr::Ident(n, _) => env.lookup(n).ok_or_else(|| TypeError::Unknown(n.clone())),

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
                    // `+`/`-`/`*`/`/`: elemento-a-elemento sobre tensores, com
                    // broadcasting ESTÁTICO (`shape::broadcast_dims` — o espelho do
                    // `linalg::ewise` do runtime). Tensor ⊗ Tensor unifica só os
                    // ELEMENTOS e difunde as formas (NÃO unify(lt, rt): a unificação
                    // exige formas iguais e rejeitaria `[2,3] + [3]`, que o runtime
                    // aceita). Tensor ⊗ escalar (int/float/dyn) promove: o resultado
                    // é o tensor — como a promoção rank-0 do runtime.
                    // No caminho não-tensor: `+` aceita numéricos OU concatenação de
                    // strings; `-`/`*`/`/` só numéricos. Var/Dyn ficam permissivos.
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                        let lr = self.resolve(&lt);
                        let rr = self.resolve(&rt);
                        match (&lr, &rr) {
                            (Ty::Tensor(le, ls), Ty::Tensor(re, rs)) => {
                                self.unify(le, re)?;
                                let shape = crate::shape::broadcast_dims(ls, rs)?;
                                Ok(Ty::Tensor(Box::new(self.resolve(le)), shape))
                            }
                            (Ty::Tensor(..), Ty::Int | Ty::Float | Ty::Dyn) => Ok(lr),
                            (Ty::Int | Ty::Float | Ty::Dyn, Ty::Tensor(..)) => Ok(rr),
                            _ => {
                                self.unify(&lt, &rt)?;
                                let r = self.resolve(&lt);
                                let bad = if matches!(op, BinOp::Add) {
                                    matches!(r, Ty::Bool)
                                } else {
                                    matches!(r, Ty::Bool | Ty::Str)
                                };
                                if bad {
                                    return Err(TypeError::Mismatch { expected: Ty::Int, found: r });
                                }
                                Ok(r)
                            }
                        }
                    }
                    // `%`/`**`: só numéricos escalares — o runtime NÃO tem kernel de
                    // tensor para estes operadores, por isso um operando tensor
                    // CONHECIDO é rejeitado aqui (nada de accept-but-crash).
                    BinOp::Mod | BinOp::Pow => {
                        let lr = self.resolve(&lt);
                        let rr = self.resolve(&rt);
                        if matches!(lr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: lr });
                        }
                        if matches!(rr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: rr });
                        }
                        self.unify(&lt, &rt)?;
                        let r = self.resolve(&lt);
                        if matches!(r, Ty::Bool | Ty::Str) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: r });
                        }
                        Ok(r)
                    }
                    // Comparações devolvem bool. Em TENSORES: `<`/`>`/`<=`/`>=` são
                    // REJEITADOS estaticamente (o runtime não tem kernel de comparação
                    // — accept-but-crash fechado, como %/**); `==`/`!=` unificam só os
                    // ELEMENTOS (a igualdade estrutural de runtime compara qualquer
                    // par de shapes e devolve false — shape mismatch não é erro aqui).
                    BinOp::Eq | BinOp::Ne => {
                        let (lr, rr) = (self.resolve(&lt), self.resolve(&rt));
                        if let (Ty::Tensor(le, _), Ty::Tensor(re, _)) = (&lr, &rr) {
                            self.unify(le, re)?;
                            return Ok(Ty::Bool);
                        }
                        self.unify(&lt, &rt)?;
                        Ok(Ty::Bool)
                    }
                    BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        let (lr, rr) = (self.resolve(&lt), self.resolve(&rt));
                        if matches!(lr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: lr });
                        }
                        if matches!(rr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: rr });
                        }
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
                    // `a in b` — pertença; devolve sempre bool (o contentor fica gradual).
                    BinOp::In => Ok(Ty::Bool),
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

            // Chamada DIRETA a uma função de topo com anotações: os argumentos
            // posicionais cujo tipo é um primitivo conhecido têm de respeitar as
            // anotações primitivas (o runtime verifica o resto: E0554). O resultado é
            // o retorno anotado se for primitivo (o runtime garante-o: E0555).
            Expr::Call { callee, args } => {
                let sig = match callee.as_ref() {
                    Expr::Ident(fname, _) => env.fn_sig(fname).cloned().map(|s| (fname.clone(), s)),
                    _ => None,
                };
                let Some((fname, (params, ret))) = sig else {
                    // Chamada sem assinatura conhecida (`print(...)`, métodos, closures):
                    // continua dinâmica, mas os ARGUMENTOS são visitados para apanhar
                    // chamadas anotadas aninhadas (`print(add("x", 1))`). Só os erros de
                    // anotação sobem — os restantes ficam como antes (sem novos falsos +).
                    for arg in args {
                        let (CallArg::Positional(e) | CallArg::Named(_, e)) = arg;
                        if let Err(err @ TypeError::Annotated { .. }) = self.check_expr(e, env) {
                            return Err(err);
                        }
                    }
                    return Ok(Ty::Dyn);
                };
                let positional = args.iter().take_while(|a| matches!(a, CallArg::Positional(_)));
                for (i, arg) in positional.enumerate() {
                    let CallArg::Positional(e) = arg else { break };
                    let found = self.check_expr(e, env)?;
                    let found = self.resolve(&found);
                    if let Some(Some(expected)) = params.get(i) {
                        if prim_conflict(expected, &found) {
                            return Err(TypeError::Annotated {
                                msg: format!(
                                    "argument {} of `{fname}` expects {}, found {}",
                                    i + 1,
                                    crate::ty::display_ty(expected),
                                    crate::ty::display_ty(&found)
                                ),
                            });
                        }
                    }
                }
                Ok(match ret {
                    Some(t @ (Ty::Int | Ty::Float | Ty::Bool | Ty::Str)) => t,
                    _ => Ty::Dyn,
                })
            }
            // Índices e campos ficam dinâmicos nesta fase do tutor.
            _ => Ok(Ty::Dyn),
        }
    }
}
