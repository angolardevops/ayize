//! Protocolo do lado SERVIDOR do HTTP/1.1 — a parte pura do `http.serve`.
//!
//! PORQUÊ um módulo próprio: o `http.serve` antigo lia um pedido por ligação, entregava ao
//! handler só `{method, path, body}` e respondia sempre `text/plain` — sem cabeçalhos, sem
//! query, sem corpo binário, sem keep-alive. Aqui vive tudo o que é protocolo (ler pedidos
//! seguidos da mesma ligação, validar, serializar a resposta), separado do loop de sockets e
//! do interpretador, para ser testado sem rede e sem `.az`.
//!
//! Seguro por omissão (Graydon): limites de cabeçalho e corpo, prazo total por pedido
//! (anti slow-loris), `Content-Length` duplicado/contraditório recusado (anti request
//! smuggling), `Transfer-Encoding` no pedido recusado com 501 (não suportado — dito, não
//! ignorado), e cabeçalhos de resposta validados contra injecção de CR/LF.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

/// O TLS do lado servidor (configuração e ligações) — vive em `tls.rs`, o ponto único do rustls.
pub use crate::tls::{TlsServer, TlsStream};

/// Limites de uma ligação do servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerLimits {
    /// Tecto da linha de pedido + cabeçalhos.
    pub max_head_bytes: usize,
    /// Tecto do corpo (`Content-Length`).
    pub max_body_bytes: usize,
    /// Prazo total para receber UM pedido, contado a partir do primeiro byte.
    pub request_deadline: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        ServerLimits {
            max_head_bytes: 64 * 1024,
            max_body_bytes: 8 * 1024 * 1024,
            request_deadline: Duration::from_secs(30),
        }
    }
}

/// Um pedido HTTP/1.x já validado.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerRequest {
    pub method: String,
    /// O caminho SEM a query, tal como veio (não descodificado: decidir rotas sobre o
    /// caminho cru evita a confusão `%2e%2e` ≠ `..`).
    pub path: String,
    /// A query crua (depois do `?`, sem o `?`); vazia se não houver.
    pub query: String,
    /// `"HTTP/1.1"` ou `"HTTP/1.0"`.
    pub version: String,
    /// Cabeçalhos pela ordem de chegada; nomes em minúsculas, valores sem espaço à volta.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ServerRequest {
    /// Valor do cabeçalho `name` (minúsculas). Repetidos juntam-se com `", "` (RFC 9110 §5.3).
    pub fn header(&self, name: &str) -> Option<String> {
        let vals: Vec<&str> = self.headers.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.join(", "))
        }
    }

    /// A ligação fica aberta depois deste pedido? HTTP/1.1: sim, salvo `Connection: close`;
    /// HTTP/1.0: não, salvo `Connection: keep-alive` (RFC 9112 §9.3).
    pub fn keep_alive(&self) -> bool {
        let conn = self.header("connection").unwrap_or_default().to_ascii_lowercase();
        let has = |t: &str| conn.split(',').any(|x| x.trim() == t);
        if self.version == "HTTP/1.0" {
            has("keep-alive")
        } else {
            !has("close")
        }
    }

    /// Os pares da query, descodificados (`%XX` e `+` → espaço), pela ordem de chegada.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        parse_query(&self.query)
    }
}

/// Um pedido recusado: o estado HTTP a devolver e o motivo (vai no corpo da resposta).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reject {
    pub status: u16,
    pub reason: String,
}

fn reject(status: u16, reason: impl Into<String>) -> Reject {
    Reject { status, reason: reason.into() }
}

/// O que saiu de uma tentativa de ler o próximo pedido de uma ligação.
#[derive(Debug, PartialEq)]
pub enum Next {
    Request(ServerRequest),
    /// O cliente fechou (ou ficou inactivo até ao timeout) ENTRE pedidos — fim normal.
    Closed,
}

