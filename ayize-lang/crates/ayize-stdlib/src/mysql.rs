//! Cliente MySQL / MariaDB — **wire protocol**, de raiz, sem drivers de terceiros.
//!
//! Fala o protocolo de pacotes do MySQL diretamente sobre `std::net::TcpStream` (a mesma
//! base do módulo `net`). Cobre MySQL, MariaDB e bases wire-compatíveis. A autenticação
//! `mysql_native_password` (SHA-1) e `caching_sha2_password` (SHA-256) usa o `hash` da
//! própria Ayize (sem cripto de terceiros). *Prepared statements* dão defesa contra
//! injeção de SQL.
//!
//! Segurança (pilar "nunca falhar em silêncio"): **toda** a resposta de rede é
//! *bounds-checked* — um pacote truncado/malicioso devolve `Err`, nunca um pânico.

use crate::sql_wire::{f32_decimal, proto, FirstAddr};
pub use crate::sql_wire::Cell; // tipo de célula partilhado; re-exportado como `mysql::Cell`
use std::cell::{Cell as StdCell, RefCell};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

// ── Capability flags (subconjunto que usamos) ────────────────────────────────
const CLIENT_LONG_PASSWORD: u32 = 0x0000_0001;
const CLIENT_LONG_FLAG: u32 = 0x0000_0004;
const CLIENT_CONNECT_WITH_DB: u32 = 0x0000_0008;
/// Permite ao servidor pedir `LOAD DATA LOCAL INFILE` (bulk load com o ficheiro vindo
/// do cliente). Sem este bit, o servidor recusa o `LOCAL` com um erro.
const CLIENT_LOCAL_FILES: u32 = 0x0000_0080;
const CLIENT_PROTOCOL_41: u32 = 0x0000_0200;
const CLIENT_SSL: u32 = 0x0000_0800;
const CLIENT_TRANSACTIONS: u32 = 0x0000_2000;
const CLIENT_SECURE_CONNECTION: u32 = 0x0000_8000;
const CLIENT_PLUGIN_AUTH: u32 = 0x0008_0000;
const CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA: u32 = 0x0020_0000;
const CLIENT_DEPRECATE_EOF: u32 = 0x0100_0000;

// ── Flags do COM_STMT_EXECUTE (tipo de cursor) ───────────────────────────────
/// Sem cursor: o servidor devolve todas as linhas de uma vez (default).
const CURSOR_TYPE_NO_CURSOR: u8 = 0x00;
/// Cursor read-only: o servidor abre um cursor e o cliente puxa as linhas em lotes
/// com `COM_STMT_FETCH` (menor pico de memória no servidor para result-sets grandes).
const CURSOR_TYPE_READ_ONLY: u8 = 0x01;

// ── Bits do server status (no EOF/OK) ────────────────────────────────────────
/// O servidor sinaliza, no EOF/OK que termina um lote do cursor, que já enviou a
/// última linha — é o sinal de paragem do ciclo de `COM_STMT_FETCH`.
const SERVER_STATUS_LAST_ROW_SENT: u16 = 0x0080;

/// O modo TLS pedido (nomes do `libmysqlclient`). `Preferred` é o default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    /// Nunca pede TLS — texto-em-claro sempre.
    Disabled,
    /// Pede TLS se o servidor o suportar; senão cai para texto-em-claro (sem verificação).
    Preferred,
    /// Exige TLS encriptado, **sem** verificar o certificado.
    Required,
    /// Exige TLS + verifica a cadeia contra os *roots* do SO.
    VerifyCa,
    /// Exige TLS + verifica a cadeia **e** o *hostname* (modo seguro).
    VerifyIdentity,
}

impl SslMode {
    /// Converte o valor textual (`disabled`/`preferred`/`required`/`verify_ca`/`verify_identity`).
    /// Valor desconhecido → `Err` explícito (nunca um *fallback* silencioso).
    pub fn parse(s: &str) -> io::Result<SslMode> {
        match s {
            "disabled" => Ok(SslMode::Disabled),
            "preferred" => Ok(SslMode::Preferred),
            "required" => Ok(SslMode::Required),
            "verify_ca" => Ok(SslMode::VerifyCa),
            "verify_identity" => Ok(SslMode::VerifyIdentity),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "unknown sslmode `{other}` (expected one of: disabled, preferred, required, verify_ca, verify_identity)"
                ),
            )),
        }
    }

    /// Verdade se este modo verifica a cadeia de certificados.
    fn verifies_chain(self) -> bool {
        matches!(self, SslMode::VerifyCa | SslMode::VerifyIdentity)
    }
}

/// Túnel TLS já estabelecido sobre o `TcpStream`.
type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// O transporte por baixo dos pacotes: ou um socket em claro, ou um túnel TLS.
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

    /// Verdade se a ligação está encriptada (TLS).
    fn is_tls(&self) -> bool {
        matches!(self, Transport::Tls(_))
    }
}

/// Charset `binary` — distingue BLOB (bytes) de TEXT (string) no protocolo de texto.
const CHARSET_BINARY: u16 = 63;

/// `UNSIGNED_FLAG` da definição de coluna: a coluna é um inteiro sem sinal. No protocolo
/// de texto os dígitos já o mostram; no binário só esta flag diz como ler os bytes.
const UNSIGNED_FLAG: u16 = 0x0020;

// ── Tipos de coluna (de `enum_field_types`) ──────────────────────────────────
#[allow(dead_code)] // alguns só são referenciados pelo protocolo binário (fase 3)
mod coltype {
    pub const DECIMAL: u8 = 0;
    pub const TINY: u8 = 1;
    pub const SHORT: u8 = 2;
    pub const LONG: u8 = 3;
    pub const FLOAT: u8 = 4;
    pub const DOUBLE: u8 = 5;
    pub const NULL: u8 = 6;
    pub const LONGLONG: u8 = 8;
    pub const INT24: u8 = 9;
    pub const YEAR: u8 = 13;
    pub const VARCHAR: u8 = 15;
    pub const NEWDECIMAL: u8 = 246;
    pub const TINY_BLOB: u8 = 249;
    pub const MEDIUM_BLOB: u8 = 250;
    pub const LONG_BLOB: u8 = 251;
    pub const BLOB: u8 = 252;
    pub const VAR_STRING: u8 = 253;
    pub const STRING: u8 = 254;
}

// `Cell` é o tipo partilhado `crate::sql_wire::Cell` (re-exportado acima). O MySQL
// nunca produz `Cell::Bool` (não tem tipo booleano nativo) — usa Int 0/1.

/// O resultado de uma query: colunas + linhas + linhas afetadas + último id inserido.
#[derive(Debug, Clone)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub affected: i64,
    /// O id gerado, `Int(0)` se não houve. O protocolo envia-o sem sinal: acima de i64::MAX
    /// é texto, como na leitura de uma coluna `BIGINT UNSIGNED` (ver `unsigned_cell`).
    pub last_insert_id: Cell,
}

impl Default for QueryResult {
    fn default() -> Self {
        QueryResult { columns: Vec::new(), rows: Vec::new(), affected: 0, last_insert_id: Cell::Int(0) }
    }
}

/// Opções de formatação do `LOAD DATA LOCAL INFILE` (bulk load).
///
/// Os valores default batem com o `FIELDS TERMINATED BY '\t' ESCAPED BY '\\'` e
/// `LINES TERMINATED BY '\n'` do MySQL — exatamente o que `encode_load_payload`
/// produz. Uma lista de colunas opcional restringe/ordena as colunas alvo.
#[derive(Debug, Clone)]
pub struct LoadDataOpts {
    /// Separador de campos (default `\t`).
    pub field_term: String,
    /// Caráter de escape (default `\\`).
    pub escape: char,
    /// Terminador de linha (default `\n`).
    pub line_term: String,
    /// Lista de colunas alvo (vazia = todas, pela ordem da tabela).
    pub columns: Vec<String>,
}

impl Default for LoadDataOpts {
    fn default() -> Self {
        LoadDataOpts {
            field_term: "\t".to_string(),
            escape: '\\',
            line_term: "\n".to_string(),
            columns: Vec::new(),
        }
    }
}

/// Definição de uma coluna (o que precisamos para descodificar valores).
struct ColumnDef {
    name: String,
    charset: u16,
    type_code: u8,
    /// Inteiro sem sinal (`UNSIGNED_FLAG`).
    unsigned: bool,
}

/// Uma ligação MySQL/MariaDB ativa. I/O por `&TcpStream` (que implementa `Read`/`Write`),
/// por isso os métodos tomam `&self` — encaixa no modelo de objetos da Ayize.
pub struct Conn {
    transport: Transport,
    /// Sequência de pacote (o MySQL exige que o cliente espelhe/incremente o `seq`).
    seq: StdCell<u8>,
    /// Capacidades negociadas (cliente ∩ servidor).
    capabilities: u32,
    server_version: String,
}

// ── Construção de payloads (cliente → servidor) ──────────────────────────────
#[derive(Default)]
struct Buf {
    b: Vec<u8>,
}
impl Buf {
    fn u8(&mut self, v: u8) {
        self.b.push(v);
    }
    #[allow(dead_code)] // usado pelo protocolo binário (fase 3)
    fn u16(&mut self, v: u16) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    fn raw(&mut self, s: &[u8]) {
        self.b.extend_from_slice(s);
    }
    fn cstr(&mut self, s: &[u8]) {
        self.b.extend_from_slice(s);
        self.b.push(0);
    }
    fn zeros(&mut self, n: usize) {
        self.b.extend(std::iter::repeat_n(0u8, n));
    }
    /// Inteiro *length-encoded*.
    fn lenenc_int(&mut self, v: u64) {
        if v < 0xfb {
            self.b.push(v as u8);
        } else if v <= 0xffff {
            self.b.push(0xfc);
            self.b.extend_from_slice(&(v as u16).to_le_bytes());
        } else if v <= 0xff_ffff {
            self.b.push(0xfd);
            self.b.extend_from_slice(&(v as u32).to_le_bytes()[..3]);
        } else {
            self.b.push(0xfe);
            self.b.extend_from_slice(&v.to_le_bytes());
        }
    }
    /// String *length-encoded* (comprimento + bytes).
    fn lenenc_str(&mut self, s: &[u8]) {
        self.lenenc_int(s.len() as u64);
        self.b.extend_from_slice(s);
    }
}

