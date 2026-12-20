//! TOML nativo — parser + serializador (sem dependências), Parte 15 (interop de config).
//!
//! Cobre o TOML do dia-a-dia: pares `chave = valor`, tabelas `[a.b]`, arrays de tabelas
//! `[[a.b]]`, strings (`"..."`/`'...'`), inteiros (com `_`), floats, booleanos, arrays
//! (multilinha, vírgula final) e tabelas inline `{ k = v }`. Comentários com `#`. Datas
//! são guardadas como string. Reutiliza o `Json` como árvore de valores.

use crate::codes::Code;
use crate::json::Json;
use std::fmt::Write as _;

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", Code::E0563.as_str())
}

/// Profundidade máxima de aninhamento (arrays/tabelas inline) — barreira anti-DoS para
/// input não confiável, à imagem do `MAX_JSON_DEPTH` do `json.rs`.
const MAX_DEPTH: usize = 256;

/// Faz o parse de TOML para um `Json::Object` (ordem de inserção preservada).
pub fn parse(src: &str) -> Result<Json, String> {
    let mut p = P { b: src.as_bytes(), pos: 0 };
    let mut root: Vec<(String, Json)> = Vec::new();
    let mut path: Vec<String> = Vec::new(); // tabela atual
    let mut aot = false; // a tabela atual é o último elemento de um array de tabelas?
    // Cabeçalhos `[a.b]` já definidos EXPLICITAMENTE: redefinir uma tabela é erro (TOML
    // 1.0 §Table) — antes as chaves eram fundidas em silêncio.
    let mut defined: Vec<Vec<String>> = Vec::new();

    loop {
        p.skip_ws_nl();
        if p.eof() {
            break;
        }
        // Localização do INÍCIO do statement (a chave/header) — para os erros apontarem
        // a coluna certa, não o fim da linha.
        let at = p.loc();
        if p.peek() == Some(b'[') {
            p.pos += 1;
            let is_aot = p.peek() == Some(b'[');
            if is_aot {
                p.pos += 1;
            }
            let keys = p.key_path()?;
            p.expect(b']')?;
            if is_aot {
                p.expect(b']')?;
            }
            p.skip_to_eol()?;
            if keys.is_empty() {
                return Err(p.err("empty table header"));
            }
            if is_aot {
                // garante o array no pai e empurra uma nova tabela vazia.
                let (parent, last) = keys.split_at(keys.len() - 1);
                let obj = table_mut(&mut root, parent, false, &at)?;
                let arr = get_or_insert(obj, &last[0], Json::Array(Vec::new()));
                match arr {
                    Json::Array(items) => items.push(Json::Object(Vec::new())),
                    _ => return Err(p.err(format!("`{}` is not an array of tables", last[0]))),
                }
            } else {
                // dentro de um array de tabelas, `[aot.sub]` pertence ao ÚLTIMO elemento:
                // a unicidade é por elemento, por isso a chave inclui o nº de elementos.
                let ident = header_identity(&root, &keys);
                if defined.contains(&ident) {
                    return Err(format!("{}: table `[{}]` defined more than once at line {at}", Code::E0563.as_str(), keys.join(".")));
                }
                defined.push(ident);
                // cria a tabela (e os pais) se não existir.
                table_mut(&mut root, &keys, false, &at)?;
            }
            path = keys;
            aot = is_aot;
        } else {
            // chave = valor
            let key = p.key()?;
            p.skip_inline_ws();
            p.expect(b'=')?;
            p.skip_inline_ws();
            let val = p.value(0)?;
            p.skip_to_eol()?;
            let tbl = table_mut(&mut root, &path, aot, &at)?;
            insert(tbl, key, val, &at)?;
        }
    }
    Ok(Json::Object(root))
}

/// Identidade de um cabeçalho `[a.b.c]` para detetar redefinições: o caminho, com cada
/// componente que atravessa um array de tabelas anotado com o índice do último elemento.
fn header_identity(root: &[(String, Json)], keys: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(keys.len());
    let mut cur: Option<&[(String, Json)]> = Some(root);
    for k in keys {
        let next = cur.and_then(|t| t.iter().find(|(n, _)| n == k).map(|(_, v)| v));
        match next {
            Some(Json::Array(items)) => {
                out.push(format!("{k}#{}", items.len()));
                cur = match items.last() {
                    Some(Json::Object(p)) => Some(p),
                    _ => None,
                };
            }
            Some(Json::Object(p)) => {
                out.push(k.clone());
                cur = Some(p);
            }
            _ => {
                out.push(k.clone());
                cur = None;
            }
        }
    }
    out
}

