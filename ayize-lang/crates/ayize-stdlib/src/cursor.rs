//! A posição de quem lê um buffer que veio de fora (`bytes.reader`, AEP-0062 §2).
//!
//! PORQUÊ separado do `Value`: os tamanhos vêm da rede, e a conta de onde se lê é a parte que um pacote
//! hostil ataca. Aqui testa-se e faz-se fuzzing dela sem o interpretador (`fuzz/`, alvo `bytes_reader`).
//!
//! O buffer passa-se a cada leitura e tem de ser sempre o mesmo. Uma leitura que falha não avança.

use std::ops::Range;

#[derive(Debug, Default)]
pub struct Cursor {
    pos: usize,
}

impl Cursor {
    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn left(&self, data: &[u8]) -> usize {
        data.len().saturating_sub(self.pos)
    }

    /// O intervalo dos próximos `n` bytes, e avança para depois deles. Um `n` negativo é um `Err` como os
    /// outros: `take(tamanho - 4)` dá-o quando o pacote mente no tamanho.
    pub fn take(&mut self, data: &[u8], n: i128) -> Result<Range<usize>, String> {
        let (at, left) = (self.pos, self.left(data));
        if n < 0 {
            return Err(format!("cannot read {n} bytes at offset {at}"));
        }
        match usize::try_from(n) {
            Ok(n) if n <= left => {
                self.pos += n;
                Ok(at..self.pos)
            }
            _ => Err(format!("need {n} byte{} at offset {at}, have {left}", if n == 1 { "" } else { "s" })),
        }
    }

    /// Um inteiro sem sinal de `size` bytes (até 8).
    pub fn uint(&mut self, data: &[u8], size: u8, big_endian: bool) -> Result<u64, String> {
        debug_assert!(size <= 8);
        let part = &data[self.take(data, size.into())?];
        let push = |n: u64, b: &u8| n << 8 | u64::from(*b);
        Ok(if big_endian { part.iter().fold(0, push) } else { part.iter().rev().fold(0, push) })
    }

    /// `Err` se ainda houver bytes por ler.
    pub fn end(&self, data: &[u8]) -> Result<(), String> {
        match self.left(data) {
            0 => Ok(()),
            n => Err(format!("{n} unread byte{} at offset {}", if n == 1 { "" } else { "s" }, self.pos)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_nas_duas_ordens_e_avanca() {
        let data: Vec<u8> = (1..=16).collect();
        let mut c = Cursor::default();
        assert_eq!(c.uint(&data, 1, true), Ok(1));
        assert_eq!(c.uint(&data, 2, true), Ok(0x0203));
        assert_eq!(c.uint(&data, 4, false), Ok(0x0706_0504));
        assert_eq!(c.uint(&data, 8, true), Ok(0x0809_0A0B_0C0D_0E0F));
        assert_eq!((c.pos(), c.left(&data)), (15, 1));
        assert_eq!(c.end(&data), Err("1 unread byte at offset 15".into()));
        assert_eq!(c.take(&data, 1), Ok(15..16));
        assert_eq!(c.end(&data), Ok(()));
        assert_eq!(Cursor::default().uint(&[0xFF; 8], 8, false), Ok(u64::MAX));
    }

    #[test]
    fn uma_leitura_que_falha_nao_avanca() {
        let mut c = Cursor::default();
        c.take(b"abc", 1).unwrap();
        for (n, msg) in [
            (4, "need 4 bytes at offset 1, have 2".to_string()),
            (-2, "cannot read -2 bytes at offset 1".to_string()),
            (i128::MAX, format!("need {} bytes at offset 1, have 2", i128::MAX)),
        ] {
            assert_eq!(c.take(b"abc", n), Err(msg));
        }
        assert!(c.uint(b"abc", 4, true).is_err());
        assert_eq!(c.pos(), 1);
        assert_eq!(c.take(b"abc", 0), Ok(1..1));
    }
}
