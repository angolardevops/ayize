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

use crate::sql_wire::{f32_decimal, proto, FirstAddr};
pub use crate::sql_wire::Cell; // tipo de célula partilhado; re-exportado como `postgres::Cell`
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

/// Nome textual de um `SslMode` (para mensagens ao utilizador).
fn sslmode_name(m: SslMode) -> &'static str {
    match m {
        SslMode::Disable => "disable",
        SslMode::Prefer => "prefer",
        SslMode::Require => "require",
        SslMode::VerifyCa => "verify-ca",
        SslMode::VerifyFull => "verify-full",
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

// `Cell` é o tipo partilhado `crate::sql_wire::Cell` (re-exportado acima).

/// O resultado de uma query: nomes das colunas + linhas + a *tag* de comando
/// (ex.: `SELECT 4`, `INSERT 0 1`) e o número de linhas afetadas (DML).
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub command_tag: String,
    pub affected: i64,
    /// Quantos statements de um *simple query* devolveram linhas. Com mais de um, `rows`
    /// mistura-os e `columns` só descreve o último: quem lê linhas tem de o recusar.
    /// Só o *simple query* o conta; nos outros caminhos há um statement por resultado.
    pub result_sets: usize,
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

// ── OIDs dos tipos comuns do Postgres (de `pg_type`) ─────────────────────────
mod oid {
    pub const BOOL: i32 = 16;
    pub const BYTEA: i32 = 17;
    pub const INT8: i32 = 20;
    pub const INT2: i32 = 21;
    pub const INT4: i32 = 23;
    pub const OID: i32 = 26;
    pub const FLOAT4: i32 = 700;
    pub const FLOAT8: i32 = 701;
    pub const NUMERIC: i32 = 1700;
    pub const DATE: i32 = 1082;
    pub const TIMESTAMP: i32 = 1114;
    pub const TIMESTAMPTZ: i32 = 1184;
}

/// Diz se sabemos descodificar este OID no **formato binário** (result-format-code 1).
/// Para qualquer OID fora desta lista pedimos a coluna em **texto** (format-code 0), de
/// modo a que a correção nunca fique pior do que hoje (json/arrays/uuid/… via `decode_text`).
fn oid_binary_decodable(type_oid: i32) -> bool {
    matches!(
        type_oid,
        oid::BOOL
            | oid::BYTEA
            | oid::INT8
            | oid::INT2
            | oid::INT4
            | oid::OID
            | oid::FLOAT4
            | oid::FLOAT8
            | oid::NUMERIC
            | oid::DATE
            | oid::TIMESTAMP
            | oid::TIMESTAMPTZ
    )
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

// ── Descodificação de valores em formato BINÁRIO (result-format-code 1) ───────
// Tudo *big-endian* (a ordem de rede do Postgres). A época de date/timestamp é a
// **época do Postgres**: 2000-01-01 (não a do Unix). Datas/timestamps antes de 2000
// têm offsets negativos e têm de funcionar.

/// Lê um inteiro big-endian de largura fixa a partir do início de `raw`, validando o
/// comprimento (entrada não-confiável → `Err`, nunca pânico).
fn be_i16(raw: &[u8]) -> io::Result<i16> {
    let a: [u8; 2] = raw.get(..2).ok_or_else(|| proto("binary int2: short value"))?.try_into().unwrap();
    Ok(i16::from_be_bytes(a))
}
fn be_i32(raw: &[u8]) -> io::Result<i32> {
    let a: [u8; 4] = raw.get(..4).ok_or_else(|| proto("binary int4: short value"))?.try_into().unwrap();
    Ok(i32::from_be_bytes(a))
}
fn be_i64(raw: &[u8]) -> io::Result<i64> {
    let a: [u8; 8] = raw.get(..8).ok_or_else(|| proto("binary int8: short value"))?.try_into().unwrap();
    Ok(i64::from_be_bytes(a))
}

/// Descodifica o valor **binário** de uma coluna para uma `Cell`, conforme o OID.
/// Só é chamada para OIDs que `oid_binary_decodable` aceita (a coluna foi pedida em
/// formato 1). Para tudo o resto a coluna é pedida em texto e passa por `decode_text`.
fn decode_binary(type_oid: i32, raw: &[u8]) -> io::Result<Cell> {
    match type_oid {
        oid::BOOL => {
            let b = raw.first().ok_or_else(|| proto("binary bool: empty value"))?;
            Ok(Cell::Bool(*b != 0))
        }
        oid::INT2 => Ok(Cell::Int(be_i16(raw)? as i64)),
        oid::INT4 => Ok(Cell::Int(be_i32(raw)? as i64)),
        oid::INT8 => Ok(Cell::Int(be_i64(raw)?)),
        // oid é um u32 sem sinal; alarga para i64 sem perda.
        oid::OID => Ok(Cell::Int(be_i32(raw)? as u32 as i64)),
        oid::FLOAT4 => Ok(Cell::Float(f32_decimal(f32::from_bits(be_i32(raw)? as u32)))),
        oid::FLOAT8 => Ok(Cell::Float(f64::from_bits(be_i64(raw)? as u64))),
        oid::BYTEA => Ok(Cell::Bytes(raw.to_vec())),
        oid::NUMERIC => Ok(Cell::Text(decode_numeric_binary(raw)?)),
        oid::DATE => Ok(Cell::Text(decode_date_binary(be_i32(raw)?))),
        oid::TIMESTAMP | oid::TIMESTAMPTZ => Ok(Cell::Text(decode_timestamp_binary(be_i64(raw)?))),
        // Não devia acontecer (só pedimos binário para OIDs conhecidos), mas em vez de
        // entrar em pânico devolvemos um erro explícito.
        other => Err(proto(&format!("no binary decoder for OID {other}"))),
    }
}

/// Descodifica o formato binário de `numeric` para a string decimal **exata** (sem
/// perda). Layout: `i16 ndigits | i16 weight | u16 sign | i16 dscale | ndigits × i16`
/// (cada dígito é um grupo base-10000, 0..=9999). `weight` é o expoente (em grupos de
/// 4 casas) do dígito mais significativo. `dscale` é o nº de casas decimais a mostrar.
fn decode_numeric_binary(raw: &[u8]) -> io::Result<String> {
    const NUMERIC_NEG: u16 = 0x4000;
    const NUMERIC_NAN: u16 = 0xC000;
    const NUMERIC_PINF: u16 = 0xD000;
    const NUMERIC_NINF: u16 = 0xF000;

    if raw.len() < 8 {
        return Err(proto("binary numeric: header too short"));
    }
    let ndigits = i16::from_be_bytes([raw[0], raw[1]]);
    let weight = i16::from_be_bytes([raw[2], raw[3]]);
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let dscale = i16::from_be_bytes([raw[6], raw[7]]);

    match sign {
        NUMERIC_NAN => return Ok("NaN".to_string()),
        NUMERIC_PINF => return Ok("Infinity".to_string()),
        NUMERIC_NINF => return Ok("-Infinity".to_string()),
        _ => {}
    }
    if ndigits < 0 {
        return Err(proto("binary numeric: negative ndigits"));
    }
    let ndigits = ndigits as usize;
    let want = 8usize.checked_add(ndigits.checked_mul(2).ok_or_else(|| proto("binary numeric: overflow"))?)
        .ok_or_else(|| proto("binary numeric: overflow"))?;
    if raw.len() < want {
        return Err(proto("binary numeric: short digits"));
    }
    let mut digits = Vec::with_capacity(ndigits);
    for i in 0..ndigits {
        let off = 8 + i * 2;
        let d = i16::from_be_bytes([raw[off], raw[off + 1]]);
        if !(0..10000).contains(&d) {
            return Err(proto("binary numeric: digit out of range"));
        }
        digits.push(d as u16);
    }
    let dscale = dscale.max(0) as usize;
    let sign_str = if sign == NUMERIC_NEG { "-" } else { "" };

    // Cada grupo (base-10000) vale 4 dígitos decimais. O grupo de índice `i` tem peso
    // `weight - i` (em grupos de 4 casas): peso 0 = unidades…milhares, -1 = a fração
    // 0.0001..0.9999, etc. Construímos a parte inteira (pesos >= 0) e a fracionária
    // (pesos < 0), alinhando com zeros onde faltam grupos.

    // Parte inteira: pesos de `weight` até 0. Para cada peso, se houver grupo
    // correspondente usa-o, senão "0000".
    let mut int_part = String::new();
    if weight >= 0 {
        for w in (0..=weight as i64).rev() {
            let idx = weight as i64 - w; // índice do grupo com este peso
            let g = if idx >= 0 && (idx as usize) < digits.len() {
                digits[idx as usize]
            } else {
                0
            };
            int_part.push_str(&format!("{g:04}"));
        }
        // Remove zeros à esquerda (mantém pelo menos um dígito).
        let trimmed = int_part.trim_start_matches('0');
        int_part = if trimmed.is_empty() { "0".to_string() } else { trimmed.to_string() };
    } else {
        int_part.push('0');
    }

    // Parte fracionária: pesos de -1 para baixo. O primeiro grupo fracionário tem peso
    // -1; produzimos casas suficientes para cobrir `dscale`, depois truncamos/preenchemos.
    let mut frac_part = String::new();
    // Quantos grupos fracionários precisamos para cobrir dscale casas decimais.
    let frac_groups_needed = dscale.div_ceil(4);
    for k in 0..frac_groups_needed {
        let w = -1i64 - k as i64; // peso deste grupo fracionário
        let idx = weight as i64 - w;
        let g = if idx >= 0 && (idx as usize) < digits.len() {
            digits[idx as usize]
        } else {
            0
        };
        frac_part.push_str(&format!("{g:04}"));
    }
    // Ajusta a fração a exatamente `dscale` casas.
    let mut frac_bytes: Vec<u8> = frac_part.into_bytes();
    frac_bytes.resize(dscale, b'0');
    frac_bytes.truncate(dscale);
    let frac_str = String::from_utf8(frac_bytes).unwrap();

    if dscale == 0 {
        Ok(format!("{sign_str}{int_part}"))
    } else {
        Ok(format!("{sign_str}{int_part}.{frac_str}"))
    }
}

/// Converte dias desde 2000-01-01 (época do Postgres) para `"YYYY-MM-DD"`.
/// Suporta datas antes de 2000 (offset negativo). Algoritmo civil de Howard Hinnant.
fn decode_date_binary(days_since_2000: i32) -> String {
    // Época do Postgres → dias desde 1970-01-01 (Unix): 2000-01-01 são 10957 dias.
    let unix_days = days_since_2000 as i64 + 10_957;
    let (y, m, d) = civil_from_days(unix_days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Converte microsegundos desde 2000-01-01 00:00:00 (época do Postgres) para
/// `"YYYY-MM-DD HH:MM:SS"` (com `.ffffff` se houver fração). Offsets negativos
/// (antes de 2000) funcionam.
fn decode_timestamp_binary(micros_since_2000: i64) -> String {
    const USECS_PER_DAY: i64 = 86_400_000_000;
    // Divisão "floor" para offsets negativos (rem sempre >= 0).
    let mut day_offset = micros_since_2000.div_euclid(USECS_PER_DAY);
    let micros_in_day = micros_since_2000.rem_euclid(USECS_PER_DAY);
    day_offset = day_offset.saturating_add(10_957); // → dias desde 1970
    let (y, m, d) = civil_from_days(day_offset);

    let total_secs = micros_in_day / 1_000_000;
    let micros = micros_in_day % 1_000_000;
    let hh = total_secs / 3600;
    let mm = (total_secs % 3600) / 60;
    let ss = total_secs % 60;
    if micros == 0 {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    } else {
        // Casas decimais sem zeros à direita (como o output text do Postgres).
        let mut frac = format!("{micros:06}");
        while frac.ends_with('0') {
            frac.pop();
        }
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{frac}")
    }
}

/// Algoritmo civil de Howard Hinnant: dias desde 1970-01-01 → (ano, mês, dia).
/// Válido para todo o intervalo de datas do Gregoriano proléptico (inclui pré-1970).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ── Codificação de valores em formato BINÁRIO (inverso de `decode_binary`) ────
// Usado pelo COPY binário. Tudo *big-endian*; a época de date/timestamp é a do
// Postgres (2000-01-01). Os encoders devolvem os bytes do **valor** (sem o prefixo
// de comprimento — esse é escrito pelo enquadramento do COPY).

/// A assinatura fixa de um stream COPY binário (11 bytes): `PGCOPY\n\xff\r\n\0`.
const COPY_BINARY_SIGNATURE: &[u8; 11] = b"PGCOPY\n\xff\r\n\0";

/// Algoritmo civil de Howard Hinnant (inverso): (ano, mês, dia) → dias desde 1970-01-01.
/// Válido para todo o Gregoriano proléptico (inclui pré-1970).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let m = m as i64;
    let d = d as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Codifica uma `Cell` no formato **binário** do Postgres conforme o OID da coluna.
/// Inverso de `decode_binary`. `Cell::Null` nunca chega aqui (o NULL é tratado pelo
/// enquadramento com comprimento -1). Tipo/valor incompatível → `Err` explícito.
fn encode_binary(type_oid: i32, cell: &Cell) -> io::Result<Vec<u8>> {
    let mismatch = |want: &str| -> io::Error {
        proto(&format!("binary COPY: expected {want} for OID {type_oid}, got {cell:?}"))
    };
    match type_oid {
        oid::BOOL => match cell {
            Cell::Bool(b) => Ok(vec![if *b { 1 } else { 0 }]),
            Cell::Int(n) => Ok(vec![if *n != 0 { 1 } else { 0 }]),
            _ => Err(mismatch("bool")),
        },
        oid::INT2 => match cell {
            Cell::Int(n) => {
                let v = i16::try_from(*n).map_err(|_| proto("binary COPY: int2 out of range"))?;
                Ok(v.to_be_bytes().to_vec())
            }
            _ => Err(mismatch("int2")),
        },
        oid::INT4 => match cell {
            Cell::Int(n) => {
                let v = i32::try_from(*n).map_err(|_| proto("binary COPY: int4 out of range"))?;
                Ok(v.to_be_bytes().to_vec())
            }
            _ => Err(mismatch("int4")),
        },
        oid::INT8 => match cell {
            Cell::Int(n) => Ok(n.to_be_bytes().to_vec()),
            _ => Err(mismatch("int8")),
        },
        oid::OID => match cell {
            Cell::Int(n) => {
                let v = u32::try_from(*n).map_err(|_| proto("binary COPY: oid out of range"))?;
                Ok(v.to_be_bytes().to_vec())
            }
            _ => Err(mismatch("oid")),
        },
        oid::FLOAT4 => match cell {
            Cell::Float(f) => Ok((*f as f32).to_be_bytes().to_vec()),
            Cell::Int(n) => Ok((*n as f32).to_be_bytes().to_vec()),
            _ => Err(mismatch("float4")),
        },
        oid::FLOAT8 => match cell {
            Cell::Float(f) => Ok(f.to_be_bytes().to_vec()),
            Cell::Int(n) => Ok((*n as f64).to_be_bytes().to_vec()),
            _ => Err(mismatch("float8")),
        },
        oid::BYTEA => match cell {
            Cell::Bytes(b) => Ok(b.clone()),
            _ => Err(mismatch("bytea")),
        },
        oid::NUMERIC => match cell {
            Cell::Text(s) => encode_numeric_binary(s),
            Cell::Int(n) => encode_numeric_binary(&n.to_string()),
            Cell::Float(f) => encode_numeric_binary(&f.to_string()),
            _ => Err(mismatch("numeric")),
        },
        oid::DATE => match cell {
            Cell::Text(s) => Ok(encode_date_binary(s)?.to_be_bytes().to_vec()),
            _ => Err(mismatch("date")),
        },
        oid::TIMESTAMP | oid::TIMESTAMPTZ => match cell {
            Cell::Text(s) => Ok(encode_timestamp_binary(s)?.to_be_bytes().to_vec()),
            _ => Err(mismatch("timestamp")),
        },
        // text/varchar e quaisquer outros OIDs: serializamos como UTF-8 cru (o formato
        // binário de `text` é exatamente os bytes da string).
        _ => match cell {
            Cell::Text(s) => Ok(s.clone().into_bytes()),
            Cell::Int(n) => Ok(n.to_string().into_bytes()),
            Cell::Float(f) => Ok(f.to_string().into_bytes()),
            Cell::Bool(b) => Ok((if *b { "t" } else { "f" }).as_bytes().to_vec()),
            Cell::Bytes(b) => Ok(b.clone()),
            Cell::Null => Err(proto("binary COPY: unexpected NULL cell in encoder")),
        },
    }
}

/// Inverso de `decode_numeric_binary`: string decimal exata → corpo binário de `numeric`.
/// Layout: `i16 ndigits | i16 weight | u16 sign | i16 dscale | ndigits × i16` (grupos
/// base-10000). Suporta sinal, `NaN`/`Infinity`, e qualquer nº de casas decimais.
fn encode_numeric_binary(s: &str) -> io::Result<Vec<u8>> {
    const NUMERIC_POS: u16 = 0x0000;
    const NUMERIC_NEG: u16 = 0x4000;
    const NUMERIC_NAN: u16 = 0xC000;
    const NUMERIC_PINF: u16 = 0xD000;
    const NUMERIC_NINF: u16 = 0xF000;

    let put = |sign: u16, weight: i16, dscale: i16, digits: &[u16]| -> Vec<u8> {
        let mut b = Vec::with_capacity(8 + digits.len() * 2);
        b.extend_from_slice(&(digits.len() as i16).to_be_bytes());
        b.extend_from_slice(&weight.to_be_bytes());
        b.extend_from_slice(&sign.to_be_bytes());
        b.extend_from_slice(&dscale.to_be_bytes());
        for d in digits {
            b.extend_from_slice(&d.to_be_bytes());
        }
        b
    };

    let t = s.trim();
    match t {
        "NaN" | "nan" => return Ok(put(NUMERIC_NAN, 0, 0, &[])),
        "Infinity" | "inf" | "+Infinity" => return Ok(put(NUMERIC_PINF, 0, 0, &[])),
        "-Infinity" | "-inf" => return Ok(put(NUMERIC_NINF, 0, 0, &[])),
        _ => {}
    }

    // Sinal.
    let (sign, body) = if let Some(rest) = t.strip_prefix('-') {
        (NUMERIC_NEG, rest)
    } else if let Some(rest) = t.strip_prefix('+') {
        (NUMERIC_POS, rest)
    } else {
        (NUMERIC_POS, t)
    };

    // Parte inteira/fracionária.
    let (int_str, frac_str) = match body.split_once('.') {
        Some((i, f)) => (i, f),
        None => (body, ""),
    };
    if int_str.is_empty() && frac_str.is_empty() {
        return Err(proto(&format!("binary numeric: cannot parse `{s}`")));
    }
    if !int_str.bytes().all(|c| c.is_ascii_digit())
        || !frac_str.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(proto(&format!("binary numeric: invalid digits in `{s}`")));
    }
    let dscale = i16::try_from(frac_str.len())
        .map_err(|_| proto("binary numeric: too many fractional digits"))?;

    // Constrói a string de dígitos alinhada a grupos de 4: a parte inteira é alinhada
    // à esquerda (padding à esquerda) e a fracionária à direita (padding à direita), de
    // modo a que o ponto decimal caia numa fronteira de grupo.
    let int_trim = int_str.trim_start_matches('0');
    let int_norm = if int_trim.is_empty() { "" } else { int_trim };
    // Pad da parte inteira à esquerda para múltiplo de 4.
    let int_pad = (4 - int_norm.len() % 4) % 4;
    let mut int_padded = String::new();
    for _ in 0..int_pad {
        int_padded.push('0');
    }
    int_padded.push_str(int_norm);
    // Pad da parte fracionária à direita para múltiplo de 4.
    let frac_pad = (4 - frac_str.len() % 4) % 4;
    let mut frac_padded = String::from(frac_str);
    for _ in 0..frac_pad {
        frac_padded.push('0');
    }

    // `weight` é o índice (em grupos de 4) do grupo mais significativo da parte inteira,
    // contado a partir do ponto: o último grupo inteiro tem peso 0, o anterior 1, etc.
    let int_groups = int_padded.len() / 4;
    let weight: i16 = if int_groups == 0 {
        -1 // número < 1 (só fração): o 1º grupo fracionário tem peso -1
    } else {
        (int_groups as i16) - 1
    };

    // Junta os dígitos e parte em grupos de 4.
    let all = format!("{int_padded}{frac_padded}");
    let mut digits: Vec<u16> = Vec::with_capacity(all.len() / 4);
    let bytes = all.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let g = std::str::from_utf8(&bytes[i..i + 4]).unwrap();
        digits.push(g.parse::<u16>().unwrap());
        i += 4;
    }

    // Remove grupos zero à direita (não afetam o valor nem o dscale do output).
    while digits.last() == Some(&0) {
        digits.pop();
    }
    // Remove grupos zero à esquerda, ajustando o weight.
    let mut weight = weight;
    while digits.first() == Some(&0) {
        digits.remove(0);
        weight -= 1;
    }

    Ok(put(sign, weight, dscale, &digits))
}

/// Inverso de `decode_date_binary`: `"YYYY-MM-DD"` → dias desde 2000-01-01.
fn encode_date_binary(s: &str) -> io::Result<i32> {
    let (y, m, d) = parse_ymd(s)?;
    let unix_days = days_from_civil(y, m, d);
    let pg_days = unix_days - 10_957; // 2000-01-01 são 10957 dias desde 1970
    i32::try_from(pg_days).map_err(|_| proto("binary date: out of range"))
}

/// Inverso de `decode_timestamp_binary`: `"YYYY-MM-DD HH:MM:SS[.ffffff]"` →
/// microsegundos desde 2000-01-01 00:00:00. Aceita o separador ' ' ou 'T'.
fn encode_timestamp_binary(s: &str) -> io::Result<i64> {
    const USECS_PER_DAY: i64 = 86_400_000_000;
    let s = s.trim();
    // Separa a data da hora (espaço ou 'T'). Sem hora → meia-noite.
    let (date_part, time_part) = match s.find([' ', 'T']) {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s, ""),
    };
    let (y, m, d) = parse_ymd(date_part)?;
    let unix_days = days_from_civil(y, m, d);
    let pg_days = unix_days - 10_957;

    let (mut hh, mut mm, mut ss, mut micros): (i64, i64, i64, i64) = (0, 0, 0, 0);
    if !time_part.is_empty() {
        // Remove sufixo de fuso (`+00`, `Z`, …) — o instante já vem normalizado a UTC.
        let tp = time_part
            .trim_end_matches('Z')
            .split(['+'])
            .next()
            .unwrap_or(time_part);
        // Cuidado: '-' pode ser sinal de fuso; corta no último '-' se vier depois de ':'.
        let tp = match tp.rfind('-') {
            Some(i) if tp[..i].contains(':') => &tp[..i],
            _ => tp,
        };
        let (hms, frac) = match tp.split_once('.') {
            Some((a, b)) => (a, b),
            None => (tp, ""),
        };
        let mut it = hms.split(':');
        hh = it.next().unwrap_or("0").trim().parse().map_err(|_| proto("binary timestamp: bad hour"))?;
        mm = it.next().unwrap_or("0").trim().parse().map_err(|_| proto("binary timestamp: bad minute"))?;
        ss = it.next().unwrap_or("0").trim().parse().map_err(|_| proto("binary timestamp: bad second"))?;
        if !frac.is_empty() {
            // Normaliza a fração a 6 casas (microsegundos).
            let mut f = frac.to_string();
            f.truncate(6);
            while f.len() < 6 {
                f.push('0');
            }
            micros = f.parse().map_err(|_| proto("binary timestamp: bad fraction"))?;
        }
    }
    let micros_in_day = ((hh * 3600 + mm * 60 + ss) * 1_000_000) + micros;
    let total = pg_days
        .checked_mul(USECS_PER_DAY)
        .and_then(|d| d.checked_add(micros_in_day))
        .ok_or_else(|| proto("binary timestamp: out of range"))?;
    Ok(total)
}

/// Parte uma data `"YYYY-MM-DD"` em (ano, mês, dia) com validação.
fn parse_ymd(s: &str) -> io::Result<(i64, u32, u32)> {
    let s = s.trim();
    let mut it = s.split('-');
    // Suporta ano negativo? Não é necessário aqui; datas Postgres normais.
    let y: i64 = it.next().unwrap_or("").trim().parse().map_err(|_| proto("binary date: bad year"))?;
    let m: u32 = it.next().unwrap_or("").trim().parse().map_err(|_| proto("binary date: bad month"))?;
    let d: u32 = it.next().unwrap_or("").trim().parse().map_err(|_| proto("binary date: bad day"))?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(proto(&format!("binary date: out-of-range `{s}`")));
    }
    Ok((y, m, d))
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
        // ── Fase A: Parse + Describe do STATEMENT, para aprender os OIDs das colunas
        // ANTES do Bind. (Antes o Describe era do portal, depois do Bind; agora é do
        // statement, antes do Bind, para podermos escolher o formato por coluna.)
        // Parse: statement anónimo, sem tipos declarados (o servidor infere).
        let mut p = Buf::default();
        p.cstr(""); // nome do statement (anónimo)
        p.cstr(sql);
        p.i16(0); // 0 tipos de parâmetro declarados
        self.send_tagged(b'P', &p.b)?;
        // Describe do STATEMENT ('S') → ParameterDescription ('t') + RowDescription ('T').
        let mut d = Buf::default();
        d.raw(b"S");
        d.cstr("");
        self.send_tagged(b'D', &d.b)?;
        // Flush para forçar o servidor a responder já (sem Sync, para a transação
        // implícita continuar aberta até ao Execute/Sync da fase B).
        self.send_tagged(b'H', &[])?;

        // Lê até ter a descrição das colunas (ou NoData). Guarda nomes + OIDs.
        let (col_names, col_oids) = self.read_statement_describe()?;

        // Decide o formato por coluna: 1 = binário (se decodificável), 0 = texto.
        let formats: Vec<i16> =
            col_oids.iter().map(|&o| if oid_binary_decodable(o) { 1 } else { 0 }).collect();
        let is_binary: Vec<bool> = formats.iter().map(|&f| f == 1).collect();

        // ── Fase B: Bind (com os result-format-codes por coluna) + Execute + Sync.
        let mut b = Buf::default();
        b.cstr(""); // portal
        b.cstr(""); // statement
        b.i16(0); // 0 códigos de formato de parâmetro → todos texto (params vão como texto)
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
        // Result-format-codes: um array com um código por coluna.
        b.i16(formats.len() as i16);
        for f in &formats {
            b.i16(*f);
        }
        self.send_tagged(b'B', &b.b)?;
        // Execute (sem limite de linhas) + Sync.
        let mut e = Buf::default();
        e.cstr("");
        e.i32(0);
        self.send_tagged(b'E', &e.b)?;
        self.send_tagged(b'S', &[])?;
        self.collect_results_typed(col_names, col_oids, is_binary)
    }

    /// Lê a resposta ao Describe do STATEMENT (após Parse+Describe('S')+Flush):
    /// `ParseComplete` ('1'), `ParameterDescription` ('t') e ou `RowDescription` ('T')
    /// ou `NoData` ('n'). Devolve `(nomes, OIDs)` das colunas (vazios se NoData).
    fn read_statement_describe(&self) -> io::Result<(Vec<String>, Vec<i32>)> {
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'1' => { /* ParseComplete — ignora */ }
                b't' => { /* ParameterDescription — não precisamos dos tipos aqui */ }
                b'n' => return Ok((Vec::new(), Vec::new())), // NoData (ex.: INSERT sem RETURNING)
                b'T' => {
                    let mut r = Reader::new(&body);
                    let n = r.i16()? as usize;
                    let mut names = Vec::with_capacity(n);
                    let mut oids = Vec::with_capacity(n);
                    for _ in 0..n {
                        let name = r.cstr()?;
                        let _table_oid = r.i32()?;
                        let _col_attr = r.i16()?;
                        let type_oid = r.i32()?;
                        let _type_size = r.i16()?;
                        let _type_mod = r.i32()?;
                        let _format = r.i16()?;
                        names.push(name);
                        oids.push(type_oid);
                    }
                    return Ok((names, oids));
                }
                b'E' => {
                    // Erro no Parse/Describe. Faz Sync para repor o estado da ligação e
                    // drena até ao ReadyForQuery antes de propagar o erro.
                    let e = self.parse_error(&body);
                    let _ = self.send_tagged(b'S', &[]);
                    self.drain_until_ready();
                    return Err(e);
                }
                b'N' => { /* NoticeResponse */ }
                other => {
                    return Err(proto(&format!(
                        "unexpected message during statement describe: {}",
                        other as char
                    )))
                }
            }
        }
    }

    /// Drena mensagens até ao `ReadyForQuery` ('Z'), descartando-as (recuperação de erro).
    fn drain_until_ready(&self) {
        while let Ok((tag, _)) = self.read_message() {
            if tag == b'Z' {
                break;
            }
        }
    }

    /// Lê mensagens até `ReadyForQuery`, montando o `QueryResult` — caminho **texto**
    /// (simple query, e qualquer coluna não pedida em binário). Um `ErrorResponse` é
    /// capturado e devolvido como `Err` (depois de drenar até ao `Z`).
    fn collect_results(&self) -> io::Result<QueryResult> {
        // Sem tipos pré-conhecidos e sem colunas binárias: tudo via RowDescription + texto.
        self.collect_loop(QueryResult::default(), Vec::new(), Vec::new())
    }

    /// Variante do `collect_results` para o **extended query** com formato binário por
    /// coluna: já sabemos os nomes/OIDs (do Describe do statement) e que colunas vêm em
    /// binário. Não chega uma `RowDescription` nova (já descrevemos), por isso semeamos
    /// as colunas e descodificamos cada `DataRow` conforme `is_binary[i]`.
    fn collect_results_typed(
        &self,
        col_names: Vec<String>,
        col_oids: Vec<i32>,
        is_binary: Vec<bool>,
    ) -> io::Result<QueryResult> {
        let res = QueryResult { columns: col_names, ..Default::default() };
        self.collect_loop(res, col_oids, is_binary)
    }

    /// Ciclo partilhado de recolha de resultados. `col_oids`/`is_binary` semeiam o estado
    /// para o caminho binário; no caminho texto vêm vazios e são preenchidos por `'T'`.
    fn collect_loop(
        &self,
        mut res: QueryResult,
        mut col_oids: Vec<i32>,
        mut is_binary: Vec<bool>,
    ) -> io::Result<QueryResult> {
        let mut pending_err: Option<io::Error> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'T' => {
                    // RowDescription (caminho texto / simple query).
                    let mut r = Reader::new(&body);
                    let n = r.i16()? as usize;
                    res.result_sets += 1;
                    res.columns.clear();
                    col_oids.clear();
                    is_binary.clear();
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
                        is_binary.push(false); // RowDescription só surge no caminho texto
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
                            if is_binary.get(i).copied().unwrap_or(false) {
                                row.push(decode_binary(oid, raw)?);
                            } else {
                                row.push(decode_text(oid, raw));
                            }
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

    /// **COPY FROM STDIN** (bulk insert): carrega `rows` numa tabela em lote, muito mais
    /// rápido do que `INSERT` linha-a-linha. `sql` é uma instrução
    /// `COPY tbl (cols...) FROM STDIN` (formato texto). Cada célula é `Some(texto)` ou
    /// `None` (= NULL → `\N`). Devolve o nº de linhas carregadas.
    ///
    /// Protocolo: `Query` → `CopyInResponse` ('G') → vários `CopyData` ('d') →
    /// `CopyDone` ('c') → `CommandComplete` + `ReadyForQuery`. Em caso de erro a meio
    /// envia-se `CopyFail` ('f') para o servidor abortar de forma limpa.
    pub fn copy_in(&self, sql: &str, rows: &[Vec<Option<String>>]) -> io::Result<u64> {
        // Envia a Query que abre o modo COPY.
        let mut q = Buf::default();
        q.cstr(sql);
        self.send_tagged(b'Q', &q.b)?;

        // Espera o CopyInResponse ('G'). Pelo caminho pode vir um ErrorResponse (ex.: a
        // tabela/colunas não existem) → propaga depois de drenar até ao ReadyForQuery.
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'G' => break, // CopyInResponse — o servidor está pronto a receber dados.
                b'N' => { /* NoticeResponse — ignora */ }
                b'E' => {
                    let e = self.parse_error(&body);
                    self.drain_until_ready();
                    return Err(e);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message before CopyInResponse: {}",
                        other as char
                    )))
                }
            }
        }

        // Stream das linhas em formato texto COPY. Agrupamos várias linhas por mensagem
        // CopyData para reduzir o overhead de framing (mais throughput).
        const FLUSH_BYTES: usize = 64 * 1024;
        let mut batch: Vec<u8> = Vec::with_capacity(FLUSH_BYTES + 1024);
        let stream_result: io::Result<()> = (|| {
            for row in rows {
                encode_copy_row(&mut batch, row);
                if batch.len() >= FLUSH_BYTES {
                    self.send_tagged(b'd', &batch)?;
                    batch.clear();
                }
            }
            if !batch.is_empty() {
                self.send_tagged(b'd', &batch)?;
                batch.clear();
            }
            Ok(())
        })();

        // Se a escrita falhou, tenta avisar o servidor com CopyFail (best-effort) e
        // propaga o erro original.
        if let Err(e) = stream_result {
            let mut f = Buf::default();
            f.cstr("ayize copy_in aborted");
            let _ = self.send_tagged(b'f', &f.b);
            self.drain_until_ready();
            return Err(e);
        }

        // CopyDone ('c') → o servidor finaliza e responde com CommandComplete + ReadyForQuery.
        self.send_tagged(b'c', &[])?;

        let mut affected: i64 = 0;
        let mut pending_err: Option<io::Error> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'C' => {
                    let mut r = Reader::new(&body);
                    let tag_str = r.cstr()?;
                    affected = parse_affected(&tag_str);
                }
                b'N' => { /* NoticeResponse */ }
                b'E' => pending_err = Some(self.parse_error(&body)),
                b'Z' => {
                    if let Some(e) = pending_err {
                        return Err(e);
                    }
                    return Ok(affected.max(0) as u64);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message after CopyDone: {}",
                        other as char
                    )))
                }
            }
        }
    }

    /// **COPY TO STDOUT** (bulk export): lê todas as linhas de
    /// `COPY tbl TO STDOUT` (formato texto) e devolve-as como `Vec<Vec<Option<String>>>`
    /// (`None` = NULL). Cada coluna é o texto cru desescapado (sem descodificação por
    /// tipo — o COPY text não traz OIDs).
    ///
    /// Protocolo: `Query` → `CopyOutResponse` ('H') → vários `CopyData` ('d') →
    /// `CopyDone` ('c') → `CommandComplete` + `ReadyForQuery`.
    pub fn copy_out(&self, sql: &str) -> io::Result<Vec<Vec<Option<String>>>> {
        let mut q = Buf::default();
        q.cstr(sql);
        self.send_tagged(b'Q', &q.b)?;

        // Espera o CopyOutResponse ('H').
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'H' => break, // CopyOutResponse — seguem-se os CopyData.
                b'N' => { /* NoticeResponse */ }
                b'E' => {
                    let e = self.parse_error(&body);
                    self.drain_until_ready();
                    return Err(e);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message before CopyOutResponse: {}",
                        other as char
                    )))
                }
            }
        }

        // Lê os CopyData ('d') até ao CopyDone ('c'). Cada CopyData traz uma ou mais
        // linhas completas terminadas em '\n' (no formato texto do Postgres uma linha
        // nunca é partida entre mensagens, mas não confiamos nisso: acumulamos e partimos
        // por '\n').
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut leftover: Vec<u8> = Vec::new();
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'd' => {
                    leftover.extend_from_slice(&body);
                    // Parte por '\n' (o terminador de linha do COPY text), processando
                    // só as linhas completas; guarda o resto para o próximo bloco.
                    let mut start = 0;
                    while let Some(nl) = leftover[start..].iter().position(|&b| b == b'\n') {
                        let end = start + nl;
                        rows.push(decode_copy_row(&leftover[start..end])?);
                        start = end + 1;
                    }
                    leftover.drain(..start);
                }
                b'c' => break, // CopyDone — fim dos dados.
                b'N' => { /* NoticeResponse */ }
                b'E' => {
                    let e = self.parse_error(&body);
                    self.drain_until_ready();
                    return Err(e);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message during COPY out: {}",
                        other as char
                    )))
                }
            }
        }
        // Linha final sem '\n' (não devia acontecer no formato texto, mas é robusto).
        if !leftover.is_empty() {
            rows.push(decode_copy_row(&leftover)?);
        }

        // Após CopyDone: CommandComplete + ReadyForQuery.
        let mut pending_err: Option<io::Error> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'C' => { /* CommandComplete — a contagem não interessa aqui */ }
                b'N' => { /* NoticeResponse */ }
                b'E' => pending_err = Some(self.parse_error(&body)),
                b'Z' => {
                    if let Some(e) = pending_err {
                        return Err(e);
                    }
                    return Ok(rows);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message after COPY out data: {}",
                        other as char
                    )))
                }
            }
        }
    }

    /// **COPY FROM STDIN com `FORMAT binary`** (bulk insert binário): mais rápido e
    /// **exato** para numerics/timestamps (sem ida-e-volta por texto). `sql` tem de ser
    /// `COPY tbl (cols...) FROM STDIN WITH (FORMAT binary)`. `rows` são células tipadas
    /// (`Cell`), `oids` os OIDs das colunas (um por coluna). `Cell::Null` → campo NULL.
    /// Devolve o nº de linhas carregadas.
    ///
    /// Stream: assinatura (11 bytes) + flags(i32=0) + header-ext-len(i32=0); por linha
    /// `i16 field-count` e por campo `i32 len` (-1=NULL) + valor binário; trailer `i16 -1`.
    pub fn copy_in_binary(&self, sql: &str, rows: &[Vec<Cell>], oids: &[i32]) -> io::Result<u64> {
        let mut q = Buf::default();
        q.cstr(sql);
        self.send_tagged(b'Q', &q.b)?;

        // Espera o CopyInResponse ('G').
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'G' => break,
                b'N' => { /* NoticeResponse */ }
                b'E' => {
                    let e = self.parse_error(&body);
                    self.drain_until_ready();
                    return Err(e);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message before CopyInResponse (binary): {}",
                        other as char
                    )))
                }
            }
        }

        // Stream binário, agrupando linhas por CopyData para mais throughput.
        const FLUSH_BYTES: usize = 64 * 1024;
        let mut batch: Vec<u8> = Vec::with_capacity(FLUSH_BYTES + 1024);
        // Cabeçalho do stream (só uma vez, no início).
        batch.extend_from_slice(COPY_BINARY_SIGNATURE);
        batch.extend_from_slice(&0i32.to_be_bytes()); // flags
        batch.extend_from_slice(&0i32.to_be_bytes()); // header extension length

        let stream_result: io::Result<()> = (|| {
            for row in rows {
                if row.len() != oids.len() {
                    return Err(proto(&format!(
                        "binary COPY: row has {} fields but {} OIDs were given",
                        row.len(),
                        oids.len()
                    )));
                }
                if row.len() > i16::MAX as usize {
                    return Err(proto("binary COPY: too many fields in a row"));
                }
                batch.extend_from_slice(&(row.len() as i16).to_be_bytes());
                for (cell, &o) in row.iter().zip(oids.iter()) {
                    if matches!(cell, Cell::Null) {
                        batch.extend_from_slice(&(-1i32).to_be_bytes());
                    } else {
                        let v = encode_binary(o, cell)?;
                        if v.len() > i32::MAX as usize {
                            return Err(proto("binary COPY: field too large"));
                        }
                        batch.extend_from_slice(&(v.len() as i32).to_be_bytes());
                        batch.extend_from_slice(&v);
                    }
                }
                if batch.len() >= FLUSH_BYTES {
                    self.send_tagged(b'd', &batch)?;
                    batch.clear();
                }
            }
            // Trailer: i16 -1.
            batch.extend_from_slice(&(-1i16).to_be_bytes());
            self.send_tagged(b'd', &batch)?;
            batch.clear();
            Ok(())
        })();

        if let Err(e) = stream_result {
            let mut f = Buf::default();
            f.cstr("ayize copy_in_binary aborted");
            let _ = self.send_tagged(b'f', &f.b);
            self.drain_until_ready();
            return Err(e);
        }

        self.send_tagged(b'c', &[])?; // CopyDone

        let mut affected: i64 = 0;
        let mut pending_err: Option<io::Error> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'C' => {
                    let mut r = Reader::new(&body);
                    let tag_str = r.cstr()?;
                    affected = parse_affected(&tag_str);
                }
                b'N' => { /* NoticeResponse */ }
                b'E' => pending_err = Some(self.parse_error(&body)),
                b'Z' => {
                    if let Some(e) = pending_err {
                        return Err(e);
                    }
                    return Ok(affected.max(0) as u64);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message after CopyDone (binary): {}",
                        other as char
                    )))
                }
            }
        }
    }

    /// **COPY TO STDOUT com `FORMAT binary`** (bulk export binário). `sql` tem de ser
    /// `COPY (...) TO STDOUT WITH (FORMAT binary)`. `oids` são os OIDs das colunas (na
    /// ordem do SELECT) para descodificar cada campo via `decode_binary`. Devolve
    /// `Vec<Vec<Cell>>` (`Cell::Null` = NULL). O stream binário **não** transporta OIDs,
    /// por isso o chamador tem de os fornecer.
    pub fn copy_out_binary(&self, sql: &str, oids: &[i32]) -> io::Result<Vec<Vec<Cell>>> {
        let mut q = Buf::default();
        q.cstr(sql);
        self.send_tagged(b'Q', &q.b)?;

        // Espera o CopyOutResponse ('H').
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'H' => break,
                b'N' => { /* NoticeResponse */ }
                b'E' => {
                    let e = self.parse_error(&body);
                    self.drain_until_ready();
                    return Err(e);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message before CopyOutResponse (binary): {}",
                        other as char
                    )))
                }
            }
        }

        // Acumula todos os CopyData ('d') até ao CopyDone ('c'); o stream binário pode
        // ser partido em qualquer fronteira de byte entre mensagens, por isso juntamos
        // tudo e só depois fazemos o parsing.
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'd' => buf.extend_from_slice(&body),
                b'c' => break,
                b'N' => { /* NoticeResponse */ }
                b'E' => {
                    let e = self.parse_error(&body);
                    self.drain_until_ready();
                    return Err(e);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message during binary COPY out: {}",
                        other as char
                    )))
                }
            }
        }

        let rows = parse_copy_binary_stream(&buf, oids)?;

        // Após CopyDone: CommandComplete + ReadyForQuery.
        let mut pending_err: Option<io::Error> = None;
        loop {
            let (tag, body) = self.read_message()?;
            match tag {
                b'C' => { /* CommandComplete */ }
                b'N' => { /* NoticeResponse */ }
                b'E' => pending_err = Some(self.parse_error(&body)),
                b'Z' => {
                    if let Some(e) = pending_err {
                        return Err(e);
                    }
                    return Ok(rows);
                }
                other => {
                    return Err(proto(&format!(
                        "unexpected message after binary COPY out data: {}",
                        other as char
                    )))
                }
            }
        }
    }

    /// **Pipelining**: envia vários *extended queries* de seguida (Parse/Bind/Describe/
    /// Execute para cada um) e **um único** `Sync` no fim, depois lê todos os resultados
    /// por ordem. Poupa round-trips (uma ida-e-volta para N statements em vez de N).
    ///
    /// `statements` é uma lista de `(sql, params)` (params em formato texto, `None`=NULL).
    /// Devolve um `QueryResult` por statement, na mesma ordem. Se um statement falhar
    /// (`ErrorResponse`), o Postgres **salta** os restantes até ao `Sync`: marcamos esse
    /// statement com o erro (no `command_tag`) e os seguintes como ignorados — o
    /// resultado diz exatamente qual statement falhou (nunca falha em silêncio).
    pub fn pipeline(
        &self,
        statements: &[(String, Vec<Option<String>>)],
    ) -> io::Result<Vec<QueryResult>> {
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        for (sql, params) in statements {
            if params.len() > i16::MAX as usize {
                return Err(proto("too many bind parameters in pipeline statement"));
            }
            // Parse (statement anónimo; o servidor infere os tipos).
            let mut p = Buf::default();
            p.cstr("");
            p.cstr(sql);
            p.i16(0);
            self.send_tagged(b'P', &p.b)?;
            // Bind (portal anónimo; params em texto; resultados em texto).
            let mut b = Buf::default();
            b.cstr(""); // portal
            b.cstr(""); // statement
            b.i16(0); // 0 códigos de formato de parâmetro → texto
            b.i16(params.len() as i16);
            for param in params {
                match param {
                    None => b.i32(-1),
                    Some(s) => {
                        b.i32(s.len() as i32);
                        b.raw(s.as_bytes());
                    }
                }
            }
            b.i16(0); // 0 result-format-codes → todas as colunas em texto
            self.send_tagged(b'B', &b.b)?;
            // Describe do portal ('P') → RowDescription (para os nomes das colunas).
            let mut d = Buf::default();
            d.raw(b"P");
            d.cstr("");
            self.send_tagged(b'D', &d.b)?;
            // Execute (sem limite de linhas).
            let mut e = Buf::default();
            e.cstr("");
            e.i32(0);
            self.send_tagged(b'E', &e.b)?;
        }
        // Um único Sync no fim de todo o lote.
        self.send_tagged(b'S', &[])?;

        // Lê todas as respostas, agrupando por statement. O Postgres envia, por statement
        // e por ordem: [ParseComplete][BindComplete][RowDescription|NoData][DataRow…]
        // [CommandComplete]. Um único ReadyForQuery surge no fim (depois do Sync). Em
        // caso de erro, vem um ErrorResponse e os statements seguintes são saltados (só
        // ParseComplete não chega) até ao ReadyForQuery.
        let n = statements.len();
        // Recolhe todas as mensagens até ao ReadyForQuery (único, após o Sync), depois
        // agrupa-as por statement com a função pura `group_pipeline_results`.
        let mut msgs: Vec<(u8, Vec<u8>)> = Vec::new();
        loop {
            let (tag, body) = self.read_message()?;
            let is_ready = tag == b'Z';
            msgs.push((tag, body));
            if is_ready {
                break;
            }
        }
        group_pipeline_results(&msgs, n)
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
        parse_error_body(body)
    }
}

