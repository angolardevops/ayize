//! Os alvos da Ayize (AEP-0034, LE-014): o triple, a CPU base e o que cada um não tem.
//!
//! PORQUÊ um crate à parte: o `ayize` sem LLVM, o compilador, o FFI e a stdlib precisam todos destes
//! factos, e cada um tinha a sua versão (o `doctor` chegava a mostrar dois nomes para a mesma máquina).
//! Uma tabela em dados, e não `cfg!`, porque o `cfg!` descreve a máquina que compilou este código, e a
//! pergunta é muitas vezes sobre outra.
//!
//! Estar nesta tabela não é ser anunciado: isso depende de a CI executar binários no alvo (LE-014).

use std::ffi::OsString;
use std::path::PathBuf;

/// Um alvo conhecido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub triple: &'static str,
    /// A CPU mais antiga em que o código tem de correr, com o nome que o LLVM lhe dá. É a mesma que o
    /// `rustc` usa por omissão neste alvo, e com que as staticlibs do runtime são compiladas: uma base
    /// mais baixa não alargava as máquinas onde o binário corre.
    pub cpu: &'static str,
    /// As extensões a juntar à `cpu`, na sintaxe do LLVM.
    pub cpu_features: &'static str,
}

const fn t(triple: &'static str, cpu: &'static str, cpu_features: &'static str) -> Target {
    Target { triple, cpu, cpu_features }
}

pub const TARGETS: &[Target] = &[
    t("x86_64-unknown-linux-gnu", "x86-64", ""),
    t("x86_64-unknown-linux-musl", "x86-64", ""),
    t("aarch64-unknown-linux-gnu", "generic", "+v8a,+outline-atomics"),
    t("aarch64-unknown-linux-musl", "generic", "+v8a,+outline-atomics"),
    t("aarch64-apple-darwin", "apple-m1", ""),
    t("x86_64-apple-darwin", "penryn", ""),
    t("x86_64-pc-windows-msvc", "x86-64", "+cx16,+sse3,+sahf"),
];

/// O alvo com este triple.
pub fn find(triple: &str) -> Option<&'static Target> {
    TARGETS.iter().find(|t| t.triple == triple)
}

/// O triple para que este código foi compilado, ou `unknown` se não estiver em [`TARGETS`]. Dá o nome
/// à pasta das staticlibs instaladas (`~/.ayize/lib/<triple>/`).
pub fn host_triple() -> &'static str {
    if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux", target_env = "musl")) {
        "x86_64-unknown-linux-musl"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux", target_env = "gnu")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux", target_env = "musl")) {
        "aarch64-unknown-linux-musl"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows", target_env = "msvc")) {
        "x86_64-pc-windows-msvc"
    } else {
        "unknown"
    }
}

/// Para que CPU o AOT gera código.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cpu {
    /// A base do alvo: o binário corre em qualquer máquina da mesma arquitectura.
    Base,
    /// A desta máquina: pode ser mais rápido, e pode não arrancar noutra.
    Native,
}

/// Uma funcionalidade que nem todos os alvos têm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    /// Carregar bibliotecas C (`import ffi`, AEP-0037).
    Ffi,
    /// Medir a energia das GPUs NVIDIA (NVML).
    GpuEnergy,
    /// `os.signal` e `context.with_signal`.
    Signals,
}

impl Feature {
    pub fn name(self) -> &'static str {
        match self {
            Feature::Ffi => "FFI (`import ffi`)",
            Feature::GpuEnergy => "NVML (NVIDIA GPU energy)",
            Feature::Signals => "signal handling (`os.signal`, `context.with_signal`)",
        }
    }
}

/// `Ok` se `triple` tem a funcionalidade; senão, a mensagem a mostrar, com a razão.
pub fn supports(triple: &str, feature: Feature) -> Result<(), String> {
    let windows = triple.contains("-windows-");
    let why = match feature {
        // Os alvos musl são ligados em estático.
        Feature::Ffi | Feature::GpuEnergy if triple.ends_with("-musl") => {
            "a statically linked binary cannot load shared libraries"
        }
        Feature::GpuEnergy if !triple.contains("-linux-") => "it is only implemented on Linux",
        Feature::Ffi | Feature::Signals if windows => "it is not implemented on Windows yet",
        Feature::Ffi if triple == "unknown" => "the C calling convention of this platform is not supported",
        _ => return Ok(()),
    };
    Err(format!("{} is not available on {triple}: {why}", feature.name()))
}

/// [`supports`] para a máquina onde este código corre.
pub fn host_supports(feature: Feature) -> Result<(), String> {
    // Uma build musl dinâmica (a do Alpine) não é um dos nossos alvos, e tem `dlopen`.
    if cfg!(all(target_env = "musl", not(target_feature = "crt-static"))) {
        return Ok(());
    }
    supports(host_triple(), feature)
}

/// A pasta pessoal: `USERPROFILE` em Windows, `HOME` nos outros. Uma variável vazia conta como ausente.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// A raiz da instalação: `$AYIZE_HOME`, senão `.ayize` na pasta pessoal.
pub fn ayize_home() -> Option<PathBuf> {
    ayize_home_from(std::env::var_os("AYIZE_HOME"), home_dir())
}

fn ayize_home_from(ayize_home: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    match ayize_home.filter(|v| !v.is_empty()) {
        Some(h) => Some(PathBuf::from(h)),
        None => home.map(|h| h.join(".ayize")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_host_esta_na_tabela() {
        assert!(find(host_triple()).is_some(), "{}", host_triple());
        assert!(find("riscv64gc-unknown-linux-gnu").is_none());
    }

    #[test]
    fn os_triples_nao_se_repetem() {
        for (i, a) in TARGETS.iter().enumerate() {
            assert!(TARGETS[i + 1..].iter().all(|b| b.triple != a.triple), "{}", a.triple);
        }
    }

    #[test]
    fn o_que_falta_a_cada_alvo() {
        let ok = |t, f| supports(t, f).is_ok();
        for gnu in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
            assert!(ok(gnu, Feature::Ffi) && ok(gnu, Feature::GpuEnergy) && ok(gnu, Feature::Signals));
        }
        for musl in ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"] {
            assert!(!ok(musl, Feature::Ffi) && !ok(musl, Feature::GpuEnergy) && ok(musl, Feature::Signals));
        }
        for mac in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
            assert!(ok(mac, Feature::Ffi) && !ok(mac, Feature::GpuEnergy) && ok(mac, Feature::Signals));
        }
        let win = "x86_64-pc-windows-msvc";
        assert!(!ok(win, Feature::Ffi) && !ok(win, Feature::GpuEnergy) && !ok(win, Feature::Signals));
        // A mensagem diz o quê, onde e porquê.
        let m = supports("x86_64-unknown-linux-musl", Feature::Ffi).unwrap_err();
        assert_eq!(
            m,
            "FFI (`import ffi`) is not available on x86_64-unknown-linux-musl: \
             a statically linked binary cannot load shared libraries"
        );
    }

    #[test]
    fn a_raiz_da_instalacao() {
        let home = || Some(PathBuf::from("/home/u"));
        assert_eq!(ayize_home_from(Some("/opt/az".into()), home()), Some("/opt/az".into()));
        assert_eq!(ayize_home_from(Some("".into()), home()), Some("/home/u/.ayize".into()));
        assert_eq!(ayize_home_from(None, None), None);
    }
}
