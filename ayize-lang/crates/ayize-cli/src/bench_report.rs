//! `ayize bench report`: mostra um JSON do `ayize bench`, de qualquer modo, em texto, Markdown ou HTML; com
//! dois, compara-os.
//!
//! PORQUÊ a partir do JSON: o relatório não mede nada, por isso não pode mostrar um número que o ficheiro não
//! tenha. Traz sempre a máquina, o commit e o comando que o reproduz.

use crate::bench_compare::{str_of, verdict, Stat};
use crate::bench_env::{machine, same_machine};
use ayize_stdlib::json::{self, Json};
use std::fmt::Write;
use std::process::ExitCode;

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
pub enum Format {
    Text,
    Markdown,
    Html,
}

#[derive(Clone, Copy)]
enum Unit {
    Ns,
    Ms,
    /// Pedidos por segundo: mais é melhor.
    Rps,
}

impl Unit {
    fn show(self, x: f64) -> String {
        match self {
            Unit::Ns => human_ns(x),
            Unit::Ms => human_ns(x * 1e6),
            Unit::Rps => format!("{x:.0}/s"),
        }
    }
}

struct Row {
    name: String,
    value: Stat,
    cells: Vec<String>,
    /// Uma referência (Rust, Go, Python) desenha-se a cinzento, ao lado da Ayize.
    reference: bool,
}

/// Linhas que se comparam entre si: partilham a unidade e a escala das barras.
pub struct Group {
    title: Option<String>,
    /// O que a mediana mede.
    value: &'static str,
    unit: Unit,
    cols: Vec<&'static str>,
    rows: Vec<Row>,
    note: Option<String>,
}

