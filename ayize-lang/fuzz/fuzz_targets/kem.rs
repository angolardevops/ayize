//! `crypto.kem_public(b)`, `crypto.kem_secret(b)` e `decapsulate` com bytes de fora. Propriedades extra: só 32
//! bytes fazem uma secreta e só 1120 uma cápsula; uma pública aceite volta a dar os mesmos bytes e serve para
//! combinar; e a mesma cápsula dá sempre o mesmo segredo.
//!
//! O input é `secreta (32) ‖ cápsula ou pública`.
#![no_main]
use ayize_stdlib::{kem, secret::Secret};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((key, rest)) = data.split_first_chunk::<32>() else {
        assert!(Secret::<32>::from_slice(data).is_none());
        return;
    };
    let secret = Secret::from_slice(key).expect("são 32 bytes");
    let shared = kem::decapsulate(&secret, rest);
    assert_eq!(shared.is_ok(), rest.len() == kem::CAPSULE);
    if let Ok(shared) = shared {
        let again = kem::decapsulate(&secret, rest).expect("abriu da primeira vez");
        assert_eq!(shared.expose(), again.expose());
    }
    if let Ok(public) = kem::KemPublic::from_slice(rest) {
        assert_eq!(public.to_bytes(), rest);
        let (capsule, _) = public.encapsulate().expect("há bytes aleatórios");
        assert_eq!(capsule.len(), kem::CAPSULE);
    }
});