/// O analisador de pedidos INCREMENTAL: recebe os bytes à medida que chegam ([`feed`]) e diz se
/// já há um pedido completo ([`next`]), sem nunca ler de um socket.
///
/// PORQUÊ separado do [`ConnReader`]: um event loop (o reactor do `http.serve`, LE-019) lê de
/// sockets não-bloqueantes e não pode ficar à espera dentro do analisador. O estado que o
/// `ConnReader` guardava em variáveis locais (o cabeçalho já analisado, o início do pedido)
/// vive aqui entre chamadas. O `ConnReader` passa a usá-lo por baixo: há uma só lógica de
/// protocolo para os dois servidores.
///
/// [`feed`]: RequestParser::feed
/// [`next`]: RequestParser::next
pub struct RequestParser {
    buf: Vec<u8>,
    limits: ServerLimits,
    /// O cabeçalho do pedido em curso, já validado: (pedido, fim do head, tamanho do corpo).
    head: Option<(ServerRequest, usize, usize)>,
    /// Quando chegou o primeiro byte do pedido em curso (para o prazo anti slow-loris).
    started: Option<Instant>,
    /// O cliente pediu `Expect: 100-continue` e ainda não lhe respondemos.
    continue_pending: bool,
}

impl RequestParser {
    pub fn new(limits: ServerLimits) -> Self {
        RequestParser { buf: Vec::new(), limits, head: None, started: None, continue_pending: false }
    }

    /// Junta bytes recebidos. O primeiro byte de um pedido marca o início do seu prazo.
    pub fn feed(&mut self, data: &[u8], now: Instant) {
        if data.is_empty() {
            return;
        }
        if self.buf.is_empty() && self.head.is_none() {
            self.started = Some(now);
        }
        self.buf.extend_from_slice(data);
    }

    /// Sem bytes pendentes: a ligação está ENTRE pedidos (fechar aqui é o fim normal).
    pub fn is_idle(&self) -> bool {
        self.buf.is_empty() && self.head.is_none()
    }

    /// O prazo do pedido em curso, se houver um.
    pub fn deadline(&self) -> Option<Instant> {
        self.started.map(|t| t + self.limits.request_deadline)
    }

    /// `true` uma só vez, quando é altura de escrever `HTTP/1.1 100 Continue` (o cliente espera
    /// por ele antes de mandar o corpo; o `curl` fá-lo para corpos > 1 MiB).
    pub fn take_continue(&mut self) -> bool {
        std::mem::take(&mut self.continue_pending)
    }

    /// O próximo pedido completo, `Ok(None)` se ainda faltam bytes, ou a recusa. Depois de uma
    /// recusa, a ligação deve fechar: o estado do analisador já não é fiável.
    pub fn next(&mut self, now: Instant) -> Result<Option<ServerRequest>, Reject> {
        if self.started.is_none() && !self.buf.is_empty() {
            self.started = Some(now);
        }
        if self.head.is_none() {
            if let Some(end) = find_head_end(&self.buf) {
                if end > self.limits.max_head_bytes {
                    return Err(reject(431, "request header fields too large"));
                }
                let req = parse_head(&self.buf[..end])?;
                let len = body_len(&req, &self.limits)?;
                let continue_wanted =
                    req.header("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue"));
                if continue_wanted && req.version == "HTTP/1.1" && len > 0 && self.buf.len() < end + 4 + len {
                    self.continue_pending = true;
                }
                self.head = Some((req, end, len));
            // Os últimos 3 bytes podem ser o princípio do `\r\n\r\n`, que não conta para o limite.
            } else if self.buf.len().saturating_sub(3) > self.limits.max_head_bytes {
                return Err(reject(431, "request header fields too large"));
            }
        }
        if let Some((_, end, len)) = &self.head {
            let total = end + 4 + len;
            if self.buf.len() >= total {
                let (mut req, end, _) = self.head.take().unwrap_or_else(|| unreachable!("head is Some"));
                req.body = self.buf[end + 4..total].to_vec();
                self.buf.drain(..total);
                self.continue_pending = false;
                // Bytes de um pedido seguinte (pipelining): o prazo dele começa na PRÓXIMA chamada,
                // não agora, para o tempo do handler não contar contra o pedido seguinte.
                self.started = None;
                return Ok(Some(req));
            }
        }
        if let Some(d) = self.deadline() {
            if now > d {
                return Err(reject(408, "request timeout"));
            }
        }
        Ok(None)
    }
}