struct Report {
    title: String,
    facts: Vec<(&'static str, String)>,
    groups: Vec<Group>,
    /// O que não deu um número, e porquê.
    problems: Vec<String>,
    /// `(o quê, resultado)`.
    verdicts: Vec<(String, String)>,
    verdict_title: String,
}

const RULE: &str = "better/worse only when the 95% intervals do not overlap";

pub fn cmd_report(files: &[String], format: Format, out: Option<&str>) -> ExitCode {
    match render_files(files, format).and_then(|text| match out {
        Some(p) => std::fs::write(p, text).map_err(|e| format!("{p}: {e}")).map(|()| println!("report → {p}")),
        None => {
            print!("{text}");
            Ok(())
        }
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn render_files(files: &[String], format: Format) -> Result<String, String> {
    let load = |p: &String| -> Result<Json, String> {
        let text = std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
        json::parse(&text).map_err(|e| format!("{p}: {e}"))
    };
    let read = |p: &String, doc: &Json| read_report(doc).map_err(|e| format!("{p}: {e}"));
    let report = match files {
        [one] => read(one, &load(one)?)?,
        [before, after] => {
            let (a, b) = (load(before)?, load(after)?);
            let (old, new) = (read(before, &a)?, read(after, &b)?);
            let meta = |d: &Json| d.get("meta").cloned().unwrap_or(Json::Null);
            let (ma, mb) = (meta(&a), meta(&b));
            if str_of(&ma, "tool") != str_of(&mb, "tool") {
                return Err(format!("{before} and {after} come from different `ayize bench` modes; they cannot be compared"));
            }
            if !same_machine(&ma, &mb) {
                return Err(format!(
                    "{before} and {after} were measured on different machines ({} / {}); times are not comparable",
                    machine(&ma),
                    machine(&mb)
                ));
            }
            diff(old, new, before, after)?
        }
        _ => return Err("one or two JSON files expected (usage: ayize bench report result.json [newer.json])".into()),
    };
    Ok(match format {
        Format::Text => text(&report),
        Format::Markdown => markdown(&report),
        Format::Html => html(&report),
    })
}

// ───────────────────────────── ler o JSON ─────────────────────────────

pub(crate) fn num(j: &Json, k: &str) -> Option<f64> {
    match j.get(k) {
        Some(Json::Num(x)) => Some(*x),
        Some(Json::Int(n)) => Some(*n as f64),
        _ => None,
    }
}

pub(crate) fn items<'a>(j: &'a Json, k: &str) -> &'a [Json] {
    match j.get(k) {
        Some(Json::Array(v)) => v,
        _ => &[],
    }
}

/// Uma estatística guardada por `jstat`.
pub(crate) fn stat_of(j: &Json, k: &str) -> Option<Stat> {
    let s = j.get(k)?;
    let at = |i: usize| match items(s, "ci95").get(i) {
        Some(Json::Num(x)) => Some(*x),
        Some(Json::Int(n)) => Some(*n as f64),
        _ => None,
    };
    Some(Stat { median: num(s, "median")?, lo: at(0)?, hi: at(1)? })
}

fn is_true(j: &Json, k: &str) -> bool {
    matches!(j.get(k), Some(Json::Bool(true)))
}

fn read_report(doc: &Json) -> Result<Report, String> {
    let meta = doc.get("meta").ok_or("not a result of `ayize bench` (no `meta`)")?;
    let tool = str_of(meta, "tool").unwrap_or_default();
    let (groups, verdicts) = match tool.as_str() {
        "ayize bench" => (vec![bench_group(doc)], items(doc, "comparisons").iter().filter_map(bench_verdict).collect()),
        "ayize bench cmd" => (vec![cmd_group(doc)], cmd_verdicts(doc)),
        "ayize bench compare" => (compare_groups(doc), items(doc, "comparisons").iter().map(compare_verdict).collect()),
        _ => return Err(format!("not a result of `ayize bench` (tool `{tool}`)")),
    };
    let mut problems: Vec<String> = items(doc, "results")
        .iter()
        .filter_map(|r| Some(format!("FAILED {} — {}", bench_label(r), str_of(r, "error")?)))
        .collect();
    problems.extend(
        items(doc, "results")
            .iter()
            .filter(|r| r.get("workload").is_some() && !is_true(r, "ok"))
            .map(|r| format!("INVALID {} / {} (it failed, or the outputs differ)", get(r, "workload"), get(r, "impl"))),
    );
    if is_true(meta, "dirty") {
        problems.push("measured with uncommitted changes: the commit does not identify the code".into());
    }
    if let (Some(load), Some(cores)) = (num(meta, "load_before"), num(meta, "cores")) {
        if crate::bench_env::is_busy(load, cores) {
            problems.push(format!("the machine was busy (load {load:.1} on {cores} cores)"));
        }
    }
    if str_of(meta, "power").as_deref() == Some("battery") {
        problems.push("measured on battery".into());
    }
    if let Some(f) = str_of(meta, "cpu_frequency") {
        problems.push(format!("the CPU frequency could vary ({f})"));
    }
    Ok(Report {
        title: tool,
        facts: facts(meta),
        groups: groups.into_iter().filter(|g| !g.rows.is_empty()).collect(),
        problems,
        verdicts,
        verdict_title: match str_of(meta, "against") {
            Some(a) => format!("Against {a}"),
            None => format!("Verdicts ({RULE}; a ratio below 1 means less)"),
        },
    })
}

fn get(j: &Json, k: &str) -> String {
    str_of(j, k).unwrap_or_default()
}

fn facts(meta: &Json) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut add = |k, v: Option<String>| out.extend(v.filter(|s| !s.is_empty()).map(|v| (k, v)));
    add("command", str_of(meta, "command"));
    add("machine", Some(machine(meta)));
    add("system", str_of(meta, "os"));
    add("ayize", str_of(meta, "ayize_version"));
    add("commit", str_of(meta, "commit"));
    for k in ["rustc", "go", "python", "numpy"] {
        add(k, str_of(meta, k));
    }
    add("rounds", num(meta, "rounds").map(|n| n.to_string()));
    add("date", num(meta, "unix_time").filter(|t| *t > 0.0).map(|t| utc_day(t as i64)));
    out
}

/// O dia (UTC) de um instante Unix, em ISO 8601: o algoritmo `civil_from_days` de Howard Hinnant.
fn utc_day(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

fn bench_label(r: &Json) -> String {
    match num(r, "size") {
        Some(n) => format!("{} n={n}", get(r, "name")),
        None => get(r, "name"),
    }
}

/// A tabela de `ayize bench <ficheiro>`.
pub fn bench_group(doc: &Json) -> Group {
    let rows = items(doc, "results").iter().filter_map(|r| {
        let allocs = match (num(r, "allocs_per_iter"), num(r, "alloc_bytes_per_iter")) {
            (Some(0.0), _) => "none".to_string(),
            (Some(n), Some(b)) => format!("{n:.0} ({})", human_bytes(b)),
            _ => "n/a".into(),
        };
        let cells = vec![percent(num(r, "cv_pct")), allocs];
        Some(Row { name: bench_label(r), value: stat_of(r, "ns_per_iter")?, cells, reference: false })
    });
    let rows = rows.collect();
    Group { title: None, value: "time/iter", unit: Unit::Ns, cols: vec!["cv", "allocs/iter"], rows, note: None }
}

/// A tabela de `ayize bench cmd`.
pub fn cmd_group(doc: &Json) -> Group {
    let rows = items(doc, "results").iter().enumerate().filter_map(|(i, r)| {
        let cells = vec![percent(num(r, "cv_pct")), ms(stat_of(r, "cpu_ms")), mib(stat_of(r, "rss_kib"))];
        let name = format!("[{}] {}", i + 1, get(r, "command"));
        Some(Row { name, value: stat_of(r, "time_ms")?, cells, reference: false })
    });
    let rows = rows.collect();
    Group { title: None, value: "time", unit: Unit::Ms, cols: vec!["cv", "cpu", "memory"], rows, note: None }
}

fn compare_groups(doc: &Json) -> Vec<Group> {
    let all: Vec<&Json> = items(doc, "results").iter().filter(|r| is_true(r, "ok")).collect();
    let mut names: Vec<String> = Vec::new();
    for r in &all {
        let w = get(r, "workload");
        if !names.contains(&w) {
            names.push(w);
        }
    }
    let group = |w: String| {
        let of: Vec<&&Json> = all.iter().filter(|r| get(r, "workload") == w).collect();
        let note = of.iter().find_map(|r| str_of(r, "note"));
        let reference = |r: &Json| !get(r, "impl").starts_with("ayize");
        let rows = |key: &str, cells: &dyn Fn(&Json) -> Vec<String>| -> Vec<Row> {
            let row = |r: &&&Json| {
                Some(Row { name: get(r, "impl"), value: stat_of(r, key)?, cells: cells(r), reference: reference(r) })
            };
            of.iter().filter_map(row).collect()
        };
        let us = |s: Option<Stat>| s.map(|s| human_ns(s.median * 1e3)).unwrap_or_else(|| "n/a".into());
        let title = Some(w);
        if of.iter().any(|r| r.get("rps").is_some()) {
            let cells = |r: &Json| vec![us(stat_of(r, "p50_us")), us(stat_of(r, "p99_us")), mib(stat_of(r, "rss_kib"))];
            let cols = vec!["p50", "p99", "memory"];
            return Group { title, value: "requests", unit: Unit::Rps, cols, rows: rows("rps", &cells), note };
        }
        let cv = |r: &Json| percent(num(r, "cv_pct"));
        // O tempo de execução só serve de barra se todos o tiverem.
        if of.iter().all(|r| stat_of(r, "run_ms").is_some()) {
            let cells = |r: &Json| vec![ms(stat_of(r, "startup_ms")), ms(stat_of(r, "time_ms")), cv(r), mib(stat_of(r, "rss_kib"))];
            let cols = vec!["startup", "total", "cv", "memory"];
            return Group { title, value: "run", unit: Unit::Ms, cols, rows: rows("run_ms", &cells), note };
        }
        let cells = |r: &Json| vec![cv(r), mib(stat_of(r, "rss_kib"))];
        Group { title, value: "total", unit: Unit::Ms, cols: vec!["cv", "memory"], rows: rows("time_ms", &cells), note }
    };
    names.into_iter().map(group).collect()
}

/// `"  run worse (2.48×)  …"` das medidas que tiverem veredicto.
fn metrics(c: &Json, names: &[&str]) -> String {
    let one = |k: &&str| {
        let ratio = match num(c, &format!("{k}_ratio")) {
            Some(x) if x < 0.1 => format!(" ({x:.3}×)"),
            Some(x) => format!(" ({x:.2}×)"),
            None => String::new(),
        };
        let name = if *k == "time" && names.contains(&"run") { "total" } else { k };
        str_of(c, k).map(|v| format!("{name} {v}{ratio}"))
    };
    names.iter().filter_map(one).collect::<Vec<_>>().join(", ")
}

fn compare_verdict(c: &Json) -> (String, String) {
    let what = format!("{}: {} vs {}", get(c, "workload"), get(c, "impl"), get(c, "against"));
    if !is_true(c, "valid") {
        return (what, "INVALID, no verdict".into());
    }
    let names: &[&str] = if c.get("rps").is_some() { &["rps", "p99", "rss"] } else { &["run", "startup", "time", "rss"] };
    let mut text = metrics(c, names);
    if is_true(c, "asymmetric") {
        text += " — ASYMMETRIC, see the note";
    }
    (what, text)
}

fn cmd_verdicts(doc: &Json) -> Vec<(String, String)> {
    let all = items(doc, "comparisons").iter().enumerate();
    all.map(|(i, c)| (format!("[1] vs [{}]", i + 2), metrics(c, &["time", "cpu", "rss"]))).collect()
}

fn bench_verdict(c: &Json) -> Option<(String, String)> {
    let (was, now) = (stat_of(c, "before")?.median, stat_of(c, "after")?.median);
    let pct = (now / was - 1.0) * 100.0;
    Some((bench_label(c), format!("{} → {}  {pct:+.1}%  {}", human_ns(was), human_ns(now), get(c, "change"))))
}

/// O relatório de `new`, com os veredictos trocados pela comparação com `old`.
fn diff(old: Report, mut new: Report, before: &str, after: &str) -> Result<Report, String> {
    let flat = |r: &Report| -> Vec<(String, Stat, Unit)> {
        let name = |g: &Group, row: &Row| match &g.title {
            Some(t) => format!("{t}: {}", row.name),
            None => row.name.clone(),
        };
        r.groups.iter().flat_map(|g| g.rows.iter().map(move |row| (name(g, row), row.value, g.unit))).collect()
    };
    let (was, now) = (flat(&old), flat(&new));
    let mut verdicts = Vec::new();
    let mut common = 0;
    for (name, n, unit) in &now {
        let Some((_, w, _)) = was.iter().find(|(o, ..)| o == name) else {
            verdicts.push((name.clone(), format!("only in {after}")));
            continue;
        };
        common += 1;
        let v = if matches!(unit, Unit::Rps) { verdict(*w, *n) } else { verdict(*n, *w) };
        let pct = (n.median / w.median - 1.0) * 100.0;
        verdicts.push((name.clone(), format!("{} → {}  {pct:+.1}%  {v}", unit.show(w.median), unit.show(n.median))));
    }
    for (name, ..) in was.iter().filter(|(o, ..)| !now.iter().any(|(n, ..)| n == o)) {
        verdicts.push((name.clone(), format!("only in {before}")));
    }
    if common == 0 {
        return Err(format!("nothing to compare: {before} and {after} have no measurement in common"));
    }
    let mark = |p: &str, r: Report| r.problems.into_iter().map(|m| format!("{p}: {m}")).collect::<Vec<_>>();
    let commit = old.facts.iter().find(|(k, _)| *k == "commit").map(|(_, v)| v.clone());
    new.facts.extend(commit.map(|c| ("commit before", c)));
    let mut problems = mark(before, old);
    problems.extend(std::mem::take(&mut new.problems).into_iter().map(|m| format!("{after}: {m}")));
    (new.problems, new.verdicts) = (problems, verdicts);
    new.verdict_title = format!("{before} → {after} ({RULE})");
    Ok(new)
}

// ───────────────────────────── unidades ─────────────────────────────

/// Uma duração em nanossegundos, na unidade que a deixa legível.
pub(crate) fn human_ns(ns: f64) -> String {
    let (x, unit) = match ns.abs() {
        n if n < 1e3 => (ns, "ns"),
        n if n < 1e6 => (ns / 1e3, "µs"),
        n if n < 1e9 => (ns / 1e6, "ms"),
        _ => (ns / 1e9, "s"),
    };
    format!("{x:.*} {unit}", if x.abs() < 10.0 { 2 } else { 1 })
}

pub(crate) fn human_bytes(b: f64) -> String {
    match b {
        b if b < 1024.0 => format!("{b:.0} B"),
        b if b < 1024.0 * 1024.0 => format!("{:.1} KiB", b / 1024.0),
        b => format!("{:.1} MiB", b / 1024.0 / 1024.0),
    }
}

fn percent(x: Option<f64>) -> String {
    x.map(|x| format!("{x:.1}%")).unwrap_or_else(|| "n/a".into())
}

fn ms(s: Option<Stat>) -> String {
    s.map(|s| human_ns(s.median * 1e6)).unwrap_or_else(|| "n/a".into())
}

fn mib(s: Option<Stat>) -> String {
    s.map(|s| human_bytes(s.median * 1024.0)).unwrap_or_else(|| "n/a".into())
}

// ───────────────────────────── texto ─────────────────────────────

const BAR: usize = 20;
const MAX_NAME: usize = 44;

/// Uma barra de `frac` (0 a 1) da largura toda, com oitavos de carácter.
fn bar(frac: f64) -> String {
    let eighths = (frac.clamp(0.0, 1.0) * (BAR * 8) as f64).round() as usize;
    let rest = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][eighths % 8];
    let full = "█".repeat(eighths / 8) + rest;
    // Um valor que não se vê à escala do maior não é zero.
    if full.is_empty() && frac > 0.0 { "▏".into() } else { full }
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_NAME {
        return s.to_string();
    }
    s.chars().take(MAX_NAME - 1).chain(['…']).collect()
}

impl Group {
    fn header(&self) -> Vec<String> {
        [self.value, "95% interval"].iter().chain(&self.cols).map(|s| s.to_string()).collect()
    }
    fn line(&self, r: &Row) -> Vec<String> {
        let ci = format!("{} – {}", self.unit.show(r.value.lo), self.unit.show(r.value.hi));
        [self.unit.show(r.value.median), ci].into_iter().chain(r.cells.iter().cloned()).collect()
    }
    /// O fim da escala das barras, que começa em zero.
    fn scale(&self) -> f64 {
        self.rows.iter().map(|r| r.value.hi.max(r.value.median)).fold(0.0, f64::max)
    }

