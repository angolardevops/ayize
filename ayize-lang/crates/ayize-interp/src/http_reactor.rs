//! O reactor do `http.serve` (LE-019, opção C; AEP-0040): as ligações são máquinas de estado
//! em Rust sobre um event loop por worker (`mio`: kqueue no macOS, epoll no Linux), e o handler
//! `.az` corre por pedido num interpretador ISOLADO por worker.
//!
//! PORQUÊ: no modo por omissão, cada ligação é uma tarefa do escalonador, e cada pedido larga e
//! retoma o token global para ler. Retomá-lo obriga o kernel a acordar uma thread, e só uma tarefa
//! corre `.az` de cada vez em todo o processo: o débito fica preso a um núcleo e à latência de
//! acordar threads (medido: `AYIZE_BENCHMARK_RESULTS.md` §8.2). Aqui a I/O nunca espera dentro do
//! interpretador, e N workers correm handlers em paralelo, cada um no seu núcleo.
//!
//! O preço, dito na doc e no AEP-0040: um handler isolado não vê o escalonador. Canais e
//! `spawn` dão E0570 dentro dele, e o estado global é POR WORKER. O estado partilhado passa por
//! uma `queue` ou pela stdlib. Com `workers: 1` há um só interpretador e a ordem dos pedidos é a
//! de chegada.
//!
//! Desenho:
//! - O `accept` corre na thread da tarefa que chamou `http.serve` (fora do token), e entrega
//!   cada ligação a um worker, em rotação, por um canal + `mio::Waker`. Não há `SO_REUSEPORT`:
//!   no macOS não reparte as ligações entre sockets.
//! - Cada ligação tem o [`RequestParser`] incremental, um buffer de saída e os prazos. Lê até
//!   `WouldBlock`, responde a todos os pedidos completos, escreve até `WouldBlock`, e só pede
//!   `WRITABLE` ao `mio` quando sobra saída.
//! - Contra abuso, os limites do modo por omissão: `max_conns` (503), inactividade, prazo de
//!   pedido (anti slow-loris), tamanho do corpo, 1000 pedidos por ligação, e um tecto de saída
//!   pendente por ligação (um cliente que manda pedidos em pipelining sem ler as respostas deixa
//!   de ser lido).

use crate::conc;
use crate::http_serve::{self as hsv, MAX_REQUESTS_PER_CONN};
use crate::sched::OwnedValue;
use crate::value::Value;
use ayize_parser::ast::Program;
use ayize_stdlib::http_server::{self as hs, RequestParser, ServerLimits};
use mio::net::TcpStream;
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Configuração do reactor (já validada pelo `http.serve`).
pub(crate) struct Config {
    pub workers: usize,
    pub max_conns: usize,
    /// Inactividade máxima: entre pedidos fecha em silêncio; a meio de um pedido é `408`.
    pub idle: Duration,
    /// Prazo para escrever uma resposta pendente (um cliente que não lê é fechado).
    pub write_deadline: Duration,
    /// Saída pendente a partir da qual uma ligação deixa de ser lida até escoar.
    pub out_high_water: usize,
    pub limits: ServerLimits,
    /// `opts.raw`: o corpo do pedido vem em `req["raw"]`, do tipo `bytes`.
    pub raw: bool,
    /// `opts.args`: copiados para cada chamada do handler (sem canais).
    pub extra: Vec<OwnedValue>,
}

const WAKER: Token = Token(usize::MAX);
/// De quanto em quanto tempo cada worker verifica os prazos das suas ligações.
const SWEEP: Duration = Duration::from_millis(100);
/// O [`Config::out_high_water`] por omissão.
pub(crate) const OUT_HIGH_WATER: usize = 1 << 20;
const READ_CHUNK: usize = 16 * 1024;

/// Uma ligação entregue pelo `accept` a um worker.
type Incoming = (std::net::TcpStream, SocketAddr);

struct WorkerHandle {
    tx: Sender<Incoming>,
    waker: Arc<Waker>,
}