/// Lê pedidos sucessivos de uma ligação BLOQUEANTE, guardando os bytes que sobram de um pedido
/// para o seguinte (pipelining: um cliente pode mandar dois pedidos no mesmo segmento TCP).
/// É o [`RequestParser`] mais o ciclo de leitura do socket.
pub struct ConnReader {
    parser: RequestParser,
}

impl ConnReader {
    pub fn new(limits: ServerLimits) -> Self {
        ConnReader { parser: RequestParser::new(limits) }
    }

    /// Lê o próximo pedido. O stream deve ter um read timeout: um timeout com o buffer vazio
    /// é inactividade entre pedidos (`Closed`); a meio de um pedido é `408`.
    /// Escreve `100 Continue` quando o cliente o pede (o `curl` fá-lo para corpos > 1 MiB e
    /// esperaria 1 s em vão).
    pub fn next<S: Read + Write>(&mut self, stream: &mut S) -> Result<Next, Reject> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if let Some(req) = self.parser.next(Instant::now())? {
                return Ok(Next::Request(req));
            }
            if self.parser.take_continue() {
                stream
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .map_err(|e| reject(400, format!("write failed: {e}")))?;
            }
            match stream.read(&mut chunk) {
                Ok(0) => {
                    return if self.parser.is_idle() {
                        Ok(Next::Closed)
                    } else {
                        Err(reject(400, "connection closed mid-request"))
                    };
                }
                Ok(n) => self.parser.feed(&chunk[..n], Instant::now()),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    return if self.parser.is_idle() { Ok(Next::Closed) } else { Err(reject(408, "request timeout")) };
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Ok(Next::Closed), // reset pelo cliente: nada a quem responder
            }
        }
    }
}

fn find_head_end(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|w| w == b"\r\n\r\n")
}

/// `tchar` da RFC 9110 §5.6.2 — o que pode aparecer num nome de cabeçalho ou método.
fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
}

