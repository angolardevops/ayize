//! `ayize debug --dap`: um adaptador do Debug Adapter Protocol sobre stdio.
//!
//! O editor (VSCode, Antigravity) lança este processo e fala DAP no stdin/stdout. O
//! motor (quando parar, pilha, variáveis) é o [`ayize_interp::debug`]; aqui fica só o
//! protocolo: as mensagens `Content-Length` + JSON, e a ponte entre a thread que lê
//! o stdin e a tarefa parada.
//!
//! O stdout do processo é o CANAL do protocolo, por isso o programa depurado não pode
//! escrever nele: antes de correr, os descritores 0/1/2 são trocados — o programa lê
//! um stdin vazio, e o que escreve no stdout/stderr chega ao editor como eventos
//! `output`. Isto usa `dup`/`dup2`/`pipe` do POSIX: o modo `--dap` existe em macOS e
//! Linux (no Windows recusa, com a explicação).
//!
//! Threads: a que lê o stdin responde já ao que não depende do estado parado
//! (`setBreakpoints`, `threads`, `pause`, `disconnect`); os pedidos sobre a pausa
//! (`stackTrace`, `scopes`, `variables`, `evaluate`, `continue`/`next`/`stepIn`/
//! `stepOut`) vão por um canal para a tarefa parada, que é quem tem os `Rc` do estado.

#![cfg_attr(not(unix), allow(dead_code))]

use ayize_interp::debug::{self, Controller, PausedCtx, Resume, StopReason};
use ayize_stdlib::json::{self, Json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

/// Tamanho máximo de uma mensagem DAP (um cliente avariado não aloca gigabytes).
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

// ── JSON: pequenos construtores ──

fn obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}
fn s(x: impl Into<String>) -> Json {
    Json::Str(x.into())
}
fn int(x: i64) -> Json {
    Json::Int(x)
}
fn get_i64(v: &Json, path: &[&str]) -> Option<i64> {
    let mut cur = v;
    for k in path {
        cur = cur.get(k)?;
    }
    match cur {
        Json::Int(n) => Some(*n),
        Json::Num(f) if f.fract() == 0.0 => Some(*f as i64),
        _ => None,
    }
}
fn get_str<'a>(v: &'a Json, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for k in path {
        cur = cur.get(k)?;
    }
    match cur {
        Json::Str(x) => Some(x),
        _ => None,
    }
}
fn get_bool(v: &Json, path: &[&str]) -> bool {
    let mut cur = v;
    for k in path {
        match cur.get(k) {
            Some(x) => cur = x,
            None => return false,
        }
    }
    matches!(cur, Json::Bool(true))
}

// ── o canal de saída ──

/// O escritor do protocolo (o stdout ORIGINAL, guardado antes do redireccionamento).
struct Out {
    w: Mutex<Box<dyn Write + Send>>,
    seq: AtomicI64,
}

impl Out {
    fn send(&self, mut msg: Vec<(&str, Json)>) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        msg.insert(0, ("seq", int(seq)));
        let body = json::to_string(&obj(msg));
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        // Um editor que fechou o canal: não há a quem reportar; o `disconnect` trata do fim.
        let _ = write!(w, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = w.flush();
    }
    fn event(&self, name: &str, body: Json) {
        self.send(vec![("type", s("event")), ("event", s(name)), ("body", body)]);
    }
    fn respond(&self, req: &Request, body: Json) {
        self.send(vec![
            ("type", s("response")),
            ("request_seq", int(req.seq)),
            ("success", Json::Bool(true)),
            ("command", s(&req.command)),
            ("body", body),
        ]);
    }
    fn fail(&self, req: &Request, message: &str) {
        self.send(vec![
            ("type", s("response")),
            ("request_seq", int(req.seq)),
            ("success", Json::Bool(false)),
            ("command", s(&req.command)),
            ("message", s(message)),
        ]);
    }
}

#[derive(Debug, Clone)]
struct Request {
    seq: i64,
    command: String,
    args: Json,
}

/// Lê uma mensagem `Content-Length: N\r\n\r\n<json>`. `Ok(None)` no fim do stream.
fn read_message(r: &mut impl BufRead) -> Result<Option<Json>, String> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            let n: usize = v.trim().parse().map_err(|_| format!("bad Content-Length `{}`", v.trim()))?;
            if n > MAX_MESSAGE {
                return Err(format!("message too large ({n} bytes; limit {MAX_MESSAGE})"));
            }
            len = Some(n);
        }
    }
    let n = len.unwrap_or(0);
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).map_err(|e| e.to_string())?;
    let text = String::from_utf8(buf).map_err(|_| "message is not UTF-8".to_string())?;
    json::parse(&text).map(Some)
}

