//! Ayize Test Suite — framework nativo de testes: unit, fuzz e e2e.
//!
//! Arquitectura: uma [`TestSession`] por corrida acumula os resultados de
//! `describe`/`it` de todas as tarefas. No final, o driver lê-os e formata o output.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Um resultado de teste individual.
#[derive(Debug, Clone, PartialEq)]
pub struct TestResult {
    /// Caminho hierárquico: `["Suite A", "Sub B", "deve fazer X"]`.
    pub path: Vec<String>,
    pub passed: bool,
    pub error: Option<String>,
    pub duration_ms: u64,
    /// Tipo: "unit" | "fuzz" | "e2e" | "model"
    pub kind: &'static str,
    /// Para fuzz: número de casos corridos antes da falha (ou total se passou).
    pub fuzz_cases: Option<u64>,
    /// O que um teste que passou mediu, para o relatório.
    pub note: Option<String>,
    /// Os dois valores da comparação que falhou: o obtido e o esperado, como a mensagem os mostra.
    pub values: Option<(String, String)>,
}

/// O caminho de um teste no relatório, numa linha: é nisto que o `--filter` procura.
pub fn full_name(path: &[String]) -> String {
    path.join(" › ")
}

/// Que testes correm: `--filter`, `--tag` e `--shard`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    /// Corre o teste cujo [`full_name`] tenha um destes textos. Vazio: todos.
    pub filters: Vec<String>,
    /// Corre o teste que tenha uma destas etiquetas. Vazio: todos.
    pub tags: Vec<String>,
    /// `(i, n)`: a parte `i` de `n`, a contar de 1.
    pub shard: Option<(u32, u32)>,
    /// `--model`: só os casos `@model`.
    pub models: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Run,
    /// O `--filter` ou o `--tag` deixam-no de fora.
    Filtered,
    /// Corre noutra parte do `--shard`.
    OtherShard,
}

impl Selection {
    /// Se corre o teste `path` do ficheiro com o nome `file` (sem a pasta).
    pub fn pick(&self, file: &str, path: &[String], tags: &[String]) -> Pick {
        let name = full_name(path);
        let filtered = !self.filters.is_empty() && !self.filters.iter().any(|f| name.contains(f.as_str()));
        if filtered || (!self.tags.is_empty() && !self.tags.iter().any(|t| tags.contains(t))) {
            return Pick::Filtered;
        }
        match self.shard {
            Some((i, n)) if spread(file, &name) % u64::from(n.max(1)) != u64::from(i.saturating_sub(1)) => Pick::OtherShard,
            _ => Pick::Run,
        }
    }
}

