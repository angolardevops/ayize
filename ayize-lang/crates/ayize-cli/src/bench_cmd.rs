//! `ayize bench cmd "a" "b"`: compara comandos quaisquer.
//!
//! As mesmas regras do `bench compare`: um aquecimento que se descarta, rondas em ordem rotativa, mediana com
//! IC de 95 %, e `better`/`worse` só quando os intervalos não se sobrepõem.
//!
//! PORQUÊ sem shell: o `sh` custa uns milissegundos por corrida, que se somavam ao comando sem se verem.
//! Um comando com sintaxe de shell é um erro que diz como a usar às claras (`sh -c '…'`).

use crate::bench_compare::{cpu_model, cv_pct, git_commit, jnum, jopt, jstat, jstr, platform, run_measured, stat, verdict, Exit, Stat};
use crate::bench_run::{cores, warn_if_busy, UNSTABLE_CV_PCT};
use ayize_stdlib::json::{self, Json};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const SCHEMA: &str = "ayize.bench-cmd/1";

/// As medidas de um comando, uma por ronda. As que o sistema não dá ficam vazias.
#[derive(Default)]
struct Series {
    ms: Vec<f64>,
    cpu_ms: Vec<f64>,
    rss_kib: Vec<f64>,
}

impl Series {
    fn push(&mut self, ms: f64, e: &Exit) {
        self.ms.push(ms);
        self.cpu_ms.extend(e.cpu_ms);
        self.rss_kib.extend(e.rss_kib.map(|k| k as f64));
    }
    fn metrics(&self) -> [(&'static str, &[f64]); 3] {
        [("time", &self.ms), ("cpu", &self.cpu_ms), ("rss", &self.rss_kib)]
    }
}

pub fn cmd_commands(commands: &[String], rounds: usize, out: Option<&str>) -> ExitCode {
    match bench(commands, rounds, out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn bench(commands: &[String], rounds: usize, out: Option<&str>) -> Result<(), String> {
    if commands.is_empty() {
        return Err("no command to measure (usage: ayize bench cmd \"a\" \"b\")".into());
    }
    if rounds < 3 {
        return Err("--rounds must be at least 3".into());
    }
    let argvs = commands.iter().map(|c| split(c).map_err(|e| format!("`{c}`: {e}"))).collect::<Result<Vec<_>, _>>()?;
    let load = warn_if_busy();
    // Todos antes de medir: um comando avariado não deita fora o que já se mediu.
    for (c, argv) in commands.iter().zip(&argvs) {
        warm_up(c, argv)?;
    }
    println!("{} command{}, {rounds} rounds", commands.len(), if commands.len() == 1 { "" } else { "s" });
    let mut all: Vec<Series> = commands.iter().map(|_| Series::default()).collect();
    for r in 0..rounds {
        for k in 0..argvs.len() {
            let i = (k + r) % argvs.len(); // ordem rotativa
            let (ms, exit) = run_measured(&argvs[i], &mut std::io::sink())?;
            if exit.code != Some(0) {
                return Err(format!("`{}` {} in round {}", commands[i], how_it_ended(exit.code), r + 1));
            }
            all[i].push(ms, &exit);
        }
    }
    print_results(commands, &all);
    if let Some(p) = out {
        std::fs::write(p, json::jq(&report(commands, &all, rounds, load), 1) + "\n").map_err(|e| format!("{p}: {e}"))?;
        println!("\nresults → {p}");
    }
    Ok(())
}

/// A corrida que se descarta (page cache, dyld). Se o comando falhar, mostra o que ele disse: as medidas não
/// guardam o stderr.
fn warm_up(command: &str, argv: &[String]) -> Result<(), String> {
    let o = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run `{}`: {e}", argv[0]))?;
    if o.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&o.stderr);
    let last = err.trim().lines().last().map(|l| format!(": {l}")).unwrap_or_default();
    Err(format!("`{command}` {}{last}", how_it_ended(o.status.code())))
}

fn how_it_ended(code: Option<i32>) -> String {
    match code {
        Some(c) => format!("exited with {c}"),
        None => "was killed by a signal".into(),
    }
}

fn print_results(commands: &[String], all: &[Series]) {
    for (i, (c, s)) in commands.iter().zip(all).enumerate() {
        let t = stat(&s.ms);
        let median = |xs: &[f64], unit: &str, per: f64| {
            if xs.is_empty() { "n/a".into() } else { format!("{:.1} {unit}", stat(xs).median / per) }
        };
        println!("\n[{}] {c}", i + 1);
        println!(
            "    time {:.1} ms  95% [{:.1} – {:.1}]  cv {:.1}%  cpu {}  rss {}",
            t.median,
            t.lo,
            t.hi,
            cv_pct(&s.ms),
            median(&s.cpu_ms, "ms", 1.0),
            median(&s.rss_kib, "MiB", 1024.0)
        );
    }
    let unstable: Vec<String> =
        all.iter().enumerate().filter(|(_, s)| cv_pct(&s.ms) > UNSTABLE_CV_PCT).map(|(i, _)| format!("[{}]", i + 1)).collect();
    if !unstable.is_empty() {
        println!("\nwarning: unstable (cv above {UNSTABLE_CV_PCT:.0}%), read as an order of magnitude: {}", unstable.join(", "));
    }
    if all.len() < 2 {
        return;
    }
    println!("\n`better`/`worse` only when the 95% intervals do not overlap (ratio below 1 = [1] uses less)");
    for (i, other) in all.iter().enumerate().skip(1) {
        let verdicts: String =
            compare(&all[0], other).iter().map(|(name, v, ratio)| format!("  {name} {v} ({ratio:.2}×)")).collect();
        println!("  [1] vs [{}]{verdicts}", i + 1);
    }
}

/// `(medida, veredicto, rácio)` de `a` face a `b`, nas medidas que ambos têm.
fn compare(a: &Series, b: &Series) -> Vec<(&'static str, &'static str, f64)> {
    let of = |xs: &[f64]| (!xs.is_empty()).then(|| stat(xs));
    let mut out = Vec::new();
    for ((name, x), (_, y)) in a.metrics().into_iter().zip(b.metrics()) {
        // Um CPU de 0 é o relógio do sistema a não chegar lá: não há rácio que se possa dar.
        if let (Some(x), Some(y)) = (of(x), of(y).filter(|y: &Stat| y.median > 0.0)) {
            out.push((name, verdict(x, y), x.median / y.median));
        }
    }
    out
}

fn report(commands: &[String], all: &[Series], rounds: usize, load: Option<f64>) -> Json {
    let (commit, dirty) = git_commit(Path::new("."));
    let meta = Json::Object(vec![
        ("tool".into(), jstr("ayize bench cmd")),
        ("schema".into(), jstr(SCHEMA)),
        ("ayize_version".into(), jstr(env!("CARGO_PKG_VERSION"))),
        ("commit".into(), jopt(commit)),
        ("dirty".into(), Json::Bool(dirty)),
        ("platform".into(), jstr(platform())),
        ("cpu".into(), jopt(cpu_model())),
        ("cores".into(), Json::Int(cores() as i64)),
        ("load_before".into(), load.map(jnum).unwrap_or(Json::Null)),
        ("rounds".into(), Json::Int(rounds as i64)),
        ("rules".into(), jstr("no shell; 1 warm-up run per command; rotating order per round; median + 95% bootstrap CI; better/worse only without CI overlap")),
    ]);
    let results = commands.iter().zip(all).map(|(c, s)| {
        let one = |xs: &[f64]| if xs.is_empty() { Json::Null } else { jstat(stat(xs)) };
        let nums = |xs: &[f64]| Json::Array(xs.iter().map(|x| jnum(*x)).collect());
        Json::Object(vec![
            ("command".into(), jstr(c)),
            ("time_ms".into(), one(&s.ms)),
            ("cv_pct".into(), jnum(cv_pct(&s.ms))),
            ("cpu_ms".into(), one(&s.cpu_ms)),
            ("rss_kib".into(), one(&s.rss_kib)),
            ("samples_ms".into(), nums(&s.ms)),
            ("samples_cpu_ms".into(), nums(&s.cpu_ms)),
            ("samples_rss_kib".into(), nums(&s.rss_kib)),
        ])
    });
    let comparisons = all.iter().zip(commands).skip(1).map(|(s, c)| {
        let mut kv = vec![("command".to_string(), jstr(&commands[0])), ("against".to_string(), jstr(c))];
        for (name, v, ratio) in compare(&all[0], s) {
            kv.push((name.into(), jstr(v)));
            kv.push((format!("{name}_ratio"), jnum(ratio)));
        }
        Json::Object(kv)
    });
    Json::Object(vec![
        ("meta".into(), meta),
        ("results".into(), Json::Array(results.collect())),
        ("comparisons".into(), Json::Array(comparisons.collect())),
    ])
}

/// Parte um comando em palavras, com as aspas da shell e mais nada. O que a shell interpretava é um erro:
/// passá-lo à letra media outra coisa.
fn split(command: &str) -> Result<Vec<String>, String> {
    let shell = |c: char| format!("`{c}` is shell syntax, and commands run without a shell; to use one: sh -c '…'");
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(word.take()),
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => w.push(c),
                        None => return Err("unclosed '".into()),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => w.extend(chars.next()),
                        Some(c @ ('$' | '`')) => return Err(shell(c)),
                        Some(c) => w.push(c),
                        None => return Err("unclosed \"".into()),
                    }
                }
            }
            // Em Windows a barra separa pastas.
            '\\' if !cfg!(windows) => match chars.next() {
                Some(c) => word.get_or_insert_default().push(c),
                None => return Err("ends with a lone `\\`".into()),
            },
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?' | '[' => return Err(shell(c)),
            '~' | '#' if word.is_none() => return Err(shell(c)),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    match words.first() {
        None => Err("empty command".into()),
        Some(w) if w.is_empty() => Err("empty command".into()),
        Some(w) if w.split_once('=').is_some_and(|(k, _)| !k.contains(['/', '\\'])) => Err(format!("`{w}` is not a program; to set a variable: env {command}")),
        Some(_) => Ok(words),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parte_em_palavras_como_a_shell() {
        for (src, want) in [
            ("ayize run a.az", vec!["ayize", "run", "a.az"]),
            ("  a   'b c'  \"d \\\"e\\\"\" ", vec!["a", "b c", "d \"e\""]),
            ("sh -c 'a | b > $C'", vec!["sh", "-c", "a | b > $C"]),
            ("a x'y'\"z\" ''", vec!["a", "xyz", ""]),
            ("a --k=v b~c", vec!["a", "--k=v", "b~c"]),
        ] {
            assert_eq!(split(src).unwrap(), want, "{src}");
        }
    }

    #[test]
    fn o_que_a_shell_interpretava_e_um_erro() {
        for (src, want) in [
            ("a | b", "sh -c"),
            ("a > f", "sh -c"),
            ("a \"$HOME\"", "sh -c"),
            ("ls *.az", "sh -c"),
            ("~/bin/a", "sh -c"),
            ("X=1 a", "env X=1 a"),
            ("a 'b", "unclosed '"),
            ("a \"b", "unclosed \""),
            ("  ", "empty command"),
        ] {
            let e = split(src).unwrap_err();
            assert!(e.contains(want), "{src}: {e}");
        }
    }

    #[test]
    fn so_ha_veredicto_sem_sobreposicao_e_com_medida() {
        let s = |ms: &[f64], cpu: &[f64]| Series { ms: ms.to_vec(), cpu_ms: cpu.to_vec(), rss_kib: Vec::new() };
        let a = s(&[10.0, 11.0, 12.0], &[0.0, 0.0, 0.0]);
        assert_eq!(compare(&a, &s(&[20.0, 22.0, 24.0], &[0.0, 0.0, 0.0])), vec![("time", "better", 0.5)]);
        assert_eq!(compare(&a, &s(&[11.0, 11.0, 11.0], &[])), vec![("time", "tie", 1.0)]);
    }
}
