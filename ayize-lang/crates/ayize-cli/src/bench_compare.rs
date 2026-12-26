//! `ayize bench compare` e `ayize bench claims`: as provas de desempenho do LE-020.
//!
//! PORQUÊ existe: uma afirmação como "a Ayize gasta menos memória do que o Go" só vale se
//! qualquer pessoa a puder reproduzir com um comando, e se deixar de ser publicada no dia em que
//! deixar de ser verdade. `compare` prepara as referências (Rust, Go, Python e numpy) a partir das
//! fontes da suite, corre-as ao lado da Ayize com regras estatísticas fixas e escreve um JSON com as
//! amostras brutas. `claims` lê o `docs/claims.toml` e verifica cada afirmação contra esses JSON;
//! é o que a CI corre (a CI não mede: ver o ajuste aceite do LE-020).
//!
//! Regras (LE-020, ponto 2):
//! - ≥ 10 rondas por omissão; em cada ronda a ordem das implementações roda, para que nenhuma
//!   corra sempre a seguir à mesma (cache, temperatura, frequência do CPU);
//! - uma corrida de aquecimento por implementação, descartada;
//! - mediana com intervalo de confiança de 95 % por bootstrap, com seed fixa (determinista);
//! - "melhor" só quando os intervalos não se sobrepõem; o resto é "empate".
//!
//! O tempo total é o do processo inteiro. Em cada ronda mede-se também o programa vazio de cada
//! implementação (`[startup]`), e a execução é a diferença. O RSS é o pico do processo filho
//! (`wait4`). As saídas têm de ser iguais entre implementações, senão a medição é inválida.
//!
//! Só há veredicto entre pares da mesma categoria ([`category`]): um interpretador perde sempre contra
//! código nativo, e uma biblioteca ganha sempre a laços escritos à mão. Misturá-los não diz nada sobre
//! a linguagem.

use ayize_stdlib::json::{self, Json};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

/// Opções de `ayize bench compare`.
pub struct CompareOpts {
    pub dir: Option<String>,
    pub suites: Vec<String>,
    /// Vazio: as [`DEFAULT_REFERENCES`].
    pub against: Vec<String>,
    /// O interpretador das referências `python` e `numpy`.
    pub python: String,
    pub workloads: Vec<String>,
    pub rounds: usize,
    pub out: Option<String>,
}

/// A fonte de cada implementação de um programa, relativa ao directório da suite.
#[derive(Default)]
struct Sources(Vec<(&'static str, String)>);

impl Sources {
    fn read(j: &Json) -> Sources {
        Sources(IMPLS.iter().filter_map(|k| Some((*k, str_of(j, k)?))).collect())
    }
    fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, s)| s.as_str())
    }
}

/// Um workload da `suite.toml`.
struct Workload {
    name: String,
    suite: String,
    sources: Sources,
    /// O que se mede é a biblioteca, e não a linguagem.
    library: bool,
    /// Referências que não fazem o mesmo tipo de trabalho.
    asymmetric: Vec<String>,
    note: Option<String>,
}

/// A `suite.toml`, menos a parte de rede.
struct Suite {
    workloads: Vec<Workload>,
    /// O programa vazio de cada implementação.
    startup: Sources,
}

/// Uma implementação pronta a correr.
struct Variant {
    imp: String,
    argv: Vec<String>,
    /// A fonte, para reconhecer o próprio programa vazio.
    src: String,
}

/// Uma amostra: tempo de parede, pico de RSS, código de saída e stdout.
struct Sample {
    ms: f64,
    rss_kib: Option<u64>,
    code: Option<i32>,
    stdout: String,
}

/// Estatística de uma série: mediana e IC de 95 % da mediana.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub median: f64,
    pub lo: f64,
    pub hi: f64,
}

const DEFAULT_SUBDIR: &str = "docs/language-engineering/benchmarks";
/// A suite de um projecto, a que o `ayize bench init` cria.
pub const PROJECT_SUBDIR: &str = "bench";
/// O que `--against` aceita. O numpy é uma biblioteca, por isso só entra a pedido.
pub const REFERENCES: [&str; 4] = ["rust", "go", "python", "numpy"];
pub const DEFAULT_REFERENCES: [&str; 3] = ["rust", "go", "python"];
/// As chaves da `suite.toml` que dizem a fonte de uma implementação.
const IMPLS: [&str; 6] = ["rust", "go", "python", "numpy", "interp", "aot"];
const BOOTSTRAP_RESAMPLES: usize = 2000;

// ───────────────────────────── estatística ─────────────────────────────

/// Mediana (média dos dois centrais com n par). `xs` não pode estar vazio.
pub fn median(xs: &[f64]) -> f64 {
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Gerador xorshift64*: determinista e sem dependências (invariante 2).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Mediana e IC de 95 % da mediana por bootstrap percentil, com seed fixa.
pub fn stat(xs: &[f64]) -> Stat {
    let m = median(xs);
    if xs.len() < 2 {
        return Stat { median: m, lo: m, hi: m };
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut meds = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut buf = vec![0.0; xs.len()];
    for _ in 0..BOOTSTRAP_RESAMPLES {
        for b in buf.iter_mut() {
            *b = xs[rng.below(xs.len())];
        }
        meds.push(median(&buf));
    }
    meds.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| meds[((meds.len() - 1) as f64 * q).round() as usize];
    Stat { median: m, lo: at(0.025), hi: at(0.975) }
}

/// Veredicto de `a` face a `b` numa métrica em que menos é melhor.
pub fn verdict(a: Stat, b: Stat) -> &'static str {
    if a.hi < b.lo {
        "better"
    } else if a.lo > b.hi {
        "worse"
    } else {
        "tie"
    }
}

pub(crate) fn cv_pct(xs: &[f64]) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let mean = xs.iter().sum::<f64>() / xs.len() as f64;
    let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (xs.len() - 1) as f64;
    if mean == 0.0 {
        0.0
    } else {
        var.sqrt() / mean * 100.0
    }
}

/// A categoria em que se podem comparar uma variante da Ayize e uma referência, ou `None` se o par
/// misturar categorias.
fn category(library: bool, ayize: &str, reference: &str) -> Option<&'static str> {
    match (ayize, reference) {
        _ if library => Some("library"),
        ("ayize-interp", "python") => Some("interpreter"),
        ("ayize-aot", "rust" | "go") => Some("native"),
        _ => None,
    }
}

// ───────────────────────────── medição ─────────────────────────────

/// A corrida de aquecimento (page cache, dyld), que se descarta. Se o programa falhar, diz porquê: as
/// corridas medidas não guardam o stderr.
fn warm_up(v: &Variant) -> Result<(), String> {
    let out = Command::new(&v.argv[0])
        .args(&v.argv[1..])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", v.argv[0]))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(format!("{} ({}) failed: {}", v.src, v.imp, err.trim().lines().last().unwrap_or("no error message")))
}

/// Corre `argv` uma vez e mede-o. O que ele escreve fica na amostra.
fn run_once(argv: &[String]) -> Result<Sample, String> {
    let mut stdout = Vec::new();
    let (ms, exit) = run_measured(argv, &mut stdout)?;
    Ok(Sample { ms, rss_kib: exit.rss_kib, code: exit.code, stdout: String::from_utf8_lossy(&stdout).trim().to_string() })
}

