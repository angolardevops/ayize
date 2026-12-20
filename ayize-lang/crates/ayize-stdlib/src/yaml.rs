//! YAML nativo — parser + serializador (sem dependências), Parte 15 (interop de config).
//!
//! Cobre o YAML do dia-a-dia: mapas (`chave: valor`) e sequências (`- item`) aninhados por
//! indentação, escalares (string/inteiro/float/bool/null), itens de sequência com mapa
//! inline (`- chave: valor`) e o estilo *flow* (`[a, b]`, `{k: v}`). Comentários com `#`.
//! Não cobre âncoras/aliases, escalares de bloco (`|`/`>`) nem múltiplos documentos.
//! Reutiliza o `Json` como árvore de valores.

use crate::codes::Code;
use crate::json::Json;
use std::fmt::Write as _;

/// Erro com o nº de linha do source (1-based) — para localizar o problema no config.
fn e_at(line: usize, msg: impl std::fmt::Display) -> String {
    format!("{}: {msg} at line {line}", Code::E0563.as_str())
}

/// Profundidade máxima do estilo *flow* (`[…]`/`{…}`) — barreira anti-DoS para input
/// não confiável (o aninhamento por blocos já é limitado pelo nº de linhas).
const MAX_DEPTH: usize = 256;

#[derive(Clone)]
struct Line {
    indent: usize,
    text: String,
    line: usize, // nº de linha no source (1-based), para erros
}

/// Lê as linhas significativas: calcula a indentação, retira comentários e ignora linhas
/// vazias e marcadores de documento (`---`/`...`).
fn lex(src: &str) -> Result<Vec<Line>, String> {
    let mut out = Vec::new();
    for (idx, raw) in src.lines().enumerate() {
        if raw.contains('\t') && raw.trim_start_matches(' ').starts_with('\t') {
            return Err(e_at(idx + 1, "tabs are not allowed for indentation"));
        }
        let indent = raw.len() - raw.trim_start().len();
        let stripped = strip_comment(&raw[indent..]);
        let text = stripped.trim_end().to_string();
        if text.is_empty() {
            continue;
        }
        // Marcador de documento: um SEGUNDO documento não é suportado — erra em vez
        // de fundir silenciosamente (`---` inicial é ignorado).
        if text == "---" || text == "..." {
            if !out.is_empty() {
                return Err(e_at(idx + 1, "multiple YAML documents are not supported"));
            }
            continue;
        }
        // Construtos não suportados que ANTES corrompiam em silêncio — agora erram.
        // O valor à direita de `chave:` (ou o item de sequência) é o que testamos.
        let after = text.strip_prefix("- ").unwrap_or(&text);
        let val = after.split_once(':').map(|(_, v)| v).unwrap_or(after).trim();
        if text.starts_with("<<:") || after.starts_with("<<:") {
            return Err(e_at(idx + 1, "merge keys (<<) are not supported"));
        }
        if val == "|" || val == ">" || val.starts_with("|") || val.starts_with(">") {
            return Err(e_at(idx + 1, "block scalars (`|` and `>`) are not supported"));
        }
        if val.starts_with('&') || val.starts_with('*') {
            return Err(e_at(idx + 1, "anchors/aliases (`&` and `*`) are not supported"));
        }
        out.push(Line { indent, text, line: idx + 1 });
    }
    Ok(out)
}

/// Retira um comentário `#` (precedido de espaço ou no início), respeitando aspas.
fn strip_comment(s: &str) -> String {
    let b = s.as_bytes();
    let (mut i, mut quote) = (0usize, 0u8);
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'#' && (i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\t') {
            return s[..i].to_string();
        }
        i += 1;
    }
    s.to_string()
}

