//! JSON nativo — parser + serializador (sem dependências). O lever de interop nº 1:
//! configs, APIs e datasets falam JSON. Preserva a ordem das chaves dos objectos.

use std::fmt::Write as _;
use crate::codes::{err, Code};

/// Um valor JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// Inteiro exacto (preserva i64 > 2^53, e distingue `1` de `1.0`). Os literais sem
    /// ponto/expoente parseiam para aqui; com ponto/expoente vão para `Num`.
    Int(i64),
    Num(f64),
    Str(String),
    Array(Vec<Json>),
    /// Objecto com ordem de inserção preservada.
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Acede a um campo de um objecto pelo nome.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Faz o parse de uma string JSON.
/// Profundidade máxima de aninhamento. Input não-confiável com milhares de `[`/`{`
/// aninhados deixa de causar *stack overflow* (DoS) e passa a um `Err` limpo (H2).
pub const MAX_JSON_DEPTH: usize = 256;

pub fn parse(src: &str) -> Result<Json, String> {
    let mut p = Parser { bytes: src.as_bytes(), pos: 0, depth: 0 };
    p.skip_ws();
    let v = p.value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(p.err("trailing garbage after JSON value"));
    }
    Ok(v)
}

/// **Repara** JSON quase-válido (tipicamente produzido por um LLM) e devolve a forma
/// canónica re-serializada. Aplica, por esta ordem: remoção de *code fences* markdown
/// (```` ```json … ``` ````), extração do valor JSON (do 1.º `{`/`[` ao `}`/`]` que
/// fecha), e remoção de **vírgulas finais** antes de `}`/`]` (respeitando strings).
/// Depois faz o parse normal — se ainda assim falhar, devolve `Err` (não inventa dados).
pub fn repair(src: &str) -> Result<String, String> {
    let mut s = src.trim();
    // 1. remove code fences ```json ... ``` ou ``` ... ```
    if let Some(rest) = s.strip_prefix("```") {
        // salta a info de linguagem até à primeira newline
        let after = rest.find('\n').map(|i| &rest[i + 1..]).unwrap_or(rest);
        s = after.strip_suffix("```").unwrap_or(after).trim();
    }
    // 2. extrai do 1.º { ou [ até ao } ou ] correspondente (ignora prosa à volta).
    let start = s.find(['{', '[']);
    let end = s.rfind(['}', ']']);
    let core = match (start, end) {
        (Some(a), Some(b)) if b >= a => &s[a..=b],
        _ => s,
    };
    // 3. remove vírgulas finais (`,` seguida de `}`/`]`), fora de strings.
    let cleaned = strip_trailing_commas(core);
    // 4. valida com o parser normal; devolve a forma canónica.
    let v = parse(&cleaned)?;
    Ok(to_string(&v))
}

/// Remove vírgulas finais antes de `}`/`]`, ignorando o que está dentro de strings.
fn strip_trailing_commas(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            // olha o próximo não-espaço: se for } ou ], salta a vírgula.
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                i += 1; // descarta a vírgula
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Serializa um valor JSON para texto (compacto).
pub fn to_string(v: &Json) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

/// Representa um `Num` (float) em JSON: NaN/Inf não existem em JSON → `null` (o
/// `json.to_string` da linguagem recusa-os antes, com E0535); um float
/// redondo mantém o ponto (`1.0`, não `1`) para não voltar a ler como inteiro (`Json::Int`).
fn num_repr(n: f64) -> String {
    if !n.is_finite() {
        return "null".to_string();
    }
    let s = n.to_string();
    if s.contains(['.', 'e', 'E']) {
        s
    } else {
        format!("{s}.0")
    }
}

fn write_json(v: &Json, out: &mut String) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Int(n) => {
            let _ = write!(out, "{n}");
        }
        Json::Num(n) => out.push_str(&num_repr(*n)),
        Json::Str(s) => write_escaped(s, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Json::Object(pairs) => {
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_escaped(k, out);
                out.push(':');
                write_json(val, out);
            }
            out.push('}');
        }
    }
}