/// Corre `argv` uma vez, com o stdout para `sink`, e devolve o tempo de parede (ms) e o que o sistema contou.
/// O stdout é um pipe, e não `/dev/null`, porque há programas que trabalham menos quando o reconhecem.
pub(crate) fn run_measured(argv: &[String], sink: &mut dyn std::io::Write) -> Result<(f64, Exit), String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let t0 = Instant::now();
    let mut child = cmd.spawn().map_err(|e| format!("cannot run {}: {e}", argv[0]))?;
    if let Some(mut out) = child.stdout.take() {
        std::io::copy(&mut out, sink).map_err(|e| format!("cannot read the output of {}: {e}", argv[0]))?;
    }
    let exit = wait_with_usage(&mut child)?;
    Ok((t0.elapsed().as_secs_f64() * 1e3, exit))
}

/// Como um processo acabou. `code` é `None` se um sinal o matou.
pub(crate) struct Exit {
    pub code: Option<i32>,
    pub cpu_ms: Option<f64>,
    pub rss_kib: Option<u64>,
}

/// Espera pelo filho com `wait4`, para ter o CPU e o pico de RSS DESTE processo (o `getrusage` dos
/// filhos soma o CPU de todos e dá o máximo do RSS, que não serve).
#[cfg(unix)]
fn wait_with_usage(child: &mut std::process::Child) -> Result<Exit, String> {
    #[repr(C)]
    struct Rusage {
        times: [i64; 4], // ru_utime + ru_stime (timeval de 16 bytes cada)
        maxrss: i64,
        rest: [i64; 13],
    }
    extern "C" {
        fn wait4(pid: i32, status: *mut i32, options: i32, rusage: *mut Rusage) -> i32;
    }
    let pid = child.id() as i32;
    let mut status = 0i32;
    let mut ru = Rusage { times: [0; 4], maxrss: 0, rest: [0; 13] };
    // SAFETY: `wait4` escreve só no `status` e na `rusage` que lhe passamos; a struct tem o
    // layout de `struct rusage` em Linux e macOS de 64 bits (2 timeval + 14 long).
    let r = unsafe { wait4(pid, &mut status, 0, &mut ru) };
    if r != pid {
        return Err(format!("wait4 failed for pid {pid}"));
    }
    // Em macOS os microssegundos são de 32 bits, e a outra metade da palavra é enchimento.
    let ms = |sec: i64, usec: i64| sec as f64 * 1e3 + (usec & 0xffff_ffff) as f64 / 1e3;
    Ok(Exit {
        // WIFEXITED / WEXITSTATUS (iguais em Linux e macOS).
        code: (status & 0x7f == 0).then_some((status >> 8) & 0xff),
        cpu_ms: Some(ms(ru.times[0], ru.times[1]) + ms(ru.times[2], ru.times[3])),
        // macOS reporta bytes; Linux reporta KiB.
        rss_kib: Some(if cfg!(target_os = "macos") { ru.maxrss as u64 / 1024 } else { ru.maxrss as u64 }),
    })
}

#[cfg(not(unix))]
fn wait_with_usage(child: &mut std::process::Child) -> Result<Exit, String> {
    let st = child.wait().map_err(|e| e.to_string())?;
    Ok(Exit { code: st.code(), cpu_ms: None, rss_kib: None })
}

// ───────────────────────────── suite e build ─────────────────────────────

/// Encontra o directório da suite: `--dir`, ou `docs/language-engineering/benchmarks` a subir
/// a partir do directório actual.
fn find_dir(opt: &Option<String>) -> Result<PathBuf, String> {
    if let Some(d) = opt {
        return Ok(PathBuf::from(d));
    }
    let mut cur = std::env::current_dir().map_err(|e| e.to_string())?;
    loop {
        for sub in [PROJECT_SUBDIR, DEFAULT_SUBDIR] {
            let cand = cur.join(sub);
            if cand.join("suite.toml").exists() {
                return Ok(cand);
            }
        }
        if !cur.pop() {
            return Err(format!(
                "no {PROJECT_SUBDIR}/suite.toml or {DEFAULT_SUBDIR}/suite.toml here or above; create one with \
                 `ayize bench init`, or pass --dir"
            ));
        }
    }
}