/// Faz o parse de YAML para um valor `Json`.
pub fn parse(src: &str) -> Result<Json, String> {
    let mut lines = lex(src)?;
    if lines.is_empty() {
        return Ok(Json::Null);
    }
    let mut i = 0;
    let base = lines[0].indent;
    let node = parse_node(&mut lines, &mut i, base, 0)?;
    // Nenhuma linha significativa pode ficar por consumir. Se `parse_node` parou antes
    // do fim, é porque uma linha não alinha com nenhum bloco aberto (indentação
    // inconsistente) — o input NÃO é representável. Erra em vez de o descartar em
    // silêncio (o YAML era o único dos três parsers que engolia lixo; agora os três
    // — json/toml/yaml — recusam input malformado de forma consistente).
    if i < lines.len() {
        return Err(e_at(lines[i].line,
            "inconsistent indentation (line does not align with any open block)"));
    }
    Ok(node)
}

fn parse_node(lines: &mut Vec<Line>, i: &mut usize, indent: usize, depth: usize) -> Result<Json, String> {
    if depth > MAX_DEPTH {
        return Err(e_at(lines.get(*i).map(|l| l.line).unwrap_or(0), "nesting too deep"));
    }
    if *i >= lines.len() {
        return Ok(Json::Null);
    }
    if is_seq_item(&lines[*i].text) {
        parse_seq(lines, i, indent, depth)
    } else {
        parse_map(lines, i, indent, depth)
    }
}

fn is_seq_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

