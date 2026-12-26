//! `ayize bench <ficheiro>`: mede as `fn bench_*` de um programa.
//!
//! PORQUÊ vários processos: dentro de um processo as amostras saem muito parecidas, e o intervalo de
//! confiança fica estreito de mais. Com 2 % de variação entre processos, comparar duas corridas de um só
//! processo acusava diferença em mais de metade das vezes sem nada ter mudado. Aqui cada ronda é um
//! processo novo, contribui com um valor por benchmark, e a estatística é sobre esses valores (a mesma do
//! `bench compare`: mediana, IC de 95 % por bootstrap com seed fixa).
//!
//! Uma regressão exige as duas coisas: intervalos que não se sobrepõem, e uma diferença acima do limite.

use crate::bench_compare::{cpu_model, cv_pct, git_commit, jnum, jopt, jstat, jstr, platform, stat, str_of, verdict, Stat};
use ayize_interp::bench::{Plan, Round};
use ayize_stdlib::json::{self, Json};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

const SCHEMA: &str = "ayize.bench/1";
/// Acima disto, uma medição lê-se como ordem de grandeza (metodologia, §3).
pub(crate) const UNSTABLE_CV_PCT: f64 = 10.0;

pub struct Opts {
    pub filter: Option<String>,
    pub sizes: Vec<i64>,
    pub target_ms: u64,
    pub rounds: usize,
    pub out: Option<String>,
    pub save_baseline: Option<String>,
    pub baseline: Option<String>,
    pub threshold_pct: f64,
}

/// Um benchmark com as amostras de todas as rondas.
struct Bench {
    name: String,
    size: Option<i64>,
    samples: Vec<f64>,
    iters: Vec<i64>,
    /// `(alocações, bytes)` por iteração, da primeira ronda.
    allocs: Option<(f64, f64)>,
    error: Option<String>,
}

impl Bench {
    fn label(&self) -> String {
        label(&self.name, self.size)
    }
}

fn label(name: &str, size: Option<i64>) -> String {
    match size {
        Some(n) => format!("{name} n={n}"),
        None => name.to_string(),
    }
}

// ───────────────────────────── uma ronda (processo filho) ─────────────────────────────

/// Mede uma ronda e escreve-a em `result`. O stdout não serve: é onde o programa medido escreve.
pub fn worker(path: &str, o: &Opts, round: usize, result: &str) -> ExitCode {
    let plan = Plan {
        target: Duration::from_millis(o.target_ms),
        filter: o.filter.clone(),
        sizes: o.sizes.clone(),
        round,
    };
    let doc = match ayize_driver::run_bench_round(path, plan) {
        Ok(r) => round_json(&r),
        Err(e) => Json::Object(vec![("error".into(), jstr(e))]),
    };
    match std::fs::write(result, json::to_string(&doc)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {result}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn round_json(r: &Round) -> Json {
    let cases = r.cases.iter().map(|c| {
        let mut kv = vec![("name".into(), jstr(&c.name)), ("size".into(), jint(c.size))];
        match &c.outcome {
            Ok(s) => {
                kv.push(("ns".into(), Json::Num(s.ns)));
                kv.push(("iters".into(), Json::Int(s.iters as i64)));
                if let Some((n, bytes)) = s.allocs {
                    kv.push(("allocs".into(), Json::Num(n)));
                    kv.push(("bytes".into(), Json::Num(bytes)));
                }
            }
            Err(e) => kv.push(("error".into(), jstr(e))),
        }
        Json::Object(kv)
    });
    Json::Object(vec![
        ("found".into(), Json::Int(r.found as i64)),
        ("call_ns".into(), Json::Num(r.call_ns)),
        ("cases".into(), Json::Array(cases.collect())),
    ])
}

fn jint(n: Option<i64>) -> Json {
    n.map(Json::Int).unwrap_or(Json::Null)
}

fn num(j: &Json, k: &str) -> Option<f64> {
    match j.get(k) {
        Some(Json::Num(x)) => Some(*x),
        Some(Json::Int(n)) => Some(*n as f64),
        _ => None,
    }
}

fn int(j: &Json, k: &str) -> Option<i64> {
    match j.get(k) {
        Some(Json::Int(n)) => Some(*n),
        _ => None,
    }
}

fn items<'a>(j: &'a Json, k: &str) -> &'a [Json] {
    match j.get(k) {
        Some(Json::Array(v)) => v,
        _ => &[],
    }
}

