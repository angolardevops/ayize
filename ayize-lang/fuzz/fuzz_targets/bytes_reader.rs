//! `bytes.reader`: ler campos de um pacote que veio de fora (`cursor::Cursor`).
//!
//! O 1.º byte diz quantos bytes são operações, e o resto é o pacote. Propriedades: a posição e o que falta
//! somam sempre o tamanho; uma leitura que falha não avança; e o que se lê é o que lá está.
#![no_main]
use ayize_stdlib::cursor::Cursor;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    let [n, rest @ ..] = input else { return };
    let (ops, data) = rest.split_at((*n as usize).min(rest.len()));
    let mut c = Cursor::default();
    for op in ops {
        let at = c.pos();
        let left = c.left(data);
        // Os 3 bits de cima escolhem a operação; os outros são o tamanho.
        let arg = i128::from(op & 0x1F);
        let (read, want) = match op >> 5 {
            0 => (c.take(data, arg).map(|r| assert_eq!(r, at..at + arg as usize)), arg),
            1 => (c.take(data, -arg).map(drop), -arg),
            2 => (c.take(data, i128::from(u64::MAX) - arg).map(drop), i128::from(u64::MAX) - arg),
            op => {
                let size = 1u8 << (arg % 4);
                let big = op % 2 == 0;
                let got = c.uint(data, size, big).map(|got| {
                    let mut b = [0u8; 8];
                    for (i, x) in data[at..at + usize::from(size)].iter().enumerate() {
                        b[if big { usize::from(size) - 1 - i } else { i }] = *x;
                    }
                    assert_eq!(got, u64::from_le_bytes(b));
                });
                (got, size.into())
            }
        };
        assert_eq!(read.is_ok(), (0..=left as i128).contains(&want));
        assert_eq!(c.pos(), if read.is_ok() { at + want as usize } else { at });
        assert_eq!(c.pos() + c.left(data), data.len());
        assert_eq!(c.end(data).is_ok(), c.left(data) == 0);
    }
});
