//! Onde uma medição foi feita: o que fica no JSON, os avisos antes de medir, e se duas medições se podem
//! comparar.
//!
//! PORQUÊ um sítio só: os modos do `ayize bench` registavam cada um a sua parte da máquina, e uma comparação
//! só é recusada com segurança se todos registarem o mesmo.

use crate::bench_compare::{cpu_model, git_commit, jnum, jopt, jstr, platform, str_of, tool_version};
use ayize_stdlib::json::Json;
use std::path::Path;

/// O estado da máquina, lido antes de medir.
pub struct Env {
    load: Option<f64>,
    power: Option<&'static str>,
    /// Porque é que a frequência do CPU pode variar, se o sistema o disser.
    frequency: Option<String>,
}

/// Lê o estado da máquina e avisa do que pode estragar a medição.
pub fn check() -> Env {
    let env = Env { load: load_average(), power: power(), frequency: frequency() };
    let cores = cores();
    if let Some(l) = env.load.filter(|l| is_busy(*l, cores as f64)) {
        eprintln!("warning: the machine is busy (load {l:.1} on {cores} cores); expect wide intervals");
    }
    if env.power == Some("battery") {
        eprintln!("warning: running on battery; the CPU may slow down, so plug the machine in");
    }
    if let Some(f) = &env.frequency {
        eprintln!("warning: the CPU frequency may vary ({f})");
    }
    env
}

impl Env {
    pub fn busy(&self) -> bool {
        self.load.is_some_and(|l| is_busy(l, cores() as f64))
    }

    /// Os campos de `meta` comuns a todos os modos. `dir` é a pasta cujo commit se regista.
    pub fn meta(&self, tool: &str, schema: Json, dir: &Path, rounds: usize) -> Vec<(String, Json)> {
        let (commit, dirty) = git_commit(dir);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        [
            ("tool", jstr(tool)),
            ("schema", schema),
            ("command", jstr(command_line(std::env::args().skip(1)))),
            ("ayize_version", jstr(env!("CARGO_PKG_VERSION"))),
            ("commit", jopt(commit)),
            ("dirty", Json::Bool(dirty)),
            ("unix_time", Json::Int(now.map(|d| d.as_secs() as i64).unwrap_or(0))),
            ("platform", jstr(platform())),
            ("os", jopt(os_version())),
            ("cpu", jopt(cpu_model())),
            ("cores", Json::Int(cores() as i64)),
            ("load_before", self.load.map(jnum).unwrap_or(Json::Null)),
            ("power", jopt(self.power.map(String::from))),
            ("cpu_frequency", jopt(self.frequency.clone())),
            ("rounds", Json::Int(rounds as i64)),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into()
    }
}

/// Os argumentos deste processo, como se escrevem numa shell.
fn command_line(args: impl Iterator<Item = String>) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=,:+@%".contains(c);
    let quote = |a: String| match !a.is_empty() && a.chars().all(plain) {
        true => a,
        false => format!("'{}'", a.replace('\'', "'\\''")),
    };
    std::iter::once("ayize".to_string()).chain(args.map(quote)).collect::<Vec<_>>().join(" ")
}

/// A máquina de uma medição, para mostrar a quem lê.
pub fn machine(meta: &Json) -> String {
    let cores = match meta.get("cores") {
        Some(Json::Int(n)) => format!("{n} cores"),
        _ => String::new(),
    };
    let known = [str_of(meta, "cpu"), Some(cores), str_of(meta, "platform")];
    known.into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Os tempos de duas máquinas não se comparam: a diferença seria a do hardware. Só conta o que as duas
/// medições registaram.
pub fn same_machine(a: &Json, b: &Json) -> bool {
    ["platform", "cpu", "cores"].iter().all(|k| match (a.get(k), b.get(k)) {
        (None | Some(Json::Null), _) | (_, None | Some(Json::Null)) => true,
        (x, y) => x == y,
    })
}

/// Metade dos núcleos ocupados já chega para a velocidade da máquina mudar entre duas corridas.
pub fn is_busy(load: f64, cores: f64) -> bool {
    load > cores / 2.0
}

pub fn cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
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

/// `ac` ou `battery`; `None` se o sistema não o disser.
fn power() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        let first = tool_version("pmset", &["-g", "batt"])?;
        return Some(if first.contains("Battery Power") { "battery" } else { "ac" });
    }
    let supplies = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let status: Vec<String> =
        supplies.flatten().filter_map(|e| std::fs::read_to_string(e.path().join("status")).ok()).collect();
    if status.is_empty() {
        return None;
    }
    Some(if status.iter().any(|s| s.trim() == "Discharging") { "battery" } else { "ac" })
}

/// Em macOS só se sabe do modo de pouca energia: a frequência varia sempre, e não há como a fixar.
fn frequency() -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("pmset").arg("-g").output().ok()?;
        let on = String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.split_whitespace().collect::<Vec<_>>() == ["lowpowermode", "1"]);
        return on.then(|| "low power mode is on".to_string());
    }
    let governor = std::fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").ok()?;
    let governor = governor.trim();
    (governor != "performance").then(|| format!("scaling governor `{governor}`"))
}

fn os_version() -> Option<String> {
    if cfg!(target_os = "macos") {
        return tool_version("sw_vers", &["-productVersion"]).map(|v| format!("macOS {v}"));
    }
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
    Some(name.trim_matches('"').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_stdlib::json::parse;

    #[test]
    fn so_e_a_mesma_maquina_se_o_que_se_sabe_bater_certo() {
        let m = |s: &str| parse(s).unwrap();
        let a = m(r#"{"platform":"linux-x86_64","cpu":"X","cores":4}"#);
        assert!(same_machine(&a, &a));
        assert!(same_machine(&a, &m(r#"{"platform":"linux-x86_64","cpu":"X"}"#)), "um JSON antigo não tem `cores`");
        assert!(same_machine(&a, &m(r#"{"platform":"linux-x86_64","cpu":null,"cores":4}"#)));
        for other in [
            r#"{"platform":"macos-aarch64","cpu":"X","cores":4}"#,
            r#"{"platform":"linux-x86_64","cpu":"Y","cores":4}"#,
            r#"{"platform":"linux-x86_64","cpu":"X","cores":8}"#,
        ] {
            assert!(!same_machine(&a, &m(other)), "{other}");
        }
        assert_eq!(machine(&a), "X, 4 cores, linux-x86_64");
    }

    #[test]
    fn o_comando_registado_pode_voltar_a_escrever_se() {
        let args = ["bench", "cmd", "sleep 1", "a'b", ""].map(String::from);
        assert_eq!(command_line(args.into_iter()), r#"ayize bench cmd 'sleep 1' 'a'\''b' ''"#);
    }
}
