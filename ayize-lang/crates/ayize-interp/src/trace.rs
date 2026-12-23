//! O traço de execução de `ayize run --trace` (AEP-0033 F2): o que cada tarefa fez ao longo do tempo, no
//! formato *Chrome Trace Event* (JSON), que o Perfetto e o `chrome://tracing` abrem.
//!
//! O perfil (`profile`) diz em que funções se gasta CPU. O traço diz porque é que uma tarefa esteve
//! PARADA: à espera de que canal, em que linha, enquanto quem corria.
//!
//! **Duas faixas por tarefa.** Na faixa `tasks` ficam as fatias `run` e as de espera, uma a seguir à
//! outra. Os `trace.span` vão para a faixa `spans`: um span começa a meio de uma fatia e acaba a meio de
//! outra, e o formato exige que as fatias de uma faixa se aninhem.
//!
//! **Custo.** Desligado, uma leitura de um `AtomicBool` em cada troca de tarefa, nunca por statement.
//! Os acontecimentos vão para um buffer com tecto ([`MAX_EVENTS`]); os que não cabem contam-se e o
//! ficheiro diz quantos foram.

use crate::task_ctx;
use ayize_stdlib::json::Json;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);

/// Quantos acontecimentos se guardam: umas dezenas de MB no ficheiro. Guardam-se os primeiros, para o
/// início do programa (os `spawn`, os spans de fora) ficar inteiro. Um span guarda o lugar quando começa.
const MAX_EVENTS: usize = 1 << 19;

/// O primeiro id de faixa das threads fora do escalonador (`parallel.*`, `spawn go`).
const WORKER_TID: u64 = 1_000_000;

/// Onde estava a tarefa: função (índice em `names`) e linha.
type At = Option<(u32, u32)>;

