//! Normalização **Unicode** (UAX #15): NFC, NFD, NFKC, NFKD. Importa para a fidelidade
//! de tokenização (limpar input antes de tokenizar) e para comparar texto de forma
//! robusta. Implementa o algoritmo completo — decomposição (canónica/compat + Hangul
//! algorítmico), ordenação canónica por *combining class*, e composição canónica.
//!
//! As tabelas (`unicode_data.rs`) são **geradas** do `unicodedata` do Python (a
//! referência); o `encode` é validado bit-a-bit contra ela (ver testes).

use crate::unicode_data::{CANON_DECOMP, CCC, COMPAT_DECOMP, COMPOSE};
use std::collections::HashMap;
use std::sync::OnceLock;

// Constantes do algoritmo Hangul (UAX #15).
const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT; // 588
const S_COUNT: u32 = L_COUNT * N_COUNT; // 11172

fn ccc_map() -> &'static HashMap<u32, u8> {
    static M: OnceLock<HashMap<u32, u8>> = OnceLock::new();
    M.get_or_init(|| CCC.iter().copied().collect())
}
fn canon_map() -> &'static HashMap<u32, &'static [u32]> {
    static M: OnceLock<HashMap<u32, &'static [u32]>> = OnceLock::new();
    M.get_or_init(|| CANON_DECOMP.iter().map(|&(c, d)| (c, d)).collect())
}
fn compat_map() -> &'static HashMap<u32, &'static [u32]> {
    static M: OnceLock<HashMap<u32, &'static [u32]>> = OnceLock::new();
    M.get_or_init(|| COMPAT_DECOMP.iter().map(|&(c, d)| (c, d)).collect())
}
fn compose_map() -> &'static HashMap<(u32, u32), u32> {
    static M: OnceLock<HashMap<(u32, u32), u32>> = OnceLock::new();
    M.get_or_init(|| COMPOSE.iter().map(|&(a, b, c)| ((a, b), c)).collect())
}

fn ccc(c: u32) -> u8 {
    ccc_map().get(&c).copied().unwrap_or(0)
}

/// Decompõe um *code point* recursivamente para `out`. `compat=true` aplica também as
/// decomposições de compatibilidade (NFKD); senão só as canónicas (NFD). Hangul é
/// decomposto algoritmicamente.
fn decompose_cp(c: u32, compat: bool, out: &mut Vec<u32>) {
    // Hangul: sílaba → L V (T) por fórmula.
    if (S_BASE..S_BASE + S_COUNT).contains(&c) {
        let s = c - S_BASE;
        out.push(L_BASE + s / N_COUNT);
        out.push(V_BASE + (s % N_COUNT) / T_COUNT);
        let t = s % T_COUNT;
        if t != 0 {
            out.push(T_BASE + t);
        }
        return;
    }
    let mapping = if compat {
        compat_map().get(&c).or_else(|| canon_map().get(&c))
    } else {
        canon_map().get(&c)
    };
    match mapping {
        Some(parts) => {
            for &p in *parts {
                decompose_cp(p, compat, out);
            }
        }
        None => out.push(c),
    }
}

/// Ordenação canónica: ordena, de forma **estável**, cada sequência de marcas
/// combinatórias por *combining class* crescente (UAX #15, passo de reordenação).
fn canonical_order(cps: &mut [u32]) {
    let n = cps.len();
    if n < 2 {
        return;
    }
    // bubble sort estável restrito a pares com ccc > 0 (só troca quando desordenado).
    let mut i = 0;
    while i + 1 < n {
        let (a, b) = (ccc(cps[i]), ccc(cps[i + 1]));
        if a > b && b > 0 {
            cps.swap(i, i + 1);
            if i > 0 {
                i -= 1;
                continue;
            }
        }
        i += 1;
    }
}

fn decompose(s: &str, compat: bool) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        decompose_cp(ch as u32, compat, &mut out);
    }
    canonical_order(&mut out);
    out
}