/// Versão livre de `parse_error` (não usa `self`) — partilhada com o agrupador de
/// resultados de pipeline, que é testável sem ligação.
fn parse_error_body(body: &[u8]) -> io::Error {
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

/// Agrupa as mensagens de resposta de um lote de pipeline (já lidas do socket) em um
/// `QueryResult` por statement. Pura (sem I/O) → testável com mensagens sintéticas.
/// `n` é o nº de statements enviados. Erro num statement marca o lote como falhado e os
/// restantes ficam "skipped" (nunca devolve menos de `n` resultados).
fn group_pipeline_results(msgs: &[(u8, Vec<u8>)], n: usize) -> io::Result<Vec<QueryResult>> {
    let mut results: Vec<QueryResult> = Vec::with_capacity(n);
    let mut cur = QueryResult::default();
    let mut cur_oids: Vec<i32> = Vec::new();
    let mut failed = false;
    for (tag, body) in msgs {
        match *tag {
            b'1' | b'2' | b't' | b'3' => { /* ParseComplete/BindComplete/ParamDesc/CloseComplete */ }
            b'T' => {
                let mut r = Reader::new(body);
                let cnt = r.i16()? as usize;
                cur.columns.clear();
                cur_oids.clear();
                for _ in 0..cnt {
                    let name = r.cstr()?;
                    let _table_oid = r.i32()?;
                    let _col_attr = r.i16()?;
                    let type_oid = r.i32()?;
                    let _type_size = r.i16()?;
                    let _type_mod = r.i32()?;
                    let _format = r.i16()?;
                    cur.columns.push(name);
                    cur_oids.push(type_oid);
                }
            }
            b'n' => { /* NoData */ }
            b'D' => {
                let mut r = Reader::new(body);
                let cnt = r.i16()? as usize;
                let mut row = Vec::with_capacity(cnt);
                for i in 0..cnt {
                    let len = r.i32()?;
                    if len < 0 {
                        row.push(Cell::Null);
                    } else {
                        let raw = r.bytes(len as usize)?;
                        let oid = cur_oids.get(i).copied().unwrap_or(0);
                        row.push(decode_text(oid, raw)); // pipeline pede tudo em texto
                    }
                }
                cur.rows.push(row);
            }
            b'C' => {
                let mut r = Reader::new(body);
                let tag_str = r.cstr()?;
                cur.affected = parse_affected(&tag_str);
                cur.command_tag = tag_str;
                results.push(std::mem::take(&mut cur));
                cur_oids.clear();
            }
            b'I' => {
                // EmptyQueryResponse — resultado vazio para este statement.
                results.push(std::mem::take(&mut cur));
                cur_oids.clear();
            }
            b'E' => {
                let e = parse_error_body(body);
                results.push(QueryResult {
                    command_tag: format!("ERROR: {e}"),
                    affected: -1,
                    ..Default::default()
                });
                cur = QueryResult::default();
                cur_oids.clear();
                failed = true;
            }
            b'N' | b'S' => { /* NoticeResponse / ParameterStatus — ignora */ }
            b'Z' => { /* ReadyForQuery — fim do lote (já tratado pelo chamador) */ }
            other => {
                return Err(proto(&format!(
                    "unexpected message in pipeline result: {}",
                    other as char
                )))
            }
        }
    }

    // Statements posteriores a um erro foram saltados pelo servidor → "skipped".
    if failed {
        while results.len() < n {
            results.push(QueryResult {
                command_tag:
                    "SKIPPED: statement not executed (a previous statement in the pipeline failed)"
                        .to_string(),
                affected: -1,
                ..Default::default()
            });
        }
    }
    if results.len() != n {
        return Err(proto(&format!("pipeline expected {n} results but got {}", results.len())));
    }
    Ok(results)
}

// ── Negociação SSL/TLS (antes do StartupMessage) ─────────────────────────────

/// Emite, **no máximo uma vez por processo**, um aviso em `stderr` quando a ligação acaba
/// por ficar **não autenticada**. Mantém o default compatível com `libpq` (a ligação não é
/// recusada), mas deixa de ser um *downgrade silencioso*: o utilizador é avisado do risco e
/// da correção. Não é chamado nos modos `verify-ca`/`verify-full` (autenticados) nem em
/// `disable` (o utilizador optou explicitamente por texto-em-claro).
///
/// Matriz (sslmode → resultado efetivo → aviso?):
///   disable     → texto-em-claro (explícito)            → NÃO
///   prefer      → TLS + cert aceite-sem-verificar        → SIM (encriptado, não autenticado)
///   prefer      → fallback p/ texto-em-claro (server N)   → SIM (texto-em-claro)
///   require     → TLS + cert aceite-sem-verificar        → SIM (encriptado, não autenticado)
///   verify-ca   → TLS + cadeia verificada                → NÃO
///   verify-full → TLS + cadeia + hostname verificados    → NÃO
fn warn_unauthenticated_once(detail: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    eprintln!(
        "warning: postgres connection is not authenticated ({detail}); \
         set sslmode=verify-full to authenticate the server"
    );
}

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
            // encriptado mas SEM verificação de cadeia (prefer/require) → não autenticado.
            if !verify {
                warn_unauthenticated_once(&format!(
                    "sslmode={} encrypts but does not verify the server certificate",
                    sslmode_name(sslmode)
                ));
            }
            let tls = tls_wrap(tcp, host, verify, verify_hostname)?;
            Ok(Transport::Tls(RefCell::new(Box::new(tls))))
        }
        b'N' => {
            // Servidor recusa TLS.
            match sslmode {
                SslMode::Prefer => {
                    // fallback silencioso para texto-em-claro → avisa (uma vez).
                    warn_unauthenticated_once("sslmode=prefer fell back to plaintext");
                    Ok(Transport::Plain(tcp))
                }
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
    let _ = crate::tls::provider().install_default();

    let config = if verify {
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
        if verify_hostname {
            // verify-full: cadeia + hostname (verificador WebPKI default).
            crate::tls::client_builder().map_err(io::Error::other)?.with_root_certificates(roots).with_no_client_auth()
        } else {
            // verify-ca: cadeia sim, hostname não → verificador que salta o nome.
            let inner = rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::new(crate::tls::provider()))
                .build()
                .map_err(|e| io::Error::other(format!("TLS verifier setup failed: {e}")))?;
            crate::tls::client_builder().map_err(io::Error::other)?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoHostnameVerifier { inner }))
                .with_no_client_auth()
        }
    } else {
        // require/prefer: aceita qualquer certificado (só encriptação).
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

// ── Formato texto do COPY (escaping/unescaping) ──────────────────────────────
// O formato texto do COPY do Postgres é: colunas separadas por TAB, linhas por '\n';
// NULL é `\N`; e dentro de cada campo os caracteres especiais vão escapados com '\':
// `\\` (backslash), `\t` (tab), `\n` (newline), `\r` (CR). Ver a documentação do COPY
// ("Text Format"). Escapamos exatamente este conjunto e desescapamos o conjunto
// reconhecido pelo Postgres na leitura.

/// Escreve uma célula (texto) no buffer, escapando os caracteres especiais do COPY text.
fn escape_copy_field(out: &mut Vec<u8>, s: &str) {
    for &b in s.as_bytes() {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            other => out.push(other),
        }
    }
}

