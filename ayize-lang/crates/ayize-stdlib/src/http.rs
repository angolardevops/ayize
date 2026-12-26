//! Servidor HTTP/1.1 mínimo (sem dependências) — a base do serving de LLM.
//!
//! Separa o que é puro (parsing/serialização/routing — testável sem sockets) do
//! loop de socket (`serve`/`serve_once`). É a fundação do endpoint compatível com
//! a OpenAI (ver `serve.rs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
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
            201 => "Created",
            204 => "No Content",
            301 => "Moved Permanently",
            302 => "Found",
            304 => "Not Modified",
            401 => "Unauthorized",
            403 => "Forbidden",
            405 => "Method Not Allowed",
            408 => "Request Timeout",
            409 => "Conflict",
            413 => "Content Too Large",
            422 => "Unprocessable Content",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            503 => "Service Unavailable",
            _ => "", // a reason-phrase é opcional (RFC 9112); nunca "OK" num erro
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
    // O path e o host vão literais para a linha de pedido e o `Host:` — um CR/LF ou
    // espaço injectaria cabeçalhos/pedidos (request smuggling). Recusa.
    if rest.chars().any(|c| c.is_control() || c == ' ') {
        return Err(err(Code::E0564, "URL must not contain spaces or control characters (percent-encode them)"));
    }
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
/// `Transfer-Encoding: chunked` (antes era devolvido em bruto, corrompendo o corpo). O
/// corpo vem em BYTES: uma conversão para texto com perdas estragava ficheiros binários
/// (imagens, protobuf, gzip) sem erro nenhum.
pub fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    parse_response_full(raw).map(|(status, _, body)| (status, body))
}

/// `(status, cabeçalhos, corpo em bytes)` de uma resposta HTTP.
pub type FullResponse = (u16, Vec<(String, String)>, Vec<u8>);

/// Como `parse_response`, mas devolve também os **cabeçalhos** da resposta
/// `(status, headers, corpo)`. Nomes de cabeçalho preservados como vêm.
pub fn parse_response_full(raw: &[u8]) -> Result<FullResponse, String> {
    parse_response_full_for(raw, false)
}

/// [`parse_response_full`] sabendo se a resposta não pode ter corpo pelo método (`HEAD`):
/// aí, e nos status 1xx/204/304, o `Content-Length` descreve o corpo que um `GET` teria e não
/// é um corpo em falta (RFC 9110 §6.4.1).
fn parse_response_full_for(raw: &[u8], no_body_method: bool) -> Result<FullResponse, String> {
    let mut rest = raw;
    let (head_b, body_b) = loop {
        if rest.is_empty() {
            return Err(err(Code::E0564, "empty HTTP response"));
        }
        let Some(p) = rest.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Err(err(Code::E0564, "truncated HTTP response headers"));
        };
        let (head, after) = (&rest[..p], &rest[p + 4..]);
        if !is_interim(head) {
            break (head, after);
        }
        rest = after;
    };
    let head = String::from_utf8_lossy(head_b);
    let mut lines = head.lines();
    let status_line = lines.next().ok_or("empty HTTP response")?;
    let code = status_line.split_whitespace().nth(1).ok_or("malformed status line")?.parse::<u16>().map_err(|_| "invalid status code".to_string())?;
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))).collect();
    let chunked = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked"));
    let body = if no_body_method || (100..200).contains(&code) || code == 204 || code == 304 {
        Vec::new()
    } else if chunked {
        decode_chunked(body_b)?
    } else {
        body_b[..check_content_length(&head, body_b)?].to_vec()
    };
    Ok((code, headers, body))
}

/// Uma resposta intermédia (`100 Continue`, `103 Early Hints`): vem antes da resposta a sério, e
/// o cliente salta-a (RFC 9110 §15.2). O `101` não: muda de protocolo, e nada HTTP vem a seguir.
fn is_interim(head: &[u8]) -> bool {
    let line = head.split(|&b| b == b'\n').next().unwrap_or_default();
    let code = String::from_utf8_lossy(line).split_whitespace().nth(1).and_then(|c| c.parse::<u16>().ok());
    code.is_some_and(|c| (100..200).contains(&c) && c != 101)
}

/// O tamanho de um chunk, da sua linha `<hex>[;extensões]`. Só dígitos: o `from_str_radix` aceita
/// também um `+`, que outro programa no caminho pode ler de outra maneira.
fn chunk_size(line: &[u8]) -> Result<usize, String> {
    let line = std::str::from_utf8(line).map_err(|_| "chunked: bad size line")?;
    let hex = line.split(';').next().unwrap_or("").trim();
    let digits = hex.bytes().all(|c| c.is_ascii_hexdigit());
    usize::from_str_radix(hex, 16).ok().filter(|_| digits).ok_or_else(|| format!("chunked: bad size `{hex}`"))
}

/// O valor de um `Content-Length`: só dígitos (RFC 9110 §8.6).
fn content_length(v: &str) -> Result<usize, String> {
    let digits = v.bytes().all(|c| c.is_ascii_digit());
    v.parse().ok().filter(|_| digits).ok_or_else(|| err(Code::E0564, "invalid Content-Length"))
}

/// Descodifica um corpo `Transfer-Encoding: chunked`: sequência de
/// `<tamanho-hex>\r\n<dados>\r\n`, terminada por um chunk de tamanho 0.
fn decode_chunked(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let nl = b.windows(2).position(|w| w == b"\r\n").ok_or("chunked: missing size CRLF")?;
        let size = chunk_size(&b[..nl])?;
        b = &b[nl + 2..];
        if size == 0 {
            break;
        }
        if b.len() < size {
            return Err("chunked: truncated chunk data".to_string());
        }
        out.extend_from_slice(&b[..size]);
        b = b[size..].strip_prefix(b"\r\n").ok_or("chunked: missing CRLF after chunk data")?;
    }
    Ok(out)
}

/// `GET url` com defesa SSRF + timeouts + limite de corpo (defaults de `netsec`).
pub fn get(url: &str, limits: &crate::netsec::Limits) -> Result<(u16, Vec<u8>), String> {
    request("GET", url, None, limits)
}

