//! `http.serve` — o servidor HTTP/1.1 do `.az`: **uma tarefa do escalonador por ligação**.
//!
//! PORQUÊ: o servidor antigo atendia uma ligação de cada vez — um cliente lento (ou um
//! atacante com uma só ligação aberta) parava todos os outros até ao timeout. Agora o
//! `accept` corre na tarefa que chamou `http.serve` e cada ligação ganha a SUA tarefa (como um
//! `spawn`): lê pedidos com keep-alive, chama o handler, escreve as respostas. Toda a I/O que
//! pode bloquear corre fora do token ([`conc::blocking`]); o handler corre com o token, como
//! qualquer código `.az`. Excepção medida: a escrita de uma resposta em HTTP simples tenta
//! primeiro sem bloquear e com o token ([`try_write_now`]), e só o que não couber no socket vai
//! para fora do token.
//!
//! O handler é uma função de TOPO: a tarefa nova reconstrói o env do programa e resolve-a pelo
//! nome (é o mesmo contrato do `spawn` — closures `Rc` não atravessam threads). Por isso cada
//! ligação tem o seu próprio env: estado partilhado vive numa tarefa dona, falada por canais,
//! que se passam ao handler pela opção `args` (CSP: partilhar comunicando).
//!
//! Fora do escalonador (REPL) e com um handler nativo (código compilado, AEP-0022) não há onde
//! criar tarefas: o servidor atende uma ligação de cada vez e fecha-a depois de cada resposta
//! (sem keep-alive, para um cliente não monopolizar o servidor) — documentado na `doc`.
//!
//! O protocolo puro (ler/validar pedidos, serializar respostas) vive em
//! `ayize_stdlib::http_server`; aqui só há a ponte `Value` ↔ pedido/resposta e os sockets.

use crate::codes::{err, Code};
use crate::conc;
use crate::sched::OwnedValue;
use crate::value::{type_name, OrderedMap, Value};
use ayize_stdlib::http_server::{self as hs, ConnReader, Next, ServerLimits, ServerRequest};
use std::cell::RefCell;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ayize_stdlib::context::Context as AzCtx;

/// Pedidos servidos numa ligação antes de a fechar (limita quanto tempo um cliente a segura).
pub(crate) const MAX_REQUESTS_PER_CONN: usize = 1000;

/// Opções de `http.serve(addr, handler, opts)`.
#[derive(Clone)]
struct Opts {
    /// Ligações em simultâneo (cada uma é uma tarefa = uma thread do SO). Acima disto: 503.
    max_conns: usize,
    /// Inactividade máxima de uma leitura (entre pedidos de uma ligação keep-alive, ou a meio).
    idle: Duration,
    /// Prazo total para receber um pedido (anti slow-loris) e para escrever a resposta.
    request: Duration,
    max_body: usize,
    /// Argumentos extra passados ao handler depois do pedido (ex.: um canal para estado).
    extra: Vec<OwnedValue>,
    /// `opts.tls = {cert, key}`: os caminhos dos PEM, tal como vieram.
    tls_paths: Option<(String, String)>,
    /// A configuração TLS já carregada (em [`serve`], antes do bind): `Some` → HTTPS.
    tls: Option<hs::TlsServer>,
    /// `opts.ctx`: quando termina, o servidor pára com limpeza (ver [`serve_concurrent`]).
    ctx: Option<AzCtx>,
    /// `opts.drain_ms`: quanto esperar, depois de o `ctx` terminar, pelas ligações a meio.
    drain: Duration,
    /// `opts.workers = N`: o reactor (LE-019, AEP-0040), com N handlers isolados em paralelo.
    /// `None`: uma tarefa do escalonador por ligação (o modo por omissão, por agora).
    workers: Option<usize>,
    /// `max_conns` veio nas opções (no reactor, o valor por omissão é outro).
    max_conns_set: bool,
    /// `opts.raw`: o corpo do pedido vem em `req["raw"]`, do tipo `bytes`.
    raw: bool,
}

const OPT_KEYS: &str = "max_conns, idle_ms, request_ms, max_body, args, tls, ctx, drain_ms, workers, raw";

/// Tecto de `opts.workers` (cada worker é uma OS-thread com o seu interpretador).
const MAX_WORKERS: u64 = 256;
/// `max_conns` por omissão no reactor: uma ligação custa ali buffers, não uma thread.
const REACTOR_MAX_CONNS: usize = 10_000;

fn parse_opts(v: Option<&Value>) -> Result<Opts, String> {
    let mut o = Opts {
        max_conns: 128,
        idle: Duration::from_secs(5),
        request: Duration::from_secs(30),
        max_body: 8 * 1024 * 1024,
        extra: Vec::new(),
        tls_paths: None,
        tls: None,
        ctx: None,
        drain: Duration::from_secs(10),
        workers: None,
        max_conns_set: false,
        raw: false,
    };
    let m = match v {
        None | Some(Value::Nil) => return Ok(o),
        Some(Value::Map(m)) => m.borrow(),
        Some(other) => {
            return Err(err(Code::E0531, format!("http.serve: opts must be a map ({OPT_KEYS}), got {}", type_name(other))))
        }
    };
    let pos = |k: &str, v: &Value| -> Result<u64, String> {
        match v {
            Value::Int(n) if *n >= 1 => Ok(*n as u64),
            _ => Err(err(Code::E0534, format!("http.serve: opts.{k} must be an integer >= 1"))),
        }
    };
    for (k, v) in m.iter() {
        match k.as_str() {
            "max_conns" => {
                o.max_conns = pos(k, v)? as usize;
                o.max_conns_set = true;
            }
            "workers" => {
                let n = pos(k, v)?;
                if n > MAX_WORKERS {
                    return Err(err(Code::E0534, format!("http.serve: opts.workers must be at most {MAX_WORKERS}, got {n}")));
                }
                o.workers = Some(n as usize);
            }
            "idle_ms" => o.idle = Duration::from_millis(pos(k, v)?),
            "request_ms" => o.request = Duration::from_millis(pos(k, v)?),
            "max_body" => o.max_body = pos(k, v)? as usize,
            "args" => match v {
                Value::List(xs) => {
                    o.extra = xs.borrow().iter().map(conc::to_owned).collect::<Result<_, _>>().map_err(|e| {
                        format!("http.serve: opts.args must hold values that can cross into a task: {e}")
                    })?
                }
                other => {
                    return Err(err(Code::E0531, format!("http.serve: opts.args must be a list, got {}", type_name(other))))
                }
            },
            "tls" => o.tls_paths = Some(parse_tls(v)?),
            "ctx" => o.ctx = crate::modules::ctx_arg(Some(v), "http.serve: opts.ctx")?,
            "raw" => o.raw = crate::modules::raw_opt(v, "http.serve")?,
            "drain_ms" => o.drain = Duration::from_millis(pos(k, v)?),
            other => return Err(err(Code::E0534, format!("http.serve: unknown option `{other}` (valid: {OPT_KEYS})"))),
        }
    }
    Ok(o)
}

