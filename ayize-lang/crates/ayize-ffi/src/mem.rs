//! A memória que o programa partilha com o C (AEP-0037 F2): buffers que o C pode escrever, e ponteiros
//! opacos com destrutor. Sem `unsafe`: aqui só se guardam endereços; quem os usa é o C.

use crate::{Error, Func, Ty};
use std::cell::Cell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Memória da Ayize que o C pode ler e escrever. É um tipo à parte do `bytes` porque esse é imutável e
/// partilhado: um C que lá escrevesse mudava valores que o programa julga constantes.
///
/// `Cell` porque o C escreve por trás de uma referência partilhada, e o mesmo buffer pode ir em dois
/// argumentos da mesma chamada.
pub struct Buffer(Box<[Cell<u8>]>);

impl Buffer {
    /// `n` bytes a zero.
    pub fn zeroed(n: usize) -> Result<Buffer, Error> {
        let mut v: Vec<Cell<u8>> = Vec::new();
        // Um tamanho absurdo é um erro do programa, não o fim do processo.
        v.try_reserve_exact(n).map_err(|_| Error::Range(format!("cannot allocate a buffer of {n} bytes")))?;
        v.resize(n, Cell::new(0));
        Ok(Buffer(v.into_boxed_slice()))
    }

    pub fn from_bytes(b: &[u8]) -> Result<Buffer, Error> {
        let buf = Buffer::zeroed(b.len())?;
        buf.0.iter().zip(b).for_each(|(c, x)| c.set(*x));
        Ok(buf)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Uma cópia dos primeiros `n` bytes, ou de todos.
    pub fn bytes(&self, n: Option<usize>) -> Result<Vec<u8>, Error> {
        let n = n.unwrap_or(self.len());
        let part = self.0.get(..n).ok_or_else(|| self.outside(0, n))?;
        Ok(part.iter().map(Cell::get).collect())
    }

    fn outside(&self, at: usize, n: usize) -> Error {
        Error::Range(format!("{n} byte(s) at offset {at} are outside the buffer ({} bytes)", self.len()))
    }

    fn part(&self, ty: Ty, at: usize) -> Result<&[Cell<u8>], Error> {
        let n = ty.size().ok_or_else(|| Error::Type(format!("a buffer cannot hold a value of type {}", ty.name())))?;
        at.checked_add(n).and_then(|end| self.0.get(at..end)).ok_or_else(|| self.outside(at, n))
    }

    /// Lê um valor na posição `at`, como o C o escreveu. Devolve os bits, estendidos com zeros.
    pub(crate) fn load(&self, ty: Ty, at: usize) -> Result<u64, Error> {
        let mut w = [0u8; 8];
        self.part(ty, at)?.iter().zip(&mut w).for_each(|(c, b)| *b = c.get());
        // As arquitecturas suportadas são todas little-endian.
        Ok(u64::from_le_bytes(w))
    }

    pub(crate) fn store(&self, ty: Ty, at: usize, word: u64) -> Result<(), Error> {
        self.part(ty, at)?.iter().zip(word.to_le_bytes()).for_each(|(c, b)| c.set(b));
        Ok(())
    }

    pub(crate) fn addr(&self) -> u64 {
        self.0.as_ptr() as u64
    }
}

/// Um ponteiro do C, opaco: guarda-se e devolve-se, não se desreferencia. Nunca é nulo.
///
/// Clonar dá outra referência ao mesmo ponteiro, com o mesmo estado: o destrutor corre uma vez, quando a última
/// desaparece. É assim que ele pode mudar de tarefa (AEP-0066) sem ser libertado por quem o entregou.
#[derive(Clone)]
pub struct Ptr(Arc<Inner>);

struct Inner {
    addr: usize,
    state: Mutex<State>,
}

enum State {
    /// A memória é do C: não se liberta.
    Borrowed,
    /// O programa ligou-lhe um destrutor ([`Ptr::own`]).
    Owned(Func),
    Freed,
}

impl PartialEq for Ptr {
    fn eq(&self, other: &Ptr) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Ptr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ptr({:#x})", self.0.addr)
    }
}

impl Ptr {
    pub(crate) fn new(addr: usize) -> Ptr {
        Ptr(Arc::new(Inner { addr, state: Mutex::new(State::Borrowed) }))
    }

    pub(crate) fn addr(&self) -> Result<u64, Error> {
        match *self.0.state() {
            State::Freed => Err(Error::Range("the pointer was already freed".to_string())),
            _ => Ok(self.0.addr as u64),
        }
    }

    /// Liga o destrutor a ESTE valor, em vez de criar outro: todas as cópias que o programa tem do
    /// ponteiro partilham o estado, e nenhuma fica a apontar para memória libertada.
    pub fn own(&self, free: Func) -> Result<(), Error> {
        let mut st = self.0.state();
        match *st {
            State::Borrowed => *st = State::Owned(free),
            State::Owned(_) => return Err(Error::Range("the pointer already has a destructor".to_string())),
            State::Freed => return Err(Error::Range("the pointer was already freed".to_string())),
        }
        Ok(())
    }

    /// Liberta já. Repetir não faz nada.
    pub fn close(&self) -> Result<(), Error> {
        self.0.close()
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) -> Result<(), Error> {
        let mut st = self.state();
        if let State::Borrowed = *st {
            return Err(Error::Range("the pointer has no destructor (attach one with `lib.handle`)".to_string()));
        }
        // Marca antes de chamar: aconteça o que acontecer, não se liberta duas vezes.
        let old = std::mem::replace(&mut *st, State::Freed);
        drop(st);
        if let State::Owned(f) = old {
            f.free(self.addr);
        }
        Ok(())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Pode esperar pelo trinco da biblioteca com o token do escalonador na mão. Não é um impasse:
        // quem tem o trinco está dentro do C, e larga-o antes de pedir o token.
        let owned = matches!(*self.state(), State::Owned(_));
        if owned {
            let _ = self.close();
        }
    }
}
