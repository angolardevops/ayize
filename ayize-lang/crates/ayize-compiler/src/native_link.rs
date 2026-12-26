//! Passo de ligação do AOT (`ayize build --native`): linker, flags, objecto temporário e a
//! escolha da staticlib do runtime. Auditoria M1/M2/M3.
//!
//! PORQUÊ fora do `llvm.rs`: esta lógica não depende do LLVM (só de `std::process`/`std::fs`), por
//! isso vive num módulo SEM o gate `cfg(feature = "llvm")` — compila e é testada em qualquer
//! máquina, mesmo sem o LLVM 18 instalado. O `llvm.rs` só a chama.
//!
//! - **M1 — linker determinístico + hardening.** Antes tentava-se `cc`, depois `clang`, depois
//!   `gcc` (o primeiro que ligasse ganhava, e um erro do primeiro era escondido pelo segundo). Agora:
//!   `$CC` se definido, senão `cc`; se não existir, um erro claro. Em Linux o binário é PIE com
//!   RELRO completo (`-z relro -z now`) e pilha não-executável; em macOS o `ld64` já gera PIE.
//! - **M2 — staticlib fixada por carimbo.** Antes escolhia-se "o `deps/libayize_rt-*.a` mais
//!   recente" — podia ser de outro perfil/versão. Agora só se aceita uma staticlib que CONTENHA o
//!   carimbo de ABI que o compilador conhece (`ayize_rt::ABI_STAMP`, calculado no `build.rs` a partir
//!   das fontes; o compilador e a staticlib vêm do MESMO build do crate). Sem candidato válido →
//!   erro claro com os caminhos rejeitados.
//! - **M3 — objecto temporário único.** Antes o `.o` era `<out>.o` ao lado do binário (apagava um
//!   ficheiro do utilizador com esse nome; `-o x.o` fazia o objecto e o binário colidirem). Agora vive
//!   num directório temporário PRIVADO (criado de forma exclusiva, `0700` em Unix), o ficheiro é
//!   criado com `O_EXCL` (`create_new`) e tudo é removido no `Drop`.
//! - **Builds reprodutíveis (AEP-0034 F2).** O mesmo código dá o mesmo binário, byte a byte, seja
//!   qual for o `-o` e a pasta onde a toolchain está instalada. Em macOS, o linker mete o nome do ficheiro de saída no UUID e na assinatura.
//!   Por isso liga-se sempre como `a.out` na pasta privada (o nome que o Go usa pela mesma razão), e
//!   só depois se põe no destino ([`install_exe`]).

use ayize_target::{host_triple, Target};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

/// O linker a usar: programa + argumentos iniciais (ex.: `CC="ccache cc"` → `ccache` + `["cc"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linker {
    pub program: OsString,
    pub pre_args: Vec<OsString>,
}

/// Resolve o linker a partir de um valor de `CC` (testável sem mexer no ambiente do processo):
/// `CC` não-vazio → as suas palavras (separadas por espaço); senão `cc`.
pub fn resolve_linker_from(cc: Option<OsString>) -> Linker {
    if let Some(cc) = cc {
        let s = cc.to_string_lossy().into_owned();
        let mut words = s.split_whitespace().map(OsString::from);
        if let Some(program) = words.next() {
            return Linker {
                program,
                pre_args: words.collect(),
            };
        }
    }
    Linker {
        program: OsString::from("cc"),
        pre_args: Vec::new(),
    }
}

/// O linker do processo: honra `$CC`, senão `cc`.
pub fn resolve_linker() -> Linker {
    resolve_linker_from(std::env::var_os("CC"))
}

/// Bibliotecas de sistema que só existem numa plataforma. Em macOS, a ponte da stdlib lê os
/// certificados de confiança do sistema (`rustls-native-certs`) pelas frameworks `Security` e
/// `CoreFoundation`; o `-dead_strip_dylibs` retira-as de um binário que não as use (core-only).
pub fn platform_link_args() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &[
            "-framework",
            "Security",
            "-framework",
            "CoreFoundation",
            "-Wl,-dead_strip_dylibs",
        ]
    } else {
        &[]
    }
}