/// `opts.tls = {"cert": "cadeia.pem", "key": "chave.pem"}` → os dois caminhos.
fn parse_tls(v: &Value) -> Result<(String, String), String> {
    const SHAPE: &str = "http.serve: opts.tls must be a map {\"cert\": path, \"key\": path} (PEM files)";
    let Value::Map(m) = v else {
        return Err(err(Code::E0531, format!("{SHAPE}, got {}", type_name(v))));
    };
    let (mut cert, mut key) = (None, None);
    for (k, val) in m.borrow().iter() {
        let slot = match k.as_str() {
            "cert" => &mut cert,
            "key" => &mut key,
            other => return Err(err(Code::E0534, format!("http.serve: unknown opts.tls key `{other}` (valid: cert, key)"))),
        };
        match val {
            Value::Str(p) => *slot = Some((**p).clone()),
            other => return Err(err(Code::E0531, format!("http.serve: opts.tls.{k} must be a path string, got {}", type_name(other)))),
        }
    }
    match (cert, key) {
        (Some(c), Some(k)) => Ok((c, k)),
        _ => Err(err(Code::E0533, format!("{SHAPE}: both `cert` and `key` are required"))),
    }
}

fn limits(o: &Opts) -> ServerLimits {
    ServerLimits { max_body_bytes: o.max_body, request_deadline: o.request, ..ServerLimits::default() }
}

fn ok_nil() -> Value {
    Value::Result(true, Rc::new(Value::Nil))
}
fn err_val(msg: String) -> Value {
    Value::Result(false, Rc::new(Value::Str(Rc::new(msg))))
}

/// `http.serve(addr | listener, handler, opts?)`. Volta com `Err` se o bind falhar, e com
/// `Ok(nil)` depois de uma paragem limpa (`opts.ctx` terminou); sem `opts.ctx`, serve para
/// sempre — corre-o numa tarefa (`spawn`) para fazer outra coisa.
pub(crate) fn serve(args: &[Value]) -> Result<Value, String> {
    const USAGE: &str = "http.serve expects (addr or TcpListener, handler, opts?)";
    let listener: Arc<TcpListener> = match args.first() {
        Some(Value::Str(addr)) => match ayize_target::need(ayize_target::Feature::Network).and_then(|()| TcpListener::bind(addr.as_str())) {
            Ok(l) => Arc::new(l),
            Err(e) => return Ok(err_val(format!("http.serve: bind {addr} failed: {e}"))),
        },
        Some(Value::Object { type_name, data }) if type_name.as_str() == "TcpListener" => {
            let id = data
                .downcast_ref::<std::sync::Arc<ayize_stdlib::net::Sock>>()
                .map(|s| s.id())
                .ok_or_else(|| err(Code::E0531, USAGE))?;
            match ayize_stdlib::net::listener(id) {
                Ok(l) => l,
                Err(e) => return Ok(err_val(format!("http.serve: {e}"))),
            }
        }
        Some(other) => {
            return Err(err(Code::E0531, format!("{USAGE}; got {} as the first argument", type_name(other))))
        }
        None => return Err(err(Code::E0533, USAGE)),
    };
    let handler = args.get(1).ok_or_else(|| err(Code::E0533, USAGE))?.clone();
    let mut opts = parse_opts(args.get(2))?;
    // Um `Router` (AEP-0050): o reactor e o `opts.args` passam o handler pelo nome, com uma
    // aridade fixa, e um router são várias funções; fica para depois.
    if crate::router::is_router(&handler) {
        if opts.workers.is_some() {
            return Err(err(Code::E0534, "http.serve: a Router does not work with opts.workers yet; serve it without workers"));
        }
        if !opts.extra.is_empty() {
            return Err(err(
                Code::E0534,
                "http.serve: a Router does not take opts.args yet; share state through a `queue` or the stdlib",
            ));
        }
    }
    if let Some(n) = opts.workers {
        return serve_with_reactor(&listener, &handler, opts, n);
    }
    // O certificado e a chave carregam-se AGORA: um ficheiro em falta ou uma chave trocada é um
    // `Err` com a causa à partida, não um handshake falhado a cada cliente.
    if let Some((cert, key)) = &opts.tls_paths {
        match hs::TlsServer::from_pem_files(cert, key) {
            Ok(t) => opts.tls = Some(t),
            Err(e) => return Ok(err_val(format!("http.serve: {e}"))),
        }
    }
    let want = 1 + opts.extra.len();
    match &handler {
        h if crate::router::is_router(h) => {
            if conc::in_scheduler() {
                // Cada ligação corre na sua tarefa: atravessa a tabela com os nomes das funções.
                let table = Arc::new(crate::router::send_table(h)?);
                return Ok(serve_concurrent(&listener, Target::Router(table), opts));
            }
            let frozen = crate::router::freeze(h)?;
            serve_sequential(&listener, &frozen, &opts);
            return Ok(ok_nil());
        }
        Value::Closure(c) => {
            let crate::value::Closure { name, params, body, .. } = &**c;
            if params.len() != want {
                return Err(err(
                    Code::E0581,
                    format!(
                        "http.serve: handler `{name}` takes {} parameter(s), but serve passes {want} (the request{})",
                        params.len(),
                        if want > 1 { " + opts.args" } else { "" }
                    ),
                ));
            }
            if conc::in_scheduler() {
                if !conc::is_top_level_fn(name, body) {
                    return Err(err(
                        Code::E0531,
                        format!(
                            "http.serve: the handler must be a top-level `fn` of the main program (each connection runs in its own task, \
                             which looks the handler up by name); `{name}` is not one — define it at the top level"
                        ),
                    ));
                }
                return Ok(serve_concurrent(&listener, Target::Fn(name.to_string()), opts));
            }
        }
        Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_) => {}
        other => return Err(err(Code::E0530, format!("http.serve: the handler must be a function, got {}", type_name(other)))),
    }
    serve_sequential(&listener, &handler, &opts);
    Ok(ok_nil())
}