// ── Leitura *bounds-checked* de um payload (servidor → cliente) ──────────────
struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, pos: 0 }
    }
    fn need(&self, n: usize) -> io::Result<()> {
        // `pos + n` pode transbordar (n vem de um lenenc até u64): subtrai sem overflow.
        if n > self.b.len().saturating_sub(self.pos) {
            return Err(proto("truncated server packet"));
        }
        Ok(())
    }
    fn u8(&mut self) -> io::Result<u8> {
        self.need(1)?;
        let v = self.b[self.pos];
        self.pos += 1;
        Ok(v)
    }
    fn peek_u8(&self) -> io::Result<u8> {
        self.need(1)?;
        Ok(self.b[self.pos])
    }
    fn u16(&mut self) -> io::Result<u16> {
        self.need(2)?;
        let v = u16::from_le_bytes([self.b[self.pos], self.b[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }
    fn u24(&mut self) -> io::Result<u32> {
        self.need(3)?;
        let v = u32::from_le_bytes([self.b[self.pos], self.b[self.pos + 1], self.b[self.pos + 2], 0]);
        self.pos += 3;
        Ok(v)
    }
    fn u32(&mut self) -> io::Result<u32> {
        self.need(4)?;
        let v = u32::from_le_bytes([
            self.b[self.pos],
            self.b[self.pos + 1],
            self.b[self.pos + 2],
            self.b[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }
    fn u64(&mut self) -> io::Result<u64> {
        self.need(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(&self.b[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_le_bytes(a))
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f64(&mut self) -> io::Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
    fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> io::Result<()> {
        self.need(n)?;
        self.pos += n;
        Ok(())
    }
    /// String terminada em NUL.
    fn cstr(&mut self) -> io::Result<&'a [u8]> {
        let start = self.pos;
        while self.pos < self.b.len() && self.b[self.pos] != 0 {
            self.pos += 1;
        }
        if self.pos >= self.b.len() {
            return Err(proto("unterminated string in server packet"));
        }
        let s = &self.b[start..self.pos];
        self.pos += 1;
        Ok(s)
    }
    /// Inteiro *length-encoded*. Devolve `None` se o 1.º byte for `0xfb` (NULL).
    fn lenenc_int(&mut self) -> io::Result<Option<u64>> {
        let first = self.u8()?;
        Ok(match first {
            0xfb => None,
            0xfc => Some(self.u16()? as u64),
            0xfd => Some(self.u24()? as u64),
            0xfe => {
                self.need(8)?;
                let mut a = [0u8; 8];
                a.copy_from_slice(&self.b[self.pos..self.pos + 8]);
                self.pos += 8;
                Some(u64::from_le_bytes(a))
            }
            n => Some(n as u64),
        })
    }
    /// String *length-encoded*. `None` = NULL.
    fn lenenc_str(&mut self) -> io::Result<Option<&'a [u8]>> {
        match self.lenenc_int()? {
            None => Ok(None),
            Some(len) => Ok(Some(self.bytes(len as usize)?)),
        }
    }
    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }
}

/// Descodifica um valor (protocolo de texto: o valor vem como bytes ASCII) → `Cell`.
fn decode_text(type_code: u8, charset: u16, raw: &[u8]) -> Cell {
    use coltype::*;
    match type_code {
        // Um BIGINT UNSIGNED acima de i64::MAX não cabe num `int`: fica como texto, com
        // todos os dígitos. `decode_binary` faz o mesmo (ver `unsigned_cell`).
        TINY | SHORT | LONG | LONGLONG | INT24 | YEAR => {
            let s = String::from_utf8_lossy(raw);
            s.parse::<i64>().map(Cell::Int).unwrap_or_else(|_| Cell::Text(s.into_owned()))
        }
        FLOAT | DOUBLE => {
            let s = String::from_utf8_lossy(raw);
            s.parse::<f64>().map(Cell::Float).unwrap_or_else(|_| Cell::Text(s.into_owned()))
        }
        // BLOB/VARBINARY/BINARY (charset binário) → bytes; senão (TEXT/VARCHAR) → string.
        TINY_BLOB | MEDIUM_BLOB | LONG_BLOB | BLOB | VAR_STRING | STRING | VARCHAR
            if charset == CHARSET_BINARY =>
        {
            Cell::Bytes(raw.to_vec())
        }
        // decimal/timestamp/date/json/texto/… → texto fiel (sem perda).
        _ => Cell::Text(String::from_utf8_lossy(raw).into_owned()),
    }
}

/// Um inteiro sem sinal → `Int` se couber num i64; senão texto com os dígitos exactos,
/// igual ao que o protocolo de texto dá para o mesmo valor. Nunca troca o sinal.
fn unsigned_cell(n: u64) -> Cell {
    i64::try_from(n).map(Cell::Int).unwrap_or_else(|_| Cell::Text(n.to_string()))
}

/// Descodifica um valor no **protocolo binário** (resposta de `COM_STMT_EXECUTE`),
/// consumindo os bytes do `Reader`. Datas/horas vêm em formato componente → texto.
fn decode_binary(type_code: u8, charset: u16, unsigned: bool, r: &mut Reader) -> io::Result<Cell> {
    use coltype::*;
    const TIMESTAMP: u8 = 7;
    const DATE: u8 = 10;
    const TIME: u8 = 11;
    const DATETIME: u8 = 12;
    Ok(match type_code {
        TINY if unsigned => unsigned_cell(r.u8()?.into()),
        SHORT | YEAR if unsigned => unsigned_cell(r.u16()?.into()),
        LONG | INT24 if unsigned => unsigned_cell(r.u32()?.into()),
        LONGLONG if unsigned => unsigned_cell(r.u64()?),
        TINY => Cell::Int(r.u8()? as i8 as i64),
        SHORT | YEAR => Cell::Int(r.u16()? as i16 as i64),
        LONG | INT24 => Cell::Int(r.u32()? as i32 as i64),
        LONGLONG => Cell::Int(r.u64()? as i64),
        FLOAT => Cell::Float(f32_decimal(r.f32()?)),
        DOUBLE => Cell::Float(r.f64()?),
        DATE | DATETIME | TIMESTAMP => {
            // Consome EXATAMENTE `len` bytes (sub-leitor), para um `len` malformado
            // não desalinhar as colunas seguintes. DATE não tem componente de hora.
            let len = r.u8()? as usize;
            let mut br = Reader::new(r.bytes(len)?);
            let with_time = type_code != DATE;
            let year = if len >= 2 { br.u16()? } else { 0 };
            let month = if len >= 3 { br.u8()? } else { 0 };
            let day = if len >= 4 { br.u8()? } else { 0 };
            let (mut h, mut mi, mut s, mut micro) = (0u8, 0u8, 0u8, 0u32);
            if len >= 7 {
                h = br.u8()?;
                mi = br.u8()?;
                s = br.u8()?;
            }
            if len >= 11 {
                micro = br.u32()?;
            }
            let date = format!("{year:04}-{month:02}-{day:02}");
            Cell::Text(if !with_time {
                date
            } else {
                let base = format!("{date} {h:02}:{mi:02}:{s:02}");
                if micro > 0 { format!("{base}.{micro:06}") } else { base }
            })
        }
        TIME => {
            let len = r.u8()? as usize;
            let mut br = Reader::new(r.bytes(len)?);
            if len == 0 {
                Cell::Text("00:00:00".to_string())
            } else {
                let neg = br.u8()? != 0; // offset 0
                let days = if len >= 5 { br.u32()? } else { 0 };
                let h = if len >= 6 { br.u8()? as u32 } else { 0 }.saturating_add(days.saturating_mul(24));
                let mi = if len >= 7 { br.u8()? } else { 0 };
                let s = if len >= 8 { br.u8()? } else { 0 };
                let micro = if len >= 12 { br.u32()? } else { 0 };
                let sign = if neg { "-" } else { "" };
                let base = format!("{sign}{h:02}:{mi:02}:{s:02}");
                Cell::Text(if micro > 0 { format!("{base}.{micro:06}") } else { base })
            }
        }
        // strings/blobs/decimal/json/bit/… → lenenc-string.
        _ => {
            let raw = r.lenenc_str()?.unwrap_or(&[]);
            let is_binary = charset == CHARSET_BINARY
                && matches!(type_code, TINY_BLOB | MEDIUM_BLOB | LONG_BLOB | BLOB | VAR_STRING | STRING | VARCHAR);
            if is_binary {
                Cell::Bytes(raw.to_vec())
            } else {
                Cell::Text(String::from_utf8_lossy(raw).into_owned())
            }
        }
    })
}

impl Conn {
    /// Liga-se a um servidor MySQL/MariaDB e completa o *handshake* + autenticação.
    /// `sslmode` rege a negociação TLS (semântica do `libmysqlclient`).
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        database: &str,
        password: &str,
        connect_timeout_ms: u64,
        read_timeout_ms: u64,
        sslmode: SslMode,
    ) -> io::Result<Conn> {
        let stream = if connect_timeout_ms > 0 {
            let addr = (host, port)
                .to_socket_addrs_first()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve {host}:{port}")))?;
            TcpStream::connect_timeout(&addr, Duration::from_millis(connect_timeout_ms))?
        } else {
            TcpStream::connect((host, port))?
        };
        stream.set_nodelay(true).ok();
        if read_timeout_ms > 0 {
            stream.set_read_timeout(Some(Duration::from_millis(read_timeout_ms)))?;
        }
        let mut conn = Conn {
            transport: Transport::Plain(stream),
            seq: StdCell::new(0),
            capabilities: 0,
            server_version: String::new(),
        };
        conn.handshake(host, user, database, password, sslmode)?;
        Ok(conn)
    }

    /// Versão do servidor (do *handshake* inicial).
    pub fn server_version(&self) -> &str {
        &self.server_version
    }

    // ── Handshake + autenticação ─────────────────────────────────────────────
    fn handshake(
        &mut self,
        host: &str,
        user: &str,
        database: &str,
        password: &str,
        sslmode: SslMode,
    ) -> io::Result<()> {
        let (_seq, payload) = self.read_packet()?;
        let mut r = Reader::new(&payload);

        let protocol = r.u8()?;
        if protocol == 0xff {
            return Err(parse_err_packet(&payload[1..]));
        }
        if protocol != 10 {
            return Err(proto(&format!("unsupported MySQL protocol version {protocol} (need 10)")));
        }
        self.server_version = String::from_utf8_lossy(r.cstr()?).into_owned();
        let _conn_id = r.u32()?;
        let mut scramble = r.bytes(8)?.to_vec(); // auth-plugin-data-part-1
        r.skip(1)?; // filler
        let cap_low = r.u16()? as u32;
        let mut server_caps = cap_low;
        let mut auth_plugin = String::from("mysql_native_password");
        if r.remaining() > 0 {
            let _charset = r.u8()?;
            let _status = r.u16()?;
            let cap_high = r.u16()? as u32;
            server_caps |= cap_high << 16;
            let auth_data_len = r.u8()? as usize;
            r.skip(10)?; // reserved
            if server_caps & CLIENT_SECURE_CONNECTION != 0 {
                // part-2: pelo menos 13 bytes; usamos (auth_data_len - 8) sem o NUL final.
                // Sem `.min(remaining)`: um handshake truncado → erro explícito (o
                // `bytes` faz bounds-check), em vez de um scramble curto silencioso.
                let part2_len = auth_data_len.saturating_sub(8).max(13);
                let part2 = r.bytes(part2_len)?;
                // o último byte é um NUL terminador → descarta-se.
                let take = part2.len().saturating_sub(1);
                scramble.extend_from_slice(&part2[..take]);
            }
            if server_caps & CLIENT_PLUGIN_AUTH != 0 && r.remaining() > 0 {
                auth_plugin = String::from_utf8_lossy(r.cstr()?).into_owned();
            }
        }

        // Capacidades do cliente (só as que o servidor também anuncia, quando aplicável).
        let mut caps = CLIENT_PROTOCOL_41
            | CLIENT_LONG_PASSWORD
            | CLIENT_LONG_FLAG
            | CLIENT_TRANSACTIONS
            | CLIENT_SECURE_CONNECTION
            | CLIENT_PLUGIN_AUTH
            | CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA
            | CLIENT_LOCAL_FILES; // necessário para LOAD DATA LOCAL INFILE (ver `load_data`)
        if server_caps & CLIENT_DEPRECATE_EOF != 0 {
            caps |= CLIENT_DEPRECATE_EOF;
        }
        if !database.is_empty() && server_caps & CLIENT_CONNECT_WITH_DB != 0 {
            caps |= CLIENT_CONNECT_WITH_DB;
        }

        // ── Negociação TLS (entre o Handshake v10 e o HandshakeResponse41) ──────
        // Se o modo quer TLS e o servidor anuncia CLIENT_SSL, enviamos um SSLRequest
        // (os primeiros 32 bytes do HandshakeResponse41, sem user/auth) e fazemos o
        // *handshake* rustls sobre o mesmo socket antes da resposta completa.
        let server_supports_ssl = server_caps & CLIENT_SSL != 0;
        let want_tls = sslmode != SslMode::Disabled;
        if want_tls && server_supports_ssl {
            caps |= CLIENT_SSL;
            self.send_ssl_request(caps)?;
            self.upgrade_to_tls(host, sslmode)?;
        } else if want_tls && sslmode != SslMode::Preferred {
            // required/verify_* sem suporte do servidor → erro explícito (sem downgrade).
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "server does not advertise CLIENT_SSL, but sslmode requires TLS",
            ));
        }
        self.capabilities = caps;

        let auth_response = self.compute_auth(&auth_plugin, password, &scramble)?;
        self.send_handshake_response(caps, user, database, &auth_response, &auth_plugin)?;

        // Resposta do servidor à autenticação.
        self.read_auth_result(password, &auth_plugin)
    }

    /// Envia o **SSLRequest**: os primeiros 32 bytes do HandshakeResponse41 só —
    /// `capability_flags (4 LE, com CLIENT_SSL) | max_packet (4 LE) | charset (1) |
    /// 23 bytes a zero`. Sem username nem auth-data. Vai com o `seq` corrente (1).
    fn send_ssl_request(&self, caps: u32) -> io::Result<()> {
        let mut b = Buf::default();
        b.u32(caps);
        b.u32(16 * 1024 * 1024); // max packet
        b.u8(45); // charset utf8mb4_general_ci
        b.zeros(23); // reserved
        debug_assert_eq!(b.b.len(), 32);
        self.write_packet(&b.b)
    }

    /// Faz o *handshake* rustls sobre o `TcpStream` atual e substitui o transporte
    /// pelo túnel TLS. Só chamado quando o transporte ainda é `Plain`.
    fn upgrade_to_tls(&mut self, host: &str, sslmode: SslMode) -> io::Result<()> {
        let tcp = match &self.transport {
            Transport::Plain(s) => {
                let c = s.try_clone()?;
                // Em Windows o timeout fica no descritor onde se pôs: o clone nasce sem ele.
                c.set_read_timeout(s.read_timeout()?)?;
                c
            }
            Transport::Tls(_) => return Ok(()),    // já encriptado (não deveria acontecer)
        };
        let verify = sslmode.verifies_chain();
        let verify_hostname = sslmode == SslMode::VerifyIdentity;
        let tls = tls_wrap(tcp, host, verify, verify_hostname)?;
        self.transport = Transport::Tls(RefCell::new(Box::new(tls)));
        Ok(())
    }

    /// Calcula a resposta de autenticação para o *plugin* pedido.
    fn compute_auth(&self, plugin: &str, password: &str, scramble: &[u8]) -> io::Result<Vec<u8>> {
        match plugin {
            "mysql_native_password" | "" => Ok(native_password_scramble(password, scramble)),
            "caching_sha2_password" => Ok(caching_sha2_scramble(password, scramble)),
            "mysql_clear_password" => {
                // O cleartext só é seguro sobre TLS. Sobre um canal encriptado enviamos a
                // password com NUL terminador (o servidor confia no canal). Sobre texto-em-
                // claro recusamos (proteção contra MITM) — nunca falha em silêncio.
                if self.transport.is_tls() {
                    let mut resp = password.as_bytes().to_vec();
                    resp.push(0);
                    Ok(resp)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "server requested mysql_clear_password, which sends the password in \
                         cleartext; refused on a non-TLS connection (use sslmode=required or higher)",
                    ))
                }
            }
            other => Err(auth_unsupported(other)),
        }
    }

    fn send_handshake_response(
        &self,
        caps: u32,
        user: &str,
        database: &str,
        auth_response: &[u8],
        auth_plugin: &str,
    ) -> io::Result<()> {
        let mut b = Buf::default();
        b.u32(caps);
        b.u32(16 * 1024 * 1024); // max packet
        b.u8(45); // charset utf8mb4_general_ci
        b.zeros(23); // reserved
        b.cstr(user.as_bytes());
        if caps & CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA != 0 {
            b.lenenc_str(auth_response);
        } else {
            b.u8(auth_response.len() as u8);
            b.raw(auth_response);
        }
        if caps & CLIENT_CONNECT_WITH_DB != 0 {
            b.cstr(database.as_bytes());
        }
        if caps & CLIENT_PLUGIN_AUTH != 0 {
            b.cstr(auth_plugin.as_bytes());
        }
        self.write_packet(&b.b)
    }

    /// Lê o resultado da autenticação, tratando o `AuthSwitchRequest` e o
    /// `caching_sha2` (fast-auth). `OK` → sucesso; `ERR` → erro explícito.
    fn read_auth_result(&self, password: &str, plugin: &str) -> io::Result<()> {
        let mut cur_plugin = plugin.to_string();
        loop {
            let (_seq, payload) = self.read_packet()?;
            match payload.first().copied() {
                Some(0x00) => return Ok(()), // OK
                Some(0xff) => return Err(parse_err_packet(&payload[1..])),
                // AuthSwitchRequest: 0xfe | plugin-name NUL | auth-data
                Some(0xfe) => {
                    let mut r = Reader::new(&payload[1..]);
                    cur_plugin = String::from_utf8_lossy(r.cstr()?).into_owned();
                    let mut cur_scramble = r.bytes(r.remaining())?.to_vec();
                    // o auth-data costuma trazer um NUL final → remove-se.
                    if cur_scramble.last() == Some(&0) {
                        cur_scramble.pop();
                    }
                    let resp = self.compute_auth(&cur_plugin, password, &cur_scramble)?;
                    self.write_packet(&resp)?;
                }
                // AuthMoreData (caching_sha2): 0x01 | status
                Some(0x01) => {
                    let status = payload.get(1).copied().unwrap_or(0);
                    match status {
                        0x03 => { /* fast auth success → segue para o OK */ }
                        0x04 => {
                            // Full authentication: o servidor não tinha a password em cache.
                            // Sobre TLS, basta enviar a password em claro (NUL-terminada) —
                            // o canal encriptado dispensa o RSA. Sobre texto-em-claro recusamos.
                            if self.transport.is_tls() {
                                let mut resp = password.as_bytes().to_vec();
                                resp.push(0);
                                self.write_packet(&resp)?;
                            } else {
                                return Err(io::Error::new(
                                    io::ErrorKind::Unsupported,
                                    "caching_sha2_password full authentication requires TLS or RSA \
                                     (RSA not supported over plain TCP) — use sslmode=required or \
                                     higher, a user with mysql_native_password, or connect after the \
                                     server cached the password",
                                ));
                            }
                        }
                        other => {
                            return Err(proto(&format!("unexpected caching_sha2 status 0x{other:02x}")));
                        }
                    }
                    let _ = &cur_plugin; // mantém o nome do plugin para diagnóstico
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected auth response byte {:?}",
                        other.map(|b| format!("0x{b:02x}"))
                    )))
                }
            }
        }
    }

    // ── Simple Query (protocolo de texto) ────────────────────────────────────

    /// Executa `sql` via `COM_QUERY` e recolhe o resultado.
    pub fn query(&self, sql: &str) -> io::Result<QueryResult> {
        self.seq.set(0);
        let mut cmd = Vec::with_capacity(sql.len() + 1);
        cmd.push(0x03); // COM_QUERY
        cmd.extend_from_slice(sql.as_bytes());
        self.write_packet(&cmd)?;

        let (_seq, first) = self.read_packet()?;
        match first.first().copied() {
            // OK packet (sem result set): INSERT/UPDATE/DDL. O header 0x00 é SEMPRE um
            // OK (a contagem de colunas de um SELECT nunca é 0); o `0xfe` curto é o
            // EOF/OK (resultado vazio / DEPRECATE_EOF). NÃO usar `len < 9` para o 0x00:
            // um OK com last_insert_id/affected ≥ 251 ocupa ≥ 9 bytes.
            Some(0x00) => Ok(parse_ok(&first)),
            Some(0xfe) if first.len() < 9 => Ok(parse_ok(&first)),
            Some(0xff) => Err(parse_err_packet(&first[1..])),
            Some(0xfb) => Err(proto("LOCAL INFILE not supported")),
            _ => {
                // column_count + definições + linhas.
                let mut r = Reader::new(&first);
                let col_count = r.lenenc_int()?.ok_or_else(|| proto("bad column count"))? as usize;
                if col_count > 100_000 {
                    return Err(proto("absurd column count")); // teto anti-DoS
                }
                let mut cols = Vec::with_capacity(col_count);
                for _ in 0..col_count {
                    let (_s, def) = self.read_packet()?;
                    cols.push(parse_column_def(&def)?);
                }
                // Sem CLIENT_DEPRECATE_EOF há um EOF a seguir às colunas.
                if self.capabilities & CLIENT_DEPRECATE_EOF == 0 {
                    let _ = self.read_packet()?; // EOF
                }
                self.read_rows(cols)
            }
        }
    }

    fn read_rows(&self, cols: Vec<ColumnDef>) -> io::Result<QueryResult> {
        let mut res = QueryResult {
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            ..Default::default()
        };
        loop {
            let (_seq, payload) = self.read_packet()?;
            match payload.first().copied() {
                // Terminador: EOF/OK (0xfe com payload curto).
                Some(0xfe) if payload.len() < 9 => {
                    let (a, lid) = self.terminator_meta(&payload);
                    res.affected = a;
                    res.last_insert_id = lid;
                    return Ok(res);
                }
                Some(0xff) => return Err(parse_err_packet(&payload[1..])),
                _ => {
                    let mut r = Reader::new(&payload);
                    let mut row = Vec::with_capacity(cols.len());
                    for c in &cols {
                        match r.lenenc_str()? {
                            None => row.push(Cell::Null),
                            Some(raw) => row.push(decode_text(c.type_code, c.charset, raw)),
                        }
                    }
                    res.rows.push(row);
                }
            }
        }
    }

    /// Metadados de um pacote terminador de result-set. Com `CLIENT_DEPRECATE_EOF` o
    /// terminador é um OK packet (traz `affected`/`last_insert_id`); sem ele é um EOF
    /// clássico (só `warnings`+`status`), que não tem essa informação → `(0, 0)`.
    fn terminator_meta(&self, payload: &[u8]) -> (i64, Cell) {
        if self.capabilities & CLIENT_DEPRECATE_EOF != 0 {
            let ok = parse_ok(payload);
            (ok.affected, ok.last_insert_id)
        } else {
            (0, Cell::Int(0))
        }
    }

    /// **Prepared statement** (`COM_STMT_PREPARE`/`EXECUTE`/`CLOSE`): query
    /// *parametrizada* (binário) — os valores vão **separados** do SQL (defesa total
    /// contra injeção). `params` em formato texto (`None` = NULL); o servidor converte.
    pub fn query_params(&self, sql: &str, params: &[Option<String>]) -> io::Result<QueryResult> {
        let (stmt_id, num_params) = self.stmt_prepare(sql)?;
        if params.len() != num_params {
            // fecha o statement antes de falhar (não vaza recursos no servidor).
            self.stmt_close(stmt_id);
            return Err(proto(&format!(
                "prepared statement expects {num_params} parameters, got {}",
                params.len()
            )));
        }
        let res = self.stmt_execute(stmt_id, params);
        self.stmt_close(stmt_id);
        res
    }

    /// **Cursor server-side** (read-only): prepara `sql`, executa com
    /// `CURSOR_TYPE_READ_ONLY` e puxa as linhas em lotes de `batch` via `COM_STMT_FETCH`,
    /// mantendo baixo o pico de memória do **servidor** para result-sets grandes. Devolve
    /// o result-set completo (mesma forma que `query_params`).
    ///
    /// Nem toda a query aceita cursor (ex.: DML, ou queries que o servidor materializa
    /// na mesma). Se o servidor não devolver um result-set adequado, o caminho normal é
    /// usado de forma transparente — ver `stmt_execute_inner`/`fetch_cursor`.
    pub fn query_cursor(
        &self,
        sql: &str,
        params: &[Option<String>],
        batch: u32,
    ) -> io::Result<QueryResult> {
        let (stmt_id, num_params) = self.stmt_prepare(sql)?;
        if params.len() != num_params {
            self.stmt_close(stmt_id);
            return Err(proto(&format!(
                "prepared statement expects {num_params} parameters, got {}",
                params.len()
            )));
        }
        let res = self.stmt_execute_inner(stmt_id, params, CURSOR_TYPE_READ_ONLY, batch);
        self.stmt_close(stmt_id);
        res
    }

    /// **Bulk load** via `LOAD DATA LOCAL INFILE` — o equivalente MySQL ao `COPY FROM
    /// STDIN` do Postgres. Muito mais rápido do que N `INSERT`s: as linhas vão para o
    /// servidor num *stream* de pacotes (sem parsing de SQL por linha).
    ///
    /// `rows` é uma lista de linhas, cada uma uma lista de campos (`None` = NULL). Os
    /// campos são codificados no formato default do MySQL (`FIELDS TERMINATED BY '\t'
    /// ESCAPED BY '\\'`, `LINES TERMINATED BY '\n'`, `\N` = NULL) por
    /// `encode_load_payload`, com escape de TAB/newline/backslash. Devolve as linhas
    /// afetadas (= linhas carregadas).
    ///
    /// Protocolo: envia-se um `COM_QUERY` com o statement `LOAD DATA LOCAL INFILE`; o
    /// servidor responde com um **LOCAL INFILE request** (1.º byte `0xFB` + nome do
    /// ficheiro). O cliente envia então o conteúdo do ficheiro (1+ pacotes), seguido de
    /// um **pacote vazio** a marcar EOF, e lê o `OK` final.
    ///
    /// REQUISITO DO SERVIDOR: `local_infile` tem de estar ON no servidor (ex.:
    /// `SET GLOBAL local_infile=1` ou arrancar com `--local-infile=1`). Caso contrário
    /// o servidor responde com um `ERR` em vez do request `0xFB`, que é convertido num
    /// erro legível (sem falhar em silêncio).
    pub fn load_data(
        &self,
        table: &str,
        rows: &[Vec<Option<String>>],
        opts: &LoadDataOpts,
    ) -> io::Result<i64> {
        // Codifica TODAS as linhas no payload do ficheiro antes de tocar na rede.
        let payload = encode_load_payload(rows, opts);
        let sql = build_load_data_sql(table, opts);

        // 1) COM_QUERY com o statement LOAD DATA LOCAL INFILE.
        self.seq.set(0);
        let mut cmd = Vec::with_capacity(sql.len() + 1);
        cmd.push(0x03); // COM_QUERY
        cmd.extend_from_slice(sql.as_bytes());
        self.write_packet(&cmd)?;

        // 2) Resposta do servidor: deve ser o LOCAL INFILE request (0xFB ...).
        //    Um ERR aqui = `local_infile` desligado / sem permissão / SQL inválido.
        let (_seq, first) = self.read_packet()?;
        match first.first().copied() {
            Some(0xfb) => { /* LOCAL INFILE request — o resto do pacote é o nome do
                              ficheiro, que ignoramos (foi o nosso dummy). */ }
            Some(0xff) => return Err(parse_err_packet(&first[1..])),
            // Improvável (LOAD DATA não devolve result-set), mas explícito na mesma.
            other => {
                return Err(proto(&format!(
                    "expected a LOCAL INFILE request (0xFB) from server, got header {:?} \
                     (is local_infile enabled on the server?)",
                    other.map(|b| format!("0x{b:02x}"))
                )))
            }
        }

        // 3) Envia o conteúdo do ficheiro. `write_packet` já fragmenta em 16 MiB se
        //    preciso; só enviamos um pacote (vazio é proibido aqui — seria o EOF).
        if !payload.is_empty() {
            self.write_packet(&payload)?;
        }
        // 4) Pacote VAZIO a sinalizar o fim do ficheiro.
        self.write_packet(&[])?;

        // 5) OK final (linhas afetadas).
        let (_s, ok) = self.read_packet()?;
        match ok.first().copied() {
            Some(0x00) => Ok(parse_ok(&ok).affected),
            Some(0xfe) if ok.len() < 9 => Ok(parse_ok(&ok).affected),
            Some(0xff) => Err(parse_err_packet(&ok[1..])),
            other => Err(proto(&format!("unexpected LOAD DATA result header {other:?}"))),
        }
    }

    /// COM_STMT_PREPARE → `(statement_id, num_params)`. Descarta as definições.
    fn stmt_prepare(&self, sql: &str) -> io::Result<(u32, usize)> {
        self.seq.set(0);
        let mut cmd = Vec::with_capacity(sql.len() + 1);
        cmd.push(0x16); // COM_STMT_PREPARE
        cmd.extend_from_slice(sql.as_bytes());
        self.write_packet(&cmd)?;

        let (_s, payload) = self.read_packet()?;
        match payload.first().copied() {
            Some(0xff) => return Err(parse_err_packet(&payload[1..])),
            Some(0x00) => {}
            other => return Err(proto(&format!("unexpected prepare response {other:?}"))),
        }
        let mut r = Reader::new(&payload);
        r.skip(1)?; // status 0x00
        let stmt_id = r.u32()?;
        let num_columns = r.u16()? as usize;
        let num_params = r.u16()? as usize;
        // descarta as definições de parâmetros e colunas (sem EOF com DEPRECATE_EOF).
        for _ in 0..num_params {
            let _ = self.read_packet()?;
        }
        for _ in 0..num_columns {
            let _ = self.read_packet()?;
        }
        Ok((stmt_id, num_params))
    }

    /// COM_STMT_EXECUTE com `params` (todos enviados como strings; o servidor converte).
    /// Caminho normal (sem cursor): o servidor devolve o result-set inteiro.
    fn stmt_execute(&self, stmt_id: u32, params: &[Option<String>]) -> io::Result<QueryResult> {
        self.stmt_execute_inner(stmt_id, params, CURSOR_TYPE_NO_CURSOR, 0)
    }

    /// COM_STMT_EXECUTE com tipo de cursor e tamanho de lote configuráveis. Com
    /// `cursor = CURSOR_TYPE_READ_ONLY` o servidor abre um cursor e responde às colunas
    /// com um EOF (sem linhas); as linhas são puxadas por `fetch_cursor` em lotes de
    /// `batch`. Com `CURSOR_TYPE_NO_CURSOR` comporta-se como antes.
    fn stmt_execute_inner(
        &self,
        stmt_id: u32,
        params: &[Option<String>],
        cursor: u8,
        batch: u32,
    ) -> io::Result<QueryResult> {
        self.seq.set(0);
        let mut b = Buf::default();
        b.u8(0x17); // COM_STMT_EXECUTE
        b.u32(stmt_id);
        b.u8(cursor); // flags = tipo de cursor
        b.u32(1); // iteration count
        if !params.is_empty() {
            // NULL bitmap.
            let nb = params.len().div_ceil(8);
            let mut bitmap = vec![0u8; nb];
            for (i, p) in params.iter().enumerate() {
                if p.is_none() {
                    bitmap[i / 8] |= 1 << (i % 8);
                }
            }
            b.raw(&bitmap);
            b.u8(1); // new-params-bound flag
            // tipos: VAR_STRING para não-nulos, NULL para nulos (unsigned=0).
            for p in params {
                let type_code = if p.is_some() { coltype::VAR_STRING } else { coltype::NULL };
                b.u8(type_code);
                b.u8(0);
            }
            // valores (só os não-nulos), como lenenc-string.
            for p in params.iter().flatten() {
                b.lenenc_str(p.as_bytes());
            }
        }
        self.write_packet(&b.b)?;

        // Resposta: OK (DML) ou result set binário.
        let (_s, first) = self.read_packet()?;
        match first.first().copied() {
            Some(0x00) => Ok(parse_ok(&first)),
            Some(0xfe) if first.len() < 9 => Ok(parse_ok(&first)),
            Some(0xff) => Err(parse_err_packet(&first[1..])),
            _ => {
                let mut r = Reader::new(&first);
                let col_count = r.lenenc_int()?.ok_or_else(|| proto("bad column count"))? as usize;
                if col_count > 100_000 {
                    return Err(proto("absurd column count"));
                }
                let mut cols = Vec::with_capacity(col_count);
                for _ in 0..col_count {
                    let (_s, def) = self.read_packet()?;
                    cols.push(parse_column_def(&def)?);
                }
                if cursor == CURSOR_TYPE_READ_ONLY {
                    // Com cursor o servidor envia SEMPRE um EOF/OK após as colunas (mesmo
                    // com DEPRECATE_EOF), sem linhas. As linhas vêm depois via STMT_FETCH.
                    let (_s, eof) = self.read_packet()?;
                    if eof.first().copied() == Some(0xff) {
                        return Err(parse_err_packet(&eof[1..]));
                    }
                    self.fetch_cursor(stmt_id, cols, batch)
                } else {
                    if self.capabilities & CLIENT_DEPRECATE_EOF == 0 {
                        let _ = self.read_packet()?; // EOF após colunas
                    }
                    self.read_binary_rows(cols)
                }
            }
        }
    }

    fn read_binary_rows(&self, cols: Vec<ColumnDef>) -> io::Result<QueryResult> {
        let mut res = QueryResult {
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            ..Default::default()
        };
        loop {
            let (_s, payload) = self.read_packet()?;
            match payload.first().copied() {
                Some(0xfe) if payload.len() < 9 => {
                    let (a, lid) = self.terminator_meta(&payload);
                    res.affected = a;
                    res.last_insert_id = lid;
                    return Ok(res);
                }
                Some(0xff) => return Err(parse_err_packet(&payload[1..])),
                Some(0x00) => {
                    let row = decode_binary_row(&payload, &cols)?;
                    res.rows.push(row);
                }
                other => return Err(proto(&format!("unexpected binary row header {other:?}"))),
            }
        }
    }

    /// Puxa todas as linhas de um cursor read-only via `COM_STMT_FETCH`, em lotes de
    /// `batch` linhas, até o servidor marcar `SERVER_STATUS_LAST_ROW_SENT` no EOF/OK que
    /// termina cada lote. Mantém o pico de memória do **servidor** baixo (não materializa
    /// o result-set inteiro) — o cliente continua a devolver a lista completa.
    fn fetch_cursor(
        &self,
        stmt_id: u32,
        cols: Vec<ColumnDef>,
        batch: u32,
    ) -> io::Result<QueryResult> {
        let mut res = QueryResult {
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            ..Default::default()
        };
        // `batch = 0` não faz sentido (o servidor não devolveria nada); usa 1 no mínimo.
        let fetch_n = batch.max(1);
        loop {
            // COM_STMT_FETCH: 0x1c | stmt_id (u32 LE) | num_rows (u32 LE).
            self.seq.set(0);
            let mut b = Buf::default();
            b.u8(0x1c);
            b.u32(stmt_id);
            b.u32(fetch_n);
            self.write_packet(&b.b)?;

            // Resposta: 0+ linhas binárias terminadas por um EOF/OK que traz o server
            // status (com o bit LAST_ROW_SENT quando acabou) ou um ERR.
            let last = loop {
                let (_s, payload) = self.read_packet()?;
                match payload.first().copied() {
                    Some(0xff) => return Err(parse_err_packet(&payload[1..])),
                    // EOF/OK terminador do lote.
                    Some(0xfe) if payload.len() < 9 => {
                        let deprecate = self.capabilities & CLIENT_DEPRECATE_EOF != 0;
                        let status = eof_status(&payload, deprecate);
                        break status & SERVER_STATUS_LAST_ROW_SENT != 0;
                    }
                    Some(0x00) => {
                        let row = decode_binary_row(&payload, &cols)?;
                        res.rows.push(row);
                    }
                    other => {
                        return Err(proto(&format!("unexpected fetch row header {other:?}")))
                    }
                }
            };
            if last {
                return Ok(res);
            }
        }
    }


    fn stmt_close(&self, stmt_id: u32) {
        self.seq.set(0);
        let mut b = Buf::default();
        b.u8(0x19); // COM_STMT_CLOSE
        b.u32(stmt_id);
        let _ = self.write_packet(&b.b); // sem resposta
    }

    /// Fecha a ligação (`COM_QUIT`).
    pub fn close(&self) {
        self.seq.set(0);
        let _ = self.write_packet(&[0x01]); // COM_QUIT
        self.transport.shutdown();
    }

    // ── Camada de pacotes (framing: 3 bytes len LE + 1 byte seq) ─────────────

    fn write_packet(&self, payload: &[u8]) -> io::Result<()> {
        // Divide em pacotes de até (2^24 - 1) bytes (raro nos comandos do cliente).
        // Se o comprimento for múltiplo EXATO de 0xffffff, é preciso um pacote final de
        // comprimento 0 a marcar o fim — senão o servidor fica à espera de mais.
        let mut rest = payload;
        loop {
            let chunk_len = rest.len().min(0xff_ffff);
            let mut hdr = [0u8; 4];
            hdr[0] = (chunk_len & 0xff) as u8;
            hdr[1] = ((chunk_len >> 8) & 0xff) as u8;
            hdr[2] = ((chunk_len >> 16) & 0xff) as u8;
            hdr[3] = self.seq.get();
            self.seq.set(self.seq.get().wrapping_add(1));
            self.transport.write_all(&hdr)?;
            self.transport.write_all(&rest[..chunk_len])?;
            if chunk_len < 0xff_ffff {
                return Ok(());
            }
            rest = &rest[chunk_len..];
            // rest vazio aqui ⇒ o último chunk foi exatamente 0xffffff: continua o loop
            // para emitir o pacote terminador de comprimento 0.
        }
    }

    /// Lê um pacote lógico (junta os fragmentos de 16 MiB, se houver).
    fn read_packet(&self) -> io::Result<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        loop {
            let mut hdr = [0u8; 4];
            self.transport.read_exact(&mut hdr)?;
            let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
            self.seq.set(hdr[3].wrapping_add(1));
            // Teto anti-DoS: um pacote lógico acima de 256 MiB é recusado.
            if out.len() + len > 256 * 1024 * 1024 {
                return Err(proto("server packet too large"));
            }
            let start = out.len();
            out.resize(start + len, 0);
            self.transport.read_exact(&mut out[start..])?;
            if len < 0xff_ffff {
                return Ok((hdr[3], out));
            }
        }
    }
}

