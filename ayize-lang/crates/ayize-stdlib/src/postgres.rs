//! Cliente PostgreSQL — **wire protocol v3**, de raiz, sem drivers de terceiros.
//!
//! Fala o protocolo de mensagens do Postgres diretamente sobre `std::net::TcpStream`
//! (a mesma base do módulo `net`). Cobre Postgres e bases wire-compatíveis. A
//! autenticação (`trust`/`cleartext`/`md5`/`SCRAM-SHA-256`) usa o `hash` da própria
//! Ayize (sem cripto de terceiros). *Prepared statements* (extended query) dão defesa
//! contra injeção de SQL.
//!
//! Segurança (pilar "nunca falhar em silêncio"): **toda** a resposta de rede é
//! *bounds-checked* — uma mensagem truncada/maliciosa devolve `Err`, nunca um pânico.
//!
//! Fase 1 (este ficheiro): ligação + `trust` + *simple query* (`Query`). As fases
//! seguintes acrescentam autenticação com palavra-passe e *extended query*.

use std::cell::{Cell as StdCell, RefCell};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

/// Versão do protocolo: 3.0 = `(3 << 16) | 0` = 196608.
const PROTOCOL_V3: i32 = 196_608;

/// Código do `SSLRequest` (RFC: `(1234 << 16) | 5679` = 80877103). Vai no lugar do
/// número de versão, num pacote sem *tag* de 8 bytes (`int32 len=8 | int32 code`).
const SSL_REQUEST_CODE: i32 = 80_877_103;

/// O modo TLS pedido (semântica `libpq`). `Prefer` é o default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    /// Nunca pede TLS — texto-em-claro sempre.
    Disable,
    /// Pede TLS; se o servidor recusar, cai para texto-em-claro (sem verificação).
    Prefer,
    /// Exige TLS encriptado, **sem** verificar o certificado (igual ao `libpq`).
    Require,
    /// Exige TLS + verifica a cadeia contra os *roots* do SO.
    VerifyCa,
    /// Exige TLS + verifica a cadeia **e** o *hostname* (modo seguro).
    VerifyFull,
}

impl SslMode {
    /// Converte o valor textual (`disable`/`prefer`/`require`/`verify-ca`/`verify-full`).
    /// Valor desconhecido → `Err` explícito (nunca um *fallback* silencioso).
    pub fn parse(s: &str) -> io::Result<SslMode> {
        match s {
            "disable" => Ok(SslMode::Disable),
            "prefer" => Ok(SslMode::Prefer),
            "require" => Ok(SslMode::Require),
            "verify-ca" => Ok(SslMode::VerifyCa),
            "verify-full" => Ok(SslMode::VerifyFull),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "unknown sslmode `{other}` (expected one of: disable, prefer, require, verify-ca, verify-full)"
                ),
            )),
        }
    }

    /// Verdade se este modo verifica a cadeia de certificados.
    fn verifies_chain(self) -> bool {
        matches!(self, SslMode::VerifyCa | SslMode::VerifyFull)
    }
}

/// Túnel TLS já estabelecido sobre o `TcpStream`.
type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// O transporte por baixo das mensagens: ou um socket em claro, ou um túnel TLS.
/// Os métodos tomam `&self` (mutabilidade interior no ramo TLS via `RefCell`) para
/// manter as assinaturas `&self` do `Conn` (modelo de objetos da Ayize).
enum Transport {
    Plain(TcpStream),
    Tls(RefCell<Box<TlsStream>>),
}

impl Transport {
    fn write_all(&self, buf: &[u8]) -> io::Result<()> {
        match self {
            Transport::Plain(s) => (&*s).write_all(buf),
            Transport::Tls(c) => c.borrow_mut().write_all(buf),
        }
    }

    fn read_exact(&self, buf: &mut [u8]) -> io::Result<()> {
        match self {
            Transport::Plain(s) => (&*s).read_exact(buf),
            Transport::Tls(c) => c.borrow_mut().read_exact(buf),
        }
    }

