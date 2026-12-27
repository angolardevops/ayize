//! Ayize Test Suite — framework nativo de testes: unit, fuzz e e2e.
//!
//! Arquitectura: uma [`TestSession`] por corrida acumula os resultados de
//! `describe`/`it` de todas as tarefas. No final, o driver lê-os e formata o output.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

/// Um resultado de teste individual.
#[derive(Debug, Clone, PartialEq)]
pub struct TestResult {
    /// Caminho hierárquico: `["Suite A", "Sub B", "deve fazer X"]`.
    pub path: Vec<String>,
    pub passed: bool,
    pub error: Option<String>,
    pub duration_ms: u64,
    /// Tipo: "unit" | "fuzz" | "e2e"
    pub kind: &'static str,
    /// Para fuzz: número de casos corridos antes da falha (ou total se passou).
    pub fuzz_cases: Option<u64>,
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
    /// Quantos testes de cada caminho já correram num processo anterior do mesmo ficheiro.
    done: Mutex<HashMap<Vec<String>, usize>>,
}

impl TestSession {
    /// A sessão do processo de um ficheiro: escreve em `report` e salta o que está em `done`.
    pub fn reporting_to(report: std::fs::File, done: HashMap<Vec<String>, usize>) -> Self {
        TestSession { report: Some(Mutex::new(report)), done: Mutex::new(done), ..Default::default() }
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

    /// O teste `path` vai começar. `false` se já correu num processo anterior: não o repitas.
    pub fn begin(&self, path: &[String]) -> bool {
        if let Some(n) = self.done.lock().unwrap_or_else(|e| e.into_inner()).get_mut(path) {
            if *n > 0 {
                *n -= 1;
                return false;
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
                    r.error.clone().unwrap_or_default(),
                ];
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
            "error" => Some(TestEvent::Error(f.get(1)?.clone())),
            "restart" => Some(TestEvent::Restart),
            "end" => Some(TestEvent::End),
            "result" if f.len() > 6 => {
                let kind = ["unit", "fuzz", "e2e", "skip", "todo"].into_iter().find(|k| *k == f[1])?;
                let passed = f[2] == "ok";
                Some(TestEvent::Result(TestResult {
                    passed,
                    error: (!passed).then(|| f[5].clone()),
                    duration_ms: f[3].parse().ok()?,
                    kind,
                    fuzz_cases: f[4].parse().ok(),
                    path: f.split_off(6),
                }))
            }
            _ => None,
        }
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
        let failed = TestResult { path: path.clone(), passed: false, error: Some("x\r\n\ty\\".into()), duration_ms: 7, kind: "fuzz", fuzz_cases: Some(3) };
        let passed = TestResult { path: path.clone(), passed: true, error: None, duration_ms: 0, kind: "unit", fuzz_cases: None };
        for e in [
            TestEvent::Start(path.clone()), TestEvent::Passed(path), TestEvent::Error("e\n".into()),
            TestEvent::Restart, TestEvent::End, TestEvent::Result(failed), TestEvent::Result(passed),
        ] {
            let line = e.to_line();
            assert_eq!(line.matches('\n').count(), 1, "{line:?}");
            assert_eq!(TestEvent::from_line(&line), Some(e));
        }
        assert_eq!(TestEvent::from_line("result\tunit\tok"), None);
    }
}
