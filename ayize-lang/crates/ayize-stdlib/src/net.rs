//! Rede: sockets TCP e UDP. A camada primitiva sob `http`/`serve`.
//!
//! Os sockets vivem num **registo global** e são manipulados por *handle* (um id), tal
//! como os canais/filas — por isso atravessam goroutines (`spawn`) e workers
//! `parallel.map` por valor, permitindo construir servidores (accept-loop + uma tarefa
//! por ligação) e sistemas de rede em Ayize. Assenta no `std::net` (correto e portável).

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, OnceLock};

// Sem `Mutex` por stream: `&TcpStream` implementa `Read`/`Write`, e o SO trata um socket
// full-duplex. Antes, um `recv` bloqueado segurava o mutex e um `send` noutra tarefa para o
// MESMO socket ficava preso atrás dele (deadlock num protocolo pedido/resposta concorrente).
type Streams = Mutex<Vec<Option<Arc<TcpStream>>>>;
type Listeners = Mutex<Vec<Option<Arc<TcpListener>>>>;
type Udps = Mutex<Vec<Option<Arc<UdpSocket>>>>;

fn streams() -> &'static Streams {
    static S: OnceLock<Streams> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}
fn listeners() -> &'static Listeners {
    static S: OnceLock<Listeners> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}
fn udps() -> &'static Udps {
    static S: OnceLock<Udps> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
fn nf() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "socket handle inválido (fechado?)")
}

fn put<T>(reg: &Mutex<Vec<Option<T>>>, v: T) -> usize {
    let mut g = lock(reg);
    g.push(Some(v));
    g.len() - 1
}
fn get_stream(id: usize) -> io::Result<Arc<TcpStream>> {
    lock(streams()).get(id).and_then(|o| o.clone()).ok_or_else(nf)
}
fn get_listener(id: usize) -> io::Result<Arc<TcpListener>> {
    lock(listeners()).get(id).and_then(|o| o.clone()).ok_or_else(nf)
}
fn get_udp(id: usize) -> io::Result<Arc<UdpSocket>> {
    lock(udps()).get(id).and_then(|o| o.clone()).ok_or_else(nf)
}

// ── TCP ──────────────────────────────────────────────────────────────────

/// Tempo máximo para estabelecer uma ligação TCP (por endereço resolvido). Sem isto, um
/// `dial` a um host que descarta pacotes bloqueava durante o timeout do SO (minutos).
pub const DIAL_TIMEOUT_MS: u64 = 10_000;

/// Teto do buffer de um `recv` (TCP): `recv(id, max)` lê ATÉ `max` bytes, por isso ler menos
/// é sempre correcto — mas `max` vinha do programa e era alocado inteiro (`recv(s, 2^40)` →
/// OOM antes de ler um byte).
pub const MAX_RECV_BUF: usize = 1024 * 1024;