fn to_request(m: &Json) -> Option<Request> {
    if get_str(m, &["type"]) != Some("request") {
        return None;
    }
    Some(Request {
        seq: get_i64(m, &["seq"]).unwrap_or(0),
        command: get_str(m, &["command"]).unwrap_or("").to_string(),
        args: m.get("arguments").cloned().unwrap_or(Json::Object(Vec::new())),
    })
}

// ── a sessão ──

enum MainMsg {
    Launch { program: String, stop_on_entry: bool },
    ConfigurationDone,
    /// O stdin acabou antes do `launch`: não há sessão.
    Gone,
}

struct Session {
    out: Arc<Out>,
    controller: OnceLock<Arc<Controller>>,
    /// Breakpoints pedidos antes do `launch` (o motor ainda não estava ligado).
    pending_bps: Mutex<HashMap<String, Vec<u32>>>,
    /// Pedidos sobre a pausa, consumidos pela tarefa parada.
    paused_rx: Mutex<Receiver<Request>>,
}

/// Id de frame DAP: `tarefa * STRIDE + índice + 1` (o índice a partir do mais interno).
const STRIDE: i64 = 1 << 20;

impl debug::Host for Session {
    fn stopped(&self, reason: StopReason, task: usize, ctx: &mut PausedCtx) -> Resume {
        self.out.event(
            "stopped",
            obj(vec![
                ("reason", s(reason.as_str())),
                ("threadId", int(task as i64 + 1)),
                ("allThreadsStopped", Json::Bool(true)),
            ]),
        );
        let rx = self.paused_rx.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let Ok(req) = rx.recv() else { return Resume::Continue };
            match req.command.as_str() {
                "continue" => {
                    self.out.respond(&req, obj(vec![("allThreadsContinued", Json::Bool(true))]));
                    return Resume::Continue;
                }
                "next" => {
                    self.out.respond(&req, obj(vec![]));
                    return Resume::StepOver;
                }
                "stepIn" => {
                    self.out.respond(&req, obj(vec![]));
                    return Resume::StepIn;
                }
                "stepOut" => {
                    self.out.respond(&req, obj(vec![]));
                    return Resume::StepOut;
                }
                "stackTrace" => {
                    let thread = get_i64(&req.args, &["threadId"]).unwrap_or(1) - 1;
                    let frames = if thread == task as i64 {
                        ctx.stack()
                    } else {
                        self.controller.get().map(|c| c.stack_of(thread.max(0) as usize)).unwrap_or_default()
                    };
                    let list: Vec<Json> = frames
                        .iter()
                        .enumerate()
                        .map(|(i, f)| {
                            let base = std::path::Path::new(&f.file)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| f.file.clone());
                            obj(vec![
                                ("id", int(thread * STRIDE + i as i64 + 1)),
                                ("name", s(&f.name)),
                                ("source", obj(vec![("name", s(base)), ("path", s(&f.file))])),
                                ("line", int(f.line as i64)),
                                ("column", int(1)),
                            ])
                        })
                        .collect();
                    let total = list.len() as i64;
                    self.out.respond(&req, obj(vec![("stackFrames", Json::Array(list)), ("totalFrames", int(total))]));
                }
                "scopes" => {
                    let id = get_i64(&req.args, &["frameId"]).unwrap_or(1);
                    let scopes = if id / STRIDE == task as i64 {
                        let r = ctx.locals_ref(((id % STRIDE) - 1).max(0) as usize);
                        vec![obj(vec![
                            ("name", s("Locals")),
                            ("presentationHint", s("locals")),
                            ("variablesReference", int(r as i64)),
                            ("expensive", Json::Bool(false)),
                        ])]
                    } else {
                        // Outra tarefa: a pilha vê-se, as variáveis não (envs de outra thread).
                        Vec::new()
                    };
                    self.out.respond(&req, obj(vec![("scopes", Json::Array(scopes))]));
                }
                "variables" => {
                    let r = get_i64(&req.args, &["variablesReference"]).unwrap_or(0).max(0) as usize;
                    let vars: Vec<Json> = ctx
                        .variables(r)
                        .into_iter()
                        .map(|(v, child)| {
                            obj(vec![
                                ("name", s(v.name)),
                                ("value", s(v.value)),
                                ("type", s(v.ty)),
                                ("variablesReference", int(child as i64)),
                            ])
                        })
                        .collect();
                    self.out.respond(&req, obj(vec![("variables", Json::Array(vars))]));
                }
                "evaluate" => {
                    let expr = get_str(&req.args, &["expression"]).unwrap_or("");
                    let id = get_i64(&req.args, &["frameId"]).unwrap_or(task as i64 * STRIDE + 1);
                    if id / STRIDE != task as i64 {
                        self.out.fail(&req, "expressions evaluate only in the stopped task");
                        continue;
                    }
                    match ctx.evaluate(expr, ((id % STRIDE) - 1).max(0) as usize) {
                        Ok((v, child)) => self.out.respond(
                            &req,
                            obj(vec![
                                ("result", s(v.value)),
                                ("type", s(v.ty)),
                                ("variablesReference", int(child as i64)),
                            ]),
                        ),
                        Err(e) => self.out.fail(&req, &e),
                    }
                }
                other => self.out.fail(&req, &format!("`{other}` is not supported while stopped")),
            }
        }
    }
}

