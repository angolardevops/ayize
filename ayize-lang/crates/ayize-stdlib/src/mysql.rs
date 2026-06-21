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

use std::cell::Cell as StdCell;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

// ── Capability flags (subconjunto que usamos) ────────────────────────────────
const CLIENT_LONG_PASSWORD: u32 = 0x0000_0001;
const CLIENT_LONG_FLAG: u32 = 0x0000_0004;
const CLIENT_CONNECT_WITH_DB: u32 = 0x0000_0008;
const CLIENT_PROTOCOL_41: u32 = 0x0000_0200;
const CLIENT_TRANSACTIONS: u32 = 0x0000_2000;
const CLIENT_SECURE_CONNECTION: u32 = 0x0000_8000;
const CLIENT_PLUGIN_AUTH: u32 = 0x0008_0000;
const CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA: u32 = 0x0020_0000;
const CLIENT_DEPRECATE_EOF: u32 = 0x0100_0000;

/// Charset `binary` — distingue BLOB (bytes) de TEXT (string) no protocolo de texto.
const CHARSET_BINARY: u16 = 63;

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

/// Uma célula de um resultado — o valor de uma coluna numa linha.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

/// O resultado de uma query: colunas + linhas + linhas afetadas + último id inserido.
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub affected: i64,
    pub last_insert_id: i64,
}

/// Definição de uma coluna (o que precisamos para descodificar valores).
struct ColumnDef {
    name: String,
    charset: u16,
    type_code: u8,
}

/// Uma ligação MySQL/MariaDB ativa. I/O por `&TcpStream` (que implementa `Read`/`Write`),
/// por isso os métodos tomam `&self` — encaixa no modelo de objetos da Ayize.
pub struct Conn {
    stream: TcpStream,
    /// Sequência de pacote (o MySQL exige que o cliente espelhe/incremente o `seq`).
    seq: StdCell<u8>,
    /// Capacidades negociadas (cliente ∩ servidor).
    capabilities: u32,
    server_version: String,
}

