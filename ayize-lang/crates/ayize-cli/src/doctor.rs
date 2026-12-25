//! `ayize doctor` — o que esta instalação consegue fazer, e o comando para resolver o que falta
//! (AEP-0034 F1).
//!
//! PORQUÊ: o `ayize build --native` depende de peças fora do binário (as staticlibs do runtime em
//! `~/.ayize/lib/<triple>/`, um linker C) e de como o próprio `ayize` foi construído (com ou sem o
//! LLVM, ligado a dylibs do sistema ou de um gestor de pacotes). Quando falha, o utilizador não tem
//! como saber qual destas é. O `doctor` verifica cada uma e diz o que fazer, sem mudar nada.
//!
//! Só `✗` (uma peça de que uma funcionalidade compilada precisa e que falta) faz sair com erro; `!`
//! é um aviso (funciona aqui, mas não noutra máquina, ou uma funcionalidade opcional ausente).

use std::path::Path;
use std::process::{Command, ExitCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub level: Level,
    pub what: String,
    /// O comando ou passo que resolve (só em `Warn`/`Fail`).
    pub fix: Option<String>,
}

impl Check {
    fn ok(what: impl Into<String>) -> Self {
        Check {
            level: Level::Ok,
            what: what.into(),
            fix: None,
        }
    }
    fn warn(what: impl Into<String>, fix: impl Into<String>) -> Self {
        Check {
            level: Level::Warn,
            what: what.into(),
            fix: Some(fix.into()),
        }
    }
    fn fail(what: impl Into<String>, fix: impl Into<String>) -> Self {
        Check {
            level: Level::Fail,
            what: what.into(),
            fix: Some(fix.into()),
        }
    }
}

/// As features com que este binário foi compilado.
pub fn compiled_features() -> Vec<&'static str> {
    let mut f = Vec::new();
    if cfg!(feature = "jit") {
        f.push("jit");
    }
    if cfg!(feature = "sql") {
        f.push("sql");
    }
    if cfg!(feature = "gpu") {
        f.push("gpu");
    }
    if cfg!(feature = "gpu-cuda") {
        f.push("gpu-cuda");
    }
    if cfg!(feature = "parquet") {
        f.push("parquet");
    }
    if cfg!(feature = "mpi") {
        f.push("mpi");
    }
    f
}

/// As dylibs de que o executável depende e que NÃO fazem parte do sistema base, a partir da
/// saída do `otool -L` (macOS) ou do `ldd` (Linux). Uma dylib de `/opt/homebrew`, `/usr/local` ou
/// de um directório de utilizador não existe numa máquina limpa: o binário não arranca lá.
pub fn foreign_dylibs(tool_output: &str, macos: bool) -> Vec<String> {
    let mut out = Vec::new();
    for line in tool_output.lines() {
        let line = line.trim();
        if line.is_empty() || line.ends_with(':') {
            continue; // o cabeçalho do otool (`<caminho>:`)
        }
        // otool: `<caminho> (compatibility version …)`; ldd: `libx.so => <caminho> (0x…)`,
        // `<caminho> (0x…)`, ou `libx.so => not found`.
        let path = if let Some((_, rhs)) = line.split_once("=>") {
            rhs.trim()
        } else {
            line
        };
        if path.starts_with("not found") {
            out.push(line.to_string());
            continue;
        }
        let path = path.split(" (").next().unwrap_or(path).trim();
        if path.is_empty() || !path.starts_with('/') {
            continue; // `linux-vdso.so.1 (0x…)`, `statically linked`
        }
        let system = if macos {
            path.starts_with("/usr/lib/") || path.starts_with("/System/Library/")
        } else {
            ["/lib/", "/lib64/", "/usr/lib/", "/usr/lib64/"]
                .iter()
                .any(|p| path.starts_with(p))
                && !path.starts_with("/usr/lib/llvm")
        };
        if !system {
            out.push(path.to_string());
        }
    }
    out
}

