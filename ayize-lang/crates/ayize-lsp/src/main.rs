//! Servidor LSP da Ayize (`ayize-lsp`): JSON-RPC sobre stdio, sem dependências
//! externas (só `std` + o motor de análise em `ayize_lsp`). Implementa o mínimo
//! útil: diagnósticos ao abrir/editar `.az` e completação, e as
//! assinaturas da biblioteca (hover e ajuda ao escrever uma chamada).
//!
//! O parsing/serialização de JSON é feito à mão (estilo do projeto: zero deps).

use ayize_lsp::{library, LspPos};
use std::collections::HashMap;
use std::io::{BufRead, Write};

// ─────────────────────────── JSON mínimo ───────────────────────────

#[derive(Debug, Clone)]
enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            J::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_num(&self) -> Option<f64> {
        match self {
            J::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[J]> {
        match self {
            J::Arr(a) => Some(a),
            _ => None,
        }
    }
    /// Caminho aninhado por chaves: `j.path(&["params", "textDocument", "uri"])`.
    fn path(&self, keys: &[&str]) -> Option<&J> {
        let mut cur = self;
        for k in keys {
            cur = cur.get(k)?;
        }
        Some(cur)
    }
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
    /// Profundidade de aninhamento actual — o parser é recursivo, por isso uma
    /// mensagem `[[[[…` de um cliente não pode crescer a stack sem limite.
    depth: usize,
}

/// Aninhamento máximo de uma mensagem JSON-RPC (o LSP real usa < 10 níveis).
const MAX_JSON_DEPTH: usize = 256;

impl<'a> P<'a> {
    fn new(s: &'a str) -> Self {
        P { b: s.as_bytes(), i: 0, depth: 0 }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }
    fn parse(&mut self) -> Option<J> {
        self.value()
    }
    fn value(&mut self) -> Option<J> {
        self.ws();
        match self.peek()? {
            b'{' | b'[' => {
                if self.depth >= MAX_JSON_DEPTH {
                    return None; // mensagem malformada/hostil: descartada como inválida
                }
                self.depth += 1;
                let r = if self.peek() == Some(b'{') { self.object() } else { self.array() };
                self.depth -= 1;
                r
            }
            b'"' => self.string().map(J::Str),
            b't' => self.lit("true").map(|_| J::Bool(true)),
            b'f' => self.lit("false").map(|_| J::Bool(false)),
            b'n' => self.lit("null").map(|_| J::Null),
            _ => self.number(),
        }
    }
    fn lit(&mut self, w: &str) -> Option<()> {
        if self.b[self.i..].starts_with(w.as_bytes()) {
            self.i += w.len();
            Some(())
        } else {
            None
        }
    }
    fn number(&mut self) -> Option<J> {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')) {
            self.i += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
        s.parse::<f64>().ok().map(J::Num)
    }
    fn hex4(&mut self) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = self.peek()?;
            self.i += 1;
            let n = match d {
                b'0'..=b'9' => d - b'0',
                b'a'..=b'f' => d - b'a' + 10,
                b'A'..=b'F' => d - b'A' + 10,
                _ => return None,
            };
            v = v * 16 + n as u32;
        }
        Some(v)
    }
    /// Lê uma string JSON (assume que o byte atual é `"`). Copia bytes normais
    /// verbatim (a entrada já é UTF-8 válido) e descodifica os escapes.
    fn string(&mut self) -> Option<String> {
        self.i += 1; // abre aspas
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = self.peek()?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = self.peek()?;
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{0008}',
                        b'f' => '\u{000C}',
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&cp) {
                                // par substituto: espera o segundo \uXXXX
                                if self.peek() == Some(b'\\') {
                                    self.i += 1;
                                    if self.peek() == Some(b'u') {
                                        self.i += 1;
                                        let lo = self.hex4()?;
                                        let u = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                        char::from_u32(u).unwrap_or('\u{FFFD}')
                                    } else {
                                        '\u{FFFD}'
                                    }
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                char::from_u32(cp).unwrap_or('\u{FFFD}')
                            }
                        }
                        _ => return None,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(c),
            }
        }
    }
    fn object(&mut self) -> Option<J> {
        self.i += 1; // {
        let mut o = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Some(J::Obj(o));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return None;
            }
            let k = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.i += 1;
            let v = self.value()?;
            o.push((k, v));
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Some(J::Obj(o));
                }
                _ => return None,
            }
        }
    }
    fn array(&mut self) -> Option<J> {
        self.i += 1; // [
        let mut a = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Some(J::Arr(a));
        }
        loop {
            a.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Some(J::Arr(a));
                }
                _ => return None,
            }
        }
    }
}

