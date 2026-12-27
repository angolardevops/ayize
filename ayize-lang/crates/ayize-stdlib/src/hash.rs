//! Hashing: SHA-2, SHA-3, BLAKE3, HMAC, PBKDF2, e o SHA-1 e o MD5 dos protocolos antigos. Os algoritmos são
//! dos crates RustCrypto e do `blake3` (LE-010): a Ayize não implementa criptografia. O `xxh64` é daqui,
//! porque não é criptografia.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256, Sha512};
use sha3::{Sha3_256, Sha3_512};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // escrever numa String não falha
        s
    })
}

/// Calcula o SHA-256 de `data` e devolve os 32 bytes do digest.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// SHA-256 como string hexadecimal (para checksums legíveis).
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&sha256(data))
}

/// SHA3-256 (FIPS 202).
pub fn sha3_256(data: &[u8]) -> [u8; 32] {
    Sha3_256::digest(data).into()
}

/// SHA3-512 (FIPS 202).
pub fn sha3_512(data: &[u8]) -> [u8; 64] {
    Sha3_512::digest(data).into()
}

/// BLAKE3, com os 32 bytes habituais.
pub fn blake3(data: &[u8]) -> [u8; 32] {
    blake3::hash(data).into()
}

/// HMAC-SHA256 (RFC 2104): autenticação de mensagens com chave (cookies assinados,
/// webhooks, JWT-HS256). `key`/`msg` em bytes → 32 bytes de MAC.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    // O HMAC aceita chaves de qualquer tamanho; o `Result` é dos MACs com tamanho fixo.
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(msg);
    mac.finalize().into_bytes().into()
}

/// HMAC-SHA256 em hexadecimal.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    hex(&hmac_sha256(key, msg))
}

/// PBKDF2-HMAC-SHA256 (RFC 8018): deriva uma chave de `dk_len` bytes a partir de uma
/// palavra-passe e de um `salt`, com `iterations` voltas (0 conta como 1). Usada pelo
/// SCRAM-SHA-256 (autenticação PostgreSQL).
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    let mut out = vec![0u8; dk_len];
    pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, iterations.max(1), &mut out);
    out
}

/// SHA-512 (FIPS 180-4). Devolve 64 bytes.
pub fn sha512(data: &[u8]) -> [u8; 64] {
    Sha512::digest(data).into()
}

/// SHA-512 em hexadecimal.
pub fn sha512_hex(data: &[u8]) -> String {
    hex(&sha512(data))
}

/// MD5 (RFC 1321). **Aviso:** o MD5 está quebrado. Existe **só** para o esquema legado `md5`
/// de autenticação do PostgreSQL, nunca como primitiva de segurança.
pub fn md5(data: &[u8]) -> [u8; 16] {
    md5::Md5::digest(data).into()
}

/// MD5 em hexadecimal.
pub fn md5_hex(data: &[u8]) -> String {
    hex(&md5(data))
}

/// SHA-1 (RFC 3174). **Aviso:** o SHA-1 tem colisões conhecidas. Existe **só** para o
/// esquema `mysql_native_password` do MySQL/MariaDB (`SHA1(pw) XOR SHA1(salt +
/// SHA1(SHA1(pw)))`), nunca como primitiva de segurança.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    sha1::Sha1::digest(data).into()
}

/// SHA-1 em hexadecimal.
pub fn sha1_hex(data: &[u8]) -> String {
    hex(&sha1(data))
}

