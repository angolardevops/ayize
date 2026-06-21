//! Primitivas partilhadas pelos clientes de base de dados (`postgres`, `mysql`).
//!
//! Aqui vive só o que é **idêntico** entre os clientes — o tipo de valor (`Cell`), o
//! construtor de erro (`proto`) e a resolução de endereço (`FirstAddr`). O *framing* e
//! a leitura/escrita de inteiros ficam em cada cliente porque a ordem de bytes difere
//! (PostgreSQL é *big-endian*; MySQL é *little-endian* + *length-encoded*).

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
