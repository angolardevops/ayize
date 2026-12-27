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
    /// O nome curto no `--target`. `None` se não for um alvo dele: só a máquina de quem desenvolve.
    pub short: Option<&'static str>,
    pub triple: &'static str,
    /// A CPU mais antiga em que o código tem de correr, com o nome que o LLVM lhe dá. É a mesma que o
    /// `rustc` usa por omissão neste alvo, e com que as staticlibs do runtime são compiladas: uma base
    /// mais baixa não alargava as máquinas onde o binário corre.
    pub cpu: &'static str,
    /// As extensões a juntar à `cpu`, na sintaxe do LLVM.
    pub cpu_features: &'static str,
}

const fn t(short: Option<&'static str>, triple: &'static str, cpu: &'static str, cpu_features: &'static str) -> Target {
    Target { short, triple, cpu, cpu_features }
}

pub const TARGETS: &[Target] = &[
    t(None, "x86_64-unknown-linux-gnu", "x86-64", ""),
    t(Some("linux-x64"), "x86_64-unknown-linux-musl", "x86-64", ""),
    t(None, "aarch64-unknown-linux-gnu", "generic", "+v8a,+outline-atomics"),
    t(Some("linux-arm64"), "aarch64-unknown-linux-musl", "generic", "+v8a,+outline-atomics"),
    t(Some("macos-arm64"), "aarch64-apple-darwin", "apple-m1", ""),
    t(Some("macos-x64"), "x86_64-apple-darwin", "penryn", ""),
    t(Some("windows-x64"), "x86_64-pc-windows-msvc", "x86-64", "+cx16,+sse3,+sahf"),
    // Só o interpretador (`build --target wasm`); o AOT não gera código para aqui.
    t(Some("wasm"), "wasm32-wasip1", "generic", ""),
];

/// O alvo com este triple.
pub fn find(triple: &str) -> Option<&'static Target> {
    TARGETS.iter().find(|t| t.triple == triple)
}

impl Target {
    /// O nome a mostrar e o da pasta em `build/`.
    pub fn name(&self) -> &'static str {
        self.short.unwrap_or(self.triple)
    }

    /// O sufixo dos executáveis.
    pub fn exe_suffix(&self) -> &'static str {
        exe_suffix(self.triple)
    }

    /// Ligado em estático com a musl: não precisa de nada do sistema onde corre.
    pub fn is_musl(&self) -> bool {
        self.triple.ends_with("-musl")
    }

    /// Um módulo WebAssembly, que corre num runtime WASI.
    pub fn is_wasm(&self) -> bool {
        is_wasm(self.triple)
    }

    /// A versão mais antiga do macOS em que o binário corre: a que o `rustc` usa nas staticlibs
    /// (`rustc --print deployment-target`). `None` nos outros sistemas.
    pub fn min_macos(&self) -> Option<&'static str> {
        match self.triple {
            "aarch64-apple-darwin" => Some("11.0"),
            "x86_64-apple-darwin" => Some("10.12"),
            _ => None,
        }
    }

    /// A arquitectura, com o nome que as ferramentas da Apple lhe dão.
    pub fn apple_arch(&self) -> &'static str {
        if self.triple.starts_with("aarch64") { "arm64" } else { "x86_64" }
    }

    /// O triple que o LLVM recebe. Em macOS leva a versão mínima; sem ela, o binário pedia a da máquina
    /// que o compilou.
    pub fn llvm_triple(&self) -> String {
        match self.min_macos() {
            Some(v) => format!("{}-apple-macosx{v}.0", self.apple_arch()),
            None => self.triple.to_string(),
        }
    }

    /// `Ok` se uma máquina `host` consegue gerar código nativo (`build --native`) para este alvo.
    ///
    /// Para Linux basta a musl, que vai no pacote do alvo. Para macOS são precisas as bibliotecas do SDK da
    /// Apple, que não se podem distribuir: só num Mac, que as tem.
    pub fn native_from(&self, host: &str) -> Result<(), String> {
        let why = if self.is_wasm() {
            "WebAssembly only has the interpreter"
        } else if self.triple.contains("-windows-") {
            "native code for Windows is not supported yet"
        } else if self.min_macos().is_some() && !host.ends_with("-apple-darwin") {
            "it needs Apple's SDK, which only a Mac has"
        } else {
            return Ok(());
        };
        let name = self.name();
        Err(format!(
            "cannot build native code for {name}: {why}\n  fix: `ayize build --target {name}`, without `--native`, works from any machine"
        ))
    }
}