/// O que cada tarefa de ligação corre: uma função de topo, pelo nome, ou um router, pela
/// tabela com os nomes das suas funções.
enum Target {
    Fn(String),
    Router(Arc<crate::router::SendTable>),
}

/// O `accept` do servidor: `Ok(None)` quando o `opts.ctx` terminou (parar de aceitar).
fn accept(listener: &TcpListener, opts: &Opts) -> Result<Option<(TcpStream, std::net::SocketAddr)>, std::io::Error> {
    match conc::blocking(|| ayize_stdlib::net::accept_ctx(listener, opts.ctx.as_ref())) {
        Ok(x) => Ok(Some(x)),
        Err(_) if opts.ctx.as_ref().is_some_and(AzCtx::is_done) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Accept-loop concorrente: cada ligação numa tarefa nova. Sem `opts.ctx`, nunca volta.
///
/// Paragem limpa (`opts.ctx` terminou), como o `Server.Shutdown` do Go: deixa de aceitar; as
/// ligações paradas entre pedidos fecham já ([`Watched`]); um pedido a meio acaba e a resposta
/// leva `Connection: close`; espera até `opts.drain_ms` que as tarefas das ligações acabem e
/// devolve `Ok(nil)`. As que ainda estiverem a meio ficam (são abandonadas quando `main` sair).
fn serve_concurrent(listener: &Arc<TcpListener>, handler: Target, opts: Opts) -> Value {
    // As ligações lêem e analisam os pedidos fora do token, em várias threads ao mesmo tempo.
    crate::mem::going_parallel();
    let active = Arc::new(AtomicUsize::new(0));
    let mut accept_err_logged = false;
    loop {
        let (stream, peer) = match accept(listener, &opts) {
            Ok(Some(x)) => x,
            Ok(None) => return drain(&active, opts.drain),
            Err(e) => {
                // EMFILE e afins: não girar a 100% de CPU; avisar uma vez (sem inundar o stderr).
                if !accept_err_logged {
                    eprintln!("http.serve: accept failed: {e} (retrying)");
                    accept_err_logged = true;
                }
                conc::blocking(|| std::thread::sleep(Duration::from_millis(20)));
                continue;
            }
        };
        if active.load(Ordering::SeqCst) >= opts.max_conns {
            // Numa porta TLS não há como dizer `503` sem um handshake — que custaria o que
            // falta (tempo no accept-loop): fecha-se a ligação, sem resposta.
            let tls = opts.tls.is_some();
            conc::blocking(|| if tls { linger(stream) } else { busy(stream, "too many connections") });
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        // O guarda decrementa quando a tarefa acaba — ou quando a closure é largada sem correr
        // (o SO recusou a thread).
        let slot = Slot(active.clone());
        let o = opts.clone();
        let peer_s = peer.to_string();
        let spawned = match &handler {
            Target::Fn(name) => conc::spawn_native(name, move |h| {
                let _slot = slot;
                serve_conn(stream, &peer_s, &h, &o, true);
            }),
            Target::Router(table) => {
                let table = table.clone();
                conc::spawn_native_env("http.serve", move |env| {
                    let _slot = slot;
                    match crate::router::from_send_table(&table, env) {
                        Ok(r) => serve_conn(stream, &peer_s, &r, &o, true),
                        Err(e) => eprintln!("http.serve: {e}"),
                    }
                })
            }
        };
        if let Err(e) = spawned {
            eprintln!("http.serve: could not start a task for {peer}: {e}");
        }
    }
}

/// Espera (fora do token) que não haja ligações activas, até `max`. Avisa se ficou alguma.
fn drain(active: &AtomicUsize, max: Duration) -> Value {
    let end = Instant::now() + max;
    while active.load(Ordering::SeqCst) > 0 && Instant::now() < end {
        conc::blocking(|| std::thread::sleep(Duration::from_millis(10)));
    }
    let left = active.load(Ordering::SeqCst);
    if left > 0 {
        eprintln!("http.serve: stopped with {left} connection(s) still in progress after drain_ms");
    }
    ok_nil()
}

/// Modo de uma ligação de cada vez (REPL, handler nativo): sem keep-alive. Sem `opts.ctx`,
/// nunca volta; com ele, volta quando o contexto termina (a ligação em curso acaba primeiro).
fn serve_sequential(listener: &TcpListener, handler: &Value, opts: &Opts) {
    loop {
        match accept(listener, opts) {
            Ok(Some((stream, peer))) => serve_conn(stream, &peer.to_string(), handler, opts, false),
            Ok(None) => return,
            Err(_) => conc::blocking(|| std::thread::sleep(Duration::from_millis(20))),
        }
    }
}

struct Slot(Arc<AtomicUsize>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn now() -> i64 {
    ayize_stdlib::time::unix_secs() as i64
}

/// `503` + fecho, para quando não há lugar para mais uma ligação.
pub(crate) fn busy(mut s: TcpStream, why: &str) {
    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
    let h = [
        ("Content-Type".to_string(), "text/plain; charset=utf-8".to_string()),
        ("Retry-After".to_string(), "1".to_string()),
    ];
    let _ = s.write_all(&hs::encode_response(503, &h, why.as_bytes(), false, false, now()));
    linger(s);
}

/// Quanto tempo uma ligação recusada fica a escoar o pedido antes de ser fechada.
const LINGER: Duration = Duration::from_millis(500);
/// Tecto de ligações à espera de fecho (sob sobrecarga extrema, as mais antigas fecham já).
const LINGER_MAX: usize = 4096;

/// Entrega uma ligação já respondida a UMA thread de fecho partilhada, que escoa o que o
/// cliente ainda mande e fecha quando ele fecha (ou ao fim de [`LINGER`]). Fechar logo, com o
/// pedido a chegar, faz o kernel mandar RST e o cliente perde o 503 que acabou de receber; e
/// esperar aqui pararia o accept-loop. Uma thread só, não uma por ligação — é o caminho da
/// sobrecarga, onde threads são precisamente o que falta.
fn linger(s: TcpStream) {
    use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
    use std::sync::{Mutex, OnceLock};
    static TX: OnceLock<Mutex<SyncSender<TcpStream>>> = OnceLock::new();
    let _ = s.shutdown(std::net::Shutdown::Write);
    if s.set_nonblocking(true).is_err() {
        return;
    }
    let tx = TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<TcpStream>(LINGER_MAX);
        let spawned = std::thread::Builder::new().name("ayize-http-linger".into()).spawn(move || {
            use std::io::Read;
            let mut pending: Vec<(TcpStream, std::time::Instant)> = Vec::new();
            let mut sink = [0u8; 16 * 1024];
            loop {
                if pending.is_empty() {
                    match rx.recv() {
                        Ok(s) => pending.push((s, std::time::Instant::now() + LINGER)),
                        Err(_) => return,
                    }
                }
                while let Ok(s) = rx.try_recv() {
                    pending.push((s, std::time::Instant::now() + LINGER));
                }
                let now = std::time::Instant::now();
                pending.retain(|(s, deadline)| {
                    let mut r = s;
                    loop {
                        match r.read(&mut sink) {
                            Ok(0) => return false, // o cliente fechou: fecho limpo
                            Ok(_) => continue,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return now < *deadline,
                            Err(_) => return false,
                        }
                    }
                });
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        if spawned.is_err() {
            eprintln!("http.serve: could not start the connection-closing thread; rejected connections close at once");
        }
        Mutex::new(tx)
    });
    let sender = tx.lock().unwrap_or_else(|p| p.into_inner()).clone();
    match sender.try_send(s) {
        Ok(()) => {}
        Err(TrySendError::Full(s)) | Err(TrySendError::Disconnected(s)) => close_gracefully(s),
    }
}

/// Fecha depois de uma resposta de recusa SEM fazer o kernel mandar RST: fechar um socket com
/// bytes do pedido ainda por ler faz o TCP abortar a ligação, e o cliente perde a resposta que
/// acabou de receber (`Connection reset by peer` em vez do 503/400). Meio-fecha a escrita e
/// deita fora o que já chegou — sem esperar (corre no accept-loop, que não pode parar).
fn close_gracefully(s: TcpStream) {
    use std::io::Read;
    let _ = s.shutdown(std::net::Shutdown::Write);
    if s.set_nonblocking(true).is_ok() {
        let mut sink = [0u8; 16 * 1024];
        let mut r = &s;
        for _ in 0..64 {
            match r.read(&mut sink) {
                Ok(n) if n > 0 => continue,
                _ => break,
            }
        }
    }
}

/// A ligação vista pelo leitor de pedidos ENTRE pedidos: enquanto nenhum byte do próximo
/// pedido chegou (`idle`), um `opts.ctx` que termina fecha-a como se o cliente a tivesse
/// fechado (`Ok(0)` → `Next::Closed`). Assim que o pedido começa a chegar, lê como sempre: um
/// pedido a meio não se perde. O prazo de inactividade (`opts.idle_ms`) continua a valer.
struct Watched<'a> {
    conn: &'a mut Conn,
    ctx: Option<&'a AzCtx>,
    idle_timeout: Duration,
    idle: bool,
}

impl std::io::Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let ctx = match self.ctx {
            Some(c) if self.idle => c,
            _ => return self.conn.read(buf),
        };
        // Os timeouts vão para o próprio socket que lê: num clone, em Windows, não chegavam lá.
        let conn = RefCell::new(&mut *self.conn);
        let r = ayize_stdlib::net::with_ctx(
            Some(ctx),
            Some(self.idle_timeout),
            &|t| conn.borrow().tcp().set_read_timeout(t),
            || conn.borrow_mut().read(buf),
        );
        match r {
            Ok(n) => {
                self.idle = n == 0;
                Ok(n)
            }
            Err(_) if ctx.is_done() => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl Write for Watched<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.conn.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.conn.flush()
    }
}

/// Uma ligação do servidor: em claro ou TLS (depois do handshake).
enum Conn {
    Plain(TcpStream),
    Tls(Box<hs::TlsStream>),
}

impl std::io::Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(t) => t.read(buf),
            Conn::Tls(t) => t.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(t) => t.write(buf),
            Conn::Tls(t) => t.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(t) => t.flush(),
            Conn::Tls(t) => t.flush(),
        }
    }
}