/// `POST url` com `body` (e `content_type`), seguro por omissão.
pub fn post(url: &str, content_type: &str, body: &[u8], limits: &crate::netsec::Limits) -> Result<(u16, Vec<u8>), String> {
    request("POST", url, Some((content_type, body)), limits)
}

/// Algo sobre que se lê e escreve — abstrai o socket simples (`http`) do túnel
/// TLS (`https`), para o caminho do pedido ser o mesmo.
trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

/// A configuração TLS do cliente, com as raízes do trust store do SO. Carregada UMA vez por
/// processo: ler o trust store custa ≈ 80–100 ms (medido no macOS), e fazê-lo a cada pedido
/// dobrava o tempo de um `http.get` HTTPS. Um certificado instalado no SO com o programa já a
/// correr só conta a partir do próximo arranque.
fn client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            // Garante um provider de cripto instalado (idempotente).
            let _ = crate::tls::provider().install_default();
            let mut roots = rustls::RootCertStore::empty();
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
            Ok(Arc::new(crate::tls::client_builder()?.with_root_certificates(roots).with_no_client_auth()))
        })
        .clone()
}

/// Estabelece o túnel TLS sobre um TCP já ligado, validando o certificado do
/// servidor contra o trust store do SO (rustls — a única dep de terceiros).
fn tls_wrap(tcp: SharedTcp, host: &str) -> Result<rustls::StreamOwned<rustls::ClientConnection, SharedTcp>, String> {
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| format!("invalid TLS server name: {host}"))?;
    let conn = rustls::ClientConnection::new(client_config()?, server_name).map_err(|e| format!("TLS setup failed: {e}"))?;
    Ok(rustls::StreamOwned::new(conn, tcp))
}

fn request(
    method: &str,
    url: &str,
    body: Option<(&str, &[u8])>,
    limits: &crate::netsec::Limits,
) -> Result<(u16, Vec<u8>), String> {
    let headers: Vec<(String, String)> = match body {
        Some((ct, _)) => vec![("Content-Type".to_string(), ct.to_string())],
        None => Vec::new(),
    };
    let (status, _h, b) = request_full(method, url, &headers, body.map(|(_, b)| b), limits)?;
    Ok((status, b))
}

/// O socket TCP de uma ligação, partilhado entre o stream que lê e quem lhe mexe nos timeouts.
/// É o MESMO socket, e não um `try_clone`: em Windows o timeout de leitura fica no descritor
/// onde se pôs, e mudá-lo num clone não chegava ao stream — o prazo do `ctx` era ignorado.
#[derive(Clone)]
struct SharedTcp(Arc<std::net::TcpStream>);

impl Read for SharedTcp {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Write for SharedTcp {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buf)
    }
    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
        (&*self.0).write_vectored(bufs)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// Uma ligação do cliente: o stream (em claro ou TLS) e o socket TCP por baixo, para mexer
/// nos timeouts (que são do socket, e valem para os dois). `peer` é o IP onde
/// ligou: o pool volta a passá-lo pela regra do SSRF antes de cada reutilização.
struct Conn {
    stream: Box<dyn ReadWrite + Send>,
    tcp: Arc<std::net::TcpStream>,
    peer: Option<std::net::IpAddr>,
}

impl Conn {
    /// Uma leitura, a respeitar o `ctx` dos `limits` (prazo e cancelamento) e o timeout de
    /// leitura de sempre.
    fn read(&mut self, buf: &mut [u8], limits: &crate::netsec::Limits) -> Result<usize, String> {
        let base = Some(std::time::Duration::from_millis(limits.read_timeout_ms));
        let tcp = &self.tcp;
        let stream = &mut self.stream;
        crate::net::with_ctx(limits.ctx.as_ref(), base, &|t| tcp.set_read_timeout(t), || stream.read(buf)).map_err(|e| e.to_string())
    }
}

/// Liga-se ao `url` (SSRF-guard + timeouts + TLS validado p/ https) e devolve a ligação
/// pronta a escrever, com o host e o caminho.
fn connect(url: &str, limits: &crate::netsec::Limits) -> Result<(Conn, String, String), String> {
    let (tls, host, port, path) = parse_url(url)?;
    Ok((dial(tls, &host, port, limits)?, host, path))
}

/// Uma ligação nova a `host:port` (SSRF-guard + timeouts + TLS validado se `tls`).
fn dial(tls: bool, host: &str, port: u16, limits: &crate::netsec::Limits) -> Result<Conn, String> {
    let tcp = crate::netsec::dial_guarded(&format!("{host}:{port}"), limits).map_err(|e| e.to_string())?;
    // Sem Nagle: no fim do handshake TLS o cliente escreve duas coisas pequenas seguidas (o
    // `Finished` e o pedido), e com Nagle a segunda esperava pelo ACK da primeira — medido:
    // ≈ 110 ms a mais por ligação HTTPS nova (como no Go, um cliente HTTP liga-o sempre).
    let _ = tcp.set_nodelay(true);
    let peer = tcp.peer_addr().ok().map(|a| a.ip());
    let tcp = Arc::new(tcp);
    let shared = SharedTcp(tcp.clone());
    let stream: Box<dyn ReadWrite + Send> = if tls { Box::new(tls_wrap(shared, host)?) } else { Box::new(shared) };
    Ok(Conn { stream, tcp, peer })
}

// ── pool de ligações keep-alive ──────────────────────────────────────────────
//
// PORQUÊ: sem reutilização, cada pedido HTTPS paga um TCP + um handshake TLS (≈ 2–3 RTT); um
// cliente que fala muitas vezes com a mesma API passava a maior parte do tempo a ligar-se. As
// ligações ficam num pool global, por (esquema, host, porta), e voltam a ser usadas por pedidos
// seguintes ao mesmo destino — como o `http.Transport` do Go.

/// Ligações paradas guardadas por destino.
const POOL_PER_HOST: usize = 4;
/// Uma ligação parada há mais do que isto é fechada (os servidores costumam fechar antes).
const POOL_IDLE: Duration = Duration::from_secs(30);
/// Destinos distintos no pool (um cliente que fala com muitos hosts não cresce sem limite).
const POOL_HOSTS: usize = 64;

