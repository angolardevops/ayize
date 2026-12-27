//! Rede: sockets TCP e UDP. A camada primitiva sob `http`/`serve`.
//!
//! Os sockets vivem num **registo global** e são manipulados por *handle* (um id), tal
//! como os canais/filas — por isso atravessam goroutines (`spawn`) e workers
//! `parallel.map` por valor, permitindo construir servidores (accept-loop + uma tarefa
//! por ligação) e sistemas de rede em Ayize. Assenta no `std::net` (correto e portável).

use crate::context::Context;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    io::Error::new(io::ErrorKind::NotFound, "invalid socket handle (closed?)")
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

// ── contexto (prazo e cancelamento) nas operações bloqueantes ────────────

/// O máximo que uma espera dura antes de voltar a olhar para o contexto: é o atraso máximo
/// com que um `cancel()` chega a uma leitura parada. As esperas são em fatias (e não um
/// `shutdown` do socket) porque assim o cancelamento funciona igual em TCP, UDP e TLS, e a
/// ligação continua utilizável depois — como um prazo no Go.
pub const CTX_SLICE: Duration = Duration::from_millis(50);

/// O erro de um contexto que terminou: `TimedOut` (prazo) ou `Interrupted` (cancelamento),
/// com a mensagem do próprio contexto.
pub fn ctx_error(ctx: &Context) -> io::Error {
    let why = ctx.err().unwrap_or("context done");
    let kind = if why.contains("deadline") { io::ErrorKind::TimedOut } else { io::ErrorKind::Interrupted };
    io::Error::new(kind, why)
}

/// `true` se `e` é o fim de uma fatia de espera (o timeout do socket), não um erro real.
fn is_wait_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Corre `op` (uma leitura bloqueante) a respeitar `ctx`: pára com [`ctx_error`] quando o
/// contexto termina, e mantém o timeout que o próprio socket já tinha (`base`, o de
/// `set_timeout`): esse continua a dar o erro de sempre. Repõe `base` no fim. Sem `ctx`, é
/// só `op()`.
pub fn with_ctx<T>(
    ctx: Option<&Context>,
    base: Option<Duration>,
    set_timeout: &dyn Fn(Option<Duration>) -> io::Result<()>,
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let Some(ctx) = ctx else { return op() };
    let base_end = base.map(|b| Instant::now() + b);
    let r = loop {
        if ctx.is_done() {
            break Err(ctx_error(ctx));
        }
        let now = Instant::now();
        let mut slice = CTX_SLICE;
        if let Some(d) = ctx.deadline() {
            slice = slice.min(d.saturating_duration_since(now));
        }
        if let Some(end) = base_end {
            let left = end.saturating_duration_since(now);
            if left.is_zero() {
                break Err(io::Error::new(io::ErrorKind::WouldBlock, "read timed out"));
            }
            slice = slice.min(left);
        }
        // Um timeout de zero no socket é "sem timeout": nunca menos de 1 ms.
        if let Err(e) = set_timeout(Some(slice.max(Duration::from_millis(1)))) {
            break Err(e);
        }
        match op() {
            Err(e) if is_wait_timeout(&e) => continue,
            other => break other,
        }
    };
    let _ = set_timeout(base);
    r
}

/// Liga-se a um endereço TCP (cliente) → handle do stream. Ex.: `dial("127.0.0.1:8080")`.
pub fn dial(addr: &str) -> io::Result<usize> {
    dial_ctx(addr, None)
}

