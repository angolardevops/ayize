//! Inferência por unificação (estilo Hindley-Milner, adaptado p/ tipagem gradual).

use crate::ty::Ty;

#[derive(Debug, Clone, PartialEq)]
pub enum TypeError {
    Mismatch { expected: Ty, found: Ty },
    Unknown(String),
    NotCallable(Ty),
    /// Formas de tensor incompatíveis (ex.: `[2,3] @ [4,5]`). `msg` aponta a causa raiz.
    ShapeMismatch { msg: String },
    /// Tipo infinito: uma variável tentaria conter-se a si mesma (`T = List<T>`).
    /// O occurs-check apanha isto em vez de a substituição entrar em recursão sem fim.
    Infinite { msg: String },
    /// Um literal/valor de tipo primitivo CONHECIDO contradiz uma anotação de função
    /// (argumento ou retorno). `msg` já nomeia a função e o parâmetro.
    Annotated { msg: String },
    /// Um erro com código próprio (ex.: E0579, a aridade de um construtor de enum — o
    /// mesmo código que o runtime daria).
    Coded { code: &'static str, msg: String },
}

/// Estado da inferência: a tabela de substituições das variáveis de tipo.
#[derive(Default)]
pub struct Infer {
    subst: Vec<Option<Ty>>,
    /// Avisos `(código, mensagem)` encontrados durante a inferência (ex.: W0026, um
    /// campo de construtor com o tipo errado): não interrompem a verificação.
    pub warns: Vec<(&'static str, String)>,
    /// Os lambdas encontrados, por verificar: os statements do corpo dão diagnósticos próprios, com a sua
    /// posição, e quem chama é que os sabe verificar (`program::checked`).
    pub(crate) lambdas: Vec<LambdaBody>,
}

/// O corpo de um lambda, com o que se sabe dele no sítio onde está escrito.
pub(crate) struct LambdaBody {
    pub body: std::sync::Arc<ayize_parser::ast::Block>,
    /// Com os parâmetros já ligados.
    pub env: crate::check::TypeEnv,
    /// O que cada `return` tem de devolver: a anotação do lambda, ou o que se espera dele.
    pub ret: Option<LambdaRet>,
}

pub(crate) enum LambdaRet {
    /// O anotado, e os parâmetros de tipo da função.
    Declared(ayize_parser::ast::Type, Vec<String>),
    Expected(Ty),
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

    /// `ty` resolvido até ao fundo; uma variável que ficou livre passa a `Dyn`. Um tipo que
    /// sai desta inferência (para o ambiente) tem de passar por aqui: as variáveis só têm
    /// sentido na tabela que as criou.
    pub fn zonk(&self, ty: &Ty) -> Ty {
        let z = |t: &Ty| Box::new(self.zonk(t));
        match self.resolve(ty) {
            Ty::Var(_) => Ty::Dyn,
            Ty::Tensor(x, d) => Ty::Tensor(z(&x), d),
            Ty::Chan(x) => Ty::Chan(z(&x)),
            Ty::List(x) => Ty::List(z(&x)),
            Ty::Set(x) => Ty::Set(z(&x)),
            Ty::Optional(x) => Ty::Optional(z(&x)),
            Ty::Dict(k, v) => Ty::Dict(z(&k), z(&v)),
            Ty::Result(a, b) => Ty::Result(z(&a), z(&b)),
            Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| self.zonk(x)).collect()),
            Ty::Func(ps, r) => Ty::Func(ps.iter().map(|x| self.zonk(x)).collect(), z(&r)),
            t => t,
        }
    }

    /// `var` ocorre dentro de `ty`? (occurs-check, com `resolve` para seguir ligações).
    fn occurs(&self, var: u32, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Var(j) => j == var,
            Ty::List(x) | Ty::Set(x) | Ty::Chan(x) | Ty::Optional(x) => self.occurs(var, &x),
            Ty::Tensor(x, _) => self.occurs(var, &x),
            Ty::Dict(k, v) | Ty::Result(k, v) => self.occurs(var, &k) || self.occurs(var, &v),
            Ty::Tuple(xs) => xs.iter().any(|t| self.occurs(var, t)),
            Ty::Func(ps, r) => ps.iter().any(|t| self.occurs(var, t)) || self.occurs(var, &r),
            _ => false,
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

            // Uma variável livre liga-se ao outro tipo — mas só depois do occurs-check:
            // ligar `T` a algo que contém `T` criaria um tipo infinito e faria o
            // `resolve` recorrer sem fim (stack overflow). Apanha-se como erro.
            (Ty::Var(i), other) | (other, Ty::Var(i)) => {
                if self.occurs(*i, other) {
                    return Err(TypeError::Infinite {
                        msg: format!("cannot construct an infinite type (T{i} occurs within itself)"),
                    });
                }
                self.subst[*i as usize] = Some(other.clone());
                Ok(())
            }

            // Tensores: unifica o elemento; a forma é verificada de modo gradual
            // (só quando AMBAS as formas estão especificadas) — ver `dims_match`.
            // ATENÇÃO: a unificação exige formas EXACTAS (mesmo rank, dims
            // compatíveis) de propósito — é a regra de atribuição/anotação
            // (`let t: tensor<f32>[2,3] = ...`). O broadcasting é regra dos
            // OPERADORES elemento-a-elemento e vive em `shape::broadcast_dims`
            // (usado no Binary do check.rs) — não "consertar" isto para difundir.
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
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
                xs.iter().zip(ys).try_for_each(|(x, y)| self.unify(x, y))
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
