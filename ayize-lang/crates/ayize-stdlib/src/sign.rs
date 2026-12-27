//! Assinar e conferir (AEP-0063 §5): Ed25519, ML-DSA-65, e as duas juntas.
//!
//! PORQUÊ a híbrida por omissão: um computador quântico falsifica o Ed25519; o ML-DSA é recente. Só vale se as duas
//! partes valerem, e por isso é preciso quebrar ambas.
//!
//! Os algoritmos são do `aws-lc-rs`. Daqui é só a montagem do RFC 10073: que bytes se assinam e como se juntam.

use crate::hash::sha512;
use crate::secret::Secret;
use aws_lc_rs::signature::{
    Ed25519KeyPair, KeyPair, ParsedPublicKey, PqdsaKeyPair, PqdsaVerifier, VerificationAlgorithm, ED25519, ML_DSA_65,
    ML_DSA_65_SIGNING,
};
use std::sync::Arc;

/// O contexto cabe num byte de tamanho (FIPS 204, 5.2; RFC 10073, 2.2).
pub const CONTEXT_MAX: usize = 255;
/// Pública e assinatura do ML-DSA-65.
const PQ_PUBLIC: usize = 1952;
const PQ_SIGNATURE: usize = 3309;

/// RFC 10073, 2.2 e 6: `id-MLDSA65-Ed25519-SHA512`.
const PREFIX: &[u8] = b"CompositeAlgorithmSignatures2025";
const LABEL: &[u8] = b"COMPSIG-MLDSA65-Ed25519-SHA512";

/// O algoritmo fica na chave: quem assina e quem confere não o escolhe, nem o lê da mensagem.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Alg {
    Hybrid,
    MlDsa65,
    Ed25519,
}

impl Alg {
    pub fn parse(name: &str) -> Result<Alg, String> {
        Ok(match name {
            "hybrid" => Alg::Hybrid,
            "mldsa65" => Alg::MlDsa65,
            "ed25519" => Alg::Ed25519,
            _ => return Err(format!("unknown signature algorithm \"{name}\" (use \"hybrid\", \"mldsa65\" or \"ed25519\")")),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Alg::Hybrid => "hybrid",
            Alg::MlDsa65 => "mldsa65",
            Alg::Ed25519 => "ed25519",
        }
    }

    pub fn public_len(self) -> usize {
        match self {
            Alg::Hybrid => PQ_PUBLIC + 32,
            Alg::MlDsa65 => PQ_PUBLIC,
            Alg::Ed25519 => 32,
        }
    }

    pub fn secret_len(self) -> usize {
        match self {
            Alg::Hybrid => 64,
            Alg::MlDsa65 | Alg::Ed25519 => 32,
        }
    }

    /// Um contexto que o algoritmo não pode levar é um erro de quem programa, e não uma assinatura inválida.
    pub fn check_context(self, context: &[u8]) -> Result<(), String> {
        if self == Alg::Ed25519 && !context.is_empty() {
            return Err("ed25519 has no context: use \"hybrid\" or \"mldsa65\", or put it in the message".into());
        }
        if context.len() > CONTEXT_MAX {
            return Err(format!("the context has {} bytes, and the limit is {CONTEXT_MAX}", context.len()));
        }
        Ok(())
    }
}

/// As sementes, no formato do RFC 10073: a do ML-DSA e depois a do Ed25519.
#[derive(Clone, Debug)]
enum Seed {
    One(Secret<32>),
    Two(Secret<64>),
}

#[derive(Clone, Debug)]
pub struct SignSecret {
    alg: Alg,
    seed: Seed,
}

/// A chave de quem confere: pode mostrar-se e enviar-se.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifyKey {
    alg: Alg,
    bytes: Arc<[u8]>,
}

fn failed<E>(what: &'static str) -> impl Fn(E) -> String {
    move |_| format!("{what} failed")
}

fn pq_pair(seed: &[u8]) -> Result<PqdsaKeyPair, String> {
    PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed).map_err(failed("ML-DSA-65 key generation"))
}

fn ed_pair(seed: &[u8]) -> Result<Ed25519KeyPair, String> {
    Ed25519KeyPair::from_seed_unchecked(seed).map_err(failed("Ed25519 key generation"))
}

fn pq_sign(seed: &[u8], msg: &[u8], context: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = vec![0; PQ_SIGNATURE];
    let n = pq_pair(seed)?.sign_with_context(msg, context, &mut out).map_err(failed("signing with ML-DSA-65"))?;
    out.truncate(n);
    Ok(out)
}