/// Como [`dial`], com um contexto: não liga se já terminou, e o prazo dele limita a ligação.
pub fn dial_ctx(addr: &str, ctx: Option<&Context>) -> io::Result<usize> {
    use std::net::ToSocketAddrs;
    ayize_target::need(ayize_target::Feature::Network)?;
    if let Some(c) = ctx.filter(|c| c.is_done()) {
        return Err(ctx_error(c));
    }
    let mut timeout = Duration::from_millis(DIAL_TIMEOUT_MS);
    if let Some(d) = ctx.and_then(Context::deadline) {
        timeout = timeout.min(d.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("dial: `{addr}` resolved to no address"));
    for sa in addr.to_socket_addrs()? {
        if let Some(c) = ctx.filter(|c| c.is_done()) {
            return Err(ctx_error(c));
        }
        match TcpStream::connect_timeout(&sa, timeout) {
            Ok(s) => return Ok(put(streams(), Arc::new(s))),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Escuta ligações TCP num endereço (servidor) → handle do listener. `addr:0` = porta efémera.
pub fn listen(addr: &str) -> io::Result<usize> {
    ayize_target::need(ayize_target::Feature::Network)?;
    Ok(put(listeners(), Arc::new(TcpListener::bind(addr)?)))
}

/// O listener por trás de um handle — para quem serve um protocolo sobre ele (o `http.serve`
/// aceita um `TcpListener` do `net.listen`, por exemplo numa porta efémera).
pub fn listener(id: usize) -> io::Result<Arc<TcpListener>> {
    get_listener(id)
}

/// Aceita uma ligação → `(handle do novo stream, endereço do par)`. Bloqueante.
pub fn accept(listener_id: usize) -> io::Result<(usize, String)> {
    accept_handle_ctx(listener_id, None)
}

/// Como [`accept`], a respeitar um contexto.
pub fn accept_handle_ctx(listener_id: usize, ctx: Option<&Context>) -> io::Result<(usize, String)> {
    let (stream, peer) = accept_ctx(&*get_listener(listener_id)?, ctx)?;
    let id = put(streams(), Arc::new(stream));
    Ok((id, peer.to_string()))
}

/// Espera até `slice` que o listener tenha uma ligação pendente. `Ok(false)` = expirou.
#[cfg(unix)]
fn wait_acceptable(l: &TcpListener, slice: Duration) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    extern "C" {
        // `nfds_t` é `unsigned long` em Linux e `unsigned int` em macOS: com um só fd, passar
        // `usize` dá o mesmo valor nos dois ABIs de 64 bits (o registo leva o 1 inteiro).
        fn poll(fds: *mut PollFd, nfds: usize, timeout_ms: i32) -> i32;
    }
    const POLLIN: i16 = 0x1;
    let mut p = PollFd { fd: l.as_raw_fd(), events: POLLIN, revents: 0 };
    let ms = i32::try_from(slice.as_millis().max(1)).unwrap_or(i32::MAX);
    // SAFETY: `p` é um único `pollfd` válido durante a chamada; o fd é do listener vivo.
    let r = unsafe { poll(&mut p, 1, ms) };
    if r < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(e) };
    }
    Ok(r > 0)
}

#[cfg(not(unix))]
fn wait_acceptable(_l: &TcpListener, slice: Duration) -> io::Result<bool> {
    std::thread::sleep(slice.min(Duration::from_millis(5)));
    Ok(true)
}

/// `accept` a respeitar `ctx`: pára com [`ctx_error`] quando o contexto termina, olhando para
/// ele em fatias de [`CTX_SLICE`]. O `accept` em si corre em modo não-bloqueante (outro
/// `accept` no mesmo listener pode levar a ligação entre o `poll` e o `accept`), e o stream
/// aceite fica bloqueante como qualquer outro. Sem `ctx`, é o `accept` de sempre.
pub fn accept_ctx(l: &TcpListener, ctx: Option<&Context>) -> io::Result<(TcpStream, std::net::SocketAddr)> {
    let Some(ctx) = ctx else { return l.accept() };
    loop {
        if ctx.is_done() {
            return Err(ctx_error(ctx));
        }
        let mut slice = CTX_SLICE;
        if let Some(d) = ctx.deadline() {
            slice = slice.min(d.saturating_duration_since(Instant::now()));
        }
        if !wait_acceptable(l, slice)? {
            continue;
        }
        l.set_nonblocking(true)?;
        let r = l.accept();
        let _ = l.set_nonblocking(false);
        match r {
            Ok((s, peer)) => {
                // Em macOS/BSD o stream herda o O_NONBLOCK do listener: repor.
                s.set_nonblocking(false)?;
                return Ok((s, peer));
            }
            Err(e) if is_wait_timeout(&e) || e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Envia TODOS os bytes (lida com escritas parciais).
pub fn send(id: usize, data: &[u8]) -> io::Result<()> {
    send_ctx(id, data, None)
}

/// Como [`send`], a respeitar um contexto: um par que não lê (buffer cheio) não prende a
/// tarefa para além do contexto. Os bytes já escritos ficam escritos.
pub fn send_ctx(id: usize, data: &[u8], ctx: Option<&Context>) -> io::Result<()> {
    let s = get_stream(id)?;
    if ctx.is_none() {
        return (&*s).write_all(data);
    }
    let base = s.write_timeout()?;
    let mut off = 0;
    while off < data.len() {
        let n = with_ctx(ctx, base, &|t| s.set_write_timeout(t), || (&*s).write(&data[off..]))?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "send: the connection accepts no more bytes"));
        }
        off += n;
    }
    Ok(())
}

/// Lê até `max` bytes. Vetor vazio = ligação fechada.
pub fn recv(id: usize, max: usize) -> io::Result<Vec<u8>> {
    recv_ctx(id, max, None)
}

/// Como [`recv`], a respeitar um contexto (ver [`with_ctx`]).
pub fn recv_ctx(id: usize, max: usize, ctx: Option<&Context>) -> io::Result<Vec<u8>> {
    let s = get_stream(id)?;
    let mut buf = vec![0u8; max.min(MAX_RECV_BUF)];
    let base = s.read_timeout()?;
    let n = with_ctx(ctx, base, &|t| s.set_read_timeout(t), || (&*s).read(&mut buf))?;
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
    let to = if ms == 0 { None } else { Some(Duration::from_millis(ms)) };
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

// ── handles com dono (AEP-0032 F3) ─────────────────────────────────────────

/// A espécie de socket por trás de um [`Sock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SockKind {
    Stream,
    Listener,
    Udp,
}

impl SockKind {
    /// O nome do tipo `.az` (`TcpStream`, `TcpListener`, `UdpSocket`).
    pub fn type_name(self) -> &'static str {
        match self {
            SockKind::Stream => "TcpStream",
            SockKind::Listener => "TcpListener",
            SockKind::Udp => "UdpSocket",
        }
    }

    /// A espécie de um nome de tipo `.az`.
    pub fn from_type_name(t: &str) -> Option<SockKind> {
        match t {
            "TcpStream" => Some(SockKind::Stream),
            "TcpListener" => Some(SockKind::Listener),
            "UdpSocket" => Some(SockKind::Udp),
            _ => None,
        }
    }
}