    /// A tabela alinhada, com uma barra por linha se houver o que comparar.
    pub fn text(&self) -> String {
        let mut lines = vec![(String::new(), self.header())];
        lines.extend(self.rows.iter().map(|r| (clip(&r.name), self.line(r))));
        let len = |s: &str| s.chars().count();
        let first = lines.iter().map(|(n, _)| len(n)).max().unwrap_or(0);
        let widths: Vec<usize> =
            (0..lines[0].1.len()).map(|i| lines.iter().map(|(_, c)| len(&c[i])).max().unwrap_or(0)).collect();
        let top = self.rows.iter().map(|r| r.value.median).fold(0.0, f64::max);
        let mut out = String::new();
        for (i, (name, cells)) in lines.iter().enumerate() {
            let mut l = format!("  {name:first$}");
            for (c, w) in cells.iter().zip(&widths) {
                let _ = write!(l, "  {c:>w$}");
            }
            if i > 0 && self.rows.len() > 1 && top > 0.0 {
                let _ = write!(l, "  {}", bar(self.rows[i - 1].value.median / top));
            }
            let _ = writeln!(out, "{}", l.trim_end());
        }
        out
    }
}

fn text(r: &Report) -> String {
    let mut out = format!("{}\n", r.title);
    for (k, v) in &r.facts {
        let _ = writeln!(out, "  {k:13} {v}");
    }
    for p in &r.problems {
        let _ = writeln!(out, "  warning: {p}");
    }
    for g in &r.groups {
        out.push('\n');
        if let Some(t) = &g.title {
            let _ = writeln!(out, "{t}");
        }
        out += &g.text();
        if let Some(n) = &g.note {
            let _ = writeln!(out, "  note: {n}");
        }
    }
    if !r.verdicts.is_empty() {
        let w = r.verdicts.iter().map(|(a, _)| clip(a).chars().count()).max().unwrap_or(0);
        let _ = writeln!(out, "\n{}", r.verdict_title);
        for (what, v) in &r.verdicts {
            let _ = writeln!(out, "  {:w$}  {v}", clip(what));
        }
    }
    out
}

// ───────────────────────────── Markdown ─────────────────────────────

fn markdown(r: &Report) -> String {
    // Um `|` parte a tabela, e um `<` ou um `*` do nome de um comando mudava o texto.
    let esc = |s: &str| {
        s.chars().fold(String::new(), |mut out, c| {
            if "|\\*_<>`[]".contains(c) {
                out.push('\\');
            }
            out.push(c);
            out
        })
    };
    let row = |cells: &[String]| format!("| {} |\n", cells.join(" | "));
    let mut out = format!("## {}\n\n", r.title);
    for (k, v) in &r.facts {
        match *k {
            "command" => _ = writeln!(out, "```bash\n{v}\n```\n"),
            _ => _ = writeln!(out, "- {k}: {}", esc(v)),
        }
    }
    for p in &r.problems {
        let _ = writeln!(out, "- **Warning:** {}", esc(p));
    }
    for g in &r.groups {
        out.push('\n');
        if let Some(t) = &g.title {
            let _ = writeln!(out, "### {}\n", esc(t));
        }
        let header: Vec<String> = [String::new()].into_iter().chain(g.header()).collect();
        out += &row(&header);
        let _ = writeln!(out, "|---|{}", "---:|".repeat(header.len() - 1));
        for r in &g.rows {
            out += &row(&[esc(&r.name)].into_iter().chain(g.line(r).iter().map(|c| esc(c))).collect::<Vec<_>>());
        }
        if let Some(n) = &g.note {
            let _ = writeln!(out, "\nNote: {}", esc(n));
        }
    }
    if !r.verdicts.is_empty() {
        let _ = writeln!(out, "\n### {}\n\n| | |\n|---|---|", esc(&r.verdict_title));
        for (what, v) in &r.verdicts {
            out += &row(&[esc(what), esc(v)]);
        }
    }
    out
}

// ───────────────────────────── HTML ─────────────────────────────

/// O estilo vai dentro da página: o ficheiro abre sozinho, sem rede. As cores são as da paleta validada
/// (azul contra cinzento, legível também sem distinguir cores), com passos próprios para o fundo escuro.
const CSS: &str = "\
:root{color-scheme:light;--bg:#fff;--ink:#191919;--soft:#666;--line:#e4e4e4;--ayize:#257de0;--ref:#8a8a8a}\
@media(prefers-color-scheme:dark){:root{color-scheme:dark;--bg:#191919;--ink:#efefef;--soft:#9c9c9c;--line:#383838;--ayize:#338ced;--ref:#8a8a8a}}\
body{margin:0 auto;padding:2rem 1rem;max-width:64rem;background:var(--bg);color:var(--ink);font:15px/1.5 system-ui,sans-serif}\
h1{font-size:1.4rem}h2{font-size:1.05rem;margin:2rem 0 .4rem}\
dl{display:grid;grid-template-columns:max-content 1fr;gap:.2rem 1rem}dt,.note,th{color:var(--soft)}dd{margin:0;overflow-wrap:anywhere}\
code{font:13px/1.5 ui-monospace,monospace}.scroll{overflow-x:auto}\
table{border-collapse:collapse;width:100%;font-variant-numeric:tabular-nums}\
th,td{padding:.35rem .6rem;text-align:right;border-bottom:1px solid var(--line);white-space:nowrap}\
th{font-weight:500}th:first-child,td:first-child{text-align:left;white-space:normal;overflow-wrap:anywhere}\
td.v{text-align:left;white-space:normal}td.b{width:34%;min-width:10rem}\
.t{position:relative;height:14px}.f{height:100%;min-width:1px;background:var(--ayize);border-radius:0 4px 4px 0}.r .f{background:var(--ref)}\
.w{position:absolute;top:6px;height:2px;min-width:1px;background:var(--ink)}\
.k{display:inline-block;width:.8em;height:.8em;border-radius:2px;background:var(--ayize);margin:0 .3em 0 0}.k.r{background:var(--ref);margin-left:1em}\
.p{border-left:3px solid #fbb315;padding-left:.7rem;margin:.4rem 0}";

fn html(r: &Report) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let mut out = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>{0}</title>\n\
         <style>{CSS}</style>\n</head>\n<body>\n<h1>{0}</h1>\n<dl>\n",
        esc(&r.title)
    );
    for (k, v) in &r.facts {
        let v = esc(v);
        let v = if matches!(*k, "command" | "commit" | "commit before") { format!("<code>{v}</code>") } else { v };
        let _ = writeln!(out, "<dt>{k}</dt><dd>{v}</dd>");
    }
    out += "</dl>\n";
    for p in &r.problems {
        let _ = writeln!(out, "<p class=\"p\">Warning: {}</p>", esc(p));
    }
    let refs = r.groups.iter().any(|g| g.rows.iter().any(|r| r.reference));
    out += "<p class=\"note\">";
    if refs {
        out += "<span class=\"k\"></span>Ayize <span class=\"k r\"></span>reference. ";
    }
    out += "Bars start at zero and show the median; the thin line is the 95% interval.</p>\n";
    for g in &r.groups {
        if let Some(t) = &g.title {
            let _ = writeln!(out, "<h2>{}</h2>", esc(t));
        }
        out += "<div class=\"scroll\"><table>\n<tr><th></th>";
        for h in g.header() {
            let _ = write!(out, "<th>{}</th>", esc(&h));
        }
        out += "<th></th></tr>\n";
        let scale = g.scale();
        let at = |x: f64| if scale > 0.0 { (x / scale * 100.0).clamp(0.0, 100.0) } else { 0.0 };
        for row in &g.rows {
            let cells: Vec<String> = g.line(row).iter().map(|c| esc(c)).collect();
            let (lo, hi) = (at(row.value.lo), at(row.value.hi));
            let _ = writeln!(
                out,
                "<tr{}><td>{}</td>{}<td class=\"b\"><div class=\"t\" title=\"{}: {}\"><div class=\"f\" style=\"width:{:.2}%\"></div>\
                 <div class=\"w\" style=\"left:{lo:.2}%;width:{:.2}%\"></div></div></td></tr>",
                if row.reference { " class=\"r\"" } else { "" },
                esc(&row.name),
                cells.iter().map(|c| format!("<td>{c}</td>")).collect::<String>(),
                esc(&row.name),
                cells[..2].join(", 95% "),
                at(row.value.median),
                hi - lo
            );
        }
        out += "</table></div>\n";
        if let Some(n) = &g.note {
            let _ = writeln!(out, "<p class=\"note\">{}</p>", esc(n));
        }
    }
    if !r.verdicts.is_empty() {
        let _ = writeln!(out, "<h2>{}</h2>\n<div class=\"scroll\"><table>", esc(&r.verdict_title));
        for (what, v) in &r.verdicts {
            let _ = writeln!(out, "<tr><td>{}</td><td class=\"v\">{}</td></tr>", esc(what), esc(v));
        }
        out += "</table></div>\n";
    }
    out + "</body>\n</html>\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: &str = r#"{"meta":{"tool":"ayize bench cmd","command":"ayize bench cmd 'a | <b>' c","platform":"p","cpu":"X","cores":4,"unix_time":1798156800},
        "results":[{"command":"a | <b>","time_ms":{"median":10,"ci95":[9,11]},"cv_pct":1.5,"cpu_ms":null,"rss_kib":{"median":2048,"ci95":[2048,2048]}},
                   {"command":"c","time_ms":{"median":40,"ci95":[39,41]},"cv_pct":1.5}],
        "comparisons":[{"command":"a | <b>","against":"c","time":"better","time_ratio":0.25}]}"#;

    fn report(s: &str) -> Report {
        read_report(&json::parse(s).unwrap()).unwrap()
    }

    #[test]
    fn os_tres_formatos_dizem_o_mesmo_e_nao_deixam_passar_marcacao() {
        let r = report(CMD);
        let (t, m, h) = (text(&r), markdown(&r), html(&r));
        for out in [&t, &m, &h] {
            for want in ["10.0 ms", "40.0 ms", "2.0 MiB", "time better (0.25×)", "X, 4 cores, p", "2026-12-25"] {
                assert!(out.contains(want), "falta `{want}`:\n{out}");
            }
        }
        assert!(m.contains(r"\[1\] a \| \<b\>") && h.contains("[1] a | &lt;b&gt;") && !h.contains("<b>"), "{m}{h}");
        assert!(!h.contains("http") && !h.contains("<script"), "o HTML tem de abrir sem rede");
    }

    #[test]
    fn as_barras_comecam_em_zero() {
        assert_eq!(bar(1.0), "█".repeat(BAR));
        assert_eq!(bar(0.25), "█".repeat(BAR / 4));
        assert_eq!(bar(0.5 / BAR as f64), "▌");
        assert_eq!((bar(0.0), bar(1e-9)), (String::new(), "▏".to_string()), "pequeno não é zero");
        assert_eq!(bar(-0.1), "");
    }

    #[test]
    fn duas_medicoes_comparam_se_pelo_nome() {
        let mut new = report(CMD);
        new.groups[0].rows[0].value = Stat { median: 20.0, lo: 19.0, hi: 21.0 };
        new.groups[0].rows[1].name = "[2] d".into();
        let d = diff(report(CMD), new, "a.json", "b.json").unwrap();
        let of = |n: &str| d.verdicts.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str()).unwrap();
        assert_eq!(of("[1] a | <b>"), "10.0 ms → 20.0 ms  +100.0%  worse");
        assert_eq!((of("[2] d"), of("[2] c")), ("only in b.json", "only in a.json"));
        let mut other = report(CMD);
        other.groups[0].rows.iter_mut().for_each(|r| r.name += "x");
        assert!(diff(report(CMD), other, "a", "b").is_err());
    }

    #[test]
    fn datas() {
        for (s, want) in [(0, "1970-01-01"), (951_782_400, "2000-02-29"), (1_767_225_599, "2025-12-31"), (-1, "1969-12-31")] {
            assert_eq!(utc_day(s), want);
        }
    }

    #[test]
    fn unidades() {
        assert_eq!(human_ns(9.876), "9.88 ns");
        assert_eq!(human_ns(12_345.0), "12.3 µs");
        assert_eq!(human_ns(2.5e9), "2.50 s");
        assert_eq!(human_ns(-5e4), "-50.0 µs", "uma execução que não se distingue do arranque");
        assert_eq!(human_bytes(1536.0), "1.5 KiB");
    }
}