/// Um número que só depende do teste (FNV-1a, com os bits misturados no fim). PORQUÊ não a posição dele na
/// lista: um teste novo mudava os outros de parte. E não a pasta, que muda de máquina para máquina.
fn spread(file: &str, name: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in file.bytes().chain([0]).chain(name.bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h = (h ^ (h >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 33)
}

/// Um teste e a sua vez entre os que têm o mesmo caminho no ficheiro (a contar de 0).
pub type TestKey = (Vec<String>, usize);

/// O que o processo de um ficheiro tem de fazer.
#[derive(Debug, Clone, Default)]
pub struct WorkerPlan {
    /// O nome do ficheiro, sem a pasta (ver [`Selection::pick`]).
    pub file: String,
    pub select: Selection,
    /// Numa repetição: só estes, sem olhar para o `select`.
    pub only: Option<HashSet<TestKey>>,
    /// Quantos testes de cada caminho já correram num processo anterior do mesmo ficheiro.
    pub done: HashMap<Vec<String>, usize>,
    /// Pára depois do primeiro teste que falhe.
    pub fail_fast: bool,
    pub timeout: Option<Duration>,
}

/// Os resultados de uma corrida de `ayize test`, partilhados por TODAS as tarefas dessa
/// corrida (a `main` e as que ela cria com `spawn`).
///
/// PORQUÊ não um `thread_local!` (era assim antes): os resultados registados numa tarefa
/// `spawn` ficavam na thread dela e nunca chegavam ao relatório, e no backend `green`
/// (AEP-0029) uma tarefa pode mudar de thread a meio de um `describe`. Só uma tarefa corre
/// de cada vez (o token do escalonador), por isso a ordem dos resultados é a ordem de
/// execução, determinista; o `Mutex` só torna a partilha segura entre threads.
/// O caminho dos `describe` activos é por tarefa e vive no interpretador.
#[derive(Default)]
pub struct TestSession {
    results: Mutex<Vec<TestResult>>,
    /// No processo de um ficheiro (`ayize test`): onde se escreve cada [`TestEvent`], no momento em que
    /// acontece. O processo pode acabar a meio, e quem o lançou tem de saber até onde chegou.
    report: Option<Mutex<std::fs::File>>,
    plan: WorkerPlan,
    /// Quantos testes de cada caminho já se encontraram neste processo.
    seen: Mutex<HashMap<Vec<String>, usize>>,
    running: Mutex<Running>,
}

/// O que está a correr, para o `--timeout`.
#[derive(Default)]
struct Running {
    next: u64,
    open: Vec<Timed>,
}

struct Timed {
    id: u64,
    /// O teste dentro do qual este começou.
    parent: Option<u64>,
    path: Vec<String>,
    kind: &'static str,
    /// Desde quando conta. Recomeça quando acaba um teste que corria dentro deste.
    since: Instant,
}

impl TestSession {
    /// A sessão do processo de um ficheiro: escreve em `report` e segue o `plan`.
    pub fn reporting_to(report: std::fs::File, plan: WorkerPlan) -> Arc<Self> {
        let limit = plan.timeout;
        let session = Arc::new(TestSession { report: Some(Mutex::new(report)), plan, ..Default::default() });
        if let Some(limit) = limit {
            let s = session.clone();
            let watch = std::thread::Builder::new().name("ayize-test-timeout".into()).spawn(move || s.watch(limit));
            if let Err(e) = watch {
                // Sem quem conte o tempo, o limite pedido não se cumpria e ninguém sabia.
                session.emit(&TestEvent::Error(format!("could not start the `--timeout` clock: {e}")));
                std::process::exit(1);
            }
        }
        session
    }

    /// Reprova o teste que passe de `limit`, e acaba o processo: é a única forma de parar um
    /// `while true {}`, ou uma chamada nativa que não volta. Os que faltam correm noutro processo.
    fn watch(&self, limit: Duration) {
        let pause = (limit / 10).clamp(Duration::from_millis(1), Duration::from_millis(50));
        loop {
            std::thread::sleep(pause);
            // Fica preso até ao `exit`: o teste não pode acabar entretanto e dar um segundo resultado.
            let running = self.running();
            let late = running.open.iter().find(|t| {
                t.since.elapsed() > limit && !running.open.iter().any(|inner| inner.parent == Some(t.id))
            });
            let Some(t) = late else { continue };
            let code = crate::codes::Code::E0622.as_str();
            self.emit(&TestEvent::Result(TestResult {
                path: t.path.clone(),
                passed: false,
                error: Some(format!("[{code}] the test took longer than {} (`--timeout`)", show_duration(limit))),
                duration_ms: t.since.elapsed().as_millis() as u64,
                kind: t.kind,
                fuzz_cases: None,
                note: None,
                values: None,
            }));
            self.emit(&TestEvent::Restart);
            std::process::exit(0);
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Começa a contar o tempo de um teste, que corre dentro do teste `parent`.
    pub fn clock_start(&self, parent: Option<u64>, path: Vec<String>, kind: &'static str) -> u64 {
        let mut r = self.running();
        r.next += 1;
        let id = r.next;
        r.open.push(Timed { id, parent, path, kind, since: Instant::now() });
        id
    }

    pub fn clock_stop(&self, id: u64) {
        let mut r = self.running();
        let Some(i) = r.open.iter().position(|t| t.id == id) else { return };
        let parent = r.open.swap_remove(i).parent;
        if let Some(p) = r.open.iter_mut().find(|t| Some(t.id) == parent) {
            p.since = Instant::now();
        }
    }

    /// Só correm os casos `@model`.
    pub fn models_only(&self) -> bool {
        self.plan.select.models
    }

    /// Que testes da suite `suite` já correram num processo anterior.
    pub fn done_in(&self, suite: &str) -> Vec<&str> {
        let in_suite = |p: &'_ Vec<String>| p.len() == 2 && p[0] == suite;
        self.plan.done.keys().filter(|p| in_suite(p)).map(|p| p[1].as_str()).collect()
    }

    /// Este processo pára no primeiro teste que falhe.
    pub fn stops_on_failure(&self) -> bool {
        self.plan.fail_fast
    }

    /// `true` se este processo é só de um ficheiro, e quem o lançou pode lançar outro.
    pub fn has_own_process(&self) -> bool {
        self.report.is_some()
    }

    /// Escreve um evento, já no disco quando volta (ao que um processo morto não tira nada).
    pub fn emit(&self, e: &TestEvent) {
        let Some(f) = &self.report else { return };
        let line = e.to_line();
        if let Err(e) = f.lock().unwrap_or_else(|p| p.into_inner()).write_all(line.as_bytes()) {
            // Sem relatório, quem lançou o processo dá o ficheiro por não testado.
            eprintln!("ayize test: could not write the report: {e}");
        }
    }

    /// O teste `path` vai começar. `false` se não é para correr: já correu num processo anterior, ou não
    /// foi escolhido. Com `always` (as instruções de topo, e o que está dentro de um teste que corre) a
    /// escolha não conta.
    pub fn begin(&self, path: &[String], tags: &[String], always: bool) -> bool {
        let nth = {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            let n = seen.entry(path.to_vec()).or_default();
            *n += 1;
            *n - 1
        };
        if self.plan.done.get(path).is_some_and(|n| nth < *n) {
            return false;
        }
        if !always {
            if let Some(only) = &self.plan.only {
                if !only.contains(&(path.to_vec(), nth)) {
                    return false;
                }
            } else {
                match self.plan.select.pick(&self.plan.file, path, tags) {
                    Pick::Run => {}
                    out => {
                        self.emit(&TestEvent::NotSelected { other_shard: out == Pick::OtherShard });
                        return false;
                    }
                }
            }
        }
        self.emit(&TestEvent::Start(path.to_vec()));
        true
    }

    fn results(&self) -> std::sync::MutexGuard<'_, Vec<TestResult>> {
        // Um pânico noutra tarefa não pode perder os resultados já registados.
        self.results.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Regista um resultado (`path` já inclui o nome do teste).
    pub fn record(&self, r: TestResult) {
        let e = TestEvent::Result(r);
        self.emit(&e);
        if let TestEvent::Result(r) = e {
            self.results().push(r);
        }
    }

    /// Todos os resultados registados, pela ordem em que correram.
    pub fn drain(&self) -> Vec<TestResult> {
        std::mem::take(&mut *self.results())
    }
}

/// O que o processo de um ficheiro conta a quem o lançou, uma linha por evento.
#[derive(Debug, Clone, PartialEq)]
pub enum TestEvent {
    /// Um teste começou. Sem o resultado dele, foi a meio dele que o processo acabou.
    Start(Vec<String>),
    Result(TestResult),
    /// As instruções de topo acabaram bem: não contam como teste, mas não se repetem.
    Passed(Vec<String>),
    /// Um teste que o `--filter`, o `--tag` ou o `--shard` deixaram de fora.
    NotSelected { other_shard: bool },
    /// O ficheiro não carregou.
    Error(String),
    /// O processo acaba de propósito, e o que falta corre noutro.
    Restart,
    /// Tudo correu.
    End,
}

impl TestEvent {
    fn to_line(&self) -> String {
        let path = |tag: &str, p: &[String]| {
            std::iter::once(tag).chain(p.iter().map(String::as_str)).map(str::to_string).collect::<Vec<_>>()
        };
        let fields = match self {
            TestEvent::Start(p) => path("start", p),
            TestEvent::Passed(p) => path("passed", p),
            TestEvent::NotSelected { other_shard } => vec!["out".into(), if *other_shard { "shard" } else { "filter" }.into()],
            TestEvent::Error(e) => vec!["error".into(), e.clone()],
            TestEvent::Restart => vec!["restart".into()],
            TestEvent::End => vec!["end".into()],
            TestEvent::Result(r) => {
                let mut f = vec![
                    "result".into(),
                    r.kind.into(),
                    if r.passed { "ok" } else { "failed" }.into(),
                    r.duration_ms.to_string(),
                    r.fuzz_cases.map(|n| n.to_string()).unwrap_or_default(),
                    // Um teste que passou não tem erro: o lugar é da nota.
                    r.error.as_ref().or(r.note.as_ref()).cloned().unwrap_or_default(),
                ];
                let (has, a, b) = r.values.as_ref().map_or(("", "", ""), |(a, b)| ("values", a, b));
                f.extend([has.to_string(), a.to_string(), b.to_string()]);
                f.extend(r.path.iter().cloned());
                f
            }
        };
        encode_fields(&fields)
    }

    /// `None` se a linha não for um evento (p.ex. cortada a meio).
    pub fn from_line(line: &str) -> Option<TestEvent> {
        let mut f = decode_fields(line);
        match f.first()?.as_str() {
            "start" => Some(TestEvent::Start(f.split_off(1))),
            "passed" => Some(TestEvent::Passed(f.split_off(1))),
            "out" => Some(TestEvent::NotSelected { other_shard: f.get(1)? == "shard" }),
            "error" => Some(TestEvent::Error(f.get(1)?.clone())),
            "restart" => Some(TestEvent::Restart),
            "end" => Some(TestEvent::End),
            "result" if f.len() > 9 => {
                let kind = ["unit", "fuzz", "e2e", "model", "skip", "todo"].into_iter().find(|k| *k == f[1])?;
                let passed = f[2] == "ok";
                Some(TestEvent::Result(TestResult {
                    passed,
                    error: (!passed).then(|| f[5].clone()),
                    note: (passed && !f[5].is_empty()).then(|| f[5].clone()),
                    duration_ms: f[3].parse().ok()?,
                    kind,
                    fuzz_cases: f[4].parse().ok(),
                    values: (f[6] == "values").then(|| (f[7].clone(), f[8].clone())),
                    path: f.split_off(9),
                }))
            }
            _ => None,
        }
    }
}

/// Lê uma duração: `500ms`, `30s` ou `2m`.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let bad = || format!("invalid duration `{s}`: write a number and a unit, e.g. `500ms`, `30s` or `2m`");
    let digits = s.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
    let n: u64 = s[..digits].parse().map_err(|_| bad())?;
    let ms = match &s[digits..] {
        "ms" => Some(n),
        "s" => n.checked_mul(1000),
        "m" => n.checked_mul(60_000),
        _ => return Err(bad()),
    };
    match ms.ok_or_else(bad)? {
        0 => Err("the duration must be greater than zero".to_string()),
        ms => Ok(Duration::from_millis(ms)),
    }
}

/// O inverso de [`parse_duration`].
fn show_duration(d: Duration) -> String {
    match d.as_millis() {
        ms if ms % 60_000 == 0 => format!("{}m", ms / 60_000),
        ms if ms % 1000 == 0 => format!("{}s", ms / 1000),
        ms => format!("{ms}ms"),
    }
}

/// Junta campos numa linha, com `\t` entre eles; o texto dos campos fica escapado.
pub fn encode_fields(fields: &[String]) -> String {
    let esc = |s: &String| s.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
    let mut line = fields.iter().map(esc).collect::<Vec<_>>().join("\t");
    line.push('\n');
    line
}

/// O inverso de [`encode_fields`].
pub fn decode_fields(line: &str) -> Vec<String> {
    let unesc = |s: &str| {
        let mut out = String::with_capacity(s.len());
        let mut it = s.chars();
        while let Some(c) = it.next() {
            out.push(match c {
                '\\' => match it.next() {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some(c) => c,
                    None => '\\',
                },
                c => c,
            });
        }
        out
    };
    line.trim_end_matches('\n').split('\t').map(unesc).collect()
}

/// Mede o tempo de execução de uma closure e devolve `(resultado, ms)`.
pub fn timed<T, F: FnOnce() -> T>(f: F) -> (T, u64) {
    let start = Instant::now();
    let result = f();
    let ms = start.elapsed().as_millis() as u64;
    (result, ms)
}

// ── Gerador de números pseudo-aleatórios (LCG simples, sem deps) ──────────────

/// PRNG simples (LCG) para fuzzing reproduzível.
pub struct FuzzRng(u64);

impl FuzzRng {
    pub fn new(seed: u64) -> Self { FuzzRng(seed ^ 0x6a09e667bb67ae85) }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }

    pub fn next_i64(&mut self, min: i64, max: i64) -> i64 {
        if min >= max { return min; }
        let range = (max - min) as u64;
        min + (self.next_u64() % range) as i64
    }

    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() as f64) / (u64::MAX as f64)
    }

    pub fn next_bool(&mut self) -> bool { self.next_u64() & 1 == 0 }

    pub fn next_len(&mut self, min: usize, max: usize) -> usize {
        if min >= max { return min; }
        min + (self.next_u64() as usize % (max - min))
    }

    pub fn next_string(&mut self, min_len: usize, max_len: usize) -> String {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 _-";
        let len = self.next_len(min_len, max_len + 1);
        (0..len).map(|_| CHARS[self.next_u64() as usize % CHARS.len()] as char).collect()
    }
}