/// Encontra o índice do `:` que separa chave/valor (espaço a seguir, fora de aspas/flow).
fn map_colon(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let (mut depth, mut quote) = (0i32, 0u8);
    for (i, &c) in b.iter().enumerate() {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b':' if depth == 0 && (i + 1 == b.len() || b[i + 1] == b' ') => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_map(lines: &mut Vec<Line>, i: &mut usize, indent: usize, depth: usize) -> Result<Json, String> {
    let mut pairs: Vec<(String, Json)> = Vec::new();
    while *i < lines.len() && lines[*i].indent == indent && !is_seq_item(&lines[*i].text) {
        let text = lines[*i].text.clone();
        let ln = lines[*i].line;
        let colon =
            map_colon(&text).ok_or_else(|| e_at(ln, format!("expected `key: value`, got `{text}`")))?;
        let key = parse_key(text[..colon].trim());
        let rest = text[colon + 1..].trim().to_string();
        *i += 1;
        let val = if rest.is_empty() {
            // bloco aninhado (indentação maior) ou nulo
            if *i < lines.len() && lines[*i].indent > indent {
                parse_node(lines, i, lines[*i].indent, depth + 1)?
            } else {
                Json::Null
            }
        } else {
            parse_scalar(&rest, ln)?
        };
        // Chave duplicada é ERRO (YAML 1.2 §3.2.1.1 exige unicidade; go-yaml v3 e
        // serde_yaml recusam): aceitá-la deixaria leitores diferentes ver valores diferentes.
        if pairs.iter().any(|(k, _)| *k == key) {
            return Err(e_at(ln, format!("duplicate key `{key}`")));
        }
        pairs.push((key, val));
    }
    Ok(Json::Object(pairs))
}

fn parse_seq(lines: &mut Vec<Line>, i: &mut usize, indent: usize, depth: usize) -> Result<Json, String> {
    let mut items = Vec::new();
    while *i < lines.len() && lines[*i].indent == indent && is_seq_item(&lines[*i].text) {
        let text = lines[*i].text.clone();
        let ln = lines[*i].line;
        // conteúdo a seguir ao `-` (e espaços)
        let after = text[1..].trim_start();
        let content_col = indent + (text.len() - after.len());
        if after.is_empty() {
            // item é um bloco aninhado (linhas mais indentadas) ou nulo
            *i += 1;
            let item = if *i < lines.len() && lines[*i].indent > indent {
                parse_node(lines, i, lines[*i].indent, depth + 1)?
            } else {
                Json::Null
            };
            items.push(item);
        } else if map_colon(after).is_some() {
            // `- chave: valor` (mapa inline): reescreve a linha como início de mapa na
            // coluna do conteúdo e deixa o parse_map consumir as chaves seguintes.
            lines[*i] = Line { indent: content_col, text: after.to_string(), line: ln };
            items.push(parse_map(lines, i, content_col, depth + 1)?);
        } else {
            *i += 1;
            items.push(parse_scalar(after, ln)?);
        }
    }
    Ok(Json::Array(items))
}

fn parse_key(s: &str) -> String {
    let s = s.trim();
    let quoted = (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''));
    if quoted && s.len() >= 2 {
        return s[1..s.len() - 1].to_string();
    }
    s.to_string()
}

fn parse_scalar(s: &str, line: usize) -> Result<Json, String> {
    let s = s.trim();
    match s.as_bytes().first() {
        Some(b'[') | Some(b'{') => {
            let mut f = Flow { b: s.as_bytes(), pos: 0, line };
            f.skip_ws();
            let v = f.value(0)?;
            Ok(v)
        }
        Some(b'"') | Some(b'\'') => {
            let (v, used) = quoted_scalar(s).map_err(|e| e_at(line, e))?;
            // texto depois das aspas de fecho (`'a' b`) é erro, não parte do valor.
            if !s[used..].trim().is_empty() {
                return Err(e_at(line, format!("unexpected text after quoted scalar: `{}`", s[used..].trim())));
            }
            Ok(Json::Str(v))
        }
        _ => plain_scalar(s).map_err(|e| e_at(line, e)),
    }
}

/// Classifica um escalar simples (sem aspas) pelo *core schema* do YAML 1.2:
/// null/bool/int (decimal, `0x`, `0o`)/float (incl. `.inf`/`.nan`) ou string. Um inteiro
/// que não cabe em i64 é `Err` (go-yaml e serde_yaml convertem-no para float com perda
/// de precisão; aqui nunca se perde informação em silêncio — cita-o para ter string).
fn plain_scalar(s: &str) -> Result<Json, String> {
    Ok(match s {
        "" | "~" | "null" | "Null" | "NULL" => Json::Null,
        "true" | "True" | "TRUE" => Json::Bool(true),
        "false" | "False" | "FALSE" => Json::Bool(false),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => Json::Num(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => Json::Num(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => Json::Num(f64::NAN),
        _ => {
            let digits = |t: &str, radix: u32| !t.is_empty() && t.chars().all(|c| c.is_digit(radix));
            let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
            if let Some(h) = s.strip_prefix("0x") {
                if digits(h, 16) {
                    return i64::from_str_radix(h, 16).map(Json::Int).map_err(|_| format!("integer `{s}` is out of the 64-bit range"));
                }
                Json::Str(s.to_string())
            } else if let Some(o) = s.strip_prefix("0o") {
                if digits(o, 8) {
                    return i64::from_str_radix(o, 8).map(Json::Int).map_err(|_| format!("integer `{s}` is out of the 64-bit range"));
                }
                Json::Str(s.to_string())
            } else if digits(unsigned, 10) {
                s.parse::<i64>().map(Json::Int).map_err(|_| {
                    format!("integer `{s}` is out of the 64-bit range (quote it to keep it as a string)")
                })?
            } else if core_float(s) {
                match s.parse::<f64>() {
                    Ok(f) if f.is_finite() => Json::Num(f),
                    _ => return Err(format!("float `{s}` is out of range")),
                }
            } else {
                Json::Str(s.to_string())
            }
        }
    })
}

/// `[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?` (float do core schema).
/// Recusa `inf`/`nan`/`infinity` sem ponto, que o `f64::from_str` do Rust aceitaria.
fn core_float(s: &str) -> bool {
    let d = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (mant, exp) = match d.find(['e', 'E']) {
        Some(i) => (&d[..i], Some(&d[i + 1..])),
        None => (d, None),
    };
    let (ip, fp) = match mant.find('.') {
        Some(i) => (&mant[..i], Some(&mant[i + 1..])),
        None => (mant, None),
    };
    let dig = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    dig(ip)
        && fp.is_none_or(dig)
        && (!ip.is_empty() || fp.is_some_and(|f| !f.is_empty()))
        && exp.is_none_or(|e| {
            let e = e.strip_prefix(['+', '-']).unwrap_or(e);
            !e.is_empty() && dig(e)
        })
}

/// Lê um escalar entre aspas no início de `s`; devolve `(valor, bytes consumidos)`.
/// `Err` se as aspas não fecharem (antes `k: "unterminated` dava a string literal com a
/// aspa) ou se um escape for inválido.
fn quoted_scalar(s: &str) -> Result<(String, usize), String> {
    let q = s.as_bytes()[0] as char;
    let mut out = String::new();
    let mut it = s.char_indices().skip(1).peekable();
    while let Some((i, c)) = it.next() {
        if q == '\'' {
            if c == '\'' {
                if matches!(it.peek(), Some((_, '\''))) {
                    it.next();
                    out.push('\'');
                    continue;
                }
                return Ok((out, i + 1));
            }
            out.push(c);
            continue;
        }
        match c {
            '"' => return Ok((out, i + 1)),
            '\\' => {
                let (_, e) = it.next().ok_or("unterminated escape in double-quoted scalar")?;
                let mut hex = |n: usize| -> Result<char, String> {
                    let h: String = (0..n).filter_map(|_| it.next().map(|(_, c)| c)).collect();
                    u32::from_str_radix(&h, 16)
                        .ok()
                        .filter(|_| h.len() == n)
                        .and_then(char::from_u32)
                        .ok_or_else(|| format!("invalid escape `\\{e}{h}` in double-quoted scalar"))
                };
                let ch = match e {
                    'n' => '\n',
                    't' | '\t' => '\t',
                    'r' => '\r',
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    ' ' => ' ',
                    '0' => '\0',
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'e' => '\u{1b}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    'N' => '\u{85}',
                    '_' => '\u{a0}',
                    'L' => '\u{2028}',
                    'P' => '\u{2029}',
                    'x' => hex(2)?,
                    'u' => hex(4)?,
                    'U' => hex(8)?,
                    other => return Err(format!("invalid escape `\\{other}` in double-quoted scalar")),
                };
                out.push(ch);
            }
            _ => out.push(c),
        }
    }
    Err(format!("unterminated {} scalar", if q == '"' { "double-quoted" } else { "single-quoted" }))
}

/// Parser do estilo *flow* (`[a, b]`, `{k: v}`) — recursivo, numa única linha.
struct Flow<'a> {
    b: &'a [u8],
    pos: usize,
    line: usize,
}

impl Flow<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.b.get(self.pos), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }
    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err(e_at(self.line, "nesting too deep"));
        }
        self.skip_ws();
        match self.b.get(self.pos) {
            Some(b'[') => self.seq(depth),
            Some(b'{') => self.map(depth),
            Some(b'"') | Some(b'\'') => {
                let rest = std::str::from_utf8(&self.b[self.pos..]).unwrap_or("");
                let (v, used) = quoted_scalar(rest).map_err(|e| e_at(self.line, e))?;
                self.pos += used;
                Ok(Json::Str(v))
            }
            _ => {
                let start = self.pos;
                while let Some(&c) = self.b.get(self.pos) {
                    if c == b',' || c == b']' || c == b'}' || c == b':' {
                        break;
                    }
                    self.pos += 1;
                }
                let raw = std::str::from_utf8(&self.b[start..self.pos]).unwrap_or("").trim();
                plain_scalar(raw).map_err(|e| e_at(self.line, e))
            }
        }
    }
    fn seq(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1; // [
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.pos) == Some(&b']') {
                self.pos += 1;
                return Ok(Json::Array(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(e_at(self.line, "expected `,` or `]` in flow sequence")),
            }
        }
    }
    fn map(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1; // {
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.pos) == Some(&b'}') {
                self.pos += 1;
                return Ok(Json::Object(pairs));
            }
            let k = match self.value(depth + 1)? {
                Json::Str(s) => s,
                other => crate::json::to_string(&other),
            };
            self.skip_ws();
            if self.b.get(self.pos) != Some(&b':') {
                return Err(e_at(self.line, "expected `:` in flow map"));
            }
            self.pos += 1;
            let v = self.value(depth + 1)?;
            if pairs.iter().any(|(pk, _): &(String, Json)| *pk == k) {
                return Err(e_at(self.line, format!("duplicate key `{k}` in flow map")));
            }
            pairs.push((k, v));
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(pairs));
                }
                _ => return Err(e_at(self.line, "expected `,` or `}` in flow map")),
            }
        }
    }
}

