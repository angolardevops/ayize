//! Inferência por unificação (estilo Hindley-Milner, adaptado p/ tipagem gradual).

use crate::ty::Ty;

#[derive(Debug, Clone, PartialEq)]
pub enum TypeError {
    Mismatch { expected: Ty, found: Ty },
    Unknown(String),
    NotCallable(Ty),
    /// Formas de tensor incompatíveis (ex.: `[2,3] @ [4,5]`). `msg` aponta a causa raiz.
    ShapeMismatch { msg: String },
}

/// Estado da inferência: a tabela de substituições das variáveis de tipo.
#[derive(Default)]
pub struct Infer {
    subst: Vec<Option<Ty>>,
}

impl Infer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cria uma variável de tipo nova (`T0`, `T1`, ...).
    pub fn fresh(&mut self) -> Ty {
        self.subst.push(None);
        Ty::Var((self.subst.len() - 1) as u32)
    }

    /// Segue a cadeia de substituições até ao tipo concreto (ou variável livre).
    pub fn resolve(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Var(i) => match &self.subst[*i as usize] {
                Some(t) => self.resolve(t),
                None => ty.clone(),
            },
            _ => ty.clone(),
        }
    }

    /// O coração: força `a` e `b` a serem o mesmo tipo.
    pub fn unify(&mut self, a: &Ty, b: &Ty) -> Result<(), TypeError> {
        let (a, b) = (self.resolve(a), self.resolve(b));
        match (&a, &b) {
            // Tipagem gradual: `dyn` aceita qualquer coisa.
            (Ty::Dyn, _) | (_, Ty::Dyn) => Ok(()),

            // Dois iguais concretos: nada a fazer.
            (x, y) if x == y => Ok(()),

            // Uma variável livre liga-se ao outro tipo.
            (Ty::Var(i), other) | (other, Ty::Var(i)) => {
                self.subst[*i as usize] = Some(other.clone());
                Ok(())
            }

            // Tensores: unifica o elemento; a forma é verificada de modo gradual
            // (só quando AMBAS as formas estão especificadas) — ver `dims_match`.
            (Ty::Tensor(x, sx), Ty::Tensor(y, sy)) => {
                self.unify(x, y)?;
                if !sx.is_empty() && !sy.is_empty() && !crate::shape::shapes_match(sx, sy) {
                    return Err(TypeError::ShapeMismatch {
                        msg: format!(
                            "tensor shape mismatch: {} vs {}",
                            crate::shape::fmt_shape(sx),
                            crate::shape::fmt_shape(sy)
                        ),
                    });
                }
                Ok(())
            }
            // Estruturas: unifica recursivamente o interior.
            (Ty::List(x), Ty::List(y)) => self.unify(x, y),
            (Ty::Set(x), Ty::Set(y)) => self.unify(x, y),
            (Ty::Chan(x), Ty::Chan(y)) => self.unify(x, y),
            (Ty::Optional(x), Ty::Optional(y)) => self.unify(x, y),
            (Ty::Dict(k1, v1), Ty::Dict(k2, v2)) => {
                self.unify(k1, k2)?;
                self.unify(v1, v2)
            }
            (Ty::Result(t1, e1), Ty::Result(t2, e2)) => {
                self.unify(t1, t2)?;
                self.unify(e1, e2)
            }
            (Ty::Func(pa, ra), Ty::Func(pb, rb)) if pa.len() == pb.len() => {
                for (x, y) in pa.iter().zip(pb) {
                    self.unify(x, y)?;
                }
                self.unify(ra, rb)
            }

            // Tudo o resto: conflito → erro com AMBOS os tipos (para o diagnóstico).
            _ => Err(TypeError::Mismatch { expected: a, found: b }),
        }
    }
}