enum Event {
    /// `run` ou uma espera. `at`: onde a tarefa parou.
    Slice { tid: u64, start: u64, end: u64, what: &'static str, at: At },
    Spawn { tid: u64, ts: u64, child: u64 },
    End { tid: u64, ts: u64, error: Option<String> },
    /// `end: None` enquanto está aberto.
    Span { tid: u64, start: u64, end: Option<u64>, name: String, attrs: Option<Json>, failed: bool },
    Gc { tid: u64, start: u64, end: u64, freed: u64 },
    /// Um erro que um `task.guard` conteve: a tarefa continua.
    Contained { tid: u64, ts: u64, error: String },
}

/// O que uma tarefa está a fazer agora.
struct Doing {
    what: &'static str,
    since: u64,
    at: At,
}

struct Session {
    out: std::fs::File,
    path: PathBuf,
    t0: Instant,
    events: Vec<Event>,
    max_events: usize,
    dropped: u64,
    names: Vec<String>,
    name_ids: HashMap<String, u32>,
    /// O nome de cada tarefa, pela função do `spawn`.
    tasks: BTreeMap<u64, String>,
    doing: BTreeMap<u64, Doing>,
    /// O erro com que uma tarefa vai terminar.
    errors: HashMap<u64, String>,
    workers: HashMap<std::thread::ThreadId, u64>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// O traço está ligado? É a única coisa que se paga sem `--trace`.
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Corre `f` sobre a sessão, se o traço estiver ligado. Chama-se por vezes com o lock do escalonador:
/// `f` não pode voltar a ele.
fn with(f: impl FnOnce(&mut Session)) {
    if on() {
        if let Some(s) = SESSION.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            f(s);
        }
    }
}

/// Liga o traço. Cria já o ficheiro, para um caminho impossível falhar antes de o programa correr.
pub fn start(path: &Path) -> io::Result<()> {
    let out = std::fs::File::create(path)?;
    let s = Session::new(out, path);
    *SESSION.lock().unwrap_or_else(|p| p.into_inner()) = Some(s);
    ON.store(true, Ordering::Relaxed);
    Ok(())
}

/// O que [`finish`] escreveu.
pub struct Summary {
    pub path: PathBuf,
    pub events: usize,
    pub dropped: u64,
}

/// Fecha o traço e escreve o ficheiro. `None` se não há traço ligado, ou se já foi escrito.
pub fn finish() -> Option<io::Result<Summary>> {
    ON.store(false, Ordering::Relaxed);
    let mut s = SESSION.lock().unwrap_or_else(|p| p.into_inner()).take()?;
    // As tarefas que ainda não terminaram: a `main`, e as que ela abandonou.
    let open: Vec<u64> = s.doing.keys().copied().collect();
    for tid in open {
        s.stop(tid);
    }
    let mut out = io::BufWriter::new(&s.out);
    let written = s.write(&mut out).and_then(|()| out.flush());
    drop(out);
    Some(written.map(|()| Summary { path: s.path, events: s.events.len(), dropped: s.dropped }))
}

/// A tarefa `tid` (re)começou a correr.
pub(crate) fn run(tid: usize) {
    with(|s| s.switch(tid as u64, "run", None));
}

/// A tarefa `tid` deixou de correr, à espera de `what`. Chama-se com o estado dela ainda na thread.
pub(crate) fn park(tid: usize, what: &'static str) {
    if on() {
        let frame = current_frame();
        with(|s| {
            let at = frame.map(|(name, line)| (s.name_id(name), line));
            s.switch(tid as u64, what, at);
        });
    }
}

/// `parent` criou a tarefa `child`, que vai correr a função `name`.
pub(crate) fn spawned(parent: usize, child: usize, name: &str) {
    with(|s| {
        let ts = s.now();
        // Com o buffer cheio, a tarefa já não terá nada no ficheiro: guardar o nome dela fazia a memória
        // de um servidor crescer a cada ligação.
        if s.push(Event::Spawn { tid: parent as u64, ts, child: child as u64 }) {
            s.tasks.insert(child as u64, name.to_string());
        }
    });
}

/// A tarefa `tid` vai terminar com este erro.
pub(crate) fn failed(tid: usize, message: &str) {
    with(|s| {
        s.errors.insert(tid as u64, message.to_string());
    });
}

/// A tarefa `tid` terminou.
pub(crate) fn ended(tid: usize) {
    with(|s| {
        let tid = tid as u64;
        s.stop(tid);
        let (ts, error) = (s.now(), s.errors.remove(&tid));
        s.push(Event::End { tid, ts, error });
    });
}

/// Uma recolha do colector de ciclos, que acabou agora e demorou `ns`.
pub(crate) fn gc(tid: Option<usize>, ns: u64, freed: u64) {
    with(|s| {
        let (tid, end) = (s.tid(tid), s.now());
        s.push(Event::Gc { tid, start: end.saturating_sub(ns), end, freed });
    });
}

/// Um `task.guard` conteve este erro, e a tarefa continua.
pub(crate) fn contained(tid: Option<usize>, message: &str) {
    with(|s| {
        let (tid, ts) = (s.tid(tid), s.now());
        s.push(Event::Contained { tid, ts, error: message.to_string() });
    });
}

/// Um span aberto: o lugar dele no buffer.
pub(crate) struct OpenSpan(usize);

/// O início de um span: `None` sem traço, ou se já não cabe.
///
/// Fica já no buffer, e o fim completa-o. Guardado só no fim, o span que envolve o programa todo era o
/// primeiro a perder-se com o buffer cheio, e um que o fim do programa apanhasse aberto não aparecia.
pub(crate) fn span_start(tid: Option<usize>, name: &str, attrs: Option<Json>) -> Option<OpenSpan> {
    let mut open = None;
    with(|s| {
        let (tid, start) = (s.tid(tid), s.now());
        let at = s.events.len();
        if s.push(Event::Span { tid, start, end: None, name: name.to_string(), attrs, failed: false }) {
            open = Some(OpenSpan(at));
        }
    });
    open
}

pub(crate) fn span_end(span: OpenSpan, failed: bool) {
    with(|s| {
        let now = s.now();
        if let Some(Event::Span { end, failed: f, .. }) = s.events.get_mut(span.0) {
            (*end, *f) = (Some(now), failed);
        }
    });
}

/// A função `.az` e a linha onde está a tarefa desta thread.
fn current_frame() -> Option<(String, u32)> {
    task_ctx::with(|t| {
        let frames = t.frames.try_borrow().ok()?;
        let f = frames.last()?;
        Some((if f.0.is_empty() { "<lambda>".into() } else { f.0.to_string() }, f.1))
    })
}

impl Session {
    fn new(out: std::fs::File, path: &Path) -> Session {
        Session {
            out,
            path: path.to_path_buf(),
            t0: Instant::now(),
            events: Vec::new(),
            max_events: MAX_EVENTS,
            dropped: 0,
            names: Vec::new(),
            name_ids: HashMap::new(),
            tasks: BTreeMap::from([(0, "main".to_string())]),
            doing: BTreeMap::new(),
            errors: HashMap::new(),
            workers: HashMap::new(),
        }
    }