// ── Shell execution para e2e ───────────────────────────────────────────────────

/// Resultado de um processo filho.
#[derive(Debug, Clone)]
pub struct ShellResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub duration_ms: u64,
}

/// Executa um comando shell e aguarda a conclusão.
pub fn run_shell(cmd: &str, timeout_ms: u64, env: Vec<(String, String)>) -> Result<ShellResult, String> {
    ayize_target::host_supports(ayize_target::Feature::Processes)?;
    let start = Instant::now();
    #[cfg(unix)]
    {
        let mut parts = cmd.split_whitespace();
        let prog = parts.next().ok_or("empty command")?;
        let args: Vec<&str> = parts.collect();
        let mut proc = std::process::Command::new(prog);
        proc.args(&args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in &env { proc.env(k, v); }
        let child = proc.spawn().map_err(|e| format!("spawn failed: {e}"))?;
        // wait_with_output consome o child — fazemos directamente sem Arc
        let handle = std::thread::spawn(move || child.wait_with_output());
        match handle.join().ok().and_then(|r| r.ok()) {
            Some(output) => {
                let ms = start.elapsed().as_millis() as u64;
                Ok(ShellResult {
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                    exit_code: output.status.code().unwrap_or(-1),
                    duration_ms: ms,
                })
            }
            None => Err(format!("command timed out after {timeout_ms}ms or failed")),
        }
    }
    #[cfg(not(unix))]
    {
        Err("shell() is only supported on Unix systems".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_eventos_voltam_iguais_com_qualquer_texto() {
        let path = vec!["a\tb".to_string(), "c\\n\nd".to_string(), String::new()];
        let failed = TestResult { path: path.clone(), passed: false, error: Some("x\r\n\ty\\".into()), duration_ms: 7, kind: "fuzz", fuzz_cases: Some(3), note: None, values: None };
        let passed = TestResult { path: path.clone(), passed: true, error: None, duration_ms: 0, kind: "model", fuzz_cases: None, note: Some("a\tb".into()), values: None };
        for e in [
            TestEvent::Start(path.clone()), TestEvent::Passed(path), TestEvent::Error("e\n".into()),
            TestEvent::NotSelected { other_shard: true }, TestEvent::NotSelected { other_shard: false },
            TestEvent::Restart, TestEvent::End, TestEvent::Result(failed), TestEvent::Result(passed),
        ] {
            let line = e.to_line();
            assert_eq!(line.matches('\n').count(), 1, "{line:?}");
            assert_eq!(TestEvent::from_line(&line), Some(e));
        }
        assert_eq!(TestEvent::from_line("result\tunit\tok"), None);
    }

    #[test]
    fn cada_teste_corre_numa_so_parte_e_as_partes_ficam_equilibradas() {
        for n in [1u32, 2, 3, 4, 7] {
            let mut per_shard = vec![0; n as usize];
            for t in 0..1000 {
                let path = vec!["suite".to_string(), format!("teste {t}")];
                let runs = |i: &u32| Selection { shard: Some((*i, n)), ..Default::default() }.pick("a_test.az", &path, &[]) == Pick::Run;
                let parts: Vec<u32> = (1..=n).filter(runs).collect();
                assert_eq!(parts.len(), 1, "teste {t} em {n} partes: {parts:?}");
                per_shard[parts[0] as usize - 1] += 1;
            }
            let fair = 1000 / n as usize;
            assert!(per_shard.iter().all(|c| *c > fair / 2 && *c < fair * 2), "{n} partes: {per_shard:?}");
        }
    }

    #[test]
    fn o_filtro_procura_no_nome_completo_e_soma_se_a_etiqueta() {
        let path = ["soma".to_string(), "zeros".to_string()];
        let tags = ["lento".to_string()];
        let s = |f: &[&str], t: &[&str]| Selection {
            filters: f.iter().map(|x| x.to_string()).collect(),
            tags: t.iter().map(|x| x.to_string()).collect(),
            shard: None,
            models: false,
        }.pick("a.az", &path, &tags);
        for (f, t) in [(&["zer"][..], &[][..]), (&["soma › zeros"], &[]), (&["x", "soma"], &[]), (&[], &["y", "lento"]), (&["zeros"], &["lento"])] {
            assert_eq!(s(f, t), Pick::Run, "{f:?} {t:?}");
        }
        for (f, t) in [(&["Zeros"][..], &[][..]), (&[], &["lent"]), (&["zeros"], &["rede"]), (&["x"], &["lento"])] {
            assert_eq!(s(f, t), Pick::Filtered, "{f:?} {t:?}");
        }
    }

    #[test]
    fn duracoes() {
        for (s, ms) in [("500ms", 500), ("30s", 30_000), ("2m", 120_000), ("1500ms", 1500)] {
            assert_eq!(parse_duration(s), Ok(Duration::from_millis(ms)));
        }
        assert_eq!(show_duration(Duration::from_millis(1500)), "1500ms");
        assert_eq!(show_duration(Duration::from_secs(90)), "90s");
        for s in ["", "30", "s", "1h", "0s", "-1s", "1.5s", "99999999999999999999s", "18446744073709551615m"] {
            assert!(parse_duration(s).is_err(), "{s}");
        }
    }
}
