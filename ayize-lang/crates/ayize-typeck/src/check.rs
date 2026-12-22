//! Verificação de tipos das expressões, sobre a AST do `ayize-parser`.

use crate::infer::{Infer, TypeError};
use crate::ty::Ty;
use ayize_parser::ast::{BinOp, CallArg, Expr, Type, UnOp};
use std::collections::HashMap;

/// Converte uma anotação de tipo da sintaxe (`ast::Type`) no tipo interno (`Ty`).
/// Os nomes primitivos conhecidos viram tipos concretos; o resto fica `Named`.
pub fn ty_of_annotation(t: &Type) -> Ty {
    match t {
        // Genéricos apagados: os argumentos (`Result<int, string>`) não entram.
        Type::Applied(n, _) => ty_of_annotation(&Type::Named(n.clone())),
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
    fns: HashMap<String, FnSig>,
}

/// Assinatura anotada de uma função de topo. Em `params`/`ret`, um parâmetro de tipo
/// aparece como `Ty::Named("T")`, e o seu nome está em `generics` com os bounds.
#[derive(Clone, Debug, Default)]
pub struct FnSig {
    pub params: Vec<Option<Ty>>,
    pub ret: Option<Ty>,
    /// `(nome, tem bounds?)` dos parâmetros de tipo (`fn f<T: Show, U>` → T com, U sem).
    pub generics: Vec<(String, bool)>,
}

/// Troca os parâmetros de tipo `tps` por `Dyn` (o corpo de uma função genérica vê `T`
/// como gradual: os tipos são apagados, não há monomorfização).
pub fn erase_generics(t: &Ty, tps: &[String]) -> Ty {
    if tps.is_empty() {
        return t.clone();
    }
    let e = |x: &Ty| Box::new(erase_generics(x, tps));
    match t {
        Ty::Named(n) if tps.iter().any(|tp| tp == n) => Ty::Dyn,
        Ty::Tensor(x, d) => Ty::Tensor(e(x), d.clone()),
        Ty::Chan(x) => Ty::Chan(e(x)),
        Ty::List(x) => Ty::List(e(x)),
        Ty::Set(x) => Ty::Set(e(x)),
        Ty::Optional(x) => Ty::Optional(e(x)),
        Ty::Dict(k, v) => Ty::Dict(e(k), e(v)),
        Ty::Result(a, b) => Ty::Result(e(a), e(b)),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| erase_generics(x, tps)).collect()),
        Ty::Func(ps, r) => Ty::Func(ps.iter().map(|x| erase_generics(x, tps)).collect(), e(r)),
        other => other.clone(),
    }
}

/// Um primitivo concreto (o que a ligação conservadora de `T` aceita fixar).
fn concrete_prim(t: &Ty) -> bool {
    matches!(t, Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Char)
}

/// Liga os parâmetros de tipo de `pat` (a anotação do parâmetro) ao tipo `found` do
/// argumento, de forma CONSERVADORA: só primitivos concretos fixam um `T`, e só um
/// primitivo concreto diferente o contradiz (`int` e `float` combinam em `float`, como
/// o alargamento do runtime). Tudo o resto (dyn, structs, variáveis livres) passa.
/// `Err((T, ligado, encontrado))` no conflito.
fn bind_generics(
    pat: &Ty,
    found: &Ty,
    generics: &[(String, bool)],
    bound: &mut HashMap<String, Ty>,
) -> Result<(), (String, Ty, Ty)> {
    match (pat, found) {
        (Ty::Named(n), f) if generics.iter().any(|(g, _)| g == n) => {
            if !concrete_prim(f) {
                return Ok(());
            }
            match bound.get(n).cloned() {
                None => {
                    bound.insert(n.clone(), f.clone());
                }
                Some(b) if b == *f => {}
                Some(Ty::Int) if *f == Ty::Float => {
                    bound.insert(n.clone(), Ty::Float);
                }
                Some(Ty::Float) if *f == Ty::Int => {}
                Some(b) => return Err((n.clone(), b, f.clone())),
            }
            Ok(())
        }
        (Ty::List(p), Ty::List(f)) | (Ty::Optional(p), Ty::Optional(f)) | (Ty::Chan(p), Ty::Chan(f)) => {
            bind_generics(p, f, generics, bound)
        }
        (Ty::Tuple(ps), Ty::Tuple(fs)) if ps.len() == fs.len() => {
            ps.iter().zip(fs).try_for_each(|(p, f)| bind_generics(p, f, generics, bound))
        }
        _ => Ok(()),
    }
}

/// O retorno de uma chamada genérica com os `T` já ligados substituídos; `T` por ligar
/// fica `Dyn`.
fn instantiate(t: &Ty, bound: &HashMap<String, Ty>) -> Ty {
    match t {
        Ty::Named(n) => bound.get(n).cloned().unwrap_or(Ty::Dyn),
        Ty::List(x) => Ty::List(Box::new(instantiate(x, bound))),
        Ty::Optional(x) => Ty::Optional(Box::new(instantiate(x, bound))),
        other => other.clone(),
    }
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
        self.fns.insert(name.into(), FnSig { params, ret, generics: Vec::new() });
    }
    /// Regista a assinatura de uma função GENÉRICA (`generics` = os seus `T`).
    pub fn define_generic_fn(&mut self, name: &str, sig: FnSig) {
        self.fns.insert(name.into(), sig);
    }
    /// Um nome local (parâmetro, `let`) sombreia a função de topo homónima.
    pub fn shadow_fn(&mut self, name: &str) {
        self.fns.remove(name);
    }
    pub fn fn_sig(&self, name: &str) -> Option<&FnSig> {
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
                let Some((fname, FnSig { params, ret, generics })) = sig else {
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
                // Genéricos: cada chamada liga os seus `T` de novo (instanciação por
                // chamada). `pair(1, "x")` com `fn pair<T>(a: T, b: T)` é demonstrável.
                let mut bound: HashMap<String, Ty> = HashMap::new();
                for (i, arg) in positional.enumerate() {
                    let CallArg::Positional(e) = arg else { break };
                    let found = self.check_expr(e, env)?;
                    let found = self.resolve(&found);
                    if !generics.is_empty() {
                        if let Some(Some(pat)) = params.get(i) {
                            // Um primitivo nunca satisfaz um contrato (o runtime só
                            // aceita structs com os métodos): `T: Show` com `3` falha.
                            if let Ty::Named(n) = pat {
                                if generics.iter().any(|(g, has_bounds)| g == n && *has_bounds)
                                    && concrete_prim(&found)
                                {
                                    return Err(TypeError::Annotated {
                                        msg: format!(
                                            "argument {} of `{fname}`: {} does not satisfy the bounds of type parameter `{n}` (a contract is satisfied only by a struct with its methods)",
                                            i + 1,
                                            crate::ty::display_ty(&found)
                                        ),
                                    });
                                }
                            }
                            if let Err((n, was, now)) = bind_generics(pat, &found, &generics, &mut bound) {
                                return Err(TypeError::Annotated {
                                    msg: format!(
                                        "argument {} of `{fname}`: type parameter `{n}` is {} from an earlier argument, found {}",
                                        i + 1,
                                        crate::ty::display_ty(&was),
                                        crate::ty::display_ty(&now)
                                    ),
                                });
                            }
                        }
                        continue;
                    }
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
                let ret = match (&ret, generics.is_empty()) {
                    (Some(r), false) => Some(instantiate(r, &bound)),
                    _ => ret,
                };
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