fn insert(tbl: &mut Vec<(String, Json)>, key: String, val: Json, at: &str) -> Result<(), String> {
    if tbl.iter().any(|(k, _)| *k == key) {
        return Err(format!("{}: duplicate key `{key}` at line {at}", Code::E0563.as_str()));
    }
    tbl.push((key, val));
    Ok(())
}

fn get_or_insert<'a>(tbl: &'a mut Vec<(String, Json)>, key: &str, default: Json) -> &'a mut Json {
    if let Some(i) = tbl.iter().position(|(k, _)| k == key) {
        &mut tbl[i].1
    } else {
        tbl.push((key.to_string(), default));
        &mut tbl.last_mut().unwrap().1
    }
}

/// Navega/cria a tabela em `path`, devolvendo as suas chaves. Se `aot`, a última
/// componente resolve para o último elemento do array de tabelas.
fn table_mut<'a>(
    root: &'a mut Vec<(String, Json)>,
    path: &[String],
    aot: bool,
    at: &str,
) -> Result<&'a mut Vec<(String, Json)>, String> {
    let conflict = |key: &str, what: &str| format!("{}: `{key}` is not {what} at line {at}", Code::E0563.as_str());
    let mut cur = root;
    for (i, key) in path.iter().enumerate() {
        let last = i + 1 == path.len();
        if last && aot {
            let entry = get_or_insert(cur, key, Json::Array(vec![Json::Object(Vec::new())]));
            match entry {
                Json::Array(items) => match items.last_mut() {
                    Some(Json::Object(p)) => return Ok(p),
                    _ => return Err(conflict(key, "an array of tables")),
                },
                _ => return Err(conflict(key, "an array of tables")),
            }
        }
        let entry = get_or_insert(cur, key, Json::Object(Vec::new()));
        cur = match entry {
            Json::Object(p) => p,
            // descer para a última tabela de um array de tabelas
            Json::Array(items) => match items.last_mut() {
                Some(Json::Object(p)) => p,
                _ => return Err(conflict(key, "a table")),
            },
            _ => return Err(conflict(key, "a table")),
        };
    }
    Ok(cur)
}

struct P<'a> {
    b: &'a [u8],
    pos: usize,
}