/// Serializa um valor `Json` para YAML (estilo bloco).
pub fn to_string(v: &Json) -> Result<String, String> {
    let mut out = String::new();
    write_node(&mut out, v, 0, true)?;
    if out.is_empty() {
        out.push_str("null\n");
    }
    Ok(out)
}

fn indent_str(n: usize) -> String {
    " ".repeat(n)
}

fn write_node(out: &mut String, v: &Json, indent: usize, top: bool) -> Result<(), String> {
    match v {
        Json::Object(pairs) => {
            if pairs.is_empty() {
                writeln!(out, "{}{{}}", indent_str(indent)).ok();
                return Ok(());
            }
            for (k, val) in pairs {
                match val {
                    Json::Object(p) if !p.is_empty() => {
                        writeln!(out, "{}{}:", indent_str(indent), key_repr(k)).ok();
                        write_node(out, val, indent + 2, false)?;
                    }
                    Json::Array(items) if !items.is_empty() => {
                        writeln!(out, "{}{}:", indent_str(indent), key_repr(k)).ok();
                        write_seq(out, items, indent + 2)?;
                    }
                    _ => {
                        writeln!(out, "{}{}: {}", indent_str(indent), key_repr(k), scalar(val)).ok();
                    }
                }
            }
            Ok(())
        }
        Json::Array(items) => {
            if top && items.is_empty() {
                writeln!(out, "[]").ok();
            }
            write_seq(out, items, indent)
        }
        scalar_v => {
            writeln!(out, "{}{}", indent_str(indent), scalar(scalar_v)).ok();
            Ok(())
        }
    }
}