/// O dono de um socket do registo. Os slots não são reutilizados (um `close()` explícito
/// esvazia o slot enquanto o `Sock` ainda existe; reutilizá-lo daria a um handle fechado um
/// socket novo de outra pessoa), por isso o registo cresce 8 bytes por socket alguma vez aberto.
/// PORQUÊ: o registo é global e indexado por id, por isso um
/// socket que o programa larga sem `close()` ficava aberto até ao fim do processo (B5 da
/// auditoria: 300 `net.listen` sem `close` esgotavam os descritores). O valor `.az` guarda um
/// `Arc<Sock>`; quando o último clone morre (em qualquer tarefa ou worker: o `Arc` atravessa
/// `spawn` e `parallel.*`), o `Drop` fecha o slot. Fechar duas vezes é inofensivo: o slot já
/// está vazio, e usar um handle fechado dá o erro de sempre ("handle inválido").
#[derive(Debug, PartialEq, Eq)]
pub struct Sock {
    kind: SockKind,
    id: usize,
}

impl Sock {
    /// Toma posse do socket `id` do registo de `kind`.
    pub fn own(kind: SockKind, id: usize) -> Arc<Sock> {
        Arc::new(Sock { kind, id })
    }
    pub fn id(&self) -> usize {
        self.id
    }
    pub fn kind(&self) -> SockKind {
        self.kind
    }
}

impl Drop for Sock {
    fn drop(&mut self) {
        match self.kind {
            SockKind::Stream => close_stream(self.id),
            SockKind::Listener => close_listener(self.id),
            SockKind::Udp => close_udp(self.id),
        }
    }
}

/// Quantos sockets estão abertos no registo agora (TCP, listeners, UDP). Para os testes de
/// fecho no `Drop` e para diagnóstico.
pub fn open_count() -> usize {
    fn open<T>(v: &[Option<T>]) -> usize {
        v.iter().filter(|o| o.is_some()).count()
    }
    open(&lock(streams())) + open(&lock(listeners())) + open(&lock(udps()))
}

// ── UDP ──────────────────────────────────────────────────────────────────

/// Cria um socket UDP → handle. `addr:0` = porta efémera.
pub fn udp_bind(addr: &str) -> io::Result<usize> {
    ayize_target::need(ayize_target::Feature::Network)?;
    Ok(put(udps(), Arc::new(UdpSocket::bind(addr)?)))
}

/// Envia um datagrama para `addr`. Devolve quantos bytes foram enviados.
pub fn udp_send_to(id: usize, data: &[u8], addr: &str) -> io::Result<usize> {
    get_udp(id)?.send_to(data, addr)
}

/// Recebe um datagrama (até `max` bytes) → `(dados, endereço de origem)`.
pub fn udp_recv(id: usize, max: usize) -> io::Result<(Vec<u8>, String)> {
    udp_recv_ctx(id, max, None)
}

/// Como [`udp_recv`], a respeitar um contexto (ver [`with_ctx`]).
pub fn udp_recv_ctx(id: usize, max: usize, ctx: Option<&Context>) -> io::Result<(Vec<u8>, String)> {
    let sock = get_udp(id)?;
    // um datagrama UDP tem no máximo 65 507 bytes de payload: nunca alocar mais do que isso.
    let mut buf = vec![0u8; max.min(65_536)];
    let base = sock.read_timeout()?;
    let (n, from) = with_ctx(ctx, base, &|t| sock.set_read_timeout(t), || sock.recv_from(&mut buf))?;
    buf.truncate(n);
    Ok((buf, from.to_string()))
}