/// Composição canónica (UAX #15): recombina o resultado de uma decomposição. Hangul é
/// recomposto algoritmicamente; o resto pela tabela `COMPOSE`, respeitando o bloqueio
/// por *combining class*.
fn compose(cps: &[u32]) -> Vec<u32> {
    if cps.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<u32> = Vec::with_capacity(cps.len());
    out.push(cps[0]);
    let mut starter: Option<usize> = if ccc(cps[0]) == 0 { Some(0) } else { None };
    let mut last_ccc: u8 = ccc(cps[0]);
    for &c in &cps[1..] {
        let cc = ccc(c);
        // não-bloqueado: c segue diretamente o starter, ou a marca anterior tem ccc menor.
        let adjacent = starter == Some(out.len() - 1);
        if let Some(sp) = starter {
            if adjacent || last_ccc < cc {
                if let Some(p) = primary_composite(out[sp], c) {
                    out[sp] = p;
                    continue; // compôs: não altera last_ccc nem empurra
                }
            }
        }
        if cc == 0 {
            starter = Some(out.len());
            last_ccc = 0;
        } else {
            last_ccc = cc;
        }
        out.push(c);
    }
    out
}

/// Composição primária de dois *code points* (Hangul algorítmico + tabela canónica).
fn primary_composite(a: u32, b: u32) -> Option<u32> {
    // Hangul L + V → LV ; LV + T → LVT.
    if (L_BASE..L_BASE + L_COUNT).contains(&a) && (V_BASE..V_BASE + V_COUNT).contains(&b) {
        let li = a - L_BASE;
        let vi = b - V_BASE;
        return Some(S_BASE + (li * V_COUNT + vi) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&a) && (a - S_BASE).is_multiple_of(T_COUNT) && (T_BASE + 1..T_BASE + T_COUNT).contains(&b) {
        return Some(a + (b - T_BASE));
    }
    compose_map().get(&(a, b)).copied()
}

fn to_string(cps: &[u32]) -> String {
    cps.iter().filter_map(|&c| char::from_u32(c)).collect()
}

/// NFD — decomposição canónica.
pub fn nfd(s: &str) -> String {
    to_string(&decompose(s, false))
}
/// NFKD — decomposição de compatibilidade.
pub fn nfkd(s: &str) -> String {
    to_string(&decompose(s, true))
}
/// NFC — decomposição canónica seguida de composição canónica.
pub fn nfc(s: &str) -> String {
    to_string(&compose(&decompose(s, false)))
}
/// NFKC — decomposição de compatibilidade seguida de composição canónica.
pub fn nfkc(s: &str) -> String {
    to_string(&compose(&decompose(s, true)))
}

/// Distância de edição de **Levenshtein** entre `a` e `b` (nº mínimo de inserções,
/// remoções e substituições). Opera sobre *code points* (não bytes). Métrica de
/// avaliação comum (exact-match difuso, dedup de saídas).
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// O nome de `names` mais parecido com `missing`, para um «did you mean»: o mesmo nome com outras
/// maiúsculas, ou à distância de edição de `max(1, len/3)` (duas letras trocadas contam como uma
/// edição). Em empate, o primeiro.
pub fn closest<'a>(missing: &str, names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let sorted = |s: &str| {
        let mut v: Vec<char> = s.chars().collect();
        v.sort_unstable();
        v
    };
    let low = missing.to_lowercase();
    let limit = (low.chars().count() / 3).max(1);
    let mut best: Option<(usize, &str)> = None;
    for name in names {
        let n = name.to_lowercase();
        let d = match levenshtein(&low, &n) {
            2 if sorted(&low) == sorted(&n) => 1,
            d => d,
        };
        // Um nome de uma letra está à distância 1 de qualquer outra: não é uma sugestão.
        if d > limit || (d > 0 && n.chars().count() < 2) {
            continue;
        }
        if best.is_none_or(|(b, _)| d < b) {
            best = Some((d, name));
        }
    }
    best.map(|(_, n)| n)
}

/// Quebra `s` em linhas com no máximo `width` *code points* cada, quebrando só em
/// espaços (greedy word-wrap). As quebras de linha existentes (`\n`) são preservadas
/// (cada parágrafo é quebrado em separado). Uma palavra maior que `width` fica sozinha
/// na sua linha (não é cortada a meio). `width == 0` devolve `s` inalterado.
pub fn wrap(s: &str, width: usize) -> String {
    if width == 0 {
        return s.to_string();
    }
    let mut out: Vec<String> = Vec::new();
    for paragraph in s.split('\n') {
        let mut line = String::new();
        let mut line_len = 0usize;
        for word in paragraph.split_whitespace() {
            let wlen = word.chars().count();
            if line.is_empty() {
                line.push_str(word);
                line_len = wlen;
            } else if line_len + 1 + wlen <= width {
                line.push(' ');
                line.push_str(word);
                line_len += 1 + wlen;
            } else {
                out.push(std::mem::take(&mut line));
                line.push_str(word);
                line_len = wlen;
            }
        }
        out.push(line); // pode ser vazia (parágrafo em branco preservado)
    }
    out.join("\n")
}