fn ed_sign(seed: &[u8], msg: &[u8]) -> Result<Vec<u8>, String> {
    Ok(ed_pair(seed)?.try_sign(msg).map_err(failed("signing with Ed25519"))?.as_ref().to_vec())
}

fn pq_verify(public: &[u8], msg: &[u8], context: &[u8], sig: &[u8]) -> bool {
    let key = ParsedPublicKey::new(&ML_DSA_65, public).and_then(|k| PqdsaVerifier::new(&k));
    key.is_ok_and(|k| k.verify_with_context(msg, context, sig).is_ok())
}

fn ed_verify(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    ED25519.verify_sig(public, msg, sig).is_ok()
}

/// O que as duas partes da híbrida assinam (RFC 10073, 2.2): `Prefix ‖ Label ‖ len(ctx) ‖ ctx ‖ SHA-512(msg)`.
fn representative(msg: &[u8], context: &[u8]) -> Result<Vec<u8>, String> {
    let len = u8::try_from(context.len()).map_err(failed("encoding the context"))?;
    Ok([PREFIX, LABEL, &[len], context, &sha512(msg)].concat())
}

impl SignSecret {
    pub fn random(alg: Alg) -> Result<Self, String> {
        let fail = |e| format!("crypto.sign_keypair failed: {e}");
        let seed = match alg {
            Alg::Hybrid => Seed::Two(Secret::random().map_err(fail)?),
            Alg::MlDsa65 | Alg::Ed25519 => Seed::One(Secret::random().map_err(fail)?),
        };
        Ok(SignSecret { alg, seed })
    }

    pub fn from_slice(alg: Alg, data: &[u8]) -> Result<Self, String> {
        let seed = match alg {
            Alg::Hybrid => Secret::from_slice(data).map(Seed::Two),
            Alg::MlDsa65 | Alg::Ed25519 => Secret::from_slice(data).map(Seed::One),
        };
        let wrong = || format!("a SignSecret for {} has {} bytes, got {}", alg.name(), alg.secret_len(), data.len());
        Ok(SignSecret { alg, seed: seed.ok_or_else(wrong)? })
    }

    pub fn alg(&self) -> Alg {
        self.alg
    }

    pub fn expose(&self) -> &[u8] {
        match &self.seed {
            Seed::One(s) => s.expose(),
            Seed::Two(s) => s.expose(),
        }
    }

    pub fn verify_key(&self) -> Result<VerifyKey, String> {
        let seed = self.expose();
        let bytes = match self.alg {
            Alg::Ed25519 => ed_pair(seed)?.public_key().as_ref().to_vec(),
            Alg::MlDsa65 => pq_pair(seed)?.public_key().as_ref().to_vec(),
            Alg::Hybrid => {
                let (pq, ed) = seed.split_at(32);
                [pq_pair(pq)?.public_key().as_ref(), ed_pair(ed)?.public_key().as_ref()].concat()
            }
        };
        Ok(VerifyKey { alg: self.alg, bytes: bytes.into() })
    }

    /// O `context` já passou por [`Alg::check_context`]; aqui volta a conferir-se, para não haver outro caminho.
    pub fn sign(&self, msg: &[u8], context: &[u8]) -> Result<Vec<u8>, String> {
        self.alg.check_context(context)?;
        let seed = self.expose();
        match self.alg {
            Alg::Ed25519 => ed_sign(seed, msg),
            Alg::MlDsa65 => pq_sign(seed, msg, context),
            Alg::Hybrid => {
                let (pq, ed) = seed.split_at(32);
                let m = representative(msg, context)?;
                let mut out = pq_sign(pq, &m, LABEL)?;
                out.extend(ed_sign(ed, &m)?);
                Ok(out)
            }
        }
    }
}

impl VerifyKey {
    /// O algoritmo vem de quem chama, e não do tamanho: senão, quem enviasse 32 bytes trocava a híbrida pelo Ed25519.
    pub fn from_slice(alg: Alg, data: &[u8]) -> Result<Self, String> {
        if data.len() != alg.public_len() {
            let (name, want) = (alg.name(), alg.public_len());
            return Err(format!("a VerifyKey for {name} has {want} bytes, got {}", data.len()));
        }
        Ok(VerifyKey { alg, bytes: data.into() })
    }