type PoolKey = (bool, String, u16);

struct Idle {
    conn: Conn,
    since: Instant,
}

fn pool() -> &'static Mutex<HashMap<PoolKey, Vec<Idle>>> {
    static P: OnceLock<Mutex<HashMap<PoolKey, Vec<Idle>>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pool_lock() -> std::sync::MutexGuard<'static, HashMap<PoolKey, Vec<Idle>>> {
    pool().lock().unwrap_or_else(|e| e.into_inner())
}

/// A ligação parada ainda está boa? Uma espreitadela sem bloquear: nada para ler = viva; EOF
/// (o servidor fechou) ou bytes inesperados (um `close_notify`, lixo) = deita-se fora.
fn still_open(c: &Conn) -> bool {
    if c.tcp.set_nonblocking(true).is_err() {
        return false;
    }
    let mut b = [0u8; 1];
    let alive = matches!(c.tcp.peek(&mut b), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
    c.tcp.set_nonblocking(false).is_ok() && alive
}

/// Tira do pool uma ligação para `key` que estes `limits` podem usar: viva, não expirada e
/// permitida pela regra do SSRF (uma ligação a um IP interno, aberta com `allow_hosts`, não
/// serve um pedido sem essa excepção). As expiradas e as mortas fecham-se aqui.
fn pool_take(key: &PoolKey, limits: &crate::netsec::Limits) -> Option<Conn> {
    let mut g = pool_lock();
    let list = g.get_mut(key)?;
    list.retain(|i| i.since.elapsed() < POOL_IDLE);
    let allowed = |c: &Conn| c.peer.is_some_and(|ip| !crate::netsec::is_blocked_ip(ip) || limits.allows(&key.1, key.2));
    while let Some(pos) = list.iter().rposition(|i| allowed(&i.conn)) {
        let idle = list.remove(pos);
        if still_open(&idle.conn) {
            return Some(idle.conn);
        }
    }
    None
}

/// Devolve uma ligação ao pool (se houver lugar).
fn pool_put(key: PoolKey, conn: Conn) {
    let mut g = pool_lock();
    if !g.contains_key(&key) && g.len() >= POOL_HOSTS {
        g.retain(|_, l| {
            l.retain(|i| i.since.elapsed() < POOL_IDLE);
            !l.is_empty()
        });
        if g.len() >= POOL_HOSTS {
            return;
        }
    }
    let list = g.entry(key).or_default();
    if list.len() < POOL_PER_HOST {
        list.push(Idle { conn, since: Instant::now() });
    }
}



/// Constrói o texto do pedido. Cabeçalhos por omissão (`Host`/`Connection`/`User-Agent`)
/// podem ser sobrepostos pelos do utilizador (comparação *case-insensitive*); o
/// `Content-Length` é acrescentado se houver corpo e não vier nos cabeçalhos.
fn build_request(
    method: &str,
    host: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    keep_alive: bool,
) -> Result<Vec<u8>, String> {
    validate_request_parts(method, headers)?;
    let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !has("host") {
        req.push_str(&format!("Host: {host}\r\n"));
    }
    // HTTP/1.1 é keep-alive por omissão: só se diz quando a ligação NÃO fica.
    if !has("connection") && !keep_alive {
        req.push_str("Connection: close\r\n");
    }
    if !has("user-agent") {
        req.push_str("User-Agent: ayize\r\n");
    }
    if let Some(b) = body {
        if !has("content-length") {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut out = req.into_bytes();
    if let Some(b) = body {
        out.extend_from_slice(b);
    }
    Ok(out)
}

/// `token` do RFC 9110 (nomes de método e de cabeçalho).
fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Recusa método/cabeçalhos que permitiriam injectar linhas no pedido (CRLF injection):
/// um valor `"x\r\nX-Admin: 1"` vindo de input não-confiável acrescentava cabeçalhos.
fn validate_request_parts(method: &str, headers: &[(String, String)]) -> Result<(), String> {
    if !is_token(method) {
        return Err(err(Code::E0564, format!("invalid HTTP method `{}`", method.escape_debug())));
    }
    for (k, v) in headers {
        if !is_token(k) {
            return Err(err(Code::E0564, format!("invalid HTTP header name `{}`", k.escape_debug())));
        }
        if v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(err(Code::E0564, format!("HTTP header `{k}` value must not contain CR, LF or NUL")));
        }
    }
    Ok(())
}

/// Verifica que um corpo NÃO-chunked tem os bytes que o `Content-Length` promete: uma
/// ligação cortada a meio devolvia `Ok` com o corpo truncado (dados silenciosamente errados).
fn check_content_length(head: &str, body: &[u8]) -> Result<usize, String> {
    let mut declared: Option<usize> = None;
    for l in head.lines().skip(1) {
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                let n = content_length(v.trim())?;
                if declared.is_some_and(|d| d != n) {
                    return Err(format!("{}: conflicting Content-Length headers", Code::E0564.as_str()));
                }
                declared = Some(n);
            }
        }
    }
    match declared {
        Some(n) if body.len() < n => Err(format!(
            "{}: truncated HTTP response body ({} of {} bytes received)",
            Code::E0564.as_str(),
            body.len(),
            n
        )),
        Some(n) => Ok(n),
        None => Ok(body.len()),
    }
}