    fn shutdown(&self) {
        match self {
            Transport::Plain(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            Transport::Tls(c) => {
                let _ = c.borrow_mut().sock.shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

/// Uma célula de um resultado — o valor de uma coluna numa linha.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
}

/// O resultado de uma query: nomes das colunas + linhas + a *tag* de comando
/// (ex.: `SELECT 4`, `INSERT 0 1`) e o número de linhas afetadas (DML).
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub command_tag: String,
    pub affected: i64,
}

/// Uma ligação PostgreSQL ativa. A I/O passa por `&TcpStream` (que implementa
/// `Read`/`Write`), por isso os métodos tomam `&self` — encaixa no modelo de objetos
/// da Ayize (`Rc<dyn Any>`, partilhado/imutável) sem `RefCell` à volta do socket.
pub struct Conn {
    transport: Transport,
    /// Parâmetros do servidor (`server_version`, `client_encoding`, …) de `ParameterStatus`.
    params: RefCell<Vec<(String, String)>>,
    /// PID e chave secreta do backend (para `CancelRequest`, fase futura).
    backend_pid: StdCell<i32>,
    backend_key: StdCell<i32>,
    /// Contador para nomear *prepared statements* / portais (fase 3).
    stmt_seq: StdCell<u64>,
}

// ── Construção de mensagens (o lado cliente → servidor) ──────────────────────

/// Acumulador de bytes *big-endian* (a ordem de rede do Postgres). Alguns helpers
/// (`i16`/`raw`) só são usados pelo *extended query* (fase 3).
#[derive(Default)]
#[allow(dead_code)]
struct Buf {
    b: Vec<u8>,
}
#[allow(dead_code)]
impl Buf {
    fn i16(&mut self, v: i16) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.b.extend_from_slice(&v.to_be_bytes());
    }
    /// Uma string terminada em NUL (formato C do protocolo).
    fn cstr(&mut self, s: &str) {
        self.b.extend_from_slice(s.as_bytes());
        self.b.push(0);
    }
    fn raw(&mut self, s: &[u8]) {
        self.b.extend_from_slice(s);
    }
}

// ── Leitura de campos de uma mensagem (servidor → cliente) ───────────────────

/// Leitor *bounds-checked* sobre o corpo de uma mensagem já recebida. Qualquer
/// leitura para além do fim devolve `Err` (nunca pânico) — entrada não-confiável.
struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, pos: 0 }
    }
    fn need(&self, n: usize) -> io::Result<()> {
        // `pos + n` pode transbordar (n vem de um i32 do servidor): subtrai sem overflow.
        if n > self.b.len().saturating_sub(self.pos) {
            return Err(proto("truncated server message"));
        }
        Ok(())
    }
    fn i16(&mut self) -> io::Result<i16> {
        self.need(2)?;
        let v = i16::from_be_bytes([self.b[self.pos], self.b[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }
    fn i32(&mut self) -> io::Result<i32> {
        self.need(4)?;
        let v = i32::from_be_bytes([
            self.b[self.pos],
            self.b[self.pos + 1],
            self.b[self.pos + 2],
            self.b[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }
    fn u8(&mut self) -> io::Result<u8> {
        self.need(1)?;
        let v = self.b[self.pos];
        self.pos += 1;
        Ok(v)
    }
    /// Lê uma string terminada em NUL.
    fn cstr(&mut self) -> io::Result<String> {
        let start = self.pos;
        while self.pos < self.b.len() && self.b[self.pos] != 0 {
            self.pos += 1;
        }
        if self.pos >= self.b.len() {
            return Err(proto("unterminated string in server message"));
        }
        let s = String::from_utf8_lossy(&self.b[start..self.pos]).into_owned();
        self.pos += 1; // salta o NUL
        Ok(s)
    }
    /// Lê exatamente `n` bytes.
    fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
}

fn proto(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

// ── OIDs dos tipos comuns do Postgres (de `pg_type`) ─────────────────────────
mod oid {
    pub const BOOL: i32 = 16;
    pub const BYTEA: i32 = 17;
    pub const INT8: i32 = 20;
    pub const INT2: i32 = 21;
    pub const INT4: i32 = 23;
    pub const FLOAT4: i32 = 700;
    pub const FLOAT8: i32 = 701;
}

/// Descodifica o valor textual de uma coluna (formato *text*, o default do
/// *simple query*) para uma `Cell`, conforme o OID do tipo.
fn decode_text(type_oid: i32, raw: &[u8]) -> Cell {
    let s = String::from_utf8_lossy(raw);
    match type_oid {
        oid::BOOL => Cell::Bool(s == "t"),
        oid::INT2 | oid::INT4 | oid::INT8 => {
            s.parse::<i64>().map(Cell::Int).unwrap_or_else(|_| Cell::Text(s.into_owned()))
        }
        oid::FLOAT4 | oid::FLOAT8 => {
            s.parse::<f64>().map(Cell::Float).unwrap_or_else(|_| Cell::Text(s.into_owned()))
        }
        oid::BYTEA => Cell::Bytes(decode_bytea_hex(&s)),
        // numeric, text, varchar, json, timestamps, … → texto cru (fiel, sem perda).
        _ => Cell::Text(s.into_owned()),
    }
}

/// `bytea` em formato texto vem como `\x48656c6c6f`. Descodifica para bytes
/// (entrada inválida → vetor vazio, nunca pânico).
fn decode_bytea_hex(s: &str) -> Vec<u8> {
    let h = s.strip_prefix("\\x").unwrap_or(s);
    let bytes = h.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Vec::new();
    }
    let hexval = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        match (hexval(pair[0]), hexval(pair[1])) {
            (Some(hi), Some(lo)) => out.push((hi << 4) | lo),
            _ => return Vec::new(),
        }
    }
    out
}

impl Conn {
    /// Liga-se a um servidor PostgreSQL e completa o *handshake* de arranque.
    /// `password` é `None` para `trust`. `connect_timeout_ms`/`read_timeout_ms` = 0
    /// → sem timeout. `sslmode` rege a negociação TLS (semântica `libpq`).
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        database: &str,
        password: Option<&str>,
        connect_timeout_ms: u64,
        read_timeout_ms: u64,
        sslmode: SslMode,
    ) -> io::Result<Conn> {
        let tcp = if connect_timeout_ms > 0 {
            let addr = (host, port)
                .to_socket_addrs_first()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve {host}:{port}")))?;
            TcpStream::connect_timeout(&addr, Duration::from_millis(connect_timeout_ms))?
        } else {
            TcpStream::connect((host, port))?
        };
        tcp.set_nodelay(true).ok();
        if read_timeout_ms > 0 {
            tcp.set_read_timeout(Some(Duration::from_millis(read_timeout_ms)))?;
        }
        // Negociação SSL (antes do StartupMessage) → devolve o transporte final.
        let transport = negotiate_ssl(tcp, host, sslmode)?;
        let conn = Conn {
            transport,
            params: RefCell::new(Vec::new()),
            backend_pid: StdCell::new(0),
            backend_key: StdCell::new(0),
            stmt_seq: StdCell::new(0),
        };
        conn.startup(user, database, password)?;
        Ok(conn)
    }

    /// Envia o `StartupMessage` (sem *tag*: só comprimento + corpo) e processa a
    /// autenticação + os parâmetros até ao `ReadyForQuery`.
    fn startup(&self, user: &str, database: &str, password: Option<&str>) -> io::Result<()> {
        let mut body = Buf::default();
        body.i32(PROTOCOL_V3);
        body.cstr("user");
        body.cstr(user);
        body.cstr("database");
        body.cstr(database);
        body.cstr("application_name");
        body.cstr("ayize");
        body.b.push(0); // terminador da lista de parâmetros
        self.send_untagged(&body.b)?;

        self.run_auth(user, password)?;

        // Após auth: ParameterStatus / BackendKeyData / NoticeResponse até ReadyForQuery.
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'S' => {
                    let mut r = Reader::new(&body);
                    let k = r.cstr()?;
                    let v = r.cstr()?;
                    self.set_param(k, v);
                }
                b'K' => {
                    // BackendKeyData — guarda PID + chave (para CancelRequest futuro).
                    let mut r = Reader::new(&body);
                    self.backend_pid.set(r.i32()?);
                    self.backend_key.set(r.i32()?);
                }
                b'Z' => return Ok(()),
                b'N' => { /* NoticeResponse — ignora */ }
                b'E' => return Err(self.parse_error(&body)),
                other => return Err(proto(&format!("unexpected message during startup: {}", other as char))),
            }
        }
    }

    /// Processa as mensagens de autenticação (`R`): `trust` (AuthenticationOk),
    /// `cleartext`, `MD5`, e **SCRAM-SHA-256** (SASL). Mantém o estado SCRAM entre
    /// iterações do ciclo (server-first → client-final → server-final → Ok).
    fn run_auth(&self, user: &str, password: Option<&str>) -> io::Result<()> {
        let mut scram: Option<ScramState> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'R' => {
                    let mut r = Reader::new(&body);
                    let kind = r.i32()?;
                    match kind {
                        // AuthenticationOk
                        0 => return Ok(()),
                        // Cleartext password
                        3 => {
                            let pw = self.require_password(password)?;
                            let mut b = Buf::default();
                            b.cstr(pw);
                            self.send_tagged(b'p', &b.b)?;
                        }
                        // MD5 password: response = "md5" + md5(md5(pw+user) + salt)
                        5 => {
                            let pw = self.require_password(password)?;
                            let salt = r.bytes(4)?;
                            let inner = crate::hash::md5_hex(format!("{pw}{user}").as_bytes());
                            let mut to_hash = inner.into_bytes();
                            to_hash.extend_from_slice(salt);
                            let resp = format!("md5{}", crate::hash::md5_hex(&to_hash));
                            let mut b = Buf::default();
                            b.cstr(&resp);
                            self.send_tagged(b'p', &b.b)?;
                        }
                        // SASL: lista de mecanismos; escolhe SCRAM-SHA-256.
                        10 => {
                            let pw = self.require_password(password)?.to_string();
                            let mut mechs = Vec::new();
                            loop {
                                let m = r.cstr()?;
                                if m.is_empty() {
                                    break;
                                }
                                mechs.push(m);
                            }
                            if !mechs.iter().any(|m| m == "SCRAM-SHA-256") {
                                return Err(auth_unsupported(&format!(
                                    "server SASL mechanisms {mechs:?} (only SCRAM-SHA-256 implemented)"
                                )));
                            }
                            let st = ScramState::new(pw)?;
                            let initial = st.client_first_message();
                            let mut b = Buf::default();
                            b.cstr("SCRAM-SHA-256");
                            b.i32(initial.len() as i32);
                            b.raw(initial.as_bytes());
                            self.send_tagged(b'p', &b.b)?;
                            scram = Some(st);
                        }
                        // SASLContinue: server-first → calcula e envia client-final.
                        11 => {
                            let st = scram
                                .as_mut()
                                .ok_or_else(|| proto("unexpected SASLContinue without SASL start"))?;
                            let server_first = std::str::from_utf8(&body[4..])
                                .map_err(|_| proto("invalid UTF-8 in SASL server-first"))?
                                .to_string();
                            let client_final = st.client_final_message(&server_first)?;
                            self.send_tagged(b'p', client_final.as_bytes())?;
                        }
                        // SASLFinal: verifica a assinatura do servidor.
                        12 => {
                            let st = scram
                                .as_ref()
                                .ok_or_else(|| proto("unexpected SASLFinal without SASL start"))?;
                            let server_final = std::str::from_utf8(&body[4..])
                                .map_err(|_| proto("invalid UTF-8 in SASL server-final"))?;
                            st.verify_server_final(server_final)?;
                        }
                        other => return Err(auth_unsupported(&format!("auth code {other}"))),
                    }
                }
                b'E' => return Err(self.parse_error(&body)),
                b'N' => { /* NoticeResponse */ }
                other => return Err(proto(&format!("unexpected message during auth: {}", other as char))),
            }
        }
    }

    /// Garante que há palavra-passe quando o servidor a pede (senão erro explícito).
    fn require_password<'a>(&self, password: Option<&'a str>) -> io::Result<&'a str> {
        password.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "server requires a password but none was provided",
            )
        })
    }

    fn set_param(&self, k: String, v: String) {
        self.params.borrow_mut().push((k, v));
    }

    /// O valor de um parâmetro do servidor (ex.: `server_version`), se enviado.
    pub fn param(&self, key: &str) -> Option<String> {
        self.params.borrow().iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    /// PID do backend (informativo / `CancelRequest` futuro).
    pub fn backend_pid(&self) -> i32 {
        self.backend_pid.get()
    }

    /// **Simple Query** (`Q`): envia o SQL como texto e recolhe o resultado.
    /// Defesa: não interpola valores — para dados use `query_params` (fase 3).
    pub fn simple_query(&self, sql: &str) -> io::Result<QueryResult> {
        let mut body = Buf::default();
        body.cstr(sql);
        self.send_tagged(b'Q', &body.b)?;
        self.collect_results()
    }

    /// **Extended Query** (`Parse`/`Bind`/`Describe`/`Execute`/`Sync`): query
    /// *parametrizada* — os valores vão **separados** do SQL (defesa total contra
    /// injeção). `params` são valores em formato texto (`None` = NULL); o servidor
    /// infere os tipos. O resultado vem em formato texto, descodificado por OID.
    pub fn query_params(&self, sql: &str, params: &[Option<String>]) -> io::Result<QueryResult> {
        if params.len() > i16::MAX as usize {
            return Err(proto("too many bind parameters"));
        }
        // Parse: statement anónimo, sem tipos declarados (o servidor infere).
        let mut p = Buf::default();
        p.cstr(""); // nome do statement (anónimo)
        p.cstr(sql);
        p.i16(0); // 0 tipos de parâmetro declarados
        self.send_tagged(b'P', &p.b)?;
        // Bind: portal anónimo, todos os params/resultados em formato texto.
        let mut b = Buf::default();
        b.cstr(""); // portal
        b.cstr(""); // statement
        b.i16(0); // 0 códigos de formato de parâmetro → todos texto
        b.i16(params.len() as i16);
        for param in params {
            match param {
                None => b.i32(-1), // NULL
                Some(s) => {
                    b.i32(s.len() as i32);
                    b.raw(s.as_bytes());
                }
            }
        }
        b.i16(0); // 0 códigos de formato de resultado → todos texto
        self.send_tagged(b'B', &b.b)?;
        // Describe do portal → RowDescription.
        let mut d = Buf::default();
        d.raw(b"P");
        d.cstr("");
        self.send_tagged(b'D', &d.b)?;
        // Execute (sem limite de linhas) + Sync.
        let mut e = Buf::default();
        e.cstr("");
        e.i32(0);
        self.send_tagged(b'E', &e.b)?;
        self.send_tagged(b'S', &[])?;
        self.collect_results()
    }

    /// Lê mensagens até `ReadyForQuery`, montando o `QueryResult`. Um `ErrorResponse`
    /// é capturado e devolvido como `Err` (depois de drenar até ao `Z`).
    fn collect_results(&self) -> io::Result<QueryResult> {
        let mut res = QueryResult::default();
        let mut col_oids: Vec<i32> = Vec::new();
        let mut pending_err: Option<io::Error> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'T' => {
                    // RowDescription
                    let mut r = Reader::new(&body);
                    let n = r.i16()? as usize;
                    res.columns.clear();
                    col_oids.clear();
                    for _ in 0..n {
                        let name = r.cstr()?;
                        let _table_oid = r.i32()?;
                        let _col_attr = r.i16()?;
                        let type_oid = r.i32()?;
                        let _type_size = r.i16()?;
                        let _type_mod = r.i32()?;
                        let _format = r.i16()?;
                        res.columns.push(name);
                        col_oids.push(type_oid);
                    }
                }
                b'D' => {
                    // DataRow
                    let mut r = Reader::new(&body);
                    let n = r.i16()? as usize;
                    let mut row = Vec::with_capacity(n);
                    for i in 0..n {
                        let len = r.i32()?;
                        if len < 0 {
                            row.push(Cell::Null);
                        } else {
                            let raw = r.bytes(len as usize)?;
                            let oid = col_oids.get(i).copied().unwrap_or(0);
                            row.push(decode_text(oid, raw));
                        }
                    }
                    res.rows.push(row);
                }
                b'C' => {
                    // CommandComplete — a tag traz o nº de linhas afetadas no fim.
                    let mut r = Reader::new(&body);
                    let tag_str = r.cstr()?;
                    res.affected = parse_affected(&tag_str);
                    res.command_tag = tag_str;
                }
                b'I' => { /* EmptyQueryResponse */ }
                // Extended query: ParseComplete/BindComplete/NoData/ParameterDescription/
                // CloseComplete — confirmações sem dados.
                b'1' | b'2' | b'n' | b't' | b'3' => { /* ignora */ }
                b'E' => pending_err = Some(self.parse_error(&body)),
                b'N' => { /* NoticeResponse */ }
                b'Z' => {
                    // ReadyForQuery — fim do ciclo.
                    if let Some(e) = pending_err {
                        return Err(e);
                    }
                    return Ok(res);
                }
                b'S' => { /* ParameterStatus pode aparecer (ex.: SET) — ignora */ }
                other => {
                    return Err(proto(&format!("unexpected message in query result: {}", other as char)))
                }
            }
        }
    }

    /// Fecha a ligação de forma limpa (`Terminate`).
    pub fn close(&self) {
        let _ = self.send_tagged(b'X', &[]);
        self.transport.shutdown();
    }

    /// Aloca um nome único para um *prepared statement*/portal (fase 3).
    #[allow(dead_code)]
    pub(crate) fn next_name(&self, prefix: &str) -> String {
        let n = self.stmt_seq.get();
        self.stmt_seq.set(n + 1);
        format!("{prefix}{n}")
    }

    // ── Camada de transporte (framing) ───────────────────────────────────────

    /// Mensagem sem *tag* (só o `StartupMessage`/`SSLRequest`): `i32 len | corpo`.
    /// `len` inclui os próprios 4 bytes.
    fn send_untagged(&self, body: &[u8]) -> io::Result<()> {
        let len = (body.len() + 4) as i32;
        let mut out = Vec::with_capacity(body.len() + 4);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(body);
        self.transport.write_all(&out)
    }

    /// Mensagem normal: `u8 tag | i32 len | corpo` (`len` inclui os 4 bytes).
    fn send_tagged(&self, tag: u8, body: &[u8]) -> io::Result<()> {
        let len = (body.len() + 4) as i32;
        let mut out = Vec::with_capacity(body.len() + 5);
        out.push(tag);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(body);
        self.transport.write_all(&out)
    }

    /// Lê uma mensagem do servidor: `u8 tag | i32 len | corpo (len-4 bytes)`.
    /// Limita o comprimento (teto anti-DoS) e devolve `(tag, corpo)`.
    fn read_message(&self) -> io::Result<(u8, Vec<u8>)> {
        let mut hdr = [0u8; 5];
        self.transport.read_exact(&mut hdr)?;
        let tag = hdr[0];
        let len = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
        if len < 4 {
            return Err(proto("invalid message length"));
        }
        let body_len = (len - 4) as usize;
        // Teto anti-DoS: uma única mensagem acima de 512 MiB é recusada.
        if body_len > 512 * 1024 * 1024 {
            return Err(proto("server message too large"));
        }
        let mut body = vec![0u8; body_len];
        self.transport.read_exact(&mut body)?;
        Ok((tag, body))
    }

    /// Constrói um `io::Error` legível a partir de um `ErrorResponse` (`E`).
    fn parse_error(&self, body: &[u8]) -> io::Error {
        let mut r = Reader::new(body);
        let mut severity = String::new();
        let mut code = String::new();
        let mut message = String::new();
        loop {
            match r.u8() {
                Ok(0) | Err(_) => break,
                Ok(field) => {
                    let val = r.cstr().unwrap_or_default();
                    match field {
                        b'S' | b'V' => severity = val,
                        b'C' => code = val,
                        b'M' => message = val,
                        _ => {}
                    }
                }
            }
        }
        let sev = if severity.is_empty() { "ERROR".to_string() } else { severity };
        io::Error::other(format!("Postgres {sev} [{code}]: {message}"))
    }
}