/// Escapa uma string para JSON.
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// Aspas + escape (string JSON pronta).
fn qs(s: &str) -> String {
    format!("\"{}\"", esc(s))
}

/// Serializa um `J` (usado para devolver o `id` do pedido tal e qual).
fn jstr(j: &J) -> String {
    match j {
        J::Null => "null".into(),
        J::Bool(b) => b.to_string(),
        J::Num(n) => {
            if n.fract() == 0.0 {
                format!("{}", *n as i64)
            } else {
                format!("{n}")
            }
        }
        J::Str(s) => qs(s),
        J::Arr(a) => format!("[{}]", a.iter().map(jstr).collect::<Vec<_>>().join(",")),
        J::Obj(o) => format!(
            "{{{}}}",
            o.iter().map(|(k, v)| format!("{}:{}", qs(k), jstr(v))).collect::<Vec<_>>().join(",")
        ),
    }
}

// ─────────────────────────── transporte ───────────────────────────

/// Lê uma mensagem LSP (cabeçalhos `Content-Length` + corpo). `None` em EOF.
fn read_msg<R: BufRead>(r: &mut R) -> Option<String> {
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None; // EOF
        }
        let t = line.trim_end();
        if t.is_empty() {
            break; // fim dos cabeçalhos
        }
        if let Some(v) = t.strip_prefix("Content-Length:") {
            len = v.trim().parse().ok()?;
        }
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn write_msg(body: &str) {
    let out = std::io::stdout();
    let mut o = out.lock();
    let _ = write!(o, "Content-Length: {}\r\n\r\n{}", body.len(), body);
    let _ = o.flush();
}

fn respond(id: Option<&J>, result: &str) {
    let id_s = id.map(jstr).unwrap_or_else(|| "null".into());
    write_msg(&format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_s},\"result\":{result}}}"));
}

fn notify(method: &str, params: &str) {
    write_msg(&format!("{{\"jsonrpc\":\"2.0\",\"method\":\"{method}\",\"params\":{params}}}"));
}

/// Calcula e publica os diagnósticos de um documento.
fn publish(uri: &str, text: &str) {
    let items: Vec<String> = ayize_lsp::diagnostics(text)
        .iter()
        .map(|d| {
            let line = d.line.saturating_sub(1);
            let col = d.col.saturating_sub(1);
            let sev = if d.severity == "error" { 1 } else { 2 };
            format!(
                "{{\"range\":{{\"start\":{{\"line\":{line},\"character\":{col}}},\"end\":{{\"line\":{line},\"character\":{}}}}},\"severity\":{sev},\"source\":\"ayize\",\"code\":{},\"message\":{}}}",
                col + 1,
                qs(&d.code),
                qs(&d.message),
            )
        })
        .collect();
    notify(
        "textDocument/publishDiagnostics",
        &format!("{{\"uri\":{},\"diagnostics\":[{}]}}", qs(uri), items.join(",")),
    );
}

// ─────────────────────────── loop principal ───────────────────────────

/// Stack da thread do servidor: a análise (parser, sema, recolha de usos) é
/// recursiva sobre a AST. O parser limita o aninhamento (`MAX_NESTING`), mas os
/// frames em debug são grandes — corre numa thread larga (reserva virtual, como o
/// `run` do driver) em vez da stack da thread principal.
const SERVER_STACK: usize = 256 * 1024 * 1024;