/// Corre uma ronda num processo novo e lê o que ele escreveu.
fn spawn_round(path: &str, o: &Opts, round: usize, result: &Path) -> Result<Json, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find the ayize binary: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--edition").arg(ayize_sema::edition::current().as_str());
    cmd.args(["bench", path, "--worker-round", &round.to_string(), "--target-ms", &o.target_ms.to_string()]);
    cmd.arg("--worker").arg(result);
    if let Some(f) = &o.filter {
        cmd.arg(format!("--filter={f}"));
    }
    if !o.sizes.is_empty() {
        cmd.arg(format!("--sizes={}", o.sizes.iter().map(i64::to_string).collect::<Vec<_>>().join(",")));
    }
    // O que o programa escreve não é resultado, e repetia-se em cada iteração. Os erros vêem-se uma vez.
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    if round > 0 {
        cmd.stderr(Stdio::null());
    }
    let status = cmd.status().map_err(|e| format!("cannot start round {}: {e}", round + 1))?;
    if !status.success() {
        return Err(format!("round {} ended before reporting ({status})", round + 1));
    }
    let text = std::fs::read_to_string(result).map_err(|e| format!("round {} left no result: {e}", round + 1))?;
    let doc = json::parse(&text)?;
    match str_of(&doc, "error") {
        Some(e) => Err(format!("cannot load benchmarks from '{path}': {e}")),
        None => Ok(doc),
    }
}

/// Junta uma ronda às anteriores.
fn merge(all: &mut Vec<Bench>, round: &Json) -> Result<(), String> {
    for c in items(round, "cases") {
        let name = str_of(c, "name").ok_or("a round reported a benchmark without a name")?;
        let size = int(c, "size");
        let i = match all.iter().position(|b| b.name == name && b.size == size) {
            Some(i) => i,
            None => {
                let allocs = num(c, "allocs").zip(num(c, "bytes"));
                all.push(Bench { name, size, samples: vec![], iters: vec![], allocs, error: None });
                all.len() - 1
            }
        };
        let b = &mut all[i];
        match (str_of(c, "error"), num(c, "ns")) {
            (Some(e), _) => b.error = b.error.take().or(Some(e)),
            (None, Some(ns)) => {
                b.samples.push(ns);
                b.iters.push(int(c, "iters").unwrap_or(0));
            }
            (None, None) => return Err(format!("a round reported no time for `{}`", b.label())),
        }
    }
    Ok(())
}

// ───────────────────────────── o comando ─────────────────────────────

