//! `ayize test`: cada ficheiro corre num processo só para ele.
//!
//! PORQUÊ: um `os.exit(0)` num teste terminava o `ayize test` inteiro com sucesso, e os testes que já
//! tinham falhado não chegavam ao relatório. O mesmo valia para uma biblioteca nativa que rebenta ou
//! para o limite de memória. Aqui, o processo que morre reprova o teste que corria, e os que faltavam
//! correm noutro.
//!
//! Os dois processos falam por uma pasta temporária: o pai escreve `request` (uma linha por campo), e o
//! filho acrescenta a `report` um [`TestEvent`] por linha, no momento em que acontece. Não é o stdout,
//! porque esse é do programa testado.

use ayize_interp::{TestOutcomeV2, TestRun};
use ayize_stdlib::testkit::{decode_fields, encode_fields, TestEvent, TestResult, TestSession};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

/// O subcomando escondido que o filho corre.
pub const WORKER: &str = "__test-file";

/// Um ficheiro de testes que termina o processo mais vezes do que isto não está a avançar (p.ex. um
/// teste com o nome sorteado, que nunca se reconhece como já corrido).
const MAX_PROCESSES: usize = 1000;

/// Uma pasta temporária só deste utilizador, apagada no fim.
struct Exchange(PathBuf);

impl Exchange {
    fn new() -> Result<Exchange, String> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        // `create` falha se a pasta já existir: nunca se usa uma que outro tenha preparado.
        for _ in 0..100 {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!("ayize-test-{}-{n}-{now:x}", std::process::id()));
            match b.create(&dir) {
                Ok(()) => return Ok(Exchange(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("could not create `{}`: {e}", dir.display())),
            }
        }
        Err("could not create a temporary folder for the tests".to_string())
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Corre os testes de `path`, em tantos processos quantos forem precisos. `procs` é o `--procs`.
pub fn run_file(path: &str, procs: Option<u16>) -> Result<TestRun, String> {
    let (mut run, has_tests) = ayize_driver::scan_tests(path)?;
    if !has_tests {
        return Ok(run);
    }
    let dir = Exchange::new()?;
    let exe = std::env::current_exe().map_err(|e| format!("could not find the ayize executable: {e}"))?;
    let mut done: HashMap<Vec<String>, usize> = HashMap::new();
    for _ in 0..MAX_PROCESSES {
        std::fs::write(dir.0.join("request"), request(path, procs, &done)).map_err(|e| format!("could not start the tests: {e}"))?;
        std::fs::write(dir.0.join("report"), "").map_err(|e| format!("could not start the tests: {e}"))?;
        let status = Command::new(&exe)
            .args(["--edition", &ayize_sema::edition::current().to_string(), WORKER])
            .arg(&dir.0)
            .status()
            .map_err(|e| format!("could not start `{}`: {e}", exe.display()))?;
        let report = std::fs::read(dir.0.join("report")).map_err(|e| format!("could not read the test report: {e}"))?;
        let seen = Seen::read(&String::from_utf8_lossy(&report), status)?;
        let advanced = !seen.done.is_empty();
        for p in seen.done {
            *done.entry(p).or_default() += 1;
        }
        run.outcomes.extend(seen.results.into_iter().map(TestOutcomeV2::from));
        if seen.finished {
            return Ok(run);
        }
        if !advanced {
            return Err(ended(&format!("{} before any test started", died(status))));
        }
    }
    Err(ended(&format!("the tests ended {MAX_PROCESSES} processes and there are still tests to run")))
}

/// O erro de um processo que acabou antes do tempo.
fn ended(msg: &str) -> String {
    format!("[{}] {msg}", ayize_stdlib::codes::Code::E0620.as_str())
}

/// O que se leu do relatório de um processo.
struct Seen {
    results: Vec<TestResult>,
    /// Os testes que ficaram com resultado.
    done: Vec<Vec<String>>,
    /// Não falta nada.
    finished: bool,
}

impl Seen {
    fn read(report: &str, status: ExitStatus) -> Result<Seen, String> {
        let mut seen = Seen { results: Vec::new(), done: Vec::new(), finished: false };
        let mut open: Vec<Vec<String>> = Vec::new();
        let mut restart = false;
        let close = |open: &mut Vec<Vec<String>>, p: &[String]| {
            if let Some(i) = open.iter().rposition(|o| o == p) {
                open.remove(i);
            }
        };
        for event in report.lines().filter_map(TestEvent::from_line) {
            match event {
                TestEvent::Start(p) => open.push(p),
                TestEvent::Passed(p) => {
                    close(&mut open, &p);
                    seen.done.push(p);
                }
                TestEvent::Result(r) => {
                    close(&mut open, &r.path);
                    seen.done.push(r.path.clone());
                    seen.results.push(r);
                }
                TestEvent::Error(e) => return Err(e),
                TestEvent::Restart => restart = true,
                TestEvent::End => seen.finished = true,
            }
        }
        // Morreu sem avisar: foi no último teste que começou e não acabou.
        if !seen.finished && !restart {
            if let Some(path) = open.pop() {
                let error = Some(ended(&format!("{} in the middle of the test", died(status))));
                seen.done.push(path.clone());
                seen.results.push(TestResult { path, passed: false, error, duration_ms: 0, kind: "unit", fuzz_cases: None });
            }
        }
        Ok(seen)
    }
}

/// Como o processo acabou, para uma mensagem.
fn died(status: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(s) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return format!("the process was killed by signal {s}");
    }
    match status.code() {
        Some(c) => format!("the process exited with code {c}"),
        None => "the process ended".to_string(),
    }
}

