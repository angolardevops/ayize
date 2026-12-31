//! Chamadas a bibliotecas C (AEP-0037).
//!
//! Vive num crate à parte para que o `unsafe` do FFI fique todo num sítio pequeno, que se lê de uma
//! vez (regra 9 do AEP). O interpretador só vê a API segura: [`open`], [`Lib::func`] e [`Func::call`].
//!
//! «Segura» quer dizer que ESTE código não corrompe memória. O que a função C faz com os argumentos,
//! ou uma assinatura mal declarada pelo programa, fica fora do nosso alcance: é por isso que cada
//! biblioteca tem de ser autorizada ([`policy`]) antes de ser aberta.

mod mem;
pub mod policy;
// Um executável musl estático compila o `dlopen`, mas ele falha sempre: conta como não ter FFI, para o
// erro dizer a razão. As condições são as de `ayize_target::supports` para `Feature::Ffi`.
#[cfg(all(unix, not(all(target_env = "musl", target_feature = "crt-static")), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "unix.rs"]
mod sys;
#[cfg(not(all(unix, not(all(target_env = "musl", target_feature = "crt-static")), any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[path = "unsupported.rs"]
mod sys;

pub use mem::{Buffer, Ptr};
use std::collections::HashMap;
use std::ffi::CString;
use std::marker::PhantomData;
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
    /// Só como argumento: um ponteiro devolvido não traz o comprimento.
    Bytes,
    Ptr,
    /// Só como tipo de retorno.
    Void,
}

impl Ty {
    #[rustfmt::skip]
    pub const ALL: [Ty; 11] = [
        Ty::I32, Ty::I64, Ty::U32, Ty::U64, Ty::F32, Ty::F64, Ty::Bool, Ty::Str, Ty::Bytes, Ty::Ptr, Ty::Void,
    ];

    /// O tamanho em memória, para os tipos que se podem ler e escrever num [`Buffer`].
    pub(crate) fn size(self) -> Option<usize> {
        match self {
            Ty::Bool => Some(1),
            Ty::I32 | Ty::U32 | Ty::F32 => Some(4),
            Ty::I64 | Ty::U64 | Ty::F64 | Ty::Ptr => Some(8),
            Ty::Str | Ty::Bytes | Ty::Void => None,
        }
    }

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
            Ty::Bytes => "bytes",
            Ty::Ptr => "ptr",
            Ty::Void => "void",
        }
    }

    pub fn parse(s: &str) -> Option<Ty> {
        Ty::ALL.into_iter().find(|t| t.name() == s)
    }
}

/// Um valor da Ayize a caminho do C.
#[derive(Clone, Copy)]
pub enum Arg<'a> {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(&'a str),
    Bytes(&'a [u8]),
    Buffer(&'a Buffer),
    Ptr(&'a Ptr),
    /// O ponteiro nulo.
    Nil,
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
            Arg::Bytes(_) => "bytes",
            Arg::Buffer(_) => "a buffer",
            Arg::Ptr(_) => "a pointer",
            Arg::Nil => "nil",
            Arg::Other(n) => n,
        }
    }
}

/// O que a função C devolveu.
pub enum Ret {
    Int(i64),
    Float(f64),
    Bool(bool),
    /// `None` é o ponteiro nulo.
    Str(Option<String>),
    /// `None` é o ponteiro nulo.
    Ptr(Option<Ptr>),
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

impl PartialEq for Lib {
    fn eq(&self, other: &Lib) -> bool {
        self.handle == other.handle
    }
}

impl std::fmt::Debug for Lib {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lib({})", self.name)
    }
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
        if ret == Ty::Bytes {
            return Err(Error::Signature(format!(
                "`{name}`: `bytes` cannot be a return type, a C pointer does not carry its length (return ptr, and copy it into a buffer)"
            )));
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
/// convenção de chamada os quer. `strs` e `blobs` mantêm vivas as cópias durante a chamada.
#[derive(Default)]
struct Regs {
    ints: [u64; MAX_ARGS],
    floats: [f64; MAX_ARGS],
    strs: Vec<CString>,
    blobs: Vec<Box<[u8]>>,
}

/// Argumentos verificados e convertidos, prontos para [`Func::invoke`]. O tempo de vida é o dos valores
/// de origem: os buffers e os ponteiros vão pelo endereço, e têm de existir até à chamada.
pub struct Prepared<'a>(Regs, PhantomData<&'a ()>);

impl Func {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn arity(&self) -> usize {
        self.args.len()
    }