/// Arranca os workers e corre o `accept`. Só volta com erro (um worker que não arranca, ou
/// todos os workers mortos); de resto serve para sempre, como o `http.serve` por omissão.
pub(crate) fn run(
    listener: &TcpListener,
    handler: &str,
    cfg: Config,
    program: Arc<Program>,
    base: Option<PathBuf>,
) -> Result<(), String> {
    // Os workers alocam em paralelo: contador de memória por thread (ver `mem`).
    crate::mem::going_parallel();
    let cfg = Arc::new(cfg);
    let active = Arc::new(AtomicUsize::new(0));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let mut workers = Vec::with_capacity(cfg.workers);
    for i in 0..cfg.workers {
        let poll = Poll::new().map_err(|e| format!("cannot create the event loop: {e}"))?;
        let waker = Arc::new(
            Waker::new(poll.registry(), WAKER)
                .map_err(|e| format!("cannot create the event loop: {e}"))?,
        );
        let (tx, rx) = mpsc::channel::<Incoming>();
        let w = Worker {
            poll,
            rx,
            handler: handler.to_string(),
            cfg: cfg.clone(),
            program: program.clone(),
            base: base.clone(),
            active: active.clone(),
        };
        let ready = ready_tx.clone();
        std::thread::Builder::new()
            .name(format!("ayize-http-{i}"))
            .stack_size(crate::eval::EVAL_STACK)
            .spawn(move || w.run(ready))
            .map_err(|e| format!("cannot start worker {i}: {e}"))?;
        workers.push(WorkerHandle { tx, waker });
    }
    drop(ready_tx);
    for _ in 0..cfg.workers {
        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(stop_all(workers, e)),
            Err(_) => return Err(stop_all(workers, "a worker stopped while starting".into())),
        }
    }
    accept_loop(listener, &workers, &cfg, &active)
}

/// Fecha os canais dos workers (que saem quando não têm ligações) e devolve a causa.
fn stop_all(workers: Vec<WorkerHandle>, why: String) -> String {
    for w in workers {
        let waker = w.waker.clone();
        drop(w.tx);
        let _ = waker.wake();
    }
    why
}