fn write_seq(out: &mut String, items: &[Json], indent: usize) -> Result<(), String> {
    for it in items {
        match it {
            Json::Object(p) if !p.is_empty() => {
                // `- ` seguido do mapa, com as chaves alinhadas.
                let mut sub = String::new();
                write_node(&mut sub, it, indent + 2, false)?;
                let trimmed = sub.trim_start_matches(' ');
                write!(out, "{}- {}", indent_str(indent), trimmed).ok();
            }
            Json::Array(inner) if !inner.is_empty() => {
                writeln!(out, "{}-", indent_str(indent)).ok();
                write_seq(out, inner, indent + 2)?;
            }
            _ => {
                writeln!(out, "{}- {}", indent_str(indent), scalar(it)).ok();
            }
        }
    }
    Ok(())
}

fn key_repr(k: &str) -> String {
    if !k.is_empty()
        && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && !k.chars().next().unwrap().is_ascii_digit()
    {
        k.to_string()
    } else {
        format!("\"{}\"", k.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn scalar(v: &Json) -> String {
    match v {
        Json::Null => "null".to_string(),
        Json::Bool(b) => b.to_string(),
        Json::Int(n) => n.to_string(),
        Json::Num(n) => {
            if n.is_nan() {
                ".nan".to_string() // sentinelas válidas do YAML 1.1
            } else if n.is_infinite() {
                if *n < 0.0 { "-.inf".to_string() } else { ".inf".to_string() }
            } else {
                // mantém o ponto para um float redondo não voltar a ler como int
                let s = n.to_string();
                if s.contains(['.', 'e', 'E', 'n', 'i']) { s } else { format!("{s}.0") }
            }
        }
        Json::Str(s) => {
            // cita quando ambíguo (vazio, parece número/bool, ou tem caracteres especiais)
            let needs = s.is_empty()
                || s != s.trim()
                || !matches!(plain_scalar(s), Ok(Json::Str(_)))
                || s.contains([':', '#', '\n', '"', '\'', '[', ']', '{', '}', ','])
                || s.chars().any(|c| c.is_control());
            if needs {
                let mut q = String::from("\"");
                for c in s.chars() {
                    match c {
                        '\\' => q.push_str("\\\\"),
                        '"' => q.push_str("\\\""),
                        '\n' => q.push_str("\\n"),
                        '\t' => q.push_str("\\t"),
                        '\r' => q.push_str("\\r"),
                        c if c.is_control() => q.push_str(&format!("\\u{:04x}", c as u32)),
                        c => q.push(c),
                    }
                }
                q.push('"');
                q
            } else {
                s.clone()
            }
        }
        Json::Array(_) | Json::Object(_) => crate::json::to_string(v), // fallback compacto
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mapa_e_sequencia() {
        let src = "
title: Ayize
port: 8080
debug: true
empty: ~
tags:
  - a
  - b
server:
  host: localhost
  ports: [80, 443]
";
        let j = parse(src).unwrap();
        assert_eq!(j.get("title"), Some(&Json::Str("Ayize".into())));
        assert_eq!(j.get("port"), Some(&Json::Int(8080)));
        assert_eq!(j.get("debug"), Some(&Json::Bool(true)));
        assert_eq!(j.get("empty"), Some(&Json::Null));
        assert_eq!(j.get("tags"), Some(&Json::Array(vec![Json::Str("a".into()), Json::Str("b".into())])));
        let server = j.get("server").unwrap();
        assert_eq!(server.get("host"), Some(&Json::Str("localhost".into())));
        assert_eq!(server.get("ports"), Some(&Json::Array(vec![Json::Int(80), Json::Int(443)])));
    }

    #[test]
    fn sequencia_de_mapas_inline() {
        let src = "items:\n  - name: a\n    qty: 1\n  - name: b\n    qty: 2\n";
        let j = parse(src).unwrap();
        match j.get("items") {
            Some(Json::Array(items)) => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].get("name"), Some(&Json::Str("a".into())));
                assert_eq!(items[1].get("qty"), Some(&Json::Int(2)));
            }
            other => panic!("esperava lista de mapas, veio {other:?}"),
        }
    }

    #[test]
    fn round_trip() {
        let src = "name: x\nn: 3\nnested:\n  flag: true\n  list:\n    - 1\n    - 2\n";
        let j = parse(src).unwrap();
        let s = to_string(&j).unwrap();
        let j2 = parse(&s).unwrap();
        assert_eq!(j, j2);
    }

    #[test]
    fn fuzz_nao_entra_em_panico() {
        // Nunca deve entrar em pânico (só Ok/Err) — bytes aleatórios + truncagens.
        let mut seed: u64 = 0xBADF00D;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 1
        };
        for _ in 0..3000 {
            let len = (next() % 80) as usize;
            let alpha = b"abc:-[]{} ,#\"'\n\t0123";
            let bytes: Vec<u8> = (0..len).map(|_| alpha[(next() as usize) % alpha.len()]).collect();
            let s = String::from_utf8(bytes).unwrap();
            let _ = parse(&s);
        }
        let valid = "title: x\nport: 8080\nserver:\n  host: h\n  ports: [80, 443]\nitems:\n  - n: 1\n";
        for i in 0..=valid.len() {
            if valid.is_char_boundary(i) {
                let _ = parse(&valid[..i]);
            }
        }
    }

    #[test]
    fn flow_aninhamento_profundo_e_recusado() {
        let deep = format!("x: {}{}", "[".repeat(400), "]".repeat(400));
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn bloco_aninhamento_profundo_e_recusado() {
        // 400 mapas aninhados por indentação → erro limpo, não stack overflow.
        let mut s = String::new();
        for i in 0..400 {
            s.push_str(&" ".repeat(i));
            s.push_str("k:\n");
        }
        s.push_str(&" ".repeat(400));
        s.push_str("v: 1\n");
        assert!(parse(&s).is_err());
    }

    #[test]
    fn utf8_preservado() {
        let j = parse("nome: \"café — ação\"\n").unwrap();
        assert_eq!(j.get("nome"), Some(&Json::Str("café — ação".into())));
    }

    #[test]
    fn nan_inf_emitem_sentinelas_validas() {
        let j = Json::Object(vec![
            ("a".into(), Json::Num(f64::INFINITY)),
            ("c".into(), Json::Num(f64::NAN)),
        ]);
        let s = to_string(&j).unwrap();
        assert!(s.contains("a: .inf") && s.contains("c: .nan"), "saiu: {s}");
    }

    #[test]
    fn inteiro_nao_vira_float() {
        let j = parse("port: 8080\n").unwrap();
        let s = to_string(&j).unwrap();
        assert!(s.contains("port: 8080") && !s.contains("8080.0"), "saiu: {s}");
    }

    #[test]
    fn indentacao_inconsistente_erra_nao_engole() {
        // Antes o YAML devolvia `Ok({a: 1})` e descartava `b: 2`/`bad_indent` em
        // silêncio — o único dos três parsers (json/toml/yaml) que engolia lixo. Agora
        // uma linha que não alinha com nenhum bloco aberto é um erro (invariante #1).
        let r = parse("a: 1\n  b: 2\n bad_indent\n");
        assert!(r.is_err(), "input malformado devia errar, veio: {r:?}");
        let e = r.unwrap_err();
        assert!(e.contains("indentation") || e.contains("indentação"), "veio: {e}");
        // YAML bem-formado continua a fazer parse na íntegra.
        let ok = parse("a: 1\nb:\n  c: 2\n").unwrap();
        assert_eq!(ok.get("a"), Some(&Json::Int(1)));
        assert!(ok.get("b").is_some());
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_chave_duplicada_e_erro() {
        // antes: `a: 1\na: 2` → {a:1, a:2}.
        let e = parse("a: 1\na: 2\n").unwrap_err();
        assert!(e.contains("duplicate key"), "{e}");
        assert!(parse("m:\n  k: 1\n  k: 2\n").unwrap_err().contains("duplicate key"));
        assert!(parse("m: {k: 1, k: 2}\n").unwrap_err().contains("duplicate key"));
        assert!(parse("a: 1\nb: 2\n").is_ok());
    }

    #[test]
    fn audit_aspas_por_fechar_e_inteiros_grandes() {
        // antes: `k: "unterminated` → a string `"unterminated`; 2^63 → float 9.2e18.
        assert!(parse("k: \"unterminated\n").unwrap_err().contains("unterminated"));
        assert!(parse("k: 'x\n").is_err());
        assert!(parse("k: 'a' b\n").unwrap_err().contains("after quoted"));
        assert!(parse("k: [\"a, b]\n").is_err());
        assert!(parse("k: \"\\q\"\n").unwrap_err().contains("invalid escape"));
        assert!(parse("k: 9223372036854775808\n").unwrap_err().contains("64-bit"));
        assert!(parse("k: [1, 99999999999999999999]\n").is_err());
        let ok = |src: &str| parse(src).unwrap();
        let obj = |k: &str, v: Json| Json::Object(vec![(k.to_string(), v)]);
        assert_eq!(ok("k: \"9223372036854775808\"\n"), obj("k", Json::Str("9223372036854775808".into())));
        assert_eq!(ok("k: 'it''s'\n"), obj("k", Json::Str("it's".into())));
        assert_eq!(ok("k: \"caf\\u00e9\\t\" # c\n"), obj("k", Json::Str("café\t".into())));
        assert_eq!(ok("k: 0x1F\n"), obj("k", Json::Int(31)));
        assert_eq!(ok("k: 0o17\n"), obj("k", Json::Int(15)));
        assert_eq!(ok("k: nan\n"), obj("k", Json::Str("nan".into())));
        assert_eq!(ok("k: -.inf\n"), obj("k", Json::Num(f64::NEG_INFINITY)));
        // ida e volta de controlo, NaN e strings que parecem números
        let v = obj("k", Json::Array(vec![Json::Str("a\u{1}b".into()), Json::Str("12345678901234567890".into())]));
        let back = parse(&to_string(&v).unwrap()).unwrap();
        assert_eq!(back, v);
        let n = parse(&to_string(&obj("k", Json::Num(f64::NAN))).unwrap()).unwrap();
        assert!(matches!(&n, Json::Object(p) if matches!(p[0].1, Json::Num(f) if f.is_nan())));
    }
}
