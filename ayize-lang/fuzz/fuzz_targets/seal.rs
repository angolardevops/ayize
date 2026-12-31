//! `crypto.seal_key(b)` e `crypto.open` com bytes de fora. Propriedades extra: só 32 bytes fazem uma chave; o
//! que se sela abre-se igual; e com um byte trocado, em qualquer sítio, já não abre.
//!
//! O input é `tamanho do aad (1) ‖ chave (32) ‖ aad ‖ selado`.
#![no_main]
use ayize_stdlib::{seal, secret::Secret};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    assert_eq!(Secret::<32>::from_slice(data).is_some(), data.len() == 32);
    let Some((&aad_len, rest)) = data.split_first() else { return };
    let Some((key, rest)) = rest.split_first_chunk::<32>() else { return };
    let key = Secret::from_slice(key).expect("são 32 bytes");
    let (aad, sealed) = rest.split_at(usize::from(aad_len).min(rest.len()));
    if let Ok(msg) = seal::open(&key, sealed, aad) {
        assert_eq!(msg.len() + seal::OVERHEAD, sealed.len());
    }
    let mut again = seal::seal(&key, sealed, aad).expect("cabe na memória");
    assert_eq!(seal::open(&key, &again, aad).as_deref(), Ok(sealed));
    let at = usize::from(aad_len) * 31 % again.len();
    again[at] ^= 1 | aad_len;
    assert!(seal::open(&key, &again, aad).is_err(), "abriu com o byte {at} trocado");
});