fn main() {
    let server = std::thread::Builder::new().stack_size(SERVER_STACK).spawn(serve);
    match server.map(|h| h.join()) {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            eprintln!("ayize-lsp: internal error (this is a bug; please report)");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("ayize-lsp: cannot start the server thread: {e}");
            std::process::exit(1);
        }
    }
}

/// `params.position` de um pedido.
fn position(j: &J) -> Option<LspPos> {
    let num = |k: &str| match j.path(&["params", "position", k]) {
        Some(J::Num(n)) => Some(*n as usize),
        _ => None,
    };
    Some(LspPos { line: num("line")?, character: num("character")? })
}

fn item_json(i: &library::Item) -> String {
    let detail = i.detail.as_ref().map_or(String::new(), |d| format!(",\"detail\":{}", qs(d)));
    format!("{{\"label\":{}{detail}}}", qs(&i.label))
}

fn help_json(h: &library::SignatureHelp) -> String {
    let sigs: Vec<String> = h
        .signatures
        .iter()
        .map(|s| {
            let params: Vec<String> = s.params.iter().map(|p| format!("{{\"label\":{}}}", qs(p))).collect();
            format!("{{\"label\":{},\"parameters\":[{}]}}", qs(&s.label), params.join(","))
        })
        .collect();
    format!("{{\"signatures\":[{}],\"activeSignature\":0,\"activeParameter\":{}}}", sigs.join(","), h.active_parameter)
}

