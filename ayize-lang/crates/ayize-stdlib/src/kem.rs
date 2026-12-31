//! Combinar um segredo entre duas pessoas com o X-Wing (AEP-0063 §3), e a chave que sai dele (§4).
//!
//! PORQUÊ o X-Wing: junta o X25519 e o ML-KEM-768. Um computador quântico quebra o primeiro; o segundo é recente
//! e a implementação não tem auditoria. O segredo aguenta enquanto um dos dois aguentar.
//!
//! O algoritmo é do crate `x-wing`. Aqui só se tratam tamanhos, memória e o CSPRNG do sistema.

use crate::seal::kdf;
use crate::secret::Secret;
use std::sync::Arc;
use x_wing::kem::{Decapsulate, Decapsulator, KeyExport, KeyInit};
use x_wing::{Ciphertext, DecapsulationKey, EncapsulationKey, ENCAPSULATION_RANDOMNESS_SIZE};
use zeroize::{Zeroize, Zeroizing};

pub const PUBLIC: usize = x_wing::ENCAPSULATION_KEY_SIZE;
pub const CAPSULE: usize = x_wing::CIPHERTEXT_SIZE;

/// A chave pública: 1216 bytes que se podem mostrar e enviar.
#[derive(Clone, Debug, PartialEq)]
pub struct KemPublic(Arc<EncapsulationKey>);

impl KemPublic {
    /// Confere o tamanho, e os coeficientes do ML-KEM (FIPS 203, 7.2).
    pub fn from_slice(data: &[u8]) -> Result<Self, String> {
        if data.len() != PUBLIC {
            return Err(format!("a KemPublic has {PUBLIC} bytes, got {}", data.len()));
        }
        let key = EncapsulationKey::try_from(data).map_err(|_| "not a valid KemPublic".to_string())?;
        Ok(KemPublic(Arc::new(key)))
    }

    /// A pública que corresponde a uma secreta.
    fn of(secret: &Secret<32>) -> Self {
        KemPublic(Arc::new(expand(secret).encapsulation_key().clone()))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_bytes().to_vec()
    }

    /// Um segredo novo, e a cápsula que o leva a quem tem a secreta.
    pub fn encapsulate(&self) -> Result<(Vec<u8>, Secret<32>), String> {
        let mut random = Zeroizing::new([0; ENCAPSULATION_RANDOMNESS_SIZE]);
        getrandom::fill(random.as_mut_slice()).map_err(|e| format!("cannot encapsulate: {e}"))?;
        Ok(self.encapsulate_with(&random))
    }

    /// Privada: os mesmos bytes dão o mesmo segredo.
    fn encapsulate_with(&self, random: &[u8; ENCAPSULATION_RANDOMNESS_SIZE]) -> (Vec<u8>, Secret<32>) {
        let (capsule, mut shared) = self.0.encapsulate_deterministic(random.into());
        let out = Secret::copy_of(shared.as_ref());
        shared.zeroize();
        (capsule.to_vec(), out)
    }
}

fn expand(secret: &Secret<32>) -> DecapsulationKey {
    DecapsulationKey::new(secret.expose().into())
}

/// Um par novo. A secreta são 32 bytes, de onde sai tudo o resto.
pub fn keypair() -> Result<(KemPublic, Secret<32>), String> {
    let secret = Secret::random().map_err(|e| format!("crypto.kem_keypair failed: {e}"))?;
    Ok((KemPublic::of(&secret), secret))
}

/// O segredo que a cápsula leva. Uma cápsula alterada, com o tamanho certo, dá **outro** segredo e não um erro: é
/// assim que o ML-KEM se define, e nota-se no primeiro `open`.
pub fn decapsulate(secret: &Secret<32>, capsule: &[u8]) -> Result<Secret<32>, String> {
    let capsule = Ciphertext::try_from(capsule)
        .map_err(|_| format!("a capsule has {CAPSULE} bytes, got {}", capsule.len()))?;
    let mut shared = expand(secret).decapsulate(&capsule);
    let out = Secret::copy_of(shared.as_ref());
    shared.zeroize();
    Ok(out)
}