/// xxHash64 (Yann Collet), para repartir dados por chave (`Frame::shuffle`). Não é criptográfico.
///
/// PORQUÊ esta e não a do `HashMap`: o rank de cada chave é um contrato entre processos, por isso a
/// função tem de ser a mesma em todas as versões e plataformas.
pub fn xxh64(data: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;
    let round = |acc: u64, x: u64| acc.wrapping_add(x.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1);
    let u64_le = |b: &[u8]| b.iter().take(8).rev().fold(0u64, |a, &x| a << 8 | u64::from(x));

    let mut stripes = data.chunks_exact(32);
    let mut h = if data.len() >= 32 {
        let mut v = [seed.wrapping_add(P1).wrapping_add(P2), seed.wrapping_add(P2), seed, seed.wrapping_sub(P1)];
        for s in stripes.by_ref() {
            for (acc, lane) in v.iter_mut().zip(s.chunks_exact(8)) {
                *acc = round(*acc, u64_le(lane));
            }
        }
        let mut h = v[0]
            .rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18));
        for acc in v {
            h = (h ^ round(0, acc)).wrapping_mul(P1).wrapping_add(P4);
        }
        h
    } else {
        seed.wrapping_add(P5)
    };
    h = h.wrapping_add(data.len() as u64);

    let mut rest = stripes.remainder();
    while rest.len() >= 8 {
        h = (h ^ round(0, u64_le(&rest[..8]))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        h = (h ^ u64_le(&rest[..4]).wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        rest = &rest[4..];
    }
    for &b in rest {
        h = (h ^ u64::from(b).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
    }
    h = (h ^ (h >> 33)).wrapping_mul(P2);
    h = (h ^ (h >> 29)).wrapping_mul(P3);
    h ^ (h >> 32)
}

#[cfg(test)]
mod xxh64_tests {
    /// Vectores da implementação de referência.
    #[test]
    fn known_vectors() {
        for (input, want) in [
            ("", 0xEF46_DB37_51D8_E999u64),
            ("a", 0xD24E_C4F1_A98C_6E5B),
            ("abc", 0x44BC_2CF5_AD77_0999),
            ("Nobody inspects the spammish repetition", 0xFBCE_A83C_8A37_8BF1),
        ] {
            assert_eq!(super::xxh64(input.as_bytes(), 0), want, "{input:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NIST ACVP (SHA-3) e os vectores do BLAKE3. O ficheiro sai de `tests/vectors/digests.py`.
    #[test]
    fn vectores_do_sha3_e_do_blake3() {
        let bytes = |s: &str| crate::encoding::hex_decode(s).unwrap();
        let mut seen = [0; 3];
        for (n, line) in include_str!("../tests/vectors/digests.txt").lines().enumerate() {
            let f: Vec<&str> = line.split(' ').collect();
            let [alg, msg, want] = f.as_slice() else { panic!("linha {n}: {} campos", f.len()) };
            let (at, got) = match *alg {
                "sha3-256" => (0, sha3_256(&bytes(msg)).to_vec()),
                "sha3-512" => (1, sha3_512(&bytes(msg)).to_vec()),
                "blake3" => {
                    let len = msg.parse().unwrap();
                    (2, blake3(&(0..=250u8).cycle().take(len).collect::<Vec<u8>>()).to_vec())
                }
                _ => panic!("linha {n}: {alg}"),
            };
            assert_eq!(got, bytes(want), "linha {n}");
            seen[at] += 1;
        }
        assert_eq!(seen, [151, 86, 35]);
    }

    #[test]
    fn vector_string_vazia() {
        // vector oficial do SHA-256 para entrada vazia
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn vector_abc() {
        // vector oficial: SHA-256("abc")
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// Todos os comprimentos de 0 a 300: cobre cada fronteira do *padding* (55/56/64, 111/112/128).
    /// O valor esperado é o hash dos 301 resumos concatenados, calculado com o `hashlib` do Python.
    #[test]
    fn fronteiras_do_padding() {
        let data: Vec<u8> = (0..300).map(|i| (i % 251) as u8).collect();
        let all256: Vec<u8> = (0..=300).flat_map(|n| sha256(&data[..n])).collect();
        assert_eq!(sha256_hex(&all256), "b90e35153500e9a471591550ee25a954527c6b4448afff95f7949a2ca93300ce");
        let all512: Vec<u8> = (0..=300).flat_map(|n| sha512(&data[..n])).collect();
        assert_eq!(
            sha512_hex(&all512),
            "da20b3b598f77f25e2e2d1941e345bfe16543f32378fbc8447fbb64f038964cea0808c9d450e5e83ac095f5656c102b2ff15a8e0501c7553a7afe1e0256b5e09"
        );
    }

    #[test]
    fn sha512_vetores_oficiais() {
        assert_eq!(
            sha512_hex(b""),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
             47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            sha512_hex(b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn hmac_sha256_vetor_rfc4231() {
        // RFC 4231 caso 2: key="Jefe", data="what do ya want for nothing?"
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// RFC 4231, casos 1, 3, 6 e 7: chaves curtas, e maiores do que o bloco de 64 bytes.
    #[test]
    fn hmac_sha256_chaves_de_varios_tamanhos() {
        let casos: [(&[u8], &[u8], &str); 4] = [
            (&[0x0b; 20], b"Hi There", "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
            (&[0xaa; 20], &[0xdd; 50], "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"),
            (
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
            (
                &[0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.",
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            ),
        ];
        for (key, msg, want) in casos {
            assert_eq!(hmac_sha256_hex(key, msg), want);
        }
    }

    /// Casos que o SCRAM usa ou que estão no limite: 0 iterações contam como 1, e uma chave
    /// de 0 bytes é vazia.
    #[test]
    fn pbkdf2_nos_limites() {
        assert_eq!(pbkdf2_hmac_sha256(b"p", b"s", 0, 32), pbkdf2_hmac_sha256(b"p", b"s", 1, 32));
        assert!(pbkdf2_hmac_sha256(b"p", b"s", 1, 0).is_empty());
        // RFC 7914, §11: P="Password", S="NaCl", c=80000, dkLen=64.
        let dk = pbkdf2_hmac_sha256(b"Password", b"NaCl", 80_000, 64);
        assert_eq!(
            hex(&dk),
            "4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56\
             a1d425a1225833549adb841b51c9b3176a272bdebba1d078478f62b397f33c8d"
        );
    }

    #[test]
    fn sha1_vetores_rfc3174() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"The quick brown fox jumps over the lazy dog"),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
        // mensagem > 56 bytes força bloco extra (testa o padding)
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn md5_vetores_rfc1321() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        // mensagem que força padding em bloco extra (>56 bytes)
        assert_eq!(
            md5_hex(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn pbkdf2_hmac_sha256_vetor_conhecido() {
        // Vetor PBKDF2-HMAC-SHA256: P="passwd", S="salt", c=1, dkLen=64.
        let dk = pbkdf2_hmac_sha256(b"passwd", b"salt", 1, 64);
        let hex: String = dk.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc\
             49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783"
        );
    }

    #[test]
    fn mensagem_longa_multi_bloco() {
        // 56+ bytes força mais de um bloco de 64 (testa o padding)
        let entrada = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(
            sha256_hex(entrada),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn determinismo() {
        assert_eq!(sha256_hex(b"ayize"), sha256_hex(b"ayize"));
        assert_ne!(sha256_hex(b"ayize"), sha256_hex(b"Ayize"));
    }
}