fn serve() {
    let stdin = std::io::stdin();
    let mut r = stdin.lock();
    let mut docs: HashMap<String, String> = HashMap::new();

    while let Some(msg) = read_msg(&mut r) {
        let Some(j) = P::new(&msg).parse() else { continue };
        let method = j.get("method").and_then(J::as_str).unwrap_or("");
        let id = j.get("id");

        match method {
            "initialize" => respond(
                id,
                "{\"capabilities\":{\"textDocumentSync\":1,\"completionProvider\":{\"triggerCharacters\":[\".\"]},\
                 \"hoverProvider\":true,\"signatureHelpProvider\":{\"triggerCharacters\":[\"(\",\",\"]},\
                 \"codeActionProvider\":true},\
                 \"serverInfo\":{\"name\":\"ayize-lsp\",\"version\":\"0.1.3\"}}",
            ),
            "shutdown" => respond(id, "null"),
            "exit" => break,
            "textDocument/didOpen" => {
                let td = j.path(&["params", "textDocument"]);
                let uri = td.and_then(|t| t.get("uri")).and_then(J::as_str);
                let text = td.and_then(|t| t.get("text")).and_then(J::as_str);
                if let (Some(uri), Some(text)) = (uri, text) {
                    docs.insert(uri.to_string(), text.to_string());
                    publish(uri, text);
                }
            }
            "textDocument/didChange" => {
                let uri =
                    j.path(&["params", "textDocument", "uri"]).and_then(J::as_str).map(str::to_owned);
                let text = j
                    .path(&["params", "contentChanges"])
                    .and_then(J::as_arr)
                    .and_then(|a| a.last())
                    .and_then(|c| c.get("text"))
                    .and_then(J::as_str)
                    .map(str::to_owned);
                if let (Some(uri), Some(text)) = (uri, text) {
                    docs.insert(uri.clone(), text.clone());
                    publish(&uri, &text);
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) =
                    j.path(&["params", "textDocument", "uri"]).and_then(J::as_str)
                {
                    docs.remove(uri);
                    notify(
                        "textDocument/publishDiagnostics",
                        &format!("{{\"uri\":{},\"diagnostics\":[]}}", qs(uri)),
                    );
                }
            }
            "textDocument/completion" => {
                let uri = j
                    .path(&["params", "textDocument", "uri"])
                    .and_then(J::as_str)
                    .unwrap_or("");
                let src = docs.get(uri).map(String::as_str).unwrap_or("");
                // No bloco `train m { ... }` só servem as chaves; 5 é `Field`.
                let keys = position(&j).and_then(|p| ayize_lsp::train_key_completions(src, p));
                let members = || position(&j).and_then(|p| library::members(src, p));
                let items: Vec<String> = if let Some(keys) = keys {
                    keys.iter()
                        .map(|k| format!("{{\"label\":{},\"kind\":5,\"insertText\":{}}}", qs(k), qs(&format!("{k}: "))))
                        .collect()
                } else if let Some(members) = members() {
                    members.iter().map(item_json).collect()
                } else {
                    ayize_lsp::completions(src).iter().map(|l| format!("{{\"label\":{}}}", qs(l))).collect()
                };
                respond(
                    id,
                    &format!("{{\"isIncomplete\":false,\"items\":[{}]}}", items.join(",")),
                );
            }
            "textDocument/hover" | "textDocument/signatureHelp" => {
                let uri = j.path(&["params", "textDocument", "uri"]).and_then(J::as_str).unwrap_or("");
                let src = docs.get(uri).map(String::as_str).unwrap_or("");
                let json = position(&j).and_then(|p| match method {
                    "textDocument/hover" => library::hover(src, p)
                        .map(|t| format!("{{\"contents\":{{\"kind\":\"markdown\",\"value\":{}}}}}", qs(&t))),
                    _ => library::signature_help(src, p).map(|h| help_json(&h)),
                });
                respond(id, json.as_deref().unwrap_or("null"));
            }
            "textDocument/codeAction" => {
                let uri = j
                    .path(&["params", "textDocument", "uri"])
                    .and_then(J::as_str)
                    .unwrap_or("");
                let src = docs.get(uri).map(String::as_str).unwrap_or("");
                // `context.only` (ex.: ["source.organizeImports"] no save): filtra por kind.
                let only: Option<Vec<String>> = j
                    .path(&["params", "context", "only"])
                    .and_then(J::as_arr)
                    .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_owned)).collect());
                let actions = ayize_lsp::code_actions(src);
                let json = ayize_lsp::code_actions_json(uri, &actions, only.as_deref());
                respond(id, &json);
            }
            // Pedido desconhecido (tem id): responde de forma branda para não bloquear o cliente.
            _ if id.is_some() => respond(id, "null"),
            // Notificação desconhecida: ignora.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> J {
        P::new(s).parse().unwrap()
    }

    /// Regressão (auditoria 2026-12): o parser JSON é recursivo; uma mensagem com
    /// 1M de `[` aninhados rebentava a stack do servidor (abort). Agora é rejeitada.
    #[test]
    fn json_aninhado_demais_e_rejeitado_sem_abort() {
        let deep = format!("{}1{}", "[".repeat(1_000_000), "]".repeat(1_000_000));
        assert!(P::new(&deep).parse().is_none());
        let ok = format!("{}1{}", "[".repeat(100), "]".repeat(100));
        assert!(P::new(&ok).parse().is_some());
    }

    #[test]
    fn json_roundtrip_basico() {
        let j = parse(r#"{"a":1,"b":"x\ny","c":[true,null,2.5]}"#);
        assert_eq!(j.get("a").and_then(|v| if let J::Num(n) = v { Some(*n) } else { None }), Some(1.0));
        assert_eq!(j.get("b").and_then(J::as_str), Some("x\ny"));
        assert_eq!(j.path(&["c"]).and_then(J::as_arr).map(<[J]>::len), Some(3));
    }

    #[test]
    fn extrai_texto_de_didopen() {
        let m = r#"{"method":"textDocument/didOpen","params":{"textDocument":{"uri":"file:///a.az","text":"fn main() {}"}}}"#;
        let j = parse(m);
        assert_eq!(j.path(&["params", "textDocument", "uri"]).and_then(J::as_str), Some("file:///a.az"));
        assert_eq!(j.path(&["params", "textDocument", "text"]).and_then(J::as_str), Some("fn main() {}"));
    }

    #[test]
    fn escape_para_json() {
        assert_eq!(esc("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