impl Conn {
    /// O socket por baixo (para timeouts).
    fn tcp(&self) -> &TcpStream {
        match self {
            Conn::Plain(t) => t,
            Conn::Tls(t) => t.tcp(),
        }
    }

    /// Fecha sem RST; no TLS, primeiro o `close_notify`.
    fn close(self) {
        match self {
            Conn::Plain(t) => close_gracefully(t),
            Conn::Tls(t) => close_gracefully(t.close()),
        }
    }
}

/// Escreve o que conseguir SEM bloquear e SEM largar o token; devolve os bytes escritos.
///
/// PORQUÊ: largar e readquirir o token custa duas passagens pelo escalonador e acordar uma
/// thread, ≈ 10 µs de CPU de sistema no macOS. Uma resposta pequena cabe quase sempre no buffer
/// do socket, e a escrita volta logo. Só o resto (socket cheio, cliente lento) vai para o caminho
/// fora do token. No TLS a escrita cifra e pode precisar de várias syscalls, por isso fica no
/// caminho normal.
fn try_write_now(s: &mut Conn, out: &[u8]) -> usize {
    let Conn::Plain(t) = s else { return 0 };
    if t.set_nonblocking(true).is_err() {
        return 0;
    }
    let mut n = 0;
    while n < out.len() {
        match t.write(&out[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            // WouldBlock (socket cheio) ou um erro real: o caminho bloqueante trata do resto e
            // reporta o erro, se houver.
            Err(_) => break,
        }
    }
    let _ = t.set_nonblocking(false);
    n
}

/// Chama o handler para um pedido e devolve a resposta já serializada. Um erro do handler vira
/// `500`, com a causa no stderr do servidor e NUNCA no corpo (fugas de internals). `None` se o
/// processo está a sair (`main` terminou): a tarefa foi abandonada e não há a quem responder.
/// É o mesmo para os dois servidores (tarefa por ligação e reactor).
pub(crate) fn respond(
    handler: &Value,
    req: &mut ServerRequest,
    peer: &str,
    tls: bool,
    raw: bool,
    extra: &[OwnedValue],
    keep: &dyn Fn() -> bool,
) -> Option<(Vec<u8>, bool)> {
    let mut args = vec![request_value(req, peer, tls, raw)];
    args.extend(extra.iter().cloned().map(conc::from_owned));
    let outcome = crate::router::call(handler, args).and_then(|v| response_parts(&v));
    let (status, headers, body) = match outcome {
        Ok(r) => r,
        Err(e) => {
            if conc::main_exited() {
                return None;
            }
            eprintln!("http.serve: handler error on {} {}: {e}", req.method, req.path);
            (500, text_plain(), b"internal server error".to_vec())
        }
    };
    // `keep` avalia-se DEPOIS do handler: o `ctx` pode ter terminado entretanto.
    let keep = keep();
    Some((hs::encode_response(status, &headers, &body, req.method == "HEAD", keep, now()), keep))
}

/// A resposta `500` para um pânico no handler (um bug do interpretador, não do programa).
pub(crate) fn internal_error(keep: bool) -> Vec<u8> {
    hs::encode_response(500, &text_plain(), b"internal server error", false, keep, now())
}

fn text_plain() -> Vec<(String, String)> {
    vec![("Content-Type".to_string(), "text/plain; charset=utf-8".to_string())]
}

/// `opts.workers = n`: valida e entra no reactor ([`crate::http_reactor`]). Só volta com erro.
fn serve_with_reactor(listener: &Arc<TcpListener>, handler: &Value, opts: Opts, n: usize) -> Result<Value, String> {
    const WHY: &str = "each worker runs the handler in its own interpreter, outside the scheduler";
    if opts.tls_paths.is_some() {
        return Err(err(
            Code::E0534,
            "http.serve: opts.workers does not support opts.tls yet (use one or the other; LE-019 phase 2)",
        ));
    }
    if opts.ctx.is_some() {
        return Err(err(
            Code::E0534,
            "http.serve: opts.workers does not support opts.ctx yet: no graceful shutdown in the reactor (LE-019 phase 2)",
        ));
    }
    fn has_chan(v: &OwnedValue) -> bool {
        match v {
            OwnedValue::Chan(_) => true,
            OwnedValue::List(xs) | OwnedValue::Tuple(xs) => xs.iter().any(has_chan),
            OwnedValue::Map(kv) => kv.iter().any(|(_, v)| has_chan(v)),
            _ => false,
        }
    }
    if opts.extra.iter().any(has_chan) {
        return Err(err(
            Code::E0534,
            format!(
                "http.serve: opts.args cannot carry channels with opts.workers ({WHY}, where channels do not exist); \
                 share state through a `queue` or the stdlib instead"
            ),
        ));
    }
    let name = match handler {
        Value::Closure(c) => {
            let crate::value::Closure { name, params, body, .. } = &**c;
            let want = 1 + opts.extra.len();
            if params.len() != want {
                return Err(err(
                    Code::E0581,
                    format!("http.serve: handler `{name}` takes {} parameter(s), but serve passes {want}", params.len()),
                ));
            }
            if !conc::is_top_level_fn(name, body) {
                return Err(err(
                    Code::E0531,
                    format!("http.serve: with opts.workers the handler must be a top-level `fn` ({WHY}, which looks it up by name); `{name}` is not one"),
                ));
            }
            name.to_string()
        }
        other => {
            return Err(err(
                Code::E0530,
                format!("http.serve: with opts.workers the handler must be a top-level `.az` fn, got {}", type_name(other)),
            ))
        }
    };
    let Some((program, base)) = conc::current_program() else {
        return Err(err(Code::E0570, "http.serve: opts.workers needs a running program (use `ayize run`)"));
    };
    let cfg = crate::http_reactor::Config {
        workers: n,
        max_conns: if opts.max_conns_set { opts.max_conns } else { REACTOR_MAX_CONNS },
        idle: opts.idle,
        write_deadline: opts.request,
        out_high_water: crate::http_reactor::OUT_HIGH_WATER,
        limits: limits(&opts),
        raw: opts.raw,
        extra: opts.extra,
    };
    let l = listener.clone();
    match conc::blocking(move || crate::http_reactor::run(&l, &name, cfg, program, base)) {
        Ok(()) => Ok(ok_nil()),
        Err(e) => Ok(err_val(format!("http.serve: {e}"))),
    }
}

/// Serve uma ligação: pedidos seguidos (keep-alive) até o cliente fechar, ficar inactivo,
/// mandar `Connection: close`, ou um pedido ser recusado.
fn serve_conn(tcp: TcpStream, peer: &str, handler: &Value, opts: &Opts, keep_alive_ok: bool) {
    let _ = tcp.set_read_timeout(Some(opts.idle));
    let _ = tcp.set_write_timeout(Some(opts.request));
    let _ = tcp.set_nodelay(true);
    let mut s = match &opts.tls {
        None => Conn::Plain(tcp),
        // Handshake fora do token, com o prazo de um pedido. Um handshake falhado (HTTP em
        // claro numa porta TLS, um scanner, um certificado que o cliente recusa) não tem a
        // quem responder em HTTP: fecha-se, sem ruído no stderr — é tráfego normal da internet.
        Some(t) => match conc::blocking(|| t.accept(tcp, opts.request)) {
            Ok(st) => Conn::Tls(Box::new(st)),
            Err((tcp, _why)) => {
                conc::blocking(|| close_gracefully(tcp));
                return;
            }
        },
    };
    let tls = matches!(s, Conn::Tls(_));
    let mut rd = ConnReader::new(limits(opts));
    let mut served = 0usize;
    loop {
        let next = conc::blocking(|| match &opts.ctx {
            Some(ctx) => {
                let mut w = Watched { conn: &mut s, ctx: Some(ctx), idle_timeout: opts.idle, idle: true };
                rd.next(&mut w)
            }
            None => rd.next(&mut s),
        });
        let mut req = match next {
            Ok(Next::Request(r)) => r,
            Ok(Next::Closed) => return,
            Err(rej) => {
                conc::blocking(|| {
                    let _ = s.write_all(&hs::encode_reject(&rej, now()));
                    s.close();
                });
                return;
            }
        };
        served += 1;
        let keep = keep_alive_ok && req.keep_alive() && served < MAX_REQUESTS_PER_CONN;
        // O `ctx` pode ter terminado durante o handler: a resposta já diz ao cliente para fechar.
        let still = || keep && !opts.ctx.as_ref().is_some_and(AzCtx::is_done);
        let Some((out, keep)) = respond(handler, &mut req, peer, tls, opts.raw, &opts.extra, &still) else {
            return; // o processo está a sair: a tarefa foi abandonada
        };
        let sent = try_write_now(&mut s, &out);
        if sent < out.len() && conc::blocking(|| s.write_all(&out[sent..])).is_err() {
            return;
        }
        if !keep {
            conc::blocking(|| s.close());
            return;
        }
    }
}

fn s(v: impl Into<String>) -> Value {
    Value::Str(Rc::new(v.into()))
}
fn map(pairs: Vec<(String, Value)>) -> Value {
    let mut m = OrderedMap::new();
    for (k, v) in pairs {
        m.insert(k, v);
    }
    Value::Map(Rc::new(RefCell::new(m)))
}

/// O pedido como mapa `.az`: `method, path, query, params, headers, body, bytes, version, remote,
/// tls` (`true` numa ligação HTTPS).
/// `body` é a string do corpo quando é UTF-8 válido (`bytes` é `nil`); um corpo binário vem em
/// `bytes` (lista de inteiros 0..=255) e `body` é `nil` — nunca uma conversão com perdas. Com
/// `opts.raw` vem em `raw` (`bytes`). O corpo sai do pedido, sem ser copiado.
fn request_value(r: &mut ServerRequest, peer: &str, tls: bool, raw: bool) -> Value {
    let mut headers: Vec<(String, Value)> = Vec::new();
    for (k, _) in &r.headers {
        if !headers.iter().any(|(h, _)| h == k) {
            headers.push((k.clone(), s(r.header(k).unwrap_or_default())));
        }
    }
    let params: Vec<(String, Value)> = r.query_pairs().into_iter().map(|(k, v)| (k, s(v))).collect();
    let mut m = vec![
        ("method".into(), s(r.method.clone())),
        ("path".into(), s(r.path.clone())),
        ("query".into(), s(r.query.clone())),
        ("params".into(), map(params)),
        ("headers".into(), map(headers)),
    ];
    m.extend(crate::modules::body_entries(std::mem::take(&mut r.body), raw));
    m.extend([
        ("version".into(), s(r.version.clone())),
        ("remote".into(), s(peer)),
        ("tls".into(), Value::Bool(tls)),
    ]);
    map(m)
}

type Parts = (u16, Vec<(String, String)>, Vec<u8>);

const RESP_SHAPE: &str = "a string or a map {status, headers, body | bytes}";

/// A resposta do handler → `(estado, cabeçalhos, corpo)`. Estrito de propósito: uma chave
/// desconhecida (`stauts`) ou um tipo errado é um erro com causa, nunca um 200 silencioso.
fn response_parts(v: &Value) -> Result<Parts, String> {
    let text_ct = || ("Content-Type".to_string(), "text/plain; charset=utf-8".to_string());
    let m = match v {
        Value::Result(true, inner) => return response_parts(inner),
        Value::Result(false, e) => return Err(format!("uncaught Err({})", crate::value::display(e))),
        Value::Str(t) => return Ok((200, vec![text_ct()], t.as_bytes().to_vec())),
        Value::Map(m) => m.borrow(),
        Value::Nil => return Err(format!("handler returned nil (forgot a `return`?); it must return {RESP_SHAPE}")),
        other => return Err(format!("handler returned {}; it must return {RESP_SHAPE}", type_name(other))),
    };
    let mut status = 200u16;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body: Option<(Vec<u8>, &'static str)> = None;
    let mut bytes: Option<Vec<u8>> = None;
    for (k, val) in m.iter() {
        match k.as_str() {
            "status" => match val {
                Value::Int(n) if (200..=599).contains(n) => status = *n as u16,
                _ => return Err(format!("response status must be an integer in 200..=599, got {}", crate::value::display(val))),
            },
            "headers" => {
                let Value::Map(hm) = val else {
                    return Err(format!("response headers must be a map of strings, got {}", type_name(val)));
                };
                for (hk, hv) in hm.borrow().iter() {
                    let hv = match hv {
                        Value::Str(t) => (**t).clone(),
                        Value::Int(_) | Value::Float(_) | Value::Num(..) | Value::Bool(_) => crate::value::display(hv),
                        other => return Err(format!("response header `{hk}` must be a string, got {}", type_name(other))),
                    };
                    hs::check_response_header(hk, &hv)?;
                    headers.push((hk.clone(), hv));
                }
            }
            "body" => match val {
                Value::Nil => {}
                Value::Str(t) => body = Some((t.as_bytes().to_vec(), "text/plain; charset=utf-8")),
                Value::Bytes(b) => body = Some((b.to_vec(), "application/octet-stream")),
                other => {
                    let j = crate::modules::value_to_json_text(other)?;
                    body = Some((ayize_stdlib::json::to_string(&j).into_bytes(), "application/json"));
                }
            },
            "bytes" => match val {
                Value::Nil => {}
                Value::Bytes(b) => bytes = Some(b.to_vec()),
                Value::List(xs) => {
                    let mut out = Vec::with_capacity(xs.borrow().len());
                    for b in xs.borrow().iter() {
                        match b {
                            Value::Int(n) if (0..=255).contains(n) => out.push(*n as u8),
                            Value::Num(ayize_parser::num::NumKind::U8, n) => out.push(*n as u8),
                            _ => return Err(format!("response bytes must be integers 0..=255, got {}", crate::value::display(b))),
                        }
                    }
                    bytes = Some(out);
                }
                other => return Err(format!("response bytes must be bytes or a list of integers, got {}", type_name(other))),
            },
            other => {
                return Err(format!(
                    "unknown response key `{other}` (valid: status, headers, body, bytes — to send JSON, put it in `body`)"
                ))
            }
        }
    }
    let has_ct = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let (payload, ct) = match (body, bytes) {
        (Some(_), Some(_)) => return Err("a response cannot have both `body` and `bytes`".to_string()),
        (Some((b, ct)), None) => (b, ct),
        (None, Some(b)) => (b, "application/octet-stream"),
        (None, None) => (Vec::new(), "text/plain; charset=utf-8"),
    };
    if !has_ct {
        headers.insert(0, ("Content-Type".to_string(), ct.to_string()));
    }
    Ok((status, headers, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn nativo(_args: &[Value]) -> Result<Value, String> {
        Ok(map(vec![("status".into(), Value::Int(202)), ("body".into(), s("nativo"))]))
    }

    #[test]
    fn corpo_json_com_infinito_e_erro_e_nao_null() {
        let resposta = |x: f64| response_parts(&map(vec![("body".into(), map(vec![("x".into(), Value::Float(x))]))]));
        let e = resposta(f64::INFINITY).err().unwrap();
        assert!(e.starts_with("E0535: inf cannot be serialized to JSON"), "{e}");
        assert_eq!(resposta(1.5).unwrap().2, br#"{"x":1.5}"#);
    }

    /// Handler NATIVO (o de um programa compilado) e fora do escalonador: o modo de uma
    /// ligação de cada vez, que FECHA depois de cada resposta (sem keep-alive).
    #[test]
    fn modo_sequencial_com_handler_nativo_fecha_cada_ligacao() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        let a = addr.to_string();
        std::thread::spawn(move || {
            let _ = serve(&[s(a), Value::NativeFn(nativo)]);
        });
        let mut c = None;
        for _ in 0..100 {
            if let Ok(x) = TcpStream::connect(addr) {
                c = Some(x);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut c = c.expect("o servidor não arrancou");
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"GET /x HTTP/1.1\r\nHost: t\r\n\r\n").unwrap(); // pede keep-alive (1.1)
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap(); // só acaba porque o servidor fecha
        assert!(out.starts_with("HTTP/1.1 202 Accepted\r\n"), "{out}");
        assert!(out.contains("Connection: close\r\n") && out.ends_with("nativo"), "{out}");
    }

    fn tls_fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ayize-stdlib/testdata/tls").join(name);
        p.to_string_lossy().replace('\\', "/") // vai para uma string da Ayize, onde `\` é um escape
    }

    /// Uma resposta muito maior do que o buffer do socket, com um cliente que só começa a ler
    /// depois de o buffer encher: a escrita imediata (`try_write_now`) escreve uma parte e o
    /// resto segue pelo caminho bloqueante fora do token. A resposta tem de chegar inteira, e a
    /// ligação tem de continuar a servir (o socket volta a modo bloqueante).
    #[test]
    fn resposta_maior_que_o_buffer_chega_inteira() {
        let addr = porta_livre();
        let src = format!(
            "import http\n\
             fn app(req) {{ if req[\"path\"] == \"/grande\" {{ return \"x\".repeat(8388608) }}  return \"ok\" }}\n\
             fn main() {{ http.serve(\"{addr}\", app, {{\"max_body\": 16}})? }}"
        );
        std::thread::spawn(move || {
            let _ = crate::conc::run_program(&src, None);
        });
        let mut c = loop {
            match TcpStream::connect(addr) {
                Ok(c) => break c,
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        c.write_all(b"GET /grande HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(300)); // deixa o buffer do socket encher
        let r = ler_resposta(&mut c);
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"), "{}", &r[..r.len().min(200)]);
        let body = &r[r.find("\r\n\r\n").unwrap() + 4..];
        assert_eq!(body.len(), 8_388_608);
        assert!(body.bytes().all(|b| b == b'x'));
        c.write_all(b"GET /pequeno HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let r2 = ler_resposta(&mut c);
        assert!(r2.starts_with("HTTP/1.1 200 OK\r\n") && r2.ends_with("\r\n\r\nok"), "{r2}");
    }

    fn porta_livre() -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    }

    /// Cliente rustls que só confia na CA de teste, para `localhost`.
    #[allow(deprecated)] // o `ring` sem pós-quântico: a mesma escolha consciente do `ayize-stdlib/src/tls.rs`.
    fn cliente_tls(addr: std::net::SocketAddr) -> rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
        use rustls::pki_types::pem::PemObject;
        let mut roots = rustls::RootCertStore::empty();
        let ca = std::fs::read(tls_fixture("ca.pem")).unwrap();
        for c in rustls::pki_types::CertificateDer::pem_slice_iter(&ca) {
            roots.add(c.unwrap()).unwrap();
        }
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let conn = rustls::ClientConnection::new(std::sync::Arc::new(cfg), name).unwrap();
        let mut tcp = None;
        for _ in 0..200 {
            if let Ok(t) = TcpStream::connect(addr) {
                tcp = Some(t);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let tcp = tcp.expect("o servidor TLS não arrancou");
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        rustls::StreamOwned::new(conn, tcp)
    }

    /// Lê uma resposta inteira (cabeçalhos + Content-Length) de um stream.
    fn ler_resposta(s: &mut impl Read) -> String {
        let mut acc = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if let Some(end) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&acc[..end]).to_string();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                    .unwrap_or(0);
                if acc.len() >= end + 4 + len {
                    return String::from_utf8_lossy(&acc[..end + 4 + len]).to_string();
                }
            }
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "a ligação fechou a meio: {}", String::from_utf8_lossy(&acc));
            acc.extend_from_slice(&buf[..n]);
        }
    }

    /// Um programa `.az` real a servir HTTPS no escalonador (modo concorrente): dois pedidos na
    /// MESMA ligação TLS (keep-alive), e o handler vê `req["tls"] == true`.
    #[test]
    fn https_concorrente_com_keep_alive() {
        let addr = porta_livre();
        let src = format!(
            "import http\n\
             fn app(req) {{ return {{\"body\": {{\"tls\": req[\"tls\"], \"p\": req[\"path\"]}}}} }}\n\
             fn main() {{ http.serve(\"{addr}\", app, {{\"tls\": {{\"cert\": \"{}\", \"key\": \"{}\"}}}})? }}",
            tls_fixture("server-chain.pem"),
            tls_fixture("server.key"),
        );
        std::thread::spawn(move || {
            let _ = crate::conc::run_program(&src, None);
        });
        let mut c = cliente_tls(addr);
        c.write_all(b"GET /um HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let r1 = ler_resposta(&mut c);
        c.write_all(b"GET /dois HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let r2 = ler_resposta(&mut c);
        assert!(r1.starts_with("HTTP/1.1 200 OK\r\n") && r1.contains("Connection: keep-alive"), "{r1}");
        assert!(r1.ends_with(r#"{"tls":true,"p":"/um"}"#), "{r1}");
        assert!(r2.contains("Connection: close") && r2.ends_with(r#"{"tls":true,"p":"/dois"}"#), "{r2}");
    }

    /// Erros de configuração TLS: um `Err` com a causa ANTES de servir (o `serve` volta).
    #[test]
    fn tls_mal_configurado_e_err_com_causa() {
        let corre = |tls: &str| -> String {
            let src = format!(
                "import http\nfn app(req) {{ return \"x\" }}\nfn main() {{ return http.serve(\"127.0.0.1:0\", app, {{\"tls\": {tls}}}) }}"
            );
            match crate::conc::run_program(&src, None) {
                Ok(v) => crate::value::display(&v),
                Err(e) => e,
            }
        };
        let cert = tls_fixture("server.pem");
        let key = tls_fixture("server.key");
        let outra = tls_fixture("other.key");
        let e = corre(&format!("{{\"cert\": \"{cert}\", \"key\": \"{outra}\"}}"));
        assert!(e.contains("does not match the certificate"), "{e}");
        let e = corre(&format!("{{\"cert\": \"/nao/existe.pem\", \"key\": \"{key}\"}}"));
        assert!(e.contains("cannot read TLS certificate `/nao/existe.pem`"), "{e}");
        let e = corre(&format!("{{\"cert\": \"{cert}\"}}"));
        assert!(e.contains("both `cert` and `key` are required"), "{e}");
        let e = corre(&format!("{{\"cert\": \"{cert}\", \"key\": \"{key}\", \"senha\": \"x\"}}"));
        assert!(e.contains("unknown opts.tls key `senha`"), "{e}");
    }

    #[test]
    fn resposta_estrita() {
        let r = |pairs: Vec<(&str, Value)>| response_parts(&map(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()));
        assert!(r(vec![("stauts", Value::Int(200))]).unwrap_err().contains("unknown response key `stauts`"));
        assert!(r(vec![("status", Value::Int(99))]).is_err());
        assert!(r(vec![("body", s("a")), ("bytes", Value::list(vec![]))]).is_err());
        let hdr = map(vec![("X-A".into(), s("1\r\nSet-Cookie: x"))]);
        assert!(r(vec![("headers", hdr)]).unwrap_err().contains("injection"));
        assert!(response_parts(&Value::Nil).unwrap_err().contains("nil"));
        let (st, h, b) = r(vec![("body", map(vec![("ok".into(), Value::Bool(true))]))]).unwrap();
        assert_eq!((st, b.as_slice()), (200, b"{\"ok\":true}".as_slice()));
        assert_eq!(h[0], ("Content-Type".to_string(), "application/json".to_string()));
    }
}