// ── Negociação SSL/TLS (antes do StartupMessage) ─────────────────────────────

/// Faz a negociação SSL conforme o `sslmode` e devolve o transporte a usar.
///
/// Fluxo do protocolo: enviamos um `SSLRequest` (`int32 len=8 | int32 code`) e o
/// servidor responde com **um único byte cru** (não emoldurado): `S` = aceita TLS,
/// `N` = sem TLS. Em `disable` nem enviamos o pedido.
fn negotiate_ssl(tcp: TcpStream, host: &str, sslmode: SslMode) -> io::Result<Transport> {
    if sslmode == SslMode::Disable {
        return Ok(Transport::Plain(tcp));
    }

    // SSLRequest: 00 00 00 08 04 d2 16 2f.
    let mut req = Vec::with_capacity(8);
    req.extend_from_slice(&8i32.to_be_bytes());
    req.extend_from_slice(&SSL_REQUEST_CODE.to_be_bytes());
    (&tcp).write_all(&req)?;

    // Resposta: exatamente 1 byte cru.
    let mut resp = [0u8; 1];
    (&tcp).read_exact(&mut resp)?;
    match resp[0] {
        b'S' => {
            // Servidor aceita TLS → faz o *handshake* sobre o mesmo socket.
            let verify = sslmode.verifies_chain();
            let verify_hostname = sslmode == SslMode::VerifyFull;
            let tls = tls_wrap(tcp, host, verify, verify_hostname)?;
            Ok(Transport::Tls(RefCell::new(Box::new(tls))))
        }
        b'N' => {
            // Servidor recusa TLS.
            match sslmode {
                SslMode::Prefer => Ok(Transport::Plain(tcp)), // cai para texto-em-claro
                _ => Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "server does not support SSL, but sslmode requires it",
                )),
            }
        }
        other => Err(proto(&format!(
            "unexpected SSLRequest response byte: 0x{other:02x}"
        ))),
    }
}