/// `mysql_native_password`: `SHA1(pw) XOR SHA1(scramble + SHA1(SHA1(pw)))`.
/// Password vazia → resposta vazia.
fn native_password_scramble(password: &str, scramble: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let pw = password.as_bytes();
    let sha1_pw = crate::hash::sha1(pw);
    let sha1_sha1_pw = crate::hash::sha1(&sha1_pw);
    let mut salted = scramble.to_vec();
    salted.extend_from_slice(&sha1_sha1_pw);
    let salted_hash = crate::hash::sha1(&salted);
    sha1_pw.iter().zip(salted_hash.iter()).map(|(a, b)| a ^ b).collect()
}

/// `caching_sha2_password` (fast-auth): `SHA256(pw) XOR SHA256(SHA256(SHA256(pw)) + scramble)`.
fn caching_sha2_scramble(password: &str, scramble: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let pw = password.as_bytes();
    let h1 = crate::hash::sha256(pw);
    let h2 = crate::hash::sha256(&h1);
    let mut salted = h2.to_vec();
    salted.extend_from_slice(scramble);
    let h3 = crate::hash::sha256(&salted);
    h1.iter().zip(h3.iter()).map(|(a, b)| a ^ b).collect()
}

/// Escapa um campo para o formato de ficheiro do `LOAD DATA` (default do MySQL):
/// o caráter de escape, o separador de campos e o terminador de linha precisam de ser
/// precedidos pelo escape para não serem interpretados como estrutura. Um `NULL` (no
/// chamador) vira `<escape>N` (ex.: `\N`).
fn escape_field(out: &mut Vec<u8>, field: &str, opts: &LoadDataOpts) {
    let mut esc_buf = [0u8; 4];
    let esc = opts.escape.encode_utf8(&mut esc_buf).as_bytes().to_vec();
    let bytes = field.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Sequência a escapar a partir desta posição? (escape > field-term > line-term;
        // verifica-se também o NUL e o `\0`-style nunca aqui, só estes três marcadores.)
        let matched = if bytes[i..].starts_with(&esc) {
            Some(esc.len())
        } else if !opts.field_term.is_empty() && bytes[i..].starts_with(opts.field_term.as_bytes()) {
            Some(opts.field_term.len())
        } else if !opts.line_term.is_empty() && bytes[i..].starts_with(opts.line_term.as_bytes()) {
            Some(opts.line_term.len())
        } else {
            None
        };
        match matched {
            Some(len) => {
                out.extend_from_slice(&esc);
                out.extend_from_slice(&bytes[i..i + len]);
                i += len;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
}

/// Codifica `rows` no payload de ficheiro do `LOAD DATA LOCAL INFILE`: campos separados
/// por `field_term`, linhas por `line_term`, `NULL` como `<escape>N`, com escape de
/// `escape`/`field_term`/`line_term` dentro de cada campo. Round-trip testado.
fn encode_load_payload(rows: &[Vec<Option<String>>], opts: &LoadDataOpts) -> Vec<u8> {
    let mut out = Vec::new();
    let mut esc_buf = [0u8; 4];
    let esc = opts.escape.encode_utf8(&mut esc_buf).as_bytes().to_vec();
    for row in rows {
        for (i, field) in row.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(opts.field_term.as_bytes());
            }
            match field {
                // NULL = `<escape>N` (default `\N`).
                None => {
                    out.extend_from_slice(&esc);
                    out.push(b'N');
                }
                Some(s) => escape_field(&mut out, s, opts),
            }
        }
        out.extend_from_slice(opts.line_term.as_bytes());
    }
    out
}

/// Escapa uma string para uma string-literal SQL entre plicas (`'...'`): duplica a
/// plica e escapa a barra invertida. Usado só para os terminadores no statement.
fn sql_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// Constrói o statement `LOAD DATA LOCAL INFILE` correspondente ao payload de
/// `encode_load_payload`. Usa o nome de ficheiro dummy `ayize://memory` (o conteúdo
/// vem do *stream* do cliente, não do disco). O nome da tabela é citado com crases.
fn build_load_data_sql(table: &str, opts: &LoadDataOpts) -> String {
    // Crases na tabela; uma crase no nome é duplicada (defesa contra injeção no ident).
    let quoted_table = format!("`{}`", table.replace('`', "``"));
    let mut esc_buf = [0u8; 4];
    let esc_str: String = opts.escape.encode_utf8(&mut esc_buf).to_string();
    let mut sql = format!(
        "LOAD DATA LOCAL INFILE 'ayize://memory' INTO TABLE {quoted_table} \
         FIELDS TERMINATED BY {} ESCAPED BY {} LINES TERMINATED BY {}",
        sql_quote(&opts.field_term),
        sql_quote(&esc_str),
        sql_quote(&opts.line_term),
    );
    if !opts.columns.is_empty() {
        let cols: Vec<String> =
            opts.columns.iter().map(|c| format!("`{}`", c.replace('`', "``"))).collect();
        sql.push_str(&format!(" ({})", cols.join(", ")));
    }
    sql
}

/// Lê o `server status` (u16 LE) de um pacote EOF/OK terminador. Com
/// `deprecate_eof` o terminador é um OK packet (`header | affected(lenenc) |
/// last_id(lenenc) | status(u16)`); sem ele é um EOF clássico (`0xfe | warnings(u16) |
/// status(u16)`). Devolve 0 se não conseguir ler.
fn eof_status(payload: &[u8], deprecate_eof: bool) -> u16 {
    let mut r = Reader::new(payload);
    let _ = r.u8(); // header (0xfe/0x00)
    if deprecate_eof {
        let _ = r.lenenc_int(); // affected
        let _ = r.lenenc_int(); // last_insert_id
    } else {
        let _ = r.u16(); // warnings
    }
    r.u16().unwrap_or(0)
}

/// Descodifica uma linha do protocolo binário (pacote começado por 0x00) → células.
/// Layout: `0x00 | NULL-bitmap (ceil((n+2)/8) bytes, offset de 2 bits) | valores`.
fn decode_binary_row(payload: &[u8], cols: &[ColumnDef]) -> io::Result<Vec<Cell>> {
    let mut r = Reader::new(payload);
    r.skip(1)?; // header 0x00
    let nb = (cols.len() + 2).div_ceil(8);
    let bitmap = r.bytes(nb)?.to_vec();
    let mut row = Vec::with_capacity(cols.len());
    for (i, c) in cols.iter().enumerate() {
        let bit = i + 2;
        if bitmap[bit / 8] & (1 << (bit % 8)) != 0 {
            row.push(Cell::Null);
        } else {
            row.push(decode_binary(c.type_code, c.charset, c.unsigned, &mut r)?);
        }
    }
    Ok(row)
}

/// Analisa um pacote `OK` (afetadas + last_insert_id). O `header` (0x00/0xfe) é o
/// 1.º byte e já foi classificado pelo chamador.
fn parse_ok(payload: &[u8]) -> QueryResult {
    let mut res = QueryResult::default();
    let mut r = Reader::new(payload);
    let _ = r.u8(); // header
    res.affected = r.lenenc_int().ok().flatten().unwrap_or(0) as i64;
    res.last_insert_id = unsigned_cell(r.lenenc_int().ok().flatten().unwrap_or(0));
    res
}

fn parse_column_def(payload: &[u8]) -> io::Result<ColumnDef> {
    let mut r = Reader::new(payload);
    let _catalog = r.lenenc_str()?;
    let _schema = r.lenenc_str()?;
    let _table = r.lenenc_str()?;
    let _org_table = r.lenenc_str()?;
    let name = r.lenenc_str()?.map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
    let _org_name = r.lenenc_str()?;
    let _fixed_len = r.lenenc_int()?; // = 0x0c
    let charset = r.u16()?;
    let _column_length = r.u32()?;
    let type_code = r.u8()?;
    let flags = r.u16()?;
    let _decimals = r.u8()?;
    Ok(ColumnDef { name, charset, type_code, unsigned: flags & UNSIGNED_FLAG != 0 })
}

/// Constrói um `io::Error` legível a partir de um `ERR` packet (sem o byte 0xff).
fn parse_err_packet(body: &[u8]) -> io::Error {
    let mut r = Reader::new(body);
    let code = r.u16().unwrap_or(0);
    // marcador SQLSTATE '#' + 5 chars (protocolo 41); a seguir a mensagem.
    if matches!(r.peek_u8(), Ok(b'#')) {
        let _ = r.u8();
        let _ = r.skip(5);
    }
    let msg = String::from_utf8_lossy(r.bytes(r.remaining()).unwrap_or(&[])).into_owned();
    io::Error::other(format!("MySQL error [{code}]: {msg}"))
}

fn auth_unsupported(plugin: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("authentication plugin not supported: {plugin} (supported: mysql_native_password, caching_sha2_password, mysql_clear_password over TLS)"),
    )
}