fn accept_loop(
    listener: &TcpListener,
    workers: &[WorkerHandle],
    cfg: &Config,
    active: &AtomicUsize,
) -> Result<(), String> {
    let mut next = 0usize;
    let mut alive = vec![true; workers.len()];
    loop {
        let (s, addr) = match listener.accept() {
            Ok(x) => x,
            // EMFILE, ECONNABORTED…: transitórios; não derrubam o servidor.
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if active.load(Ordering::Acquire) >= cfg.max_conns {
            hsv::busy(s, "too many connections");
            continue;
        }
        active.fetch_add(1, Ordering::AcqRel);
        let mut item = Some((s, addr));
        for _ in 0..workers.len() {
            let i = next % workers.len();
            next = next.wrapping_add(1);
            if !alive[i] {
                continue;
            }
            let Some(it) = item.take() else { break };
            match workers[i].tx.send(it) {
                Ok(()) => {
                    let _ = workers[i].waker.wake();
                    break;
                }
                Err(mpsc::SendError(back)) => {
                    alive[i] = false;
                    item = Some(back);
                }
            }
        }
        if item.is_some() {
            return Err("every worker stopped".into());
        }
    }
}

struct Worker {
    poll: Poll,
    rx: Receiver<Incoming>,
    handler: String,
    cfg: Arc<Config>,
    program: Arc<Program>,
    base: Option<PathBuf>,
    active: Arc<AtomicUsize>,
}

struct Conn {
    sock: TcpStream,
    peer: String,
    parser: RequestParser,
    out: Vec<u8>,
    out_pos: usize,
    /// Último byte lido ou escrito.
    last_io: Instant,
    served: usize,
    /// Fecha quando a saída pendente acabar de ser escrita.
    close_after_flush: bool,
    /// Parou de ler por causa da saída pendente: há bytes por ler (o `mio` é edge-triggered e
    /// não volta a avisar).
    read_pending: bool,
    /// O cliente fechou o seu lado.
    eof: bool,
    writable: bool,
}

impl Conn {
    fn pending_out(&self) -> usize {
        self.out.len() - self.out_pos
    }
}

/// O que fazer a uma ligação depois de a tratar.
#[derive(PartialEq)]
enum Fate {
    Keep,
    Close,
}

impl Worker {
    fn run(mut self, ready: Sender<Result<(), String>>) {
        let env = match conc::isolated_env(&self.program, self.base.as_deref()) {
            Ok(e) => e,
            Err(e) => {
                let _ = ready.send(Err(format!("a worker could not load the program: {e}")));
                return;
            }
        };
        let Some(handler) = crate::lookup(&env, &self.handler) else {
            let _ = ready.send(Err(format!(
                "handler `{}` not found in the worker",
                self.handler
            )));
            return;
        };
        let _ = ready.send(Ok(()));
        drop(ready);
        self.event_loop(&handler);
        drop(handler);
        conc::teardown_isolated(&env, &self.program);
    }

    fn event_loop(&mut self, handler: &Value) {
        let mut conns: HashMap<usize, Conn> = HashMap::new();
        let mut next_id = 0usize;
        let mut events = Events::with_capacity(1024);
        let mut last_sweep = Instant::now();
        let mut accepting = true;
        loop {
            if !accepting && conns.is_empty() {
                return;
            }
            let timeout = if conns.is_empty() { None } else { Some(SWEEP) };
            if let Err(e) = self.poll.poll(&mut events, timeout) {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("http.serve: worker event loop failed: {e}");
                return;
            }
            let now = Instant::now();
            for ev in events.iter() {
                if ev.token() == WAKER {
                    loop {
                        match self.rx.try_recv() {
                            Ok((s, addr)) => {
                                let id = next_id;
                                next_id = next_id.wrapping_add(1) % (usize::MAX - 1);
                                match self.adopt(s, addr, id, now) {
                                    Some(c) => {
                                        conns.insert(id, c);
                                    }
                                    None => {
                                        self.active.fetch_sub(1, Ordering::AcqRel);
                                    }
                                }
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                accepting = false;
                                break;
                            }
                        }
                    }
                    continue;
                }
                let id = ev.token().0;
                let Some(c) = conns.get_mut(&id) else {
                    continue;
                };
                let fate = drive(
                    c,
                    ev.is_readable() || ev.is_read_closed(),
                    handler,
                    &self.cfg,
                    now,
                );
                self.settle(&mut conns, id, fate);
            }
            if now.duration_since(last_sweep) >= SWEEP {
                last_sweep = now;
                let ids: Vec<usize> = conns.keys().copied().collect();
                for id in ids {
                    let Some(c) = conns.get_mut(&id) else {
                        continue;
                    };
                    let fate = sweep(c, &self.cfg, now);
                    self.settle(&mut conns, id, fate);
                }
            }
        }
    }

    /// Regista uma ligação nova no event loop deste worker.
    fn adopt(
        &self,
        s: std::net::TcpStream,
        addr: SocketAddr,
        id: usize,
        now: Instant,
    ) -> Option<Conn> {
        s.set_nonblocking(true).ok()?;
        let _ = s.set_nodelay(true);
        let mut sock = TcpStream::from_std(s);
        // O registo reporta logo os bytes que já tenham chegado (kqueue e epoll).
        self.poll
            .registry()
            .register(&mut sock, Token(id), Interest::READABLE)
            .ok()?;
        Some(Conn {
            sock,
            peer: addr.to_string(),
            parser: RequestParser::new(self.cfg.limits),
            out: Vec::new(),
            out_pos: 0,
            last_io: now,
            served: 0,
            close_after_flush: false,
            read_pending: false,
            eof: false,
            writable: false,
        })
    }

    /// Fecha a ligação, ou ajusta o interesse no `mio` ao que ela precisa.
    fn settle(&self, conns: &mut HashMap<usize, Conn>, id: usize, fate: Fate) {
        let reg: &Registry = self.poll.registry();
        if fate == Fate::Close {
            if let Some(mut c) = conns.remove(&id) {
                let _ = reg.deregister(&mut c.sock);
                let _ = c.sock.shutdown(std::net::Shutdown::Write);
                self.active.fetch_sub(1, Ordering::AcqRel);
            }
            return;
        }
        let Some(c) = conns.get_mut(&id) else { return };
        let want_write = c.pending_out() > 0;
        if want_write != c.writable {
            let interest = if want_write {
                Interest::READABLE | Interest::WRITABLE
            } else {
                Interest::READABLE
            };
            if reg.reregister(&mut c.sock, Token(id), interest).is_ok() {
                c.writable = want_write;
            }
        }
    }
}

/// Lê o que houver, responde aos pedidos completos e escreve o que puder.
///
/// Repete enquanto o tecto de saída tiver travado a leitura ou os pedidos e a saída acabar por escoar
/// toda: o que ficou retido já cá está, e o `mio` só avisa quando chegarem bytes novos.
fn drive(c: &mut Conn, readable: bool, handler: &Value, cfg: &Config, now: Instant) -> Fate {
    let mut readable = readable;
    loop {
        if (readable || c.read_pending) && !c.eof && read_available(c, cfg, now) == Fate::Close {
            return Fate::Close;
        }
        readable = false;
        process(c, handler, cfg, now);
        let held = c.read_pending || c.pending_out() > cfg.out_high_water;
        if flush(c, now) == Fate::Close {
            return Fate::Close;
        }
        if !held || c.pending_out() > 0 {
            return Fate::Keep;
        }
    }
}

fn read_available(c: &mut Conn, cfg: &Config, now: Instant) -> Fate {
    let mut buf = [0u8; READ_CHUNK];
    c.read_pending = false;
    loop {
        if c.pending_out() > cfg.out_high_water {
            c.read_pending = true; // retoma quando a saída escoar
            return Fate::Keep;
        }
        match c.sock.read(&mut buf) {
            Ok(0) => {
                c.eof = true;
                return Fate::Keep;
            }
            Ok(n) => {
                c.parser.feed(&buf[..n], now);
                c.last_io = now;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Fate::Keep,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Fate::Close, // reset pelo cliente: nada a quem responder
        }
    }
}

/// Responde a todos os pedidos completos que o analisador tiver (pipelining).
fn process(c: &mut Conn, handler: &Value, cfg: &Config, now: Instant) {
    while !c.close_after_flush && c.pending_out() <= cfg.out_high_water {
        let next = c.parser.next(now);
        if c.parser.take_continue() {
            c.out.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        match next {
            Ok(Some(mut req)) => {
                c.served += 1;
                let keep = req.keep_alive() && c.served < MAX_REQUESTS_PER_CONN;
                let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    hsv::respond(handler, &mut req, &c.peer, false, cfg.raw, &cfg.extra, &|| keep)
                }));
                match out {
                    Ok(Some((bytes, _))) => c.out.extend_from_slice(&bytes),
                    Ok(None) => {
                        c.close_after_flush = true;
                        return;
                    }
                    Err(_) => {
                        eprintln!(
                            "http.serve: [E0500] internal error in the handler for {} {} (this is a bug; please report)",
                            req.method, req.path
                        );
                        c.out.extend_from_slice(&hsv::internal_error(keep));
                    }
                }
                if !keep {
                    c.close_after_flush = true;
                }
            }
            Ok(None) => break,
            Err(rej) => {
                c.out
                    .extend_from_slice(&hs::encode_reject(&rej, hsv::now()));
                c.close_after_flush = true;
            }
        }
    }
    // O cliente fechou o seu lado: entre pedidos é o fim normal; a meio de um, é um 400. Acima do tecto
    // ainda não se sabe qual dos dois é: pode haver pedidos completos à espera.
    if c.eof && !c.close_after_flush && c.pending_out() <= cfg.out_high_water {
        if !c.parser.is_idle() {
            let rej = hs::Reject {
                status: 400,
                reason: "connection closed mid-request".into(),
            };
            c.out
                .extend_from_slice(&hs::encode_reject(&rej, hsv::now()));
        }
        c.close_after_flush = true;
    }
}