impl P<'_> {
    fn eof(&self) -> bool {
        self.pos >= self.b.len()
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    /// `linha:coluna` do offset atual (1-based).
    fn loc(&self) -> String {
        let upto = &self.b[..self.pos.min(self.b.len())];
        let line = upto.iter().filter(|&&c| c == b'\n').count() + 1;
        let col = upto.len() - upto.iter().rposition(|&c| c == b'\n').map(|i| i + 1).unwrap_or(0) + 1;
        format!("{line}:{col}")
    }

    /// Erro com a posição (`linha:coluna`) — para o utilizador saber ONDE falhou.
    fn err(&self, msg: impl std::fmt::Display) -> String {
        format!("{}: {msg} at line {}", Code::E0563.as_str(), self.loc())
    }

    /// Salta espaços/tabs (não newlines).
    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    /// Salta espaços, newlines e comentários (`# ...`) — fronteira entre statements.
    fn skip_ws_nl(&mut self) {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.pos += 1,
                Some(b'#') => {
                    while !matches!(self.peek(), None | Some(b'\n')) {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    /// Depois de um valor/header: só pode vir espaço, um comentário e o fim da linha.
    fn skip_to_eol(&mut self) -> Result<(), String> {
        self.skip_inline_ws();
        if self.peek() == Some(b'#') {
            while !matches!(self.peek(), None | Some(b'\n')) {
                self.pos += 1;
            }
        }
        match self.peek() {
            None | Some(b'\n') | Some(b'\r') => Ok(()),
            Some(c) => Err(self.err(format!("unexpected `{}` at end of line", c as char))),
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.err(format!("expected `{}`", c as char)))
        }
    }

    /// Uma chave: bare (`a-zA-Z0-9_-`) ou string entre aspas.
    fn key(&mut self) -> Result<String, String> {
        self.skip_inline_ws();
        match self.peek() {
            Some(b'"') | Some(b'\'') => self.string(),
            _ => {
                let start = self.pos;
                while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err(self.err("expected a key"));
                }
                Ok(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned())
            }
        }
    }

    /// Um caminho de chaves separadas por `.` (`a.b.c`).
    fn key_path(&mut self) -> Result<Vec<String>, String> {
        let mut keys = vec![self.key()?];
        loop {
            self.skip_inline_ws();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                keys.push(self.key()?);
            } else {
                break;
            }
        }
        Ok(keys)
    }

    fn string(&mut self) -> Result<String, String> {
        let quote = self.peek().unwrap();
        self.pos += 1;
        // Acumula BYTES (não `char`s): `c as char` partiria UTF-8 multibyte em mojibake.
        let mut out: Vec<u8> = Vec::new();
        if quote == b'\'' {
            // literal string: sem escapes.
            while let Some(c) = self.peek() {
                self.pos += 1;
                if c == b'\'' {
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                }
                out.push(c);
            }
            return Err(self.err("unterminated literal string"));
        }
        // basic string: com escapes.
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'"' => return Ok(String::from_utf8_lossy(&out).into_owned()),
                b'\\' => {
                    let esc = self.peek().ok_or_else(|| self.err("bad escape"))?;
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'e' => out.push(0x1B),
                        // \uXXXX / \UXXXXXXXX (obrigatórios no TOML) — antes viravam o
                        // texto literal `u00e9` em silêncio.
                        b'u' | b'U' => {
                            let n = if esc == b'u' { 4 } else { 8 };
                            let src: &[u8] = self.b;
                            let hex = src.get(self.pos..self.pos + n).ok_or_else(|| self.err("truncated unicode escape"))?;
                            let hex = std::str::from_utf8(hex).map_err(|_| self.err("invalid unicode escape"))?;
                            let cp = u32::from_str_radix(hex, 16).map_err(|_| self.err(format!("invalid unicode escape `\\{}{hex}`", esc as char)))?;
                            let ch = char::from_u32(cp).ok_or_else(|| self.err(format!("invalid unicode scalar U+{cp:04X}")))?;
                            self.pos += n;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        other => return Err(self.err(format!("invalid escape `\\{}`", other as char))),
                    }
                }
                _ => out.push(c),
            }
        }
        Err(self.err("unterminated string"))
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err(self.err("nesting too deep"));
        }
        self.skip_inline_ws();
        match self.peek() {
            Some(b'"') | Some(b'\'') => Ok(Json::Str(self.string()?)),
            Some(b'[') => self.array(depth),
            Some(b'{') => self.inline_table(depth),
            Some(b't') | Some(b'f') => self.boolean(),
            Some(c) if c == b'-' || c == b'+' || c.is_ascii_digit() => self.number(),
            _ => Err(self.err("expected a value")),
        }
    }

    fn boolean(&mut self) -> Result<Json, String> {
        if self.b[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(Json::Bool(true))
        } else if self.b[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(Json::Bool(false))
        } else {
            Err(self.err("invalid value"))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        let mut is_float = false;
        while let Some(c) = self.peek() {
            match c {
                b'0'..=b'9' | b'+' | b'-' | b'_' => self.pos += 1,
                b'.' | b'e' | b'E' => {
                    is_float = true;
                    self.pos += 1;
                }
                // datas/horas (ex.: 1979-05-27T07:32:00) → guardar como string
                b':' | b'T' | b'Z' => {
                    while matches!(self.peek(), Some(c) if c != b'\n' && c != b',' && c != b']' && c != b'}' && c != b'#') {
                        self.pos += 1;
                    }
                    let s = String::from_utf8_lossy(&self.b[start..self.pos]).trim().to_string();
                    return Ok(Json::Str(s));
                }
                _ => break,
            }
        }
        let raw: String = String::from_utf8_lossy(&self.b[start..self.pos]).replace('_', "");
        if is_float {
            raw.parse::<f64>().map(Json::Num).map_err(|_| self.err(format!("invalid float `{raw}`")))
        } else {
            // inteiro exacto (preserva i64 grande); só cai para float se transbordar i64.
            // inteiro exacto; fora do alcance i64 é ERRO (spec TOML) — nunca um float
            // com perda de precisão em silêncio.
            raw.parse::<i64>().map(Json::Int).map_err(|_| {
                let digits = raw.strip_prefix(['+', '-']).unwrap_or(&raw);
                if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
                    self.err(format!("integer `{raw}` is out of the 64-bit range"))
                } else {
                    self.err(format!("invalid number `{raw}`"))
                }
            })
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1; // [
        let mut items = Vec::new();
        loop {
            self.skip_ws_nl();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(Json::Array(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_ws_nl();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(self.err("expected `,` or `]` in array")),
            }
        }
    }

    fn inline_table(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1; // {
        let mut pairs = Vec::new();
        loop {
            self.skip_ws_nl();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(Json::Object(pairs));
            }
            let k = self.key()?;
            self.skip_inline_ws();
            self.expect(b'=')?;
            let v = self.value(depth + 1)?;
            pairs.push((k, v));
            self.skip_ws_nl();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(pairs));
                }
                _ => return Err(self.err("expected `,` or `}` in inline table")),
            }
        }
    }
}