pub(crate) fn str_of(j: &Json, k: &str) -> Option<String> {
    match j.get(k) {
        Some(Json::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

/// Recusa chaves que o `compare` não conhece: um `pyton = …` desaparecia em silêncio.
fn known_keys(j: &Json, what: &str, extra: &[&str]) -> Result<(), String> {
    let Json::Object(kv) = j else { return Err(format!("{what} must be a table")) };
    match kv.iter().find(|(k, _)| !IMPLS.contains(&k.as_str()) && !extra.contains(&k.as_str())) {
        None => Ok(()),
        Some((k, _)) => Err(format!("{what}: unknown key `{k}` (available: {}, {})", IMPLS.join(", "), extra.join(", "))),
    }
}

fn read_workload(w: &Json) -> Result<Workload, String> {
    let name = str_of(w, "name").ok_or("[[workload]] without `name`")?;
    known_keys(w, &name, &["name", "suite", "category", "asymmetric", "note"])?;
    let library = match str_of(w, "category").as_deref() {
        None | Some("language") => false,
        Some("library") => true,
        Some(c) => return Err(format!("{name}: `category` is `{c}`, and must be `language` or `library`")),
    };
    let asymmetric = match w.get("asymmetric") {
        None => Vec::new(),
        Some(Json::Array(xs)) => xs
            .iter()
            .map(|x| match x {
                Json::Str(s) if REFERENCES.contains(&s.as_str()) => Ok(s.clone()),
                _ => Err(format!("{name}: `asymmetric` lists references ({})", REFERENCES.join(", "))),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(format!("{name}: `asymmetric` must be a list of references")),
    };
    let note = str_of(w, "note");
    if !asymmetric.is_empty() && note.is_none() {
        return Err(format!("{name}: an asymmetric workload needs a `note` that says why"));
    }
    let suite = str_of(w, "suite").unwrap_or_else(|| "cpu".into());
    Ok(Workload { name, suite, sources: Sources::read(w), library, asymmetric, note })
}

fn load_suite(dir: &Path) -> Result<Suite, String> {
    let p = dir.join("suite.toml");
    let src = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let at = |e: String| format!("{}: {e}", p.display());
    let root = ayize_stdlib::toml::parse(&src).map_err(|e| at(e.to_string()))?;
    let Some(Json::Array(items)) = root.get("workload") else {
        return Err(at("no [[workload]] entries".into()));
    };
    let startup = match root.get("startup") {
        None => Sources::default(),
        Some(s) => {
            known_keys(s, "[startup]", &[]).map_err(at)?;
            Sources::read(s)
        }
    };
    Ok(Suite { workloads: items.iter().map(read_workload).collect::<Result<_, _>>().map_err(at)?, startup })
}

/// Corre um comando de build; erro legível com o stderr se falhar.
fn build_step(what: &str, cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{what}: cannot start: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{what}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Primeira linha de `prog args…`, ou `None` se o programa não existir.
fn tool_version(prog: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(prog).args(args).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let s = if s.trim().is_empty() { String::from_utf8_lossy(&out.stderr).to_string() } else { s.to_string() };
    s.lines().next().map(|l| l.trim().to_string())
}

/// `rustc -C opt-level=3` de um ficheiro; devolve o caminho do executável.
fn build_rust(dir: &Path, src: &str, out: &Path) -> Result<String, String> {
    build_step(
        &format!("rustc {src}"),
        Command::new("rustc").args(["-C", "opt-level=3", "-o"]).arg(out).arg(dir.join(src)),
    )?;
    Ok(out.to_string_lossy().into())
}

/// `go build` do `main.go` de um directório, sem módulos (só a biblioteca padrão).
fn build_go(dir: &Path, src: &str, out: &Path) -> Result<String, String> {
    build_step(
        &format!("go build {src}"),
        Command::new("go")
            .args(["build", "-o"])
            .arg(out)
            .arg("main.go")
            .current_dir(dir.join(src))
            .env("GO111MODULE", "off"),
    )?;
    Ok(out.to_string_lossy().into())
}

/// O que é preciso para preparar as implementações de um programa.
struct Builder<'a> {
    dir: &'a Path,
    bin: &'a Path,
    ayize: String,
    python: &'a str,
    against: &'a [String],
}

impl Builder<'_> {
    /// Falta alguma ferramenta para as referências pedidas que têm fonte em `sources`?
    fn check_tools(&self, sources: &[&Sources]) -> Result<(), String> {
        let needs = |x: &str| self.against.iter().any(|a| a == x) && sources.iter().any(|s| s.get(x).is_some());
        if needs("rust") && tool_version("rustc", &["--version"]).is_none() {
            return Err("`rustc` not found: install Rust (https://rustup.rs) or drop `rust` from --against".into());
        }
        if needs("go") && tool_version("go", &["version"]).is_none() {
            return Err("`go` not found: install Go (https://go.dev/dl) or drop `go` from --against".into());
        }
        if (needs("python") || needs("numpy")) && python_version(self.python).is_none() {
            return Err(format!(
                "`{}` does not run: install Python 3 (https://python.org), pass --python, or drop `python` from --against",
                self.python
            ));
        }
        if needs("numpy") && numpy_version(self.python).is_none() {
            return Err(format!(
                "`{} -I` cannot import numpy: pass --python with an interpreter that has it (such as `venv/bin/python`), \
                 or drop `numpy` from --against",
                self.python
            ));
        }
        Ok(())
    }

    /// Prepara uma implementação e devolve o comando que a corre.
    fn prepare(&self, key: &str, name: &str, src: &str) -> Result<Vec<String>, String> {
        let path = self.dir.join(src);
        if !path.exists() {
            return Err(format!("{}: no such file", path.display()));
        }
        let file = path.to_string_lossy().to_string();
        let out = self.bin.join(format!("{key}_{name}"));
        Ok(match key {
            "rust" => vec![build_rust(self.dir, src, &out)?],
            "go" => vec![build_go(self.dir, src, &out)?],
            // `-I`: nem variáveis de ambiente, nem pacotes do utilizador, nem o directório actual.
            "python" | "numpy" => vec![self.python.into(), "-I".into(), file],
            "interp" => vec![self.ayize.clone(), "run".into(), file],
            _ => {
                build_step(
                    &format!("ayize build --native {src}"),
                    Command::new(&self.ayize).args(["build", "--native"]).arg(&path).arg("-o").arg(&out),
                )?;
                vec![out.to_string_lossy().into()]
            }
        })
    }

    /// As implementações de um programa. As que faltam ou não se conseguem preparar ficam de fora, com
    /// o motivo em `skipped`.
    fn variants(&self, name: &str, sources: &Sources, skipped: &mut Vec<(String, String)>) -> Vec<Variant> {
        let mut vs = Vec::new();
        for key in IMPLS {
            let (imp, wanted) = match key {
                "interp" => ("ayize-interp", true),
                "aot" => ("ayize-aot", true),
                _ => (key, self.against.iter().any(|a| a == key)),
            };
            if !wanted {
                continue;
            }
            let Some(src) = sources.get(key) else {
                // O numpy só faz sentido onde se mede uma biblioteca: a falta dele não é notícia.
                if key != "numpy" {
                    skipped.push((format!("{name}/{imp}"), format!("suite.toml has no `{key}` program")));
                }
                continue;
            };
            match self.prepare(key, name, src) {
                Ok(argv) => vs.push(Variant { imp: imp.into(), argv, src: src.into() }),
                Err(e) => skipped.push((format!("{name}/{imp}"), e)),
            }
        }
        vs
    }
}

/// A versão do Python e se o JIT está ligado, que muda o que se compara.
fn python_version(python: &str) -> Option<String> {
    let code = "import sys, platform\n\
                jit = getattr(sys, '_jit', None)\n\
                on = jit is not None and jit.is_enabled()\n\
                print(platform.python_implementation(), platform.python_version(), 'with JIT' if on else 'without JIT')";
    python_line(python, code)
}

fn numpy_version(python: &str) -> Option<String> {
    python_line(python, "import numpy; print(numpy.__version__)")
}

/// O que `python -I -c code` escreve, ou `None` se falhar.
fn python_line(python: &str, code: &str) -> Option<String> {
    let out = Command::new(python).args(["-I", "-c", code]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ───────────────────────────── host ─────────────────────────────

pub(crate) fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub(crate) fn cpu_model() -> Option<String> {
    if cfg!(target_os = "macos") {
        tool_version("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()?
            .lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split(':').nth(1))
            .map(|s| s.trim().to_string())
    }
}

pub(crate) fn git_commit(dir: &Path) -> (Option<String>, bool) {
    let rev = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let dirty = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(dir)
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);
    (rev, dirty)
}

pub(crate) fn jstr(s: impl Into<String>) -> Json {
    Json::Str(s.into())
}
pub(crate) fn jnum(x: f64) -> Json {
    Json::Num((x * 1000.0).round() / 1000.0)
}
pub(crate) fn jopt(s: Option<String>) -> Json {
    s.map(Json::Str).unwrap_or(Json::Null)
}
pub(crate) fn jstat(s: Stat) -> Json {
    Json::Object(vec![("median".into(), jnum(s.median)), ("ci95".into(), Json::Array(vec![jnum(s.lo), jnum(s.hi)]))])
}


// ───────────────────────────── rede ─────────────────────────────

/// Um workload de rede da `suite.toml` (`[[net]]`).
struct NetWorkload {
    name: String,
    sources: Sources,
    loadgen: String,
    /// `keepalive:<ligações>` ou `close:<ligações>`.
    modes: Vec<(String, usize)>,
    seconds: u64,
    note: Option<String>,
}

/// Uma ronda de carga contra um servidor fresco.
struct NetSample {
    rps: f64,
    p50_us: f64,
    p99_us: f64,
    requests: i64,
    errors: i64,
    rss_kib: Option<u64>,
}

/// Métricas em que mais é melhor (as restantes: menos é melhor).
fn higher_is_better(metric: &str) -> bool {
    metric == "rps"
}

fn load_net(dir: &Path) -> Result<Vec<NetWorkload>, String> {
    let p = dir.join("suite.toml");
    let src = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let root = ayize_stdlib::toml::parse(&src).map_err(|e| format!("{}: {e}", p.display()))?;
    let Some(Json::Array(items)) = root.get("net") else {
        return Ok(Vec::new());
    };
    items
        .iter()
        .map(|w| {
            let name = str_of(w, "name").ok_or("[[net]] without `name`")?;
            known_keys(w, &name, &["name", "loadgen", "modes", "seconds", "note"])?;
            let modes = match w.get("modes") {
                Some(Json::Array(ms)) => ms
                    .iter()
                    .map(|m| {
                        let s = match m {
                            Json::Str(s) => s.clone(),
                            _ => return Err(format!("{name}: `modes` must be strings")),
                        };
                        let (mode, c) = s.split_once(':').ok_or(format!("{name}: mode `{s}` is not `<mode>:<conns>`"))?;
                        if mode != "keepalive" && mode != "close" {
                            return Err(format!("{name}: mode `{mode}` must be `keepalive` or `close`"));
                        }
                        let c: usize = c.parse().map_err(|_| format!("{name}: `{c}` is not a connection count"))?;
                        Ok((mode.to_string(), c))
                    })
                    .collect::<Result<Vec<_>, String>>()?,
                _ => vec![("keepalive".into(), 32)],
            };
            let seconds = match w.get("seconds") {
                Some(Json::Int(n)) if *n > 0 => *n as u64,
                Some(Json::Num(x)) if *x >= 1.0 => *x as u64,
                None => 5,
                _ => return Err(format!("{name}: `seconds` must be a positive number")),
            };
            Ok(NetWorkload {
                loadgen: str_of(w, "loadgen").ok_or(format!("{name}: [[net]] without `loadgen`"))?,
                sources: Sources::read(w),
                note: str_of(w, "note"),
                modes,
                seconds,
                name,
            })
        })
        .collect()
}

/// Uma porta TCP livre em 127.0.0.1 (o SO escolhe; fecha-se logo para o servidor a usar).
fn free_addr() -> Result<String, String> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("cannot pick a port: {e}"))?;
    let a = l.local_addr().map_err(|e| e.to_string())?;
    Ok(a.to_string())
}

/// Um pedido real ao servidor: devolve `true` se respondeu `200` com o corpo `hello`.
fn probe_once(addr: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(sa) = addr.parse() else { return false };
    let Ok(mut c) = std::net::TcpStream::connect_timeout(&sa, std::time::Duration::from_millis(500)) else {
        return false;
    };
    let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    if c.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match c.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let r = String::from_utf8_lossy(&buf);
    r.starts_with("HTTP/1.1 200") && r.ends_with("\r\n\r\nhello")
}

/// Arranca um servidor numa morada livre e espera até responder `hello` (até 20 s).
fn start_server(v: &Variant, stderr_log: &Path) -> Result<(std::process::Child, String), String> {
    let addr = free_addr()?;
    let mut cmd = Command::new(&v.argv[0]);
    cmd.args(&v.argv[1..]);
    if v.imp != "ayize-interp" {
        cmd.arg(&addr); // Rust e Go recebem a morada como argumento; o `.az` por AYIZE_BENCH_ADDR
    }
    let log = std::fs::File::create(stderr_log).map_err(|e| format!("{}: {e}", stderr_log.display()))?;
    let mut child = cmd
        .env("AYIZE_BENCH_ADDR", &addr)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", v.argv[0]))?;
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if probe_once(&addr) {
            return Ok((child, addr));
        }
        let exited = child.try_wait().ok().flatten().is_some();
        if exited || Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            let err = std::fs::read_to_string(stderr_log).unwrap_or_default();
            let why = if exited { "exited before answering" } else { "did not answer `hello` within 20 s" };
            return Err(format!("{} server {why}: {}", v.imp, err.trim()));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Corre o gerador de carga e lê o JSON que imprime.
fn load(loadgen: &str, addr: &str, mode: &str, conc: usize, secs: u64) -> Result<Json, String> {
    let out = Command::new(loadgen)
        .args(["-addr", addr, "-mode", mode, "-c", &conc.to_string(), "-d", &format!("{secs}s")])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run the load generator: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    json::parse(text.trim()).map_err(|e| format!("load generator printed no JSON ({e}): {}", text.trim()))
}

fn jget(j: &Json, k: &str) -> f64 {
    match j.get(k) {
        Some(Json::Num(x)) => *x,
        Some(Json::Int(x)) => *x as f64,
        _ => 0.0,
    }
}

/// Uma ronda: servidor fresco, 1 s de aquecimento, `secs` de carga medida, pico de RSS do
/// servidor no fim (`wait4` depois de o matar).
fn net_round(v: &Variant, loadgen: &str, mode: &str, conc: usize, secs: u64, log: &Path) -> Result<NetSample, String> {
    let (mut child, addr) = start_server(v, log)?;
    let run = (|| {
        load(loadgen, &addr, mode, conc, 1)?; // aquecimento: descartado
        load(loadgen, &addr, mode, conc, secs)
    })();
    let _ = child.kill();
    let rss_kib = wait_with_usage(&mut child)?.rss_kib;
    let j = run?;
    Ok(NetSample {
        rps: jget(&j, "rps"),
        p50_us: jget(&j, "p50_us"),
        p99_us: jget(&j, "p99_us"),
        requests: jget(&j, "requests") as i64,
        errors: jget(&j, "errors") as i64,
        rss_kib,
    })
}

/// A suite `net`: para cada workload e modo, `rounds` rondas por implementação, em ordem
/// rotativa. Uma medição é inválida se houver erros (ligação, timeout ou estado ≠ 200).
/// Devolve o número de medições inválidas.
fn run_net(
    b: &Builder,
    nets: &[NetWorkload],
    rounds: usize,
    skipped: &mut Vec<(String, String)>,
    results: &mut Vec<Json>,
    comparisons: &mut Vec<Json>,
) -> Result<usize, String> {
    let log = b.bin.join("server-stderr.log");
    let mut invalid = 0;
    for w in nets {
        let loadgen = build_go(b.dir, &w.loadgen, &b.bin.join(format!("loadgen_{}", w.name)))
            .map_err(|e| format!("{}: the load generator does not build: {e}", w.name))?;
        let vs = b.variants(&w.name, &w.sources, skipped);
        for (mode, conc) in &w.modes {
            let id = format!("{}@{mode}:{conc}", w.name);
            eprintln!("{id} ({} rounds × {} servers × {} s) …", rounds, vs.len(), w.seconds);
            let mut samples: Vec<Vec<NetSample>> = vs.iter().map(|_| Vec::new()).collect();
            for r in 0..rounds {
                for k in 0..vs.len() {
                    let i = (k + r) % vs.len();
                    samples[i].push(net_round(&vs[i], &loadgen, mode, *conc, w.seconds, &log)?);
                }
            }
            let mut stats = Vec::new();
            for (v, ss) in vs.iter().zip(&samples) {
                let col = |f: fn(&NetSample) -> f64| ss.iter().map(f).collect::<Vec<f64>>();
                let rps = col(|s| s.rps);
                let p50 = col(|s| s.p50_us);
                let p99 = col(|s| s.p99_us);
                let rss: Vec<f64> = ss.iter().filter_map(|s| s.rss_kib.map(|k| k as f64)).collect();
                let errors: i64 = ss.iter().map(|s| s.errors).sum();
                let requests: i64 = ss.iter().map(|s| s.requests).sum();
                let ok = errors == 0 && requests > 0;
                if !ok {
                    invalid += 1;
                }
                let (t_rps, t_p50, t_p99) = (stat(&rps), stat(&p50), stat(&p99));
                let m = if rss.is_empty() { None } else { Some(stat(&rss)) };
                eprintln!(
                    "  {:13} {:>9.0} req/s [{:.0}–{:.0}]  p50 {:>6.0} µs  p99 {:>7.0} µs  rss {}{}",
                    v.imp,
                    t_rps.median,
                    t_rps.lo,
                    t_rps.hi,
                    t_p50.median,
                    t_p99.median,
                    m.map(|m| format!("{:.1} MiB", m.median / 1024.0)).unwrap_or_else(|| "n/a".into()),
                    if ok { String::new() } else { format!("  INVALID ({errors} errors)") }
                );
                results.push(Json::Object(vec![
                    ("workload".into(), jstr(&id)),
                    ("suite".into(), jstr("net")),
                    ("impl".into(), jstr(&v.imp)),
                    ("ok".into(), Json::Bool(ok)),
                    ("mode".into(), jstr(mode)),
                    ("conns".into(), Json::Int(*conc as i64)),
                    ("seconds".into(), Json::Int(w.seconds as i64)),
                    ("requests".into(), Json::Int(requests)),
                    ("errors".into(), Json::Int(errors)),
                    ("rps".into(), jstat(t_rps)),
                    ("p50_us".into(), jstat(t_p50)),
                    ("p99_us".into(), jstat(t_p99)),
                    ("rss_kib".into(), m.map(jstat).unwrap_or(Json::Null)),
                    ("samples_rps".into(), Json::Array(rps.iter().map(|x| jnum(*x)).collect())),
                    ("samples_p99_us".into(), Json::Array(p99.iter().map(|x| jnum(*x)).collect())),
                    ("samples_rss_kib".into(), Json::Array(rss.iter().map(|x| Json::Int(*x as i64)).collect())),
                    ("note".into(), jopt(w.note.clone())),
                ]));
                stats.push((v.imp.clone(), t_rps, t_p99, m, ok));
            }
            for (a, ra, pa, ma, oka) in stats.iter().filter(|s| s.0.starts_with("ayize")) {
                for (b, rb, pb, mb, okb) in stats.iter().filter(|s| !s.0.starts_with("ayize")) {
                    let rss = match (ma, mb) {
                        (Some(x), Some(y)) => jstr(verdict(*x, *y)),
                        _ => Json::Null,
                    };
                    comparisons.push(Json::Object(vec![
                        ("workload".into(), jstr(&id)),
                        ("category".into(), jstr("library")), // `http.serve` contra `net/http` e a std do Rust
                        ("impl".into(), jstr(a)),
                        ("against".into(), jstr(b)),
                        ("note".into(), jopt(w.note.clone())),
                        ("valid".into(), Json::Bool(*oka && *okb)),
                        ("rps".into(), jstr(verdict(*rb, *ra))), // mais é melhor
                        ("rps_ratio".into(), jnum(ra.median / rb.median)),
                        ("p99".into(), jstr(verdict(*pa, *pb))),
                        ("rss".into(), rss),
                    ]));
                }
            }
        }
    }
    Ok(invalid)
}

// ───────────────────────────── compare ─────────────────────────────

/// `ayize bench compare`.
pub fn cmd_compare(o: CompareOpts) -> ExitCode {
    match compare(o) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: ayize bench compare: {e}");
            ExitCode::FAILURE
        }
    }
}

fn compare(mut o: CompareOpts) -> Result<(), String> {
    // Uma referência ignorada em silêncio dava um relatório sem ela e exit 0.
    if let Some(a) = o.against.iter().find(|a| !REFERENCES.contains(&a.as_str())) {
        return Err(format!("unknown reference `{a}` in --against (available: {})", REFERENCES.join(", ")));
    }
    if o.rounds < 3 {
        return Err("--rounds must be at least 3 (LE-020 asks for 10)".into());
    }
    let dir = find_dir(&o.dir)?;
    let suite = load_suite(&dir)?;
    let ws: Vec<&Workload> = suite
        .workloads
        .iter()
        .filter(|w| o.suites.is_empty() || o.suites.iter().any(|s| s == &w.suite || s == "all"))
        .filter(|w| o.workloads.is_empty() || o.workloads.contains(&w.name))
        .collect();
    let wants_net = o.suites.is_empty() || o.suites.iter().any(|s| s == "net" || s == "all");
    let nets: Vec<NetWorkload> = if wants_net {
        load_net(&dir)?
            .into_iter()
            .filter(|w| o.workloads.is_empty() || o.workloads.contains(&w.name))
            .collect()
    } else {
        Vec::new()
    };
    if ws.is_empty() && nets.is_empty() {
        return Err("no workload matches --suite/--workloads".into());
    }
    let sources: Vec<&Sources> = ws.iter().map(|w| &w.sources).chain(nets.iter().map(|w| &w.sources)).collect();
    if let Some(a) = o.against.iter().find(|a| sources.iter().all(|s| s.get(a).is_none())) {
        return Err(format!("no selected workload has a `{a}` program in {}", dir.join("suite.toml").display()));
    }
    if o.against.is_empty() {
        o.against = DEFAULT_REFERENCES.map(String::from).to_vec();
    }
    let bin = std::env::temp_dir().join(format!("ayize-bench-compare-{}", std::process::id()));
    let ayize = std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy().to_string();
    let b = Builder { dir: &dir, bin: &bin, ayize, python: &o.python, against: &o.against };
    b.check_tools(&sources)?;
    std::fs::create_dir_all(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let done = measure(&b, &suite, &ws, &nets, o.rounds);
    let _ = std::fs::remove_dir_all(&bin);
    let Measured { results, comparisons, skipped, invalid, load } = done?;

    let (commit, dirty) = git_commit(&dir);
    let meta = Json::Object(vec![
        ("tool".into(), jstr("ayize bench compare")),
        ("schema".into(), Json::Int(2)),
        ("ayize_version".into(), jstr(env!("CARGO_PKG_VERSION"))),
        ("commit".into(), jopt(commit)),
        ("dirty".into(), Json::Bool(dirty)),
        (
            "unix_time".into(),
            Json::Int(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
            ),
        ),
        ("platform".into(), jstr(platform())),
        ("cpu".into(), jopt(cpu_model())),
        ("load_before".into(), load.map(jnum).unwrap_or(Json::Null)),
        ("rustc".into(), jopt(tool_version("rustc", &["--version"]))),
        ("go".into(), jopt(tool_version("go", &["version"]))),
        ("python".into(), jopt(python_version(&o.python))),
        ("numpy".into(), jopt(numpy_version(&o.python))),
        ("rounds".into(), Json::Int(o.rounds as i64)),
        ("bootstrap_resamples".into(), Json::Int(BOOTSTRAP_RESAMPLES as i64)),
        (
            "rules".into(),
            jstr("warm-up 1 run per impl (net: 1 s of load on each fresh server); rotating order per round; median + 95% bootstrap CI; better/worse only without CI overlap; run = total - empty program, paired per round; verdicts only within a category (interpreter: ayize-interp vs python; native: ayize-aot vs rust, go; library)"),
        ),
        (
            "skipped".into(),
            Json::Array(skipped.iter().map(|(w, why)| jstr(format!("{w}: {why}"))).collect()),
        ),
    ]);
    let doc = Json::Object(vec![
        ("meta".into(), meta),
        ("results".into(), Json::Array(results.clone())),
        ("comparisons".into(), Json::Array(comparisons.clone())),
    ]);
    let text = json::jq(&doc, 1);

    print_verdicts(&comparisons, &results);
    match &o.out {
        Some(p) => {
            std::fs::write(p, text + "\n").map_err(|e| format!("{p}: {e}"))?;
            eprintln!("\nraw results → {p}");
        }
        None => println!("{text}"),
    }
    if invalid > 0 {
        return Err(format!("{invalid} measurement(s) invalid (exit≠0 or outputs differ); see above"));
    }
    Ok(())
}

/// O que `measure` devolve.
struct Measured {
    results: Vec<Json>,
    comparisons: Vec<Json>,
    skipped: Vec<(String, String)>,
    invalid: usize,
    load: Option<f64>,
}

/// A estatística de uma implementação num workload.
struct Summary {
    imp: String,
    ok: bool,
    total: Stat,
    startup: Option<Stat>,
    run: Option<Stat>,
    rss: Option<Stat>,
}

/// Prepara e mede tudo o que foi escolhido.
fn measure(b: &Builder, suite: &Suite, ws: &[&Workload], nets: &[NetWorkload], rounds: usize) -> Result<Measured, String> {
    eprintln!("building programs in {} …", b.bin.display());
    let mut skipped = Vec::new();
    let variants: Vec<Vec<Variant>> = ws.iter().map(|w| b.variants(&w.name, &w.sources, &mut skipped)).collect();
    // Só os programas vazios das implementações que vão correr; o que lhes faltar não é um workload a menos.
    let used = |imp: &str| variants.iter().flatten().any(|v| v.imp == imp);
    let mut empty = Vec::new();
    for v in b.variants("startup", &suite.startup, &mut Vec::new()).into_iter().filter(|v| used(&v.imp)) {
        empty.push(v);
    }
    for (what, why) in &skipped {
        eprintln!("skipped {what}: {}", why.lines().next().unwrap_or_default());
    }
    let load = crate::bench_run::warn_if_busy();
    // Antes de medir seja o que for: um programa avariado não deita fora o que já se mediu.
    for v in empty.iter().chain(variants.iter().flatten()) {
        warm_up(v)?;
    }
    let mut m = Measured { results: Vec::new(), comparisons: Vec::new(), skipped, invalid: 0, load };
    for (w, vs) in ws.iter().zip(&variants) {
        if !vs.is_empty() {
            measure_workload(w, vs, &empty, rounds, &mut m)?;
        }
    }
    m.invalid += run_net(b, nets, rounds, &mut m.skipped, &mut m.results, &mut m.comparisons)?;
    Ok(m)
}

/// Mede um workload em todas as implementações e junta os resultados a `m`.
fn measure_workload(w: &Workload, vs: &[Variant], empty: &[Variant], rounds: usize, m: &mut Measured) -> Result<(), String> {
    eprintln!("{} ({rounds} rounds × {} implementations) …", w.name, vs.len());
    // O próprio programa vazio não tem execução para separar.
    let empty_of = |v: &Variant| empty.iter().find(|e| e.imp == v.imp && e.src != v.src);
    let mut samples: Vec<Vec<Sample>> = vs.iter().map(|_| Vec::new()).collect();
    let mut startups: Vec<Vec<f64>> = vs.iter().map(|_| Vec::new()).collect();
    for r in 0..rounds {
        for k in 0..vs.len() {
            let i = (k + r) % vs.len(); // ordem rotativa
            if let Some(e) = empty_of(&vs[i]) {
                startups[i].push(run_once(&e.argv)?.ms);
            }
            samples[i].push(run_once(&vs[i].argv)?);
        }
    }
    let first = &samples[0][0].stdout;
    let same = samples.iter().flatten().all(|s| s.stdout == *first);
    if !same {
        for (v, ss) in vs.iter().zip(&samples) {
            eprintln!("  {:13} printed {:?}", v.imp, ss[0].stdout.chars().take(60).collect::<String>());
        }
    }
    let mut sums = Vec::new();
    for ((v, ss), st) in vs.iter().zip(&samples).zip(&startups) {
        let ms: Vec<f64> = ss.iter().map(|s| s.ms).collect();
        let rss: Vec<f64> = ss.iter().filter_map(|s| s.rss_kib.map(|k| k as f64)).collect();
        let run: Vec<f64> = ms.iter().zip(st).map(|(t, s)| t - s).collect();
        let some = |xs: &[f64]| (!xs.is_empty()).then(|| stat(xs));
        let ok = ss.iter().all(|s| s.code == Some(0)) && same;
        m.invalid += usize::from(!ok);
        let s = Summary { imp: v.imp.clone(), ok, total: stat(&ms), startup: some(st), run: some(&run), rss: some(&rss) };
        let split = match (s.startup, s.run) {
            (Some(a), Some(r)) => format!("  = startup {:.1} + run {:.1} [{:.1}–{:.1}]", a.median, r.median, r.lo, r.hi),
            _ => String::new(),
        };
        eprintln!(
            "  {:13} {:>8.1} ms [{:.1}–{:.1}]{split}  cv {:.1}%  rss {}{}",
            s.imp,
            s.total.median,
            s.total.lo,
            s.total.hi,
            cv_pct(&ms),
            s.rss.map(|m| format!("{:.1} MiB", m.median / 1024.0)).unwrap_or_else(|| "n/a".into()),
            if ok { "" } else { "  INVALID (exit≠0 or different stdout)" }
        );
        let nums = |xs: &[f64]| Json::Array(xs.iter().map(|x| jnum(*x)).collect());
        m.results.push(Json::Object(vec![
            ("workload".into(), jstr(&w.name)),
            ("suite".into(), jstr(&w.suite)),
            ("impl".into(), jstr(&s.imp)),
            ("ok".into(), Json::Bool(ok)),
            ("stdout".into(), jstr(ss[0].stdout.chars().take(80).collect::<String>())),
            ("time_ms".into(), jstat(s.total)),
            ("startup_ms".into(), s.startup.map(jstat).unwrap_or(Json::Null)),
            ("run_ms".into(), s.run.map(jstat).unwrap_or(Json::Null)),
            ("cv_pct".into(), jnum(cv_pct(&ms))),
            ("rss_kib".into(), s.rss.map(jstat).unwrap_or(Json::Null)),
            ("samples_ms".into(), nums(&ms)),
            ("samples_startup_ms".into(), nums(st)),
            ("samples_rss_kib".into(), Json::Array(rss.iter().map(|x| Json::Int(*x as i64)).collect())),
            ("note".into(), jopt(w.note.clone())),
        ]));
        sums.push(s);
    }
    for a in sums.iter().filter(|s| s.imp.starts_with("ayize")) {
        for b in sums.iter().filter(|s| !s.imp.starts_with("ayize")) {
            if let Some(cat) = category(w.library, &a.imp, &b.imp) {
                m.comparisons.push(compare_pair(w, cat, a, b));
            }
        }
    }
    Ok(())
}

/// O veredicto de um par. `run` fica a null se a execução não se distinguir do arranque: um rácio de dois
/// valores perto de zero não diz nada.
fn compare_pair(w: &Workload, cat: &str, a: &Summary, b: &Summary) -> Json {
    let pair = |x: Option<Stat>, y: Option<Stat>| match (x, y) {
        (Some(x), Some(y)) if x.lo > 0.0 && y.lo > 0.0 => (jstr(verdict(x, y)), jnum(x.median / y.median)),
        _ => (Json::Null, Json::Null),
    };
    let (run, run_ratio) = pair(a.run, b.run);
    let (startup, startup_ratio) = pair(a.startup, b.startup);
    let (time, time_ratio) = pair(Some(a.total), Some(b.total));
    let (rss, rss_ratio) = pair(a.rss, b.rss);
    Json::Object(vec![
        ("workload".into(), jstr(&w.name)),
        ("category".into(), jstr(cat)),
        ("impl".into(), jstr(&a.imp)),
        ("against".into(), jstr(&b.imp)),
        ("valid".into(), Json::Bool(a.ok && b.ok)),
        ("asymmetric".into(), Json::Bool(w.asymmetric.contains(&b.imp))),
        ("run".into(), run),
        ("run_ratio".into(), run_ratio),
        ("startup".into(), startup),
        ("startup_ratio".into(), startup_ratio),
        ("time".into(), time),
        ("time_ratio".into(), time_ratio),
        ("rss".into(), rss),
        ("rss_ratio".into(), rss_ratio),
        ("note".into(), jopt(w.note.clone())),
    ])
}

/// Os veredictos por categoria, com a nota de cada workload ao lado, e o que ficou por comparar.
fn print_verdicts(comparisons: &[Json], results: &[Json]) {
    let get = |c: &Json, k: &str| str_of(c, k).unwrap_or_default();
    eprintln!("\nayize vs reference: `better`/`worse` only when the 95% intervals do not overlap (ratio below 1 = ayize uses less)");
    for (cat, title) in [
        ("interpreter", "interpreter vs interpreter"),
        ("native", "native vs native"),
        ("library", "library vs library"),
    ] {
        let of: Vec<&Json> = comparisons.iter().filter(|c| get(c, "category") == cat).collect();
        if of.is_empty() {
            continue;
        }
        eprintln!("\n{title}");
        for (i, c) in of.iter().enumerate() {
            // Uma medição inválida não tem veredicto.
            let shown = matches!(c.get("valid"), Some(Json::Bool(true)));
            let metric = |k: &str| {
                let ratio = match c.get(&format!("{k}_ratio")) {
                    Some(Json::Num(x)) if *x < 0.1 => format!(" ({x:.3}×)"),
                    Some(Json::Num(x)) => format!(" ({x:.2}×)"),
                    _ => String::new(),
                };
                str_of(c, k).map(|v| format!("  {k} {v}{ratio}")).unwrap_or_default()
            };
            let text = match (shown, c.get("rps").is_some()) {
                (false, _) => "  INVALID, no verdict".into(),
                (_, true) => ["rps", "p99", "rss"].map(metric).concat(),
                _ => ["run", "startup", "time", "rss"].map(metric).concat().replace("  time ", "  total "),
            };
            let mark = if matches!(c.get("asymmetric"), Some(Json::Bool(true))) { "  ASYMMETRIC" } else { "" };
            eprintln!("  {:12} {} vs {}{text}{mark}", get(c, "workload"), get(c, "impl"), get(c, "against"));
            let last = of.get(i + 1).is_none_or(|n| get(n, "workload") != get(c, "workload"));
            if let (true, Some(n)) = (last, str_of(c, "note")) {
                eprintln!("  {:12} note: {n}", "");
            }
        }
    }
    let compared = |w: &str| comparisons.iter().any(|c| get(c, "workload") == w);
    let mut alone: Vec<String> = results.iter().map(|r| get(r, "workload")).filter(|w| !compared(w)).collect();
    alone.dedup();
    if !alone.is_empty() {
        eprintln!("\nno verdict (no two implementations in the same category): {}", alone.join(", "));
    }
}

// ───────────────────────────── claims ─────────────────────────────

/// Uma afirmação do `claims.toml`, já avaliada.
#[derive(Debug)]
pub struct ClaimCheck {
    pub id: String,
    pub pass: bool,
    pub detail: String,
}

fn find_stat(res: &Json, workload: &str, imp: &str, metric: &str) -> Result<(Stat, bool), String> {
    let Some(Json::Array(rs)) = res.get("results") else {
        return Err("results file has no `results`".into());
    };
    let r = rs
        .iter()
        .find(|r| str_of(r, "workload").as_deref() == Some(workload) && str_of(r, "impl").as_deref() == Some(imp))
        .ok_or_else(|| format!("no result for {workload}/{imp}"))?;
    let key = match metric {
        "rss" => "rss_kib",
        "time" => "time_ms",
        other => other, // rede: rps, p50_us, p99_us
    };
    let s = r.get(key).ok_or_else(|| format!("{workload}/{imp}: no `{key}`"))?;
    let num = |j: Option<&Json>| match j {
        Some(Json::Num(x)) => Some(*x),
        Some(Json::Int(x)) => Some(*x as f64),
        _ => None,
    };
    let median = num(s.get("median")).ok_or_else(|| format!("{workload}/{imp}: `{key}` has no median"))?;
    let (lo, hi) = match s.get("ci95") {
        Some(Json::Array(v)) if v.len() == 2 => (num(v.first()).unwrap_or(median), num(v.get(1)).unwrap_or(median)),
        _ => return Err(format!("{workload}/{imp}: `{key}` has no ci95")),
    };
    let ok = matches!(r.get("ok"), Some(Json::Bool(true)));
    Ok((Stat { median, lo, hi }, ok))
}

/// Avalia uma afirmação contra os resultados já lidos.
pub fn check_claim(c: &Json, res: &Json, version: &str) -> ClaimCheck {
    let id = str_of(c, "id").unwrap_or_else(|| "<no id>".into());
    let fail = |d: String| ClaimCheck { id: id.clone(), pass: false, detail: d };
    let field = |k: &str| str_of(c, k).ok_or_else(|| format!("claim is missing `{k}`"));
    let (workload, imp, against, metric, relation, platform_want) = match (
        field("workload"),
        field("impl"),
        field("against"),
        field("metric"),
        field("relation"),
        field("platform"),
    ) {
        (Ok(a), Ok(b), Ok(c2), Ok(d), Ok(e), Ok(f)) => (a, b, c2, d, e, f),
        (a, b, c2, d, e, f) => {
            let e = [a, b, c2, d, e, f].into_iter().find_map(|x| x.err()).unwrap_or_default();
            return fail(e);
        }
    };
    let meta = res.get("meta");
    let got_platform = meta.and_then(|m| str_of(m, "platform")).unwrap_or_default();
    if got_platform != platform_want {
        return fail(format!("results are for `{got_platform}`, claim is for `{platform_want}`"));
    }
    let got_version = meta.and_then(|m| str_of(m, "ayize_version")).unwrap_or_default();
    if got_version != version {
        return fail(format!(
            "results were measured with ayize {got_version}, this is {version}: re-run `ayize bench compare` before the release"
        ));
    }
    if matches!(meta.and_then(|m| m.get("dirty")), Some(Json::Bool(true))) {
        return fail("results were measured on a dirty working tree".into());
    }
    let (a, oka) = match find_stat(res, &workload, &imp, &metric) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    let (b, okb) = match find_stat(res, &workload, &against, &metric) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    if !(oka && okb) {
        return fail(format!("{workload}: the measurement is marked invalid (exit≠0 or outputs differ)"));
    }
    let ratio = a.median / b.median;
    let summary = format!(
        "{metric} {imp} {:.1} [{:.1}–{:.1}] vs {against} {:.1} [{:.1}–{:.1}], ratio {ratio:.2}",
        a.median, a.lo, a.hi, b.median, b.lo, b.hi
    );
    // Em `rps` mais é melhor; nas outras métricas (tempo, RSS, latência) menos é melhor.
    let v = if higher_is_better(&metric) { verdict(b, a) } else { verdict(a, b) };
    let want_ratio = match c.get("ratio") {
        Some(Json::Num(r)) => Some(*r),
        Some(Json::Int(r)) => Some(*r as f64),
        _ => None,
    };
    let pass = match relation.as_str() {
        "better" => v == "better",
        "not_worse" => v != "worse",
        "ratio_le" | "ratio_ge" => match want_ratio {
            Some(r) if relation == "ratio_le" => ratio <= r,
            Some(r) => ratio >= r,
            None => return fail(format!("relation `{relation}` needs a numeric `ratio`")),
        },
        other => return fail(format!("unknown relation `{other}` (better | not_worse | ratio_le | ratio_ge)")),
    };
    ClaimCheck { id, pass, detail: format!("{relation}: {summary}") }
}

/// `ayize bench claims`: verifica `docs/claims.toml`. Exit 1 se alguma afirmação falhar.
pub fn cmd_claims(file: Option<&str>) -> ExitCode {
    match claims(file) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: ayize bench claims: {e}");
            ExitCode::FAILURE
        }
    }
}

fn claims(file: Option<&str>) -> Result<bool, String> {
    let path = match file {
        Some(f) => PathBuf::from(f),
        None => {
            let mut cur = std::env::current_dir().map_err(|e| e.to_string())?;
            loop {
                if cur.join("docs/claims.toml").exists() {
                    break cur.join("docs/claims.toml");
                }
                if !cur.pop() {
                    return Err("docs/claims.toml not found above the current directory; pass a path".into());
                }
            }
        }
    };
    let base = path.parent().and_then(Path::parent).unwrap_or(Path::new(".")).to_path_buf();
    let src = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let root = ayize_stdlib::toml::parse(&src).map_err(|e| format!("{}: {e}", path.display()))?;
    let items = match root.get("claim") {
        Some(Json::Array(v)) => v.clone(),
        _ => Vec::new(),
    };
    if items.is_empty() {
        println!("{}: no claims", path.display());
        return Ok(true);
    }
    let mut all_ok = true;
    for c in &items {
        let check = match str_of(c, "results") {
            None => ClaimCheck {
                id: str_of(c, "id").unwrap_or_default(),
                pass: false,
                detail: "claim is missing `results`".into(),
            },
            Some(r) => {
                let rp = base.join(&r);
                match std::fs::read_to_string(&rp)
                    .map_err(|e| format!("{}: {e}", rp.display()))
                    .and_then(|s| json::parse(&s).map_err(|e| format!("{}: {e}", rp.display())))
                {
                    Ok(res) => check_claim(c, &res, env!("CARGO_PKG_VERSION")),
                    Err(e) => ClaimCheck { id: str_of(c, "id").unwrap_or_default(), pass: false, detail: e },
                }
            }
        };
        println!("{} {} — {}", if check.pass { "PASS" } else { "FAIL" }, check.id, check.detail);
        all_ok &= check.pass;
    }
    if !all_ok {
        eprintln!(
            "\nA claim no longer holds. Fix the regression, re-measure with `ayize bench compare`, or remove the claim \
             from docs/claims.toml and from every page that states it (LE-020)."
        );
    }
    Ok(all_ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mediana_par_e_impar() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), 2.5);
    }

    #[test]
    fn bootstrap_determinista_e_contem_a_mediana() {
        let xs: Vec<f64> = (0..12).map(|i| 100.0 + (i * 7 % 5) as f64).collect();
        let a = stat(&xs);
        assert_eq!(a, stat(&xs), "seed fixa: o mesmo IC em todas as corridas");
        assert!(a.lo <= a.median && a.median <= a.hi);
    }

    #[test]
    fn rps_mais_e_melhor() {
        assert!(higher_is_better("rps"));
        assert!(!higher_is_better("p99_us") && !higher_is_better("rss") && !higher_is_better("time"));
        // o fixture com `time_ms` renomeado para `rps`: a ayize tem 9× mais pedidos/s do que o go
        let text = json::to_string(&results("macos-aarch64", "9.9.9", 900.0, 100.0)).replace("time_ms", "rps");
        let r = json::parse(&text).unwrap();
        let claim = |rel: &str, ratio: Option<f64>| {
            let mut kv = vec![
                ("id".into(), jstr("c")),
                ("platform".into(), jstr("macos-aarch64")),
                ("workload".into(), jstr("fib")),
                ("impl".into(), jstr("ayize-aot")),
                ("against".into(), jstr("go")),
                ("metric".into(), jstr("rps")),
                ("relation".into(), jstr(rel)),
            ];
            if let Some(x) = ratio {
                kv.push(("ratio".into(), Json::Num(x)));
            }
            Json::Object(kv)
        };
        assert!(check_claim(&claim("better", None), &r, "9.9.9").pass);
        assert!(check_claim(&claim("ratio_ge", Some(5.0)), &r, "9.9.9").pass);
        assert!(!check_claim(&claim("ratio_ge", Some(10.0)), &r, "9.9.9").pass);
    }

    #[test]
    fn as_categorias_nao_se_misturam() {
        assert_eq!(category(false, "ayize-interp", "python"), Some("interpreter"));
        assert_eq!(category(false, "ayize-aot", "go"), Some("native"));
        for (a, b) in [("ayize-interp", "rust"), ("ayize-interp", "go"), ("ayize-aot", "python"), ("ayize-interp", "numpy")] {
            assert_eq!(category(false, a, b), None, "{a} vs {b}");
        }
        assert_eq!(category(true, "ayize-interp", "numpy"), Some("library"));
    }

    /// Uma execução que não se distingue do arranque não tem rácio.
    #[test]
    fn execucao_dentro_do_ruido_nao_tem_veredicto() {
        let s = |m: f64, lo: f64, hi: f64| Stat { median: m, lo, hi };
        let sum = |imp: &str, run: Stat| Summary {
            imp: imp.into(),
            ok: true,
            total: s(10.0, 9.0, 11.0),
            startup: Some(s(9.0, 8.0, 10.0)),
            run: Some(run),
            rss: None,
        };
        let w = read_workload(&json::parse(r#"{"name":"w"}"#).unwrap()).unwrap();
        let c = compare_pair(&w, "native", &sum("ayize-aot", s(0.1, -0.2, 0.3)), &sum("go", s(1.0, 0.9, 1.1)));
        assert_eq!((c.get("run"), c.get("run_ratio")), (Some(&Json::Null), Some(&Json::Null)));
        assert_eq!(str_of(&c, "time").as_deref(), Some("tie"));
    }

    #[test]
    fn veredicto_so_sem_sobreposicao() {
        let s = |m: f64, lo: f64, hi: f64| Stat { median: m, lo, hi };
        assert_eq!(verdict(s(10.0, 9.0, 11.0), s(20.0, 19.0, 21.0)), "better");
        assert_eq!(verdict(s(20.0, 19.0, 21.0), s(10.0, 9.0, 11.0)), "worse");
        assert_eq!(verdict(s(10.0, 9.0, 12.0), s(11.5, 11.0, 13.0)), "tie");
    }

    fn results(platform: &str, version: &str, a_ms: f64, b_ms: f64) -> Json {
        let r = |imp: &str, m: f64| {
            json::parse(&format!(
                r#"{{"workload":"fib","impl":"{imp}","ok":true,"time_ms":{{"median":{m},"ci95":[{},{}]}}}}"#,
                m * 0.98,
                m * 1.02
            ))
            .unwrap()
        };
        Json::Object(vec![
            (
                "meta".into(),
                json::parse(&format!(r#"{{"platform":"{platform}","ayize_version":"{version}","dirty":false}}"#)).unwrap(),
            ),
            ("results".into(), Json::Array(vec![r("ayize-aot", a_ms), r("go", b_ms)])),
        ])
    }

    fn claim(relation: &str, extra: &str) -> Json {
        ayize_stdlib::toml::parse(&format!(
            "[[claim]]\nid = \"t\"\nplatform = \"macos-aarch64\"\nworkload = \"fib\"\nimpl = \"ayize-aot\"\n\
             against = \"go\"\nmetric = \"time\"\nrelation = \"{relation}\"\n{extra}"
        ))
        .unwrap()
        .get("claim")
        .and_then(|c| if let Json::Array(v) = c { v.first().cloned() } else { None })
        .unwrap()
    }

    #[test]
    fn afirmacao_verdadeira_passa() {
        let res = results("macos-aarch64", "1.0.0", 5.0, 6.0);
        assert!(check_claim(&claim("better", ""), &res, "1.0.0").pass);
        assert!(check_claim(&claim("ratio_le", "ratio = 1.0"), &res, "1.0.0").pass);
    }

    /// LE-020, validação: uma afirmação falsa injectada de propósito tem de falhar.
    #[test]
    fn afirmacao_falsa_injectada_falha() {
        let res = results("macos-aarch64", "1.0.0", 6.0, 5.0);
        let c = check_claim(&claim("better", ""), &res, "1.0.0");
        assert!(!c.pass, "{c:?}");
        assert!(!check_claim(&claim("ratio_le", "ratio = 1.1"), &res, "1.0.0").pass);
    }

    #[test]
    fn resultados_desactualizados_ou_de_outra_plataforma_falham() {
        let res = results("macos-aarch64", "1.0.0", 5.0, 6.0);
        assert!(check_claim(&claim("better", ""), &res, "1.1.0").detail.contains("re-run"));
        let res = results("linux-x86_64", "1.0.0", 5.0, 6.0);
        assert!(!check_claim(&claim("better", ""), &res, "1.0.0").pass);
    }
}
