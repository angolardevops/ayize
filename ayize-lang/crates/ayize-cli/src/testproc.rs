//! O executor do `ayize test`: cada ficheiro corre num processo só para ele, e vários ao mesmo tempo.
//!
//! PORQUÊ: um `os.exit(0)` num teste terminava o `ayize test` inteiro com sucesso, e os testes que já
//! tinham falhado não chegavam ao relatório. O mesmo valia para uma biblioteca nativa que rebenta ou
//! para o limite de memória. Aqui, o processo que morre reprova o teste que corria, e os que faltavam
//! correm noutro.
//!
//! Os dois processos falam por uma pasta temporária: o pai escreve `request` (uma linha por campo), e o
//! filho acrescenta a `report` um [`TestEvent`] por linha, no momento em que acontece. Não é o stdout,
//! porque esse é do programa testado.
//!
//! O relatório não depende de quantos ficheiros correm ao mesmo tempo: o que cada um escreve fica
//! guardado e sai pela ordem dos ficheiros.

use ayize_interp::{Flaky, TestOutcomeV2, TestRun};
use ayize_stdlib::testkit::{decode_fields, encode_fields, Pick, Selection, TestEvent, TestKey, TestResult, TestSession, WorkerPlan};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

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

/// O que as opções do `ayize test` pedem ao executor.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// O `--procs`: tarefas `spawn` ao mesmo tempo, dentro de cada processo.
    pub procs: Option<u16>,
    /// Quantos ficheiros correm ao mesmo tempo.
    pub jobs: usize,
    pub select: Selection,
    pub timeout: Option<Duration>,
    pub fail_fast: bool,
    /// Quantas vezes se repete um teste que falhou.
    pub retries: u32,
}

impl Default for RunOptions {
    fn default() -> Self {
        let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
        RunOptions { procs: None, jobs, select: Selection::default(), timeout: None, fail_fast: false, retries: 0 }
    }
}

/// O que aconteceu num ficheiro.
pub struct FileRun {
    pub run: TestRun,
    /// Testes que o `--filter` ou o `--tag` deixaram de fora.
    pub filtered: usize,
    /// Testes de outras partes do `--shard`.
    pub other_shards: usize,
    /// O `--fail-fast` parou-o antes do fim.
    pub stopped: bool,
    /// O que os processos escreveram, se não foi logo para o terminal.
    output: Option<Exchange>,
}

impl FileRun {
    /// Escreve no stdout e no stderr o que o programa testado lá escreveu.
    pub fn print_output(&mut self) {
        let Some(dir) = self.output.take() else { return };
        let copy = |name: &str, mut to: &mut dyn Write| {
            // Um terminal ou um pipe fechado não reprova testes.
            if let Ok(mut f) = File::open(dir.0.join(name)) {
                let _ = std::io::copy(&mut f, &mut to);
                let _ = to.flush();
            }
        };
        copy("stdout", &mut std::io::stdout());
        copy("stderr", &mut std::io::stderr());
    }
}