/// Liga-se a um endereço TCP (cliente) → handle do stream. Ex.: `dial("127.0.0.1:8080")`.
pub fn dial(addr: &str) -> io::Result<usize> {
    use std::net::ToSocketAddrs;
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("dial: `{addr}` resolved to no address"));
    for sa in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&sa, std::time::Duration::from_millis(DIAL_TIMEOUT_MS)) {
            Ok(s) => return Ok(put(streams(), Arc::new(s))),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Escuta ligações TCP num endereço (servidor) → handle do listener. `addr:0` = porta efémera.
pub fn listen(addr: &str) -> io::Result<usize> {
    Ok(put(listeners(), Arc::new(TcpListener::bind(addr)?)))
}

/// O listener por trás de um handle — para quem serve um protocolo sobre ele (o `http.serve`
/// aceita um `TcpListener` do `net.listen`, por exemplo numa porta efémera).
pub fn listener(id: usize) -> io::Result<Arc<TcpListener>> {
    get_listener(id)
}

/// Aceita uma ligação → `(handle do novo stream, endereço do par)`. Bloqueante.
pub fn accept(listener_id: usize) -> io::Result<(usize, String)> {
    let (stream, peer) = get_listener(listener_id)?.accept()?;
    let id = put(streams(), Arc::new(stream));
    Ok((id, peer.to_string()))
}

/// Envia TODOS os bytes (lida com escritas parciais).
pub fn send(id: usize, data: &[u8]) -> io::Result<()> {
    let s = get_stream(id)?;
    (&*s).write_all(data)
}

/// Lê até `max` bytes. Vetor vazio = ligação fechada.
pub fn recv(id: usize, max: usize) -> io::Result<Vec<u8>> {
    let s = get_stream(id)?;
    let mut buf = vec![0u8; max.min(MAX_RECV_BUF)];
    let n = (&*s).read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// Endereço local de um stream (ex.: para saber a porta efémera atribuída).
pub fn stream_local_addr(id: usize) -> io::Result<String> {
    Ok(get_stream(id)?.local_addr()?.to_string())
}
/// Endereço do par (o outro lado da ligação).
pub fn peer_addr(id: usize) -> io::Result<String> {
    Ok(get_stream(id)?.peer_addr()?.to_string())
}
/// Endereço onde o listener está à escuta (resolve a porta efémera de `:0`).
pub fn listener_local_addr(id: usize) -> io::Result<String> {
    Ok(get_listener(id)?.local_addr()?.to_string())
}

/// `TCP_NODELAY` (desliga o algoritmo de Nagle) — latência menor para mensagens pequenas.
pub fn set_nodelay(id: usize, on: bool) -> io::Result<()> {
    get_stream(id)?.set_nodelay(on)
}
/// Timeout de leitura em ms (0 = sem timeout). Evita bloquear para sempre.
pub fn set_read_timeout(id: usize, ms: u64) -> io::Result<()> {
    let to = if ms == 0 { None } else { Some(std::time::Duration::from_millis(ms)) };
    get_stream(id)?.set_read_timeout(to)
}

/// Fecha e remove um stream do registo.
pub fn close_stream(id: usize) {
    if let Some(slot) = lock(streams()).get_mut(id) {
        *slot = None;
    }
}
/// Fecha um listener.
pub fn close_listener(id: usize) {
    if let Some(slot) = lock(listeners()).get_mut(id) {
        *slot = None;
    }
}

// ── UDP ──────────────────────────────────────────────────────────────────

/// Cria um socket UDP → handle. `addr:0` = porta efémera.
pub fn udp_bind(addr: &str) -> io::Result<usize> {
    Ok(put(udps(), Arc::new(UdpSocket::bind(addr)?)))
}

/// Envia um datagrama para `addr`. Devolve quantos bytes foram enviados.
pub fn udp_send_to(id: usize, data: &[u8], addr: &str) -> io::Result<usize> {
    get_udp(id)?.send_to(data, addr)
}

/// Recebe um datagrama (até `max` bytes) → `(dados, endereço de origem)`.
pub fn udp_recv(id: usize, max: usize) -> io::Result<(Vec<u8>, String)> {
    let sock = get_udp(id)?;
    // um datagrama UDP tem no máximo 65 507 bytes de payload: nunca alocar mais do que isso.
    let mut buf = vec![0u8; max.min(65_536)];
    let (n, from) = sock.recv_from(&mut buf)?;
    buf.truncate(n);
    Ok((buf, from.to_string()))
}

/// Endereço local de um socket UDP.
pub fn udp_local_addr(id: usize) -> io::Result<String> {
    Ok(get_udp(id)?.local_addr()?.to_string())
}
/// Timeout de receção UDP em ms (0 = sem timeout).
pub fn udp_set_read_timeout(id: usize, ms: u64) -> io::Result<()> {
    let to = if ms == 0 { None } else { Some(std::time::Duration::from_millis(ms)) };
    get_udp(id)?.set_read_timeout(to)
}
/// Fecha um socket UDP.
pub fn close_udp(id: usize) {
    if let Some(slot) = lock(udps()).get_mut(id) {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_echo_round_trip_por_handle_e_local_addr() {
        // servidor numa porta efémera; local_addr revela a porta atribuída.
        let l = listen("127.0.0.1:0").unwrap();
        let addr = listener_local_addr(l).unwrap();
        let server = std::thread::spawn(move || {
            let (conn, peer) = accept(l).unwrap();
            assert!(peer.starts_with("127.0.0.1:")); // accept devolve o par
            let msg = recv(conn, 64).unwrap();
            send(conn, &msg).unwrap();
        });
        let c = dial(&addr).unwrap();
        set_nodelay(c, true).unwrap();
        assert!(peer_addr(c).unwrap().contains(':'));
        send(c, b"ping").unwrap();
        assert_eq!(recv(c, 64).unwrap(), b"ping");
        server.join().unwrap();
        let _ = stream_local_addr(c);
    }

    #[test]
    fn handle_fechado_e_invalido_dao_erro() {
        assert!(dial("127.0.0.1:1").is_err()); // porta fechada → Err, não panic
        assert!(recv(999_999, 16).is_err()); // handle inexistente → Err
        let l = listen("127.0.0.1:0").unwrap();
        close_listener(l);
        assert!(accept(l).is_err()); // listener fechado → Err
    }

    #[test]
    fn recv_enorme_nao_aloca_o_pedido() {
        // regressão (auditoria 2026-12): `recv(id, 2^40)` alocava 1 TiB antes de ler.
        let l = listen("127.0.0.1:0").unwrap();
        let addr = listener_local_addr(l).unwrap();
        let server = std::thread::spawn(move || {
            let (conn, _) = accept(l).unwrap();
            send(conn, b"oi").unwrap();
        });
        let c = dial(&addr).unwrap();
        assert_eq!(recv(c, 1 << 40).unwrap(), b"oi");
        server.join().unwrap();
    }

    #[test]
    fn send_nao_espera_por_um_recv_bloqueado_no_mesmo_socket() {
        // regressão: o `recv` segurava o mutex do stream; um `send` concorrente ficava preso.
        let l = listen("127.0.0.1:0").unwrap();
        let addr = listener_local_addr(l).unwrap();
        let server = std::thread::spawn(move || {
            let (conn, _) = accept(l).unwrap();
            let got = recv(conn, 16).unwrap(); // só responde depois de receber
            send(conn, &got).unwrap();
        });
        let c = dial(&addr).unwrap();
        set_read_timeout(c, 3000).unwrap();
        let reader = std::thread::spawn(move || recv(c, 16));
        std::thread::sleep(std::time::Duration::from_millis(100)); // o recv já está bloqueado
        let t0 = std::time::Instant::now();
        send(c, b"ping").unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_millis(500), "send ficou preso atrás do recv");
        assert_eq!(reader.join().unwrap().unwrap(), b"ping");
        server.join().unwrap();
    }

    #[test]
    fn udp_round_trip_com_timeout() {
        let server = udp_bind("127.0.0.1:0").unwrap();
        let saddr = udp_local_addr(server).unwrap();
        let client = udp_bind("127.0.0.1:0").unwrap();
        udp_set_read_timeout(server, 2000).unwrap();
        udp_send_to(client, b"hello", &saddr).unwrap();
        let (data, from) = udp_recv(server, 64).unwrap();
        assert_eq!(data, b"hello");
        assert!(from.starts_with("127.0.0.1:"));
    }

    #[test]
    fn read_timeout_dispara_em_vez_de_bloquear() {
        // ligação sem dados + timeout curto → recv devolve Err, não bloqueia para sempre.
        let l = listen("127.0.0.1:0").unwrap();
        let addr = listener_local_addr(l).unwrap();
        let server = std::thread::spawn(move || {
            let (_conn, _) = accept(l).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200)); // não envia nada
        });
        let c = dial(&addr).unwrap();
        set_read_timeout(c, 50).unwrap();
        assert!(recv(c, 16).is_err(), "recv devia expirar");
        server.join().unwrap();
    }
}