pub fn cmd_bench(path: &str, o: Opts) -> ExitCode {
    match bench(path, &o) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn check(o: &Opts) -> Result<(), String> {
    if o.rounds < 3 {
        return Err("--rounds must be at least 3: fewer give no confidence interval".into());
    }
    if o.target_ms == 0 {
        return Err("--target-ms must be at least 1".into());
    }
    if let Some(n) = o.sizes.iter().find(|n| **n < 1) {
        return Err(format!("--sizes takes positive numbers, got {n}"));
    }
    if !o.threshold_pct.is_finite() || o.threshold_pct < 0.0 {
        return Err("--threshold must be zero or a positive percentage".into());
    }
    Ok(())
}

/// `Ok(false)`: correu, mas um benchmark falhou ou piorou.
fn bench(path: &str, o: &Opts) -> Result<bool, String> {
    check(o)?;
    // Tudo o que pode recusar a corrida vem antes de medir.
    let base = o.baseline.as_deref().map(load_baseline).transpose()?;
    let save = o.save_baseline.as_deref().map(baseline_path).transpose()?;

    let load = warn_if_busy();
    let cores = cores();
    let busy = load.is_some_and(|l| is_busy(l, cores as f64));

    let tmp = std::env::temp_dir().join(format!("ayize-bench-{}.json", std::process::id()));
    let mut all: Vec<Bench> = Vec::new();
    let mut calls = Vec::new();
    let mut found = 0;
    for r in 0..o.rounds {
        let doc = spawn_round(path, o, r, &tmp);
        let _ = std::fs::remove_file(&tmp);
        let doc = doc?;
        found = int(&doc, "found").unwrap_or(0);
        calls.extend(num(&doc, "call_ns"));
        merge(&mut all, &doc)?;
        if all.is_empty() {
            break;
        }
    }
    if found == 0 {
        println!("no benchmarks found in {path} (name bench functions `fn bench_…()`)");
        // Pedir uma comparação e não a fazer não é um sucesso.
        return Ok(base.is_none() && save.is_none());
    }
    if all.is_empty() {
        return Err(format!("--filter {} matches none of the {found} benchmarks in {path}", o.filter.as_deref().unwrap_or("")));
    }
    if !o.sizes.is_empty() && all.iter().all(|b| b.size.is_none() && b.error.is_none()) {
        return Err("--sizes was given, but no benchmark takes a size (write `fn bench_x(n: int)`)".into());
    }

    let call_ns = stat(&calls).median;
    println!("{path}: {} processes, {} ms per benchmark in each", o.rounds, o.target_ms);
    let failed = print_results(&all, call_ns);
    print_growth(&all);

    let doc = report_json(path, o, &all, call_ns, load, cores);
    if let Some(p) = &o.out {
        std::fs::write(p, json::jq(&doc, 1) + "\n").map_err(|e| format!("{p}: {e}"))?;
        println!("\nraw results → {p}");
    }
    let mut ok = !failed;
    if let Some((name, base)) = o.baseline.as_deref().zip(base) {
        ok &= print_comparison(&all, name, &base, o)?;
        let meta = base.get("meta").unwrap_or(&Json::Null);
        let base_busy = num(meta, "load_before").zip(num(meta, "cores")).is_some_and(|(l, c)| is_busy(l, c));
        if busy || base_busy {
            let when = match (base_busy, busy) {
                (true, true) => "both runs",
                (true, false) => "the baseline",
                _ => "this run",
            };
            println!("\nwarning: the machine was busy during {when}; a change here may be the load, not the code. Repeat both on an idle machine");
        }
    }
    if let Some(p) = save {
        if !ok {
            return Err("baseline not saved: a benchmark failed or got slower".into());
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&p, json::jq(&doc, 1) + "\n").map_err(|e| format!("{}: {e}", p.display()))?;
        println!("\nbaseline saved → {}", p.display());
    }
    Ok(ok)
}

/// Uma duração em nanossegundos, na unidade que a deixa legível.
fn human_ns(ns: f64) -> String {
    let (x, unit) = match ns {
        n if n < 1e3 => (n, "ns"),
        n if n < 1e6 => (n / 1e3, "µs"),
        n if n < 1e9 => (n / 1e6, "ms"),
        n => (n / 1e9, "s"),
    };
    format!("{x:.*} {unit}", if x < 10.0 { 2 } else { 1 })
}

fn human_bytes(b: f64) -> String {
    match b {
        b if b < 1024.0 => format!("{b:.0} B"),
        b if b < 1024.0 * 1024.0 => format!("{:.1} KiB", b / 1024.0),
        b => format!("{:.1} MiB", b / 1024.0 / 1024.0),
    }
}

fn is_unstable(b: &Bench) -> bool {
    cv_pct(&b.samples) > UNSTABLE_CV_PCT
}

/// O tempo é sobretudo o de chamar a função, e não o do que ela faz.
fn is_mostly_call(b: &Bench, call_ns: f64) -> bool {
    stat(&b.samples).median < 2.0 * call_ns
}

/// Escreve a tabela; devolve se algum benchmark falhou.
fn print_results(all: &[Bench], call_ns: f64) -> bool {
    let width = all.iter().map(|b| b.label().chars().count()).max().unwrap_or(0);
    let mut failed = false;
    for b in all {
        let label = b.label();
        if let Some(e) = &b.error {
            failed = true;
            println!("  FAIL {label} — {e}");
            continue;
        }
        let t = stat(&b.samples);
        let allocs = match b.allocs {
            Some((0.0, _)) => "no allocs".to_string(),
            Some((n, bytes)) => format!("{n:.0} alloc{}/iter, {}", if n.round() == 1.0 { "" } else { "s" }, human_bytes(bytes)),
            None => String::new(),
        };
        println!(
            "  {label:width$}  {:>9}/iter  95% [{} – {}]  cv {:.1}%  {allocs}",
            human_ns(t.median),
            human_ns(t.lo),
            human_ns(t.hi),
            cv_pct(&b.samples),
        );
    }
    let list = |f: &dyn Fn(&Bench) -> bool| -> Vec<String> {
        all.iter().filter(|b| b.error.is_none() && f(b)).map(Bench::label).collect()
    };
    let unstable = list(&is_unstable);
    if !unstable.is_empty() {
        println!("\nwarning: unstable (cv above {UNSTABLE_CV_PCT:.0}%), read as an order of magnitude: {}", unstable.join(", "));
    }
    let calls = list(&|b| is_mostly_call(b, call_ns));
    if !calls.is_empty() {
        println!(
            "\nwarning: close to the cost of calling an empty function ({}); repeat the work inside the body: {}",
            human_ns(call_ns),
            calls.join(", ")
        );
    }
    failed
}

/// O expoente `k` de um tempo que cresce como `n^k`: o declive da recta dos mínimos quadrados em
/// logaritmos. `None` com menos de dois tamanhos diferentes.
fn growth(points: &[(f64, f64)]) -> Option<f64> {
    let logs: Vec<(f64, f64)> = points.iter().map(|(n, t)| (n.ln(), t.ln())).collect();
    let len = logs.len() as f64;
    let mx = logs.iter().map(|p| p.0).sum::<f64>() / len;
    let my = logs.iter().map(|p| p.1).sum::<f64>() / len;
    let sxx: f64 = logs.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let sxy: f64 = logs.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    (sxx > 0.0).then(|| sxy / sxx)
}

/// Os benchmarks com tamanho, cada um com os seus pontos `(n, ns)`.
fn growths(all: &[Bench]) -> Vec<(&str, f64, i64, i64)> {
    let mut names: Vec<&str> = Vec::new();
    for b in all.iter().filter(|b| b.size.is_some() && b.error.is_none()) {
        if !names.contains(&b.name.as_str()) {
            names.push(&b.name);
        }
    }
    names
        .into_iter()
        .filter_map(|name| {
            let of = all.iter().filter(|b| b.name == name && b.error.is_none());
            let points: Vec<(i64, f64)> = of.filter_map(|b| Some((b.size?, stat(&b.samples).median))).collect();
            let k = growth(&points.iter().map(|(n, t)| (*n as f64, *t)).collect::<Vec<_>>())?;
            let sizes = || points.iter().map(|p| p.0);
            Some((name, k, sizes().min()?, sizes().max()?))
        })
        .collect()
}

fn print_growth(all: &[Bench]) {
    let g = growths(all);
    if !g.is_empty() {
        println!();
    }
    for (name, k, lo, hi) in g {
        println!("  {name}: time grows about as n^{k:.2} from {lo} to {hi}");
    }
}

fn report_json(path: &str, o: &Opts, all: &[Bench], call_ns: f64, load: Option<f64>, cores: usize) -> Json {
    let (commit, dirty) = git_commit(Path::new("."));
    let meta = Json::Object(vec![
        ("tool".into(), jstr("ayize bench")),
        ("schema".into(), jstr(SCHEMA)),
        ("file".into(), jstr(path)),
        ("ayize_version".into(), jstr(env!("CARGO_PKG_VERSION"))),
        ("commit".into(), jopt(commit)),
        ("dirty".into(), Json::Bool(dirty)),
        ("platform".into(), jstr(platform())),
        ("cpu".into(), jopt(cpu_model())),
        ("cores".into(), Json::Int(cores as i64)),
        ("load_before".into(), load.map(jnum).unwrap_or(Json::Null)),
        ("rounds".into(), Json::Int(o.rounds as i64)),
        ("target_ms".into(), Json::Int(o.target_ms as i64)),
        ("call_ns".into(), jnum(call_ns)),
        ("rules".into(), jstr("one fresh process per round; each process contributes its fastest of 20 batches; median + 95% bootstrap CI over processes")),
    ]);
    let results = all.iter().map(|b| {
        let mut kv = vec![("name".into(), jstr(&b.name)), ("size".into(), jint(b.size)), ("ok".into(), Json::Bool(b.error.is_none()))];
        if let Some(e) = &b.error {
            kv.push(("error".into(), jstr(e)));
            return Json::Object(kv);
        }
        kv.extend([
            ("ns_per_iter".into(), jstat(stat(&b.samples))),
            ("cv_pct".into(), jnum(cv_pct(&b.samples))),
            ("unstable".into(), Json::Bool(is_unstable(b))),
            ("mostly_call_cost".into(), Json::Bool(is_mostly_call(b, call_ns))),
            ("allocs_per_iter".into(), b.allocs.map(|a| jnum(a.0)).unwrap_or(Json::Null)),
            ("alloc_bytes_per_iter".into(), b.allocs.map(|a| jnum(a.1)).unwrap_or(Json::Null)),
            ("samples_ns".into(), Json::Array(b.samples.iter().map(|x| jnum(*x)).collect())),
            ("iters".into(), Json::Array(b.iters.iter().map(|n| Json::Int(*n)).collect())),
        ]);
        Json::Object(kv)
    });
    let growth = growths(all).into_iter().map(|(name, k, ..)| (name.to_string(), jnum(k)));
    Json::Object(vec![
        ("meta".into(), meta),
        ("results".into(), Json::Array(results.collect())),
        ("growth_exponent".into(), Json::Object(growth.collect())),
    ])
}

/// Metade dos núcleos ocupados já chega para a velocidade da máquina mudar entre duas corridas.
fn is_busy(load: f64, cores: f64) -> bool {
    load > cores / 2.0
}

pub(crate) fn cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// Avisa se a máquina estiver ocupada, e devolve a carga.
pub(crate) fn warn_if_busy() -> Option<f64> {
    let (load, cores) = (load_average(), cores());
    if let Some(l) = load.filter(|l| is_busy(*l, cores as f64)) {
        eprintln!("warning: the machine is busy (load {l:.1} on {cores} cores); expect wide intervals");
    }
    load
}

/// A carga da máquina no último minuto; `None` onde o sistema não a dá.
#[cfg(unix)]
fn load_average() -> Option<f64> {
    extern "C" {
        fn getloadavg(out: *mut f64, n: i32) -> i32;
    }
    let mut out = [0f64; 1];
    // SAFETY: `getloadavg` escreve no máximo `n` valores, e `out` tem lugar para um.
    let n = unsafe { getloadavg(out.as_mut_ptr(), 1) };
    (n == 1).then_some(out[0])
}

#[cfg(not(unix))]
fn load_average() -> Option<f64> {
    None
}

// ───────────────────────────── baseline ─────────────────────────────

/// `.ayize/bench/<nome>.json`, a partir do directório actual.
fn baseline_path(name: &str) -> Result<PathBuf, String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name.starts_with('.') || !name.chars().all(ok) {
        return Err(format!("invalid baseline name `{name}`: use letters, digits, `-`, `_` and `.`"));
    }
    Ok(Path::new(".ayize/bench").join(format!("{name}.json")))
}

