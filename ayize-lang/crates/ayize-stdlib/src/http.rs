//! Servidor HTTP/1.1 mínimo (sem dependências) — a base do serving de LLM.
//!
//! Separa o que é puro (parsing/serialização/routing — testável sem sockets) do
//! loop de socket (`serve`/`serve_once`). É a fundação do endpoint compatível com
//! a OpenAI (ver `serve.rs`).

use std::collections::HashMap;
use crate::codes::{err, Code};
use std::io::{Read, Write};
use std::net::TcpListener;

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Response {
    pub fn json(status: u16, body: impl Into<String>) -> Response {
        Response {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.into(),
        }
    }

    pub fn text(status: u16, body: impl Into<String>) -> Response {
        Response {
            status,
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: body.into(),
        }
    }

    /// Serializa a resposta no formato HTTP/1.1 (com Content-Length).
    pub fn to_http(&self) -> String {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            500 => "Internal Server Error",
            _ => "OK",
        };
        let mut out = format!("HTTP/1.1 {} {reason}\r\n", self.status);
        for (k, v) in &self.headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str(&format!("Content-Length: {}\r\n\r\n", self.body.len()));
        out.push_str(&self.body);
        out
    }
}

// ── Cliente HTTP/1.1 — seguro por omissão (via netsec) ───────────────────────

/// Decompõe um URL `http(s)://host[:port]/path` → `(tls, host, port, path)`.
/// `https://` usa TLS (porta 443 por omissão); `http://` é texto-claro (porta 80).
pub fn parse_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(err(Code::E0564, "URL must start with http:// or https://"));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| "invalid port in URL".to_string())?),
        None => (authority.to_string(), if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(err(Code::E0564, "empty host in URL"));
    }
    Ok((tls, host, port, path.to_string()))
}

/// Faz o parse de uma resposta HTTP crua → `(status, corpo)`. Descodifica
/// `Transfer-Encoding: chunked` (antes era devolvido em bruto, corrompendo o corpo).
pub fn parse_response(raw: &[u8]) -> Result<(u16, String), String> {
    // Separa cabeçalho/corpo nos BYTES (o corpo pode não ser UTF-8 limpo).
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n");
    let (head_b, body_b): (&[u8], &[u8]) = match sep {
        Some(p) => (&raw[..p], &raw[p + 4..]),
        None => (raw, &[]),
    };
    let head = String::from_utf8_lossy(head_b);
    let status_line = head.lines().next().ok_or("empty HTTP response")?;
    let code = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("malformed status line")?
        .parse::<u16>()
        .map_err(|_| "invalid status code".to_string())?;
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = if chunked { decode_chunked(body_b)? } else { body_b.to_vec() };
    Ok((code, String::from_utf8_lossy(&body).to_string()))
}

/// Descodifica um corpo `Transfer-Encoding: chunked`: sequência de
/// `<tamanho-hex>\r\n<dados>\r\n`, terminada por um chunk de tamanho 0.
fn decode_chunked(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let nl = b.windows(2).position(|w| w == b"\r\n").ok_or("chunked: missing size CRLF")?;
        let size_line = std::str::from_utf8(&b[..nl]).map_err(|_| "chunked: bad size line")?;
        let hex = size_line.split(';').next().unwrap_or("").trim(); // ignora chunk-extensions
        let size = usize::from_str_radix(hex, 16).map_err(|_| format!("chunked: bad size `{hex}`"))?;
        b = &b[nl + 2..];
        if size == 0 {
            break;
        }
        if b.len() < size {
            return Err("chunked: truncated chunk data".to_string());
        }
        out.extend_from_slice(&b[..size]);
        b = &b[size..];
        if b.starts_with(b"\r\n") {
            b = &b[2..]; // CRLF a seguir aos dados do chunk
        }
    }
    Ok(out)
}

/// `GET url` com defesa SSRF + timeouts + limite de corpo (defaults de `netsec`).
pub fn get(url: &str, limits: &crate::netsec::Limits) -> Result<(u16, String), String> {
    request("GET", url, None, limits)
}

/// `POST url` com `body` (e `content_type`), seguro por omissão.
pub fn post(url: &str, content_type: &str, body: &str, limits: &crate::netsec::Limits) -> Result<(u16, String), String> {
    request("POST", url, Some((content_type, body)), limits)
}

/// Algo sobre que se lê e escreve — abstrai o socket simples (`http`) do túnel
/// TLS (`https`), para o caminho do pedido ser o mesmo.
trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

/// Estabelece o túnel TLS sobre um TCP já ligado, validando o certificado do
/// servidor contra o trust store do SO (rustls — a única dep de terceiros).
fn tls_wrap(
    tcp: std::net::TcpStream,
    host: &str,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>, String> {
    // Garante um provider de cripto instalado (idempotente).
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    let config = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| format!("invalid TLS server name: {host}"))?;
    let conn = rustls::ClientConnection::new(std::sync::Arc::new(config), server_name)
        .map_err(|e| format!("TLS setup failed: {e}"))?;
    Ok(rustls::StreamOwned::new(conn, tcp))
}