// ── Pretty-printing (json.jq) ──────────────────────────────────────────────
// Códigos ANSI para a saída colorida no terminal (estilo `jq`).
const C_KEY: &str = "\x1b[36m"; // ciano — chaves
const C_STR: &str = "\x1b[32m"; // verde — strings
const C_NUM: &str = "\x1b[33m"; // amarelo — números
const C_LIT: &str = "\x1b[35m"; // magenta — true/false/null
const C_RST: &str = "\x1b[0m";

fn paint(color: bool, code: &str, text: &str) -> String {
    if color {
        format!("{code}{text}{C_RST}")
    } else {
        text.to_string()
    }
}

fn quoted(s: &str) -> String {
    let mut out = String::new();
    write_escaped(s, &mut out);
    out
}

/// Pretty-print indentado (elegante), sem cor — ideal para ficheiros e pipes.
/// `indent` = nº de espaços por nível.
pub fn jq(v: &Json, indent: usize) -> String {
    jq_impl(v, indent, 0, false)
}

/// Pretty-print indentado e **colorido** (ANSI) — para o terminal, estilo `jq`.
pub fn jq_color(v: &Json, indent: usize) -> String {
    jq_impl(v, indent, 0, true)
}

fn jq_impl(v: &Json, indent: usize, depth: usize, color: bool) -> String {
    let pad = |d: usize| " ".repeat(indent * d);
    match v {
        Json::Null => paint(color, C_LIT, "null"),
        Json::Bool(b) => paint(color, C_LIT, if *b { "true" } else { "false" }),
        Json::Int(n) => paint(color, C_NUM, &n.to_string()),
        Json::Num(n) => paint(color, C_NUM, &num_repr(*n)),
        Json::Str(s) => paint(color, C_STR, &quoted(s)),
        Json::Array(items) => {
            if items.is_empty() {
                return "[]".to_string();
            }
            let mut out = String::from("[\n");
            for (i, item) in items.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                out.push_str(&jq_impl(item, indent, depth + 1, color));
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push(']');
            out
        }
        Json::Object(pairs) => {
            if pairs.is_empty() {
                return "{}".to_string();
            }
            let mut out = String::from("{\n");
            for (i, (k, val)) in pairs.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                out.push_str(&paint(color, C_KEY, &quoted(k)));
                out.push_str(": ");
                out.push_str(&jq_impl(val, indent, depth + 1, color));
                if i + 1 < pairs.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push('}');
            out
        }
    }
}

/// `true` se `t` respeita a gramática de número do RFC 8259 §6.
fn json_number_grammar(t: &str) -> bool {
    let b = t.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - s
    };
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(c) if c.is_ascii_digit() => {
            digits(&mut i);
        }
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

