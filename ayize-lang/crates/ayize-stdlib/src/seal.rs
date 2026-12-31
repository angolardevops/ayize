//! Cifrar com autenticação, e derivar chaves (AEP-0063 §2 e §4).
//!
//! PORQUÊ XChaCha20-Poly1305: o *nonce* tem 24 bytes, e pode ser aleatório sem um limite prático de mensagens
//! por chave. Quem chama não o escolhe, porque repeti-lo com a mesma chave revela o conteúdo.
//!
//! Os algoritmos são dos crates `chacha20poly1305` e `hkdf`. Aqui só se junta `nonce ‖ cifra ‖ etiqueta`.

use crate::secret::Secret;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{Tag, XChaCha20Poly1305, XNonce};

const NONCE: usize = 24;
const TAG: usize = 16;
/// Os bytes que `seal` acrescenta.
pub const OVERHEAD: usize = NONCE + TAG;
/// O máximo que o HKDF-SHA256 dá (RFC 5869, 2.3).
pub const KDF_MAX: usize = 255 * 32;

fn cipher(key: &Secret<32>) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(key.expose().into())
}

/// `nonce ‖ cifra ‖ etiqueta`, com um *nonce* novo do sistema.
pub fn seal(key: &Secret<32>, data: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0; NONCE];
    getrandom::fill(&mut nonce).map_err(|e| format!("cannot seal: {e}"))?;
    seal_with(key, &nonce, data, aad)
}

/// Privada: um *nonce* repetido com a mesma chave revela o conteúdo.
fn seal_with(key: &Secret<32>, nonce: &[u8; NONCE], data: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len() + OVERHEAD);
    out.extend_from_slice(nonce);
    out.extend_from_slice(data);
    let tag = cipher(key)
        .encrypt_inout_detached(&XNonce::from(*nonce), aad, (&mut out[NONCE..]).into())
        .map_err(|_| "cannot seal: the data is too long".to_string())?;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// O conteúdo, se a chave, o `aad` e todos os bytes forem os mesmos. A mensagem de erro é uma só, para não
/// dizer a quem ataca o que falhou.
pub fn open(key: &Secret<32>, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    try_open(key, sealed, aad).ok_or_else(|| "cannot open: wrong key or altered data".to_string())
}

fn try_open(key: &Secret<32>, sealed: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    let (nonce, rest) = sealed.split_first_chunk::<NONCE>()?;
    let (body, tag) = rest.split_last_chunk::<TAG>()?;
    let mut out = body.to_vec();
    cipher(key)
        .decrypt_inout_detached(&XNonce::from(*nonce), aad, out.as_mut_slice().into(), &Tag::from(*tag))
        .ok()?;
    Some(out)
}

/// `n` bytes derivados de `secret` por HKDF-SHA256. O `info` separa os usos, e por isso não pode ser vazio.
pub fn kdf(secret: &[u8], info: &str, n: usize, salt: &[u8]) -> Result<Vec<u8>, String> {
    if info.is_empty() {
        return Err("`info` cannot be empty: it says what the key is for, like \"chat v1 client to server\"".into());
    }
    hkdf_sha256(secret, info.as_bytes(), n, salt).ok_or_else(|| format!("`n` must be from 1 to {KDF_MAX}, got {n}"))
}

