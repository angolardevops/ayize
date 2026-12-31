//! `ayize debug --dap` de ponta a ponta: um cliente DAP mínimo fala com o binário
//! real pelo stdio — breakpoints (no ficheiro e num módulo importado), pilha, locals,
//! valores expansíveis, `evaluate`, `next`/`stepOut`, tarefas `spawn` como threads, e
//! o stdout do programa a chegar como eventos `output` (nunca no canal do protocolo).
#![cfg(unix)]

use ayize_stdlib::json::{self, Json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Json>,
    seq: i64,
    output: String,
}

fn field<'a>(v: &'a Json, path: &[&str]) -> &'a Json {
    let mut cur = v;
    for k in path {
        cur = cur.get(k).unwrap_or_else(|| panic!("falta `{k}` em {}", json::to_string(v)));
    }
    cur
}
fn text(v: &Json, path: &[&str]) -> String {
    match field(v, path) {
        Json::Str(s) => s.clone(),
        other => json::to_string(other),
    }
}
fn num(v: &Json, path: &[&str]) -> i64 {
    match field(v, path) {
        Json::Int(n) => *n,
        other => panic!("não é inteiro: {}", json::to_string(other)),
    }
}
fn items<'a>(v: &'a Json, path: &[&str]) -> &'a [Json] {
    match field(v, path) {
        Json::Array(xs) => xs,
        other => panic!("não é lista: {}", json::to_string(other)),
    }
}