pub fn exe_suffix(triple: &str) -> &'static str {
    if triple.contains("-windows-") {
        ".exe"
    } else if is_wasm(triple) {
        ".wasm"
    } else {
        ""
    }
}

fn is_wasm(triple: &str) -> bool {
    triple.starts_with("wasm32-")
}

/// Os alvos do `ayize build --target`.
pub fn build_targets() -> impl Iterator<Item = &'static Target> {
    TARGETS.iter().filter(|t| t.short.is_some())
}

/// O alvo do `--target` com este nome curto ou triple. O erro lista os que existem.
pub fn parse(name: &str) -> Result<&'static Target, String> {
    build_targets().find(|t| t.short == Some(name) || t.triple == name).ok_or_else(|| {
        let known: Vec<&str> = build_targets().map(Target::name).collect();
        format!("unknown target `{name}` (supported: {})", known.join(", "))
    })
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
    } else if cfg!(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1")) {
        "wasm32-wasip1"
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
    /// Mais do que uma tarefa: `spawn`, `task.scope`, `go`, e os temporizadores.
    Tasks,
    /// Ligações de rede, a servir ou a pedir.
    Network,
    /// Lançar outros programas (`os.exec`).
    Processes,
}

impl Feature {
    pub fn name(self) -> &'static str {
        match self {
            Feature::Ffi => "FFI (`import ffi`)",
            Feature::GpuEnergy => "NVML (NVIDIA GPU energy)",
            Feature::Signals => "signal handling (`os.signal`, `context.with_signal`)",
            Feature::Tasks => "concurrency (`spawn`, tasks and timers)",
            Feature::Network => "the network",
            Feature::Processes => "running other programs",
        }
    }
}