/// Estabelece o túnel TLS sobre o TCP já ligado.
///
/// `verify=false` (modos `require`/`prefer`): instala um verificador que aceita
/// qualquer certificado.
///
/// SECURITY: nos modos `require`/`prefer` o TLS é **só encriptação** — não há
/// proteção contra MITM (não se valida a cadeia nem o *hostname*), exatamente como
/// o `libpq` faz nesses modos. O modo seguro é o `verify-full` (cadeia contra os
/// *roots* do SO + *hostname*); `verify-ca` valida a cadeia mas não o *hostname*.
fn tls_wrap(
    tcp: TcpStream,
    host: &str,
    verify: bool,
    verify_hostname: bool,
) -> io::Result<TlsStream> {
    // Garante um provider de cripto instalado (idempotente).
    let _ = rustls::crypto::ring::default_provider().install_default();

    let config = if verify {
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
        if verify_hostname {
            // verify-full: cadeia + hostname (verificador WebPKI default).
            rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()
        } else {
            // verify-ca: cadeia sim, hostname não → verificador que salta o nome.
            let inner = rustls::client::WebPkiServerVerifier::builder(Arc::new(roots))
                .build()
                .map_err(|e| io::Error::other(format!("TLS verifier setup failed: {e}")))?;
            rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoHostnameVerifier { inner }))
                .with_no_client_auth()
        }
    } else {
        // require/prefer: aceita qualquer certificado (só encriptação).
        rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert::new()))
            .with_no_client_auth()
    };

    // O `ServerName` tem de ser válido mesmo quando não verificamos o hostname
    // (rustls exige-o no SNI); um IP/nome inválido cai para um placeholder seguro.
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .or_else(|_| rustls::pki_types::ServerName::try_from("localhost".to_string()))
        .map_err(|_| proto(&format!("invalid TLS server name: {host}")))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| io::Error::other(format!("TLS setup failed: {e}")))?;
    Ok(rustls::StreamOwned::new(conn, tcp))
}