/// Opções do linker para um binário pequeno (Fase 5: gestão de tamanho): remover as secções
/// não-alcançáveis e a tabela de símbolos. O `ld64` da Apple não aceita as opções do GNU ld:
/// `-dead_strip` faz o papel de `--gc-sections`, e `-x` com `-S` o de `-s` (lá obsoleto). O `-S` tira
/// as referências de depuração, que gravavam no binário o caminho da staticlib: o hash mudava com a
/// pasta onde a toolchain está instalada, e a pasta pessoal de quem compilou ia no binário.
pub fn size_link_args() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["-Wl,-dead_strip", "-Wl,-x", "-Wl,-S"]
    } else {
        &["-Wl,--gc-sections", "-s"]
    }
}

/// Flags de *hardening* do executável (auditoria M1). Linux/ELF: PIE (o objecto é emitido com
/// `RelocMode::PIC` e a staticlib de Rust é PIC por omissão), RELRO completo (GOT só-leitura após o
/// arranque: `-z relro -z now`) e pilha não-executável. macOS: o `ld64` já produz PIE e pilha NX por
/// omissão, e não aceita `-z` — nada a acrescentar.
pub fn hardening_link_args() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &[]
    } else {
        &["-pie", "-Wl,-z,relro", "-Wl,-z,now", "-Wl,-z,noexecstack"]
    }
}

/// A linha de comando completa (sem o programa) para ligar `obj` + `rt_lib` em `out`.
pub fn link_args(linker: &Linker, obj: &Path, rt_lib: &Path, out: &Path) -> Vec<OsString> {
    let mut v: Vec<OsString> = linker.pre_args.clone();
    v.push(obj.into());
    v.push(rt_lib.into());
    // libs de sistema de que a staticlib de Rust depende.
    for a in ["-lpthread", "-ldl", "-lm"] {
        v.push(a.into());
    }
    for a in platform_link_args()
        .iter()
        .chain(size_link_args())
        .chain(hardening_link_args())
    {
        v.push((*a).into());
    }
    v.push("-o".into());
    v.push(out.into());
    v
}

/// O que o `cc` precisa de saber do alvo: em macOS, a arquitectura (um Mac gera para as duas) e a versão
/// mínima do sistema. Sem ela, o binário pedia a versão da máquina que o compilou.
fn target_link_args(target: Option<&Target>) -> Vec<OsString> {
    match target.and_then(|t| Some((t.apple_arch(), t.min_macos()?))) {
        // O linker da Apple só assina por omissão os binários arm64; os Intel ficavam sem assinatura.
        Some((arch, min)) => vec![
            "-arch".into(),
            arch.into(),
            format!("-mmacosx-version-min={min}").into(),
            "-Wl,-adhoc_codesign".into(),
        ],
        None => Vec::new(),
    }
}

/// O que um pacote de bibliotecas nativas de um alvo musl traz, além das staticlibs do runtime: os
/// objectos de arranque e as bibliotecas da musl, os mesmos com que o `rustc` liga os executáveis dele.
pub const MUSL_FILES: [&str; 7] =
    ["rcrt1.o", "crti.o", "crtbeginS.o", "libunwind.a", "libc.a", "crtendS.o", "crtn.o"];