    /// Nanossegundos desde o início do traço.
    fn now(&self) -> u64 {
        self.t0.elapsed().as_nanos() as u64
    }

    /// `false` se o buffer está cheio.
    fn push(&mut self, e: Event) -> bool {
        let fits = self.events.len() < self.max_events;
        if fits {
            self.events.push(e);
        } else {
            self.dropped += 1;
        }
        fits
    }

    fn name_id(&mut self, name: String) -> u32 {
        if let Some(&id) = self.name_ids.get(&name) {
            return id;
        }
        let id = self.names.len() as u32;
        self.names.push(name.clone());
        self.name_ids.insert(name, id);
        id
    }

    /// A faixa da tarefa `task`, ou a desta thread, se corre fora do escalonador.
    fn tid(&mut self, task: Option<usize>) -> u64 {
        match task {
            Some(t) => t as u64,
            None => {
                let next = WORKER_TID + self.workers.len() as u64;
                *self.workers.entry(std::thread::current().id()).or_insert(next)
            }
        }
    }

    /// Fecha a fatia em curso da tarefa e abre a de `what`.
    fn switch(&mut self, tid: u64, what: &'static str, at: At) {
        let since = self.now();
        self.close(tid, since, at);
        self.doing.insert(tid, Doing { what, since, at });
    }

    fn stop(&mut self, tid: u64) {
        let now = self.now();
        self.close(tid, now, None);
    }

    fn close(&mut self, tid: u64, end: u64, stopped_at: At) {
        if let Some(d) = self.doing.remove(&tid) {
            // Uma fatia `run` diz onde acabou; uma espera, onde começou: é o mesmo sítio.
            let at = d.at.or(stopped_at);
            self.push(Event::Slice { tid, start: d.since, end, what: d.what, at });
        }
    }

    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(out, "{{\"displayTimeUnit\":\"ms\",\"traceEvents\":[")?;
        for (pid, name) in [(TASKS, "tasks"), (SPANS, "spans")] {
            writeln!(out, "{{\"ph\":\"M\",\"name\":\"process_name\",\"pid\":{pid},\"args\":{{\"name\":\"{name}\"}}}},")?;
        }
        let workers = (0..self.workers.len()).map(|i| (WORKER_TID + i as u64, format!("worker {i}")));
        let tasks = self.tasks.iter().map(|(&id, n)| (id, if id == 0 { n.clone() } else { format!("{n}#{id}") }));
        for (tid, name) in tasks.chain(workers) {
            for pid in [TASKS, SPANS] {
                let name = quoted(&name);
                writeln!(out, "{{\"ph\":\"M\",\"name\":\"thread_name\",\"pid\":{pid},\"tid\":{tid},\"args\":{{\"name\":{name}}}}},")?;
            }
        }
        // O mesmo instante para todos os spans por fechar: senão o de dentro acabava depois do de fora.
        let now = self.now();
        for e in &self.events {
            writeln!(out, "{},", self.event(e, now))?;
        }
        // O último acontecimento fecha a lista sem vírgula, e diz o que ficou de fora.
        let end = micros(now);
        writeln!(
            out,
            "{{\"ph\":\"i\",\"s\":\"g\",\"name\":\"trace end\",\"pid\":{TASKS},\"tid\":0,\"ts\":{end},\"args\":{{\"dropped_events\":{}}}}}",
            self.dropped
        )?;
        writeln!(out, "]}}")
    }

