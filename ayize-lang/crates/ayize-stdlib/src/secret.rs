//! As chaves secretas do `crypto` (AEP-0063 §1).
//!
//! PORQUÊ um tipo, e não `bytes`: com `bytes`, um `print` esquecido põe a chave num log. Aqui o conteúdo só
//! sai por [`Secret::expose`], que se encontra com uma pesquisa, e a memória é apagada quando a última
//! referência acaba.
//!
//! **O que o apagar não cobre:** os `bytes` que alguém exportou, uma página que o sistema passou para disco,
//! nem um *core dump*.

use std::sync::Arc;
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

/// Os bytes no seu sítio definitivo. Escrevem-se já aqui dentro: mover um array deixa uma cópia para trás.
struct Wiped<const N: usize>([u8; N]);

impl<const N: usize> Drop for Wiped<N> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// `N` bytes secretos. Um clone partilha a mesma memória, também entre tarefas.
///
/// Sem `Debug` com conteúdo, sem `Display` e sem `PartialEq`, de propósito.
pub struct Secret<const N: usize>(Arc<Wiped<N>>);

impl<const N: usize> Clone for Secret<N> {
    fn clone(&self) -> Self {
        Secret(self.0.clone())
    }
}

impl<const N: usize> std::fmt::Debug for Secret<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret<{N}>(..)")
    }
}

impl<const N: usize> Secret<N> {
    fn fill<E>(write: impl FnOnce(&mut [u8; N]) -> Result<(), E>) -> Result<Self, E> {
        let mut bytes = Arc::new(Wiped([0; N]));
        if let Some(w) = Arc::get_mut(&mut bytes) {
            write(&mut w.0)?;
        }
        Ok(Secret(bytes))
    }

    /// Um segredo novo, do CSPRNG do sistema.
    pub fn random() -> std::io::Result<Self> {
        Self::fill(|b| getrandom::fill(b).map_err(Into::into))
    }

    /// `None` se não forem `N` bytes.
    pub fn from_slice(data: &[u8]) -> Option<Self> {
        Self::fill(|b| if data.len() == N { b.copy_from_slice(data); Ok(()) } else { Err(()) }).ok()
    }

    /// O conteúdo. Cada chamada é um sítio onde o segredo pode escapar.
    pub fn expose(&self) -> &[u8; N] {
        &self.0 .0
    }
}

/// Uma chave secreta de qualquer dos tipos da linguagem.
#[derive(Clone, Debug)]
pub enum Key {
    Seal(Secret<32>),
}

/// A mesma chave, na mesma memória: nunca olha para o conteúdo, que se compara com [`equal`].
impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.expose(), other.expose())
    }
}

impl Key {
    /// O nome do tipo na linguagem.
    pub fn type_name(&self) -> &'static str {
        match self {
            Key::Seal(_) => "SealKey",
        }
    }

    pub fn expose(&self) -> &[u8] {
        match self {
            Key::Seal(k) => k.expose(),
        }
    }
}

/// Compara em tempo constante. O tamanho não é segredo.
pub fn equal(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::MaybeUninit;

    /// Lê a memória depois do `Drop`. O sítio é nosso, por isso continua válido e a leitura é definida.
    #[test]
    fn a_memoria_fica_apagada_depois_do_drop() {
        let mut place = MaybeUninit::<Wiped<32>>::uninit();
        place.write(Wiped([0xA5; 32]));
        let at = place.as_mut_ptr();
        // SAFETY: `place` foi escrito acima, `Wiped<32>` são 32 bytes sem padding nem ponteiros, e a memória
        // de `place` vive até ao fim da função: o `drop_in_place` corre o `Drop` sem a libertar.
        let (before, after) = unsafe {
            let before = std::ptr::read_volatile(at.cast::<[u8; 32]>());
            std::ptr::drop_in_place(at);
            (before, std::ptr::read_volatile(at.cast::<[u8; 32]>()))
        };
        assert_eq!(before, [0xA5; 32]);
        assert_eq!(after, [0; 32]);
    }

    #[test]
    fn so_apaga_com_a_ultima_referencia() {
        let k = Secret::<32>::from_slice(&[7; 32]).unwrap();
        let other = k.clone();
        assert!(std::ptr::eq(k.expose(), other.expose()), "um clone partilha a memória");
        drop(k);
        assert_eq!(other.expose(), &[7; 32]);
    }

    #[test]
    fn o_debug_nao_mostra_o_conteudo() {
        let k = Key::Seal(Secret::from_slice(&[0xAB; 32]).unwrap());
        assert_eq!(format!("{k:?}"), "Seal(Secret<32>(..))");
    }

    #[test]
    fn so_aceita_o_tamanho_certo_e_nao_repete() {
        for n in [0, 31, 33] {
            assert!(Secret::<32>::from_slice(&vec![1; n]).is_none());
        }
        let (a, b) = (Secret::<32>::random().unwrap(), Secret::<32>::random().unwrap());
        assert_ne!(a.expose(), b.expose());
    }

    #[test]
    fn compara() {
        assert!(equal(b"", b"") && equal(b"abc", b"abc"));
        assert!(!equal(b"abc", b"abd") && !equal(b"abc", b"ab") && !equal(b"xbc", b"abc"));
    }
}
