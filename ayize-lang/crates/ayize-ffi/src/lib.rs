//! Chamadas a bibliotecas C (AEP-0037).
//!
//! Vive num crate à parte para que o `unsafe` do FFI fique todo num sítio pequeno, que se lê de uma
//! vez (regra 9 do AEP). O interpretador só vê a API segura: [`open`], [`Lib::func`] e [`Func::call`].
//!
//! «Segura» quer dizer que ESTE código não corrompe memória. O que a função C faz com os argumentos,
//! ou uma assinatura mal declarada pelo programa, fica fora do nosso alcance: é por isso que cada
//! biblioteca tem de ser autorizada ([`policy`]) antes de ser aberta.

pub mod policy;
#[cfg(all(unix, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "unix.rs"]
mod sys;
#[cfg(not(all(unix, any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[path = "unsupported.rs"]
mod sys;

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// O máximo de argumentos de uma função. Com 6, todos cabem em registos nas duas arquitecturas
/// suportadas, e uma só forma de chamada serve qualquer combinação de tipos (ver `unix.rs`).
pub const MAX_ARGS: usize = 6;

/// O que pode falhar. Quem chama escolhe o código de erro a partir da variante.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A biblioteca não foi autorizada.
    NotAllowed(String),
    /// A biblioteca ou a função não existe, ou não se consegue carregar.
    Load(String),
    /// A assinatura declarada não é suportada.
    Signature(String),
    /// Número de argumentos errado na chamada.
    Arity(String),
    /// Tipo de argumento errado na chamada.
    Type(String),
    /// Um valor que não cabe no tipo C, ou um resultado que não cabe no tipo da Ayize.
    Range(String),
}

/// Um tipo C da fronteira.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    I32,
    I64,
    U32,
    U64,
    F32,
    F64,
    Bool,
    Str,
    /// Só como tipo de retorno.
    Void,
}

impl Ty {
    pub const ALL: [Ty; 9] =
        [Ty::I32, Ty::I64, Ty::U32, Ty::U64, Ty::F32, Ty::F64, Ty::Bool, Ty::Str, Ty::Void];

    pub fn name(self) -> &'static str {
        match self {
            Ty::I32 => "i32",
            Ty::I64 => "i64",
            Ty::U32 => "u32",
            Ty::U64 => "u64",
            Ty::F32 => "f32",
            Ty::F64 => "f64",
            Ty::Bool => "bool",
            Ty::Str => "str",
            Ty::Void => "void",
        }
    }

    pub fn parse(s: &str) -> Option<Ty> {
        Ty::ALL.into_iter().find(|t| t.name() == s)
    }
}

/// Um valor da Ayize a caminho do C.
#[derive(Debug, Clone, Copy)]
pub enum Arg<'a> {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(&'a str),
    /// Qualquer outro tipo, com o seu nome (só para a mensagem de erro).
    Other(&'a str),
}

impl Arg<'_> {
    fn type_name(&self) -> &str {
        match self {
            Arg::Int(_) => "int",
            Arg::Float(_) => "float",
            Arg::Bool(_) => "bool",
            Arg::Str(_) => "string",
            Arg::Other(n) => n,
        }
    }
}

/// O que a função C devolveu.
#[derive(Debug, Clone, PartialEq)]
pub enum Ret {
    Int(i64),
    Float(f64),
    Bool(bool),
    /// `None` é o ponteiro nulo.
    Str(Option<String>),
    Void,
}

/// Uma biblioteca aberta. Nunca é fechada: uma [`Func`] guarda um endereço dentro dela, e
/// descarregá-la com funções vivas (ou com threads suas a correr) seria um acesso a memória libertada.
#[derive(Clone)]
pub struct Lib {
    name: Arc<str>,
    handle: usize,
    /// `None` se o programa declarou que a biblioteca suporta chamadas simultâneas.
    lock: Option<Arc<Mutex<()>>>,
}

/// Os trincos por biblioteca, pelo handle do sistema: abrir a mesma biblioteca duas vezes (com outro
/// nome, ou noutra tarefa) dá o mesmo handle, e por isso o mesmo trinco.
fn lock_for(handle: usize) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<usize, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut m = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner);
    m.entry(handle).or_default().clone()
}

/// Abre uma biblioteca autorizada. A autorização vem primeiro porque abrir já corre código dela (os
/// construtores).
pub fn open(name: &str, concurrent: bool) -> Result<Lib, Error> {
    let target = policy::authorise(name)?;
    let handle = sys::open(name, &target)?;
    let lock = (!concurrent).then(|| lock_for(handle));
    Ok(Lib { name: name.into(), handle, lock })
}

impl Lib {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Procura uma função e liga-lhe a assinatura que o programa declarou. O C não guarda assinaturas:
    /// não há como confirmar que está certa.
    pub fn func(&self, name: &str, args: &[Ty], ret: Ty) -> Result<Func, Error> {
        if args.len() > MAX_ARGS {
            return Err(Error::Signature(format!(
                "`{name}` is declared with {} arguments; at most {MAX_ARGS} are supported",
                args.len()
            )));
        }
        if args.contains(&Ty::Void) {
            return Err(Error::Signature(format!("`{name}`: `void` is only valid as the return type")));
        }
        let cname = CString::new(name)
            .map_err(|_| Error::Signature("a function name cannot contain a NUL byte".to_string()))?;
        let addr = sys::symbol(self.handle, &cname).ok_or_else(|| {
            Error::Load(format!("library `{}` has no function `{name}`", self.name))
        })?;
        Ok(Func { name: name.into(), addr, args: args.into(), ret, lock: self.lock.clone() })
    }
}