fn tool_version(program: &str, pre_args: &[String]) -> Result<String, std::io::Error> {
    let o = Command::new(program)
        .args(pre_args)
        .arg("--version")
        .output()?;
    let text = if o.stdout.is_empty() {
        o.stderr
    } else {
        o.stdout
    };
    Ok(String::from_utf8_lossy(&text)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string())
}

fn check_linker() -> Check {
    let cc = std::env::var("CC").ok().filter(|v| !v.trim().is_empty());
    let words: Vec<String> = cc
        .as_deref()
        .unwrap_or("cc")
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let (program, pre) = words.split_first().expect("at least `cc`");
    let fix = if cfg!(target_os = "macos") {
        "xcode-select --install   (or set CC to a C compiler)"
    } else {
        "install a C toolchain, e.g. `sudo apt-get install build-essential` (or set CC)"
    };
    match tool_version(program, pre) {
        Ok(v) => Check::ok(format!("C linker: {} ({v})", words.join(" "))),
        Err(_) if cfg!(feature = "jit") => Check::fail(
            format!(
                "C linker `{}` not found — `ayize build --native` links with it",
                words.join(" ")
            ),
            fix,
        ),
        Err(_) => Check::warn(
            format!(
                "C linker `{}` not found (only needed by `ayize build --native`)",
                words.join(" ")
            ),
            fix,
        ),
    }
}

fn check_git() -> Check {
    match tool_version("git", &[]) {
        Ok(v) => Check::ok(format!("git: {v} (git dependencies in Ayize.toml)")),
        Err(_) => Check::warn(
            "git not found — git dependencies in Ayize.toml can't be fetched (`vendor/` still works)",
            if cfg!(target_os = "macos") {
                "xcode-select --install"
            } else {
                "sudo apt-get install git"
            },
        ),
    }
}

#[cfg(feature = "jit")]
fn check_native() -> Vec<Check> {
    use ayize_target::host_triple;
    use ayize_compiler::native_link::{installed_lib_dir, runtime_staticlibs};
    let mut v = vec![Check::ok("native backend: LLVM 18 linked into this binary")];
    let dir = installed_lib_dir(host_triple())
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| format!("~/.ayize/lib/{}", host_triple()));
    for (stem, found) in runtime_staticlibs() {
        match found {
            Ok(p) => v.push(Check::ok(format!("runtime {stem}.a: {}", p.display()))),
            Err(e) => v.push(Check::fail(
                format!("runtime {stem}.a: {}", e.lines().next().unwrap_or(&e)),
                format!(
                    "reinstall the release (it puts {stem}.a in {dir}/), or from a checkout: \
                     `tools/release/install-native.sh`"
                ),
            )),
        }
    }
    v
}

#[cfg(not(feature = "jit"))]
fn check_native() -> Vec<Check> {
    vec![Check::warn(
        "native backend: not in this binary — `ayize build --native` and `run --jit` are unavailable",
        "install a release built with `--features jit` (see docs/INSTALL.md)",
    )]
}

fn check_self_contained() -> Option<Check> {
    let exe = std::env::current_exe().ok()?;
    let macos = cfg!(target_os = "macos");
    let tool = if macos { "otool" } else { "ldd" };
    let mut cmd = Command::new(tool);
    if macos {
        cmd.arg("-L");
    }
    let o = cmd.arg(&exe).output().ok()?; // sem a ferramenta, não se verifica
    let foreign = foreign_dylibs(&String::from_utf8_lossy(&o.stdout), macos);
    Some(if foreign.is_empty() {
        Check::ok(format!(
            "self-contained: {} links only system libraries",
            short(&exe)
        ))
    } else {
        Check::warn(
            format!(
                "not portable: {} links {} — it won't start on a machine without them",
                short(&exe),
                foreign.join(", ")
            ),
            "use a release build (the release links LLVM's dependencies statically)",
        )
    })
}