/// Verificador que aceita **qualquer** certificado de servidor (sem validar cadeia
/// nem *hostname*). As verificações de assinatura delegam no provider `ring` por via
/// de um `WebPkiServerVerifier` (só para reusar a lista de esquemas + a verificação
/// criptográfica das assinaturas do *handshake*, que continua a ser real).
///
/// SECURITY: usado só nos modos `require`/`prefer` (só encriptação, igual ao `libpq`).
/// Não protege contra MITM. Para proteção total use `verify-full`.
#[derive(Debug)]
struct AcceptAnyServerCert {
    /// Esquemas de assinatura suportados pelo provider de cripto ativo.
    schemes: Vec<rustls::SignatureScheme>,
}

impl AcceptAnyServerCert {
    fn new() -> Self {
        let schemes = rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes();
        AcceptAnyServerCert { schemes }
    }
}

impl rustls::client::danger::ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // SECURITY: aceita sem validar (só encriptação).
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.schemes.clone()
    }
}

/// Verificador para `verify-ca`: valida a cadeia (delegando no WebPKI) mas ignora
/// o erro de *hostname* (não validamos o nome do servidor).
#[derive(Debug)]
struct NoHostnameVerifier {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
}

impl rustls::client::danger::ServerCertVerifier for NoHostnameVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            Ok(v) => Ok(v),
            // verify-ca: aceita uma falha de *hostname* (a cadeia já foi validada);
            // qualquer outro erro (cadeia inválida/expirada) propaga-se.
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName)) => {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }
            Err(e) => Err(e),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Estado do *handshake* **SCRAM-SHA-256** (RFC 5802 + RFC 7677), mantido entre as