/// Pedido HTTP geral: método arbitrário, cabeçalhos personalizados, corpo opcional.
/// Devolve `(status, cabeçalhos da resposta, corpo)`. Mantém a defesa SSRF, timeouts,
/// TLS validado e tecto de corpo.
///
/// A ligação vem do pool quando há uma ao mesmo destino, e volta para lá quando a resposta
/// tem fim marcado (`Content-Length` ou `chunked`) e nenhum dos lados pediu
/// `Connection: close`. Uma ligação reutilizada que o servidor fechou entretanto sem o
/// sabermos é repetida UMA vez numa ligação nova — só se nada da resposta chegou e o método é
/// idempotente (como no Go: um `POST` não se repete às cegas).
pub fn request_full(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    limits: &crate::netsec::Limits,
) -> Result<FullResponse, String> {
    validate_request_parts(method, headers)?;
    let (tls, host, port, path) = parse_url(url)?;
    let key: PoolKey = (tls, host.to_ascii_lowercase(), port);
    let user_close = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("connection") && v.eq_ignore_ascii_case("close"));
    let idempotent = matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD" | "PUT" | "DELETE" | "OPTIONS" | "TRACE");
    let req = build_request(method, &host, &path, headers, body, !user_close)?;
    if let Some(c) = limits.ctx.as_ref().filter(|c| c.is_done()) {
        return Err(crate::net::ctx_error(c).to_string());
    }
    let mut reused = pool_take(&key, limits);
    loop {
        let was_reused = reused.is_some();
        let mut conn = match reused.take() {
            Some(c) => {
                let _ = c.tcp.set_write_timeout(Some(Duration::from_millis(limits.read_timeout_ms)));
                c
            }
            None => dial(tls, &host, port, limits)?,
        };
        if let Err(e) = conn.stream.write_all(&req).and_then(|()| conn.stream.flush()) {
            if was_reused {
                continue; // nada chegou ao servidor por esta ligação: tenta numa nova
            }
            return Err(e.to_string());
        }
        match read_response(&mut conn, method, limits) {
            Ok((resp, reusable)) => {
                if reusable && !user_close {
                    pool_put(key, conn);
                }
                return Ok(resp);
            }
            Err(ReadFail::Nothing(_)) if was_reused && idempotent => continue,
            Err(ReadFail::Nothing(e) | ReadFail::Other(e)) => return Err(e),
        }
    }
}

/// Uma leitura de resposta que falhou: `Nothing` se não chegou nenhum byte (numa ligação
/// reutilizada, é o sinal de que o servidor já a tinha fechado).
enum ReadFail {
    Nothing(String),
    Other(String),
}

/// Uma leitura: enche o buffer e diz quantos bytes vieram (0 = a ligação fechou). O protocolo lê
/// daqui e não do socket, para o fuzzing (`fuzz/`) lhe poder cortar os bytes em qualquer sítio.
type Source<'a> = dyn FnMut(&mut [u8]) -> Result<usize, String> + 'a;

/// Lê UMA resposta da ligação e pára assim que ela acaba (em vez de esperar que o servidor
/// feche): `(resposta, a ligação pode voltar ao pool)`.
fn read_response(conn: &mut Conn, method: &str, limits: &crate::netsec::Limits) -> Result<(FullResponse, bool), ReadFail> {
    read_response_from(&mut |b| conn.read(b, limits), method.eq_ignore_ascii_case("HEAD"), limits.max_body_bytes)
}

/// [`read_response`] sobre bytes, sem rede: só para o alvo de fuzzing `http_response`.
#[doc(hidden)]
pub fn fuzz_read_response(read: &mut Source, head: bool, max_body: usize) -> Result<(FullResponse, bool), String> {
    read_response_from(read, head, max_body).map_err(|e| match e {
        ReadFail::Nothing(e) | ReadFail::Other(e) => e,
    })
}

fn read_response_from(read: &mut Source, no_body_method: bool, max_body: usize) -> Result<(FullResponse, bool), ReadFail> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let mut frame = Framing::default();
    loop {
        let n = match read(&mut chunk) {
            Ok(n) => n,
            Err(e) if buf.is_empty() => return Err(ReadFail::Nothing(e)),
            Err(e) => return Err(ReadFail::Other(e)),
        };
        if n == 0 {
            if buf.is_empty() {
                return Err(ReadFail::Nothing("the server closed the connection without a response".into()));
            }
            // Fim pela ligação fechada (resposta sem tamanho, ou cortada): o parse decide.
            let resp = parse_response_full_for(&buf, no_body_method).map_err(ReadFail::Other)?;
            return Ok((resp, false));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > max_body {
            return Err(ReadFail::Other(format!(
                "{}: response exceeds max body size ({} bytes)",
                Code::E0564.as_str(),
                max_body
            )));
        }
        if let Some((end, reusable)) = frame.advance(&buf, no_body_method).map_err(ReadFail::Other)? {
            let resp = parse_response_full_for(&buf[..end], no_body_method).map_err(ReadFail::Other)?;
            // Bytes a mais depois do fim (o servidor mandou algo que não pedimos): não reutilizar.
            return Ok((resp, reusable && end == buf.len()));
        }
    }
}

/// Onde acaba a resposta que está a chegar, calculado aos poucos (sem voltar a percorrer o
/// que já se viu a cada leitura — um corpo grande em `chunked` era quadrático).
#[derive(Default)]
struct Framing {
    /// Fim dos cabeçalhos (a seguir ao `\r\n\r\n`), quando já se encontrou.
    body_start: Option<usize>,
    /// Onde começam os cabeçalhos: depois das respostas intermédias (1xx), se as houver.
    head_start: usize,
    /// Até onde já se procurou o fim dos cabeçalhos.
    scanned: usize,
    kind: Option<BodyKind>,
    /// A ligação pode ficar aberta depois desta resposta (HTTP/1.1 sem `Connection: close`).
    keep: bool,
}

enum BodyKind {
    /// Sem corpo (`HEAD`, 1xx, 204, 304).
    Empty,
    Length(usize),
    /// `chunked`: o próximo chunk começa em `next`.
    Chunked { next: usize },
    /// Sem tamanho: acaba quando o servidor fechar.
    UntilClose,
}