/// A thread que lê o stdin do protocolo.
fn reader_loop(
    mut input: impl BufRead,
    sess: Arc<Session>,
    main_tx: Sender<MainMsg>,
    paused_tx: Sender<Request>,
) {
    loop {
        let msg = match read_message(&mut input) {
            Ok(Some(m)) => m,
            Ok(None) => {
                // O editor fechou o canal: sem sessão, termina o processo.
                let _ = main_tx.send(MainMsg::Gone);
                if sess.controller.get().is_some() {
                    std::process::exit(0);
                }
                return;
            }
            Err(e) => {
                sess.out.event("output", obj(vec![("category", s("stderr")), ("output", s(format!("ayize debug: {e}\n")))]));
                continue;
            }
        };
        let Some(req) = to_request(&msg) else { continue };
        match req.command.as_str() {
            "initialize" => {
                sess.out.respond(
                    &req,
                    obj(vec![
                        ("supportsConfigurationDoneRequest", Json::Bool(true)),
                        ("supportsEvaluateForHovers", Json::Bool(true)),
                        ("supportsTerminateRequest", Json::Bool(true)),
                    ]),
                );
                sess.out.event("initialized", obj(vec![]));
            }
            "launch" => {
                let Some(program) = get_str(&req.args, &["program"]).map(str::to_string) else {
                    sess.out.fail(&req, "launch needs `program` (the .az file to debug)");
                    continue;
                };
                let stop_on_entry = get_bool(&req.args, &["stopOnEntry"]);
                sess.out.respond(&req, obj(vec![]));
                let _ = main_tx.send(MainMsg::Launch { program, stop_on_entry });
            }
            "configurationDone" => {
                sess.out.respond(&req, obj(vec![]));
                let _ = main_tx.send(MainMsg::ConfigurationDone);
            }
            "setBreakpoints" => {
                let path = get_str(&req.args, &["source", "path"]).unwrap_or("").to_string();
                let lines: Vec<u32> = match req.args.get("breakpoints") {
                    Some(Json::Array(bs)) => bs.iter().filter_map(|b| get_i64(b, &["line"])).map(|l| l.max(0) as u32).collect(),
                    _ => Vec::new(),
                };
                match sess.controller.get() {
                    Some(c) => c.set_breakpoints(&path, &lines),
                    None => {
                        sess.pending_bps.lock().unwrap_or_else(|e| e.into_inner()).insert(path, lines.clone());
                    }
                }
                let bps: Vec<Json> = lines
                    .iter()
                    .map(|l| obj(vec![("verified", Json::Bool(true)), ("line", int(*l as i64))]))
                    .collect();
                sess.out.respond(&req, obj(vec![("breakpoints", Json::Array(bps))]));
            }
            "setExceptionBreakpoints" => sess.out.respond(&req, obj(vec![("breakpoints", Json::Array(Vec::new()))])),
            "threads" => {
                let mut threads: Vec<Json> = sess
                    .controller
                    .get()
                    .map(|c| c.threads())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| obj(vec![("id", int(t.id as i64 + 1)), ("name", s(format!("{} (task {})", t.name, t.id)))]))
                    .collect();
                if threads.is_empty() {
                    threads.push(obj(vec![("id", int(1)), ("name", s("main (task 0)"))]));
                }
                sess.out.respond(&req, obj(vec![("threads", Json::Array(threads))]));
            }
            "pause" => {
                if let Some(c) = sess.controller.get() {
                    c.request_pause();
                }
                sess.out.respond(&req, obj(vec![]));
            }
            "disconnect" | "terminate" => {
                sess.out.respond(&req, obj(vec![]));
                sess.out.event("terminated", obj(vec![]));
                std::process::exit(0);
            }
            "stackTrace" | "scopes" | "variables" | "evaluate" | "continue" | "next" | "stepIn" | "stepOut" => {
                if sess.controller.get().is_some_and(|c| c.is_stopped()) {
                    let _ = paused_tx.send(req);
                } else if req.command == "continue" {
                    sess.out.respond(&req, obj(vec![("allThreadsContinued", Json::Bool(true))]));
                } else {
                    sess.out.fail(&req, "the program is running (not stopped)");
                }
            }
            other => sess.out.fail(&req, &format!("unsupported request `{other}`")),
        }
    }
}

