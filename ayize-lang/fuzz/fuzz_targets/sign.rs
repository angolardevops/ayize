//! `crypto.verify_key(b)`, `crypto.sign_secret(b)` e `verify` com bytes de fora. Propriedades extra: só o tamanho
//! certo faz uma chave; o que se assina confere; e com um byte trocado, em qualquer sítio, já não confere.
//!
//! O input é `algoritmo (1) ‖ tamanho do contexto (1) ‖ secreta ‖ contexto ‖ assinatura`.
#![no_main]
use ayize_stdlib::sign::{Alg, SignSecret, VerifyKey};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&[alg, context_len], rest)) = data.split_first_chunk::<2>() else { return };
    let alg = [Alg::Hybrid, Alg::MlDsa65, Alg::Ed25519][usize::from(alg % 3)];
    assert_eq!(VerifyKey::from_slice(alg, rest).is_ok(), rest.len() == alg.public_len());
    if let Some((key, sig)) = rest.split_at_checked(alg.public_len()) {
        // Uma pública qualquer, também a que não é um ponto da curva: `verify` responde e não rebenta.
        let _ = VerifyKey::from_slice(alg, key).expect("tem o tamanho certo").verify(b"msg", sig, b"");
    }
    let Some((seed, rest)) = rest.split_at_checked(alg.secret_len()) else { return };
    let secret = SignSecret::from_slice(alg, seed).expect("tem o tamanho certo");
    let public = secret.verify_key().expect("qualquer semente serve");
    let len = if alg == Alg::Ed25519 { 0 } else { usize::from(context_len).min(rest.len()) };
    let (context, sig) = rest.split_at(len);
    let _ = public.verify(b"msg", sig, context);
    let mut good = secret.sign(sig, context).expect("o contexto cabe");
    assert!(public.verify(sig, &good, context));
    let at = usize::from(context_len) * 13 % good.len();
    good[at] ^= 1 | context_len;
    assert!(!public.verify(sig, &good, context), "conferiu com o byte {at} trocado");
});