impl Framing {
    /// `Some((fim, reutilizável))` quando a resposta está completa em `buf`; `None` se falta.
    fn advance(&mut self, buf: &[u8], no_body_method: bool) -> Result<Option<(usize, bool)>, String> {
        let start = match self.body_start {
            Some(s) => s,
            None => loop {
                let from = self.scanned.saturating_sub(3).max(self.head_start);
                let Some(p) = buf[from..].windows(4).position(|w| w == b"\r\n\r\n") else {
                    self.scanned = buf.len();
                    return Ok(None);
                };
                let s = from + p + 4;
                if is_interim(&buf[self.head_start..s]) {
                    (self.head_start, self.scanned) = (s, s);
                    continue;
                }
                self.body_start = Some(s);
                self.head(&buf[self.head_start..s], no_body_method)?;
                break s;
            },
        };
        let keep = self.keep;
        match self.kind.as_mut() {
            Some(BodyKind::Empty) => Ok(Some((start, keep))),
            Some(BodyKind::Length(n)) => {
                let end = start.checked_add(*n).ok_or_else(|| err(Code::E0564, "invalid Content-Length"))?;
                Ok((buf.len() >= end).then_some((end, keep)))
            }
            Some(BodyKind::UntilClose) | None => Ok(None),
            Some(BodyKind::Chunked { next }) => loop {
                let rest = &buf[*next..];
                let Some(nl) = rest.windows(2).position(|w| w == b"\r\n") else { return Ok(None) };
                let size = chunk_size(&rest[..nl])?;
                let data = *next + nl + 2;
                if size == 0 {
                    // trailers opcionais e uma linha vazia
                    let tail = &buf[data..];
                    if tail.starts_with(b"\r\n") {
                        return Ok(Some((data + 2, keep)));
                    }
                    return Ok(tail.windows(4).position(|w| w == b"\r\n\r\n").map(|p| (data + p + 4, keep)));
                }
                // dados + CRLF. O tamanho vem do servidor: a soma sem verificação dava a volta, e
                // `next` podia recuar para este mesmo chunk (ciclo infinito).
                let after = data
                    .checked_add(size)
                    .and_then(|e| e.checked_add(2))
                    .ok_or("chunked: chunk size too large")?;
                if buf.len() < after {
                    return Ok(None);
                }
                if &buf[after - 2..after] != b"\r\n" {
                    return Err("chunked: missing CRLF after chunk data".to_string());
                }
                *next = after;
            },
        }
    }

    /// Lê dos cabeçalhos como a resposta acaba e se a ligação fica.
    fn head(&mut self, head: &[u8], no_body_method: bool) -> Result<(), String> {
        let text = String::from_utf8_lossy(head);
        let mut lines = text.lines();
        let status_line = lines.next().unwrap_or("");
        let code: u16 = status_line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let mut keep = status_line.starts_with("HTTP/1.1");
        let mut length = None;
        let mut chunked = false;
        for l in lines {
            let Some((k, v)) = l.split_once(':') else { continue };
            let (k, v) = (k.trim(), v.trim());
            if k.eq_ignore_ascii_case("connection") && v.to_ascii_lowercase().split(',').any(|t| t.trim() == "close") {
                keep = false;
            } else if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if k.eq_ignore_ascii_case("content-length") {
                let n = content_length(v)?;
                if length.is_some_and(|d| d != n) {
                    return Err(format!("{}: conflicting Content-Length headers", Code::E0564.as_str()));
                }
                length = Some(n);
            }
        }
        self.kind = Some(if no_body_method || (100..200).contains(&code) || code == 204 || code == 304 {
            BodyKind::Empty
        } else if chunked {
            BodyKind::Chunked { next: self.body_start.unwrap_or_default() }
        } else if let Some(n) = length {
            BodyKind::Length(n)
        } else {
            keep = false;
            BodyKind::UntilClose
        });
        self.keep = keep;
        Ok(())
    }
}

/// Faz **streaming SSE** (Server-Sent Events) de uma resposta: chama `on_event` por cada
/// evento (o texto agregado dos campos `data:`). `on_event` devolve `false` para parar
/// (ou pára em `[DONE]`/fecho da ligação). Devolve o status. É o caminho para consumir
/// respostas de APIs de LLMs em *stream*.
pub fn stream_sse(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    limits: &crate::netsec::Limits,
    on_event: &mut dyn FnMut(&str) -> Result<bool, String>,
) -> Result<u16, String> {
    let (mut conn, host, path) = connect(url, limits)?;
    // pede SSE explicitamente, salvo se o utilizador já o fez.
    let mut hdrs = headers.to_vec();
    if !hdrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
        hdrs.push(("Accept".to_string(), "text/event-stream".to_string()));
    }
    conn.stream.write_all(&build_request(method, &host, &path, &hdrs, body, false)?).map_err(|e| e.to_string())?;
    read_sse_from(&mut |b| conn.read(b, limits), limits.max_body_bytes, on_event)
}

/// A leitura do [`stream_sse`] sobre bytes, sem rede: só para o alvo de fuzzing `http_response`.
#[doc(hidden)]
pub fn fuzz_read_sse(read: &mut Source, max_body: usize, on_event: &mut dyn FnMut(&str) -> Result<bool, String>) -> Result<u16, String> {
    read_sse_from(read, max_body, on_event)
}

fn read_sse_from(read: &mut Source, max_body: usize, on_event: &mut dyn FnMut(&str) -> Result<bool, String>) -> Result<u16, String> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut head_end: Option<usize> = None;
    let mut status = 0u16;
    let mut chunked = false;
    let mut emitted = 0usize; // nº de eventos já entregues (re-parse incremental)
    loop {
        let n = read(&mut chunk)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > max_body {
            return Err(format!("{}: stream exceeds max body size ({} bytes)", Code::E0564.as_str(), max_body));
        }
        // assim que o cabeçalho fechar, lê status + transfer-encoding.
        while head_end.is_none() {
            let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") else { break };
            if is_interim(&raw[..p]) {
                raw.drain(..p + 4);
            } else {
                head_end = Some(p + 4);
                let head = String::from_utf8_lossy(&raw[..p]);
                status = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).unwrap_or(0);
                chunked = head.lines().any(|l| {
                    let l = l.to_ascii_lowercase();
                    l.starts_with("transfer-encoding:") && l.contains("chunked")
                });
            }
        }
        if let Some(he) = head_end {
            let body_bytes = &raw[he..];
            let decoded = if chunked { decode_chunked_available(body_bytes) } else { body_bytes.to_vec() };
            let text = String::from_utf8_lossy(&decoded);
            let events = parse_sse_events(&text);
            // entrega só os eventos novos.
            for ev in events.iter().skip(emitted) {
                emitted += 1;
                if ev == "[DONE]" {
                    return Ok(status);
                }
                if !on_event(ev)? {
                    return Ok(status);
                }
            }
        }
    }
    Ok(status)
}