fn parse_head(raw: &[u8]) -> Result<ServerRequest, Reject> {
    let text = std::str::from_utf8(raw).map_err(|_| reject(400, "request head is not valid UTF-8"))?;
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let parts: Vec<&str> = line.split(' ').collect();
    let [method, target, version] = parts[..] else {
        return Err(reject(400, "malformed request line"));
    };
    if !is_token(method) {
        return Err(reject(400, "malformed method"));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(reject(505, "HTTP version not supported (use HTTP/1.1)"));
    }
    if !target.starts_with('/') && target != "*" {
        return Err(reject(400, "request target must be an absolute path"));
    }
    if target.bytes().any(|c| c <= b' ' || c == 0x7f) {
        return Err(reject(400, "malformed request target"));
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = Vec::new();
    for l in lines {
        // Linhas dobradas (obs-fold) são obsoletas e um vector de smuggling: recusa.
        if l.starts_with(' ') || l.starts_with('\t') {
            return Err(reject(400, "obsolete header line folding"));
        }
        let Some((k, v)) = l.split_once(':') else {
            return Err(reject(400, "malformed header line"));
        };
        if !is_token(k) {
            return Err(reject(400, "malformed header name"));
        }
        // As linhas separam-se por CRLF. Um CR ou LF solto fica no valor, e outro servidor no caminho
        // podia lê-lo como o fim da linha (request smuggling, RFC 9110 §5.5).
        if v.contains(['\r', '\n', '\0']) {
            return Err(reject(400, "CR, LF or NUL in a header value"));
        }
        headers.push((k.to_ascii_lowercase(), v.trim_matches([' ', '\t']).to_string()));
    }
    Ok(ServerRequest { method: method.to_string(), path, query, version: version.to_string(), headers, body: Vec::new() })
}

fn body_len(req: &ServerRequest, limits: &ServerLimits) -> Result<usize, Reject> {
    if req.headers.iter().any(|(k, _)| k == "transfer-encoding") {
        return Err(reject(501, "Transfer-Encoding in requests is not supported (send Content-Length)"));
    }
    let lens: Vec<&str> = req.headers.iter().filter(|(k, _)| k == "content-length").map(|(_, v)| v.as_str()).collect();
    let Some(first) = lens.first() else { return Ok(0) };
    if lens.iter().any(|v| v != first) {
        return Err(reject(400, "conflicting Content-Length headers"));
    }
    if first.is_empty() || !first.bytes().all(|c| c.is_ascii_digit()) {
        return Err(reject(400, "invalid Content-Length"));
    }
    let n: usize = first.parse().map_err(|_| reject(413, "request body too large"))?;
    if n > limits.max_body_bytes {
        return Err(reject(413, format!("request body too large (limit {} bytes)", limits.max_body_bytes)));
    }
    Ok(n)
}

/// Descodifica uma query `a=1&b=x%20y` → `[("a","1"), ("b","x y")]`. Uma sequência `%` inválida
/// fica literal (nunca se perde informação); bytes que não formam UTF-8 viram `U+FFFD`.
pub fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

/// Descodificação `application/x-www-form-urlencoded` (`+` → espaço, `%XX` → byte).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push(h * 16 + l);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// A reason-phrase de um estado (opcional na RFC 9112; vazia quando desconhecida).
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// Cabeçalhos que o servidor gere e que o handler não pode definir (definir `Content-Length`
/// à mão é a receita clássica para respostas truncadas ou smuggling).
const RESERVED: [&str; 4] = ["content-length", "transfer-encoding", "connection", "date"];

/// Valida um cabeçalho de resposta vindo do handler.
pub fn check_response_header(name: &str, value: &str) -> Result<(), String> {
    if !is_token(name) {
        return Err(format!("invalid response header name {name:?}"));
    }
    if RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(format!("response header `{name}` is set by the server and cannot be set by the handler"));
    }
    if value.bytes().any(|c| c == b'\r' || c == b'\n' || c == 0) {
        return Err(format!("response header `{name}` contains CR, LF or NUL (header injection)"));
    }
    Ok(())
}

/// Data HTTP (IMF-fixdate, RFC 9110 §5.6.7) de um instante UNIX: `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn http_date(unix: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (y, mo, d, h, mi, s, wd) = crate::time::civil(unix);
    format!("{}, {d:02} {} {y:04} {h:02}:{mi:02}:{s:02} GMT", DAYS[wd as usize], MONTHS[(mo - 1) as usize])
}

/// Serializa uma resposta. `headers` já validados com [`check_response_header`]. Gere
/// `Content-Length`, `Connection` e `Date`; não envia corpo em `HEAD`, `204` e `304`.
pub fn encode_response(
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    head_only: bool,
    keep_alive: bool,
    unix_now: i64,
) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} {}\r\n", reason_phrase(status)).into_bytes();
    let mut put = |k: &str, v: &str| {
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    };
    put("Date", &http_date(unix_now));
    for (k, v) in headers {
        put(k, v);
    }
    let bodyless = status == 204 || status == 304 || (100..200).contains(&status);
    if !bodyless {
        put("Content-Length", &body.len().to_string());
    }
    put("Connection", if keep_alive { "keep-alive" } else { "close" });
    out.extend_from_slice(b"\r\n");
    if !bodyless && !head_only {
        out.extend_from_slice(body);
    }
    out
}