/// Lê uma baseline e recusa a de outra máquina: a diferença seria a do hardware.
fn load_baseline(name: &str) -> Result<Json, String> {
    let p = baseline_path(name)?;
    let text = std::fs::read_to_string(&p)
        .map_err(|e| format!("no baseline `{name}` ({}: {e}); create it with --save-baseline {name}", p.display()))?;
    let doc = json::parse(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    let meta = doc.get("meta").unwrap_or(&Json::Null);
    if str_of(meta, "schema").as_deref() != Some(SCHEMA) {
        return Err(format!("{} was not written by this version of `ayize bench`; save it again", p.display()));
    }
    let there = (str_of(meta, "platform").unwrap_or_default(), str_of(meta, "cpu").unwrap_or_default());
    let here = (platform(), cpu_model().unwrap_or_default());
    if there != here {
        return Err(format!(
            "baseline `{name}` was measured on another machine ({} {}, this is {} {}); times are not comparable",
            there.0, there.1, here.0, here.1
        ));
    }
    Ok(doc)
}

#[derive(Debug, PartialEq)]
enum Change {
    Slower,
    Faster,
    /// Uma diferença real, mas abaixo do limite.
    Small,
    /// Os intervalos sobrepõem-se.
    Noise,
}

fn change(now: Stat, base: Stat, threshold_pct: f64) -> Change {
    let moved = (now.median / base.median - 1.0).abs() * 100.0 > threshold_pct;
    match verdict(now, base) {
        "worse" if moved => Change::Slower,
        "better" if moved => Change::Faster,
        "tie" => Change::Noise,
        _ => Change::Small,
    }
}

fn read_stat(j: &Json) -> Option<Stat> {
    let s = j.get("ns_per_iter")?;
    let at = |i: usize| match items(s, "ci95").get(i) {
        Some(Json::Num(x)) => Some(*x),
        Some(Json::Int(n)) => Some(*n as f64),
        _ => None,
    };
    Some(Stat { median: num(s, "median")?, lo: at(0)?, hi: at(1)? })
}

/// Escreve a comparação; devolve `false` se algum benchmark piorou.
fn print_comparison(all: &[Bench], name: &str, base: &Json, o: &Opts) -> Result<bool, String> {
    let old = items(base, "results");
    let find = |b: &Bench| {
        old.iter().find(|r| str_of(r, "name").as_deref() == Some(&b.name) && int(r, "size") == b.size).and_then(read_stat)
    };
    println!("\nagainst baseline `{name}` (threshold {}%):", o.threshold_pct);
    let width = all.iter().map(|b| b.label().chars().count()).max().unwrap_or(0);
    let (mut compared, mut slower) = (0, 0);
    for b in all.iter().filter(|b| b.error.is_none()) {
        let label = b.label();
        let Some(was) = find(b) else {
            println!("  {label:width$}  not in the baseline");
            continue;
        };
        compared += 1;
        let now = stat(&b.samples);
        let text = match change(now, was, o.threshold_pct) {
            Change::Slower => {
                slower += 1;
                "SLOWER"
            }
            Change::Faster => "faster",
            Change::Small => "below the threshold",
            Change::Noise => "no difference (intervals overlap)",
        };
        let pct = (now.median / was.median - 1.0) * 100.0;
        println!("  {label:width$}  {} → {}  {pct:+.1}%  {text}", human_ns(was.median), human_ns(now.median));
    }
    // Um benchmark que desapareceu não pode passar por «nada piorou». Com filtro ou outros tamanhos, é de propósito.
    if o.filter.is_none() && o.sizes.is_empty() {
        for r in old {
            let (n, size) = (str_of(r, "name").unwrap_or_default(), int(r, "size"));
            if !all.iter().any(|b| b.name == n && b.size == size) {
                println!("  {}  only in the baseline", label(&n, size));
            }
        }
    }
    if compared == 0 {
        return Err(format!("nothing to compare: no benchmark of this run is in baseline `{name}`"));
    }
    Ok(slower == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(median: f64, lo: f64, hi: f64) -> Stat {
        Stat { median, lo, hi }
    }

    #[test]
    fn so_piora_fora_do_ruido_e_acima_do_limite() {
        let base = s(100.0, 98.0, 102.0);
        assert_eq!(change(s(110.0, 108.0, 112.0), base, 5.0), Change::Slower);
        assert_eq!(change(s(90.0, 88.0, 92.0), base, 5.0), Change::Faster);
        assert_eq!(change(s(104.0, 103.0, 105.0), base, 5.0), Change::Small, "real, mas pequena");
        assert_eq!(change(s(120.0, 101.0, 140.0), base, 5.0), Change::Noise, "grande, mas dentro do ruído");
    }

    #[test]
    fn expoente_do_crescimento() {
        let f = |k: f64| -> Vec<(f64, f64)> { [10.0, 100.0, 1000.0].iter().map(|n: &f64| (*n, 3.0 * n.powf(k))).collect() };
        for k in [0.0, 1.0, 2.0] {
            assert!((growth(&f(k)).unwrap() - k).abs() < 1e-9);
        }
        assert_eq!(growth(&[(10.0, 5.0)]), None);
        assert_eq!(growth(&[(10.0, 5.0), (10.0, 6.0)]), None);
    }

    #[test]
    fn nome_da_baseline_nao_sai_do_directorio() {
        for bad in ["", "../x", "a/b", ".x", "a b"] {
            assert!(baseline_path(bad).is_err(), "{bad}");
        }
        assert_eq!(baseline_path("main-1.2").unwrap(), Path::new(".ayize/bench/main-1.2.json"));
    }

    #[test]
    fn unidades() {
        assert_eq!(human_ns(9.876), "9.88 ns");
        assert_eq!(human_ns(12_345.0), "12.3 µs");
        assert_eq!(human_ns(2.5e9), "2.50 s");
        assert_eq!(human_bytes(1536.0), "1.5 KiB");
    }
}