/// Decodifica os chunks **completos** disponíveis de um corpo `chunked`, ignorando um
/// chunk parcial no fim (para streaming incremental). Pára no chunk de tamanho 0.
fn decode_chunked_available(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(nl) = b.windows(2).position(|w| w == b"\r\n") {
        let Ok(size) = chunk_size(&b[..nl]) else { break };
        if size == 0 {
            break;
        }
        let start = nl + 2;
        // `size` vem do servidor: `ffffffffffffffff` fazia `start + size` dar a volta e o
        // slice entrar em pânico (crash do cliente). `checked_add` → trata como incompleto.
        let end = match start.checked_add(size) {
            Some(e) if e <= b.len() => e,
            _ => break, // chunk ainda incompleto (ou tamanho impossível)
        };
        out.extend_from_slice(&b[start..end]);
        let Some(rest) = b[end..].strip_prefix(b"\r\n") else { break };
        b = rest;
    }
    out
}

/// Extrai os eventos SSE de um texto: cada evento é o texto dos campos `data:`
/// (várias linhas `data:` juntam-se com `\n`), separados por uma linha em branco.
fn parse_sse_events(text: &str) -> Vec<String> {
    let mut events = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    // Só linhas acabadas: o que está depois do último `\n` ainda pode estar a chegar.
    let complete = text.rfind('\n').map_or("", |end| &text[..end]);
    for line in complete.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !cur.is_empty() {
                events.push(cur.join("\n"));
                cur.clear();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            cur.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
        // outros campos (event:, id:, retry:) são ignorados nesta versão.
    }
    // NÃO inclui um evento final sem linha em branco a fechar (pode estar incompleto).
    events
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

    /// Lê `raw` como resposta, em leituras de `step` bytes.
    fn read_steps(mut raw: &[u8], step: usize) -> Result<(FullResponse, bool), String> {
        fuzz_read_response(
            &mut |b| {
                let n = step.min(raw.len()).min(b.len());
                b[..n].copy_from_slice(&raw[..n]);
                raw = &raw[n..];
                Ok(n)
            },
            false,
            1 << 20,
        )
    }

    /// Um evento `data:` de várias linhas não se parte quando a leitura acaba entre elas.
    #[test]
    fn sse_nao_depende_do_corte_das_leituras() {
        let raw = b"HTTP/1.1 200 OK\r\n\r\ndata: a\ndata: b\n\ndata: c\r\n\r\n";
        for step in 1..=raw.len() {
            let (mut rest, mut got) = (&raw[..], Vec::new());
            let status = fuzz_read_sse(
                &mut |b| {
                    let n = step.min(rest.len()).min(b.len());
                    b[..n].copy_from_slice(&rest[..n]);
                    rest = &rest[n..];
                    Ok(n)
                },
                1 << 20,
                &mut |e| {
                    got.push(e.to_string());
                    Ok(true)
                },
            );
            assert_eq!((status, got), (Ok(200), vec!["a\nb".to_string(), "c".to_string()]), "leituras de {step}");
        }
    }

    /// Um tamanho perto de `usize::MAX` dava a volta na soma: ciclo infinito ou um corte errado.
    #[test]
    fn tamanhos_impossiveis_sao_um_erro() {
        // `…ec` é -20 em 64 bits: somado à linha do tamanho e aos dois CRLF, voltava a este chunk
        for size in ["ffffffffffffffff", "ffffffffffffffec", "ffffffffffffffee", "+5", "-1", ""] {
            let raw = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{size}\r\nhello\r\n0\r\n\r\n");
            assert!(read_steps(raw.as_bytes(), 7).is_err(), "chunk `{size}`");
        }
        for len in ["18446744073709551615", "18446744073709551600", "+5", "-1", ""] {
            let raw = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\nhello");
            assert!(read_steps(raw.as_bytes(), 7).is_err(), "Content-Length `{len}`");
        }
    }

    /// Os dados de um chunk acabam em CRLF. Sem isso, o tamanho não bate certo com o corpo.
    #[test]
    fn chunk_sem_crlf_no_fim_e_um_erro() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXX0\r\n\r\n";
        assert!(read_steps(raw, 1000).is_err());
        assert!(parse_response_full(raw).is_err());
    }

    /// Uma ligação cortada a meio dos cabeçalhos não é uma resposta com corpo vazio.
    #[test]
    fn cabecalhos_cortados_sao_um_erro() {
        assert!(read_steps(b"HTTP/1.1 200 OK\r\nContent-Le", 1000).is_err());
    }

    /// `100 Continue` e `103 Early Hints` vêm antes da resposta. Tomá-los por ela devolvia o
    /// status errado, e a resposta a sério ficava na ligação para o pedido seguinte.
    #[test]
    fn respostas_intermedias_nao_sao_a_resposta() {
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        for step in [1, 25, 1000] {
            let ((status, headers, body), reusable) = read_steps(raw, step).unwrap();
            assert_eq!((status, body.as_slice(), reusable), (200, &b"ok"[..], true));
            assert_eq!(headers, [("Content-Length".to_string(), "2".to_string())]);
        }
        assert!(read_steps(b"HTTP/1.1 100 Continue\r\n\r\n", 1000).is_err());
    }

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
    fn resposta_full_tem_cabecalhos() {
        let raw = b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nX-Req-Id: abc\r\n\r\n{\"ok\":true}";
        let (status, headers, body) = parse_response_full(raw).unwrap();
        assert_eq!(status, 201);
        assert_eq!(body, b"{\"ok\":true}");
        assert!(headers.iter().any(|(k, v)| k == "Content-Type" && v == "application/json"));
        assert!(headers.iter().any(|(k, v)| k == "X-Req-Id" && v == "abc"));
    }

    /// Regressão: o corpo vinha por `from_utf8_lossy` e um byte inválido em UTF-8 virava
    /// `U+FFFD` — um PNG ou um gzip chegavam estragados, sem erro.
    #[test]
    fn corpo_binario_chega_intacto() {
        let binario: Vec<u8> = (0..=255u8).chain([0x89, b'P', b'N', b'G', 0xff, 0xfe]).collect();
        let mut raw = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", binario.len()).into_bytes();
        raw.extend_from_slice(&binario);
        assert_eq!(parse_response(&raw).unwrap().1, binario);
        assert_eq!(parse_response_full(&raw).unwrap().2, binario);
        let pedido = build_request("POST", "h", "/up", &[], Some(&binario), false).unwrap();
        assert!(pedido.ends_with(&binario), "o corpo do pedido também vai em bytes");
        let cabecalho = String::from_utf8_lossy(&pedido[..pedido.len() - binario.len()]).to_string();
        assert!(cabecalho.contains(&format!("Content-Length: {}\r\n", binario.len())), "{cabecalho}");
    }

    #[test]
    fn build_request_sobrepoe_e_default() {
        // sem cabeçalhos → defaults (Host/Connection/User-Agent); com corpo → Content-Length.
        let r = build_request("POST", "h", "/x", &[("Content-Type".into(), "application/json".into())], Some(b"ab"), false).unwrap();
        let r = String::from_utf8(r).unwrap();
        assert!(r.starts_with("POST /x HTTP/1.1\r\n"));
        assert!(r.contains("Host: h\r\n") && r.contains("User-Agent: ayize\r\n"));
        assert!(r.contains("Content-Length: 2\r\n") && r.contains("Content-Type: application/json\r\n"));
        assert!(r.ends_with("\r\nab"));
        // User-Agent personalizado SUBSTITUI o default (não duplica).
        let r2 = String::from_utf8(build_request("GET", "h", "/", &[("User-Agent".into(), "meu/1".into())], None, false).unwrap()).unwrap();
        assert!(r2.contains("User-Agent: meu/1\r\n") && !r2.contains("User-Agent: ayize"));
    }

    #[test]
    fn recusa_injecao_crlf() {
        // regressão (auditoria 2026-12): cabeçalhos/URL com CRLF injectavam linhas no pedido.
        let inj = vec![("X-A".to_string(), "1\r\nX-Injetado: sim".to_string())];
        assert!(build_request("GET", "h", "/", &inj, None, false).is_err());
        let bad_name = vec![("X A:".to_string(), "1".to_string())];
        assert!(build_request("GET", "h", "/", &bad_name, None, false).is_err());
        assert!(build_request("GET /x HTTP/1.1\r\n", "h", "/", &[], None, false).is_err());
        assert!(parse_url("http://h/a b HTTP/1.1\r\nX: 1\r\n").is_err());
        assert!(parse_url("http://h\r\nX: 1/").is_err());
        let err = request_full("GET", "http://8.8.8.8/", &inj, None, &crate::netsec::Limits::default()).unwrap_err();
        assert!(err.contains("CR, LF"), "veio: {err}"); // recusado antes de ligar
    }

    #[test]
    fn resposta_truncada_e_erro() {
        // regressão: Content-Length 100 com 11 bytes era aceite como Ok.
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"saldo\": 1";
        assert!(parse_response(raw).unwrap_err().contains("truncated"));
        assert!(parse_response_full(raw).is_err());
        // bytes a mais além do Content-Length são descartados.
        let (_, body) = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nokEXTRA").unwrap();
        assert_eq!(body, b"ok");
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\nokk").is_err());
    }

    #[test]
    fn chunked_tamanho_hostil_nao_entra_em_panico() {
        // regressão: `ffffffffffffffff` fazia o `start + size` dar a volta → pânico.
        assert_eq!(decode_chunked_available(b"ffffffffffffffff\r\nAAAA\r\n"), b"");
        assert!(decode_chunked(b"ffffffffffffffff\r\nAAAA\r\n").is_err());
    }

    #[test]
    fn sse_parser_agrega_eventos() {
        // dois eventos (multi-linha data) + [DONE]; o último sem linha em branco é
        // ignorado (pode estar incompleto).
        let s = "data: ola\n\ndata: linha1\ndata: linha2\n\ndata: [DONE]\n\ndata: parcial";
        let ev = parse_sse_events(s);
        assert_eq!(ev, vec!["ola", "linha1\nlinha2", "[DONE]"]);
        assert_eq!(parse_sse_events(""), Vec::<String>::new());
    }

    #[test]
    fn chunked_incremental_decodifica_completos() {
        // dois chunks completos + um size-line parcial no fim → decodifica só os completos.
        let b = b"3\r\nabc\r\n2\r\nde\r\n5\r\nXY"; // "5\r\nXY" incompleto
        assert_eq!(decode_chunked_available(b), b"abcde");
    }

    #[test]
    fn resposta_decompoe() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nola mundo";
        let (status, body) = parse_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"ola mundo");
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
        assert_eq!(body, b"Wikipedia in\r\n\r\nchunks.");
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