// ── stdio do programa (POSIX) ──

#[cfg(unix)]
mod stdio {
    use std::fs::File;
    use std::os::fd::FromRawFd;
    use std::os::raw::c_int;

    extern "C" {
        fn dup(fd: c_int) -> c_int;
        fn dup2(src: c_int, dst: c_int) -> c_int;
        fn pipe(fds: *mut c_int) -> c_int;
        fn close(fd: c_int) -> c_int;
    }

    fn check(r: c_int, what: &str) -> Result<c_int, String> {
        if r < 0 {
            Err(format!("{what} failed: {}", std::io::Error::last_os_error()))
        } else {
            Ok(r)
        }
    }

    /// Os descritores do protocolo e as pontas de leitura do stdout/stderr do programa.
    pub struct Redirected {
        pub proto_in: File,
        pub proto_out: File,
        pub prog_out: File,
        pub prog_err: File,
    }

    /// Guarda o stdin/stdout originais para o protocolo e liga 0 a `/dev/null` e 1/2 a
    /// pipes (lidos por quem chama e entregues como eventos `output`).
    pub fn redirect() -> Result<Redirected, String> {
        let null = File::options()
            .read(true)
            .write(true)
            .open("/dev/null")
            .map_err(|e| format!("cannot open /dev/null: {e}"))?;
        // SAFETY: só chamadas POSIX sobre descritores deste processo; cada fd devolvido é
        // verificado (`check`) e embrulhado UMA vez num `File`, que passa a ser o dono.
        unsafe {
            use std::os::fd::AsRawFd;
            let proto_in = check(dup(0), "dup(stdin)")?;
            let proto_out = check(dup(1), "dup(stdout)")?;
            let mut o = [0 as c_int; 2];
            let mut e = [0 as c_int; 2];
            check(pipe(o.as_mut_ptr()), "pipe")?;
            check(pipe(e.as_mut_ptr()), "pipe")?;
            check(dup2(null.as_raw_fd(), 0), "dup2(stdin)")?;
            check(dup2(o[1], 1), "dup2(stdout)")?;
            check(dup2(e[1], 2), "dup2(stderr)")?;
            close(o[1]);
            close(e[1]);
            Ok(Redirected {
                proto_in: File::from_raw_fd(proto_in),
                proto_out: File::from_raw_fd(proto_out),
                prog_out: File::from_raw_fd(o[0]),
                prog_err: File::from_raw_fd(e[0]),
            })
        }
    }

    /// Fecha as pontas de escrita (1 e 2 passam a `/dev/null`): os leitores recebem EOF
    /// depois de entregar tudo o que o programa escreveu.
    pub fn release() {
        if let Ok(null) = File::options().write(true).open("/dev/null") {
            use std::os::fd::AsRawFd;
            // SAFETY: dup2 sobre descritores deste processo; `null` vive até ao fim do bloco.
            unsafe {
                dup2(null.as_raw_fd(), 1);
                dup2(null.as_raw_fd(), 2);
            }
        }
    }
}

