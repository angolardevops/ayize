//! Operações de texto que o método de `string` e o da `Column` partilham.
//!
//! PORQUÊ num só sítio: `s.pad_start(3, "0")` e `df["s"].pad_start(3, "0")` têm de dar o mesmo.

use crate::codes::{err, Code};

/// O maior texto que uma operação constrói, em bytes. Acima disto há um erro, e não um aborto por falta
/// de memória.
pub const MAX_BYTES: usize = 1 << 30;

/// A primeira letra em maiúscula, e o resto em minúsculas.
pub fn capitalize(s: &str) -> String {
    let mut it = s.chars();
    match it.next() {
        Some(c) => c.to_uppercase().collect::<String>() + &it.as_str().to_lowercase(),
        None => String::new(),
    }
}

/// Os caracteres `[start, end)`. Um limite para lá do fim é o fim.
pub fn slice(s: &str, start: usize, end: usize) -> String {
    s.chars().take(end).skip(start).collect()
}

/// Enche com `fill` até `width` caracteres, no início ou no fim. Um texto mais comprido fica como está.
pub fn pad(s: &str, width: usize, fill: char, at_start: bool) -> Result<String, String> {
    let missing = width.saturating_sub(s.chars().count());
    if missing.saturating_mul(fill.len_utf8()).saturating_add(s.len()) > MAX_BYTES {
        return Err(err(Code::E0559, format!("padding to {width} characters exceeds the string size limit ({MAX_BYTES} bytes)")));
    }
    Ok(pad_within(s, width, fill, at_start))
}

/// Como [`pad`], para quem já verificou o tamanho.
pub(crate) fn pad_within(s: &str, width: usize, fill: char, at_start: bool) -> String {
    let pad: String = std::iter::repeat_n(fill, width.saturating_sub(s.chars().count())).collect();
    if at_start {
        pad + s
    } else {
        s.to_string() + &pad
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contam_se_caracteres_e_nao_bytes() {
        assert_eq!(slice("ação", 1, 3), "çã");
        assert_eq!((slice("ab", 1, 9), slice("ab", 5, 9)), ("b".into(), "".into()));
        assert_eq!(capitalize("éVORA"), "Évora");
        assert_eq!(pad("é", 3, '0', true).unwrap(), "00é");
        assert_eq!(pad("abcd", 3, '0', false).unwrap(), "abcd");
        assert!(pad("", usize::MAX, 'é', true).unwrap_err().contains("E0559"));
    }
}
