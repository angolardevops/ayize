//! Os testes de ataque do `examples/chat-pq` (AEP-0063): um relay hostil no meio de dois clientes a sério.
//!
//! PORQUÊ duas vezes: cada ataque corre contra o programa como está, e tem de falhar; e contra uma cópia a que se
//! tirou a defesa, e tem de resultar. Sem a segunda, um teste que nunca atacasse nada passava na mesma.
//!
//! `AYIZE_CHAT_PQ=<pasta>` corre os ataques contra outra versão do programa.

#![cfg(unix)]

use ayize_stdlib::encoding::{base64_decode, base64_encode};
use ayize_stdlib::json::{self, Json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Só se gasta quando algo está mal: todas as esperas acabam no que se procura.
const PATIENCE: Duration = Duration::from_secs(90);

#[derive(Clone, Default)]
struct Log(Arc<(Mutex<Vec<String>>, Condvar)>);

impl Log {
    fn push(&self, line: String) {
        self.0 .0.lock().unwrap().push(line);
        self.0 .1.notify_all();
    }

    fn lines(&self) -> Vec<String> {
        self.0 .0.lock().unwrap().clone()
    }

    /// Espera por uma linha que contenha uma de `any`, e devolve tudo o que saiu até aí.
    fn wait(&self, any: &[&str]) -> Vec<String> {
        let found = |lines: &Vec<String>| lines.iter().any(|l| any.iter().any(|a| l.contains(a)));
        let guard = self.0 .0.lock().unwrap();
        let (lines, late) = self.0 .1.wait_timeout_while(guard, PATIENCE, |l| !found(l)).unwrap();
        assert!(!late.timed_out(), "nenhuma linha com {any:?} em:\n{}", lines.join("\n"));
        lines.clone()
    }
}

/// Um envelope do protocolo.
#[derive(Clone)]
struct Frame {
    step: String,
    from: String,
    to: String,
    data: Vec<u8>,
    sig: String,
}

impl Frame {
    fn parse(line: &str) -> Frame {
        let q = json::parse(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        let f = |k: &str| match q.get(k) {
            Some(Json::Str(s)) => s.to_string(),
            _ => String::new(),
        };
        Frame { step: f("t"), from: f("de"), to: f("para"), data: base64_decode(&f("d")).unwrap(), sig: f("s") }
    }

    fn line(&self) -> String {
        let Frame { step, from, to, data, sig } = self;
        format!(r#"{{"t":"{step}","de":"{from}","para":"{to}","d":"{}","s":"{sig}"}}"#, base64_encode(data))
    }
}

/// O que o atacante faz a cada envelope: devolve os que seguem para o destinatário.
type Tamper = Box<dyn FnMut(Frame) -> Vec<Frame> + Send>;

/// O relay hostil: vê tudo, e entrega o que `tamper` quiser.
struct Relay {
    address: String,
    seen: Log,
}

impl Relay {
    fn start(tamper: Tamper) -> Relay {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let seen = Log::default();
        let peers: Arc<Mutex<HashMap<String, TcpStream>>> = Arc::default();
        let tamper = Arc::new(Mutex::new(tamper));
        let log = seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let (peers, tamper, log) = (peers.clone(), tamper.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(conn.try_clone().unwrap()).lines().map_while(Result::ok);
                    let hello = lines.next().unwrap_or_default();
                    let name = hello.strip_prefix("C ").expect("um cliente apresenta-se com `C <nome>`");
                    peers.lock().unwrap().insert(name.to_string(), conn);
                    for line in lines {
                        log.push(line.clone());
                        for out in (tamper.lock().unwrap())(Frame::parse(&line)) {
                            if let Some(peer) = peers.lock().unwrap().get_mut(&out.to) {
                                let _ = writeln!(peer, "{}", out.line());
                            }
                        }
                    }
                });
            }
        });
        Relay { address, seen }
    }

    fn honest() -> Relay {
        Relay::start(Box::new(|f| vec![f]))
    }
}

struct Client {
    child: Child,
    input: ChildStdin,
    out: Log,
}