fn hkdf_sha256(secret: &[u8], info: &[u8], n: usize, salt: &[u8]) -> Option<Vec<u8>> {
    if !(1..=KDF_MAX).contains(&n) {
        return None;
    }
    let mut out = vec![0; n];
    hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), secret).expand(info, &mut out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::json::{self, Json};

    fn items<'a>(j: &'a Json, key: &str) -> &'a [Json] {
        match j.get(key) {
            Some(Json::Array(xs)) => xs,
            other => panic!("`{key}` não é uma lista: {other:?}"),
        }
    }
    fn text<'a>(j: &'a Json, key: &str) -> &'a str {
        match j.get(key) {
            Some(Json::Str(s)) => s,
            other => panic!("`{key}` não é texto: {other:?}"),
        }
    }
    fn hex(j: &Json, key: &str) -> Vec<u8> {
        hex_decode(text(j, key)).unwrap()
    }
    fn int(j: &Json, key: &str) -> usize {
        match j.get(key) {
            Some(Json::Int(n)) => usize::try_from(*n).unwrap(),
            other => panic!("`{key}` não é um inteiro: {other:?}"),
        }
    }
    fn key(bytes: &[u8]) -> Secret<32> {
        Secret::from_slice(bytes).unwrap()
    }

    #[test]
    fn wycheproof_xchacha20_poly1305() {
        let all = json::parse(include_str!("../tests/vectors/wycheproof-xchacha20_poly1305.json")).unwrap();
        let (mut valid, mut invalid) = (0, 0);
        for t in items(&all, "testGroups").iter().flat_map(|g| items(g, "tests")) {
            let (k, iv, aad, msg) = (key(&hex(t, "key")), hex(t, "iv"), hex(t, "aad"), hex(t, "msg"));
            let sealed = [iv.clone(), hex(t, "ct"), hex(t, "tag")].concat();
            let id = int(t, "tcId");
            if text(t, "result") == "valid" {
                assert_eq!(open(&k, &sealed, &aad).as_ref(), Ok(&msg), "caso {id}");
                assert_eq!(seal_with(&k, &iv.try_into().unwrap(), &msg, &aad), Ok(sealed), "caso {id}");
                valid += 1;
            } else {
                assert!(open(&k, &sealed, &aad).is_err(), "caso {id}");
                invalid += 1;
            }
        }
        assert_eq!((valid, invalid), (246, 69));
    }

    #[test]
    fn wycheproof_hkdf_sha256() {
        let all = json::parse(include_str!("../tests/vectors/wycheproof-hkdf_sha256.json")).unwrap();
        let (mut valid, mut invalid) = (0, 0);
        for t in items(&all, "testGroups").iter().flat_map(|g| items(g, "tests")) {
            let got = hkdf_sha256(&hex(t, "ikm"), &hex(t, "info"), int(t, "size"), &hex(t, "salt"));
            if text(t, "result") == "valid" {
                assert_eq!(got, Some(hex(t, "okm")), "caso {}", int(t, "tcId"));
                valid += 1;
            } else {
                assert_eq!(got, None, "caso {}", int(t, "tcId"));
                invalid += 1;
            }
        }
        assert_eq!((valid, invalid), (83, 3));
    }

    /// Os mesmos bytes que a libsodium: com o mesmo *nonce*, o que um lado cifra o outro abre.
    /// O ficheiro sai de `tests/vectors/libsodium.c`.
    #[test]
    fn igual_a_libsodium() {
        let mut seen = (0, 0);
        for line in include_str!("../tests/vectors/libsodium.txt").lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<&str> = line.split(' ').collect();
            let b = |i: usize| hex_decode(f[i]).unwrap();
            match f[0] {
                "seal" => {
                    let (k, sealed) = (key(&b(1)), b(4));
                    let nonce = *sealed.first_chunk().unwrap();
                    assert_eq!(seal_with(&k, &nonce, &b(3), &b(2)).as_ref(), Ok(&sealed));
                    assert_eq!(open(&k, &sealed, &b(2)), Ok(b(3)));
                    seen.0 += 1;
                }
                "kdf" => {
                    let info = String::from_utf8(b(2)).unwrap();
                    assert_eq!(kdf(&b(1), &info, b(4).len(), &b(3)), Ok(b(4)));
                    seen.1 += 1;
                }
                other => panic!("linha desconhecida: {other}"),
            }
        }
        assert_eq!(seen, (40, 40));
    }

    #[test]
    fn qualquer_bit_trocado_e_qualquer_corte_dao_o_mesmo_erro() {
        let k = Secret::random().unwrap();
        let sealed = seal(&k, b"attack at dawn", b"to: ana").unwrap();
        assert_eq!(sealed.len(), 14 + OVERHEAD);
        assert_eq!(open(&k, &sealed, b"to: ana").unwrap(), b"attack at dawn");
        let refused = |s: &[u8], aad: &[u8]| {
            assert_eq!(open(&k, s, aad).unwrap_err(), "cannot open: wrong key or altered data");
        };
        for bit in 0..sealed.len() * 8 {
            let mut bad = sealed.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            refused(&bad, b"to: ana");
        }
        for n in 0..sealed.len() {
            refused(&sealed[..n], b"to: ana");
        }
        refused(&[sealed.as_slice(), &[0]].concat(), b"to: ana");
        refused(&sealed, b"to: rui");
        refused(&sealed, b"");
        assert!(open(&Secret::random().unwrap(), &sealed, b"to: ana").is_err());
    }

    #[test]
    fn o_nonce_e_sempre_outro() {
        let k = Secret::random().unwrap();
        let nonces: std::collections::HashSet<Vec<u8>> =
            (0..1000).map(|_| seal(&k, b"", b"").unwrap()[..NONCE].to_vec()).collect();
        assert_eq!(nonces.len(), 1000);
    }

    #[test]
    fn o_kdf_recusa_info_vazio_e_tamanhos_fora() {
        assert!(kdf(b"s", "", 32, b"").unwrap_err().contains("`info` cannot be empty"));
        for n in [0, KDF_MAX + 1, usize::MAX] {
            assert!(kdf(b"s", "x", n, b"").unwrap_err().contains("from 1 to 8160"));
        }
        assert_eq!(kdf(b"s", "x", KDF_MAX, b"").unwrap().len(), KDF_MAX);
        assert_ne!(kdf(b"s", "a", 32, b""), kdf(b"s", "b", 32, b""));
    }
}
