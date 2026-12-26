//! `ayize bench <ficheiro>`: mede as `fn bench_*` de um programa.
//!
//! PORQUÊ vários processos: dentro de um processo as amostras saem muito parecidas, e o intervalo de
//! confiança fica estreito de mais. Com 2 % de variação entre processos, comparar duas corridas de um só
//! processo acusava diferença em mais de metade das vezes sem nada ter mudado. Aqui cada ronda é um
//! processo novo, contribui com um valor por benchmark, e a estatística é sobre esses valores (a mesma do
//! `bench compare`: mediana, IC de 95 % por bootstrap com seed fixa).
//!
//! Uma regressão exige as duas coisas: intervalos que não se sobrepõem, e uma diferença acima do limite.

use crate::bench_compare::{cpu_model, cv_pct, jnum, jstat, jstr, platform, stat, str_of, tool_version, verdict, Stat};
use crate::bench_env::{self, Env};
use crate::bench_report::{bench_group, human_ns, items, num, stat_of};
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
    /// Outro `ayize`, que corre os mesmos benchmarks em rondas alternadas com este.
    pub base_ayize: Option<String>,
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

fn int(j: &Json, k: &str) -> Option<i64> {
    match j.get(k) {
        Some(Json::Int(n)) => Some(*n),
        _ => None,
    }
}