/// Similaridade em `[0, 1]`: `1 - distância / max(len)`. `1.0` para strings iguais,
/// `0.0` para nada em comum (de comprimento igual). Útil como score de fuzzy-match.
pub fn similarity(a: &str, b: &str) -> f64 {
    let max = a.chars().count().max(b.chars().count());
    if max == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f64 / max as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_quebra_em_espacos() {
        assert_eq!(wrap("the quick brown fox", 9), "the quick\nbrown fox");
        assert_eq!(wrap("hello world", 100), "hello world"); // cabe tudo
        // palavra maior que a largura fica sozinha (não corta).
        assert_eq!(wrap("a supercalifragilistic b", 5), "a\nsupercalifragilistic\nb");
        // \n existente é preservado (parágrafos separados).
        assert_eq!(wrap("a b\nc d", 3), "a b\nc d");
        assert_eq!(wrap("anything", 0), "anything"); // width 0 = sem mudança
    }

    #[test]
    fn levenshtein_e_similaridade() {
        assert_eq!(levenshtein("kitten", "sitting"), 3); // caso clássico
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("abc", "abc"), 0);
        assert_eq!(levenshtein("café", "cafe"), 1); // 1 substituição (unicode)
        assert!((similarity("abc", "abc") - 1.0).abs() < 1e-12);
        assert!((similarity("kitten", "sitting") - (1.0 - 3.0 / 7.0)).abs() < 1e-12);
        assert!((similarity("", "") - 1.0).abs() < 1e-12);
    }

    #[test]
    fn casos_basicos() {
        // "é" pré-composto (U+00E9) vs. "e" + acento combinatório (U+0301).
        let precomposed = "\u{00e9}";
        let decomposed = "e\u{0301}";
        assert_eq!(nfc(decomposed), precomposed);
        assert_eq!(nfd(precomposed), decomposed);
        // ligadura ﬁ (U+FB01): NFKC expande para "fi"; NFC mantém.
        assert_eq!(nfkc("\u{fb01}"), "fi");
        assert_eq!(nfc("\u{fb01}"), "\u{fb01}");
        // Hangul: 가 (U+AC00) = ᄀ(U+1100) + ᅡ(U+1161).
        assert_eq!(nfd("\u{ac00}"), "\u{1100}\u{1161}");
        assert_eq!(nfc("\u{1100}\u{1161}"), "\u{ac00}");
        // ASCII é invariante.
        assert_eq!(nfc("hello world"), "hello world");
    }

    #[test]
    fn iguais_ao_unicodedata() {
        // Valida as 4 formas BIT-A-BIT contra o `unicodedata` do Python (fixture).
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/text");
        let txt = std::fs::read_to_string(format!("{dir}/norm.txt")).expect("norm.txt");
        let mut cases = 0;
        for line in txt.lines() {
            // formato: <input>\t<nfc>\t<nfd>\t<nfkc>\t<nfkd> (cada campo em \u escapado)
            let f: Vec<String> = line.split('\t').map(unescape).collect();
            if f.len() != 5 {
                continue;
            }
            assert_eq!(nfc(&f[0]), f[1], "NFC difere para {:?}", f[0]);
            assert_eq!(nfd(&f[0]), f[2], "NFD difere para {:?}", f[0]);
            assert_eq!(nfkc(&f[0]), f[3], "NFKC difere para {:?}", f[0]);
            assert_eq!(nfkd(&f[0]), f[4], "NFKD difere para {:?}", f[0]);
            cases += 1;
        }
        assert!(cases >= 20, "deviam ser ≥20 casos, foram {cases}");
    }

    fn unescape(s: &str) -> String {
        // decodifica \uXXXX (e \uXXXXXX para astrais, 6 dígitos) do fixture.
        let b: Vec<char> = s.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == '\\' && i + 1 < b.len() && b[i + 1] == 'u' {
                let n: usize = if i + 2 < b.len() && b[i + 2] == '{' {
                    // \u{XXXX}
                    let end = (i + 3..b.len()).find(|&j| b[j] == '}').unwrap();
                    let hex: String = b[i + 3..end].iter().collect();
                    let cp = u32::from_str_radix(&hex, 16).unwrap();
                    out.push(char::from_u32(cp).unwrap());
                    i = end + 1;
                    continue;
                } else {
                    4
                };
                let hex: String = b[i + 2..i + 2 + n].iter().collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap());
                i += 2 + n;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        out
    }
}