/// mensagens SASL. Sem *channel binding* (gs2-header `n,,`). Toda a cripto assenta no
/// módulo `hash` da Ayize (`pbkdf2`/`hmac`/`sha256`) — sem deps.
struct ScramState {
    password: String,
    client_nonce: String,
    client_first_bare: String,
    /// Preenchidos após o server-first (para verificar a assinatura do servidor).
    auth_message: String,
    salted_password: Vec<u8>,
}

impl ScramState {
    fn new(password: String) -> io::Result<Self> {
        let raw = crate::crypto::rand_bytes(18)
            .map_err(|e| io::Error::other(format!("scram: rng failed: {e}")))?;
        let client_nonce = crate::encoding::base64_encode(&raw);
        let client_first_bare = format!("n=,r={client_nonce}");
        Ok(ScramState {
            password,
            client_nonce,
            client_first_bare,
            auth_message: String::new(),
            salted_password: Vec::new(),
        })
    }

    /// gs2-header `n,,` + client-first-bare.
    fn client_first_message(&self) -> String {
        format!("n,,{}", self.client_first_bare)
    }

    /// A partir do server-first (`r=…,s=…,i=…`), calcula o client-final com a *proof*.
    fn client_final_message(&mut self, server_first: &str) -> io::Result<String> {
        let (mut nonce, mut salt_b64, mut iter) = (None, None, None);
        for part in server_first.split(',') {
            if let Some(v) = part.strip_prefix("r=") {
                nonce = Some(v.to_string());
            } else if let Some(v) = part.strip_prefix("s=") {
                salt_b64 = Some(v.to_string());
            } else if let Some(v) = part.strip_prefix("i=") {
                iter = v.parse::<u32>().ok();
            }
        }
        let nonce = nonce.ok_or_else(|| proto("scram: missing r= in server-first"))?;
        let salt_b64 = salt_b64.ok_or_else(|| proto("scram: missing s= in server-first"))?;
        let iter = iter.ok_or_else(|| proto("scram: missing/invalid i= in server-first"))?;
        if !nonce.starts_with(&self.client_nonce) {
            return Err(proto("scram: server nonce does not extend client nonce"));
        }
        if iter > 10_000_000 {
            return Err(proto("scram: iteration count too large")); // teto anti-DoS
        }
        let salt = crate::encoding::base64_decode(&salt_b64)
            .map_err(|e| proto(&format!("scram: bad salt base64: {e}")))?;

        // SaltedPassword → ClientKey → StoredKey → ClientSignature → ClientProof.
        let salted = crate::hash::pbkdf2_hmac_sha256(self.password.as_bytes(), &salt, iter, 32);
        let client_key = crate::hash::hmac_sha256(&salted, b"Client Key");
        let stored_key = crate::hash::sha256(&client_key);

        let client_final_bare = format!("c=biws,r={nonce}");
        let auth_message =
            format!("{},{},{}", self.client_first_bare, server_first, client_final_bare);
        let client_signature = crate::hash::hmac_sha256(&stored_key, auth_message.as_bytes());
        let proof: Vec<u8> =
            client_key.iter().zip(client_signature.iter()).map(|(k, s)| k ^ s).collect();
        let proof_b64 = crate::encoding::base64_encode(&proof);

        self.salted_password = salted;
        self.auth_message = auth_message;
        Ok(format!("{client_final_bare},p={proof_b64}"))
    }