/// A resposta a um pedido recusado ([`Reject`]): texto simples, e a ligação fecha sempre
/// (depois de um pedido malformado não se sabe onde começa o próximo).
pub fn encode_reject(r: &Reject, unix_now: i64) -> Vec<u8> {
    let h = [("Content-Type".to_string(), "text/plain; charset=utf-8".to_string())];
    encode_response(r.status, &h, r.reason.as_bytes(), false, false, unix_now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_steps(raw: &[u8], step: usize, limits: ServerLimits) -> Result<Option<ServerRequest>, Reject> {
        let now = Instant::now();
        let mut parser = RequestParser::new(limits);
        for part in raw.chunks(step) {
            parser.feed(part, now);
            if let Some(r) = parser.next(now)? {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    /// Um cabeçalho com o tamanho máximo certo é aceite, venha o CRLF CRLF numa leitura ou em duas.
    #[test]
    fn limite_do_cabecalho_nao_depende_do_corte_das_leituras() {
        let raw = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";
        let limits = |max| ServerLimits { max_head_bytes: max, ..ServerLimits::default() };
        for step in 1..=raw.len() {
            assert!(read_steps(raw, step, limits(raw.len() - 4)).unwrap().is_some(), "leituras de {step}");
            assert_eq!(read_steps(raw, step, limits(raw.len() - 5)).unwrap_err().status, 431, "leituras de {step}");
        }
    }

    /// Um CR, LF ou NUL solto dentro de um valor é recusado (RFC 9110 §5.5): outro servidor à frente
    /// deste podia ler ali um segundo cabeçalho.
    #[test]
    fn cr_lf_ou_nul_num_cabecalho_sao_recusados() {
        for bad in ["a\nContent-Length: 5", "a\rb", "a\0b"] {
            let raw = format!("GET / HTTP/1.1\r\nX: {bad}\r\n\r\n");
            assert_eq!(read_steps(raw.as_bytes(), 1000, ServerLimits::default()).unwrap_err().status, 400, "{bad:?}");
        }
    }

    /// Um "socket" de teste: lê de `input` aos bocados de `step` bytes, guarda o que se escreve.
    struct Fake {
        input: Vec<u8>,
        pos: usize,
        step: usize,
        written: Vec<u8>,
        timeout_at_end: bool,
    }
    impl Fake {
        fn new(input: &[u8], step: usize) -> Self {
            Fake { input: input.to_vec(), pos: 0, step, written: Vec::new(), timeout_at_end: false }
        }
    }
    impl Read for Fake {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.input.len() && self.timeout_at_end {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "timeout"));
            }
            let n = self.step.min(buf.len()).min(self.input.len() - self.pos);
            buf[..n].copy_from_slice(&self.input[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn one(raw: &[u8]) -> Result<Next, Reject> {
        ConnReader::new(ServerLimits::default()).next(&mut Fake::new(raw, 7))
    }

    #[test]
    fn pedido_completo_com_query_e_cabecalhos() {
        let raw = "POST /api/x?a=1&b=x%20y+z HTTP/1.1\r\nHost: h\r\nX-Token:  abc \r\nContent-Length: 4\r\n\r\nolá";
        let Ok(Next::Request(r)) = one(raw.as_bytes()) else { panic!("sem pedido") };
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, "/api/x");
        assert_eq!(r.query, "a=1&b=x%20y+z");
        assert_eq!(r.query_pairs(), vec![("a".into(), "1".into()), ("b".into(), "x y z".into())]);
        assert_eq!(r.header("x-token").as_deref(), Some("abc"));
        assert_eq!(r.body, "olá".as_bytes());
    }

    #[test]
    fn keep_alive_e_pipelining() {
        let raw = b"GET /a HTTP/1.1\r\nHost: h\r\n\r\nGET /b HTTP/1.1\r\nConnection: close\r\n\r\n";
        let mut s = Fake::new(raw, raw.len()); // os dois pedidos chegam no MESMO read
        let mut rd = ConnReader::new(ServerLimits::default());
        let Ok(Next::Request(a)) = rd.next(&mut s) else { panic!() };
        let Ok(Next::Request(b)) = rd.next(&mut s) else { panic!() };
        assert_eq!((a.path.as_str(), a.keep_alive()), ("/a", true));
        assert_eq!((b.path.as_str(), b.keep_alive()), ("/b", false));
        assert_eq!(rd.next(&mut s), Ok(Next::Closed));
    }

    #[test]
    fn http10_fecha_por_omissao() {
        let Ok(Next::Request(r)) = one(b"GET / HTTP/1.0\r\n\r\n") else { panic!() };
        assert!(!r.keep_alive());
        let Ok(Next::Request(r)) = one(b"GET / HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n") else { panic!() };
        assert!(r.keep_alive());
    }

    #[test]
    fn corpo_partido_em_segmentos() {
        let mut raw = b"PUT /f HTTP/1.1\r\nContent-Length: 50000\r\n\r\n".to_vec();
        raw.extend(std::iter::repeat_n(b'z', 50_000));
        let Ok(Next::Request(r)) = ConnReader::new(ServerLimits::default()).next(&mut Fake::new(&raw, 1000)) else {
            panic!()
        };
        assert_eq!(r.body.len(), 50_000);
    }

    #[test]
    fn expect_100_continue() {
        let raw = b"POST / HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\nok";
        let mut s = Fake::new(raw, 60); // os 60 bytes do head chegam antes do corpo
        let Ok(Next::Request(r)) = ConnReader::new(ServerLimits::default()).next(&mut s) else { panic!() };
        assert_eq!(r.body, b"ok");
        assert!(s.written.starts_with(b"HTTP/1.1 100 Continue\r\n\r\n"));
    }

    #[test]
    fn recusas() {
        let st = |raw: &[u8]| one(raw).unwrap_err().status;
        assert_eq!(st(b"GET / HTTP/2.0\r\n\r\n"), 505);
        assert_eq!(st(b"GET /\r\n\r\n"), 400);
        assert_eq!(st(b"GET http://x/ HTTP/1.1\r\n\r\n"), 400);
        assert_eq!(st(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"), 501);
        assert_eq!(st(b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab"), 400);
        assert_eq!(st(b"POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n"), 400);
        assert_eq!(st(b"POST / HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n"), 413);
        assert_eq!(st(b"GET / HTTP/1.1\r\nX: a\r\n b\r\n\r\n"), 400);
        assert_eq!(st(b"GET / HTTP/1.1\r\nX Y: a\r\n\r\n"), 400);
        assert_eq!(st(b"GET / HTTP/1.1\r\nHost: h\r\n"), 400); // fechou a meio
        let mut big = b"GET / HTTP/1.1\r\nX: ".to_vec();
        big.extend(std::iter::repeat_n(b'a', 70_000));
        assert_eq!(st(&big), 431);
    }

    #[test]
    fn inactividade_entre_pedidos_e_fim_normal() {
        let mut s = Fake::new(b"", 1);
        s.timeout_at_end = true;
        assert_eq!(ConnReader::new(ServerLimits::default()).next(&mut s), Ok(Next::Closed));
        let mut s = Fake::new(b"GET / HT", 100);
        s.timeout_at_end = true;
        assert_eq!(ConnReader::new(ServerLimits::default()).next(&mut s).unwrap_err().status, 408);
    }

    #[test]
    fn query_percent_invalido_fica_literal() {
        assert_eq!(parse_query("a=%zz&b=%4&c=100%25"), vec![
            ("a".into(), "%zz".into()),
            ("b".into(), "%4".into()),
            ("c".into(), "100%".into())
        ]);
        assert_eq!(percent_decode("%C3%A1"), "á");
        assert_eq!(percent_decode("%"), "%");
    }

    #[test]
    fn cabecalhos_de_resposta_validados() {
        assert!(check_response_header("Content-Type", "application/json").is_ok());
        assert!(check_response_header("X-A", "1\r\nSet-Cookie: x").is_err());
        assert!(check_response_header("Content-Length", "3").is_err());
        assert!(check_response_header("bad name", "x").is_err());
    }

    #[test]
    fn resposta_serializada() {
        let h = vec![("Content-Type".to_string(), "application/json".to_string())];
        let out = String::from_utf8(encode_response(201, &h, b"{}", false, true, 784111777)).unwrap();
        assert!(out.starts_with("HTTP/1.1 201 Created\r\nDate: Sun, 06 Nov 1994 08:49:37 GMT\r\n"), "{out}");
        assert!(out.contains("Content-Type: application/json\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n{}"));
        // HEAD: Content-Length do corpo que SERIA enviado, mas sem o corpo.
        let head = String::from_utf8(encode_response(200, &[], b"abc", true, false, 0)).unwrap();
        assert!(head.contains("Content-Length: 3\r\n") && head.ends_with("Connection: close\r\n\r\n"));
        // 204: nem corpo nem Content-Length.
        let nc = String::from_utf8(encode_response(204, &[], b"x", false, true, 0)).unwrap();
        assert!(!nc.contains("Content-Length") && nc.ends_with("\r\n\r\n"));
    }

    fn limites() -> ServerLimits {
        ServerLimits { max_head_bytes: 1024, max_body_bytes: 64, request_deadline: Duration::from_secs(5) }
    }

    #[test]
    fn analisador_byte_a_byte() {
        let raw = b"POST /x?a=1 HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\n\r\nabc";
        let mut p = RequestParser::new(limites());
        let t = Instant::now();
        for (k, b) in raw.iter().enumerate() {
            assert_eq!(p.next(t).unwrap(), None, "pedido completo cedo de mais, no byte {k}");
            p.feed(&[*b], t);
        }
        let r = p.next(t).unwrap().expect("pedido completo");
        assert_eq!((r.method.as_str(), r.path.as_str(), r.query.as_str(), r.body.as_slice()), ("POST", "/x", "a=1", &b"abc"[..]));
        assert!(p.is_idle() && p.deadline().is_none());
    }

    #[test]
    fn analisador_pipelining() {
        let mut p = RequestParser::new(limites());
        let t = Instant::now();
        p.feed(b"GET /a HTTP/1.1\r\n\r\nGET /b HTTP/1.1\r\n\r\nGET /c", t);
        assert_eq!(p.next(t).unwrap().unwrap().path, "/a");
        assert_eq!(p.next(t).unwrap().unwrap().path, "/b");
        assert_eq!(p.next(t).unwrap(), None);
        assert!(!p.is_idle());
        p.feed(b" HTTP/1.1\r\n\r\n", t);
        assert_eq!(p.next(t).unwrap().unwrap().path, "/c");
    }

    #[test]
    fn analisador_prazo_conta_do_primeiro_byte() {
        let mut p = RequestParser::new(limites());
        let t0 = Instant::now();
        p.feed(b"GET / HTTP/1.1\r\n", t0);
        assert_eq!(p.next(t0 + Duration::from_secs(4)).unwrap(), None);
        assert_eq!(p.next(t0 + Duration::from_secs(6)).unwrap_err().status, 408);
        // Um pedido em pipelining não herda o tempo do anterior: o prazo começa no next().
        let mut p = RequestParser::new(limites());
        p.feed(b"GET /a HTTP/1.1\r\n\r\nGET /b", t0);
        assert!(p.next(t0).unwrap().is_some());
        let tarde = t0 + Duration::from_secs(60); // o handler demorou
        assert_eq!(p.next(tarde).unwrap(), None);
        assert_eq!(p.deadline(), Some(tarde + Duration::from_secs(5)));
    }

    #[test]
    fn analisador_100_continue_uma_vez() {
        let mut p = RequestParser::new(limites());
        let t = Instant::now();
        p.feed(b"PUT /u HTTP/1.1\r\nContent-Length: 4\r\nExpect: 100-continue\r\n\r\n", t);
        assert_eq!(p.next(t).unwrap(), None);
        assert!(p.take_continue());
        assert!(!p.take_continue());
        p.feed(b"dado", t);
        assert_eq!(p.next(t).unwrap().unwrap().body, b"dado");
    }

    #[test]
    fn analisador_recusas() {
        let t = Instant::now();
        let mut p = RequestParser::new(limites());
        p.feed(&vec![b'a'; 2000], t);
        assert_eq!(p.next(t).unwrap_err().status, 431);
        let mut p = RequestParser::new(limites());
        p.feed(b"POST / HTTP/1.1\r\nContent-Length: 999\r\n\r\n", t);
        assert_eq!(p.next(t).unwrap_err().status, 413);
        let mut p = RequestParser::new(limites());
        p.feed(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n", t);
        assert_eq!(p.next(t).unwrap_err().status, 501);
    }

}