/// Encaminha o que o programa escreve num pipe como eventos `output`.
fn pump(src: impl Read + Send + 'static, out: Arc<Out>, category: &'static str) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut r = BufReader::new(src);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => return,
                Ok(_) => out.event(
                    "output",
                    obj(vec![("category", s(category)), ("output", s(String::from_utf8_lossy(&buf)))]),
                ),
            }
        }
    })
}

#[cfg(not(unix))]
pub fn cmd_debug_dap(_run: fn(&str) -> ExitCode) -> ExitCode {
    eprintln!("ayize debug --dap: available on macOS and Linux for now (it needs POSIX dup/pipe to keep the program's output off the protocol channel)");
    ExitCode::FAILURE
}

#[cfg(unix)]
pub fn cmd_debug_dap(run: fn(&str) -> ExitCode) -> ExitCode {
    let io = match stdio::redirect() {
        Ok(io) => io,
        Err(e) => {
            eprintln!("ayize debug --dap: {e}");
            return ExitCode::FAILURE;
        }
    };
    let out = Arc::new(Out { w: Mutex::new(Box::new(io.proto_out)), seq: AtomicI64::new(1) });
    let (main_tx, main_rx) = channel::<MainMsg>();
    let (paused_tx, paused_rx) = channel::<Request>();
    let sess = Arc::new(Session {
        out: out.clone(),
        controller: OnceLock::new(),
        pending_bps: Mutex::new(HashMap::new()),
        paused_rx: Mutex::new(paused_rx),
    });
    let pumps = [pump(io.prog_out, out.clone(), "stdout"), pump(io.prog_err, out.clone(), "stderr")];
    {
        let sess = sess.clone();
        let input = BufReader::new(io.proto_in);
        std::thread::spawn(move || reader_loop(input, sess, main_tx, paused_tx));
    }

    // Espera pelo `launch` e pelo `configurationDone` (os breakpoints vêm entre eles).
    let (mut launch, mut configured) = (None, false);
    while launch.is_none() || !configured {
        match main_rx.recv() {
            Ok(MainMsg::Launch { program, stop_on_entry }) => launch = Some((program, stop_on_entry)),
            Ok(MainMsg::ConfigurationDone) => configured = true,
            Ok(MainMsg::Gone) | Err(_) => return ExitCode::SUCCESS,
        }
    }
    let Some((program, stop_on_entry)) = launch else { return ExitCode::FAILURE };

    debug::set_entry_file(&program);
    let host: Arc<dyn debug::Host> = sess.clone();
    let ctl = match debug::enable(host, stop_on_entry) {
        Ok(c) => c,
        Err(e) => {
            out.event("output", obj(vec![("category", s("stderr")), ("output", s(format!("{e}\n")))]));
            return ExitCode::FAILURE;
        }
    };
    for (file, lines) in sess.pending_bps.lock().unwrap_or_else(|e| e.into_inner()).drain() {
        ctl.set_breakpoints(&file, &lines);
    }
    let _ = sess.controller.set(ctl);

    let code = run(&program);
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    stdio::release();
    for p in pumps {
        let _ = p.join();
    }
    let exit = if code == ExitCode::SUCCESS { 0 } else { 1 };
    out.event("exited", obj(vec![("exitCode", int(exit))]));
    out.event("terminated", obj(vec![]));
    // O editor responde com `disconnect` (a thread de leitura termina o processo); se
    // não o fizer, não fica pendurado para sempre.
    let _ = main_rx.recv_timeout(std::time::Duration::from_secs(5));
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_mensagens_com_content_length() {
        let raw = b"Content-Length: 26\r\n\r\n{\"type\":\"request\",\"seq\":1}Content-Length: 2\r\n\r\n{}";
        let mut r = BufReader::new(&raw[..]);
        let m = read_message(&mut r).unwrap().unwrap();
        assert_eq!(get_str(&m, &["type"]), Some("request"));
        assert_eq!(get_i64(&m, &["seq"]), Some(1));
        assert_eq!(read_message(&mut r).unwrap(), Some(Json::Object(Vec::new())));
        assert_eq!(read_message(&mut r).unwrap(), None);
    }

    #[test]
    fn recusa_mensagem_gigante() {
        let raw = b"Content-Length: 999999999999\r\n\r\n";
        let e = read_message(&mut BufReader::new(&raw[..])).unwrap_err();
        assert!(e.contains("too large"), "{e}");
    }
}