fn proto(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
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

/// Descodifica um valor no **protocolo binário** (resposta de `COM_STMT_EXECUTE`),
/// consumindo os bytes do `Reader`. Datas/horas vêm em formato componente → texto.
fn decode_binary(type_code: u8, charset: u16, r: &mut Reader) -> io::Result<Cell> {
    use coltype::*;
    const TIMESTAMP: u8 = 7;
    const DATE: u8 = 10;
    const TIME: u8 = 11;
    const DATETIME: u8 = 12;
    Ok(match type_code {
        TINY => Cell::Int(r.u8()? as i8 as i64),
        SHORT | YEAR => Cell::Int(r.u16()? as i16 as i64),
        LONG | INT24 => Cell::Int(r.u32()? as i32 as i64),
        LONGLONG => Cell::Int(r.u64()? as i64),
        FLOAT => Cell::Float(r.f32()? as f64),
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
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        database: &str,
        password: &str,
        connect_timeout_ms: u64,
        read_timeout_ms: u64,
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
            stream,
            seq: StdCell::new(0),
            capabilities: 0,
            server_version: String::new(),
        };
        conn.handshake(user, database, password)?;
        Ok(conn)
    }

    /// Versão do servidor (do *handshake* inicial).
    pub fn server_version(&self) -> &str {
        &self.server_version
    }

    // ── Handshake + autenticação ─────────────────────────────────────────────
    fn handshake(&mut self, user: &str, database: &str, password: &str) -> io::Result<()> {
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
            | CLIENT_PLUGIN_AUTH_LENENC_CLIENT_DATA;
        if server_caps & CLIENT_DEPRECATE_EOF != 0 {
            caps |= CLIENT_DEPRECATE_EOF;
        }
        if !database.is_empty() && server_caps & CLIENT_CONNECT_WITH_DB != 0 {
            caps |= CLIENT_CONNECT_WITH_DB;
        }
        self.capabilities = caps;

        let auth_response = self.compute_auth(&auth_plugin, password, &scramble)?;
        self.send_handshake_response(caps, user, database, &auth_response, &auth_plugin)?;

        // Resposta do servidor à autenticação.
        self.read_auth_result(password, &auth_plugin)
    }

    /// Calcula a resposta de autenticação para o *plugin* pedido.
    fn compute_auth(&self, plugin: &str, password: &str, scramble: &[u8]) -> io::Result<Vec<u8>> {
        match plugin {
            "mysql_native_password" | "" => Ok(native_password_scramble(password, scramble)),
            "caching_sha2_password" => Ok(caching_sha2_scramble(password, scramble)),
            "mysql_clear_password" => {
                // O cleartext só é seguro sobre TLS, que este cliente ainda não negoceia.
                // Recusamos em vez de enviar a password em claro no socket (proteção
                // contra MITM / servidor a forçar downgrade) — nunca falha em silêncio.
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "server requested mysql_clear_password, which sends the password in \
                     cleartext; refused because TLS is not yet supported for MySQL",
                ))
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
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "caching_sha2_password full authentication requires TLS or RSA \
                                 (not yet supported over plain TCP) — use a user with \
                                 mysql_native_password, or connect after the server cached the password",
                            ));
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
            Some(0x00) => Ok(self.parse_ok(&first)),
            Some(0xfe) if first.len() < 9 => Ok(self.parse_ok(&first)),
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

    /// Analisa um pacote `OK` (afetadas + last_insert_id). O `header` (0x00/0xfe) é o
    /// 1.º byte e já foi classificado pelo chamador.
    fn parse_ok(&self, payload: &[u8]) -> QueryResult {
        let mut res = QueryResult::default();
        let mut r = Reader::new(payload);
        let _ = r.u8(); // header
        res.affected = r.lenenc_int().ok().flatten().unwrap_or(0) as i64;
        res.last_insert_id = r.lenenc_int().ok().flatten().unwrap_or(0) as i64;
        res
    }

    /// Metadados de um pacote terminador de result-set. Com `CLIENT_DEPRECATE_EOF` o
    /// terminador é um OK packet (traz `affected`/`last_insert_id`); sem ele é um EOF
    /// clássico (só `warnings`+`status`), que não tem essa informação → `(0, 0)`.
    fn terminator_meta(&self, payload: &[u8]) -> (i64, i64) {
        if self.capabilities & CLIENT_DEPRECATE_EOF != 0 {
            let ok = self.parse_ok(payload);
            (ok.affected, ok.last_insert_id)
        } else {
            (0, 0)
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
    fn stmt_execute(&self, stmt_id: u32, params: &[Option<String>]) -> io::Result<QueryResult> {
        self.seq.set(0);
        let mut b = Buf::default();
        b.u8(0x17); // COM_STMT_EXECUTE
        b.u32(stmt_id);
        b.u8(0); // flags = CURSOR_TYPE_NO_CURSOR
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
            Some(0x00) => Ok(self.parse_ok(&first)),
            Some(0xfe) if first.len() < 9 => Ok(self.parse_ok(&first)),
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
                if self.capabilities & CLIENT_DEPRECATE_EOF == 0 {
                    let _ = self.read_packet()?; // EOF após colunas
                }
                self.read_binary_rows(cols)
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
                    let mut r = Reader::new(&payload);
                    r.skip(1)?; // header 0x00
                    // NULL bitmap: ceil((n+2)/8) bytes, com offset de 2 bits.
                    let nb = (cols.len() + 2).div_ceil(8);
                    let bitmap = r.bytes(nb)?.to_vec();
                    let mut row = Vec::with_capacity(cols.len());
                    for (i, c) in cols.iter().enumerate() {
                        let bit = i + 2;
                        if bitmap[bit / 8] & (1 << (bit % 8)) != 0 {
                            row.push(Cell::Null);
                        } else {
                            row.push(decode_binary(c.type_code, c.charset, &mut r)?);
                        }
                    }
                    res.rows.push(row);
                }
                other => return Err(proto(&format!("unexpected binary row header {other:?}"))),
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
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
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
            (&self.stream).write_all(&hdr)?;
            (&self.stream).write_all(&rest[..chunk_len])?;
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
            (&self.stream).read_exact(&mut hdr)?;
            let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
            self.seq.set(hdr[3].wrapping_add(1));
            // Teto anti-DoS: um pacote lógico acima de 256 MiB é recusado.
            if out.len() + len > 256 * 1024 * 1024 {
                return Err(proto("server packet too large"));
            }
            let start = out.len();
            out.resize(start + len, 0);
            (&self.stream).read_exact(&mut out[start..])?;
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
    let _flags = r.u16()?;
    let _decimals = r.u8()?;
    Ok(ColumnDef { name, charset, type_code })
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
        format!("authentication plugin not supported: {plugin} (supported: mysql_native_password, caching_sha2_password fast-auth)"),
    )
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
    fn reader_e_bounds_checked() {
        let mut r = Reader::new(&[1, 0, 2, 0]);
        assert_eq!(r.u16().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 2);
        assert!(r.u16().is_err()); // além do fim → Err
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

        let conn = Conn::connect(&host, port, &user, &db, &pw, 5000, 5000).expect("connect failed");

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

    #[test]
    fn decode_binary_datas_e_horas() {
        // DATE (type 10), len=4: 2024-01-15 → SEM componente de hora.
        let date = [4u8, 0xE8, 0x07, 1, 15]; // year=2024 (LE), month=1, day=15
        let mut r = Reader::new(&date);
        assert_eq!(decode_binary(10, 63, &mut r).unwrap(), Cell::Text("2024-01-15".into()));

        // DATETIME (type 12), len=7: 2024-01-15 10:30:00.
        let dt = [7u8, 0xE8, 0x07, 1, 15, 10, 30, 0];
        let mut r = Reader::new(&dt);
        assert_eq!(decode_binary(12, 63, &mut r).unwrap(), Cell::Text("2024-01-15 10:30:00".into()));

        // DATETIME len=4 (só data) → "... 00:00:00" (com hora, ao contrário do DATE).
        let dt0 = [4u8, 0xE8, 0x07, 1, 15];
        let mut r = Reader::new(&dt0);
        assert_eq!(decode_binary(12, 63, &mut r).unwrap(), Cell::Text("2024-01-15 00:00:00".into()));

        // TIME (type 11), len=8: 10:30:00.
        let t = [8u8, 0, 0, 0, 0, 0, 10, 30, 0]; // neg=0, days=0(LE 4), h,mi,s
        let mut r = Reader::new(&t);
        assert_eq!(decode_binary(11, 63, &mut r).unwrap(), Cell::Text("10:30:00".into()));

        // len malformado curto não entra em pânico nem desalinha (sub-leitor consome `len`).
        let bad = [2u8, 0xE8, 0x07];
        let mut r = Reader::new(&bad);
        assert!(decode_binary(10, 63, &mut r).is_ok());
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
}
