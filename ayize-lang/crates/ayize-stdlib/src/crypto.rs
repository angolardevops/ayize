//! Aleatoriedade **criptograficamente segura** (CSPRNG) — para tokens, chaves,
//! nonces, salts. Distinto do módulo `random` (xoshiro), que é rápido e
//! **reprodutível** (para simulação/ML) mas **NÃO** seguro.
//!
//! Princípio (auditoria Graydon): *nunca inventar cripto*. A entropia vem do
//! gerador do sistema operativo, através do `ring` (que o TLS já usa): `getrandom` em Linux,
//! `getentropy` em macOS e o gerador do sistema em Windows.
//! Não se abre `/dev/urandom` à mão: não existe em Windows, e pode faltar num contentor mínimo.
//!
//! ⚠️ Não usar `random` para segredos: a sua sequência é previsível a partir da
//! seed. Usa SEMPRE `crypto` para qualquer valor com implicações de segurança.

use ring::rand::{SecureRandom, SystemRandom};

/// `n` bytes do CSPRNG do sistema. `Err` se a fonte de entropia não estiver
/// disponível (em vez de devolver bytes fracos/previsíveis em silêncio).
pub fn rand_bytes(n: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| std::io::Error::other("the operating system's random generator failed"))?;
    Ok(buf)
}

/// Um `u64` seguro e uniforme.
pub fn rand_u64() -> std::io::Result<u64> {
    let b = rand_bytes(8)?;
    Ok(u64::from_le_bytes(b.try_into().expect("8 bytes")))
}

/// Um inteiro uniforme em `[0, max)`, sem viés de módulo (rejection sampling).
pub fn rand_below(max: u64) -> std::io::Result<u64> {
    if max == 0 {
        return Ok(0);
    }
    let zone = u64::MAX - (u64::MAX % max); // maior múltiplo de `max` que cabe
    loop {
        let r = rand_u64()?;
        if r < zone {
            return Ok(r % max);
        }
    }
}

/// Um token aleatório seguro em hexadecimal (`n_bytes` de entropia → `2*n_bytes`
/// caracteres). Ex.: `token_hex(16)` → 32 hex (128 bits) para um ID de sessão.
pub fn token_hex(n_bytes: usize) -> std::io::Result<String> {
    let bytes = rand_bytes(n_bytes)?;
    let mut s = String::with_capacity(n_bytes * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rand_bytes_tem_o_tamanho_certo() {
        assert_eq!(rand_bytes(32).unwrap().len(), 32);
        assert!(rand_bytes(0).unwrap().is_empty());
    }

    #[test]
    fn nao_e_reproduzivel_ao_contrario_do_random() {
        // A diferença-chave vs `random`: duas leituras são (praticamente sempre)
        // distintas — não há seed que reproduza a sequência.
        assert_ne!(rand_bytes(16).unwrap(), rand_bytes(16).unwrap());
        assert_ne!(rand_u64().unwrap(), rand_u64().unwrap());
    }

    #[test]
    fn rand_below_fica_no_intervalo_e_cobre() {
        let mut vistos = std::collections::HashSet::new();
        for _ in 0..2000 {
            let v = rand_below(10).unwrap();
            assert!(v < 10);
            vistos.insert(v);
        }
        // em 2000 amostras de [0,10) é virtualmente certo cobrir os 10 valores.
        assert_eq!(vistos.len(), 10);
        assert_eq!(rand_below(1).unwrap(), 0);
    }

    #[test]
    fn token_hex_e_hex_do_tamanho_certo() {
        let t = token_hex(16).unwrap();
        assert_eq!(t.len(), 32);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
        // dois tokens diferentes (sem colisão prática).
        assert_ne!(token_hex(16).unwrap(), token_hex(16).unwrap());
    }
}