/// `Ok` se `triple` tem a funcionalidade; senão, a mensagem a mostrar, com a razão.
pub fn supports(triple: &str, feature: Feature) -> Result<(), String> {
    let windows = triple.contains("-windows-");
    let wasm = is_wasm(triple);
    let why = match feature {
        Feature::Tasks if wasm => "WebAssembly has no threads and cannot switch stacks",
        Feature::Network if wasm => "WASI preview 1 has no sockets to open",
        Feature::Processes if wasm => "WASI has no processes",
        Feature::Signals if wasm => "WASI has no signals",
        Feature::Ffi if wasm => "a WebAssembly module cannot load native libraries",
        // Os alvos musl são ligados em estático.
        Feature::Ffi | Feature::GpuEnergy if triple.ends_with("-musl") => {
            "a statically linked binary cannot load shared libraries"
        }
        Feature::GpuEnergy if !triple.contains("-linux-") => "it is only implemented on Linux",
        Feature::Ffi if windows => "it is not implemented on Windows yet",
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

/// [`host_supports`] para quem devolve um `io::Result`: chama-se antes de abrir o recurso, para o erro dizer
/// que é o alvo que não o tem, e não que a operação falhou.
pub fn need(feature: Feature) -> std::io::Result<()> {
    host_supports(feature).map_err(|e| std::io::Error::new(std::io::ErrorKind::Unsupported, e))
}

/// Um número que distingue este processo dos outros vivos, para nomes de ficheiros temporários: o PID, e em
/// WASI, onde não há PID (e o `std::process::id` entra em pânico), um número aleatório.
pub fn process_id() -> u64 {
    #[cfg(target_family = "wasm")]
    {
        use std::hash::{BuildHasher, Hasher};
        static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *ID.get_or_init(|| std::collections::hash_map::RandomState::new().build_hasher().finish())
    }
    #[cfg(not(target_family = "wasm"))]
    u64::from(std::process::id())
}

/// A pasta temporária. Em WASI, onde o `std::env::temp_dir` entra em pânico, `$TMPDIR` ou `/tmp`: só existe
/// se quem corre o módulo a der (`--dir`).
pub fn temp_dir() -> PathBuf {
    if cfg!(target_family = "wasm") {
        std::env::var_os("TMPDIR").filter(|v| !v.is_empty()).map_or_else(|| "/tmp".into(), PathBuf::from)
    } else {
        std::env::temp_dir()
    }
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

    /// O README anuncia exactamente os alvos do `--target`, e cada um com o workflow que o corre (LE-014).
    #[test]
    fn o_readme_e_a_ci_tem_os_mesmos_alvos() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
        let announced: Vec<&str> =
            readme.lines().filter(|l| l.contains("/badge.svg") && l.starts_with("| `")).filter_map(|l| l.split('`').nth(1)).collect();
        assert_eq!(announced, build_targets().map(Target::name).collect::<Vec<_>>());
        for t in build_targets() {
            let file = format!("target-{}.yml", t.name());
            assert!(readme.contains(&format!("workflows/{file}/badge.svg")), "{file} no README");
            let ci = std::fs::read_to_string(root.join(".github/workflows").join(&file)).unwrap();
            // Por linhas: em Windows, o git pode ter posto `\r\n`.
            for want in [format!("target: {}", t.name()), format!("triple: {}", t.triple)] {
                assert!(ci.lines().any(|l| l.trim() == want), "{file}: {want}");
            }
        }
    }

    #[test]
    fn nomes_dos_alvos() {
        assert_eq!(parse("linux-arm64").unwrap().triple, "aarch64-unknown-linux-musl");
        assert_eq!(parse("x86_64-pc-windows-msvc").unwrap().name(), "windows-x64");
        assert_eq!(parse("windows-x64").unwrap().exe_suffix(), ".exe");
        // A glibc é a de quem desenvolve, não um alvo.
        let e = parse("x86_64-unknown-linux-gnu").unwrap_err();
        assert!(e.contains("linux-x64, linux-arm64, macos-arm64, macos-x64, windows-x64, wasm"), "{e}");
        assert_eq!(parse("wasm32-wasip1").unwrap().exe_suffix(), ".wasm");
    }

    #[test]
    fn de_onde_se_gera_codigo_nativo() {
        let (mac, linux) = ("aarch64-apple-darwin", "x86_64-unknown-linux-gnu");
        let from = |t: &str, host| parse(t).unwrap().native_from(host);
        for host in [mac, linux] {
            assert!(from("linux-x64", host).is_ok() && from("linux-arm64", host).is_ok());
            assert!(from("windows-x64", host).unwrap_err().contains("not supported yet"));
            assert!(from("wasm", host).unwrap_err().contains("only has the interpreter"));
        }
        assert!(from("macos-arm64", mac).is_ok() && from("macos-x64", mac).is_ok());
        assert!(from("macos-x64", linux).unwrap_err().contains("Apple's SDK"));
    }

    #[test]
    fn o_triple_do_llvm_leva_a_versao_minima_do_macos() {
        assert_eq!(parse("macos-arm64").unwrap().llvm_triple(), "arm64-apple-macosx11.0.0");
        assert_eq!(parse("macos-x64").unwrap().llvm_triple(), "x86_64-apple-macosx10.12.0");
        assert_eq!(parse("linux-x64").unwrap().llvm_triple(), "x86_64-unknown-linux-musl");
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
        assert!(!ok(win, Feature::Ffi) && !ok(win, Feature::GpuEnergy) && ok(win, Feature::Signals));
        // Em WASM não há nada disto, e nos outros há tarefas, rede e processos.
        let all = [Feature::Ffi, Feature::GpuEnergy, Feature::Signals, Feature::Tasks, Feature::Network, Feature::Processes];
        assert!(all.iter().all(|f| !ok("wasm32-wasip1", *f)));
        for t in TARGETS.iter().filter(|t| !t.is_wasm()) {
            assert!(all[3..].iter().all(|f| ok(t.triple, *f)), "{}", t.triple);
        }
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