/// Os argumentos do `lld` para um executável Linux estático. `dir` tem os [`MUSL_FILES`].
///
/// Estático e PIE ao mesmo tempo (`rcrt1.o` faz as relocações ao arrancar), com o mesmo endurecimento dos
/// outros binários. O `--eh-frame-hdr` é o que deixa um pânico do Rust ser apanhado.
pub fn musl_link_args(dir: &Path, obj: &Path, rt_lib: &Path, out: &Path) -> Vec<OsString> {
    let mut v: Vec<OsString> = [
        "-static", "-pie", "--no-dynamic-linker", "--eh-frame-hdr", "--gc-sections", "-s", "--build-id=none",
        "-z", "text", "-z", "relro", "-z", "now", "-z", "noexecstack", "-o",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    v.push(out.into());
    let (start, rest) = MUSL_FILES.split_at(3);
    v.extend(start.iter().map(|f| dir.join(f).into()));
    v.push(obj.into());
    v.push(rt_lib.into());
    v.extend(rest.iter().map(|f| dir.join(f).into()));
    v
}

/// Liga um executável Linux estático com o `lld` que vem no `ayize`: não é preciso nenhum linker instalado.
#[cfg(feature = "llvm")]
pub fn link_musl(dir: &Path, obj: &Path, rt_lib: &Path, out: &Path) -> Result<(), String> {
    use std::ffi::{c_char, c_int, CString};
    extern "C" {
        fn ayize_lld_elf(args: *const *const c_char, count: usize, errors: *mut c_char, capacity: usize) -> c_int;
    }
    let args = std::iter::once("ld.lld".into())
        .chain(musl_link_args(dir, obj, rt_lib, out))
        .map(|a| CString::new(a.to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "native build: a temporary path has a NUL byte".to_string())?;
    let pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let mut errors = vec![0u8; 16 * 1024];
    // O `lld` guarda estado global enquanto liga: um de cada vez.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: `pointers` aponta para `args`, vivo até ao fim da função, e o tamanho é o dele; `errors` tem
    // `errors.len()` bytes, e a função acaba sempre o texto com `\0` dentro deles.
    let code = unsafe {
        ayize_lld_elf(pointers.as_ptr(), pointers.len(), errors.as_mut_ptr().cast(), errors.len())
    };
    if code == 0 {
        return Ok(());
    }
    let end = errors.iter().position(|b| *b == 0).unwrap_or(errors.len());
    Err(format!("native build: the built-in linker failed:\n{}", String::from_utf8_lossy(&errors[..end]).trim_end()))
}

/// Liga `obj` + `rt_lib` num executável `out` com o linker resolvido (`$CC` ou `cc`). Erro claro
/// (com o stderr do linker) se falhar, ou se o linker não existir.
pub fn link_object(obj: &Path, out: &Path, rt_lib: &Path, target: Option<&Target>) -> Result<(), String> {
    let linker = resolve_linker();
    let name = linker.program.to_string_lossy().into_owned();
    let output = std::process::Command::new(&linker.program)
        .args(link_args(&linker, obj, rt_lib, out))
        .args(target_link_args(target))
        .output();
    match output {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!(
            "native build: linker `{name}` failed ({}):\n{}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "native build: C linker `{name}` not found. Install a C toolchain (cc/clang/gcc) or set \
             the CC environment variable to the linker to use."
        )),
        Err(e) => Err(format!("native build: could not run linker `{name}`: {e}")),
    }
}

/// Põe o executável já ligado no destino `out`, substituindo o ficheiro que lá estiver.
///
/// Nunca escreve por cima do conteúdo do ficheiro antigo: em macOS, o kernel guarda a assinatura por
/// ficheiro, e um binário reescrito no lugar é morto ao arrancar; em Linux, falhava se o antigo
/// estivesse a correr.
pub fn install_exe(exe: &Path, out: &Path) -> Result<(), String> {
    let err = |e: std::io::Error| format!("native build: could not write '{}': {e}", out.display());
    // Um destino que não é um ficheiro (`-o /dev/null`) não se substitui: escreve-se nele.
    let replace = out.symlink_metadata().map_or(true, |m| m.is_file() || m.is_symlink());
    if replace {
        if std::fs::rename(exe, out).is_ok() {
            return Ok(());
        }
        // O temporário costuma estar noutro sistema de ficheiros: copia.
        match std::fs::remove_file(out) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(err(e)),
            _ => {}
        }
    }
    std::fs::copy(exe, out).map(|_| ()).map_err(err)
}

/// Um ficheiro-objecto temporário num directório PRIVADO e único, removido no `Drop` (auditoria M3).
#[derive(Debug)]
pub struct ObjTemp {
    dir: PathBuf,
    path: PathBuf,
}

impl ObjTemp {
    /// Cria um directório novo em `std::env::temp_dir()` (falha se já existir → nunca reutiliza um
    /// caminho de outro; `0700` em Unix) e, lá dentro, `program.o` com `O_EXCL` (`create_new`).
    pub fn create() -> Result<Self, String> {
        Self::create_in(&std::env::temp_dir())
    }