/// Corre uma ronda num processo novo e lê o que ele escreveu.
fn spawn_round(exe: &Path, path: &str, o: &Opts, round: usize, result: &Path) -> Result<Json, String> {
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

/// As rondas de um dos binários.
struct Run {
    exe: PathBuf,
    all: Vec<Bench>,
    calls: Vec<f64>,
    found: i64,
}

impl Run {
    fn new(exe: PathBuf) -> Run {
        Run { exe, all: Vec::new(), calls: Vec::new(), found: 0 }
    }
}

/// O caminho absoluto e a versão do `ayize` de base. Um binário que não corre dá aqui o erro, e não a meio da
/// primeira ronda.
fn base_binary(exe: &str) -> Result<(PathBuf, String), String> {
    // Absoluto: sem `/`, o sistema procurava-o no PATH, e podia medir-se outro binário.
    let path = Path::new(exe).canonicalize().ok().filter(|p| p.is_file());
    let path = path.ok_or_else(|| format!("--base-ayize: `{exe}` is not a file"))?;
    let version = tool_version(&path.to_string_lossy(), &["--version"]).filter(|v| v.starts_with("ayize "));
    Ok((path, version.ok_or_else(|| format!("--base-ayize: `{exe}` is not an ayize binary"))?))
}

/// `Ok(false)`: correu, mas um benchmark falhou ou piorou.
fn bench(path: &str, o: &Opts) -> Result<bool, String> {
    check(o)?;
    // Tudo o que pode recusar a corrida vem antes de medir.
    let base = o.baseline.as_deref().map(load_baseline).transpose()?;
    let save = o.save_baseline.as_deref().map(baseline_path).transpose()?;

    let base_ayize = o.base_ayize.as_deref().map(base_binary).transpose()?;

    let env = bench_env::check();
    let here = std::env::current_exe().map_err(|e| format!("cannot find the ayize binary: {e}"))?;
    let mut runs = vec![Run::new(here)];
    runs.extend(base_ayize.iter().map(|(exe, _)| Run::new(exe.clone())));

    let tmp = std::env::temp_dir().join(format!("ayize-bench-{}.json", std::process::id()));
    for r in 0..o.rounds {
        for k in 0..runs.len() {
            let i = (k + r) % runs.len(); // ordem alternada: o que a máquina mudar toca aos dois
            let run = &mut runs[i];
            let doc = spawn_round(&run.exe, path, o, r, &tmp);
            let _ = std::fs::remove_file(&tmp);
            let doc = doc.map_err(|e| if i == 0 { e } else { format!("base ayize: {e}") })?;
            run.found = int(&doc, "found").unwrap_or(0);
            run.calls.extend(num(&doc, "call_ns"));
            merge(&mut run.all, &doc)?;
        }
        if runs[0].all.is_empty() {
            break;
        }
    }
    let base_run = if runs.len() > 1 { runs.pop() } else { None };
    let Some(Run { all, calls, found, .. }) = runs.pop() else { return Err("no round ran".into()) };
    if found == 0 {
        println!("no benchmarks found in {path} (name bench functions `fn bench_…()`)");
        // Pedir uma comparação e não a fazer não é um sucesso.
        return Ok(base.is_none() && save.is_none() && base_run.is_none());
    }
    if all.is_empty() {
        return Err(format!("--filter {} matches none of the {found} benchmarks in {path}", o.filter.as_deref().unwrap_or("")));
    }
    if !o.sizes.is_empty() && all.iter().all(|b| b.size.is_none() && b.error.is_none()) {
        return Err("--sizes was given, but no benchmark takes a size (write `fn bench_x(n: int)`)".into());
    }

    let call_ns = stat(&calls).median;
    println!("{path}: {} processes, {} ms per benchmark in each", o.rounds, o.target_ms);
    let mut doc = report_json(path, o, &all, call_ns, &env);
    let failed = print_results(&all, call_ns, &doc);
    print_growth(&all);

    let against = match (&base_run, o.baseline.as_deref().zip(base)) {
        (Some(b), _) => {
            let version = base_ayize.map(|(_, v)| v).unwrap_or_default();
            Some((format!("the base `{version}`"), report_json(path, o, &b.all, call_ns, &env)))
        }
        (None, Some((name, b))) => Some((format!("baseline `{name}`"), b)),
        (None, None) => None,
    };
    // Um benchmark que falha na base não se pode comparar, e calá-lo parecia que passou.
    for b in base_run.iter().flat_map(|r| &r.all) {
        if let Some(e) = &b.error {
            println!("  the base fails {} — {e}", b.label());
        }
    }
    let changes = against.as_ref().map(|(_, b)| compare(&all, b, o)).unwrap_or_default();
    add_changes(&mut doc, against.as_ref().map(|(n, _)| n), &changes);
    if let Some(p) = &o.out {
        std::fs::write(p, json::jq(&doc, 1) + "\n").map_err(|e| format!("{p}: {e}"))?;
        println!("\nraw results → {p}");
    }
    let mut ok = !failed;
    if let Some((name, base)) = &against {
        ok &= print_comparison(&all, name, base, &changes, o)?;
        let meta = base.get("meta").unwrap_or(&Json::Null);
        let base_busy = num(meta, "load_before").zip(num(meta, "cores")).is_some_and(|(l, c)| bench_env::is_busy(l, c));
        if env.busy() || base_busy {
            let when = match (base_busy, env.busy()) {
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

fn is_unstable(b: &Bench) -> bool {
    cv_pct(&b.samples) > UNSTABLE_CV_PCT
}

/// O tempo é sobretudo o de chamar a função, e não o do que ela faz.
fn is_mostly_call(b: &Bench, call_ns: f64) -> bool {
    stat(&b.samples).median < 2.0 * call_ns
}

/// Escreve a tabela; devolve se algum benchmark falhou.
fn print_results(all: &[Bench], call_ns: f64, doc: &Json) -> bool {
    print!("{}", bench_group(doc).text());
    let mut failed = false;
    for b in all {
        if let Some(e) = &b.error {
            failed = true;
            println!("  FAIL {} — {e}", b.label());
        }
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

fn report_json(path: &str, o: &Opts, all: &[Bench], call_ns: f64, env: &Env) -> Json {
    let mut meta = env.meta("ayize bench", jstr(SCHEMA), Path::new("."), o.rounds);
    meta.extend([
        ("file".into(), jstr(path)),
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
        ("meta".into(), Json::Object(meta)),
        ("results".into(), Json::Array(results.collect())),
        ("growth_exponent".into(), Json::Object(growth.collect())),
    ])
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
    let here = Json::Object(vec![
        ("platform".into(), jstr(platform())),
        ("cpu".into(), cpu_model().map(jstr).unwrap_or(Json::Null)),
        ("cores".into(), Json::Int(bench_env::cores() as i64)),
    ]);
    if !bench_env::same_machine(meta, &here) {
        return Err(format!(
            "baseline `{name}` was measured on another machine ({}; this is {}); times are not comparable",
            bench_env::machine(meta),
            bench_env::machine(&here)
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

/// Um benchmark medido dos dois lados.
struct Compared {
    name: String,
    size: Option<i64>,
    before: Stat,
    after: Stat,
    change: Change,
}

impl Change {
    fn label(&self) -> &'static str {
        match self {
            Change::Slower => "SLOWER",
            Change::Faster => "faster",
            Change::Small => "below the threshold",
            Change::Noise => "no difference (intervals overlap)",
        }
    }
}

fn compare(all: &[Bench], base: &Json, o: &Opts) -> Vec<Compared> {
    let one = |b: &Bench| {
        let same = |r: &&Json| str_of(r, "name").as_deref() == Some(&b.name) && int(r, "size") == b.size;
        let before = stat_of(items(base, "results").iter().find(same)?, "ns_per_iter")?;
        let after = stat(&b.samples);
        Some(Compared { name: b.name.clone(), size: b.size, before, after, change: change(after, before, o.threshold_pct) })
    };
    all.iter().filter(|b| b.error.is_none()).filter_map(one).collect()
}

/// Junta a comparação ao JSON, para o `ayize bench report` a mostrar.
fn add_changes(doc: &mut Json, against: Option<&String>, changes: &[Compared]) {
    let (Json::Object(kv), Some(name)) = (doc, against) else { return };
    if let Some((_, Json::Object(meta))) = kv.iter_mut().find(|(k, _)| k == "meta") {
        meta.push(("against".into(), jstr(name)));
    }
    let row = |c: &Compared| {
        Json::Object(vec![
            ("name".into(), jstr(&c.name)),
            ("size".into(), jint(c.size)),
            ("before".into(), jstat(c.before)),
            ("after".into(), jstat(c.after)),
            ("ratio".into(), jnum(c.after.median / c.before.median)),
            ("change".into(), jstr(c.change.label())),
        ])
    };
    kv.push(("comparisons".into(), Json::Array(changes.iter().map(row).collect())));
}

/// Escreve a comparação; devolve `false` se algum benchmark piorou.
fn print_comparison(all: &[Bench], name: &str, base: &Json, changes: &[Compared], o: &Opts) -> Result<bool, String> {
    println!("\nagainst {name} (threshold {}%):", o.threshold_pct);
    let width = all.iter().map(|b| b.label().chars().count()).max().unwrap_or(0);
    for b in all.iter().filter(|b| b.error.is_none()) {
        let label = b.label();
        let Some(c) = changes.iter().find(|c| c.name == b.name && c.size == b.size) else {
            println!("  {label:width$}  not in the base");
            continue;
        };
        let (was, now) = (c.before.median, c.after.median);
        let pct = (now / was - 1.0) * 100.0;
        println!("  {label:width$}  {} → {}  {pct:+.1}%  {}", human_ns(was), human_ns(now), c.change.label());
    }
    // Um benchmark que desapareceu não pode passar por «nada piorou». Com filtro ou outros tamanhos, é de propósito.
    if o.filter.is_none() && o.sizes.is_empty() {
        for r in items(base, "results") {
            let (n, size) = (str_of(r, "name").unwrap_or_default(), int(r, "size"));
            if !all.iter().any(|b| b.name == n && b.size == size) {
                println!("  {}  only in the base", label(&n, size));
            }
        }
    }
    if changes.is_empty() {
        return Err(format!("nothing to compare: no benchmark of this run is in {name}"));
    }
    Ok(!changes.iter().any(|c| c.change == Change::Slower))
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
}