// ── TLS (rustls) ─────────────────────────────────────────────────────────────

/// Estabelece o túnel TLS sobre o TCP já ligado (após o SSLRequest).
///
/// `verify=false` (modo `required`): instala um verificador que aceita qualquer
/// certificado.
///
/// SECURITY: no modo `required` o TLS é **só encriptação** — não há proteção contra
/// MITM (não se valida a cadeia nem o *hostname*), tal como o `libmysqlclient` faz
/// nesse modo. O modo seguro é o `verify_identity` (cadeia contra os *roots* do SO +
/// *hostname*); `verify_ca` valida a cadeia mas não o *hostname*.
fn tls_wrap(
    tcp: TcpStream,
    host: &str,
    verify: bool,
    verify_hostname: bool,
) -> io::Result<TlsStream> {
    // Garante um provider de cripto instalado (idempotente).
    let _ = crate::tls::provider().install_default();

    let config = if verify {
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
        if verify_hostname {
            // verify_identity: cadeia + hostname (verificador WebPKI default).
            crate::tls::client_builder().map_err(io::Error::other)?.with_root_certificates(roots).with_no_client_auth()
        } else {
            // verify_ca: cadeia sim, hostname não → verificador que salta o nome.
            let inner = rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::new(crate::tls::provider()))
                .build()
                .map_err(|e| io::Error::other(format!("TLS verifier setup failed: {e}")))?;
            crate::tls::client_builder().map_err(io::Error::other)?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoHostnameVerifier { inner }))
                .with_no_client_auth()
        }
    } else {
        // required: aceita qualquer certificado (só encriptação).
        crate::tls::client_builder().map_err(io::Error::other)?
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
/// nem *hostname*). As verificações de assinatura delegam no provider `ring`.
///
/// SECURITY: usado só no modo `required` (só encriptação). Não protege contra MITM.
/// Para proteção total use `verify_identity`.
#[derive(Debug)]
struct AcceptAnyServerCert {
    /// Esquemas de assinatura suportados pelo provider de cripto ativo.
    schemes: Vec<rustls::SignatureScheme>,
}

impl AcceptAnyServerCert {
    fn new() -> Self {
        let schemes = crate::tls::provider()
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
            &crate::tls::provider().signature_verification_algorithms,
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
            &crate::tls::provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.schemes.clone()
    }
}

/// Verificador para `verify_ca`: valida a cadeia (delegando no WebPKI) mas ignora o
/// erro de *hostname* (não validamos o nome do servidor).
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
            // verify_ca: aceita uma falha de *hostname* (a cadeia já foi validada);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenenc_int_round_trip() {
        for v in [0u64, 1, 250, 251, 0xfb, 0xffff, 0x1_0000, 0xff_ffff, 0x100_0000, u32::MAX as u64] {
            let mut b = Buf::default();
            b.lenenc_int(v);
            let mut r = Reader::new(&b.b);
            assert_eq!(r.lenenc_int().unwrap(), Some(v), "value {v}");
        }
    }

    #[test]
    fn native_password_scramble_vetor_conhecido() {
        // Vetor determinístico (password vazia → resposta vazia).
        assert!(native_password_scramble("", &[1, 2, 3]).is_empty());
        // Comprimento = 20 bytes (SHA-1) para password não-vazia.
        let scr: Vec<u8> = (1u8..=20).collect();
        assert_eq!(native_password_scramble("secret", &scr).len(), 20);
    }

    #[test]
    fn caching_sha2_scramble_len() {
        assert!(caching_sha2_scramble("", &[1, 2, 3]).is_empty());
        let scr: Vec<u8> = (1u8..=20).collect();
        assert_eq!(caching_sha2_scramble("secret", &scr).len(), 32);
    }

    #[test]
    fn sslmode_parse() {
        assert_eq!(SslMode::parse("disabled").unwrap(), SslMode::Disabled);
        assert_eq!(SslMode::parse("preferred").unwrap(), SslMode::Preferred);
        assert_eq!(SslMode::parse("required").unwrap(), SslMode::Required);
        assert_eq!(SslMode::parse("verify_ca").unwrap(), SslMode::VerifyCa);
        assert_eq!(SslMode::parse("verify_identity").unwrap(), SslMode::VerifyIdentity);
        assert!(SslMode::parse("bananas").is_err());
        assert!(SslMode::parse("verify-ca").is_err()); // só o nome libmysqlclient (underscore)
    }

    #[test]
    fn sslrequest_first_32_bytes_layout() {
        // O SSLRequest é EXATAMENTE os primeiros 32 bytes do HandshakeResponse41:
        // capability_flags (4 LE, com CLIENT_SSL) | max_packet (4 LE) | charset (1) |
        // 23 bytes a zero. Sem username nem auth-data.
        let caps = CLIENT_PROTOCOL_41 | CLIENT_SECURE_CONNECTION | CLIENT_PLUGIN_AUTH | CLIENT_SSL;
        let mut b = Buf::default();
        b.u32(caps);
        b.u32(16 * 1024 * 1024);
        b.u8(45);
        b.zeros(23);
        assert_eq!(b.b.len(), 32, "SSLRequest must be exactly 32 bytes");
        // os 4 bytes de capacidades em LE têm o CLIENT_SSL (0x0800) ligado no byte baixo.
        let cap_le = u32::from_le_bytes([b.b[0], b.b[1], b.b[2], b.b[3]]);
        assert_eq!(cap_le & CLIENT_SSL, CLIENT_SSL, "CLIENT_SSL must be set");
        assert_eq!(b.b[1] & 0x08, 0x08, "CLIENT_SSL lives in the second LE byte (0x0800)");
        assert_eq!(&b.b[9..32], &[0u8; 23], "23 reserved zero bytes after charset");
    }

    #[test]
    fn reader_e_bounds_checked() {
        let mut r = Reader::new(&[1, 0, 2, 0]);
        assert_eq!(r.u16().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 2);
        assert!(r.u16().is_err()); // além do fim → Err
    }

    /// O `server status` do EOF/OK que termina um lote do cursor tem de ser lido do sítio
    /// certo conforme o `CLIENT_DEPRECATE_EOF`, para detetar `SERVER_STATUS_LAST_ROW_SENT`.
    #[test]
    fn eof_status_framing() {
        // ── EOF clássico `0xfe | warnings(u16) | status(u16)` com LAST_ROW_SENT (0x0080).
        let eof = [0xfe, 0x00, 0x00, 0x80, 0x00];
        assert_eq!(eof_status(&eof, false), SERVER_STATUS_LAST_ROW_SENT);
        // status sem o bit (cursor ainda aberto) → CURSOR_EXISTS (0x0040).
        let eof_mid = [0xfe, 0x00, 0x00, 0x40, 0x00];
        assert_eq!(eof_status(&eof_mid, false) & SERVER_STATUS_LAST_ROW_SENT, 0);

        // ── OK packet `0xfe | affected(lenenc) | last_id(lenenc) | status(u16)`.
        let ok = [0xfe, 0x00, 0x00, 0x80, 0x00]; // affected=0, last_id=0, status=0x0080
        assert_eq!(eof_status(&ok, true), SERVER_STATUS_LAST_ROW_SENT);
        // sanidade: o caminho deprecate lê de offset diferente — afasta os bytes para
        // confirmar que não estamos a ler do sítio do EOF clássico.
        let ok2 = [0xfe, 0x01, 0x02, 0x80, 0x00]; // affected=1, last_id=2, status=0x0080
        assert_eq!(eof_status(&ok2, true), SERVER_STATUS_LAST_ROW_SENT);
    }

    /// Integração contra um MySQL/MariaDB **real**. Só corre se `AYIZE_MY_HOST` estiver
    /// definida (CI sem servidor ignora-o). Cobre auth, tipos, query parametrizada e
    /// segurança contra injeção.
    #[test]
    fn integration_servidor_real() {
        let Ok(host) = std::env::var("AYIZE_MY_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_MY_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3306);
        let user = std::env::var("AYIZE_MY_USER").unwrap_or_else(|_| "root".into());
        let db = std::env::var("AYIZE_MY_DB").unwrap_or_default();
        let pw = std::env::var("AYIZE_MY_PASSWORD").unwrap_or_default();

        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::Preferred)
            .expect("connect failed");

        // simple query + tipos
        let res = conn
            .query("SELECT 1 AS one, 2.5 AS f, 'hi' AS s, NULL AS n")
            .expect("query failed");
        assert_eq!(res.columns, vec!["one", "f", "s", "n"]);
        assert_eq!(res.rows[0][0], Cell::Int(1));
        assert_eq!(res.rows[0][2], Cell::Text("hi".into()));
        assert_eq!(res.rows[0][3], Cell::Null);

        // prepared statement (binary) — param round-trip + decode binário de inteiro
        let r2 = conn
            .query_params("SELECT CAST(? AS SIGNED) AS n", &[Some("5".into())])
            .expect("param query failed");
        assert_eq!(r2.rows[0][0], Cell::Int(5));

        // injeção tratada como dado
        let r3 = conn
            .query_params("SELECT 'x' AS c WHERE 'a' = ?", &[Some("' OR '1'='1".into())])
            .expect("injection-safe query failed");
        assert!(r3.rows.is_empty());

        conn.close();
    }

    /// Integração do cursor server-side (`query_cursor`) contra um MySQL/MariaDB real.
    /// Só corre se `AYIZE_MY_HOST` estiver definida. Cria uma tabela com N linhas e
    /// confirma que o cursor (em lotes pequenos) devolve exatamente as mesmas linhas que
    /// a query normal.
    #[test]
    fn integration_cursor_real() {
        let Ok(host) = std::env::var("AYIZE_MY_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_MY_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3306);
        let user = std::env::var("AYIZE_MY_USER").unwrap_or_else(|_| "root".into());
        let db = std::env::var("AYIZE_MY_DB").unwrap_or_default();
        let pw = std::env::var("AYIZE_MY_PASSWORD").unwrap_or_default();

        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::Preferred)
            .expect("connect failed");

        conn.query("DROP TABLE IF EXISTS ayize_cursor_test").expect("drop");
        conn.query("CREATE TABLE ayize_cursor_test (id INT PRIMARY KEY, v VARCHAR(32))")
            .expect("create");
        // Insere 1000 linhas (suficiente para exercitar vários lotes de fetch).
        let n = 1000;
        let mut sql = String::from("INSERT INTO ayize_cursor_test (id, v) VALUES ");
        for i in 0..n {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("({i},'row{i}')"));
        }
        conn.query(&sql).expect("bulk insert");

        // Caminho normal vs cursor (lotes de 100) — têm de coincidir, na mesma ordem.
        let normal = conn
            .query_params("SELECT id, v FROM ayize_cursor_test ORDER BY id", &[])
            .expect("normal query");
        let cursored = conn
            .query_cursor("SELECT id, v FROM ayize_cursor_test ORDER BY id", &[], 100)
            .expect("cursor query");

        assert_eq!(normal.columns, cursored.columns);
        assert_eq!(normal.rows.len(), n as usize);
        assert_eq!(cursored.rows.len(), n as usize);
        assert_eq!(normal.rows, cursored.rows, "cursor rows differ from normal rows");
        assert_eq!(cursored.rows[0][0], Cell::Int(0));
        assert_eq!(cursored.rows[(n - 1) as usize][0], Cell::Int(n - 1));

        conn.query("DROP TABLE ayize_cursor_test").expect("drop");
        conn.close();
    }

    /// Integração do `LOAD DATA LOCAL INFILE` (`load_data`) contra um MySQL/MariaDB real.
    /// Só corre se `AYIZE_MY_HOST` estiver definida. O servidor precisa de `local_infile`
    /// ON. Carrega linhas (incl. NULL e um campo com TAB/newline) e confirma a contagem
    /// e os valores depois de carregados.
    #[test]
    fn integration_load_data_real() {
        let Ok(host) = std::env::var("AYIZE_MY_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_MY_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3306);
        let user = std::env::var("AYIZE_MY_USER").unwrap_or_else(|_| "root".into());
        let db = std::env::var("AYIZE_MY_DB").unwrap_or_default();
        let pw = std::env::var("AYIZE_MY_PASSWORD").unwrap_or_default();

        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::Preferred)
            .expect("connect failed");

        conn.query("DROP TABLE IF EXISTS ayize_load_test").expect("drop");
        conn.query("CREATE TABLE ayize_load_test (id INT, v TEXT)").expect("create");

        let rows: Vec<Vec<Option<String>>> = vec![
            vec![Some("1".into()), Some("plain".into())],
            vec![Some("2".into()), None],
            vec![Some("3".into()), Some("a\tb\nc\\d".into())],
        ];
        let n = conn.load_data("ayize_load_test", &rows, &LoadDataOpts::default()).expect("load");
        assert_eq!(n, 3);

        let cnt = conn.query("SELECT COUNT(*) FROM ayize_load_test").expect("count");
        assert_eq!(cnt.rows[0][0], Cell::Int(3));

        let got = conn
            .query("SELECT v FROM ayize_load_test WHERE id = 3")
            .expect("select escaped");
        assert_eq!(got.rows[0][0], Cell::Text("a\tb\nc\\d".into()), "escapes must survive");

        let nullrow = conn.query("SELECT v FROM ayize_load_test WHERE id = 2").expect("select null");
        assert_eq!(nullrow.rows[0][0], Cell::Null, "NULL must load as NULL");

        conn.query("DROP TABLE ayize_load_test").expect("drop");
        conn.close();
    }

    /// Um pacote de definição de coluna, como o servidor o envia.
    fn column_def_packet(name: &str, type_code: u8, flags: u16) -> Vec<u8> {
        let mut b = Buf::default();
        for s in ["def", "t", "c", "c", name, name] {
            b.lenenc_str(s.as_bytes());
        }
        b.lenenc_int(0x0c);
        b.raw(&CHARSET_BINARY.to_le_bytes());
        b.u32(20); // column_length
        b.u8(type_code);
        b.raw(&flags.to_le_bytes());
        b.u8(0); // decimals
        b.zeros(2);
        b.b
    }

    /// Os dois protocolos têm de dar a mesma célula para o mesmo inteiro, com e sem sinal,
    /// nos extremos de cada tipo. Antes, o binário ignorava a flag `UNSIGNED` e lia
    /// 18446744073709551615 como -1.
    #[test]
    fn inteiros_iguais_no_protocolo_de_texto_e_no_binario() {
        use coltype::*;
        let casos: [(u8, usize, u16, i128, Cell); 14] = [
            (TINY, 1, UNSIGNED_FLAG, 255, Cell::Int(255)),
            (TINY, 1, 0, -128, Cell::Int(-128)),
            (SHORT, 2, UNSIGNED_FLAG, 65_535, Cell::Int(65_535)),
            (SHORT, 2, 0, -32_768, Cell::Int(-32_768)),
            (YEAR, 2, UNSIGNED_FLAG, 2155, Cell::Int(2155)),
            (INT24, 4, UNSIGNED_FLAG, 16_777_215, Cell::Int(16_777_215)),
            (INT24, 4, 0, -8_388_608, Cell::Int(-8_388_608)),
            (LONG, 4, UNSIGNED_FLAG, 4_294_967_295, Cell::Int(4_294_967_295)),
            (LONG, 4, 0, -2_147_483_648, Cell::Int(-2_147_483_648)),
            (LONGLONG, 8, UNSIGNED_FLAG, i64::MAX as i128, Cell::Int(i64::MAX)),
            // acima de i64::MAX não cabe num `int`: texto exacto, nunca o sinal trocado.
            (LONGLONG, 8, UNSIGNED_FLAG, i64::MAX as i128 + 1, Cell::Text("9223372036854775808".into())),
            (LONGLONG, 8, UNSIGNED_FLAG, u64::MAX as i128, Cell::Text("18446744073709551615".into())),
            (LONGLONG, 8, 0, i64::MIN as i128, Cell::Int(i64::MIN)),
            (LONGLONG, 8, 0, -1, Cell::Int(-1)),
        ];
        for (tipo, largura, flags, valor, esperado) in casos {
            let col = parse_column_def(&column_def_packet("u", tipo, flags)).unwrap();
            assert_eq!(col.name, "u");
            assert_eq!(decode_text(tipo, col.charset, valor.to_string().as_bytes()), esperado, "texto, tipo {tipo}: {valor}");
            // linha binária: header 0x00, NULL-bitmap de 1 byte, valor little-endian.
            let mut linha = vec![0u8, 0];
            linha.extend_from_slice(&valor.to_le_bytes()[..largura]);
            assert_eq!(decode_binary_row(&linha, &[col]).unwrap(), vec![esperado], "binário, tipo {tipo}: {valor}");
        }
    }

    /// O FLOAT binário lia 0.1 como 0.10000000149011612. Tem de dar o que o texto dá e, com mais
    /// algarismos do que o servidor escreve em texto, voltar exactamente ao mesmo `f32`.
    #[test]
    fn float_binario_tem_os_digitos_da_coluna() {
        let binario = |x: f32| {
            let bytes = x.to_le_bytes();
            decode_binary(coltype::FLOAT, 63, false, &mut Reader::new(&bytes)).unwrap()
        };
        for s in ["0.1", "-0.3", "3.3", "1234.56", "0", "-1.5"] {
            assert_eq!(binario(s.parse().unwrap()), decode_text(coltype::FLOAT, 63, s.as_bytes()), "{s}");
        }
        for x in [123.45678_f32, 16_777_215.0, f32::MAX, f32::MIN, f32::MIN_POSITIVE, f32::from_bits(1)] {
            let Cell::Float(d) = binario(x) else { panic!("{x} não deu Float") };
            assert_eq!((d as f32).to_bits(), x.to_bits(), "{x} perdeu precisão");
        }
        assert_eq!(binario(123.45678), Cell::Float(123.45678));
    }

    /// O id gerado vem sem sinal no pacote OK; acima de i64::MAX, `insert` dava um negativo.
    #[test]
    fn last_insert_id_nao_troca_o_sinal() {
        for (id, esperado) in [
            (0, Cell::Int(0)),
            (42, Cell::Int(42)),
            (i64::MAX as u64, Cell::Int(i64::MAX)),
            (9_223_372_036_854_775_900, Cell::Text("9223372036854775900".into())),
        ] {
            let mut b = Buf::default();
            b.u8(0); // header OK
            b.lenenc_int(1); // afetadas
            b.lenenc_int(id);
            b.zeros(4); // status + warnings
            let res = parse_ok(&b.b);
            assert_eq!((res.affected, res.last_insert_id), (1, esperado));
        }
    }

    /// Contra um MySQL/MariaDB real: um FLOAT dá os mesmos dígitos com e sem parâmetros. Só
    /// corre se `AYIZE_MY_HOST` estiver definida.
    #[test]
    fn integration_float_real() {
        let Ok(host) = std::env::var("AYIZE_MY_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_MY_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3306);
        let user = std::env::var("AYIZE_MY_USER").unwrap_or_else(|_| "root".into());
        let db = std::env::var("AYIZE_MY_DB").unwrap_or_default();
        let pw = std::env::var("AYIZE_MY_PASSWORD").unwrap_or_default();
        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::Preferred)
            .expect("connect failed");

        conn.query("DROP TABLE IF EXISTS ayize_float_test").expect("drop");
        conn.query("CREATE TABLE ayize_float_test (f FLOAT, g FLOAT(7,2), d DOUBLE)").expect("create");
        conn.query("INSERT INTO ayize_float_test VALUES (0.1, 1234.56, 0.1)").expect("insert");
        let texto = conn.query("SELECT * FROM ayize_float_test").expect("float texto");
        let um = [Some("1".to_string())];
        let binario = conn.query_params("SELECT * FROM ayize_float_test WHERE 1 = ?", &um).expect("float binário");
        conn.query("DROP TABLE ayize_float_test").expect("drop");
        assert_eq!(texto.rows, [[Cell::Float(0.1), Cell::Float(1234.56), Cell::Float(0.1)]]);
        assert_eq!(binario.rows, texto.rows);
        conn.close();
    }

    /// O mesmo contra um MySQL/MariaDB real: `query`, `query_params` e `query_cursor` dão as
    /// mesmas células. Só corre se `AYIZE_MY_HOST` estiver definida.
    #[test]
    fn integration_inteiros_sem_sinal_real() {
        let Ok(host) = std::env::var("AYIZE_MY_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_MY_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3306);
        let user = std::env::var("AYIZE_MY_USER").unwrap_or_else(|_| "root".into());
        let db = std::env::var("AYIZE_MY_DB").unwrap_or_default();
        let pw = std::env::var("AYIZE_MY_PASSWORD").unwrap_or_default();
        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::Preferred)
            .expect("connect failed");

        conn.query("DROP TABLE IF EXISTS ayize_unsigned_test").expect("drop");
        conn.query(
            "CREATE TABLE ayize_unsigned_test (id INT PRIMARY KEY, t TINYINT UNSIGNED, s SMALLINT UNSIGNED, \
             m MEDIUMINT UNSIGNED, l INT UNSIGNED, u BIGINT UNSIGNED, y YEAR, n BIGINT)",
        )
        .expect("create");
        conn.query(
            "INSERT INTO ayize_unsigned_test VALUES \
             (1, 255, 65535, 16777215, 4294967295, 18446744073709551615, 2155, -1), \
             (2, 1, 1, 1, 1, 9223372036854775807, 1999, -9223372036854775808)",
        )
        .expect("insert");

        let texto = conn.query("SELECT * FROM ayize_unsigned_test WHERE id < 9 ORDER BY id").expect("query");
        let sql = "SELECT * FROM ayize_unsigned_test WHERE id < ? ORDER BY id";
        let params = [Some("9".to_string())];
        let binario = conn.query_params(sql, &params).expect("query_params");
        let cursor = conn.query_cursor(sql, &params, 1).expect("query_cursor");
        conn.query("DROP TABLE ayize_unsigned_test").expect("drop");

        // o id que o INSERT devolve é o que se lê na tabela, também acima de i64::MAX.
        conn.query("DROP TABLE IF EXISTS ayize_autoinc_test").expect("drop");
        conn.query(
            "CREATE TABLE ayize_autoinc_test (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, v INT) \
             AUTO_INCREMENT = 9223372036854775807",
        )
        .expect("create");
        let ids: Vec<Cell> = (0..2)
            .map(|_| conn.query("INSERT INTO ayize_autoinc_test (v) VALUES (1)").expect("insert").last_insert_id)
            .collect();
        let lidos = conn.query("SELECT id FROM ayize_autoinc_test ORDER BY id").expect("ids");
        conn.query("DROP TABLE ayize_autoinc_test").expect("drop");
        assert_eq!(ids, [Cell::Int(i64::MAX), Cell::Text("9223372036854775808".into())]);
        assert_eq!(lidos.rows.concat(), ids);
        conn.close();

        assert_eq!(
            texto.rows[0],
            vec![
                Cell::Int(1),
                Cell::Int(255),
                Cell::Int(65_535),
                Cell::Int(16_777_215),
                Cell::Int(4_294_967_295),
                Cell::Text("18446744073709551615".into()),
                Cell::Int(2155),
                Cell::Int(-1),
            ]
        );
        assert_eq!(texto.rows[1][5], Cell::Int(i64::MAX));
        assert_eq!(binario.rows, texto.rows, "query_params != query");
        assert_eq!(cursor.rows, texto.rows, "query_cursor != query");
    }

    #[test]
    fn decode_binary_datas_e_horas() {
        // DATE (type 10), len=4: 2024-01-15 → SEM componente de hora.
        let date = [4u8, 0xE8, 0x07, 1, 15]; // year=2024 (LE), month=1, day=15
        let mut r = Reader::new(&date);
        assert_eq!(decode_binary(10, 63, false, &mut r).unwrap(), Cell::Text("2024-01-15".into()));

        // DATETIME (type 12), len=7: 2024-01-15 10:30:00.
        let dt = [7u8, 0xE8, 0x07, 1, 15, 10, 30, 0];
        let mut r = Reader::new(&dt);
        assert_eq!(decode_binary(12, 63, false, &mut r).unwrap(), Cell::Text("2024-01-15 10:30:00".into()));

        // DATETIME len=4 (só data) → "... 00:00:00" (com hora, ao contrário do DATE).
        let dt0 = [4u8, 0xE8, 0x07, 1, 15];
        let mut r = Reader::new(&dt0);
        assert_eq!(decode_binary(12, 63, false, &mut r).unwrap(), Cell::Text("2024-01-15 00:00:00".into()));

        // TIME (type 11), len=8: 10:30:00.
        let t = [8u8, 0, 0, 0, 0, 0, 10, 30, 0]; // neg=0, days=0(LE 4), h,mi,s
        let mut r = Reader::new(&t);
        assert_eq!(decode_binary(11, 63, false, &mut r).unwrap(), Cell::Text("10:30:00".into()));

        // len malformado curto não entra em pânico nem desalinha (sub-leitor consome `len`).
        let bad = [2u8, 0xE8, 0x07];
        let mut r = Reader::new(&bad);
        assert!(decode_binary(10, 63, false, &mut r).is_ok());
    }

    /// Descodifica um payload `LOAD DATA` (formato default) de volta para linhas, para
    /// validar o round-trip do encode (TAB/newline/backslash/NULL). Espelha as regras do
    /// MySQL: `<esc>N` = NULL, `<esc>X` = X literal, senão divide por field/line term.
    fn decode_load_payload(payload: &[u8], opts: &LoadDataOpts) -> Vec<Vec<Option<String>>> {
        let esc = opts.escape as u8;
        let ft = opts.field_term.as_bytes()[0];
        let lt = opts.line_term.as_bytes()[0];
        let mut rows = Vec::new();
        let mut row: Vec<Option<String>> = Vec::new();
        let mut field: Vec<u8> = Vec::new();
        let mut is_null = false;
        let mut i = 0;
        let flush_field = |field: &mut Vec<u8>, is_null: &mut bool, row: &mut Vec<Option<String>>| {
            if *is_null {
                row.push(None);
            } else {
                row.push(Some(String::from_utf8(std::mem::take(field)).unwrap()));
            }
            field.clear();
            *is_null = false;
        };
        while i < payload.len() {
            let b = payload[i];
            if b == esc && i + 1 < payload.len() {
                let n = payload[i + 1];
                if n == b'N' && field.is_empty() {
                    is_null = true;
                } else {
                    field.push(n);
                }
                i += 2;
            } else if b == ft {
                flush_field(&mut field, &mut is_null, &mut row);
                i += 1;
            } else if b == lt {
                flush_field(&mut field, &mut is_null, &mut row);
                rows.push(std::mem::take(&mut row));
                i += 1;
            } else {
                field.push(b);
                i += 1;
            }
        }
        rows
    }

    #[test]
    fn load_payload_round_trip() {
        let opts = LoadDataOpts::default();
        let rows: Vec<Vec<Option<String>>> = vec![
            vec![Some("1".into()), Some("hello".into()), None],
            // campo com TAB, newline e backslash → tem de ser escapado e voltar igual.
            vec![Some("2".into()), Some("a\tb\nc\\d".into()), Some("x".into())],
            // string vazia ≠ NULL.
            vec![Some("3".into()), Some("".into()), None],
        ];
        let payload = encode_load_payload(&rows, &opts);
        let back = decode_load_payload(&payload, &opts);
        assert_eq!(back, rows, "round-trip must preserve fields, NULLs and escapes");

        // NULL é `\N` literal no payload; a string vazia não.
        assert!(payload.windows(2).any(|w| w == b"\\N"), "NULL encoded as \\N");
    }

    #[test]
    fn load_payload_escapes_specials() {
        let opts = LoadDataOpts::default();
        let rows = vec![vec![Some("tab\there".into())]];
        let payload = encode_load_payload(&rows, &opts);
        // O TAB interior tem de vir escapado (`\` + TAB), senão seria um separador.
        assert!(payload.windows(2).any(|w| w == b"\\\t"), "interior TAB must be escaped");
        // E o terminador de linha final continua a ser um TAB-real-livre? não: é \n.
        assert_eq!(payload.last(), Some(&b'\n'));
    }

    #[test]
    fn build_load_sql_shape() {
        let mut opts = LoadDataOpts::default();
        let sql = build_load_data_sql("t", &opts);
        assert!(sql.contains("LOAD DATA LOCAL INFILE 'ayize://memory' INTO TABLE `t`"));
        assert!(sql.contains("FIELDS TERMINATED BY '\\t' ESCAPED BY '\\\\'"));
        assert!(sql.contains("LINES TERMINATED BY '\\n'"));
        assert!(!sql.contains('('), "no column list when columns empty");

        opts.columns = vec!["a".into(), "b".into()];
        let sql2 = build_load_data_sql("my tbl", &opts);
        assert!(sql2.contains("INTO TABLE `my tbl`") || sql2.contains("`my tbl`"));
        assert!(sql2.ends_with("(`a`, `b`)"));
    }

    #[test]
    fn decode_text_por_tipo() {
        use coltype::*;
        assert_eq!(decode_text(LONG, 33, b"42"), Cell::Int(42));
        assert_eq!(decode_text(LONGLONG, 33, b"-7"), Cell::Int(-7));
        assert_eq!(decode_text(DOUBLE, 63, b"9.5"), Cell::Float(9.5));
        assert_eq!(decode_text(VAR_STRING_FOR_TEST, 33, b"oi"), Cell::Text("oi".into()));
        assert_eq!(decode_text(BLOB, CHARSET_BINARY, b"\x00\xff"), Cell::Bytes(vec![0, 255]));
        assert_eq!(decode_text(BLOB, 33, b"texto"), Cell::Text("texto".into())); // TEXT
    }
    const VAR_STRING_FOR_TEST: u8 = 253;

    /// Integração TLS contra um MySQL/MariaDB **real com SSL**. Só corre se
    /// `AYIZE_MY_SSL_HOST` estiver definida (CI sem servidor ignora-o). Prova:
    /// `required` liga sobre TLS encriptado (full-auth caching_sha2 sobre TLS);
    /// `verify_identity` contra um cert auto-assinado **falha**.
    #[test]
    fn integration_tls_servidor_real() {
        let Ok(host) = std::env::var("AYIZE_MY_SSL_HOST") else {
            return; // sem servidor TLS configurado → ignora
        };
        let port: u16 =
            std::env::var("AYIZE_MY_SSL_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3306);
        let user = std::env::var("AYIZE_MY_SSL_USER").unwrap_or_else(|_| "root".into());
        let db = std::env::var("AYIZE_MY_SSL_DB").unwrap_or_default();
        let pw = std::env::var("AYIZE_MY_SSL_PASSWORD").unwrap_or_default();

        // required → TLS encriptado (sem verificação de cert).
        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::Required)
            .expect("required connect failed");
        let res = conn
            .query("SHOW STATUS LIKE 'Ssl_cipher'")
            .expect("Ssl_cipher query failed");
        // valor (coluna 1) deve ser não-vazio se a ligação está encriptada.
        let cipher = match &res.rows[0][1] {
            Cell::Text(s) => s.clone(),
            other => panic!("unexpected Ssl_cipher cell: {other:?}"),
        };
        assert!(!cipher.is_empty(), "connection is not encrypted (Ssl_cipher empty)");
        conn.close();

        // verify_identity contra cert auto-assinado → tem de falhar.
        let bad = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000, SslMode::VerifyIdentity);
        assert!(bad.is_err(), "verify_identity must reject an untrusted self-signed cert");
    }
}