/// Serializa um `Json::Object` para TOML. Escreve primeiro os escalares/arrays do nível,
/// depois as sub-tabelas como `[secção]` e arrays de objectos como `[[secção]]`.
pub fn to_string(v: &Json) -> Result<String, String> {
    let root = match v {
        Json::Object(p) => p,
        _ => return Err(e("TOML root must be a table")),
    };
    let mut out = String::new();
    write_table(&mut out, root, "")?;
    Ok(out)
}

fn write_table(out: &mut String, pairs: &[(String, Json)], prefix: &str) -> Result<(), String> {
    // 1) escalares e arrays simples
    for (k, val) in pairs {
        if !is_table(val) && !is_array_of_tables(val) {
            writeln!(out, "{} = {}", key_repr(k), scalar(val)?).ok();
        }
    }
    // 2) sub-tabelas e arrays de tabelas
    for (k, val) in pairs {
        let name = if prefix.is_empty() { key_repr(k) } else { format!("{prefix}.{}", key_repr(k)) };
        match val {
            Json::Object(sub) => {
                writeln!(out, "\n[{name}]").ok();
                write_table(out, sub, &name)?;
            }
            Json::Array(items) if is_array_of_tables(val) => {
                for it in items {
                    if let Json::Object(sub) = it {
                        writeln!(out, "\n[[{name}]]").ok();
                        write_table(out, sub, &name)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn is_table(v: &Json) -> bool {
    matches!(v, Json::Object(_))
}
fn is_array_of_tables(v: &Json) -> bool {
    matches!(v, Json::Array(items) if !items.is_empty() && items.iter().all(|x| matches!(x, Json::Object(_))))
}

fn key_repr(k: &str) -> String {
    if !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
        k.to_string()
    } else {
        format!("\"{}\"", k.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn scalar(v: &Json) -> Result<String, String> {
    Ok(match v {
        Json::Bool(b) => b.to_string(),
        Json::Int(n) => n.to_string(),
        Json::Num(n) => {
            if n.is_nan() {
                "nan".to_string() // sentinelas válidas do TOML (n.to_string() daria "NaN")
            } else if n.is_infinite() {
                if *n < 0.0 { "-inf".to_string() } else { "inf".to_string() }
            } else {
                // garante o ponto decimal para um float redondo não ser relido como int
                let s = n.to_string();
                if s.contains(['.', 'e', 'E', 'n', 'i']) { s } else { format!("{s}.0") }
            }
        }
        Json::Str(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")),
        Json::Array(items) => {
            let parts: Result<Vec<String>, String> = items.iter().map(scalar).collect();
            format!("[{}]", parts?.join(", "))
        }
        Json::Null => "\"\"".to_string(), // TOML não tem null; emite string vazia
        Json::Object(_) => return Err(e("inline object serialization not supported here")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basico() {
        let src = r#"
            # comentário
            title = "Ayize"
            port = 8080
            ratio = 0.5
            debug = true
            tags = ["a", "b", "c"]

            [server]
            host = "localhost"
            ports = [80, 443]

            [server.tls]
            enabled = false
        "#;
        let j = parse(src).unwrap();
        assert_eq!(j.get("title"), Some(&Json::Str("Ayize".into())));
        assert_eq!(j.get("port"), Some(&Json::Int(8080)));
        assert_eq!(j.get("debug"), Some(&Json::Bool(true)));
        let server = j.get("server").unwrap();
        assert_eq!(server.get("host"), Some(&Json::Str("localhost".into())));
        assert_eq!(server.get("tls").unwrap().get("enabled"), Some(&Json::Bool(false)));
    }

    #[test]
    fn array_de_tabelas() {
        let src = "[[item]]\nname = \"a\"\n[[item]]\nname = \"b\"\n";
        let j = parse(src).unwrap();
        match j.get("item") {
            Some(Json::Array(items)) => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].get("name"), Some(&Json::Str("a".into())));
                assert_eq!(items[1].get("name"), Some(&Json::Str("b".into())));
            }
            other => panic!("esperava array de tabelas, veio {other:?}"),
        }
    }

    #[test]
    fn round_trip() {
        let src = "name = \"x\"\nn = 3\n\n[sub]\nflag = true\n";
        let j = parse(src).unwrap();
        let s = to_string(&j).unwrap();
        let j2 = parse(&s).unwrap();
        assert_eq!(j, j2); // parse(to_string(parse(x))) == parse(x)
    }

    #[test]
    fn fuzz_nao_entra_em_panico() {
        // Nunca deve entrar em pânico (só Ok/Err) — bytes aleatórios + truncagens.
        let mut seed: u64 = 0xC0FFEE;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 1
        };
        for _ in 0..3000 {
            let len = (next() % 80) as usize;
            // alfabeto enviesado para os tokens do TOML (=[]{}.#"'\n etc.)
            let alpha = b"abc=[]{}.,#\"'\n\t 0123_-:";
            let bytes: Vec<u8> = (0..len).map(|_| alpha[(next() as usize) % alpha.len()]).collect();
            let s = String::from_utf8(bytes).unwrap();
            let _ = parse(&s);
        }
        let valid = "title=\"x\"\nport=8080\n[s]\nhost=\"h\"\nports=[80,443]\n[[i]]\nn=1\n";
        for i in 0..=valid.len() {
            if valid.is_char_boundary(i) {
                let _ = parse(&valid[..i]);
            }
        }
    }

    #[test]
    fn erro_semantico_aponta_a_linha_e_coluna() {
        // duplicate key reporta a posição da CHAVE (linha 2, coluna 1), não o fim da linha.
        let err = parse("a = 1\na = 2").unwrap_err();
        assert!(err.contains("duplicate key `a` at line 2:1"), "veio: {err}");
    }

    #[test]
    fn aninhamento_profundo_e_recusado() {
        // input hostil: 400 arrays aninhados → erro limpo, não stack overflow.
        let deep = format!("x = {}{}", "[".repeat(400), "]".repeat(400));
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn utf8_preservado_nas_strings() {
        let j = parse("nome = \"café — ação\"\n").unwrap();
        assert_eq!(j.get("nome"), Some(&Json::Str("café — ação".into())));
    }

    #[test]
    fn nan_inf_emitem_sentinelas_validas() {
        let j = Json::Object(vec![
            ("a".into(), Json::Num(f64::INFINITY)),
            ("b".into(), Json::Num(f64::NEG_INFINITY)),
            ("c".into(), Json::Num(f64::NAN)),
        ]);
        let s = to_string(&j).unwrap();
        assert!(s.contains("a = inf") && s.contains("b = -inf") && s.contains("c = nan"), "saiu: {s}");
        assert!(!s.contains("NaN") && !s.contains("Inf"));
    }

    #[test]
    fn inteiro_nao_vira_float_na_serializacao() {
        let j = parse("port = 8080\n").unwrap();
        let s = to_string(&j).unwrap();
        assert!(s.contains("port = 8080"), "saiu: {s}");
        assert!(!s.contains("8080.0"));
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_tabela_redefinida_e_erro() {
        // antes: o segundo [t] era fundido em silêncio.
        let e = parse("[t]\na = 1\n[t]\nb = 2\n").unwrap_err();
        assert!(e.contains("more than once"), "{e}");
        assert!(parse("[a.b]\nx = 1\n[a.b]\ny = 1\n").is_err());
        // legítimo: super-tabela implícita definida depois, e sub-tabelas de cada
        // elemento de um array de tabelas.
        assert!(parse("[a.b]\nx = 1\n[a]\ny = 1\n").is_ok());
        assert!(parse("[[p]]\n[p.q]\nx = 1\n[[p]]\n[p.q]\nx = 2\n").is_ok());
        assert!(parse("[[p]]\n[p.q]\nx = 1\n[p.q]\nx = 2\n").is_err());
    }

    #[test]
    fn audit_escapes_unicode_e_inteiros_grandes() {
        // antes: "\u00e9" → "u00e9"; 2^63 → float com perda de precisão.
        let v = parse("s = \"caf\\u00e9 \\U0001F600\"\n").unwrap();
        assert_eq!(v, Json::Object(vec![("s".into(), Json::Str("café 😀".into()))]));
        assert!(parse("s = \"\\q\"\n").is_err());
        assert!(parse("s = \"\\uD800\"\n").is_err());
        assert!(parse("n = 9223372036854775808\n").unwrap_err().contains("64-bit"));
        assert!(parse("n = 9223372036854775807\n").is_ok());
        assert!(parse("n = 1.5\n").is_ok());
        assert!(parse("n = +-1\n").unwrap_err().contains("invalid number"));
    }
}
