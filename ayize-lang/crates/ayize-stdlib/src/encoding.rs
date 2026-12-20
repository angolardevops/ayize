//! Codificações comuns, sem dependências: **Base64** (RFC 4648), **hexadecimal** e
//! **percent-encoding** (URL). Pares encode/decode com erros explícitos — a base de
//! quase todo o trabalho web/API/auth (JWT, basic-auth, query strings, …).

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Bytes → Base64 padrão (com padding `=`).
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { B64[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Base64 → bytes. Ignora `\n`/`\r`; erra em caracteres inválidos.
pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    // ESTRITO (como `base64.StdEncoding.Strict` do Go e o crate `base64` do Rust):
    // comprimento múltiplo de 4, `=` só no fim (1 ou 2), nada depois do padding, e os
    // bits de enchimento a zero (`QR==` é recusado — só `QQ==` é canónico). Antes o
    // decoder parava no primeiro `=` e aceitava `QQ==!!!lixo` → "A" em silêncio.
    // `\r`/`\n` (quebras MIME) continuam a ser ignorados.
    let val = |c: u8| -> Result<u32, String> {
        match c {
            b'A'..=b'Z' => Ok((c - b'A') as u32),
            b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
            b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("base64: invalid character `{}`", c as char)),
        }
    };
    let data: Vec<u8> = s.bytes().filter(|&c| c != b'\n' && c != b'\r').collect();
    if !data.len().is_multiple_of(4) {
        return Err(format!("base64: input length {} is not a multiple of 4 (missing padding?)", data.len()));
    }
    let pad = data.iter().rev().take_while(|&&c| c == b'=').count();
    if pad > 2 || data[..data.len() - pad].contains(&b'=') {
        return Err("base64: `=` padding is only allowed at the end (at most two)".into());
    }
    let body = &data[..data.len() - pad];
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0u32);
    for &c in body {
        buf = ((buf << 6) | val(c)?) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    if buf & ((1 << bits) - 1) != 0 {
        return Err("base64: non-canonical encoding (trailing padding bits are not zero)".into());
    }
    Ok(out)
}

/// Bytes → hexadecimal (minúsculas).
pub fn hex_encode(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hexadecimal → bytes. Erra em comprimento ímpar ou dígito inválido.
pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let b = s.trim().as_bytes();
    if !b.len().is_multiple_of(2) {
        return Err("hex: input has an odd number of characters".into());
    }
    // por BYTES (não por fatias de `&str`): um carácter não-ASCII fazia `&s[i..i+2]`
    // cortar a meio de um code point e entrar em pânico.
    let nib = |c: u8| (c as char).to_digit(16).filter(|_| c.is_ascii()).map(|d| d as u8);
    b.chunks_exact(2)
        .map(|p| match (nib(p[0]), nib(p[1])) {
            (Some(h), Some(l)) => Ok(h << 4 | l),
            _ => Err(format!("hex: invalid byte `{}`", String::from_utf8_lossy(p))),
        })
        .collect()
}

/// String → percent-encoding (mantém `A-Z a-z 0-9 - _ . ~`, o conjunto não-reservado).
pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Percent-encoding → string (`+` vira espaço, `%XX` descodifica). Erra se UTF-8 inválido.
pub fn url_decode(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                if i + 2 >= b.len() {
                    return Err("url: truncated percent-escape".into());
                }
                let h = std::str::from_utf8(&b[i + 1..i + 3]).map_err(|_| "url: bad escape".to_string())?;
                out.push(u8::from_str_radix(h, 16).map_err(|_| format!("url: invalid escape %{h}"))?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "url: decoded bytes are not valid UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip_e_vetores() {
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_encode(b"M"), "TQ==");
        assert_eq!(base64_encode(b""), "");
        for s in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", b"\x00\xff\x10"] {
            assert_eq!(base64_decode(&base64_encode(s)).unwrap(), s.to_vec());
        }
        assert!(base64_decode("@@@@").is_err());
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(hex_encode(b"\x00\xab\xff"), "00abff");
        assert_eq!(hex_decode("00ABff").unwrap(), vec![0x00, 0xab, 0xff]);
        assert!(hex_decode("abc").is_err()); // ímpar
        assert!(hex_decode("zz").is_err()); // inválido
    }

    #[test]
    fn url_round_trip() {
        assert_eq!(url_encode("a b&c=d/e"), "a%20b%26c%3Dd%2Fe");
        assert_eq!(url_decode("a%20b%26c").unwrap(), "a b&c");
        assert_eq!(url_decode("a+b").unwrap(), "a b");
        assert!(url_decode("%2").is_err());
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_base64_estrito() {
        // antes: "QQ==!!!garbage" → "A"; "QR==" → "A".
        assert!(base64_decode("QQ==!!!garbage").is_err());
        assert!(base64_decode("QR==").unwrap_err().contains("non-canonical"));
        assert!(base64_decode("QQ").is_err());
        assert!(base64_decode("QQ===").is_err());
        assert!(base64_decode("Q=Q=").is_err());
        assert_eq!(base64_decode("QQ=="), Ok(b"A".to_vec()));
        assert_eq!(base64_decode("QUJD\r\nREVG"), Ok(b"ABCDEF".to_vec()));
        assert_eq!(base64_decode(""), Ok(vec![]));
        for s in [&b""[..], b"a", b"ab", b"abc", &[0xff, 0, 0xfe, 7]] {
            assert_eq!(base64_decode(&base64_encode(s)).unwrap(), s.to_vec());
        }
    }

    #[test]
    fn audit_hex_nao_ascii_e_err() {
        // antes: "aéa" (4 bytes) cortava `&s[1..3]` a meio do 'é' → pânico (E0500).
        assert!(hex_decode("aéa").unwrap_err().contains("invalid byte"));
        assert!(hex_decode("éé").is_err());
        assert!(hex_decode("+1").is_err()); // from_str_radix aceitaria "+1"
        assert_eq!(hex_decode(" 0aFf "), Ok(vec![0x0a, 0xff]));
    }
}