/// Uma função C com a sua assinatura.
pub struct Func {
    name: Arc<str>,
    addr: usize,
    args: Box<[Ty]>,
    ret: Ty,
    lock: Option<Arc<Mutex<()>>>,
}

/// Os argumentos já convertidos: os inteiros e ponteiros de um lado, os decimais do outro, como a
/// convenção de chamada os quer. `keep` mantém vivas as cópias das strings durante a chamada.
#[derive(Default)]
struct Regs {
    ints: [u64; MAX_ARGS],
    floats: [f64; MAX_ARGS],
    keep: Vec<CString>,
}

/// Argumentos verificados e convertidos, prontos para [`Func::invoke`].
pub struct Prepared(Regs);

impl Func {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn arity(&self) -> usize {
        self.args.len()
    }

    /// Verifica e converte os argumentos. Separado de [`Func::invoke`] para que os erros do programa
    /// saiam antes de largar o escalonador.
    pub fn prepare(&self, args: &[Arg]) -> Result<Prepared, Error> {
        if args.len() != self.args.len() {
            return Err(Error::Arity(format!(
                "`{}` expects {} argument(s), got {}",
                self.name,
                self.args.len(),
                args.len()
            )));
        }
        let mut r = Regs::default();
        let (mut ni, mut nf) = (0, 0);
        for (i, (a, ty)) in args.iter().zip(&self.args).enumerate() {
            let range = |v: &dyn std::fmt::Display| {
                Error::Range(format!("`{}` argument {}: {v} does not fit in {}", self.name, i + 1, ty.name()))
            };
            let word = match (ty, a) {
                // A extensão do sinal até 64 bits é o que o ABI da Apple exige de quem chama; nos
                // outros os bits altos são ignorados.
                (Ty::I32, Arg::Int(n)) => i32::try_from(*n).map_err(|_| range(n))? as i64 as u64,
                (Ty::U32, Arg::Int(n)) => u32::try_from(*n).map_err(|_| range(n))? as u64,
                (Ty::I64, Arg::Int(n)) => *n as u64,
                (Ty::U64, Arg::Int(n)) => u64::try_from(*n).map_err(|_| range(n))?,
                (Ty::Bool, Arg::Bool(b)) => *b as u64,
                (Ty::Str, Arg::Str(s)) => {
                    let c = CString::new(*s).map_err(|_| {
                        Error::Range(format!(
                            "`{}` argument {}: the string contains a NUL byte, which would cut it short in C",
                            self.name,
                            i + 1
                        ))
                    })?;
                    let p = c.as_ptr() as u64;
                    r.keep.push(c);
                    p
                }
                (Ty::F64 | Ty::F32, Arg::Int(_) | Arg::Float(_)) => {
                    let v = match a {
                        Arg::Int(n) => *n as f64,
                        Arg::Float(f) => *f,
                        _ => unreachable!("guarded by the outer pattern"),
                    };
                    r.floats[nf] = if *ty == Ty::F32 {
                        let s = v as f32;
                        if s.is_infinite() && v.is_finite() {
                            return Err(range(&v));
                        }
                        // Um `float` vai nos 32 bits baixos do registo de 64.
                        f64::from_bits(s.to_bits() as u64)
                    } else {
                        v
                    };
                    nf += 1;
                    continue;
                }
                _ => {
                    return Err(Error::Type(format!(
                        "`{}` argument {} must be {}, got {}",
                        self.name,
                        i + 1,
                        ty.name(),
                        a.type_name()
                    )))
                }
            };
            r.ints[ni] = word;
            ni += 1;
        }
        Ok(Prepared(r))
    }

    /// Chama a função. Uma de cada vez por biblioteca, salvo `concurrent`.
    pub fn invoke(&self, args: Prepared) -> Result<Ret, Error> {
        let raw = {
            // Um pânico não deixa estado a meio aqui: o trinco não guarda dados.
            let _one = self.lock.as_ref().map(|l| l.lock().unwrap_or_else(PoisonError::into_inner));
            // A string devolvida copia-se ainda com o trinco: muitas bibliotecas devolvem um buffer
            // interno que a chamada seguinte reescreve.
            sys::call(self.addr, &args.0.ints, &args.0.floats, self.ret)
        };
        drop(args);
        match raw {
            sys::Raw::Word(w) => Ok(match self.ret {
                Ty::I32 => Ret::Int(w as i32 as i64),
                Ty::U32 => Ret::Int(w as u32 as i64),
                Ty::I64 => Ret::Int(w as i64),
                Ty::U64 => Ret::Int(i64::try_from(w).map_err(|_| {
                    Error::Range(format!(
                        "`{}` returned {w}, which does not fit in int (declare the return type as ffi.i64 to get the same bits)",
                        self.name
                    ))
                })?),
                // Só o byte baixo está definido num `bool` devolvido.
                Ty::Bool => Ret::Bool(w as u8 != 0),
                _ => Ret::Void,
            }),
            sys::Raw::Float(f) => Ok(Ret::Float(f)),
            sys::Raw::Str(None) => Ok(Ret::Str(None)),
            sys::Raw::Str(Some(b)) => String::from_utf8(b)
                .map(|s| Ret::Str(Some(s)))
                .map_err(|_| Error::Range(format!("`{}` returned a string that is not valid UTF-8", self.name))),
        }
    }

    pub fn call(&self, args: &[Arg]) -> Result<Ret, Error> {
        self.invoke(self.prepare(args)?)
    }
}

#[cfg(all(test, unix, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests;