    fn event(&self, e: &Event, now: u64) -> String {
        // `X` é uma fatia com início e duração; `i`, um instante.
        let slice = |pid, tid: &u64, start: &u64, end: &u64, name: &str, args: &str| {
            let (ts, dur) = (micros(*start), micros(end.saturating_sub(*start)));
            format!("{{\"ph\":\"X\",\"name\":{},\"pid\":{pid},\"tid\":{tid},\"ts\":{ts},\"dur\":{dur},\"args\":{{{args}}}}}", quoted(name))
        };
        let instant = |tid: &u64, ts: &u64, name: &str, args: &str| {
            format!("{{\"ph\":\"i\",\"s\":\"t\",\"name\":\"{name}\",\"pid\":{TASKS},\"tid\":{tid},\"ts\":{},\"args\":{{{args}}}}}", micros(*ts))
        };
        match e {
            Event::Slice { tid, start, end, what, at } => {
                let args = at.map_or(String::new(), |(f, line)| {
                    format!("\"function\":{},\"line\":{line}", quoted(&self.names[f as usize]))
                });
                slice(TASKS, tid, start, end, what, &args)
            }
            Event::Gc { tid, start, end, freed } => slice(SPANS, tid, start, end, "gc", &format!("\"freed\":{freed}")),
            Event::Span { tid, start, end, name, attrs, failed } => {
                let mut args = String::new();
                if let Some(a) = attrs {
                    let _ = write!(args, "\"attrs\":{}", ayize_stdlib::json::to_string(a));
                }
                for (on, flag) in [(*failed, "failed"), (end.is_none(), "unfinished")] {
                    if on {
                        let _ = write!(args, "{}\"{flag}\":true", if args.is_empty() { "" } else { "," });
                    }
                }
                slice(SPANS, tid, start, &end.unwrap_or(now), name, &args)
            }
            Event::Spawn { tid, ts, child } => {
                let name = quoted(self.tasks.get(child).map_or("", String::as_str));
                instant(tid, ts, "task.spawn", &format!("\"task\":{child},\"function\":{name}"))
            }
            Event::Contained { tid, ts, error } => {
                instant(tid, ts, "task.guard", &format!("\"error\":{}", quoted(error)))
            }
            Event::End { tid, ts, error } => {
                let args = match error {
                    None => "\"ok\":true".to_string(),
                    Some(e) => format!("\"ok\":false,\"error\":{}", quoted(e)),
                };
                instant(tid, ts, "task.end", &args)
            }
        }
    }
}

/// Os dois "processos" do ficheiro, que o Perfetto mostra como grupos de faixas.
const TASKS: u32 = 1;
const SPANS: u32 = 2;

/// Os tempos do formato são em microssegundos; as casas decimais guardam os nanossegundos.
fn micros(ns: u64) -> String {
    format!("{}.{:03}", ns / 1000, ns % 1000)
}

fn quoted(s: &str) -> String {
    ayize_stdlib::json::to_string(&Json::Str(s.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_buffer_tem_tecto_e_diz_o_que_perdeu() {
        let path = std::env::temp_dir().join(format!("ayize-trace-unit-{}", std::process::id()));
        let mut s = Session::new(std::fs::File::create(&path).unwrap(), &path);
        s.max_events = 3;
        for _ in 0..4 {
            s.switch(0, "run", None);
            s.switch(0, "chan.recv", None);
        }
        assert_eq!((s.events.len(), s.dropped), (3, 4));
        let mut text = Vec::new();
        s.write(&mut text).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(ayize_stdlib::json::parse(&text).is_ok(), "{text}");
        assert!(text.contains("\"dropped_events\":4"), "{text}");
        let _ = std::fs::remove_file(&path);
    }

    /// O span de fora fica, mesmo que acabe com o buffer cheio; e os nomes das tarefas também têm tecto.
    #[test]
    fn com_o_buffer_cheio_os_spans_abertos_ficam() {
        let path = std::env::temp_dir().join(format!("ayize-trace-span-{}", std::process::id()));
        let mut s = Session::new(std::fs::File::create(&path).unwrap(), &path);
        s.max_events = 2;
        assert!(s.push(Event::Span { tid: 0, start: 1, end: None, name: "fora".into(), attrs: None, failed: false }));
        assert!(s.push(Event::Spawn { tid: 0, ts: 2, child: 1 }));
        assert!(!s.push(Event::Spawn { tid: 0, ts: 3, child: 2 }));
        let mut text = Vec::new();
        s.write(&mut text).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(ayize_stdlib::json::parse(&text).is_ok(), "{text}");
        assert!(text.contains("\"name\":\"fora\"") && text.contains("\"unfinished\":true"), "{text}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn os_nomes_e_os_tempos_saem_em_json_valido() {
        assert_eq!(micros(1_234_567), "1234.567");
        assert_eq!(micros(5), "0.005");
        assert_eq!(quoted("a\"b\n"), "\"a\\\"b\\n\"");
    }
}