impl Client {
    fn start() -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .args(["debug", "--dap"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("arranca ayize debug --dap");
        let stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || loop {
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if out.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let n = line.strip_prefix("Content-Length:").expect("só cabeçalhos DAP no stdout");
                len = n.trim().parse().unwrap();
            }
            let mut buf = vec![0; len];
            out.read_exact(&mut buf).unwrap();
            let v = json::parse(std::str::from_utf8(&buf).unwrap()).expect("JSON válido no canal");
            if tx.send(v).is_err() {
                return;
            }
        });
        Client { child, stdin, rx, seq: 0, output: String::new() }
    }

    fn send(&mut self, command: &str, args: &str) -> i64 {
        self.seq += 1;
        let body = format!(r#"{{"seq":{},"type":"request","command":"{command}","arguments":{args}}}"#, self.seq);
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.stdin.flush().unwrap();
        self.seq
    }

    fn next_msg(&mut self) -> Json {
        let m = self.rx.recv_timeout(Duration::from_secs(20)).expect("mensagem DAP dentro do prazo");
        if text(&m, &["type"]) == "event" && text(&m, &["event"]) == "output" {
            self.output.push_str(&text(&m, &["body", "output"]));
        }
        m
    }

    fn request(&mut self, command: &str, args: &str) -> Json {
        let s = self.send(command, args);
        loop {
            let m = self.next_msg();
            if text(&m, &["type"]) == "response" && num(&m, &["request_seq"]) == s {
                assert_eq!(field(&m, &["success"]), &Json::Bool(true), "{command} falhou: {}", json::to_string(&m));
                return m.get("body").cloned().unwrap_or(Json::Null);
            }
        }
    }

    fn event(&mut self, name: &str) -> Json {
        loop {
            let m = self.next_msg();
            if text(&m, &["type"]) == "event" && text(&m, &["event"]) == name {
                return m.get("body").cloned().unwrap_or(Json::Null);
            }
        }
    }

    /// `(nome, linha)` de cada frame da thread, do mais interno para fora.
    fn stack(&mut self, thread: i64) -> Vec<(String, i64, i64)> {
        let b = self.request("stackTrace", &format!(r#"{{"threadId":{thread}}}"#));
        items(&b, &["stackFrames"])
            .iter()
            .map(|f| (text(f, &["name"]), num(f, &["line"]), num(f, &["id"])))
            .collect()
    }

    fn locals(&mut self, frame_id: i64) -> Vec<(String, String, i64)> {
        let b = self.request("scopes", &format!(r#"{{"frameId":{frame_id}}}"#));
        let r = num(&items(&b, &["scopes"])[0], &["variablesReference"]);
        self.vars(r)
    }

    fn vars(&mut self, r: i64) -> Vec<(String, String, i64)> {
        let b = self.request("variables", &format!(r#"{{"variablesReference":{r}}}"#));
        items(&b, &["variables"])
            .iter()
            .map(|v| (text(v, &["name"]), text(v, &["value"]), num(v, &["variablesReference"])))
            .collect()
    }
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ayize-dap-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

#[test]
fn breakpoints_pilha_variaveis_e_steps() {
    let dir = tmpdir("basico");
    let prog = dir.join("prog.az");
    std::fs::write(dir.join("helper.az"), "fn tri(x: int) -> int {\n    let y = x * 3\n    return y\n}\n").unwrap();
    std::fs::write(
        &prog,
        "import helper\n\nstruct P { x: int, nome: string }\n\nfn dobro(n: int) -> int {\n    let r = n * 2\n    return r\n}\n\n\
         fn main() {\n    let xs = [1, 2, 3]\n    let p = P { x: 7, nome: \"ana\" }\n    print(\"antes\", xs)\n    \
         let d = dobro(p.x)\n    print(\"d =\", d)\n    let t = helper.tri(d)\n    print(\"t =\", t)\n}\n",
    )
    .unwrap();
    let (p, h) = (prog.display().to_string(), dir.join("helper.az").display().to_string());

    let mut c = Client::start();
    c.request("initialize", r#"{"adapterID":"ayize"}"#);
    c.event("initialized");
    c.request("launch", &format!(r#"{{"program":"{p}"}}"#));
    c.request("setBreakpoints", &format!(r#"{{"source":{{"path":"{p}"}},"breakpoints":[{{"line":6}}]}}"#));
    c.request("setBreakpoints", &format!(r#"{{"source":{{"path":"{h}"}},"breakpoints":[{{"line":2}}]}}"#));
    c.request("configurationDone", "{}");

    let st = c.event("stopped");
    assert_eq!(text(&st, &["reason"]), "breakpoint");
    let stack = c.stack(1);
    assert_eq!(stack.iter().map(|f| (f.0.as_str(), f.1)).collect::<Vec<_>>(), [("dobro", 6), ("main", 14)]);
    assert_eq!(c.locals(stack[0].2), [("n".to_string(), "7".to_string(), 0)]);
    let main_vars = c.locals(stack[1].2);
    let names: Vec<&str> = main_vars.iter().map(|v| v.0.as_str()).collect();
    assert_eq!(names, ["p", "xs"]);
    let p_ref = main_vars[0].2;
    assert!(p_ref > 0, "um struct é expansível");
    assert_eq!(
        c.vars(p_ref),
        [("nome".to_string(), "\"ana\"".to_string(), 0), ("x".to_string(), "7".to_string(), 0)]
    );
    let ev = c.request("evaluate", &format!(r#"{{"expression":"n + 100","frameId":{}}}"#, stack[0].2));
    assert_eq!(text(&ev, &["result"]), "107");

    c.request("next", r#"{"threadId":1}"#);
    assert_eq!(text(&c.event("stopped"), &["reason"]), "step");
    assert_eq!(c.stack(1)[0].1, 7);
    c.request("stepOut", r#"{"threadId":1}"#);
    c.event("stopped");
    let s = c.stack(1);
    assert_eq!((s[0].0.as_str(), s[0].1), ("main", 15));

    c.request("continue", r#"{"threadId":1}"#);
    assert_eq!(text(&c.event("stopped"), &["reason"]), "breakpoint");
    let s = c.stack(1);
    assert_eq!((s[0].0.as_str(), s[0].1), ("tri", 2), "breakpoint no módulo importado");
    c.request("continue", r#"{"threadId":1}"#);
    assert_eq!(num(&c.event("exited"), &["exitCode"]), 0);
    c.event("terminated");
    assert_eq!(c.output, "antes [1, 2, 3]\nd = 14\nt = 42\n", "o stdout do programa chega como `output`");
    c.request("disconnect", "{}");
    assert!(c.child.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tarefas_spawn_sao_threads_e_stop_on_entry() {
    let dir = tmpdir("tarefas");
    let prog = dir.join("conc.az");
    std::fs::write(
        &prog,
        "fn trabalhador(id: int, c: chan<int>) {\n    let v = id * 10\n    c <- v\n}\n\nfn main() {\n    let c = chan()\n    \
         spawn trabalhador(1, c)\n    let a = <- c\n    print(a)\n}\n",
    )
    .unwrap();
    let p = prog.display().to_string();
    let mut c = Client::start();
    c.request("initialize", "{}");
    c.request("launch", &format!(r#"{{"program":"{p}","stopOnEntry":true}}"#));
    c.request("setBreakpoints", &format!(r#"{{"source":{{"path":"{p}"}},"breakpoints":[{{"line":3}}]}}"#));
    c.request("configurationDone", "{}");

    let st = c.event("stopped");
    assert_eq!(text(&st, &["reason"]), "entry");
    assert_eq!(c.stack(1)[0].1, 7);
    c.request("continue", r#"{"threadId":1}"#);
    let st = c.event("stopped");
    assert_eq!(num(&st, &["threadId"]), 2, "a tarefa 1 é a thread 2");
    let threads = c.request("threads", "{}");
    let names: Vec<String> = items(&threads, &["threads"]).iter().map(|t| text(t, &["name"])).collect();
    assert_eq!(names, ["main (task 0)", "trabalhador (task 1)"]);
    // A pilha de main (parada no `<- c`) também se vê, mas sem variáveis.
    assert_eq!(c.stack(1)[0].1, 9);
    let s = c.stack(2);
    let locals = c.locals(s[0].2);
    assert!(locals.iter().any(|v| v.0 == "v" && v.1 == "10"), "{locals:?}");
    c.request("continue", r#"{"threadId":2}"#);
    assert_eq!(num(&c.event("exited"), &["exitCode"]), 0);
    assert_eq!(c.output, "10\n");
    c.request("disconnect", "{}");
    let _ = c.child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn erro_do_programa_vai_para_a_consola_e_sai_com_1() {
    let dir = tmpdir("erro");
    let prog = dir.join("erro.az");
    std::fs::write(&prog, "fn main() {\n    let x = 1 / 0\n    print(x)\n}\n").unwrap();
    let p = prog.display().to_string();
    let mut c = Client::start();
    c.request("initialize", "{}");
    c.request("launch", &format!(r#"{{"program":"{p}"}}"#));
    c.request("configurationDone", "{}");
    assert_eq!(num(&c.event("exited"), &["exitCode"]), 1);
    assert!(c.output.contains("division by zero") || c.output.contains("E05"), "{}", c.output);
    c.request("disconnect", "{}");
    let _ = c.child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn workers_paralelos_correm_sem_parar() {
    // `parallel.map` corre a função em OS-threads paralelas, fora do token: parar uma
    // partia o all-stop. Os breakpoints lá dentro não disparam; os de `main`, sim.
    let dir = tmpdir("paralelo");
    let prog = dir.join("par.az");
    std::fs::write(
        &prog,
        "import parallel\n\nfn quad(x: int) -> int {\n    let y = x * x\n    return y\n}\n\nfn main() {\n    \
         let r = parallel.map([1, 2, 3, 4], quad)\n    print(r)\n}\n",
    )
    .unwrap();
    let p = prog.display().to_string();
    let mut c = Client::start();
    c.request("initialize", "{}");
    c.request("launch", &format!(r#"{{"program":"{p}"}}"#));
    c.request("setBreakpoints", &format!(r#"{{"source":{{"path":"{p}"}},"breakpoints":[{{"line":4}},{{"line":10}}]}}"#));
    c.request("configurationDone", "{}");
    c.event("stopped");
    let s = c.stack(1);
    assert_eq!((s[0].0.as_str(), s[0].1), ("main", 10));
    c.request("continue", r#"{"threadId":1}"#);
    assert_eq!(num(&c.event("exited"), &["exitCode"]), 0);
    assert_eq!(c.output, "[1, 4, 9, 16]\n");
    c.request("disconnect", "{}");
    let _ = c.child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Uma chave do `crypto` mostra-se pelo tipo, nas variáveis e na consola (AEP-0063 §1).
#[test]
fn as_chaves_secretas_nao_se_mostram() {
    let dir = tmpdir("chave");
    let prog = dir.join("chave.az");
    std::fs::write(
        &prog,
        "import crypto\n\nfn main() {\n    let k = crypto.seal_key(\"Zq7!\".repeat(8).to_bytes())?\n    let ks = [k]\n    \
         print(ks.len())\n}\n",
    )
    .unwrap();
    let p = prog.display().to_string();
    let mut c = Client::start();
    c.request("initialize", "{}");
    c.request("launch", &format!(r#"{{"program":"{p}"}}"#));
    c.request("setBreakpoints", &format!(r#"{{"source":{{"path":"{p}"}},"breakpoints":[{{"line":6}}]}}"#));
    c.request("configurationDone", "{}");
    c.event("stopped");
    let frame = c.stack(1)[0].2;
    let locals = c.locals(frame);
    let of = |n: &str| locals.iter().find(|v| v.0 == n).map(|v| v.1.clone()).unwrap_or_default();
    assert_eq!((of("k").as_str(), of("ks").as_str()), ("<SealKey>", "[<SealKey>]"), "{locals:?}");
    for expr in ["k", "ks"] {
        let shown = json::to_string(&c.request("evaluate", &format!(r#"{{"expression":"{expr}","frameId":{frame}}}"#)));
        assert!(shown.contains("<SealKey>") && !shown.contains("Zq7!"), "{shown}");
    }
    c.request("continue", r#"{"threadId":1}"#);
    assert_eq!(num(&c.event("exited"), &["exitCode"]), 0);
    c.request("disconnect", "{}");
    let _ = c.child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