fn request(
    method: &str,
    url: &str,
    body: Option<(&str, &str)>,
    limits: &crate::netsec::Limits,
) -> Result<(u16, String), String> {
    let (tls, host, port, path) = parse_url(url)?;
    // dial_guarded resolve, recusa alvos internos (SSRF) e aplica timeout.
    let tcp = crate::netsec::dial_guarded(&format!("{host}:{port}"), limits).map_err(|e| e.to_string())?;
    // http → socket simples; https → túnel TLS validado.
    let mut stream: Box<dyn ReadWrite> =
        if tls { Box::new(tls_wrap(tcp, &host)?) } else { Box::new(tcp) };

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: ayize\r\n"
    );
    if let Some((ct, b)) = body {
        req.push_str(&format!("Content-Type: {ct}\r\nContent-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    if let Some((_, b)) = body {
        req.push_str(b);
    }
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    // Lê com tecto de tamanho (anti-exaustão de recursos).
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > limits.max_body_bytes {
            return Err(format!("{}: response exceeds max body size ({} bytes)", Code::E0564.as_str(), limits.max_body_bytes));
        }
    }
    parse_response(&buf)
}

/// Faz o parse de um pedido HTTP cru (linha de pedido + headers + corpo).
pub fn parse_request(raw: &str) -> Option<Request> {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let mut lines = head.lines();
    let mut req_line = lines.next()?.split_whitespace();
    let method = req_line.next()?.to_string();
    let path = req_line.next()?.to_string();
    let headers = lines
        .filter_map(|l| l.split_once(": ").map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    Some(Request {
        method,
        path,
        headers,
        body: body.to_string(),
    })
}

/// Um handler de rota: recebe o pedido, devolve a resposta.
pub type Handler = Box<dyn Fn(&Request) -> Response + Send + Sync>;

#[derive(Default)]
pub struct Server {
    routes: HashMap<String, Handler>,
}

impl Server {
    pub fn new() -> Self {
        Self::default()
    }

    /// Regista uma rota `MÉTODO caminho` (ex.: "POST", "/v1/chat/completions").
    pub fn route(&mut self, method: &str, path: &str, handler: Handler) {
        self.routes.insert(format!("{method} {path}"), handler);
    }

    /// Resolve um pedido para uma resposta (puro — sem sockets, fácil de testar).
    pub fn handle(&self, req: &Request) -> Response {
        match self.routes.get(&format!("{} {}", req.method, req.path)) {
            Some(h) => h(req),
            None => Response::text(404, "not found"),
        }
    }

    /// Aceita UMA ligação e responde (para testes e demos determinísticos).
    pub fn serve_once(&self, listener: &TcpListener) -> std::io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        let mut buf = [0u8; 16384];
        let n = stream.read(&mut buf)?;
        let raw = String::from_utf8_lossy(&buf[..n]);
        let resp = match parse_request(&raw) {
            Some(req) => self.handle(&req),
            None => Response::text(400, "bad request"),
        };
        stream.write_all(resp.to_http().as_bytes())?;
        stream.flush()
    }

    /// Loop de produção: serve indefinidamente em `addr` (ex.: "0.0.0.0:8080").
    pub fn serve(&self, addr: &str) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        loop {
            let _ = self.serve_once(&listener);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_decompoe() {
        assert_eq!(parse_url("http://example.com/a/b").unwrap(), (false, "example.com".into(), 80, "/a/b".into()));
        assert_eq!(parse_url("http://h:8080/").unwrap(), (false, "h".into(), 8080, "/".into()));
        assert_eq!(parse_url("http://x.com").unwrap(), (false, "x.com".into(), 80, "/".into()));
        // https → tls=true, porta 443 por omissão
        assert_eq!(parse_url("https://x.com/").unwrap(), (true, "x.com".into(), 443, "/".into()));
        assert!(parse_url("ftp://x/").is_err());
    }

    #[test]
    fn resposta_decompoe() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nola mundo";
        let (status, body) = parse_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "ola mundo");
        let (s404, _) = parse_response(b"HTTP/1.1 404 Not Found\r\n\r\n").unwrap();
        assert_eq!(s404, 404);
    }

    #[test]
    fn resposta_chunked_descodifica() {
        // "Wikipedia" em chunks (exemplo clássico): 4,5,e,0.
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                    4\r\nWiki\r\n5\r\npedia\r\ne\r\n in\r\n\r\nchunks.\r\n0\r\n\r\n";
        let (status, body) = parse_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "Wikipedia in\r\n\r\nchunks.");
    }

    #[test]
    fn get_recusa_ssrf() {
        // Segurança por omissão: um GET a um alvo interno é recusado pelo netsec
        // ANTES de qualquer ligação (sem precisar de rede).
        let err = get("http://127.0.0.1:9/admin", &crate::netsec::Limits::default()).unwrap_err();
        assert!(err.to_lowercase().contains("blocked") || err.contains("SSRF"), "veio: {err}");
    }

    #[test]
    fn parse_get() {
        let raw = "GET /v1/models HTTP/1.1\r\nHost: x\r\n\r\n";
        let r = parse_request(raw).unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/v1/models");
        assert!(r.body.is_empty());
    }

    #[test]
    fn parse_post_com_corpo() {
        let raw = "POST /v1/chat/completions HTTP/1.1\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
        let r = parse_request(raw).unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.body, "{\"a\":1}");
    }

    #[test]
    fn resposta_para_http() {
        let http = Response::json(200, "{\"ok\":true}").to_http();
        assert!(http.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(http.contains("Content-Type: application/json"));
        assert!(http.contains("Content-Length: 11"));
        assert!(http.ends_with("{\"ok\":true}"));
    }

    #[test]
    fn routing_e_404() {
        let mut s = Server::new();
        s.route("GET", "/ping", Box::new(|_| Response::text(200, "pong")));
        let req = Request { method: "GET".into(), path: "/ping".into(), headers: vec![], body: String::new() };
        assert_eq!(s.handle(&req).body, "pong");
        let nope = Request { method: "GET".into(), path: "/x".into(), headers: vec![], body: String::new() };
        assert_eq!(s.handle(&nope).status, 404);
    }
}