    /// Como `create`, num directório-base dado (testes).
    pub fn create_in(base: &Path) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        for _ in 0..64 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("ayize-aot-{}-{n}-{nanos:08x}", std::process::id()));
            match make_private_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "native build: could not create a temporary directory in {}: {e}",
                        base.display()
                    ))
                }
            }
            let path = dir.join("program.o");
            let created = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path);
            return match created {
                Ok(_) => Ok(ObjTemp { dir, path }),
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    Err(format!(
                        "native build: could not create the object file: {e}"
                    ))
                }
            };
        }
        Err("native build: could not find a free temporary directory name".to_string())
    }

    /// Onde ligar o executável antes de o pôr no destino: sempre com o mesmo nome.
    pub fn exe_path(&self) -> PathBuf {
        self.dir.join("a.out")
    }

    /// A pasta privada, para o que mais a ligação precisar.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// O caminho do ficheiro-objecto (para o LLVM escrever e o linker ler).
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ObjTemp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().create(dir)
}

/// `true` se o ficheiro contém TODOS os `stamps` (procura em fluxo, por blocos com sobreposição —
/// a `libayize_rt_std.a` de debug tem centenas de MB, não se carrega inteira em memória).
pub fn file_contains_stamps(path: &Path, stamps: &[&[u8]]) -> std::io::Result<bool> {
    let mut f = std::fs::File::open(path)?;
    let max = stamps.iter().map(|s| s.len()).max().unwrap_or(0);
    if max == 0 {
        return Ok(true);
    }
    let mut found = vec![false; stamps.len()];
    let mut buf = vec![0u8; 1 << 20];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        carry.extend_from_slice(&buf[..n]);
        for (i, st) in stamps.iter().enumerate() {
            if !found[i] && contains(&carry, st) {
                found[i] = true;
            }
        }
        if found.iter().all(|x| *x) {
            return Ok(true);
        }
        // guarda só a cauda (max-1 bytes) para apanhar um carimbo que atravesse dois blocos.
        let keep = carry.len().min(max - 1);
        carry.drain(..carry.len() - keep);
    }
    Ok(found.iter().all(|x| *x))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// O directório das staticlibs do runtime instaladas para `triple` (AEP-0034 F1):
/// `<ayize_home>/lib/<triple>/`.
pub fn installed_lib_dir(triple: &str) -> Option<PathBuf> {
    ayize_target::ayize_home().map(|h| h.join("lib").join(triple))
}