impl Client {
    fn say(&mut self, text: &str) {
        writeln!(self.input, "{text}").unwrap();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Uma cópia do programa, com as identidades da `ana` e do `bruno`.
struct Chat {
    dir: PathBuf,
}

impl Drop for Chat {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Uma defesa a tirar: ficheiro, texto que lá está uma vez, e o que o substitui.
type Cut = (&'static str, &'static str, &'static str);

impl Chat {
    fn new(cuts: &[Cut]) -> Chat {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ayize_chat_pq_{}_{n}", std::process::id()));
        let from = std::env::var_os("AYIZE_CHAT_PQ").map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/chat-pq"),
            PathBuf::from,
        );
        copy(&from, &dir);
        for (file, text, instead) in cuts {
            let path = dir.join(file);
            let source = std::fs::read_to_string(&path).unwrap();
            assert_eq!(source.matches(text).count(), 1, "{file}: `{text}`");
            std::fs::write(&path, source.replace(text, instead)).unwrap();
        }
        let chat = Chat { dir };
        for name in ["ana", "bruno"] {
            chat.identity(name);
        }
        chat
    }

    fn command(&self, name: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ayize"));
        c.args(["run", "src/cliente.az"]).current_dir(&self.dir).env("EU", name).env_remove("COM");
        c
    }

    fn identity(&self, name: &str) {
        let out = self.command(name).output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }

    fn join(&self, relay: &Relay, name: &str, with: &str) -> Client {
        let mut c = self.command(name);
        c.env("COM", with).env("RELAY", &relay.address);
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let out = Log::default();
        for pipe in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let log = out.clone();
            std::thread::spawn(move || {
                BufReader::new(pipe).lines().map_while(Result::ok).for_each(|l| log.push(l));
            });
        }
        let input = child.stdin.take().unwrap();
        Client { child, input, out }
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())).flatten() {
        let target = to.join(entry.file_name());
        if entry.file_name() == "chaves" {
            continue;
        }
        if entry.path().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

const SESSION: &str = "* sessão cifrada";
const REFUSED: &str = "! recusado";

// ── Os ataques: cada um devolve se RESULTOU ────────────────────────────────────────────────────────────

/// O relay lê o que se escreveu.
fn espiar(chat: &Chat) -> bool {
    let relay = Relay::honest();
    let (mut ana, bruno) = (chat.join(&relay, "ana", "bruno"), chat.join(&relay, "bruno", "ana"));
    ana.say("o cofre abre com xyzzy");
    bruno.out.wait(&["ana: o cofre abre com xyzzy"]);
    relay.seen.lines().iter().any(|l| {
        let data = Frame::parse(l).data;
        l.contains("xyzzy") || data.windows(5).any(|w| w == b"xyzzy")
    })
}

/// O relay muda um byte de uma mensagem.
fn alterar(chat: &Chat) -> bool {
    let mut done = false;
    let relay = Relay::start(Box::new(move |mut f| {
        if f.step == "msg" && !std::mem::replace(&mut done, true) {
            *f.data.last_mut().unwrap() ^= 1;
        }
        vec![f]
    }));
    let (mut ana, bruno) = (chat.join(&relay, "ana", "bruno"), chat.join(&relay, "bruno", "ana"));
    ana.say("paga 10");
    ana.say("fim");
    let shown = bruno.out.wait(&["ana: fim"]);
    shown.iter().any(|l| l.starts_with("ana: ") && l != "ana: fim")
}

/// O relay entrega cada mensagem duas vezes.
fn repetir(chat: &Chat) -> bool {
    let relay = Relay::start(Box::new(|f| if f.step == "msg" { vec![f.clone(), f] } else { vec![f] }));
    let (mut ana, bruno) = (chat.join(&relay, "ana", "bruno"), chat.join(&relay, "bruno", "ana"));
    ana.say("paga 10");
    ana.say("fim");
    let shown = bruno.out.wait(&["ana: fim"]);
    shown.iter().filter(|l| *l == "ana: paga 10").count() > 1
}

/// O relay guarda uma conversa, e noutro dia responde à `ana` com ela, sem o `bruno` lá estar.
fn repetir_a_conversa(chat: &Chat) -> bool {
    let relay = Relay::honest();
    {
        let (mut ana, bruno) = (chat.join(&relay, "ana", "bruno"), chat.join(&relay, "bruno", "ana"));
        ana.say("fim");
        bruno.out.wait(&["ana: fim"]);
    }
    let old: Vec<Frame> = relay.seen.lines().iter().map(|l| Frame::parse(l)).filter(|f| f.from == "bruno").collect();
    assert!(old.iter().any(|f| f.step == "chave"));
    let mut old = Some(old);
    let relay = Relay::start(Box::new(move |f| if f.from == "ana" { old.take().unwrap_or_default() } else { vec![] }));
    let ana = chat.join(&relay, "ana", "bruno");
    ana.out.wait(&[SESSION, REFUSED]).iter().any(|l| l.contains(SESSION))
}

/// O relay troca a chave do `bruno` pela sua, para ficar no meio, e lê a mensagem se a `ana` a aceitar.
fn trocar_chave(chat: &Chat) -> bool {
    let (public, _secret) = ayize_stdlib::kem::keypair().unwrap();
    let relay = Relay::start(Box::new(move |mut f| {
        if f.step == "chave" && f.from == "bruno" {
            f.data = public.to_bytes().to_vec();
        }
        vec![f]
    }));
    let (ana, _bruno) = (chat.join(&relay, "ana", "bruno"), chat.join(&relay, "bruno", "ana"));
    ana.out.wait(&[SESSION, REFUSED]).iter().any(|l| l.contains(SESSION))
}

/// Outra pessoa liga-se com o nome do `bruno` e uma identidade feita por si.
fn identidade_falsa(chat: &Chat) -> bool {
    let mallory = Chat::new(&[]);
    std::fs::copy(chat.dir.join("chaves/ana.pub"), mallory.dir.join("chaves/ana.pub")).unwrap();
    let relay = Relay::honest();
    let (ana, _falso) = (chat.join(&relay, "ana", "bruno"), mallory.join(&relay, "bruno", "ana"));
    ana.out.wait(&[SESSION, REFUSED]).iter().any(|l| l.contains(SESSION))
}

// ── Com a defesa, e sem ela ────────────────────────────────────────────────────────────────────────────

const NO_CIPHER: &[Cut] = &[
    ("src/cifra.az", "crypto.seal(chave, \"${n} ${texto}\".to_bytes())", "Ok(\"${n} ${texto}\".to_bytes())"),
    ("src/cifra.az", "crypto.open(chave, dados)?.to_str()?", "dados.to_str()?"),
];
const NO_COUNTER: &[Cut] = &[("src/cliente.az", "if n <= sessao.n_rec {", "if n < 0 {")];
const NO_CHALLENGE: &[Cut] = &[
    ("src/cliente.az", "\"chave\": desafio,", "\"chave\": b\"\","),
    ("src/cliente.az", "oferta.publica.to_bytes(), oferta.desafio)?", "oferta.publica.to_bytes(), b\"\")?"),
];
const NO_SIGNATURE: &[Cut] = &[(
    "src/cliente.az",
    "if !cifra.verifica(dele, t, par, eu, d + junto, cifra.de_b64(_campo(q, \"s\")?)?) {",
    "if !cifra.verifica(dele, t, par, eu, d + junto, b\"\") && t == \"\" {",
)];

fn com_e_sem(attack: fn(&Chat) -> bool, cuts: &[Cut]) {
    assert!(!attack(&Chat::new(&[])), "o ataque resultou");
    if std::env::var_os("AYIZE_CHAT_PQ").is_none() {
        assert!(attack(&Chat::new(cuts)), "sem a defesa o ataque devia resultar: o teste não prova nada");
    }
}

#[test]
fn ataque_espiar() {
    com_e_sem(espiar, NO_CIPHER);
}

#[test]
fn ataque_alterar() {
    com_e_sem(alterar, NO_CIPHER);
}

#[test]
fn ataque_repetir() {
    com_e_sem(repetir, NO_COUNTER);
}

#[test]
fn ataque_repetir_a_conversa() {
    com_e_sem(repetir_a_conversa, NO_CHALLENGE);
}

#[test]
fn ataque_trocar_chave() {
    com_e_sem(trocar_chave, NO_SIGNATURE);
}

#[test]
fn ataque_identidade_falsa() {
    com_e_sem(identidade_falsa, NO_SIGNATURE);
}

/// O relay do exemplo leva a conversa nos dois sentidos, e um cliente que volta a entrar retoma-a. Lixo na linha
/// recusa-se sem fechar o programa.
#[test]
fn conversa_volta_a_entrar_e_aguenta_lixo() {
    let chat = Chat::new(&[]);
    let mut relay = Command::new(env!("CARGO_BIN_EXE_ayize"));
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    relay.args(["run", "src/relay.az"]).current_dir(&chat.dir).env("ESCUTA", &port).stdout(Stdio::null());
    let mut relay = relay.spawn().unwrap();
    let at = Relay { address: port.clone(), seen: Log::default() };
    let t0 = std::time::Instant::now();
    let mut junk = loop {
        match TcpStream::connect(&port) {
            Ok(c) => break c,
            Err(e) => assert!(t0.elapsed() < PATIENCE, "{e}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let mut ana = chat.join(&at, "ana", "bruno");
    let mut bruno = chat.join(&at, "bruno", "ana");
    ana.say("um");
    bruno.say("dois");
    bruno.out.wait(&["ana: um"]);
    ana.out.wait(&["bruno: dois"]);

    writeln!(junk, "C lixo").unwrap();
    for line in [
        r#"{"para":"ana"}"#,
        r#"{"para":"ana","de":"bruno","t":3,"d":[],"s":{}}"#,
        r#"{"para":"ana","de":"bruno","t":"msg","d":"****"}"#,
        r#"{"para":"ana","de":"bruno","t":"msg","d":""}"#,
        r#"{"para":"ana","de":"bruno","t":"kem","d":"","s":""}"#,
        r#"{"para":"ana","de":"bruno","t":"chave","d":"","s":""}"#,
        r#"{"para":"ana","de":"bruno","t":"outro","d":"","s":""}"#,
    ] {
        writeln!(junk, "{line}").unwrap();
    }
    ana.out.wait(&["`outro` fora de tempo"]);

    drop(bruno);
    let mut bruno = chat.join(&at, "bruno", "ana");
    bruno.say("voltei");
    ana.out.wait(&["bruno: voltei"]);
    ana.say("bem-vindo");
    bruno.out.wait(&["ana: bem-vindo"]);
    let _ = relay.kill();
    let _ = relay.wait();
}

/// A chave secreta não fica legível para os outros utilizadores.
#[test]
fn a_chave_secreta_so_a_le_o_dono() {
    use std::os::unix::fs::PermissionsExt;
    let chat = Chat::new(&[]);
    let mode = std::fs::metadata(chat.dir.join("chaves/ana.sec")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
