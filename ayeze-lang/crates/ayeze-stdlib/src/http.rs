//! Servidor HTTP/1.1 mínimo (sem dependências) — a base do serving de LLM.
//!
//! Separa o que é puro (parsing/serialização/routing — testável sem sockets) do
//! loop de socket (`serve`/`serve_once`). É a fundação do endpoint compatível com
//! a OpenAI (ver `serve.rs`).

use std::collections::HashMap;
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