#[cfg(test)]
mod pool_tests {
    use super::*;
    use std::io::BufRead;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Um servidor HTTP mínimo no loopback que conta as ligações aceites. `respond(n)` dá a
    /// resposta crua ao n-ésimo pedido (contado no total); `close_after` fecha a ligação
    /// depois de cada resposta sem o dizer (como um servidor que fecha uma ligação parada).
    fn servidor(respond: fn(usize, &str) -> Vec<u8>, close_after: bool) -> (u16, Arc<AtomicUsize>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let conns = Arc::new(AtomicUsize::new(0));
        let c = conns.clone();
        let pedidos = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { return };
                c.fetch_add(1, Ordering::SeqCst);
                let p = pedidos.clone();
                std::thread::spawn(move || {
                    let mut w = s.try_clone().unwrap();
                    let mut r = std::io::BufReader::new(s);
                    loop {
                        let mut first = String::new();
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let method = first.split_whitespace().next().unwrap_or("").to_string();
                        let mut len = 0usize;
                        loop {
                            let mut h = String::new();
                            if r.read_line(&mut h).unwrap_or(0) == 0 {
                                return;
                            }
                            if h == "\r\n" {
                                break;
                            }
                            if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut body = vec![0u8; len];
                        let _ = std::io::Read::read_exact(&mut r, &mut body);
                        let n = p.fetch_add(1, Ordering::SeqCst);
                        let out = respond(n, &method);
                        if out.is_empty() || w.write_all(&out).is_err() {
                            return; // resposta vazia = fechar sem responder
                        }
                        if close_after {
                            return;
                        }
                    }
                });
            }
        });
        (port, conns)
    }

    fn local() -> crate::netsec::Limits {
        crate::netsec::Limits {
            allow_hosts: vec![crate::netsec::parse_allow_host("127.0.0.1").unwrap()],
            ..Default::default()
        }
    }

    fn ok(n: usize, _m: &str) -> Vec<u8> {
        let b = format!("r{n}");
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{b}", b.len()).into_bytes()
    }

    #[test]
    fn pedidos_seguidos_reutilizam_a_ligacao() {
        let (port, conns) = servidor(ok, false);
        let url = format!("http://127.0.0.1:{port}/");
        for i in 0..3 {
            let (st, _, b) = request_full("GET", &url, &[], None, &local()).unwrap();
            assert_eq!((st, b), (200, format!("r{i}").into_bytes()));
        }
        assert_eq!(conns.load(Ordering::SeqCst), 1, "os 3 pedidos foram pela mesma ligação");
    }

    #[test]
    fn chunked_e_head_acabam_sem_esperar_pelo_fecho() {
        fn resp(_n: usize, m: &str) -> Vec<u8> {
            if m == "HEAD" {
                // Content-Length do corpo que um GET teria — não há corpo a seguir
                b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=1\r\nde\r\n0\r\nX-T: 1\r\n\r\n".to_vec()
            }
        }
        let (port, conns) = servidor(resp, false);
        let url = format!("http://127.0.0.1:{port}/");
        let t0 = Instant::now();
        assert_eq!(request_full("GET", &url, &[], None, &local()).unwrap().2, b"abcde");
        assert_eq!(request_full("HEAD", &url, &[], None, &local()).unwrap().2, b"");
        assert_eq!(request_full("GET", &url, &[], None, &local()).unwrap().2, b"abcde");
        assert!(t0.elapsed() < Duration::from_secs(5), "não esperou pelo timeout de leitura: {:?}", t0.elapsed());
        assert_eq!(conns.load(Ordering::SeqCst), 1);
    }

    /// O servidor fecha cada ligação depois de responder, sem `Connection: close`: o pedido
    /// seguinte não pode falhar — a ligação morta é detectada (ou repetida) e abre-se outra.
    #[test]
    fn ligacao_fechada_pelo_servidor_nao_falha_o_pedido() {
        let (port, conns) = servidor(ok, true);
        let url = format!("http://127.0.0.1:{port}/");
        for _ in 0..3 {
            assert_eq!(request_full("GET", &url, &[], None, &local()).unwrap().0, 200);
            std::thread::sleep(Duration::from_millis(20)); // deixa o FIN chegar
        }
        assert_eq!(conns.load(Ordering::SeqCst), 3);
    }

    /// O servidor lê o 2.º pedido e fecha sem responder (a corrida em que fecha a ligação
    /// parada no instante em que o pedido chega): um GET repete numa ligação nova; um POST
    /// não se repete às cegas e dá erro.
    #[test]
    fn repete_so_os_idempotentes_quando_a_ligacao_reutilizada_morre() {
        fn resp(n: usize, m: &str) -> Vec<u8> {
            if n == 1 {
                return Vec::new();
            }
            ok(n, m)
        }
        let (port, conns) = servidor(resp, false);
        let url = format!("http://127.0.0.1:{port}/");
        request_full("GET", &url, &[], None, &local()).unwrap();
        assert_eq!(request_full("GET", &url, &[], None, &local()).unwrap().2, b"r2");
        assert_eq!(conns.load(Ordering::SeqCst), 2);

        fn resp_post(n: usize, m: &str) -> Vec<u8> {
            if n == 1 {
                return Vec::new();
            }
            ok(n, m)
        }
        let (port, conns) = servidor(resp_post, false);
        let url = format!("http://127.0.0.1:{port}/");
        request_full("POST", &url, &[], Some(b"a"), &local()).unwrap();
        assert!(request_full("POST", &url, &[], Some(b"b"), &local()).is_err(), "um POST não se repete");
        assert_eq!(conns.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn connection_close_nao_volta_ao_pool() {
        fn resp(n: usize, _m: &str) -> Vec<u8> {
            format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nr{n}").into_bytes()
        }
        let (port, conns) = servidor(resp, false);
        let url = format!("http://127.0.0.1:{port}/");
        request_full("GET", &url, &[], None, &local()).unwrap();
        request_full("GET", &url, &[], None, &local()).unwrap();
        assert_eq!(conns.load(Ordering::SeqCst), 2);
        // e o cliente que pede `Connection: close` também não reutiliza
        let (port, conns) = servidor(ok, false);
        let url = format!("http://127.0.0.1:{port}/");
        let close = [("Connection".to_string(), "close".to_string())];
        request_full("GET", &url, &close, None, &local()).unwrap();
        request_full("GET", &url, &close, None, &local()).unwrap();
        assert_eq!(conns.load(Ordering::SeqCst), 2);
    }

    /// Uma ligação a um IP interno, aberta COM `allow_hosts`, não serve um pedido SEM essa
    /// excepção: o pool não é uma porta das traseiras para o SSRF.
    #[test]
    fn pool_respeita_a_regra_do_ssrf() {
        let (port, conns) = servidor(ok, false);
        let url = format!("http://127.0.0.1:{port}/");
        request_full("GET", &url, &[], None, &local()).unwrap();
        let e = request_full("GET", &url, &[], None, &crate::netsec::Limits::default()).unwrap_err();
        assert!(e.contains("blocked") || e.contains("allow_hosts"), "{e}");
        // com a excepção, a ligação parada continua lá e serve
        request_full("GET", &url, &[], None, &local()).unwrap();
        assert_eq!(conns.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn configuracao_tls_e_carregada_uma_vez() {
        let a = client_config().unwrap();
        let b = client_config().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }
}

