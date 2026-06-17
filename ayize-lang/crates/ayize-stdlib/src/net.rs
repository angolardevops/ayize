//! Rede: sockets TCP e UDP. A camada primitiva sob `http`/`serve`.
//!
//! Um `TcpStream` é `Read` + `Write`, por isso encaixa no **tronco componível**:
//! `io::copy(&mut conn_a, &mut conn_b)` faz proxy entre duas ligações sem código
//! específico. Assenta no `std::net` (correto e portável).

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};

// ── TCP ──────────────────────────────────────────────────────────────────

/// Liga-se a um endereço TCP (cliente). Ex.: `dial("127.0.0.1:8080")`.
pub fn dial(addr: &str) -> io::Result<TcpStream> {
    TcpStream::connect(addr)
}

/// Escuta ligações TCP num endereço (servidor). Use `addr:0` para porta efémera.
pub fn listen(addr: &str) -> io::Result<TcpListener> {
    TcpListener::bind(addr)
}

/// Envia TODOS os bytes (lida com escritas parciais).
pub fn send(s: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    s.write_all(data)
}

/// Lê até `max` bytes. Devolve o que chegou; um vetor vazio = ligação fechada.
pub fn recv(s: &mut TcpStream, max: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; max];
    let n = s.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

// ── UDP ──────────────────────────────────────────────────────────────────

/// Cria um socket UDP ligado a um endereço. Use `addr:0` para porta efémera.
pub fn udp_bind(addr: &str) -> io::Result<UdpSocket> {
    UdpSocket::bind(addr)
}

/// Envia um datagrama para `addr`. Devolve quantos bytes foram enviados.
pub fn udp_send_to(sock: &UdpSocket, data: &[u8], addr: &str) -> io::Result<usize> {
    sock.send_to(data, addr)
}

/// Recebe um datagrama (até `max` bytes). Devolve `(dados, endereço_de_origem)`.
pub fn udp_recv(sock: &UdpSocket, max: usize) -> io::Result<(Vec<u8>, String)> {
    let mut buf = vec![0u8; max];
    let (n, from) = sock.recv_from(&mut buf)?;
    buf.truncate(n);
    Ok((buf, from.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_echo_round_trip() {
        // servidor numa porta efémera; eco do que receber.
        let l = listen("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = l.accept().unwrap();
            let msg = recv(&mut conn, 64).unwrap();
            send(&mut conn, &msg).unwrap();
        });

        let mut c = dial(&addr).unwrap();
        send(&mut c, b"ping").unwrap();
        assert_eq!(recv(&mut c, 64).unwrap(), b"ping");
        server.join().unwrap();
    }

    #[test]
    fn tcp_compoe_com_io_copy() {
        // o servidor faz eco copiando a entrada para a saída com o tronco io::copy.
        let l = listen("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (conn, _) = l.accept().unwrap();
            // lê uma mensagem e devolve-a (read+write são do mesmo stream)
            let mut c = conn;
            let m = recv(&mut c, 64).unwrap();
            crate::io::copy(&mut &m[..], &mut c).unwrap(); // &[u8] (Read) -> TcpStream (Write)
        });
        let mut c = dial(&addr).unwrap();
        send(&mut c, b"trunk").unwrap();
        assert_eq!(recv(&mut c, 64).unwrap(), b"trunk");
        server.join().unwrap();
    }

    #[test]
    fn udp_round_trip() {
        let server = udp_bind("127.0.0.1:0").unwrap();
        let saddr = server.local_addr().unwrap().to_string();
        let client = udp_bind("127.0.0.1:0").unwrap();
        udp_send_to(&client, b"hello", &saddr).unwrap();
        let (data, _from) = udp_recv(&server, 64).unwrap();
        assert_eq!(data, b"hello");
    }

    #[test]
    fn dial_a_porta_fechada_e_erro() {
        // porta (quase de certeza) sem ninguém à escuta → Err, não panic.
        assert!(dial("127.0.0.1:1").is_err());
    }
}