/// Codifica uma linha completa (terminada em '\n') no formato texto do COPY,
/// acrescentando-a a `out`. `None` numa célula vira `\N` (NULL).
fn encode_copy_row(out: &mut Vec<u8>, row: &[Option<String>]) {
    for (i, cell) in row.iter().enumerate() {
        if i > 0 {
            out.push(b'\t');
        }
        match cell {
            None => out.extend_from_slice(b"\\N"),
            Some(s) => escape_copy_field(out, s),
        }
    }
    out.push(b'\n');
}

/// Desescapa um único campo do COPY text → `Some(texto)`, ou `None` se o campo for
/// exatamente `\N` (NULL). Reconhece as sequências `\\`, `\t`, `\n`, `\r`, `\b`, `\f`,
/// `\v` e `\NNN` (octal); uma `\` seguida de qualquer outro byte mantém esse byte
/// (comportamento do Postgres). Devolve `Err` se o campo for UTF-8 inválido.
fn unescape_copy_field(field: &[u8]) -> io::Result<Option<String>> {
    if field == b"\\N" {
        return Ok(None);
    }
    let mut out: Vec<u8> = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let b = field[i];
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        // Sequência de escape: precisa de pelo menos mais um byte.
        i += 1;
        if i >= field.len() {
            // '\' final solto → mantém literal (defensivo, não entra em pânico).
            out.push(b'\\');
            break;
        }
        let c = field[i];
        match c {
            b'\\' => out.push(b'\\'),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            b'0'..=b'7' => {
                // Escape octal `\NNN` (1 a 3 dígitos octais).
                let mut val: u32 = (c - b'0') as u32;
                let mut taken = 1;
                while taken < 3 && i + 1 < field.len() && (b'0'..=b'7').contains(&field[i + 1]) {
                    i += 1;
                    val = val * 8 + (field[i] - b'0') as u32;
                    taken += 1;
                }
                out.push((val & 0xff) as u8);
            }
            other => out.push(other), // `\x` desconhecido → mantém o byte literal
        }
        i += 1;
    }
    String::from_utf8(out)
        .map(Some)
        .map_err(|_| proto("invalid UTF-8 in COPY field"))
}

