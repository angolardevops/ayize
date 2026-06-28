//! Ayize Test Suite — framework nativo de testes: unit, fuzz e e2e.
//!
//! Arquitectura: estado thread-local `TEST_STATE` acumula resultados durante a
//! execução de `describe`/`it`. No final, o driver lê o estado e formata o output.

use std::cell::RefCell;
use std::time::Instant;

/// Um resultado de teste individual.
#[derive(Debug, Clone)]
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

/// Estado global do test runner (thread-local, um por thread do interpretador).
#[derive(Default)]
pub struct TestState {
    /// Stack de nomes de `describe()` activos.
    pub suite_stack: Vec<String>,
    /// Todos os resultados acumulados (passed + failed).
    pub results: Vec<TestResult>,
    /// Closures `before_each` por nível de describe.
    pub before_each: Vec<Vec<crate::linalg::Tensor>>, // placeholder — handle via interp
    /// Indica se o runner foi iniciado (para detectar `it()` fora de describe).
    pub active: bool,
}

thread_local! {
    pub static TEST_STATE: RefCell<TestState> = RefCell::new(TestState::default());
}

impl TestState {
    /// Inicia uma sessão de testes.
    pub fn begin() {
        TEST_STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.results.clear();
            s.suite_stack.clear();
            s.active = true;
        });
    }

    /// Empurra um nível de describe.
    pub fn push_suite(name: String) {
        TEST_STATE.with(|s| s.borrow_mut().suite_stack.push(name));
    }

    /// Remove o último nível de describe.
    pub fn pop_suite() {
        TEST_STATE.with(|s| { s.borrow_mut().suite_stack.pop(); });
    }

    /// Regista o resultado de um `it()`.
    pub fn record(name: String, passed: bool, error: Option<String>, duration_ms: u64, kind: &'static str) {
        TEST_STATE.with(|s| {
            let mut s = s.borrow_mut();
            let mut path = s.suite_stack.clone();
            path.push(name);
            s.results.push(TestResult { path, passed, error, duration_ms, kind, fuzz_cases: None });
        });
    }

    /// Regista resultado de fuzz com o número de casos testados.
    pub fn record_fuzz(name: String, passed: bool, error: Option<String>, duration_ms: u64, cases: u64) {
        TEST_STATE.with(|s| {
            let mut s = s.borrow_mut();
            let mut path = s.suite_stack.clone();
            path.push(name);
            s.results.push(TestResult { path, passed, error, duration_ms, kind: "fuzz", fuzz_cases: Some(cases) });
        });
    }

    /// Drena todos os resultados acumulados e termina a sessão.
    pub fn drain() -> Vec<TestResult> {
        TEST_STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.active = false;
            std::mem::take(&mut s.results)
        })
    }

    /// Está dentro de um describe activo?
    pub fn is_active() -> bool {
        TEST_STATE.with(|s| s.borrow().active)
    }

    /// O caminho actual (para mensagens de erro contextuais).
    pub fn current_path() -> Vec<String> {
        TEST_STATE.with(|s| s.borrow().suite_stack.clone())
    }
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