fn short(p: &Path) -> String {
    if let Some(home) = ayize_target::home_dir() {
        if let Ok(rest) = p.strip_prefix(&home) {
            return format!("~/{}", rest.display());
        }
    }
    p.display().to_string()
}

/// Os alvos do `ayize build --target` instalados. Um que não passa na verificação não faz falhar o
/// `doctor`: não impede nada nesta máquina.
fn check_targets() -> Vec<Check> {
    let mut v = Vec::new();
    use crate::pkg::toolchain::{installed, Kind};
    for t in ayize_target::build_targets() {
        for (kind, what, flag) in [(Kind::Runtime, "runtime", ""), (Kind::Native, "native libraries", " --native")] {
            let name = t.name();
            match installed(t, kind) {
                None => {}
                Some(Ok(version)) => v.push(Check::ok(format!("target {name}: {what} for ayize {version}, verified"))),
                Some(Err(e)) => {
                    v.push(Check::warn(format!("target {name}: {what}: {e}"), format!("ayize toolchain add {name}{flag}")));
                }
            }
        }
    }
    v
}

pub fn checks() -> Vec<Check> {
    let mut v = Vec::new();
    v.push(Check::ok(format!(
        "ayize {} ({}) — features: {}",
        env!("CARGO_PKG_VERSION"),
        ayize_target::host_triple(),
        {
            let f = compiled_features();
            if f.is_empty() {
                "none".to_string()
            } else {
                f.join(", ")
            }
        }
    )));
    v.extend(check_native());
    v.extend(check_targets());
    v.push(check_linker());
    v.push(check_git());
    v.extend(check_self_contained());
    v
}

pub fn render(checks: &[Check]) -> String {
    let mut s = String::new();
    for c in checks {
        let mark = match c.level {
            Level::Ok => "✓",
            Level::Warn => "!",
            Level::Fail => "✗",
        };
        s.push_str(&format!("{mark} {}\n", c.what));
        if let Some(fix) = &c.fix {
            s.push_str(&format!("    fix: {fix}\n"));
        }
    }
    s
}

pub fn cmd_doctor() -> ExitCode {
    let cs = checks();
    print!("{}", render(&cs));
    if cs.iter().any(|c| c.level == Level::Fail) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otool_so_aceita_o_sistema() {
        let out = "/x/ayize:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\n\
                   \t/System/Library/Frameworks/Security.framework/Versions/A/Security (c)\n\
                   \t/opt/homebrew/opt/zstd/lib/libzstd.1.dylib (compatibility version 1.0.0)\n";
        assert_eq!(
            foreign_dylibs(out, true),
            vec!["/opt/homebrew/opt/zstd/lib/libzstd.1.dylib".to_string()]
        );
    }

    #[test]
    fn ldd_apanha_fora_do_sistema_e_em_falta() {
        let out = "\tlinux-vdso.so.1 (0x00007ffd)\n\
                   \tlibz.so.1 => /lib/x86_64-linux-gnu/libz.so.1 (0x00007f)\n\
                   \tlibLLVM-18.so.1 => /usr/lib/llvm-18/lib/libLLVM-18.so.1 (0x00007f)\n\
                   \tlibfoo.so => not found\n\
                   \t/lib64/ld-linux-x86-64.so.2 (0x00007f)\n";
        assert_eq!(
            foreign_dylibs(out, false),
            vec![
                "/usr/lib/llvm-18/lib/libLLVM-18.so.1".to_string(),
                "libfoo.so => not found".to_string()
            ]
        );
        assert!(foreign_dylibs("\tstatically linked\n", false).is_empty());
    }

    #[test]
    fn so_o_fail_tem_a_marca_de_erro_e_o_fix_vem_por_baixo() {
        let r = render(&[
            Check::ok("a"),
            Check::warn("b", "do b"),
            Check::fail("c", "do c"),
        ]);
        assert_eq!(r, "✓ a\n! b\n    fix: do b\n✗ c\n    fix: do c\n");
    }
}