    pub fn alg(&self) -> Alg {
        self.alg
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `false` para tudo o que não confere, sem dizer porquê.
    pub fn verify(&self, msg: &[u8], sig: &[u8], context: &[u8]) -> bool {
        if self.alg.check_context(context).is_err() {
            return false;
        }
        match self.alg {
            Alg::Ed25519 => ed_verify(&self.bytes, msg, sig),
            Alg::MlDsa65 => pq_verify(&self.bytes, msg, context, sig),
            Alg::Hybrid => {
                let (Some((pq, ed)), Some((pq_sig, ed_sig))) =
                    (self.bytes.split_at_checked(PQ_PUBLIC), sig.split_at_checked(PQ_SIGNATURE))
                else {
                    return false;
                };
                let Ok(m) = representative(msg, context) else { return false };
                pq_verify(pq, &m, LABEL, pq_sig) && ed_verify(ed, &m, ed_sig)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::{base64_decode, hex_decode};
    use crate::hash::sha256;
    use crate::json::{self, Json};

    fn hex(s: &str) -> Vec<u8> {
        hex_decode(s).unwrap()
    }

    #[test]
    fn vectores_do_rfc_10073() {
        let t = json::parse(include_str!("../tests/vectors/rfc10073.json")).unwrap();
        let f = |k: &str| match t.get(k) {
            Some(Json::Str(s)) => base64_decode(s).unwrap(),
            other => panic!("`{k}`: {other:?}"),
        };
        let (msg, ctx) = (f("m"), f("ctx"));
        let secret = SignSecret::from_slice(Alg::Hybrid, &f("sk")).unwrap();
        let public = secret.verify_key().unwrap();
        assert_eq!(public.as_bytes(), f("pk"));
        assert_eq!((f("pk").len(), f("s").len()), (1984, 3373));
        assert!(public.verify(&msg, &f("s"), b""));
        assert!(public.verify(&msg, &f("sWithContext"), &ctx));
        assert!(!public.verify(&msg, &f("s"), &ctx) && !public.verify(&msg, &f("sWithContext"), b""));
        // O Ed25519 é determinista: a segunda parte tem de sair igual.
        for (context, want) in [(&b""[..], f("s")), (&ctx, f("sWithContext"))] {
            let sig = secret.sign(&msg, context).unwrap();
            assert_eq!(sig[PQ_SIGNATURE..], want[PQ_SIGNATURE..]);
            assert!(public.verify(&msg, &sig, context));
        }
    }

    /// NIST (ACVP) e Wycheproof. O ficheiro sai de `tests/vectors/signatures.py`, que diz o que é cada linha.
    #[test]
    fn nist_e_wycheproof() {
        let mut seen = std::collections::BTreeMap::new();
        let mut public: (Vec<u8>, Alg) = (Vec::new(), Alg::Ed25519);
        for (n, line) in include_str!("../tests/vectors/signatures.txt").lines().enumerate() {
            let f: Vec<&str> = line.split(' ').collect();
            match f.as_slice() {
                ["key", alg, pk] => public = (hex(pk), Alg::parse(alg).unwrap()),
                ["keygen", alg, seed, pk] => {
                    let secret = SignSecret::from_slice(Alg::parse(alg).unwrap(), &hex(seed)).unwrap();
                    assert_eq!(sha256(secret.verify_key().unwrap().as_bytes()), hex(pk).as_slice(), "linha {n}");
                }
                [want @ ("valid" | "invalid"), msg, ctx, sig] => {
                    let key = VerifyKey::from_slice(public.1, &public.0);
                    let got = key.is_ok_and(|k| k.verify(&hex(msg), &hex(sig), &hex(ctx)));
                    assert_eq!(got, *want == "valid", "linha {n}");
                }
                _ => panic!("linha {n}: {} campos", f.len()),
            }
            *seen.entry((f[0], public.1.name())).or_insert(0) += 1;
        }
        println!("{seen:?}");
        for (k, min) in [(("valid", "ed25519"), 100), (("invalid", "ed25519"), 60), (("valid", "mldsa65"), 30), (("invalid", "mldsa65"), 25)] {
            assert!(seen.get(&k).is_some_and(|n| *n >= min), "{seen:?}");
        }
    }

    /// O Ed25519 dá os mesmos bytes que a libsodium. A 1.0.23 não tem ML-DSA-65.
    #[test]
    fn ed25519_igual_a_libsodium() {
        let mut seen = 0;
        for line in include_str!("../tests/vectors/libsodium-sign.txt").lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<Vec<u8>> = line.split(' ').map(hex).collect();
            let [seed, pk, msg, sig] = f.as_slice() else { panic!("linha com {} campos", f.len()) };
            let secret = SignSecret::from_slice(Alg::Ed25519, seed).unwrap();
            assert_eq!(secret.verify_key().unwrap().as_bytes(), pk);
            assert_eq!(&secret.sign(msg, b"").unwrap(), sig);
            seen += 1;
        }
        assert_eq!(seen, 30);
    }

    #[test]
    fn a_hibrida_so_vale_se_as_duas_partes_valerem() {
        let secret = SignSecret::random(Alg::Hybrid).unwrap();
        let public = secret.verify_key().unwrap();
        let (good, other) = (secret.sign(b"pay 10", b"").unwrap(), secret.sign(b"pay 99", b"").unwrap());
        assert!(public.verify(b"pay 10", &good, b"") && !public.verify(b"pay 99", &good, b""));
        // Cada parte, trocada pela de outra mensagem.
        assert!(!public.verify(b"pay 10", &[&good[..PQ_SIGNATURE], &other[PQ_SIGNATURE..]].concat(), b""));
        assert!(!public.verify(b"pay 10", &[&other[..PQ_SIGNATURE], &good[PQ_SIGNATURE..]].concat(), b""));
        // E as partes sozinhas não servem para as chaves simples.
        let (pq, ed) = public.as_bytes().split_at(PQ_PUBLIC);
        assert!(!VerifyKey::from_slice(Alg::Ed25519, ed).unwrap().verify(b"pay 10", &good[PQ_SIGNATURE..], b""));
        assert!(!VerifyKey::from_slice(Alg::MlDsa65, pq).unwrap().verify(b"pay 10", &good[..PQ_SIGNATURE], b""));
    }

    #[test]
    fn um_bit_um_corte_ou_outra_chave_nao_conferem() {
        for alg in [Alg::Hybrid, Alg::MlDsa65, Alg::Ed25519] {
            let secret = SignSecret::random(alg).unwrap();
            let public = secret.verify_key().unwrap();
            let sig = secret.sign(b"msg", b"").unwrap();
            assert!(public.verify(b"msg", &sig, b""));
            for at in (0..sig.len()).step_by(sig.len() / 32) {
                let mut bad = sig.clone();
                bad[at] ^= 1;
                assert!(!public.verify(b"msg", &bad, b""), "{alg:?}: byte {at}");
            }
            for cut in [0, 1, sig.len() / 2, sig.len() - 1] {
                assert!(!public.verify(b"msg", &sig[..cut], b""), "{alg:?}: {cut} bytes");
            }
            assert!(!public.verify(b"msg", &[sig.as_slice(), &[0]].concat(), b""));
            assert!(!SignSecret::random(alg).unwrap().verify_key().unwrap().verify(b"msg", &sig, b""));
        }
    }

    #[test]
    fn o_contexto_separa_e_tem_limite() {
        for alg in [Alg::Hybrid, Alg::MlDsa65] {
            let secret = SignSecret::random(alg).unwrap();
            let public = secret.verify_key().unwrap();
            let sig = secret.sign(b"msg", b"login").unwrap();
            assert!(public.verify(b"msg", &sig, b"login"));
            assert!(!public.verify(b"msg", &sig, b"") && !public.verify(b"msg", &sig, b"pay"));
            assert!(secret.sign(b"msg", &[b'a'; 255]).is_ok());
            assert!(secret.sign(b"msg", &[b'a'; 256]).unwrap_err().contains("the limit is 255"));
        }
        let ed = SignSecret::random(Alg::Ed25519).unwrap();
        assert!(ed.sign(b"msg", b"login").unwrap_err().contains("ed25519 has no context"));
    }

    #[test]
    fn os_tamanhos_conferem_se_com_o_algoritmo_pedido() {
        // Uma chave de 32 bytes não passa por híbrida.
        let err = VerifyKey::from_slice(Alg::Hybrid, &[1; 32]).unwrap_err();
        assert_eq!(err, "a VerifyKey for hybrid has 1984 bytes, got 32");
        assert!(SignSecret::from_slice(Alg::Hybrid, &[1; 32]).unwrap_err().contains("64 bytes, got 32"));
        assert!(Alg::parse("rsa").unwrap_err().contains("unknown signature algorithm \"rsa\""));
    }
}