/// Os directórios onde procurar as staticlibs do runtime, por esta ordem:
/// 1. a instalação, `~/.ayize/lib/<triple>/` (ou `$AYIZE_HOME/lib/<triple>/`), para que o
///    `build --native` funcione fora do repositório (AEP-0034 F1);
/// 2. `<prefixo>/lib/<triple>/` ao lado do executável (`<prefixo>/bin/ayize`), para uma instalação
///    noutro sítio;
/// 3. `target/<perfil>/[deps/]` a partir do executável corrente, e `target/{debug,release}` do
///    workspace (o caso de quem desenvolve a Ayize, e dos testes).
///
/// A ordem não decide sozinha: só se liga uma staticlib com o carimbo de ABI deste compilador
/// (`select_staticlib`), por isso uma instalação antiga é rejeitada e a procura continua.
pub fn staticlib_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let triple = host_triple();
    if let Some(d) = installed_lib_dir(triple) {
        dirs.push(d);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(Path::parent) {
            dirs.push(prefix.join("lib").join(triple));
        }
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("deps"));
            if let Some(parent) = dir.parent() {
                dirs.push(parent.to_path_buf()); // deps/<bin> → target/<perfil>
                dirs.push(parent.join("deps"));
            }
        }
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(ws) = here.parent().and_then(|p| p.parent()) {
        for prof in ["debug", "release"] {
            dirs.push(ws.join("target").join(prof));
            dirs.push(ws.join("target").join(prof).join("deps"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

/// Os candidatos `<stem>.a` e `<stem>-<hash>.a` em `dirs`, por ordem DETERMINÍSTICA (directório a
/// directório; o nome limpo primeiro; depois os com hash por ordem alfabética) — nunca por mtime.
pub fn staticlib_candidates(stem: &str, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let clean = format!("{stem}.a");
    let prefix = format!("{stem}-");
    for d in dirs {
        let c = d.join(&clean);
        if c.is_file() {
            out.push(c);
        }
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        let mut hashed: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.starts_with(&prefix) && n.ends_with(".a")
            })
            .map(|e| e.path())
            .collect();
        hashed.sort();
        out.extend(hashed);
    }
    out
}

/// Escolhe, de `candidates`, a PRIMEIRA staticlib que contém todos os `stamps` (o carimbo de ABI do
/// runtime que este compilador conhece). Nenhuma → erro claro com os caminhos rejeitados.
pub fn select_staticlib(
    stem: &str,
    candidates: &[PathBuf],
    stamps: &[&[u8]],
) -> Result<PathBuf, String> {
    let mut rejected = Vec::new();
    for c in candidates {
        match file_contains_stamps(c, stamps) {
            Ok(true) => return Ok(c.clone()),
            Ok(false) => rejected.push(format!(
                "{} (ABI stamp mismatch — stale or other build)",
                c.display()
            )),
            Err(e) => rejected.push(format!("{} (unreadable: {e})", c.display())),
        }
    }
    let wanted = stamps
        .first()
        .map(|s| {
            String::from_utf8_lossy(s)
                .trim_end_matches('\0')
                .to_string()
        })
        .unwrap_or_default();
    if rejected.is_empty() {
        Err(format!(
            "native build: could not locate {stem}.a (the native runtime staticlib). It ships with \
             the release in ~/.ayize/lib/{triple}/; when building from source, run \
             `cargo build --release --features jit` so cargo emits it under target/<profile>/. \
             `ayize doctor` shows where it was looked for.",
            triple = host_triple()
        ))
    } else {
        Err(format!(
            "native build: no {stem}.a matches this compiler's runtime ABI ({wanted}). Rejected:\n  {}\n\
             Reinstall the release (its staticlibs go in ~/.ayize/lib/<triple>/) or rebuild with \
             `cargo build --features jit` (same profile as the ayize binary).",
            rejected.join("\n  ")
        ))
    }
}

/// Localiza a staticlib `stem` que contém os `stamps` (ver `select_staticlib`).
pub fn locate_staticlib(stem: &str, stamps: &[&[u8]]) -> Result<PathBuf, String> {
    let dirs = staticlib_dirs();
    select_staticlib(stem, &staticlib_candidates(stem, &dirs), stamps)
}

/// As staticlibs do runtime que o AOT liga, e onde cada uma foi encontrada (com o carimbo de ABI
/// deste compilador) ou porque não foi. É o que o `ayize doctor` mostra (AEP-0034 F1).
#[cfg(feature = "llvm")]
pub fn runtime_staticlibs() -> Vec<(&'static str, Result<PathBuf, String>)> {
    vec![
        (
            "libayize_rt",
            locate_staticlib("libayize_rt", &[ayize_rt::ABI_STAMP.as_bytes()]),
        ),
        (
            "libayize_rt_std",
            locate_staticlib(
                "libayize_rt_std",
                &[
                    ayize_rt_std::ABI_STAMP.as_bytes(),
                    ayize_rt::ABI_STAMP.as_bytes(),
                ],
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> ObjTemp {
        ObjTemp::create().expect("temp dir")
    }

    #[test]
    fn linker_honra_cc_senao_cc() {
        assert_eq!(resolve_linker_from(None).program, OsString::from("cc"));
        assert_eq!(
            resolve_linker_from(Some("".into())).program,
            OsString::from("cc")
        );
        let l = resolve_linker_from(Some("ccache  clang".into()));
        assert_eq!(l.program, OsString::from("ccache"));
        assert_eq!(l.pre_args, vec![OsString::from("clang")]);
    }

    #[test]
    fn link_args_tem_hardening_e_saida_no_fim() {
        let l = resolve_linker_from(None);
        let a = link_args(
            &l,
            Path::new("/t/p.o"),
            Path::new("/t/r.a"),
            Path::new("out"),
        );
        let s: Vec<String> = a.iter().map(|x| x.to_string_lossy().into_owned()).collect();
        assert_eq!(&s[..2], &["/t/p.o", "/t/r.a"]);
        assert_eq!(&s[s.len() - 2..], &["-o", "out"]);
        if cfg!(target_os = "macos") {
            assert!(s.iter().all(|x| !x.contains("-z,")), "ld64 não aceita -z");
            assert!(s.contains(&"-Wl,-dead_strip".to_string()));
        } else {
            for f in ["-pie", "-Wl,-z,relro", "-Wl,-z,now"] {
                assert!(s.contains(&f.to_string()), "falta {f}");
            }
        }
    }

    #[test]
    fn install_exe_substitui_o_ficheiro_e_nao_o_reescreve() {
        let t = ObjTemp::create().expect("temp dir");
        let out = t.path().with_file_name("destino");
        std::fs::write(&out, "antigo").unwrap();
        let old = t.path().with_file_name("antigo");
        std::fs::hard_link(&out, &old).unwrap();
        std::fs::write(t.exe_path(), "novo").unwrap();
        install_exe(&t.exe_path(), &out).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "novo");
        // o conteúdo antigo ficou intacto: o destino é outro ficheiro.
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "antigo");

        std::fs::write(t.exe_path(), "novo").unwrap();
        let missing = t.path().with_file_name("nao").join("existe");
        assert!(install_exe(&t.exe_path(), &missing).unwrap_err().contains("could not write"));
    }

    #[test]
    fn obj_temp_e_unico_privado_e_removido() {
        let (dir, path);
        {
            let a = scratch();
            let b = scratch();
            assert_ne!(a.path(), b.path());
            assert!(a.path().is_file());
            path = a.path().to_path_buf();
            dir = path.parent().unwrap().to_path_buf();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o700);
            }
            // o objecto NUNCA fica ao lado do output: está no temp privado.
            assert!(dir.starts_with(std::env::temp_dir()));
        }
        assert!(!path.exists() && !dir.exists(), "removido no Drop");
    }

    #[test]
    fn stamp_seleciona_o_build_certo_nao_o_mais_recente() {
        let t = scratch();
        let d = t.path().parent().unwrap().to_path_buf();
        let good = d.join("libfoo-aaaa.a");
        let stale = d.join("libfoo-zzzz.a");
        // o carimbo atravessa a fronteira de um bloco de 1 MiB (testa a sobreposição).
        let mut bytes = vec![b'x'; (1 << 20) - 5];
        bytes.extend_from_slice(b"STAMP-1\0");
        std::fs::write(&good, &bytes).unwrap();
        std::fs::write(&stale, b"....STAMP-0\0....").unwrap(); // escrito por último (mais recente)
        let cands = staticlib_candidates("libfoo", std::slice::from_ref(&d));
        assert_eq!(cands, vec![good.clone(), stale.clone()]);
        let picked = select_staticlib("libfoo", &cands, &[b"STAMP-1\0"]).unwrap();
        assert_eq!(picked, good);
        // só o velho → erro claro que nomeia o rejeitado.
        let err =
            select_staticlib("libfoo", std::slice::from_ref(&stale), &[b"STAMP-1\0"]).unwrap_err();
        assert!(
            err.contains("ABI stamp mismatch") && err.contains("libfoo-zzzz.a"),
            "{err}"
        );
        // todos os carimbos são exigidos.
        assert!(!file_contains_stamps(&good, &[b"STAMP-1\0", b"OTHER"]).unwrap());
        // nenhum candidato → erro de "não encontrado".
        assert!(select_staticlib("libfoo", &[], &[b"x"])
            .unwrap_err()
            .contains("could not locate"));
    }

    /// A instalação vem primeiro na procura: é o que faz o `build --native` funcionar fora do
    /// checkout (AEP-0034 F1).
    #[test]
    fn a_instalacao_vem_primeiro_na_procura() {
        let dirs = staticlib_dirs();
        if let Some(inst) = installed_lib_dir(host_triple()) {
            assert_eq!(dirs.first(), Some(&inst));
            assert!(inst.ends_with(Path::new("lib").join(host_triple())));
        }
    }

    /// A staticlib REAL do `ayize-rt` deste build contém o carimbo que o compilador conhece — o
    /// caminho que o AOT percorre antes de ligar (sem precisar do LLVM).
    #[test]
    fn staticlib_real_do_runtime_tem_o_carimbo() {
        let lib = locate_staticlib("libayize_rt", &[ayize_rt::ABI_STAMP.as_bytes()])
            .expect("the libayize_rt staticlib from this build must carry ayize_rt::ABI_STAMP");
        assert!(lib.to_string_lossy().contains("libayize_rt"));
        assert!(ayize_rt::ABI_STAMP.starts_with("AYIZE_RT_ABI_STAMP/v1/ayize-rt/"));
    }

    /// Idem para a ponte da stdlib: a `libayize_rt_std.a` deste build tem os DOIS carimbos (o seu e
    /// o do `ayize-rt` que embute) — e uma staticlib de outro build (outra fonte) é rejeitada.
    #[test]
    fn staticlib_real_da_ponte_tem_os_dois_carimbos() {
        let stamps: [&[u8]; 2] = [
            ayize_rt_std::ABI_STAMP.as_bytes(),
            ayize_rt::ABI_STAMP.as_bytes(),
        ];
        let lib = locate_staticlib("libayize_rt_std", &stamps)
            .expect("the libayize_rt_std staticlib from this build must carry both ABI stamps");
        assert!(lib.to_string_lossy().contains("libayize_rt_std"));
    }

    /// Liga DE VERDADE (sem LLVM): um `main` em C, compilado com o mesmo `cc`, chama o runtime e é
    /// ligado por `link_object` à staticlib real — exercita a linha de comando completa (incluindo
    /// as flags de hardening) no linker do sistema. Sem compilador C disponível, o teste é ignorado.
    #[test]
    fn link_object_liga_um_executavel_real_com_hardening() {
        let t = scratch();
        let d = t.path().parent().unwrap().to_path_buf();
        let c = d.join("main.c");
        std::fs::write(&c, "void ayize_rt_print_int(long long);\nint main(void){ayize_rt_print_int(42);return 0;}\n").unwrap();
        let obj = d.join("main.o");
        let linker = resolve_linker();
        let cc = std::process::Command::new(&linker.program)
            .args(&linker.pre_args)
            .args(["-c", "-fPIC"])
            .arg(&c)
            .arg("-o")
            .arg(&obj)
            .output();
        match cc {
            Ok(o) if o.status.success() => {}
            _ => {
                eprintln!("skipping: no working C compiler for the link test");
                return;
            }
        }
        let rt = locate_staticlib("libayize_rt", &[ayize_rt::ABI_STAMP.as_bytes()]).unwrap();
        let exe = d.join("prog");
        link_object(&obj, &exe, &rt, None).expect("link must succeed with the hardening flags");
        let out = std::process::Command::new(&exe)
            .output()
            .expect("run linked binary");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");
    }

    /// O `lld` embebido devolve o erro em vez de acabar o processo, e pode voltar a ser chamado.
    #[cfg(feature = "llvm")]
    #[test]
    fn o_lld_devolve_os_erros() {
        let t = scratch();
        std::fs::write(t.path(), "not an object").unwrap();
        for _ in 0..2 {
            let e = link_musl(t.dir(), t.path(), &t.dir().join("missing.a"), &t.exe_path()).unwrap_err();
            assert!(e.contains("built-in linker failed") && e.contains("missing.a"), "{e}");
            assert!(!t.exe_path().exists());
        }
    }

    #[test]
    fn um_executavel_musl_e_estatico_e_endurecido() {
        let p = Path::new;
        let v = musl_link_args(p("/d"), p("/d/program.o"), p("/d/rt.a"), p("/d/a.out"));
        let v: Vec<_> = v.iter().map(|a| a.to_str().unwrap()).collect();
        for want in ["-static", "-pie", "--no-dynamic-linker", "--eh-frame-hdr", "relro", "now", "noexecstack"] {
            assert!(v.contains(&want), "{want}");
        }
        // O arranque antes do programa, e a `libc.a` depois de quem a usa.
        let at = |f: &str| v.iter().position(|a| *a == f).unwrap();
        assert!(at("/d/rcrt1.o") < at("/d/program.o") && at("/d/program.o") < at("/d/rt.a"));
        assert!(at("/d/rt.a") < at("/d/libunwind.a") && at("/d/libunwind.a") < at("/d/libc.a"));
    }
}