    /// Verifica o server-final (`v=…`) — prova mútua de que o servidor conhece a chave.
    fn verify_server_final(&self, server_final: &str) -> io::Result<()> {
        if let Some(e) = server_final.strip_prefix("e=") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("scram: server error: {e}"),
            ));
        }
        let v = server_final
            .split(',')
            .find_map(|p| p.strip_prefix("v="))
            .ok_or_else(|| proto("scram: missing v= in server-final"))?;
        let server_key = crate::hash::hmac_sha256(&self.salted_password, b"Server Key");
        let server_signature = crate::hash::hmac_sha256(&server_key, self.auth_message.as_bytes());
        let expected = crate::encoding::base64_encode(&server_signature);
        if v != expected {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "scram: server signature mismatch (possible MITM or wrong password)",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
impl ScramState {
    /// Constrói um estado SCRAM determinístico (nonce/username fixos) para testar
    /// contra os vetores oficiais (RFC 7677), sem servidor nem RNG.
    fn with_fixed(password: &str, user: &str, client_nonce: &str) -> Self {
        ScramState {
            password: password.to_string(),
            client_nonce: client_nonce.to_string(),
            client_first_bare: format!("n={user},r={client_nonce}"),
            auth_message: String::new(),
            salted_password: Vec::new(),
        }
    }
}

fn auth_unsupported(method: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("authentication method not supported yet: {method} (phase 1 supports `trust` only)"),
    )
}

/// Extrai o nº de linhas afetadas da *tag* de `CommandComplete`. Ex.: `INSERT 0 5`
/// → 5; `UPDATE 3` → 3; `SELECT 4` → 4; `CREATE TABLE` → 0.
fn parse_affected(tag: &str) -> i64 {
    tag.rsplit(' ').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0)
}