fn write_escaped(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            // RFC 8259 §7: qualquer carácter de controlo < 0x20 TEM de ser escapado (senão o
            // texto produzido não é JSON válido). U+2028/U+2029 também, por segurança ao
            // embeber em JavaScript (são terminadores de linha em JS < ES2019).
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Lê exactamente 4 dígitos hex de um escape `\uXXXX` (o `\u` já consumido).
    fn read_u16_escape(&mut self) -> Result<u16, String> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let b = self.peek().ok_or_else(|| format!("{}: truncated \\u escape", Code::E0563.as_str()))?;
            self.pos += 1;
            let d = (b as char)
                .to_digit(16)
                .ok_or_else(|| format!("{}: invalid hex digit `{}` in \\u escape", Code::E0563.as_str(), b as char))?;
            v = (v << 4) | d as u16;
        }
        Ok(v)
    }

    /// `linha:coluna` (1-based) do offset atual — formato consistente com toml/yaml.
    fn loc(&self) -> String {
        let upto = &self.bytes[..self.pos.min(self.bytes.len())];
        let line = upto.iter().filter(|&&c| c == b'\n').count() + 1;
        let col = upto.len() - upto.iter().rposition(|&c| c == b'\n').map(|i| i + 1).unwrap_or(0) + 1;
        format!("{line}:{col}")
    }

    /// Erro com `at line L:C`.
    fn err(&self, msg: impl std::fmt::Display) -> String {
        format!("{}: {msg} at line {}", Code::E0563.as_str(), self.loc())
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.nested(Self::object),
            Some(b'[') => self.nested(Self::array),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') | Some(b'f') => self.boolean(),
            Some(b'n') => self.null(),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            // Nomeia o CARÁCTER, não o byte cru: um `}` inesperado deve ler-se
            // `'}'`, não `Some(125)` (Debug de `Option<u8>`) a vazar para o utilizador.
            other => {
                let what = match other {
                    Some(b) if b.is_ascii_graphic() => format!("'{}'", b as char),
                    Some(b) => format!("byte 0x{b:02x}"),
                    None => "end of input".to_string(),
                };
                Err(self.err(format!("unexpected token: {what}")))
            }
        }
    }

    /// Entra num container (`{`/`[`) contando a profundidade — para o input não
    /// poder forçar recursão ilimitada (DoS). `Err` limpo ao exceder o limite.
    fn nested(&mut self, f: fn(&mut Self) -> Result<Json, String>) -> Result<Json, String> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(format!("{}: JSON nesting too deep (> {MAX_JSON_DEPTH}); possible DoS", Code::E0563.as_str()));
        }
        let r = f(self);
        self.depth -= 1;
        r
    }

    fn object(&mut self) -> Result<Json, String> {
        self.pos += 1; // '{'
        let mut pairs: Vec<(String, Json)> = Vec::new();
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(pairs));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':'"));
            }
            self.pos += 1;
            let val = self.value()?;
            // Chave duplicada: a ÚLTIMA ganha (como `encoding/json` do Go e o `serde_json`),
            // na posição da primeira. Nunca ficam duas entradas com a mesma chave — senão
            // um proxy e um backend leriam valores diferentes do mesmo payload.
            match index.get(&key) {
                Some(&i) => pairs[i].1 = val,
                None => {
                    index.insert(key.clone(), pairs.len());
                    pairs.push((key, val));
                }
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(pairs));
                }
                _ => return Err(self.err("expected ',' or '}'")),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            let v = self.value()?;
            items.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(self.err("expected ',' or ']'")),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(self.err("expected '\"'"));
        }
        self.pos += 1;
        // Acumulamos BYTES (não `c as char`) para preservar UTF-8 multi-byte (ex.: "olá").
        let mut buf: Vec<u8> = Vec::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'"' => return String::from_utf8(buf).map_err(|_| "invalid UTF-8".to_string()),
                b'\\' => {
                    let e = self.peek().ok_or("escape at end of input")?;
                    self.pos += 1;
                    match e {
                        b'"' => buf.push(b'"'),
                        b'\\' => buf.push(b'\\'),
                        b'/' => buf.push(b'/'),
                        b'n' => buf.push(b'\n'),
                        b't' => buf.push(b'\t'),
                        b'r' => buf.push(b'\r'),
                        b'b' => buf.push(0x08),
                        b'f' => buf.push(0x0C),
                        // `\uXXXX` — OBRIGATÓRIO no RFC 8259, incl. pares surrogate
                        // (😀). Antes era rejeitado, o que recusava JSON
                        // válido de qualquer API real com unicode escapado.
                        b'u' => {
                            let hi = self.read_u16_escape()?;
                            let ch = if (0xD800..0xDC00).contains(&hi) {
                                // surrogate alto: exige o par baixo colado (\uXXXX)
                                if self.peek() != Some(b'\\') {
                                    return Err(format!("{}: unpaired high surrogate \\u{hi:04X}", Code::E0563.as_str()));
                                }
                                self.pos += 1;
                                if self.peek() != Some(b'u') {
                                    return Err(format!("{}: unpaired high surrogate \\u{hi:04X}", Code::E0563.as_str()));
                                }
                                self.pos += 1;
                                let lo = self.read_u16_escape()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(format!("{}: invalid low surrogate \\u{lo:04X} after \\u{hi:04X}", Code::E0563.as_str()));
                                }
                                let cp = 0x10000 + ((u32::from(hi) - 0xD800) << 10) + (u32::from(lo) - 0xDC00);
                                char::from_u32(cp)
                                    .ok_or_else(|| format!("{}: invalid surrogate pair \\u{hi:04X}\\u{lo:04X}", Code::E0563.as_str()))?
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(format!("{}: unpaired low surrogate \\u{hi:04X}", Code::E0563.as_str()));
                            } else {
                                char::from_u32(u32::from(hi))
                                    .ok_or_else(|| format!("{}: invalid \\u{hi:04X}", Code::E0563.as_str()))?
                            };
                            let mut utf8 = [0u8; 4];
                            buf.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
                        }
                        // Mostra o escape como CHAR (`\q`), não o byte decimal (113)
                        // — o erro tem de apontar a causa raiz.
                        other => {
                            return Err(format!("{}: invalid escape: \\{}", Code::E0563.as_str(), other as char))
                        }
                    }
                }
                _ => buf.push(c),
            }
        }
        Err(err(Code::E0563, "unterminated string"))
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == b'.' || c == b'e' || c == b'E' || c == b'+' || c == b'-' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
        // Gramática ESTRITA do RFC 8259 §6 (como Go/serde_json):
        // `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?` — recusa `007`, `1.`,
        // `.5`, `+1`, `-`. Antes `007` dava 7 (um id/código perdia os zeros).
        if !json_number_grammar(text) {
            return Err(format!("invalid number: {text}"));
        }
        // Sem ponto/expoente → inteiro exacto; senão float. Um inteiro fora do
        // alcance i64 é ERRO (não vira float com perda silenciosa de precisão).
        if !text.contains(['.', 'e', 'E']) {
            return text
                .parse::<i64>()
                .map(Json::Int)
                .map_err(|_| format!("integer out of i64 range (would lose precision): {text}"));
        }
        match text.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Json::Num(f)),
            // `1e999` → inf: JSON não tem infinito (seria serializado como null).
            Ok(_) => Err(format!("number out of range: {text}")),
            Err(_) => Err(format!("invalid number: {text}")),
        }
    }

    fn boolean(&mut self) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(Json::Bool(true))
        } else if self.bytes[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(Json::Bool(false))
        } else {
            Err(self.err("invalid boolean"))
        }
    }

    fn null(&mut self) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(b"null") {
            self.pos += 4;
            Ok(Json::Null)
        } else {
            Err(self.err("expected 'null'"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_escapes_rfc8259() {
        // BMP simples
        let v = parse(r#"{"k": "a\u00e9b"}"#).unwrap();
        assert_eq!(v.get("k"), Some(&Json::Str("a\u{e9}b".to_string())));
        // par surrogate (fora do BMP)
        let v = parse(r#"{"k": "\ud83d\ude00"}"#).unwrap();
        assert_eq!(v.get("k"), Some(&Json::Str("\u{1F600}".to_string())));
        // \b e \f
        let v = parse(r#"{"k": "a\b\fb"}"#).unwrap();
        assert_eq!(v.get("k"), Some(&Json::Str("a\u{8}\u{c}b".to_string())));
        // surrogate alto sem par → erro com causa raiz
        let e = parse(r#"{"k": "\ud83d"}"#).unwrap_err();
        assert!(e.contains("surrogate"), "{e}");
        // escape inválido mostra o CHAR, não o byte decimal
        let e = parse(r#"{"k": "\q"}"#).unwrap_err();
        assert!(e.contains("\\q"), "{e}");
    }

    #[test]
    fn repair_corrige_saida_de_llm() {
        // code fence + prosa à volta.
        assert_eq!(repair("Here is the JSON:\n```json\n{\"a\": 1}\n```\nDone.").unwrap(), "{\"a\":1}");
        // vírgula final em objeto e array.
        assert_eq!(repair("{\"a\": 1, \"b\": [2, 3,],}").unwrap(), "{\"a\":1,\"b\":[2,3]}");
        // prosa antes/depois sem fence.
        assert_eq!(repair("sure! [1, 2, 3] hope that helps").unwrap(), "[1,2,3]");
        // vírgula dentro de string NÃO é tocada.
        assert_eq!(repair("{\"x\": \"a, b,\"}").unwrap(), "{\"x\":\"a, b,\"}");
        // já válido passa intacto (normalizado).
        assert_eq!(repair("{\"k\":true}").unwrap(), "{\"k\":true}");
        // irreparável → Err (não inventa).
        assert!(repair("not json at all").is_err());
    }

    /// LCG determinista (sem deps, sem Date/rand) para os testes de propriedade.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 1
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn gen_json(r: &mut Lcg, depth: u32) -> Json {
        // Em profundidade, força folhas (evita árvores gigantes).
        let kind = if depth >= 4 { r.below(4) } else { r.below(6) };
        match kind {
            0 => Json::Null,
            1 => Json::Bool(r.below(2) == 0),
            2 => Json::Int(r.next() as i64), // qualquer i64 (incl. > 2^53)
            3 => Json::Num((r.next() as i64 as f64) / 7.0), // float finito não-redondo
            4 => Json::Array((0..r.below(4)).map(|_| gen_json(r, depth + 1)).collect()),
            _ => Json::Object(
                (0..r.below(4)).map(|i| (format!("k{i}"), gen_json(r, depth + 1))).collect(),
            ),
        }
    }

    #[test]
    fn property_round_trip_aleatorio() {
        // parse(to_string(x)) == x para 500 árvores aleatórias (int/float/null/bool/str/…).
        let mut r = Lcg(0x9E3779B97F4A7C15);
        for _ in 0..500 {
            let v = gen_json(&mut r, 0);
            let s = to_string(&v);
            assert_eq!(parse(&s).unwrap(), v, "round-trip falhou para {s}");
        }
    }

    #[test]
    fn fuzz_bytes_arbitrarios_nao_entram_em_panico() {
        // O parser nunca deve entrar em pânico — só Ok/Err — para QUALQUER input.
        let mut r = Lcg(0x1234_5678);
        for _ in 0..3000 {
            let len = r.below(64) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| r.below(256) as u8).collect();
            if let Ok(s) = std::str::from_utf8(&bytes) {
                let _ = parse(s); // não deve entrar em pânico
            }
        }
        // E truncar um JSON válido em todos os prefixos também não entra em pânico.
        let valid = r#"{"a":[1,2.5,{"b":true,"c":null}],"d":"hi"}"#;
        for i in 0..=valid.len() {
            let _ = parse(&valid[..i]);
        }
    }

    #[test]
    fn aninhamento_profundo_e_erro_nao_crash() {
        // Hardening H2: input hostil (300 níveis) → Err limpo, não stack overflow.
        let hostil = "[".repeat(300) + &"]".repeat(300);
        let err = parse(&hostil).unwrap_err();
        assert!(err.contains("too deep"), "veio: {err}");
        // aninhamento moderado (10) continua a parsear bem.
        let ok = "[".repeat(10) + "1" + &"]".repeat(10);
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn float_mantem_ponto_e_nao_finito_vira_null() {
        assert_eq!(to_string(&Json::Num(1.0)), "1.0"); // não colapsa para "1"
        assert_eq!(parse("1.0").unwrap(), Json::Num(1.0)); // mantém-se float
        assert_eq!(parse("1").unwrap(), Json::Int(1)); // inteiro continua Int
        assert_eq!(to_string(&Json::Num(f64::NAN)), "null"); // NaN/Inf -> null (JSON válido)
        assert_eq!(to_string(&Json::Num(f64::INFINITY)), "null");
    }

    #[test]
    fn parse_primitivos() {
        assert_eq!(parse("true").unwrap(), Json::Bool(true));
        assert_eq!(parse("null").unwrap(), Json::Null);
        assert_eq!(parse("42").unwrap(), Json::Int(42));
        assert_eq!(parse("-3.5").unwrap(), Json::Num(-3.5));
        assert_eq!(parse("\"olá\"").unwrap(), Json::Str("olá".into()));
    }

    #[test]
    fn parse_objecto_aninhado() {
        let v = parse(r#"{"nome":"ayize","versao":1,"tags":["llm",true,null]}"#).unwrap();
        assert_eq!(v.get("nome"), Some(&Json::Str("ayize".into())));
        assert_eq!(v.get("versao"), Some(&Json::Int(1)));
        if let Some(Json::Array(a)) = v.get("tags") {
            assert_eq!(a.len(), 3);
            assert_eq!(a[1], Json::Bool(true));
            assert_eq!(a[2], Json::Null);
        } else {
            panic!("tags não é array");
        }
    }

    #[test]
    fn ignora_espacos() {
        let v = parse("  {  \"a\" : 1 , \"b\" : 2 }  ").unwrap();
        assert_eq!(v.get("a"), Some(&Json::Int(1)));
        assert_eq!(v.get("b"), Some(&Json::Int(2)));
    }

    #[test]
    fn round_trip_preserva_ordem() {
        let src = r#"{"z":1,"a":2,"m":[1,2,3]}"#;
        let v = parse(src).unwrap();
        // serializar e voltar a parsear dá o mesmo valor; a ordem das chaves mantém-se
        assert_eq!(to_string(&v), src);
        assert_eq!(parse(&to_string(&v)).unwrap(), v);
    }

    #[test]
    fn escapes() {
        let v = parse(r#""linha1\nlinha2\t\"fim\"""#).unwrap();
        assert_eq!(v, Json::Str("linha1\nlinha2\t\"fim\"".into()));
        assert_eq!(to_string(&v), r#""linha1\nlinha2\t\"fim\"""#);
    }

    #[test]
    fn jq_indenta_de_forma_elegante() {
        let v = parse(r#"{"a":1,"b":[1,2]}"#).unwrap();
        let esperado = "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2\n  ]\n}";
        assert_eq!(jq(&v, 2), esperado);
    }

    #[test]
    fn jq_objecto_e_array_vazios() {
        assert_eq!(jq(&parse("{}").unwrap(), 2), "{}");
        assert_eq!(jq(&parse("[]").unwrap(), 4), "[]");
    }

    #[test]
    fn jq_color_tem_ansi_e_sem_cor_iguala_jq() {
        let v = parse(r#"{"nome":"ayize","tags":[true,null]}"#).unwrap();
        let colorido = jq_color(&v, 2);
        assert!(colorido.contains("\x1b[")); // tem códigos de cor
        // remover os códigos ANSI deve dar exactamente a versão sem cor
        let limpo = strip_ansi(&colorido);
        assert_eq!(limpo, jq(&v, 2));
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                // consome até ao 'm' do código ANSI
                for x in chars.by_ref() {
                    if x == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn erro_em_json_invalido() {
        assert!(parse("{").is_err());
        assert!(parse("[1,2").is_err());
        assert!(parse("tru").is_err());
        assert!(parse("1 2").is_err()); // lixo após o valor
    }

    #[test]
    fn fuzz_robustez_sem_panicos() {
        // Sweep com catch_unwind sobre `parse` E `repair` (a entrada que limpa saída de
        // LLM, com fatiamento de strings) → ZERO pânicos. Complementa o fuzz acima.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut panics: Vec<String> = Vec::new();

        let run = |s: String| {
            std::panic::catch_unwind(move || {
                let _ = parse(&s);
                let _ = repair(&s);
            })
        };

        let mut r = Lcg(0xDEADBEEF);
        // (1) strings aleatórias (ASCII imprimível + pontuação JSON), vários comprimentos.
        let alphabet: &[u8] = b"{}[]\":,0123456789.eE-+tfnul \t\n\\/abcxyz`";
        for _ in 0..3000 {
            let len = r.below(64) as usize;
            let s: String = (0..len).map(|_| alphabet[r.below(alphabet.len() as u64) as usize] as char).collect();
            if run(s).is_err() {
                panics.push("random-jsonish".into());
            }
        }
        // (2) bit-flips de uma amostra válida (mantendo UTF-8 ASCII).
        let valid = r#"{"a":[1,2.5,{"b":true,"c":null}],"d":"hi \"x\""}"#;
        for _ in 0..1500 {
            let mut bytes = valid.as_bytes().to_vec();
            for _ in 0..(1 + r.below(4)) {
                let idx = r.below(bytes.len() as u64) as usize;
                bytes[idx] = (bytes[idx] ^ (1 << (r.below(7) as u8))) & 0x7f; // fica ASCII
            }
            if let Ok(s) = std::str::from_utf8(&bytes) {
                if run(s.to_string()).is_err() {
                    panics.push("bit-flip".into());
                }
            }
        }
        // (3) markdown/prosa à volta (caminho do `repair`) com lixo.
        for _ in 0..500 {
            let len = r.below(40) as usize;
            let inner: String = (0..len).map(|_| alphabet[r.below(alphabet.len() as u64) as usize] as char).collect();
            let wrapped = format!("Sure!\n```json\n{inner}\n```\nDone.");
            if run(wrapped).is_err() {
                panics.push("repair-wrapped".into());
            }
        }

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "JSON parse/repair entrou em pânico para: {panics:?}");
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_chave_duplicada_ultima_ganha() {
        // antes: {"role":"admin","role":"user"} → role=admin e len 2.
        let v = parse(r#"{"role":"admin","x":1,"role":"user"}"#).unwrap();
        let Json::Object(p) = v else { panic!() };
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], ("role".to_string(), Json::Str("user".into())));
        assert_eq!(p[1].0, "x");
    }

    #[test]
    fn audit_numeros_estritos() {
        // antes: "007" → Ok(7), "1e999" → Ok(inf), "[1.]" → Ok.
        for bad in ["007", "-", "1.", "[1.]", ".5", "+1", "1e", "1e999", "-01", "0x10"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(parse("0").unwrap(), Json::Int(0));
        assert_eq!(parse("-0.5e-3").unwrap(), Json::Num(-0.0005));
        assert_eq!(parse("[10, 1E2]").unwrap(), Json::Array(vec![Json::Int(10), Json::Num(100.0)]));
    }

    #[test]
    fn audit_escapa_caracteres_de_controlo() {
        // antes: \u0001 e \u001b saíam em bruto (JSON inválido).
        let s = to_string(&Json::Str("\u{1}\u{1b}\u{8}\u{c}\u{7f}\u{2028}\u{2029}é".into()));
        assert_eq!(s, r#""\u0001\u001b\b\f"#.to_string() + "\u{7f}" + r#"\u2028\u2029é""#);
        assert!(s.chars().all(|c| c as u32 >= 0x20));
        // ida e volta
        assert_eq!(parse(&s).unwrap(), Json::Str("\u{1}\u{1b}\u{8}\u{c}\u{7f}\u{2028}\u{2029}é".into()));
    }
}
