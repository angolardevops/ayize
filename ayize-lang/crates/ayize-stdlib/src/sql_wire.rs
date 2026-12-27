//! Primitivas partilhadas pelos clientes de base de dados (`postgres`, `mysql`).
//!
//! Aqui vive só o que é **idêntico** entre os clientes — o tipo de valor (`Cell`), o
//! construtor de erro (`proto`), a leitura de um `f32` (`f32_decimal`) e a resolução de
//! endereço (`FirstAddr`). O *framing* e a leitura/escrita de inteiros ficam em
//! cada cliente porque a ordem de bytes difere (PostgreSQL é *big-endian*; MySQL é
//! *little-endian* + *length-encoded*).

use std::io;

/// O valor de uma coluna numa linha de resultado. Partilhado por todos os clientes SQL
/// (o MySQL nunca produz `Bool` — não tem tipo booleano nativo — mas o tipo é comum).
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
}

/// Constrói um `io::Error` de protocolo (dados de rede inválidos/truncados).
pub fn proto(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Um `f32` → o `f64` com os mesmos dígitos decimais: 0.1 dá 0.1, como no protocolo de texto.
/// `as f64` dava 0.10000000149011612, dígitos que a coluna não tem. Usa a escrita decimal mais
/// curta que volta ao mesmo `f32`, por isso nada se perde: `f64 as f32` devolve o original.
pub fn f32_decimal(x: f32) -> f64 {
    x.to_string().parse().unwrap_or(x as f64)
}

/// Resolve `(host, port)` ao primeiro `SocketAddr` (para `TcpStream::connect_timeout`).
pub trait FirstAddr {
    fn to_socket_addrs_first(&self) -> Option<std::net::SocketAddr>;
}
impl FirstAddr for (&str, u16) {
    fn to_socket_addrs_first(&self) -> Option<std::net::SocketAddr> {
        use std::net::ToSocketAddrs;
        self.to_socket_addrs().ok().and_then(|mut it| it.next())
    }
}