/// O pedido a um processo: o ficheiro, o que as opções do comando fixaram e o que já correu.
fn request(path: &str, procs: Option<u16>, done: &HashMap<Vec<String>, usize>) -> String {
    let mut out = String::new();
    let mut line = |fields: &[&str]| out.push_str(&encode_fields(&fields.iter().map(|f| f.to_string()).collect::<Vec<_>>()));
    line(&["file", path]);
    if ayize_interp::gc::leak_check() {
        line(&["leaks"]);
    }
    if let Some(n) = procs {
        line(&["procs", &n.to_string()]);
    }
    if let Some(p) = ayize_ffi::policy::current() {
        line(&["ffi-base", &p.base.to_string_lossy()]);
        p.allow.iter().for_each(|lib| line(&["ffi-allow", lib]));
        p.needs.iter().for_each(|(pkg, lib)| line(&["ffi-need", pkg, lib]));
    }
    for (path, n) in done {
        let n = n.to_string();
        line(&[&["done", n.as_str()][..], &path.iter().map(String::as_str).collect::<Vec<_>>()].concat());
    }
    out
}

/// O processo de um ficheiro: lê o pedido em `dir` e corre os testes.
pub fn worker(dir: &Path) -> ExitCode {
    match serve(dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "ayize test: {e}");
            ExitCode::FAILURE
        }
    }
}

fn serve(dir: &Path) -> Result<(), String> {
    let request = std::fs::read_to_string(dir.join("request")).map_err(|e| format!("could not read the request: {e}"))?;
    let mut file = None;
    let mut done = HashMap::new();
    let mut ffi: Option<ayize_ffi::policy::Policy> = None;
    for f in request.lines().map(decode_fields) {
        match (f[0].as_str(), &f[1..]) {
            ("file", [p]) => file = Some(p.clone()),
            ("leaks", []) => ayize_interp::gc::set_leak_check(true),
            ("procs", [n]) => ayize_interp::sched::set_procs(n.parse().map_err(|_| "invalid request")?),
            ("ffi-base", [b]) => ffi.get_or_insert_with(Default::default).base = b.into(),
            ("ffi-allow", [lib]) => ffi.get_or_insert_with(Default::default).allow.push(lib.clone()),
            ("ffi-need", [pkg, lib]) => ffi.get_or_insert_with(Default::default).needs.push((pkg.clone(), lib.clone())),
            ("done", [n, path @ ..]) => {
                done.insert(path.to_vec(), n.parse().map_err(|_| "invalid request")?);
            }
            _ => return Err("invalid request".to_string()),
        }
    }
    if let Some(p) = ffi {
        ayize_ffi::policy::set(p);
    }
    let report = std::fs::OpenOptions::new().append(true).open(dir.join("report")).map_err(|e| format!("could not open the report: {e}"))?;
    ayize_driver::run_tests_reporting(&file.ok_or("invalid request")?, TestSession::reporting_to(report, done))
}