/// Corre os testes de `files` e chama `each` com o resultado de cada um, pela ordem de `files`. Com
/// `--fail-fast`, os que não chegaram a correr não passam por lá; devolve quantos foram.
pub fn run_files(files: &[PathBuf], opts: &RunOptions, mut each: impl FnMut(&Path, Result<FileRun, String>)) -> usize {
    let stop = AtomicBool::new(false);
    let run = |path: &Path, scan: Result<(TestRun, bool), String>, live: bool| {
        let r = scan.and_then(|(info, has_tests)| Runner::run(path, info, has_tests, opts, live, &stop));
        let failed = r.as_ref().map_or(true, |f| f.run.outcomes.iter().any(|o| !o.passed));
        if failed && opts.fail_fast {
            stop.store(true, Ordering::Relaxed);
        }
        r
    };
    let scan = |path: &Path| ayize_driver::scan_tests(&path.to_string_lossy());
    let stopped = || stop.load(Ordering::Relaxed);
    if opts.jobs <= 1 || files.len() <= 1 {
        for (i, path) in files.iter().enumerate() {
            each(path, run(path, scan(path), true));
            if stopped() {
                return files.len() - i - 1;
            }
        }
        return 0;
    }

    let scans: Vec<_> = files.iter().map(|f| scan(f)).collect();
    let is_serial = |i: &usize| matches!(&scans[*i], Ok((info, _)) if info.serial);
    let (serial, parallel): (Vec<usize>, Vec<usize>) = (0..files.len()).partition(is_serial);
    let mut results: Vec<Option<Result<FileRun, String>>> = files.iter().map(|_| None).collect();
    let mut printed = 0;
    // Mostra o que já está pronto, até ao primeiro ficheiro que ainda falta.
    let mut finish = |i: usize, r: Result<FileRun, String>| {
        results[i] = Some(r);
        while let Some(r) = results.get_mut(printed).and_then(Option::take) {
            each(&files[printed], r);
            printed += 1;
        }
        results.iter_mut().skip(printed).filter(|r| r.is_some()).count()
    };
    let mut ran = 0;
    let mut waiting = 0;
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::channel();
        let (next, parallel, scans, run, stopped) = (&next, &parallel, &scans, &run, &stopped);
        for _ in 0..opts.jobs.min(parallel.len()) {
            let tx = tx.clone();
            s.spawn(move || {
                while let Some(&i) = parallel.get(next.fetch_add(1, Ordering::Relaxed)).filter(|_| !stopped()) {
                    if tx.send((i, run(&files[i], scans[i].clone(), false))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, r) in rx {
            ran += 1;
            waiting = finish(i, r);
        }
    });
    for &i in &serial {
        if stopped() {
            break;
        }
        ran += 1;
        waiting = finish(i, run(&files[i], scans[i].clone(), false));
    }
    // Com `--fail-fast` há buracos: o que correu depois deles ainda não se mostrou.
    if waiting > 0 {
        for (path, r) in files.iter().zip(results).filter_map(|(p, r)| r.map(|r| (p, r))) {
            each(path, r);
        }
    }
    files.len() - ran
}

/// Um ficheiro a correr, em tantos processos quantos forem precisos.
struct Runner<'a> {
    path: &'a str,
    /// O nome sem a pasta.
    name: String,
    opts: &'a RunOptions,
    dir: Exchange,
    /// O que o programa escreve vai logo para o terminal.
    live: bool,
    stop: &'a AtomicBool,
    out: FileRun,
    /// Por resultado, quem é o teste; `None` se não se pode repetir.
    keys: Vec<Option<TestKey>>,
    done: HashMap<Vec<String>, usize>,
}

impl<'a> Runner<'a> {
    fn run(path: &Path, info: TestRun, has_tests: bool, opts: &'a RunOptions, live: bool, stop: &'a AtomicBool) -> Result<FileRun, String> {
        let mut out = FileRun { run: info, filtered: 0, other_shards: 0, stopped: false, output: None };
        let models = opts.select.models;
        if !has_tests || (models && out.run.models.is_empty()) {
            return Ok(out);
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // Só com `fn test_*()`, sabe-se já se algum foi escolhido: se não, poupa-se o processo.
        if !out.run.top_level && out.run.models.is_empty() {
            let picks: Vec<Pick> = out.run.functions.iter().map(|f| opts.select.pick(&name, std::slice::from_ref(f), &[])).collect();
            if !picks.contains(&Pick::Run) {
                out.filtered = picks.iter().filter(|p| **p == Pick::Filtered).count();
                out.other_shards = picks.len() - out.filtered;
                return Ok(out);
            }
        }
        let path = path.to_string_lossy();
        let mut r = Runner { path: &path, name, opts, dir: Exchange::new()?, live, stop, out, keys: Vec::new(), done: HashMap::new() };
        r.run_all()?;
        let Runner { dir, mut out, .. } = r;
        let wrote = |name: &str| std::fs::metadata(dir.0.join(name)).is_ok_and(|m| m.len() > 0);
        if wrote("stdout") || wrote("stderr") {
            out.output = Some(dir);
        }
        Ok(out)
    }

    fn run_all(&mut self) -> Result<(), String> {
        for _ in 0..MAX_PROCESSES {
            let plan = WorkerPlan { select: self.opts.select.clone(), done: self.done.clone(), fail_fast: self.opts.fail_fast, ..self.plan() };
            let Some((seen, status)) = self.process(&plan)? else {
                self.out.stopped = true;
                return Ok(());
            };
            let advanced = !seen.done.is_empty();
            // Cada processo volta a passar pelos que ficaram de fora: conta só o último.
            (self.out.filtered, self.out.other_shards) = (seen.filtered, seen.other_shards);
            let mut nth = self.done.clone();
            for (result, can_retry) in seen.results {
                let n = nth.entry(result.path.clone()).or_default();
                self.keys.push(can_retry.then(|| (result.path.clone(), *n)));
                *n += 1;
                self.out.run.outcomes.push(result.into());
            }
            for p in seen.done {
                *self.done.entry(p).or_default() += 1;
            }
            if self.opts.fail_fast && self.has_failures() {
                self.retry();
                if self.has_failures() {
                    self.out.stopped = !seen.finished;
                    return Ok(());
                }
            }
            if seen.finished {
                self.retry();
                return Ok(());
            }
            if !advanced {
                return Err(ended(&format!("{} before any test started", died(status))));
            }
        }
        Err(ended(&format!("the tests ended {MAX_PROCESSES} processes and there are still tests to run")))
    }

    fn has_failures(&self) -> bool {
        self.out.run.outcomes.iter().any(|o| !o.passed)
    }

    /// O que é igual em todos os processos deste ficheiro.
    fn plan(&self) -> WorkerPlan {
        WorkerPlan { file: self.name.clone(), timeout: self.opts.timeout, ..Default::default() }
    }

    /// Repete os testes que falharam, cada volta num processo novo. O que passar fica marcado como instável.
    fn retry(&mut self) {
        for attempt in 2..=self.opts.retries.saturating_add(1) {
            let outcomes = self.out.run.outcomes.iter().zip(&self.keys);
            let mut only: BTreeSet<TestKey> = outcomes.filter(|(o, _)| !o.passed).filter_map(|(_, k)| k.clone()).collect();
            let mut top_level = HashMap::new();
            for _ in 0..MAX_PROCESSES {
                if only.is_empty() {
                    break;
                }
                let plan = WorkerPlan { only: Some(only.iter().cloned().collect()), done: top_level.clone(), ..self.plan() };
                // Se o ficheiro já não carregar, ou não houver processo, as falhas ficam como estavam.
                let Ok(Some((seen, _))) = self.process(&plan) else { return };
                let advanced = !seen.done.is_empty();
                for (result, _) in seen.results {
                    let key = only.iter().find(|k| k.0 == result.path).cloned();
                    self.repeated(result, attempt, key.as_ref());
                    key.map(|k| only.remove(&k));
                }
                if seen.done.contains(&vec![TOP_LEVEL.to_string()]) {
                    top_level.insert(vec![TOP_LEVEL.to_string()], 1);
                }
                if seen.finished || !advanced {
                    break;
                }
            }
        }
    }

    /// Junta o resultado de uma repetição. Sem `key`, é de algo que correu com o teste repetido.
    fn repeated(&mut self, r: TestResult, attempt: u32, key: Option<&TestKey>) {
        let outcomes = &mut self.out.run.outcomes;
        let first = match key {
            Some(_) => self.keys.iter().position(|k| k.as_ref() == key).map(|i| &mut outcomes[i]),
            None => outcomes.iter_mut().find(|o| o.path == r.path && !o.passed),
        };
        match first {
            Some(first) if r.passed && key.is_some() => {
                let error = first.error.take().unwrap_or_default();
                *first = TestOutcomeV2 { flaky: Some(Flaky { attempt, error }), ..r.into() };
            }
            // A primeira falha é a que se mostra.
            Some(_) => {}
            // Falhou agora e antes não: não se esconde.
            None if !r.passed => {
                outcomes.push(r.into());
                self.keys.push(None);
            }
            None => {}
        }
    }

    /// Corre um processo. `None` se outro ficheiro falhou entretanto e o `--fail-fast` o parou.
    fn process(&self, plan: &WorkerPlan) -> Result<Option<(Seen, ExitStatus)>, String> {
        let start = |e: std::io::Error| format!("could not start the tests: {e}");
        let exe = std::env::current_exe().map_err(|e| format!("could not find the ayize executable: {e}"))?;
        std::fs::write(self.dir.0.join("request"), request(self.path, self.opts.procs, plan)).map_err(start)?;
        std::fs::write(self.dir.0.join("report"), "").map_err(start)?;
        let mut cmd = Command::new(&exe);
        cmd.args(["--edition", &ayize_sema::edition::current().to_string(), WORKER]).arg(&self.dir.0);
        if !self.live {
            let file = |name: &str| File::options().create(true).append(true).open(self.dir.0.join(name)).map_err(start);
            cmd.stdin(Stdio::null()).stdout(file("stdout")?).stderr(file("stderr")?);
        }
        let mut child = cmd.spawn().map_err(|e| format!("could not start `{}`: {e}", exe.display()))?;
        let status = self.wait(&mut child).map_err(|e| format!("could not wait for the tests: {e}"))?;
        let report = std::fs::read(self.dir.0.join("report")).map_err(|e| format!("could not read the test report: {e}"))?;
        Ok(match status {
            Some(status) => Some((Seen::read(&String::from_utf8_lossy(&report), status)?, status)),
            None => None,
        })
    }

    /// Espera pelo processo; com `--fail-fast`, mata-o se outro ficheiro falhar (`None`).
    fn wait(&self, child: &mut Child) -> std::io::Result<Option<ExitStatus>> {
        if !self.opts.fail_fast || self.live {
            return child.wait().map(Some);
        }
        let mut pause = Duration::from_millis(1);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if self.stop.load(Ordering::Relaxed) {
                child.kill()?;
                child.wait()?;
                return Ok(None);
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(20));
        }
    }
}

/// O nome, no relatório, das instruções de topo do ficheiro.
const TOP_LEVEL: &str = "top level";

/// O erro de um processo que acabou antes do tempo.
fn ended(msg: &str) -> String {
    format!("[{}] {msg}", ayize_stdlib::codes::Code::E0620.as_str())
}

/// O que se leu do relatório de um processo.
struct Seen {
    /// Cada resultado, e se o teste se pode repetir. As instruções de topo não: se pararam a meio, há
    /// testes que não chegaram a registar-se, e passar à segunda escondia-os.
    results: Vec<(TestResult, bool)>,
    /// Os testes que ficaram com resultado.
    done: Vec<Vec<String>>,
    filtered: usize,
    other_shards: usize,
    /// Não falta nada.
    finished: bool,
}

impl Seen {
    fn read(report: &str, status: ExitStatus) -> Result<Seen, String> {
        let mut seen = Seen { results: Vec::new(), done: Vec::new(), filtered: 0, other_shards: 0, finished: false };
        let mut open: Vec<Vec<String>> = Vec::new();
        let mut restart = false;
        // `false` se não tinha começado (p.ex. a falha de uma tarefa depois de o teste dela acabar).
        let close = |open: &mut Vec<Vec<String>>, p: &[String]| match open.iter().rposition(|o| o == p) {
            Some(i) => {
                open.remove(i);
                true
            }
            None => false,
        };
        let is_top_level = |p: &[String]| p == [TOP_LEVEL];
        for event in report.lines().filter_map(TestEvent::from_line) {
            match event {
                TestEvent::Start(p) => open.push(p),
                TestEvent::Passed(p) => {
                    close(&mut open, &p);
                    seen.done.push(p);
                }
                TestEvent::Result(r) => {
                    let started = close(&mut open, &r.path);
                    seen.done.push(r.path.clone());
                    let can_retry = started && !is_top_level(&r.path);
                    seen.results.push((r, can_retry));
                }
                TestEvent::NotSelected { other_shard: true } => seen.other_shards += 1,
                TestEvent::NotSelected { other_shard: false } => seen.filtered += 1,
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
                let can_retry = !is_top_level(&path);
                seen.results.push((TestResult { path, passed: false, error, duration_ms: 0, kind: "unit", fuzz_cases: None, note: None, values: None }, can_retry));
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

/// O pedido a um processo: o ficheiro, o que as opções do comando fixaram e o que há para correr.
fn request(path: &str, procs: Option<u16>, plan: &WorkerPlan) -> String {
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
    line(&["name", &plan.file]);
    plan.select.filters.iter().for_each(|f| line(&["filter", f]));
    plan.select.tags.iter().for_each(|t| line(&["tag", t]));
    if let Some((i, n)) = plan.select.shard {
        line(&["shard", &i.to_string(), &n.to_string()]);
    }
    if plan.select.models {
        line(&["models"]);
    }
    if plan.fail_fast {
        line(&["fail-fast"]);
    }
    if let Some(t) = plan.timeout {
        line(&["timeout", &t.as_millis().to_string()]);
    }
    let mut test = |tag: &str, n: usize, path: &[String]| {
        let n = n.to_string();
        line(&[&[tag, n.as_str()][..], &path.iter().map(String::as_str).collect::<Vec<_>>()].concat());
    };
    plan.done.iter().for_each(|(path, n)| test("done", *n, path));
    plan.only.iter().flatten().for_each(|(path, n)| test("only", *n, path));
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
    let mut plan = WorkerPlan::default();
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
                plan.done.insert(path.to_vec(), n.parse().map_err(|_| "invalid request")?);
            }
            ("only", [n, path @ ..]) => {
                let key = (path.to_vec(), n.parse().map_err(|_| "invalid request")?);
                plan.only.get_or_insert_with(Default::default).insert(key);
            }
            ("name", [n]) => plan.file = n.clone(),
            ("filter", [f]) => plan.select.filters.push(f.clone()),
            ("tag", [t]) => plan.select.tags.push(t.clone()),
            ("shard", [i, n]) => {
                let num = |s: &String| s.parse().map_err(|_| "invalid request");
                plan.select.shard = Some((num(i)?, num(n)?));
            }
            ("models", []) => plan.select.models = true,
            ("fail-fast", []) => plan.fail_fast = true,
            ("timeout", [ms]) => plan.timeout = Some(Duration::from_millis(ms.parse().map_err(|_| "invalid request")?)),
            _ => return Err("invalid request".to_string()),
        }
    }
    if let Some(p) = ffi {
        ayize_ffi::policy::set(p);
    }
    let report = std::fs::OpenOptions::new().append(true).open(dir.join("report")).map_err(|e| format!("could not open the report: {e}"))?;
    ayize_driver::run_tests_reporting(&file.ok_or("invalid request")?, TestSession::reporting_to(report, plan))
}