/// A chave de cifra que sai de um segredo combinado: HKDF-SHA256 com `salt = SHA-256(transcript)`.
///
/// O resumo é preciso porque o HMAC completa um `salt` curto com zeros: sem ele, `"a"` e `"a\0"` davam a mesma chave.
pub fn derive(shared: &Secret<32>, info: &str, transcript: &[u8]) -> Result<Secret<32>, String> {
    let key = Zeroizing::new(kdf(shared.expose(), info, 32, &crate::hash::sha256(transcript))?);
    Secret::from_slice(&key).ok_or_else(|| "the derived key does not have 32 bytes".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::hash::sha256;
    use crate::json::{self, Json};
    use ml_kem::kem::TryKeyInit;
    use ml_kem::{ml_kem_768, FromSeed, MlKem768};

    fn hex(s: &str) -> Vec<u8> {
        hex_decode(s).unwrap()
    }

    /// Os três vectores do rascunho 11 do X-Wing, nos dois sentidos.
    #[test]
    fn vectores_do_rascunho() {
        let Json::Array(all) = json::parse(include_str!("../tests/vectors/x-wing-draft.json")).unwrap() else {
            panic!("esperava uma lista")
        };
        assert_eq!(all.len(), 3);
        for t in &all {
            let f = |k: &str| match t.get(k) {
                Some(Json::Str(s)) => hex(s),
                other => panic!("`{k}`: {other:?}"),
            };
            let secret = Secret::from_slice(&f("sk")).unwrap();
            let public = KemPublic::of(&secret);
            assert_eq!(public.to_bytes(), f("pk"));
            assert_eq!(KemPublic::from_slice(&f("pk")).unwrap(), public);
            let (capsule, shared) = public.encapsulate_with(&f("eseed").try_into().unwrap());
            assert_eq!((&capsule, shared.expose().to_vec()), (&f("ct"), f("ss")));
            assert_eq!(decapsulate(&secret, &capsule).unwrap().expose().to_vec(), f("ss"));
        }
    }

    /// Os mesmos bytes que a libsodium (`crypto_kem_xwing`).
    #[test]
    fn igual_a_libsodium() {
        let lines = include_str!("../tests/vectors/libsodium-kem.txt").lines().filter(|l| !l.starts_with('#'));
        let mut seen = 0;
        for line in lines {
            let f: Vec<Vec<u8>> = line.split(' ').map(hex).collect();
            let [sk, eseed, pk, ct, ss] = f.as_slice() else { panic!("linha com {} campos", f.len()) };
            let secret = Secret::from_slice(sk).unwrap();
            let public = KemPublic::of(&secret);
            assert_eq!(&public.to_bytes(), pk);
            let (capsule, shared) = public.encapsulate_with(&eseed.clone().try_into().unwrap());
            assert_eq!((&capsule, &shared.expose().to_vec()), (ct, ss));
            assert_eq!(&decapsulate(&secret, ct).unwrap().expose().to_vec(), ss);
            seen += 1;
        }
        assert_eq!(seen, 20);
    }

    /// O ML-KEM-768 que o X-Wing usa, com os vectores do NIST (ACVP) e do Wycheproof.
    /// O ficheiro sai de `tests/vectors/ml-kem.py`, que diz o que é cada linha.
    #[test]
    fn ml_kem_768_nist_e_wycheproof() {
        let mut seen = std::collections::BTreeMap::new();
        for (n, line) in include_str!("../tests/vectors/ml-kem-768.txt").lines().enumerate() {
            let mut f = line.split(' ');
            let kind = f.next().unwrap();
            let f: Vec<Vec<u8>> = f.map(hex).collect();
            let from_seed = |s: &[u8]| MlKem768::from_seed(&s.try_into().unwrap());
            let public = |b: &[u8]| ml_kem_768::EncapsulationKey::new_from_slice(b);
            match (kind, f.as_slice()) {
                ("#", _) => continue,
                ("keygen", [seed, ek]) => assert_eq!(sha256(&from_seed(seed).1.to_bytes()), ek.as_slice(), "{n}"),
                ("encaps", [ek, m, c, k]) => {
                    let (ct, ss) = public(ek).unwrap().encapsulate_deterministic(&m.as_slice().try_into().unwrap());
                    assert_eq!((sha256(&ct).as_slice(), ss.as_slice()), (c.as_slice(), k.as_slice()), "{n}");
                }
                ("badkey", [ek]) => {
                    assert!(public(ek).is_err(), "{n}");
                    // E o construtor da linguagem recusa-a também, com um X25519 qualquer a seguir.
                    assert!(KemPublic::from_slice(&[ek.as_slice(), &[9; 32]].concat()).is_err(), "{n}");
                }
                ("decaps", [seed, c, k]) => {
                    let ss = from_seed(seed).0.decapsulate(&c.as_slice().try_into().unwrap());
                    assert_eq!(ss.as_slice(), k.as_slice(), "{n}");
                }
                ("expanded", [dk, c, k]) => {
                    #[allow(deprecated)] // É a forma em que o NIST dá a chave.
                    let dk = ml_kem_768::DecapsulationKey::from_expanded(&dk.as_slice().try_into().unwrap()).unwrap();
                    assert_eq!(dk.decapsulate(&c.as_slice().try_into().unwrap()).as_slice(), k.as_slice(), "{n}");
                }
                (other, f) => panic!("linha {n}: {other} com {} campos", f.len()),
            }
            *seen.entry(kind).or_insert(0) += 1;
        }
        println!("{seen:?}");
        for kind in ["keygen", "encaps", "badkey", "decaps", "expanded"] {
            assert!(seen.get(kind).is_some_and(|n| *n >= 10), "{seen:?}");
        }
    }

    #[test]
    fn uma_capsula_alterada_da_outro_segredo_e_o_tamanho_errado_e_erro() {
        let (public, secret) = keypair().unwrap();
        let (capsule, shared) = public.encapsulate().unwrap();
        assert_eq!(decapsulate(&secret, &capsule).unwrap().expose(), shared.expose());
        for at in [0, 500, 1087, 1088, CAPSULE - 1] {
            let mut bad = capsule.clone();
            bad[at] ^= 1;
            assert_ne!(decapsulate(&secret, &bad).unwrap().expose(), shared.expose(), "byte {at}");
        }
        // Um ponto X25519 de ordem baixa também dá outro segredo (docs/CRIPTOGRAFIA.md).
        let low_order = [&capsule[..CAPSULE - 32], &[0; 32]].concat();
        assert_ne!(decapsulate(&secret, &low_order).unwrap().expose(), shared.expose());
        for n in [0, 32, CAPSULE - 1] {
            assert!(decapsulate(&secret, &capsule[..n]).unwrap_err().contains("1120 bytes"));
        }
        let (_, other) = keypair().unwrap();
        assert_ne!(decapsulate(&other, &capsule).unwrap().expose(), shared.expose());
        assert_ne!(public.encapsulate().unwrap().0, capsule);
    }

    #[test]
    fn a_publica_confere_se() {
        assert!(KemPublic::from_slice(&[0; 1215]).unwrap_err().contains("1216 bytes, got 1215"));
        assert_eq!(KemPublic::from_slice(&[0xFF; PUBLIC]).unwrap_err(), "not a valid KemPublic");
    }

    #[test]
    fn o_derive_separa_info_e_transcript() {
        let s = Secret::from_slice(&[7; 32]).unwrap();
        let d = |info: &str, t: &[u8]| *derive(&s, info, t).unwrap().expose();
        assert_eq!(d("a", b"t"), d("a", b"t"));
        assert_ne!(d("a", b"t"), d("b", b"t"));
        assert_ne!(d("a", b"t"), d("a", b"t\0"), "o HMAC completa o salt com zeros");
        assert_ne!(d("a", b""), d("a", b"\0"));
        assert_eq!(d("a", b"t").to_vec(), kdf(&[7; 32], "a", 32, &sha256(b"t")).unwrap());
        assert!(derive(&s, "", b"").is_err());
    }
}