/// Escreve a saída pendente até o socket a recusar. Fecha quando acaba e é para fechar.
fn flush(c: &mut Conn, now: Instant) -> Fate {
    while c.out_pos < c.out.len() {
        match c.sock.write(&c.out[c.out_pos..]) {
            Ok(0) => return Fate::Close,
            Ok(n) => {
                c.out_pos += n;
                c.last_io = now;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Fate::Keep,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Fate::Close,
        }
    }
    c.out.clear();
    c.out_pos = 0;
    if c.close_after_flush {
        Fate::Close
    } else {
        Fate::Keep
    }
}

/// Os prazos de uma ligação: inactividade, pedido lento (408) e resposta por escrever.
fn sweep(c: &mut Conn, cfg: &Config, now: Instant) -> Fate {
    let quiet = now.duration_since(c.last_io);
    if c.pending_out() > 0 {
        return if quiet > cfg.write_deadline {
            Fate::Close
        } else {
            Fate::Keep
        };
    }
    if c.parser.is_idle() {
        return if quiet > cfg.idle {
            Fate::Close
        } else {
            Fate::Keep
        };
    }
    let late = c.parser.deadline().is_some_and(|d| now > d);
    if late || quiet > cfg.idle {
        let rej = hs::Reject {
            status: 408,
            reason: "request timeout".into(),
        };
        c.out
            .extend_from_slice(&hs::encode_reject(&rej, hsv::now()));
        c.close_after_flush = true;
        return flush(c, now);
    }
    Fate::Keep
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    fn porta_livre() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }

    /// Arranca `src` (com `{addr}` substituído) numa thread e espera que aceite ligações.
    fn servidor(src: &str) -> SocketAddr {
        let addr = porta_livre();
        let src = src.replace("{addr}", &addr.to_string());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::conc::run_program(&src, None).map(|v| format!("{v:?}")));
        });
        let t0 = Instant::now();
        while TcpStream::connect(addr).is_err() {
            if let Ok(r) = rx.try_recv() {
                panic!("o servidor saiu antes de aceitar ligações: {r:?}");
            }
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "o servidor não arrancou"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        addr
    }

    /// Um cliente que guarda os bytes que sobram entre respostas: com pipelining, várias
    /// respostas chegam no mesmo `read`.
    struct Cliente {
        s: TcpStream,
        acc: Vec<u8>,
    }

    impl Cliente {
        fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
            self.s.write_all(b)
        }

        /// A próxima resposta inteira (cabeçalho + `Content-Length`).
        fn resposta(&mut self) -> String {
            let mut buf = [0u8; 8192];
            loop {
                if let Some(end) = self.acc.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&self.acc[..end]).to_ascii_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if self.acc.len() >= end + 4 + len {
                        let r: Vec<u8> = self.acc.drain(..end + 4 + len).collect();
                        return String::from_utf8_lossy(&r).to_string();
                    }
                }
                let n = self.s.read(&mut buf).unwrap();
                assert!(
                    n > 0,
                    "a ligação fechou a meio: {}",
                    String::from_utf8_lossy(&self.acc)
                );
                self.acc.extend_from_slice(&buf[..n]);
            }
        }

        /// O servidor fecha a ligação (lê 0 bytes) dentro de `limite`.
        fn fecha_em(&mut self, limite: Duration) -> bool {
            self.s.set_read_timeout(Some(limite)).unwrap();
            let mut b = [0u8; 256];
            loop {
                match self.s.read(&mut b) {
                    Ok(0) => return true,
                    Ok(_) => continue,
                    Err(_) => return false,
                }
            }
        }

        fn read_exact(&mut self, b: &mut [u8]) -> std::io::Result<()> {
            self.s.read_exact(b)
        }
    }

    fn ligar(addr: SocketAddr) -> Cliente {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Cliente { s, acc: Vec::new() }
    }

    fn corpo(r: &str) -> &str {
        &r[r.find("\r\n\r\n").unwrap() + 4..]
    }

    const ECO: &str = "import http\n\
        fn app(req) { return \"${req[\"method\"]} ${req[\"path\"]} ${len(req[\"body\"])}\" }\n\
        fn main() { http.serve(\"{addr}\", app, {\"workers\": 1})? }";

    #[test]
    fn pipelining_responde_por_ordem_na_mesma_ligacao() {
        let addr = servidor(ECO);
        let mut c = ligar(addr);
        c.write_all(b"GET /a HTTP/1.1\r\n\r\nPOST /b HTTP/1.1\r\nContent-Length: 3\r\n\r\nxyzGET /c HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(corpo(&c.resposta()), "GET /a 0");
        assert_eq!(corpo(&c.resposta()), "POST /b 3");
        let r = c.resposta();
        assert!(r.contains("Connection: keep-alive"), "{r}");
        assert_eq!(corpo(&r), "GET /c 0");
        // keep-alive: a mesma ligação serve outro pedido, e `Connection: close` fecha-a.
        c.write_all(b"GET /d HTTP/1.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let r = c.resposta();
        assert!(
            r.contains("Connection: close") && corpo(&r) == "GET /d 0",
            "{r}"
        );
        assert!(c.fecha_em(Duration::from_secs(2)));
    }

    #[test]
    fn um_cliente_lento_nao_trava_os_outros() {
        let addr = servidor(ECO);
        let mut lento = ligar(addr);
        lento
            .write_all(b"GET /lento HTTP/1.1\r\nHost: x\r\n")
            .unwrap(); // cabeçalho a meio
        let t0 = Instant::now();
        for i in 0..20 {
            let mut c = ligar(addr);
            c.write_all(format!("GET /r{i} HTTP/1.1\r\nConnection: close\r\n\r\n").as_bytes())
                .unwrap();
            assert_eq!(corpo(&c.resposta()), format!("GET /r{i} 0"));
        }
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "os pedidos esperaram pelo cliente lento"
        );
        lento.write_all(b"\r\n").unwrap();
        assert_eq!(corpo(&lento.resposta()), "GET /lento 0");
    }

    #[test]
    fn pedido_lento_leva_408_e_inactivo_fecha() {
        let addr = servidor(
            "import http\nfn app(req) { return \"ok\" }\n\
             fn main() { http.serve(\"{addr}\", app, {\"workers\": 2, \"request_ms\": 300, \"idle_ms\": 300})? }",
        );
        let mut c = ligar(addr);
        c.write_all(b"GET / HTTP/1.1\r\n").unwrap();
        let r = c.resposta();
        assert!(r.starts_with("HTTP/1.1 408"), "{r}");
        let mut quieto = ligar(addr);
        quieto.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(corpo(&quieto.resposta()), "ok");
        let t0 = Instant::now();
        assert!(
            quieto.fecha_em(Duration::from_secs(3)),
            "a ligação inactiva não fechou"
        );
        assert!(t0.elapsed() >= Duration::from_millis(200));
    }

    /// `opts.raw` vale também no reactor: o corpo binário chega ao handler em `bytes`.
    #[test]
    fn raw_entrega_o_corpo_em_bytes() {
        let addr = servidor(
            r#"import http
fn h(req) { return "${len(req["raw"])} ${req["raw"][0]} ${req["body"] == nil}" }
fn main() { http.serve("{addr}", h, {"workers": 2, "raw": true})? }"#,
        );
        let mut c = ligar(addr);
        c.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\n\xff\x00\xfe\x01").unwrap();
        assert_eq!(corpo(&c.resposta()), "4 255 true");
    }

    #[test]
    fn max_conns_responde_503() {
        let addr = servidor(
            "import http\nfn app(req) { return \"ok\" }\n\
             fn main() { http.serve(\"{addr}\", app, {\"workers\": 1, \"max_conns\": 1})? }",
        );
        // A ligação de sondagem do `servidor()` ocupa o único lugar até o worker dar pelo fecho
        // dela; até lá, `a` também recebe 503. Tenta de novo até `a` ocupar o lugar.
        let t0 = Instant::now();
        let _a = loop {
            let mut a = ligar(addr);
            a.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
            let r = a.resposta();
            if corpo(&r) == "ok" {
                break a;
            }
            assert!(r.starts_with("HTTP/1.1 503"), "{r}");
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "o lugar da sondagem não foi libertado"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut b = ligar(addr);
        let r = b.resposta();
        assert!(
            r.starts_with("HTTP/1.1 503") && r.contains("Retry-After: 1"),
            "{r}"
        );
    }

    #[test]
    fn resposta_grande_para_cliente_que_le_devagar() {
        let addr = servidor(
            "import http\nfn app(req) { return \"x\".repeat(8388608) }\n\
             fn main() { http.serve(\"{addr}\", app, {\"workers\": 2})? }",
        );
        let mut c = ligar(addr);
        c.write_all(b"GET / HTTP/1.1\r\n\r\nGET / HTTP/1.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        std::thread::sleep(Duration::from_millis(300)); // o buffer do socket enche
        for _ in 0..2 {
            let r = c.resposta();
            assert_eq!(corpo(&r).len(), 8_388_608, "{}", &r[..r.len().min(300)]);
            assert!(corpo(&r).bytes().all(|b| b == b'x'));
        }
    }

    #[test]
    fn expect_100_continue() {
        let addr = servidor(ECO);
        let mut c = ligar(addr);
        c.write_all(b"PUT /u HTTP/1.1\r\nContent-Length: 4\r\nExpect: 100-continue\r\n\r\n")
            .unwrap();
        let mut b = [0u8; 25];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"HTTP/1.1 100 Continue\r\n\r\n");
        c.write_all(b"dado").unwrap();
        assert_eq!(corpo(&c.resposta()), "PUT /u 4");
    }

    #[test]
    fn handler_com_erro_da_500_e_o_worker_continua() {
        let addr = servidor(
            "import http\nfn app(req) { if req[\"path\"] == \"/mau\" { let _x = 1 / 0 }  return \"bom\" }\n\
             fn main() { http.serve(\"{addr}\", app, {\"workers\": 1})? }",
        );
        let mut c = ligar(addr);
        c.write_all(b"GET /mau HTTP/1.1\r\n\r\nGET /bom HTTP/1.1\r\n\r\n")
            .unwrap();
        let r = c.resposta();
        assert!(
            r.starts_with("HTTP/1.1 500") && corpo(&r) == "internal server error",
            "{r}"
        );
        assert_eq!(corpo(&c.resposta()), "bom");
    }

    /// Dois pedidos de 0,4 s em ligações diferentes: com 2 workers correm em paralelo (cada um
    /// no seu interpretador); com 1 worker, um a seguir ao outro.
    fn dois_lentos(workers: u32) -> Duration {
        let addr = servidor(&format!(
            "import http\nimport time\nfn app(req) {{ time.sleep(0.4)  return \"ok\" }}\n\
             fn main() {{ http.serve(\"{{addr}}\", app, {{\"workers\": {workers}}})? }}"
        ));
        let mut a = ligar(addr);
        let mut b = ligar(addr);
        std::thread::sleep(Duration::from_millis(100)); // as duas ligações já foram distribuídas
        let t0 = Instant::now();
        a.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        b.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(corpo(&a.resposta()), "ok");
        assert_eq!(corpo(&b.resposta()), "ok");
        t0.elapsed()
    }

    #[test]
    fn handlers_correm_em_paralelo_com_varios_workers() {
        let par = dois_lentos(2);
        assert!(
            par < Duration::from_millis(700),
            "2 workers não correram em paralelo: {par:?}"
        );
        let seq = dois_lentos(1);
        assert!(
            seq >= Duration::from_millis(750),
            "1 worker devia servir um de cada vez: {seq:?}"
        );
    }

    fn erro_ao_arrancar(src: &str) -> String {
        let addr = porta_livre();
        match crate::conc::run_program(&src.replace("{addr}", &addr.to_string()), None) {
            Err(e) => e,
            Ok(v) => format!("{v:?}"),
        }
    }

    #[test]
    fn recusas_a_partida() {
        let e = erro_ao_arrancar(
            "import http\nfn app(req, c) { return \"ok\" }\n\
             fn main() { let c = chan(1)  http.serve(\"{addr}\", app, {\"workers\": 2, \"args\": [c]})? }",
        );
        assert!(e.contains("cannot carry channels"), "{e}");
        let e = erro_ao_arrancar(
            "import http\nfn app(req) { return \"ok\" }\n\
             fn main() { http.serve(\"{addr}\", app, {\"workers\": 2, \"tls\": {\"cert\": \"a\", \"key\": \"b\"}})? }",
        );
        assert!(e.contains("does not support opts.tls"), "{e}");
        let e = erro_ao_arrancar(
            "import http\nimport context\nfn app(req) { return \"ok\" }\n\
             fn main() { let c = context.background()  http.serve(\"{addr}\", app, {\"workers\": 2, \"ctx\": c})? }",
        );
        assert!(e.contains("does not support opts.ctx"), "{e}");
        let e = erro_ao_arrancar(
            "import http\nfn app(req) { return \"ok\" }\n\
             fn main() { http.serve(\"{addr}\", app, {\"workers\": 999})? }",
        );
        assert!(e.contains("at most 256"), "{e}");
        let e = erro_ao_arrancar(
            "import http\nfn main() { http.serve(\"{addr}\", fn(req) => \"ok\", {\"workers\": 1})? }",
        );
        assert!(e.contains("top-level"), "{e}");
    }

    /// Um par de sockets ligados, com o lado do servidor dentro de uma `Conn`.
    fn ligacao(limits: super::ServerLimits) -> (super::Conn, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let cliente = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        cliente.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (s, addr) = l.accept().unwrap();
        s.set_nonblocking(true).unwrap();
        let conn = super::Conn {
            sock: mio::net::TcpStream::from_std(s),
            peer: addr.to_string(),
            parser: super::RequestParser::new(limits),
            out: Vec::new(),
            out_pos: 0,
            last_io: Instant::now(),
            served: 0,
            close_after_flush: false,
            read_pending: false,
            eof: false,
            writable: false,
        };
        (conn, cliente)
    }

    /// Manda `n` pedidos de uma vez (e fecha o lado do cliente, se `fecha`) a um servidor com um tecto de
    /// saída menor do que uma resposta; devolve quantos atendeu e o que o cliente recebeu.
    fn com_tecto_baixo(n: usize, fecha: bool) -> (usize, String) {
        let prog = std::sync::Arc::new(crate::parse_src("fn app(req) { return \"x\".repeat(5000) }").unwrap());
        let env = crate::conc::isolated_env(&prog, None).unwrap();
        let app = crate::lookup(&env, "app").unwrap();
        let cfg = super::Config {
            workers: 1,
            max_conns: 1,
            idle: Duration::from_secs(60),
            write_deadline: Duration::from_secs(60),
            out_high_water: 1000,
            limits: Default::default(),
            raw: false,
            extra: Vec::new(),
        };
        let (mut c, mut cliente) = ligacao(cfg.limits);
        cliente.write_all(&b"GET / HTTP/1.1\r\n\r\n".repeat(n)).unwrap();
        if fecha {
            cliente.shutdown(std::net::Shutdown::Write).unwrap();
            std::thread::sleep(Duration::from_millis(50)); // o fecho chega com os pedidos
        }
        let t0 = Instant::now();
        while c.served == 0 {
            assert!(t0.elapsed() < Duration::from_secs(5), "o pedido não chegou");
            let fate = super::drive(&mut c, true, &app, &cfg, Instant::now());
            assert!(fate == super::Fate::Keep || c.served > 0);
        }
        let served = c.served;
        drop(c);
        let mut r = String::new();
        cliente.read_to_string(&mut r).unwrap();
        drop(app);
        crate::conc::teardown_isolated(&env, &prog);
        (served, r)
    }

    /// Acima do tecto de saída, os pedidos que já chegaram esperam. Se o socket levar a saída toda de
    /// uma vez, não vem mais nenhum aviso do `mio`: ou se tratam logo, ou só saem com o 408 do prazo.
    #[test]
    fn pedidos_retidos_pelo_tecto_de_saida_sao_atendidos_quando_ela_escoa() {
        let (served, r) = com_tecto_baixo(3, false);
        assert_eq!((served, r.matches("HTTP/1.1 200").count()), (3, 3));
    }

    #[test]
    fn fechar_o_lado_do_cliente_nao_perde_os_pedidos_retidos() {
        let (served, r) = com_tecto_baixo(3, true);
        assert_eq!((served, r.matches("HTTP/1.1 200").count(), r.matches("HTTP/1.1 400").count()), (3, 3, 0));
    }
}