/// Endereço local de um socket UDP.
pub fn udp_local_addr(id: usize) -> io::Result<String> {
    Ok(get_udp(id)?.local_addr()?.to_string())
}
/// Timeout de receção UDP em ms (0 = sem timeout).
pub fn udp_set_read_timeout(id: usize, ms: u64) -> io::Result<()> {
    let to = if ms == 0 { None } else { Some(Duration::from_millis(ms)) };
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

    /// Um par ligado no loopback: (cliente, servidor), por handles.
    fn par() -> (usize, usize) {
        let l = listen("127.0.0.1:0").unwrap();
        let addr = listener_local_addr(l).unwrap();
        let c = dial(&addr).unwrap();
        let (s, _) = accept(l).unwrap();
        (c, s)
    }

    #[test]
    fn recv_ctx_prazo_num_socket_calado() {
        let (c, _s) = par();
        let ctx = Context::with_timeout(crate::time::Duration::from_millis(120));
        let t0 = Instant::now();
        let e = recv_ctx(c, 16, Some(&ctx)).unwrap_err();
        let dt = t0.elapsed();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert_eq!(e.to_string(), "context deadline exceeded");
        assert!(dt >= Duration::from_millis(100) && dt < Duration::from_secs(2), "{dt:?}");
        // o timeout do socket volta a ser o de antes (nenhum)
        assert_eq!(get_stream(c).unwrap().read_timeout().unwrap(), None);
    }

    #[test]
    fn recv_ctx_cancelado_de_outra_thread() {
        let (c, _s) = par();
        let ctx = Context::background();
        let outro = ctx.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            outro.cancel();
        });
        let t0 = Instant::now();
        let e = recv_ctx(c, 16, Some(&ctx)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        assert!(t0.elapsed() < Duration::from_millis(80) + CTX_SLICE * 4, "{:?}", t0.elapsed());
        t.join().unwrap();
    }

    #[test]
    fn recv_ctx_mantem_o_timeout_do_socket() {
        let (c, _s) = par();
        set_read_timeout(c, 60).unwrap();
        let ctx = Context::with_timeout(crate::time::Duration::from_secs(30));
        let t0 = Instant::now();
        let e = recv_ctx(c, 16, Some(&ctx)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock, "é o timeout do socket, não o do contexto: {e}");
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(get_stream(c).unwrap().read_timeout().unwrap(), Some(Duration::from_millis(60)));
    }

    #[test]
    fn recv_ctx_dados_antes_do_prazo_passam() {
        let (c, s) = par();
        send(s, b"ola").unwrap();
        let ctx = Context::with_timeout(crate::time::Duration::from_secs(5));
        assert_eq!(recv_ctx(c, 16, Some(&ctx)).unwrap(), b"ola");
    }

    #[test]
    fn udp_e_dial_com_contexto() {
        let u = udp_bind("127.0.0.1:0").unwrap();
        let ctx = Context::with_timeout(crate::time::Duration::from_millis(60));
        assert_eq!(udp_recv_ctx(u, 64, Some(&ctx)).unwrap_err().kind(), io::ErrorKind::TimedOut);
        let morto = Context::background();
        morto.cancel();
        let e = dial_ctx("127.0.0.1:9", Some(&morto)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn accept_ctx_prazo_e_ligacao_real() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let ctx = Context::with_timeout(crate::time::Duration::from_millis(80));
        let t0 = Instant::now();
        assert_eq!(accept_ctx(&l, Some(&ctx)).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(t0.elapsed() < Duration::from_secs(2));
        // com uma ligação pendente, aceita — e o stream aceite é bloqueante (macOS herda o
        // O_NONBLOCK do listener: um recv a seguir não pode dar WouldBlock).
        let addr = l.local_addr().unwrap();
        let c = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            s.write_all(b"oi").unwrap();
        });
        let ctx = Context::with_timeout(crate::time::Duration::from_secs(5));
        let (mut s, _) = accept_ctx(&l, Some(&ctx)).unwrap();
        let mut b = [0u8; 2];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"oi");
        c.join().unwrap();
    }

    #[test]
    fn accept_ctx_cancelado_de_outra_thread() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let ctx = Context::background();
        let outro = ctx.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            outro.cancel();
        });
        assert_eq!(accept_ctx(&l, Some(&ctx)).unwrap_err().kind(), io::ErrorKind::Interrupted);
        t.join().unwrap();
    }

    /// Um par que não lê enche o buffer do socket: sem contexto o `send` ficava preso para
    /// sempre; com ele, pára no prazo e repõe o timeout de escrita.
    #[test]
    fn send_ctx_para_um_par_que_nao_le() {
        let (c, _s) = par();
        let muito = vec![0u8; 64 * 1024 * 1024];
        let ctx = Context::with_timeout(crate::time::Duration::from_millis(150));
        let t0 = Instant::now();
        let e = send_ctx(c, &muito, Some(&ctx)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
        assert_eq!(get_stream(c).unwrap().write_timeout().unwrap(), None);
    }
}