/// Resolve `host:port` ao primeiro `SocketAddr` (para `connect_timeout`).
trait FirstAddr {
    fn to_socket_addrs_first(&self) -> Option<std::net::SocketAddr>;
}
impl FirstAddr for (&str, u16) {
    fn to_socket_addrs_first(&self) -> Option<std::net::SocketAddr> {
        use std::net::ToSocketAddrs;
        self.to_socket_addrs().ok().and_then(|mut it| it.next())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_text_por_oid() {
        assert_eq!(decode_text(oid::BOOL, b"t"), Cell::Bool(true));
        assert_eq!(decode_text(oid::BOOL, b"f"), Cell::Bool(false));
        assert_eq!(decode_text(oid::INT4, b"42"), Cell::Int(42));
        assert_eq!(decode_text(oid::INT8, b"-7"), Cell::Int(-7));
        assert_eq!(decode_text(oid::FLOAT8, b"9.5"), Cell::Float(9.5));
        assert_eq!(decode_text(oid::INT4 + 999_999, b"oi"), Cell::Text("oi".into()));
        assert_eq!(decode_text(oid::BYTEA, b"\\x48656c6c6f"), Cell::Bytes(b"Hello".to_vec()));
    }

    #[test]
    fn parse_affected_da_tag() {
        assert_eq!(parse_affected("INSERT 0 5"), 5);
        assert_eq!(parse_affected("UPDATE 3"), 3);
        assert_eq!(parse_affected("SELECT 4"), 4);
        assert_eq!(parse_affected("CREATE TABLE"), 0);
    }

    #[test]
    fn reader_e_bounds_checked() {
        let mut r = Reader::new(&[0, 1, 0, 2]);
        assert_eq!(r.i16().unwrap(), 1);
        assert_eq!(r.i16().unwrap(), 2);
        assert!(r.i16().is_err()); // além do fim → Err, não pânico
    }

    #[test]
    fn reader_cstr_sem_terminador_e_erro() {
        let mut r = Reader::new(b"abc"); // sem NUL
        assert!(r.cstr().is_err());
    }

    #[test]
    fn bytea_hex_invalido_nao_entra_em_panico() {
        assert_eq!(decode_bytea_hex("\\xZZ"), Vec::<u8>::new());
        assert_eq!(decode_bytea_hex("\\x1"), Vec::<u8>::new()); // ímpar
        assert_eq!(decode_bytea_hex("\\x"), Vec::<u8>::new());
    }

    #[test]
    fn scram_sha256_vetor_rfc7677() {
        // Vetor oficial do RFC 7677 (SCRAM-SHA-256): valida client-final + proof e a
        // verificação da assinatura do servidor — *bit-a-bit*, sem servidor.
        let mut st = ScramState::with_fixed("pencil", "user", "rOprNGfwEbeRWgbNEkqO");
        let server_first =
            "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let cf = st.client_final_message(server_first).unwrap();
        assert_eq!(
            cf,
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
             p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        // server-final correto → ok; adulterado → erro (proteção contra MITM).
        st.verify_server_final("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").unwrap();
        assert!(st.verify_server_final("v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").is_err());
    }

    #[test]
    fn scram_rejeita_nonce_do_servidor_invalido() {
        // O servidor TEM de estender o nosso nonce; senão → erro (não silêncio).
        let mut st = ScramState::with_fixed("pencil", "user", "rOprNGfwEbeRWgbNEkqO");
        let bad = "r=OUTRONONCE,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        assert!(st.client_final_message(bad).is_err());
    }

    /// Teste de integração contra um servidor PostgreSQL **real**. Só corre se a
    /// variável `AYIZE_PG_HOST` estiver definida (CI sem servidor ignora-o). Cobre
    /// simple query, tipos, query parametrizada e segurança contra injeção.
    #[test]
    fn integration_servidor_real() {
        let Ok(host) = std::env::var("AYIZE_PG_HOST") else {
            return; // sem servidor configurado → ignora
        };
        let port: u16 =
            std::env::var("AYIZE_PG_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
        let user = std::env::var("AYIZE_PG_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("AYIZE_PG_DB").unwrap_or_else(|_| user.clone());
        let pw = std::env::var("AYIZE_PG_PASSWORD").ok();

        let conn = Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::Prefer)
            .expect("connect failed");

        // simple query + tipos (2.5 sem cast é `numeric` → texto fiel; com ::float8 → Float)
        let res = conn
            .simple_query("SELECT 1 AS one, 2.5::float8 AS f, true AS b, NULL::int AS n, 'hi' AS s")
            .expect("simple query failed");
        assert_eq!(res.columns, vec!["one", "f", "b", "n", "s"]);
        assert_eq!(res.rows[0][0], Cell::Int(1));
        assert_eq!(res.rows[0][1], Cell::Float(2.5));
        assert_eq!(res.rows[0][2], Cell::Bool(true));
        assert_eq!(res.rows[0][3], Cell::Null);
        assert_eq!(res.rows[0][4], Cell::Text("hi".into()));

        // query parametrizada (extended protocol)
        let r2 = conn
            .query_params("SELECT $1::int + $2::int AS sum", &[Some("2".into()), Some("3".into())])
            .expect("param query failed");
        assert_eq!(r2.rows[0][0], Cell::Int(5));

        // injeção tratada como dado (0 linhas, sem efeito)
        let r3 = conn
            .query_params("SELECT 'x' WHERE 'a' = $1", &[Some("'; DROP TABLE x; --".into())])
            .expect("injection-safe query failed");
        assert!(r3.rows.is_empty());

        // result set grande (10k linhas) — sem pânicos nem truncagem
        let big = conn.simple_query("SELECT g FROM generate_series(1,10000) g").expect("big query");
        assert_eq!(big.rows.len(), 10_000);
        assert_eq!(big.rows[9999][0], Cell::Int(10_000));

        conn.close();
    }

    #[test]
    fn sslmode_parse() {
        assert_eq!(SslMode::parse("disable").unwrap(), SslMode::Disable);
        assert_eq!(SslMode::parse("prefer").unwrap(), SslMode::Prefer);
        assert_eq!(SslMode::parse("require").unwrap(), SslMode::Require);
        assert_eq!(SslMode::parse("verify-ca").unwrap(), SslMode::VerifyCa);
        assert_eq!(SslMode::parse("verify-full").unwrap(), SslMode::VerifyFull);
        assert!(SslMode::parse("bananas").is_err());
    }

    #[test]
    fn sslrequest_bytes_exatos() {
        // O SSLRequest tem de ser exatamente `int32 len=8 | int32 code=80877103`.
        let mut req = Vec::new();
        req.extend_from_slice(&8i32.to_be_bytes());
        req.extend_from_slice(&SSL_REQUEST_CODE.to_be_bytes());
        assert_eq!(req, vec![0x00, 0x00, 0x00, 0x08, 0x04, 0xd2, 0x16, 0x2f]);
    }

    /// Teste de integração TLS contra um servidor PostgreSQL **real com SSL**. Só
    /// corre se `AYIZE_PG_SSL_HOST` estiver definida (CI sem servidor ignora-o).
    /// Prova: `require` liga sobre TLS encriptado; `verify-full` contra um cert
    /// auto-assinado **falha** (o modo seguro recusa certificados não-confiáveis).
    #[test]
    fn integration_tls_servidor_real() {
        let Ok(host) = std::env::var("AYIZE_PG_SSL_HOST") else {
            return; // sem servidor TLS configurado → ignora
        };
        let port: u16 =
            std::env::var("AYIZE_PG_SSL_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
        let user = std::env::var("AYIZE_PG_SSL_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("AYIZE_PG_SSL_DB").unwrap_or_else(|_| user.clone());
        let pw = std::env::var("AYIZE_PG_SSL_PASSWORD").ok();

        // require → TLS encriptado (sem verificação de cert).
        let conn =
            Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::Require)
                .expect("require connect failed");
        let res = conn
            .simple_query("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
            .expect("pg_stat_ssl query failed");
        assert_eq!(res.rows[0][0], Cell::Bool(true), "connection is not encrypted");
        conn.close();

        // verify-full contra cert auto-assinado → tem de falhar.
        let bad =
            Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::VerifyFull);
        assert!(bad.is_err(), "verify-full must reject an untrusted self-signed cert");
    }
}
