//! UUIDs (RFC 9562) — inspirado no `github.com/google/uuid` do Go. Gera a forma
//! canónica `8-4-4-4-12` em minúsculas.
//!
//! - **v4** (aleatório): 122 bits de entropia do CSPRNG do SO — o `uuid.New()` do Go.
//! - **v7** (ordenado no tempo): 48 bits de timestamp Unix-ms + aleatório — o
//!   `uuid.NewV7()`. Ordenável por geração (ótimo para chaves de BD, IDs de pedido/
//!   trace numa app de LLM), sem revelar MAC (ao contrário do v1).
//!
//! A entropia vem do `crypto` (CSPRNG); nunca do `random` (reprodutível, inseguro).

use crate::crypto;
use crate::time;

/// Formata 16 bytes na forma canónica `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`.
fn format(b: &[u8; 16]) -> String {
    let mut s = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

/// Põe os bits de versão (`ver`, 1..15) e de variante (RFC 4122 = `10`) nos sítios certos.
fn set_version_variant(b: &mut [u8; 16], ver: u8) {
    b[6] = (b[6] & 0x0F) | (ver << 4);
    b[8] = (b[8] & 0x3F) | 0x80;
}

/// UUID **v4** (aleatório). `Err` se a fonte de entropia falhar (nunca bytes fracos).
pub fn v4() -> std::io::Result<String> {
    let r = crypto::rand_bytes(16)?;
    let mut b = [0u8; 16];
    b.copy_from_slice(&r);
    set_version_variant(&mut b, 4);
    Ok(format(&b))
}

/// UUID **v7** (ordenado no tempo): 48 bits de timestamp Unix-ms (big-endian) + 74 bits
/// aleatórios. Dois UUIDs gerados em milissegundos diferentes ordenam-se lexicograficamente
/// pela ordem de criação.
pub fn v7() -> std::io::Result<String> {
    let ms = time::unix_millis() as u64; // cabe em 48 bits até ~ano 10889
    let r = crypto::rand_bytes(10)?;
    let mut b = [0u8; 16];
    b[0] = (ms >> 40) as u8;
    b[1] = (ms >> 32) as u8;
    b[2] = (ms >> 24) as u8;
    b[3] = (ms >> 16) as u8;
    b[4] = (ms >> 8) as u8;
    b[5] = ms as u8;
    b[6..16].copy_from_slice(&r);
    set_version_variant(&mut b, 7);
    Ok(format(&b))
}

/// O UUID nulo (`00000000-0000-0000-0000-000000000000`).
pub fn nil() -> String {
    format(&[0u8; 16])
}

/// Faz o parse de um UUID, devolvendo a forma canónica em minúsculas. Aceita com ou sem
/// hífens, maiúsculas/minúsculas e o envólucro `urn:uuid:` (como o `uuid.Parse` do Go).
/// `Err` se não forem 32 dígitos hex válidos.
pub fn parse(s: &str) -> Result<String, String> {
    let t = s.trim();
    let t = t.strip_prefix("urn:uuid:").unwrap_or(t);
    let t = t.strip_prefix('{').and_then(|x| x.strip_suffix('}')).unwrap_or(t);
    let hex: String = t.chars().filter(|&c| c != '-').collect();
    if hex.len() != 32 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("uuid: `{s}` is not a valid UUID (expected 32 hex digits)"));
    }
    let mut b = [0u8; 16];
    for i in 0..16 {
        b[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| "uuid: invalid hex digit".to_string())?;
    }
    Ok(format(&b))
}

/// `true` se `s` for um UUID válido.
pub fn is_valid(s: &str) -> bool {
    parse(s).is_ok()
}

/// A versão (1..15) de um UUID, ou `Err` se inválido.
pub fn version(s: &str) -> Result<i64, String> {
    let canon = parse(s)?;
    let v = u8::from_str_radix(&canon[14..15], 16).map_err(|_| "uuid: invalid version".to_string())?;
    Ok(v as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_canonical(s: &str) -> bool {
        let b = s.as_bytes();
        s.len() == 36
            && b[8] == b'-'
            && b[13] == b'-'
            && b[18] == b'-'
            && b[23] == b'-'
            && s.chars().enumerate().all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
            && s.chars().filter(|c| c.is_ascii_hexdigit()).all(|c| !c.is_ascii_uppercase())
    }

    #[test]
    fn v4_tem_versao_e_variante_certas() {
        let u = v4().unwrap();
        assert!(is_canonical(&u), "forma inválida: {u}");
        assert_eq!(&u[14..15], "4", "versão deve ser 4: {u}");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"), "variante RFC 4122: {u}");
        assert_ne!(v4().unwrap(), v4().unwrap(), "dois v4 não devem colidir");
    }

    #[test]
    fn v7_tem_versao_7_e_e_ordenavel() {
        let a = v7().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
        let b = v7().unwrap();
        assert!(is_canonical(&a) && is_canonical(&b));
        assert_eq!(&a[14..15], "7");
        assert_eq!(&b[14..15], "7");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
        // gerado mais tarde → lexicograficamente maior (ordenação temporal).
        assert!(b > a, "v7 deviam ordenar pelo tempo: {a} vs {b}");
    }

    #[test]
    fn parse_normaliza_e_valida() {
        assert_eq!(parse("550E8400-E29B-41D4-A716-446655440000").unwrap(), "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(parse("550e8400e29b41d4a716446655440000").unwrap(), "550e8400-e29b-41d4-a716-446655440000"); // sem hífens
        assert_eq!(parse("urn:uuid:550e8400-e29b-41d4-a716-446655440000").unwrap(), "550e8400-e29b-41d4-a716-446655440000");
        assert!(parse("not-a-uuid").is_err());
        assert!(parse("550e8400-e29b-41d4-a716-44665544000").is_err()); // 31 dígitos
        assert!(is_valid(&v4().unwrap()));
        assert_eq!(version(&v7().unwrap()).unwrap(), 7);
        assert_eq!(nil(), "00000000-0000-0000-0000-000000000000");
    }

    #[test]
    fn round_trip_parse_de_gerados() {
        for _ in 0..50 {
            let u = v4().unwrap();
            assert_eq!(parse(&u).unwrap(), u);
        }
    }
}