// ── Formato binário do COPY (parsing do stream) ──────────────────────────────

/// Faz o parsing completo de um stream COPY **binário** já recolhido em memória:
/// assinatura (11 bytes) + flags(i32) + header-ext-len(i32) + (linhas) + trailer(i16 -1).
/// `oids` descodifica cada campo (na ordem das colunas). Qualquer truncagem → `Err`.
fn parse_copy_binary_stream(buf: &[u8], oids: &[i32]) -> io::Result<Vec<Vec<Cell>>> {
    let mut r = Reader::new(buf);
    // Assinatura.
    let sig = r.bytes(11)?;
    if sig != COPY_BINARY_SIGNATURE {
        return Err(proto("binary COPY out: bad PGCOPY signature"));
    }
    let _flags = r.i32()?;
    let ext_len = r.i32()?;
    if ext_len < 0 {
        return Err(proto("binary COPY out: negative header extension length"));
    }
    let _ext = r.bytes(ext_len as usize)?; // ignoramos a extensão do cabeçalho

    let mut rows: Vec<Vec<Cell>> = Vec::new();
    loop {
        let field_count = r.i16()?;
        if field_count == -1 {
            break; // trailer — fim do stream
        }
        if field_count < 0 {
            return Err(proto("binary COPY out: invalid field count"));
        }
        let field_count = field_count as usize;
        let mut row = Vec::with_capacity(field_count);
        for i in 0..field_count {
            let len = r.i32()?;
            if len < 0 {
                row.push(Cell::Null);
            } else {
                let raw = r.bytes(len as usize)?;
                let oid = oids.get(i).copied().unwrap_or(0);
                // OID 0 ou desconhecido: trata como `text` (bytes UTF-8 crus).
                if oid == 0 {
                    row.push(Cell::Text(String::from_utf8_lossy(raw).into_owned()));
                } else if oid_binary_decodable(oid) {
                    row.push(decode_binary(oid, raw)?);
                } else {
                    // OID conhecido mas sem decoder binário (ex.: text/varchar/json): os
                    // bytes binários de tipos textuais são exatamente a string.
                    row.push(Cell::Text(String::from_utf8_lossy(raw).into_owned()));
                }
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Descodifica uma linha do COPY text (sem o '\n' final) → células (TAB separa colunas).
fn decode_copy_row(line: &[u8]) -> io::Result<Vec<Option<String>>> {
    // Parte por TAB sem ser enganado por TABs escapados: um TAB dentro de um campo vem
    // sempre como `\t` (literalmente '\' + 't'), nunca como o byte 0x09 cru. Logo
    // podemos partir pelo byte 0x09 com segurança.
    let mut cells = Vec::new();
    for field in line.split(|&b| b == b'\t') {
        cells.push(unescape_copy_field(field)?);
    }
    Ok(cells)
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
    fn decode_binary_inteiros_floats_bool() {
        // int4 = 305419896 (0x12345678), BE.
        assert_eq!(decode_binary(oid::INT4, &[0x12, 0x34, 0x56, 0x78]).unwrap(), Cell::Int(305_419_896));
        // int4 negativo (-1).
        assert_eq!(decode_binary(oid::INT4, &[0xff, 0xff, 0xff, 0xff]).unwrap(), Cell::Int(-1));
        // int2 = -2.
        assert_eq!(decode_binary(oid::INT2, &[0xff, 0xfe]).unwrap(), Cell::Int(-2));
        // int8 = 1.
        assert_eq!(
            decode_binary(oid::INT8, &[0, 0, 0, 0, 0, 0, 0, 1]).unwrap(),
            Cell::Int(1)
        );
        // oid (u32) máximo → 4294967295 como i64.
        assert_eq!(
            decode_binary(oid::OID, &[0xff, 0xff, 0xff, 0xff]).unwrap(),
            Cell::Int(4_294_967_295)
        );
        // float8 = 3.5 → bits BE 0x400C000000000000.
        assert_eq!(
            decode_binary(oid::FLOAT8, &3.5f64.to_be_bytes()).unwrap(),
            Cell::Float(3.5)
        );
        // float4 = -1.5.
        assert_eq!(
            decode_binary(oid::FLOAT4, &(-1.5f32).to_be_bytes()).unwrap(),
            Cell::Float(-1.5)
        );
        // float4 dá o mesmo que o texto do servidor: 0.1, e não 0.10000000149011612.
        for s in ["0.1", "-0.3", "123.45678", "16777215", "3.4028235e+38", "1e-45", "Infinity", "-Infinity"] {
            let x: f32 = s.parse().unwrap();
            assert_eq!(
                decode_binary(oid::FLOAT4, &x.to_be_bytes()).unwrap(),
                decode_text(oid::FLOAT4, s.as_bytes()),
                "{s}"
            );
        }
        let nan = decode_binary(oid::FLOAT4, &f32::NAN.to_be_bytes()).unwrap();
        assert!(matches!(nan, Cell::Float(f) if f.is_nan()));
        // bool true/false.
        assert_eq!(decode_binary(oid::BOOL, &[1]).unwrap(), Cell::Bool(true));
        assert_eq!(decode_binary(oid::BOOL, &[0]).unwrap(), Cell::Bool(false));
        // bytea = raw bytes.
        assert_eq!(decode_binary(oid::BYTEA, b"Hi").unwrap(), Cell::Bytes(b"Hi".to_vec()));
        // valor truncado → Err (sem pânico).
        assert!(decode_binary(oid::INT4, &[0, 0]).is_err());
        assert!(decode_binary(oid::BOOL, &[]).is_err());
    }

    /// Constrói o corpo binário de um `numeric` a partir dos campos do header + dígitos.
    fn numeric_bytes(ndigits: i16, weight: i16, sign: u16, dscale: i16, digits: &[u16]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&ndigits.to_be_bytes());
        b.extend_from_slice(&weight.to_be_bytes());
        b.extend_from_slice(&sign.to_be_bytes());
        b.extend_from_slice(&dscale.to_be_bytes());
        for d in digits {
            b.extend_from_slice(&d.to_be_bytes());
        }
        b
    }

    #[test]
    fn decode_binary_numeric_exato() {
        // 1.0 → ndigits=1, weight=0, sign=0, dscale=1, digits=[1].
        assert_eq!(
            decode_numeric_binary(&numeric_bytes(1, 0, 0x0000, 1, &[1])).unwrap(),
            "1.0"
        );
        // 9.99 → ndigits=2, weight=0, dscale=2, digits=[9, 9900].
        assert_eq!(
            decode_numeric_binary(&numeric_bytes(2, 0, 0x0000, 2, &[9, 9900])).unwrap(),
            "9.99"
        );
        // 0 → ndigits=0, weight=0, dscale=0.
        assert_eq!(
            decode_numeric_binary(&numeric_bytes(0, 0, 0x0000, 0, &[])).unwrap(),
            "0"
        );
        // -123.45 → 123 = grupo[0123]; 45 → 4500 frac; weight=0, dscale=2, sign=neg.
        assert_eq!(
            decode_numeric_binary(&numeric_bytes(2, 0, 0x4000, 2, &[123, 4500])).unwrap(),
            "-123.45"
        );
        // Valor grande exato: 123456789012345678901234567890 (30 dígitos).
        // = grupos base-10000: 12 3456 7890 1234 5678 9012 3456 7890 (weight=7).
        let big = numeric_bytes(
            8,
            7,
            0x0000,
            0,
            &[12, 3456, 7890, 1234, 5678, 9012, 3456, 7890],
        );
        assert_eq!(
            decode_numeric_binary(&big).unwrap(),
            "123456789012345678901234567890"
        );
        // Fração pura 0.0001 → weight=-1, dscale=4, digits=[1].
        assert_eq!(
            decode_numeric_binary(&numeric_bytes(1, -1, 0x0000, 4, &[1])).unwrap(),
            "0.0001"
        );
        // NaN.
        assert_eq!(
            decode_numeric_binary(&numeric_bytes(0, 0, 0xC000, 0, &[])).unwrap(),
            "NaN"
        );
        // header curto → Err.
        assert!(decode_numeric_binary(&[0, 0, 0]).is_err());
    }

    #[test]
    fn decode_binary_date_e_timestamp() {
        // 0 dias desde 2000-01-01 → "2000-01-01".
        assert_eq!(decode_date_binary(0), "2000-01-01");
        // 1 dia → "2000-01-02".
        assert_eq!(decode_date_binary(1), "2000-01-02");
        // -1 dia (antes de 2000) → "1999-12-31".
        assert_eq!(decode_date_binary(-1), "1999-12-31");
        // 366 dias (2000 é bissexto) → "2001-01-01".
        assert_eq!(decode_date_binary(366), "2001-01-01");

        // timestamp: 0 micros → "2000-01-01 00:00:00".
        assert_eq!(decode_timestamp_binary(0), "2000-01-01 00:00:00");
        // 1 segundo = 1_000_000 micros.
        assert_eq!(decode_timestamp_binary(1_000_000), "2000-01-01 00:00:01");
        // com fração: 1.5 s.
        assert_eq!(decode_timestamp_binary(1_500_000), "2000-01-01 00:00:01.5");
        // 1h 2m 3s = 3723 s.
        assert_eq!(decode_timestamp_binary(3_723_000_000), "2000-01-01 01:02:03");
        // antes de 2000: -1 segundo → "1999-12-31 23:59:59".
        assert_eq!(decode_timestamp_binary(-1_000_000), "1999-12-31 23:59:59");
    }

    /// `encode_binary` é o inverso exato de `decode_binary` para todos os tipos
    /// escalares: codificar uma `Cell` e voltar a descodificá-la dá a mesma `Cell`.
    #[test]
    fn binary_encode_decode_round_trip_escalares() {
        let cases: &[(i32, Cell)] = &[
            (oid::BOOL, Cell::Bool(true)),
            (oid::BOOL, Cell::Bool(false)),
            (oid::INT2, Cell::Int(-12345)),
            (oid::INT2, Cell::Int(32767)),
            (oid::INT4, Cell::Int(305_419_896)),
            (oid::INT4, Cell::Int(-1)),
            (oid::INT8, Cell::Int(i64::MIN)),
            (oid::INT8, Cell::Int(9_876_543_210)),
            (oid::OID, Cell::Int(4_294_967_295)),
            (oid::FLOAT4, Cell::Float(-1.5)),
            (oid::FLOAT8, Cell::Float(2.25)),
            (oid::FLOAT8, Cell::Float(1234.56789012345)),
            (oid::BYTEA, Cell::Bytes(vec![0xde, 0xad, 0xbe, 0xef, 0x00])),
            (oid::INT4 + 999_999, Cell::Text("arbitrary text".into())), // OID texto qualquer
        ];
        for (o, cell) in cases {
            let raw = encode_binary(*o, cell).unwrap();
            // float4 perde precisão na ida-e-volta f64→f32→f64; comparamos via decode.
            let back = decode_binary(*o, &raw)
                .unwrap_or_else(|_| Cell::Text(String::from_utf8_lossy(&raw).into_owned()));
            assert_eq!(&back, cell, "binary round-trip differs for OID {o}");
        }
    }

    /// `encode_numeric_binary` ↔ `decode_numeric_binary` round-trip exato (sem perda),
    /// incluindo o caso pedido na validação (`9.99`), frações puras, grandes e sinais.
    #[test]
    fn binary_numeric_round_trip_exato() {
        for s in [
            "9.99",
            "0",
            "1.0",
            "-123.45",
            "0.0001",
            "1000000",
            "123456789012345678901234567890.123456789",
            "-0.5",
            "42",
            "100.00",
        ] {
            let raw = encode_numeric_binary(s).unwrap();
            let back = decode_numeric_binary(&raw).unwrap();
            assert_eq!(back, s, "numeric round-trip differs for `{s}`");
        }
        // NaN / Infinity.
        assert_eq!(decode_numeric_binary(&encode_numeric_binary("NaN").unwrap()).unwrap(), "NaN");
        assert_eq!(
            decode_numeric_binary(&encode_numeric_binary("Infinity").unwrap()).unwrap(),
            "Infinity"
        );
        assert_eq!(
            decode_numeric_binary(&encode_numeric_binary("-Infinity").unwrap()).unwrap(),
            "-Infinity"
        );
    }

    /// `encode_date_binary` ↔ `decode_date_binary` e timestamp round-trip exato, incluindo
    /// antes de 2000 (offsets negativos) e frações de microsegundo.
    #[test]
    fn binary_date_timestamp_round_trip() {
        for d in ["2000-01-01", "2021-03-14", "1999-12-31", "1970-01-01", "2024-02-29"] {
            let enc = encode_date_binary(d).unwrap();
            assert_eq!(decode_date_binary(enc), d, "date round-trip differs for `{d}`");
        }
        for ts in [
            "2000-01-01 00:00:00",
            "2021-03-14 15:09:26.535",
            "1999-12-31 23:59:59",
            "2000-01-01 01:02:03",
            "2024-02-29 12:30:00.000001",
        ] {
            let enc = encode_timestamp_binary(ts).unwrap();
            assert_eq!(decode_timestamp_binary(enc), ts, "timestamp round-trip differs for `{ts}`");
        }
    }

    /// Round-trip do **stream COPY binário** completo (assinatura + framing + trailer):
    /// codifica linhas com int/float/numeric/timestamp/NULL/bytea e volta a fazer o
    /// parsing — tem de devolver exatamente as mesmas células.
    #[test]
    fn binary_copy_stream_round_trip() {
        let oids = [oid::INT4, oid::FLOAT8, oid::NUMERIC, oid::TIMESTAMP, oid::BYTEA, oid::INT8];
        let rows: Vec<Vec<Cell>> = vec![
            vec![
                Cell::Int(1),
                Cell::Float(2.5),
                Cell::Text("9.99".into()),
                Cell::Text("2021-03-14 15:09:26.535".into()),
                Cell::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
                Cell::Int(100),
            ],
            // linha com NULLs.
            vec![Cell::Int(2), Cell::Null, Cell::Null, Cell::Null, Cell::Null, Cell::Int(-7)],
            vec![
                Cell::Int(3),
                Cell::Float(-0.0),
                Cell::Text("-123.45".into()),
                Cell::Text("1999-12-31 23:59:59".into()),
                Cell::Bytes(vec![]),
                Cell::Int(i64::MAX),
            ],
        ];

        // Constrói o stream tal como `copy_in_binary` (assinatura + flags + ext-len + linhas + trailer).
        let mut buf = Vec::new();
        buf.extend_from_slice(COPY_BINARY_SIGNATURE);
        buf.extend_from_slice(&0i32.to_be_bytes());
        buf.extend_from_slice(&0i32.to_be_bytes());
        for row in &rows {
            buf.extend_from_slice(&(row.len() as i16).to_be_bytes());
            for (cell, &o) in row.iter().zip(oids.iter()) {
                if matches!(cell, Cell::Null) {
                    buf.extend_from_slice(&(-1i32).to_be_bytes());
                } else {
                    let v = encode_binary(o, cell).unwrap();
                    buf.extend_from_slice(&(v.len() as i32).to_be_bytes());
                    buf.extend_from_slice(&v);
                }
            }
        }
        buf.extend_from_slice(&(-1i16).to_be_bytes());

        let parsed = parse_copy_binary_stream(&buf, &oids).unwrap();
        assert_eq!(parsed, rows, "binary COPY stream round-trip differs");
    }

    /// O parser do stream binário recusa entrada truncada/inválida (nunca pânico).
    #[test]
    fn binary_copy_stream_rejeita_invalido() {
        // assinatura errada.
        assert!(parse_copy_binary_stream(b"NOTPGCOPY..", &[oid::INT4]).is_err());
        // assinatura ok mas header truncado.
        let mut buf = Vec::new();
        buf.extend_from_slice(COPY_BINARY_SIGNATURE);
        assert!(parse_copy_binary_stream(&buf, &[oid::INT4]).is_err());
        // header ok mas linha truncada (field count diz 1, sem o campo).
        let mut buf = Vec::new();
        buf.extend_from_slice(COPY_BINARY_SIGNATURE);
        buf.extend_from_slice(&0i32.to_be_bytes());
        buf.extend_from_slice(&0i32.to_be_bytes());
        buf.extend_from_slice(&1i16.to_be_bytes()); // 1 campo
        assert!(parse_copy_binary_stream(&buf, &[oid::INT4]).is_err());
    }

    /// `encode_binary` recusa um valor incompatível com o OID (nunca falha em silêncio).
    #[test]
    fn binary_encode_recusa_tipo_incompativel() {
        assert!(encode_binary(oid::INT4, &Cell::Bytes(vec![1])).is_err());
        assert!(encode_binary(oid::FLOAT8, &Cell::Bool(true)).is_err());
        // int2 fora do alcance.
        assert!(encode_binary(oid::INT2, &Cell::Int(100_000)).is_err());
    }

    /// Verifica os bytes exatos da assinatura e do framing de uma linha binária mínima
    /// (defesa contra regressões no enquadramento on-wire).
    #[test]
    fn binary_copy_signature_e_framing_exatos() {
        assert_eq!(COPY_BINARY_SIGNATURE, b"PGCOPY\n\xff\r\n\0");
        // Uma linha com um único int4 = 1: field-count=1, len=4, valor=00000001.
        let v = encode_binary(oid::INT4, &Cell::Int(1)).unwrap();
        assert_eq!(v, vec![0, 0, 0, 1]);
    }

    /// Helpers para construir mensagens sintéticas do servidor (corpo da mensagem).
    fn msg_command_complete(tag: &str) -> (u8, Vec<u8>) {
        let mut b = tag.as_bytes().to_vec();
        b.push(0);
        (b'C', b)
    }
    fn msg_row_description(cols: &[(&str, i32)]) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        b.extend_from_slice(&(cols.len() as i16).to_be_bytes());
        for (name, oid) in cols {
            b.extend_from_slice(name.as_bytes());
            b.push(0);
            b.extend_from_slice(&0i32.to_be_bytes()); // table oid
            b.extend_from_slice(&0i16.to_be_bytes()); // col attr
            b.extend_from_slice(&oid.to_be_bytes()); // type oid
            b.extend_from_slice(&(-1i16).to_be_bytes()); // type size
            b.extend_from_slice(&(-1i32).to_be_bytes()); // type mod
            b.extend_from_slice(&0i16.to_be_bytes()); // format
        }
        (b'T', b)
    }
    fn msg_data_row(fields: &[Option<&str>]) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        b.extend_from_slice(&(fields.len() as i16).to_be_bytes());
        for f in fields {
            match f {
                None => b.extend_from_slice(&(-1i32).to_be_bytes()),
                Some(s) => {
                    b.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    b.extend_from_slice(s.as_bytes());
                }
            }
        }
        (b'D', b)
    }
    fn msg_error(code: &str, message: &str) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        b.push(b'S');
        b.extend_from_slice(b"ERROR\0");
        b.push(b'C');
        b.extend_from_slice(code.as_bytes());
        b.push(0);
        b.push(b'M');
        b.extend_from_slice(message.as_bytes());
        b.push(0);
        b.push(0); // terminador
        (b'E', b)
    }
    fn msg_ready() -> (u8, Vec<u8>) {
        (b'Z', vec![b'I'])
    }

    /// Agrupamento de um pipeline **bem-sucedido**: 3 statements (um SELECT com linhas,
    /// dois INSERT) → 3 resultados na ordem certa, com colunas/linhas/affected corretos.
    #[test]
    fn pipeline_group_sucesso() {
        let msgs = vec![
            // statement 0: SELECT 1 AS x, 2 AS y → 1 linha.
            (b'1', vec![]),
            (b'2', vec![]),
            msg_row_description(&[("x", oid::INT4), ("y", oid::INT4)]),
            msg_data_row(&[Some("1"), Some("2")]),
            msg_command_complete("SELECT 1"),
            // statement 1: INSERT (sem dados).
            (b'1', vec![]),
            (b'2', vec![]),
            (b'n', vec![]), // NoData
            msg_command_complete("INSERT 0 1"),
            // statement 2: INSERT.
            (b'1', vec![]),
            (b'2', vec![]),
            (b'n', vec![]),
            msg_command_complete("INSERT 0 5"),
            msg_ready(),
        ];
        let res = group_pipeline_results(&msgs, 3).unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].columns, vec!["x", "y"]);
        assert_eq!(res[0].rows.len(), 1);
        assert_eq!(res[0].rows[0], vec![Cell::Int(1), Cell::Int(2)]);
        assert_eq!(res[0].affected, 1);
        assert_eq!(res[1].command_tag, "INSERT 0 1");
        assert_eq!(res[1].affected, 1);
        assert_eq!(res[2].affected, 5);
    }

    /// Erro a meio do pipeline: o statement 1 falha; o statement 0 traz o seu resultado,
    /// o 1 traz o erro (affected=-1, tag começa por "ERROR"), e o 2 fica "SKIPPED" — o
    /// chamador recebe exatamente N=3 resultados (nunca falha em silêncio).
    #[test]
    fn pipeline_group_erro_a_meio() {
        let msgs = vec![
            // statement 0 ok.
            (b'1', vec![]),
            (b'2', vec![]),
            (b'n', vec![]),
            msg_command_complete("INSERT 0 1"),
            // statement 1 erro (o servidor salta o resto até ao Sync).
            msg_error("23505", "duplicate key value violates unique constraint"),
            msg_ready(),
        ];
        let res = group_pipeline_results(&msgs, 3).unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].command_tag, "INSERT 0 1");
        assert_eq!(res[1].affected, -1);
        assert!(res[1].command_tag.starts_with("ERROR"), "got: {}", res[1].command_tag);
        assert!(res[1].command_tag.contains("23505"));
        assert_eq!(res[2].affected, -1);
        assert!(res[2].command_tag.starts_with("SKIPPED"), "got: {}", res[2].command_tag);
    }

    /// Pipeline vazio → 0 resultados (caso degenerado, sem erro).
    #[test]
    fn pipeline_group_vazio() {
        let res = group_pipeline_results(&[msg_ready()], 0).unwrap();
        assert!(res.is_empty());
    }

    #[test]
    fn parse_affected_da_tag() {
        assert_eq!(parse_affected("INSERT 0 5"), 5);
        assert_eq!(parse_affected("UPDATE 3"), 3);
        assert_eq!(parse_affected("SELECT 4"), 4);
        assert_eq!(parse_affected("CREATE TABLE"), 0);
    }

    /// Round-trip do formato texto do COPY: codificar uma linha e voltar a descodificá-la
    /// tem de devolver exatamente as mesmas células — incluindo tab/newline/CR/backslash
    /// e NULL.
    #[test]
    fn copy_text_round_trip() {
        let rows: Vec<Vec<Option<String>>> = vec![
            vec![Some("hello".into()), Some("world".into()), None],
            // caracteres especiais que TÊM de ser escapados
            vec![
                Some("a\tb".into()),    // tab embutido
                Some("line1\nline2".into()), // newline embutido
                Some("c\rd".into()),    // CR embutido
            ],
            vec![
                Some("back\\slash".into()), // backslash literal
                Some("".into()),            // string vazia (≠ NULL)
                Some("\\N".into()),         // o texto literal "\N" (≠ NULL)
            ],
            // unicode + tudo junto
            vec![Some("café\t\n\r\\fim".into()), None, Some("ção".into())],
        ];

        for row in &rows {
            let mut buf = Vec::new();
            encode_copy_row(&mut buf, row);
            // a linha termina em '\n' (terminador do COPY); descodificamos sem ele.
            assert_eq!(buf.last(), Some(&b'\n'));
            let line = &buf[..buf.len() - 1];
            let decoded = decode_copy_row(line).unwrap();
            assert_eq!(&decoded, row, "round-trip differs for row {row:?}");
        }
    }

    #[test]
    fn copy_null_vs_empty_e_literal_backslash_n() {
        // `\N` codifica NULL; a string vazia codifica "" (campo vazio); o texto "\N"
        // tem de ser escapado para `\\N` e desescapar de volta para "\N" (não NULL).
        let mut buf = Vec::new();
        encode_copy_row(&mut buf, &[None, Some("".into()), Some("\\N".into())]);
        assert_eq!(&buf, b"\\N\t\t\\\\N\n");
        let decoded = decode_copy_row(&buf[..buf.len() - 1]).unwrap();
        assert_eq!(decoded, vec![None, Some("".into()), Some("\\N".into())]);
    }

    #[test]
    fn copy_unescape_octal_e_outros() {
        // Octal `\101` = 'A'. `\b`/`\f`/`\v` mapeiam para os bytes de controlo.
        assert_eq!(unescape_copy_field(b"\\101").unwrap(), Some("A".into()));
        assert_eq!(unescape_copy_field(b"\\010").unwrap(), Some("\u{08}".into()));
        // `\` seguido de byte desconhecido mantém o byte literal (como o Postgres).
        assert_eq!(unescape_copy_field(b"\\q").unwrap(), Some("q".into()));
        // `\N` sozinho = NULL.
        assert_eq!(unescape_copy_field(b"\\N").unwrap(), None);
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

        // vários statements com linhas: contam-se, mesmo quando um deles não traz nenhuma.
        for (sql, esperado) in [
            ("SELECT 1 AS a; SELECT 2 AS b", 2),
            ("SELECT 1 AS a WHERE false; SELECT 2 AS b", 2),
            ("SET search_path = public; SELECT 2 AS b", 1),
        ] {
            assert_eq!(conn.simple_query(sql).expect("multi").result_sets, esperado, "{sql}");
        }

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

    /// Teste de integração do COPY (FROM STDIN + TO STDOUT) contra um servidor real.
    /// Só corre se `AYIZE_PG_HOST` estiver definida. Carrega N linhas com `copy_in`,
    /// confirma a contagem por `SELECT count(*)`, e exporta-as por `copy_out` validando
    /// que o round-trip preserva os valores (incluindo NULL e caracteres especiais).
    #[test]
    fn integration_copy_real() {
        let Ok(host) = std::env::var("AYIZE_PG_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_PG_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
        let user = std::env::var("AYIZE_PG_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("AYIZE_PG_DB").unwrap_or_else(|_| user.clone());
        let pw = std::env::var("AYIZE_PG_PASSWORD").ok();

        let conn = Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::Prefer)
            .expect("connect failed");

        conn.simple_query("DROP TABLE IF EXISTS ayize_copy_test").expect("drop");
        conn.simple_query("CREATE TABLE ayize_copy_test (id int, name text)").expect("create");

        // copy_in com caracteres especiais e NULL.
        let rows: Vec<Vec<Option<String>>> = vec![
            vec![Some("1".into()), Some("hello".into())],
            vec![Some("2".into()), Some("a\tb\nc".into())],
            vec![Some("3".into()), None],
            vec![Some("4".into()), Some("back\\slash".into())],
        ];
        let n = conn
            .copy_in("COPY ayize_copy_test (id, name) FROM STDIN", &rows)
            .expect("copy_in failed");
        assert_eq!(n, 4);

        let cnt = conn.simple_query("SELECT count(*) FROM ayize_copy_test").expect("count");
        assert_eq!(cnt.rows[0][0], Cell::Int(4));

        // copy_out de volta — ordem por id para comparar.
        let out = conn
            .copy_out("COPY (SELECT id, name FROM ayize_copy_test ORDER BY id) TO STDOUT")
            .expect("copy_out failed");
        assert_eq!(out.len(), 4);
        assert_eq!(out[0], vec![Some("1".into()), Some("hello".into())]);
        assert_eq!(out[1], vec![Some("2".into()), Some("a\tb\nc".into())]);
        assert_eq!(out[2], vec![Some("3".into()), None]);
        assert_eq!(out[3], vec![Some("4".into()), Some("back\\slash".into())]);

        conn.simple_query("DROP TABLE ayize_copy_test").expect("drop");
        conn.close();
    }

    /// Teste de integração do **COPY binário** + comparação binário-vs-texto. Só corre
    /// se `AYIZE_PG_HOST` estiver definida. Carrega N linhas (int/float/numeric/timestamp/
    /// NULL/bytea) por `copy_in_binary`, valida a contagem, e faz `copy_out_binary` a
    /// confirmar o round-trip exato. Depois compara, para os mesmos dados, o COPY binário
    /// com o COPY texto → valores descodificados idênticos.
    #[test]
    fn integration_copy_binary_real() {
        let Ok(host) = std::env::var("AYIZE_PG_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_PG_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
        let user = std::env::var("AYIZE_PG_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("AYIZE_PG_DB").unwrap_or_else(|_| user.clone());
        let pw = std::env::var("AYIZE_PG_PASSWORD").ok();

        let conn = Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::Prefer)
            .expect("connect failed");
        conn.simple_query("SET TIME ZONE 'UTC'").expect("set tz");
        conn.simple_query("DROP TABLE IF EXISTS ayize_copybin_test").expect("drop");
        conn.simple_query(
            "CREATE TABLE ayize_copybin_test \
             (id int4, amount float8, price numeric, ts timestamp, blob bytea, big int8)",
        )
        .expect("create");

        let oids = [oid::INT4, oid::FLOAT8, oid::NUMERIC, oid::TIMESTAMP, oid::BYTEA, oid::INT8];
        let rows: Vec<Vec<Cell>> = vec![
            vec![
                Cell::Int(1),
                Cell::Float(2.5),
                Cell::Text("9.99".into()),
                Cell::Text("2021-03-14 15:09:26.535".into()),
                Cell::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
                Cell::Int(9_876_543_210),
            ],
            vec![Cell::Int(2), Cell::Null, Cell::Null, Cell::Null, Cell::Null, Cell::Int(-7)],
            vec![
                Cell::Int(3),
                Cell::Float(-0.25),
                Cell::Text("123456.789".into()),
                Cell::Text("1999-12-31 23:59:59".into()),
                Cell::Bytes(vec![]),
                Cell::Int(i64::MAX),
            ],
        ];

        let n = conn
            .copy_in_binary(
                "COPY ayize_copybin_test (id, amount, price, ts, blob, big) FROM STDIN WITH (FORMAT binary)",
                &rows,
                &oids,
            )
            .expect("copy_in_binary failed");
        assert_eq!(n, 3);

        let cnt = conn.simple_query("SELECT count(*) FROM ayize_copybin_test").expect("count");
        assert_eq!(cnt.rows[0][0], Cell::Int(3));

        // SELECT confirma valores exatos (numeric 9.99 e timestamp round-trip exato).
        let sel = conn
            .query_params(
                "SELECT price::text, ts::text FROM ayize_copybin_test WHERE id = $1",
                &[Some("1".into())],
            )
            .expect("select");
        assert_eq!(sel.rows[0][0], Cell::Text("9.99".into()));
        assert_eq!(sel.rows[0][1], Cell::Text("2021-03-14 15:09:26.535".into()));

        // copy_out_binary round-trips equal.
        let out = conn
            .copy_out_binary(
                "COPY (SELECT id, amount, price, ts, blob, big FROM ayize_copybin_test ORDER BY id) \
                 TO STDOUT WITH (FORMAT binary)",
                &oids,
            )
            .expect("copy_out_binary failed");
        assert_eq!(out.len(), 3);
        // Linha 1 exata.
        assert_eq!(out[0][0], Cell::Int(1));
        assert_eq!(out[0][2], Cell::Text("9.99".into()));
        assert_eq!(out[0][3], Cell::Text("2021-03-14 15:09:26.535".into()));
        assert_eq!(out[0][4], Cell::Bytes(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(out[0][5], Cell::Int(9_876_543_210));
        // Linha 2 com NULLs.
        assert_eq!(out[1][1], Cell::Null);
        assert_eq!(out[1][2], Cell::Null);

        // Binário == texto: o copy_out texto dos mesmos dados decodifica nos mesmos valores.
        let out_text = conn
            .copy_out(
                "COPY (SELECT id, amount, price, ts, blob, big FROM ayize_copybin_test ORDER BY id) \
                 TO STDOUT",
            )
            .expect("copy_out text failed");
        assert_eq!(out_text.len(), 3);
        // price (col 2) e ts (col 3) em texto têm de bater com a string do binário.
        assert_eq!(out_text[0][2].as_deref(), Some("9.99"));
        assert_eq!(out_text[0][3].as_deref(), Some("2021-03-14 15:09:26.535"));
        assert_eq!(out_text[1][2], None); // NULL

        conn.simple_query("DROP TABLE ayize_copybin_test").expect("drop");
        conn.close();
    }

    /// Teste de integração do **pipelining**. Só corre se `AYIZE_PG_HOST` estiver
    /// definida. Envia 100 INSERTs num único pipeline (um Sync), confirma a contagem, e
    /// depois prova o tratamento de erro a meio (statement duplicado → erro reportado, os
    /// seguintes "skipped"), recebendo sempre um resultado por statement.
    #[test]
    fn integration_pipeline_real() {
        let Ok(host) = std::env::var("AYIZE_PG_HOST") else {
            return;
        };
        let port: u16 =
            std::env::var("AYIZE_PG_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
        let user = std::env::var("AYIZE_PG_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("AYIZE_PG_DB").unwrap_or_else(|_| user.clone());
        let pw = std::env::var("AYIZE_PG_PASSWORD").ok();

        let conn = Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::Prefer)
            .expect("connect failed");
        conn.simple_query("DROP TABLE IF EXISTS ayize_pipeline_test").expect("drop");
        conn.simple_query("CREATE TABLE ayize_pipeline_test (id int primary key, v text)")
            .expect("create");

        // 100 INSERTs como um único pipeline (uma ida-e-volta).
        let stmts: Vec<(String, Vec<Option<String>>)> = (0..100)
            .map(|i| {
                (
                    "INSERT INTO ayize_pipeline_test (id, v) VALUES ($1, $2)".to_string(),
                    vec![Some(i.to_string()), Some(format!("row{i}"))],
                )
            })
            .collect();
        let res = conn.pipeline(&stmts).expect("pipeline failed");
        assert_eq!(res.len(), 100);
        assert!(res.iter().all(|r| r.affected == 1), "every insert affects 1 row");

        let cnt = conn.simple_query("SELECT count(*) FROM ayize_pipeline_test").expect("count");
        assert_eq!(cnt.rows[0][0], Cell::Int(100));

        // Erro a meio: 3 statements, o do meio viola a PK (id=0 já existe).
        let mixed: Vec<(String, Vec<Option<String>>)> = vec![
            (
                "INSERT INTO ayize_pipeline_test (id, v) VALUES ($1, $2)".to_string(),
                vec![Some("200".into()), Some("ok".into())],
            ),
            (
                "INSERT INTO ayize_pipeline_test (id, v) VALUES ($1, $2)".to_string(),
                vec![Some("0".into()), Some("dup".into())], // duplica a PK → erro
            ),
            (
                "INSERT INTO ayize_pipeline_test (id, v) VALUES ($1, $2)".to_string(),
                vec![Some("201".into()), Some("skipped".into())],
            ),
        ];
        let r2 = conn.pipeline(&mixed).expect("pipeline call itself must not error");
        assert_eq!(r2.len(), 3);
        assert!(r2[1].command_tag.starts_with("ERROR"), "stmt 1 must report error");
        assert!(r2[2].command_tag.starts_with("SKIPPED"), "stmt 2 must be skipped");
        // O erro aborta a transação implícita do pipeline → nem o id=200 nem o 201 ficam.
        let cnt2 = conn.simple_query("SELECT count(*) FROM ayize_pipeline_test").expect("count2");
        assert_eq!(cnt2.rows[0][0], Cell::Int(100));

        conn.simple_query("DROP TABLE ayize_pipeline_test").expect("drop");
        conn.close();
    }

    /// Teste de integração que compara, **para cada tipo**, o resultado em formato
    /// texto (`simple_query`) com o resultado em formato binário (`query_params`).
    /// Só corre se `AYIZE_PG_BIN_HOST` estiver definida (CI sem servidor ignora-o).
    /// O caminho binário escolhe binário só para OIDs decodificáveis e texto para os
    /// restantes (ex.: json) — logo os dois resultados têm de ser **iguais**.
    #[test]
    fn integration_texto_vs_binario() {
        let Ok(host) = std::env::var("AYIZE_PG_BIN_HOST") else {
            return; // sem servidor configurado → ignora
        };
        let port: u16 =
            std::env::var("AYIZE_PG_BIN_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
        let user = std::env::var("AYIZE_PG_BIN_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("AYIZE_PG_BIN_DB").unwrap_or_else(|_| user.clone());
        let pw = std::env::var("AYIZE_PG_BIN_PASSWORD").ok();

        let conn = Conn::connect(&host, port, &user, &db, pw.as_deref(), 5000, 5000, SslMode::Prefer)
            .expect("connect failed");

        // Query única com um leque de tipos: o caminho texto e o binário têm de coincidir.
        let sql = "SELECT \
            1::int2 AS a, 2::int4 AS b, 3::int8 AS c, \
            1.5::float4 AS d, 2.25::float8 AS e, true AS f, NULL::int AS g, \
            9.99::numeric AS h, \
            123456789012345678901234567890.123456789::numeric AS bignum, \
            '\\xdeadbeef'::bytea AS i, \
            '2021-03-14'::date AS j, \
            '2021-03-14 15:09:26.535'::timestamp AS k, \
            '2021-03-14 15:09:26.535+00'::timestamptz AS l, \
            '{\"x\":1}'::json AS m, 'hi'::text AS n, \
            0.1::float4 AS o, 123.45678::float4 AS p, 16777215::float4 AS q, \
            '3.4028235e38'::float4 AS r, '1e-45'::float4 AS s, '-Infinity'::float4 AS t";

        // Fixa o fuso a UTC para o output text do timestamptz ser determinístico.
        conn.simple_query("SET TIME ZONE 'UTC'").expect("set timezone failed");

        let text = conn.simple_query(sql).expect("simple query failed");
        let bin = conn.query_params(sql, &[]).expect("extended query failed");

        assert_eq!(text.columns, bin.columns, "column names differ");
        assert_eq!(text.rows.len(), 1);
        assert_eq!(bin.rows.len(), 1);
        for (idx, (t, b)) in text.rows[0].iter().zip(bin.rows[0].iter()).enumerate() {
            // O timestamptz em texto traz o sufixo de fuso (`+00`); o binário guarda o
            // instante UTC sem fuso. Em UTC representam o mesmo instante — comparamos
            // sem o sufixo. Para todos os outros tipos a igualdade é exata.
            if text.columns[idx] == "l" {
                if let (Cell::Text(t), Cell::Text(b)) = (t, b) {
                    assert_eq!(
                        t.trim_end_matches("+00"),
                        b.as_str(),
                        "timestamptz instant differs"
                    );
                    continue;
                }
            }
            assert_eq!(t, b, "text != binary at column {idx} ({})", text.columns[idx]);
        }

        assert_eq!(bin.rows[0][15], Cell::Float(0.1));

        // Sanidade extra: o numeric grande tem de manter todos os dígitos (sem perda).
        assert_eq!(
            bin.rows[0][8],
            Cell::Text("123456789012345678901234567890.123456789".into())
        );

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