    /// Verifica e converte os argumentos. Separado de [`Func::invoke`] para que os erros do programa
    /// saiam antes de largar o escalonador.
    pub fn prepare<'a>(&self, args: &[Arg<'a>]) -> Result<Prepared<'a>, Error> {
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
            let what = || format!("`{}` argument {}", self.name, i + 1);
            let word = match (ty, a) {
                (Ty::Str, Arg::Str(s)) => {
                    let c = CString::new(*s).map_err(|_| {
                        Error::Range(format!(
                            "{}: the string contains a NUL byte, which would cut it short in C",
                            what()
                        ))
                    })?;
                    let p = c.as_ptr() as u64;
                    r.strs.push(c);
                    p
                }
                // Uma cópia: o `bytes` é imutável e pode estar partilhado, e o C não promete não escrever.
                (Ty::Bytes, Arg::Bytes(b)) => {
                    let c: Box<[u8]> = (*b).into();
                    let p = c.as_ptr() as u64;
                    r.blobs.push(c);
                    p
                }
                (Ty::Bytes, Arg::Buffer(b)) => b.addr(),
                (Ty::F64 | Ty::F32, _) => {
                    // Um `float` vai nos 32 bits baixos do registo de 64, que é onde `encode` o põe.
                    r.floats[nf] = f64::from_bits(encode(*ty, a, &what)?);
                    nf += 1;
                    continue;
                }
                _ => encode(*ty, a, &what)?,
            };
            r.ints[ni] = word;
            ni += 1;
        }
        Ok(Prepared(r, PhantomData))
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
            sys::Raw::Word(w) => decode(self.ret, w, &|| format!("`{}` returned", self.name)),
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

    /// Chama a função como destrutor de `addr`. Ignora o que devolver (um `sqlite3_close` devolve um
    /// código): num `Drop` não há a quem o entregar.
    fn free(&self, addr: usize) {
        let _one = self.lock.as_ref().map(|l| l.lock().unwrap_or_else(PoisonError::into_inner));
        let mut ints = [0; MAX_ARGS];
        ints[0] = addr as u64;
        sys::call(self.addr, &ints, &[0.0; MAX_ARGS], Ty::Void);
    }
}

impl Lib {
    /// Liga a `p` a função desta biblioteca que o liberta.
    pub fn own(&self, p: &Ptr, free: &str) -> Result<(), Error> {
        p.own(self.func(free, &[Ty::Ptr], Ty::Void)?)
    }
}

/// Um valor de tamanho fixo nos bits que o C espera, para um registo ou para um [`Buffer`]. `what` diz
/// onde, na mensagem de erro.
fn encode(ty: Ty, a: &Arg, what: &dyn Fn() -> String) -> Result<u64, Error> {
    let range = |v: &dyn std::fmt::Display| Error::Range(format!("{}: {v} does not fit in {}", what(), ty.name()));
    let real = |v: f64| {
        if ty == Ty::F64 {
            return Ok(v.to_bits());
        }
        let s = v as f32;
        if s.is_infinite() && v.is_finite() {
            return Err(range(&v));
        }
        Ok(s.to_bits() as u64)
    };
    Ok(match (ty, a) {
        // A extensão do sinal até 64 bits é o que o ABI da Apple exige de quem chama; nos outros os
        // bits altos são ignorados.
        (Ty::I32, Arg::Int(n)) => i32::try_from(*n).map_err(|_| range(n))? as i64 as u64,
        (Ty::U32, Arg::Int(n)) => u32::try_from(*n).map_err(|_| range(n))? as u64,
        (Ty::I64, Arg::Int(n)) => *n as u64,
        (Ty::U64, Arg::Int(n)) => u64::try_from(*n).map_err(|_| range(n))?,
        (Ty::Bool, Arg::Bool(b)) => *b as u64,
        (Ty::F32 | Ty::F64, Arg::Int(n)) => real(*n as f64)?,
        (Ty::F32 | Ty::F64, Arg::Float(f)) => real(*f)?,
        (Ty::Ptr, Arg::Nil) => 0,
        (Ty::Ptr, Arg::Buffer(b)) => b.addr(),
        (Ty::Ptr, Arg::Ptr(p)) => p.addr().map_err(|e| match e {
            Error::Range(m) => Error::Range(format!("{}: {m}", what())),
            e => e,
        })?,
        _ => return Err(Error::Type(format!("{} must be {}, got {}", what(), ty.name(), a.type_name()))),
    })
}

/// O inverso de [`encode`].
fn decode(ty: Ty, w: u64, what: &dyn Fn() -> String) -> Result<Ret, Error> {
    Ok(match ty {
        Ty::I32 => Ret::Int(w as i32 as i64),
        Ty::U32 => Ret::Int(w as u32 as i64),
        Ty::I64 => Ret::Int(w as i64),
        Ty::U64 => Ret::Int(i64::try_from(w).map_err(|_| {
            Error::Range(format!("{} {w}, which does not fit in int (use ffi.i64 to get the same bits)", what()))
        })?),
        Ty::F32 => Ret::Float(f32::from_bits(w as u32) as f64),
        Ty::F64 => Ret::Float(f64::from_bits(w)),
        // Só o byte baixo está definido num `bool`.
        Ty::Bool => Ret::Bool(w as u8 != 0),
        Ty::Ptr => Ret::Ptr((w != 0).then(|| Ptr::new(w as usize))),
        Ty::Str | Ty::Bytes | Ty::Void => Ret::Void,
    })
}

impl Buffer {
    /// O valor de tipo `ty` na posição `at`.
    pub fn get(&self, ty: Ty, at: usize) -> Result<Ret, Error> {
        decode(ty, self.load(ty, at)?, &|| format!("the buffer has at offset {at}"))
    }

    pub fn set(&self, ty: Ty, at: usize, v: &Arg) -> Result<(), Error> {
        if ty.size().is_none() {
            return self.store(ty, at, 0);
        }
        self.store(ty, at, encode(ty, v, &|| "`set` value".to_string())?)
    }
}

#[cfg(all(test, unix, not(all(target_env = "musl", target_feature = "crt-static")), any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests;
