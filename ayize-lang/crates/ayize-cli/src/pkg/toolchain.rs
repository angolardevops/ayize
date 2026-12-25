//! O que os outros alvos precisam: instalar, verificar e listar (AEP-0034, Fases 1 e 2).
//!
//! Há dois pacotes por alvo: o **runtime** (`build --target`), um executável, e as **bibliotecas nativas**
//! (`build --native --target`), com as staticlibs do runtime e, em Linux, a musl. Um runtime é um executável que vai dentro de tudo o que o utilizador distribui, por isso nunca se usa
//! sem se provar de onde vem. Cada alvo é UM ficheiro, que se copia para uma máquina sem rede:
//!
//! ```text
//! "AYZTC001" | tamanho do manifesto (u32 LE) | manifesto | assinatura Ed25519 (64) | conteúdo
//! ```
//!
//! A assinatura cobre o manifesto, e o manifesto traz o tamanho e o SHA-256 do conteúdo. O ficheiro
//! instala-se tal como veio, e volta a ser verificado em cada `build`: o que se altera depois de instalado
//! é recusado como o que chega alterado.

use ayize_target::Target;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"AYZTC001";
const SIGNATURE_LEN: usize = 64;
const MAX_MANIFEST: usize = 4096;
const MAX_PACKAGE: usize = 256 * 1024 * 1024;

/// As chaves públicas das releases, uma por linha (hex). Duas durante uma troca de chave.
const RELEASE_KEYS: &str = include_str!("../../toolchain-keys.txt");

/// Uma chave extra, escolhida ao COMPILAR o `ayize`: a CI assina com uma chave que só vive numa corrida.
/// Não há forma de acrescentar uma ao correr.
const BUILD_KEY: Option<&str> = option_env!("AYIZE_TOOLCHAIN_PUBKEY");

/// Os dois pacotes de um alvo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Runtime,
    Native,
}

impl Kind {
    /// Como se chama nas mensagens.
    fn noun(self) -> &'static str {
        match self {
            Kind::Runtime => "runtime",
            Kind::Native => "native libraries",
        }
    }

    /// O nome no pacote (`ayize-<tag>-<versão>-<triple>.aytc`), no manifesto e na instalação.
    fn tag(self) -> &'static str {
        match self {
            Kind::Runtime => "runtime",
            Kind::Native => "native",
        }
    }

    /// O comando que o instala.
    fn fix(self, t: &Target) -> String {
        let flag = if self == Kind::Native { " --native" } else { "" };
        format!("fix: ayize toolchain add {}{flag}", t.name())
    }
}

/// O que o manifesto diz do conteúdo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Manifest {
    kind: Kind,
    version: String,
    triple: String,
    /// Só num runtime.
    payload_format: Option<u64>,
    size: usize,
    sha256: String,
    /// Só nas bibliotecas nativas: o tamanho e o nome de cada ficheiro, pela ordem em que estão.
    files: Vec<(usize, String)>,
}

impl Manifest {
    /// Uma linha por campo, por esta ordem e sem mais nada: não há duas formas de ler o que foi assinado.
    fn parse(text: &str) -> Result<Manifest, String> {
        let mut lines = text.lines();
        let mut field = |name: &str| {
            lines
                .next()
                .and_then(|l| l.strip_prefix(name)?.strip_prefix(' '))
                .map(str::to_string)
                .ok_or_else(|| format!("invalid manifest (expected `{name}`)"))
        };
        let number = |s: String| s.parse::<u64>().map_err(|_| "invalid manifest (number)".to_string());
        let kind = if text.starts_with("ayize-native ") { Kind::Native } else { Kind::Runtime };
        if field(&format!("ayize-{}", kind.tag()))? != "1" {
            return Err("this package needs a newer ayize".into());
        }
        let size = |s: String| usize::try_from(number(s)?).map_err(|_| "invalid manifest (size)".to_string());
        let mut m = Manifest {
            kind,
            version: field("version")?,
            triple: field("triple")?,
            payload_format: if kind == Kind::Runtime { Some(number(field("payload-format")?)?) } else { None },
            size: size(field("size")?)?,
            sha256: field("sha256")?,
            files: Vec::new(),
        };
        if kind == Kind::Runtime {
            return if lines.next().is_some() { Err("invalid manifest (extra lines)".into()) } else { Ok(m) };
        }
        let mut left = m.size;
        for l in lines {
            let bad = || "invalid manifest (file)".to_string();
            let (n, name) = l.strip_prefix("file ").and_then(|l| l.split_once(' ')).ok_or_else(bad)?;
            let n = size(n.to_string())?;
            left = left.checked_sub(n).ok_or_else(bad)?;
            m.files.push((n, name.to_string()));
        }
        if left != 0 {
            return Err("invalid manifest (the files do not add up to the size)".into());
        }
        Ok(m)
    }
}

fn parse_key(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.trim();
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(k)
}

fn trusted_keys() -> Vec<[u8; 32]> {
    let release = RELEASE_KEYS.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#'));
    release.chain(BUILD_KEY).filter_map(parse_key).collect()
}

/// Abre um pacote: a assinatura, e só depois o conteúdo. Devolve o manifesto e onde começa o conteúdo.
fn open(package: &[u8], keys: &[[u8; 32]]) -> Result<(Manifest, usize), String> {
    let truncated = || "not an ayize package, or truncated".to_string();
    let rest = package.strip_prefix(MAGIC.as_slice()).ok_or_else(truncated)?;
    let len = rest.get(..4).ok_or_else(truncated)?;
    let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
    if len > MAX_MANIFEST {
        return Err(truncated());
    }
    let manifest = rest.get(4..4 + len).ok_or_else(truncated)?;
    let signature = rest.get(4 + len..4 + len + SIGNATURE_LEN).ok_or_else(truncated)?;
    if keys.is_empty() {
        return Err("this ayize was built without a release key, so it can't verify packages (install a release)".into());
    }
    let signed = keys.iter().any(|k| {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, k).verify(manifest, signature).is_ok()
    });
    if !signed {
        return Err("the signature is not valid: the package was modified, or was not signed by the ayize release key".into());
    }
    let m = Manifest::parse(std::str::from_utf8(manifest).map_err(|_| "invalid manifest (not UTF-8)")?)?;
    let start = MAGIC.len() + 4 + len + SIGNATURE_LEN;
    let content = &package[start..];
    if content.len() != m.size || sha256_hex(content) != m.sha256 {
        return Err("the content does not match its signed SHA-256: the package was modified or is incomplete".into());
    }
    Ok((m, start))
}

/// Com o `ring`, e não com a da stdlib: são dezenas de MB em cada `build`.
fn sha256_hex(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// O pacote serve a ESTE `ayize`? O programa vai dentro dele com o formato e a linguagem desta versão.
fn check_version(m: &Manifest, version: &str) -> Result<(), String> {
    if m.version != version || m.payload_format.is_some_and(|f| f != super::payload::FORMAT_VERSION) {
        return Err(format!("the package is from ayize {}, and this is ayize {version}", m.version));
    }
    Ok(())
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn package_path(t: &Target, kind: Kind) -> Result<PathBuf, String> {
    let home = super::git::ayize_home()?;
    Ok(home.join("lib").join(t.triple).join(format!("{}.aytc", kind.tag())))
}

/// O runtime instalado de `t`, verificado: os bytes do executável.
pub fn runtime(t: &Target) -> Result<Vec<u8>, String> {
    let (mut package, _, start) = load(t, Kind::Runtime)?;
    package.drain(..start);
    Ok(package)
}

/// As bibliotecas nativas instaladas de um alvo, já verificadas.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub struct NativeLibs {
    package: Vec<u8>,
    start: usize,
    files: Vec<(usize, String)>,
}

#[cfg_attr(not(feature = "jit"), allow(dead_code))]
impl NativeLibs {
    pub fn load(t: &Target) -> Result<NativeLibs, String> {
        let (package, m, start) = load(t, Kind::Native)?;
        Ok(NativeLibs { package, start, files: m.files })
    }

    fn file(&self, name: &str) -> Option<&[u8]> {
        let mut at = self.start;
        for (size, n) in &self.files {
            if n == name {
                return self.package.get(at..at + size);
            }
            at += size;
        }
        None
    }

    /// Escreve um dos ficheiros em `to`. O nome é o que o compilador pede, nunca o que o pacote diz.
    pub fn write(&self, name: &str, to: &Path) -> Result<(), String> {
        let bytes = self.file(name).ok_or_else(|| format!("the native libraries package has no {name}"))?;
        std::fs::write(to, bytes).map_err(|e| format!("could not write {}: {e}", to.display()))
    }
}

/// Lê e verifica um pacote instalado: os bytes, o manifesto e onde começa o conteúdo.
fn load(t: &Target, kind: Kind) -> Result<(Vec<u8>, Manifest, usize), String> {
    let path = package_path(t, kind)?;
    let (name, noun, fix) = (t.name(), kind.noun(), kind.fix(t));
    let package = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let verb = if kind == Kind::Native { "are" } else { "is" };
            return Err(format!("the {noun} for {name} {verb} not installed\n  {fix}"));
        }
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let (m, start) = verify(&package, t, kind, &trusted_keys(), VERSION)
        .map_err(|e| format!("cannot use the installed {noun} for {name}: {e}\n  {fix}"))?;
    Ok((package, m, start))
}

/// Tudo o que um pacote tem de cumprir para servir de `kind` de `t`. Devolve onde o conteúdo começa.
fn verify(package: &[u8], t: &Target, kind: Kind, keys: &[[u8; 32]], version: &str) -> Result<(Manifest, usize), String> {
    let (m, start) = open(package, keys)?;
    if m.kind != kind {
        return Err(format!("the package has the {}, not the {}", m.kind.noun(), kind.noun()));
    }
    if m.triple != t.triple {
        return Err(format!("the package is for {}, not for {}", m.triple, t.triple));
    }
    check_version(&m, version)?;
    Ok((m, start))
}

/// O estado de um alvo, para o `toolchain list` e o `doctor`. `None` se não estiver instalado.
pub fn installed(t: &Target, kind: Kind) -> Option<Result<String, String>> {
    let package = std::fs::read(package_path(t, kind).ok()?).ok()?;
    Some(verify(&package, t, kind, &trusted_keys(), VERSION).map(|_| VERSION.to_string()))
}

/// Instala um pacote já em memória. Só escreve depois de verificar, e de uma vez.
fn install(package: &[u8], t: &Target, kind: Kind) -> Result<PathBuf, String> {
    verify(package, t, kind, &trusted_keys(), VERSION)?;
    let path = package_path(t, kind)?;
    let dir = path.parent().expect("lib/<triple>/");
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    ayize_stdlib::io::atomic_replace(&path, package, None)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(path)
}

/// `ayize toolchain add --file`: o alvo e o tipo vêm no manifesto. Se `expected` vier, tem de ser esse alvo.
pub fn add_file(file: &Path, expected: Option<&'static Target>) -> Result<(&'static Target, Kind), String> {
    let package = std::fs::read(file).map_err(|e| format!("could not read {}: {e}", file.display()))?;
    let (m, _) = open(&package, &trusted_keys()).map_err(|e| format!("{}: {e}", file.display()))?;
    let t = match expected {
        Some(t) => t,
        None => ayize_target::parse(&m.triple)?,
    };
    install(&package, t, m.kind).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok((t, m.kind))
}

/// `ayize toolchain add <alvo>`: descarrega o pacote da release desta versão.
pub fn add_download(t: &'static Target, kind: Kind) -> Result<(), String> {
    let url = format!(
        "https://github.com/angolardevops/ayize/releases/download/v{VERSION}/ayize-{}-{VERSION}-{}.aytc",
        kind.tag(),
        t.triple
    );
    println!("downloading {url}");
    let package = download(&url)?;
    install(&package, t, kind).map(|_| ())
}

/// Um `GET` que segue redireccionamentos (o GitHub responde com um), sempre por HTTPS.
fn download(url: &str) -> Result<Vec<u8>, String> {
    let limits = ayize_stdlib::netsec::Limits { max_body_bytes: MAX_PACKAGE, ..Default::default() };
    let mut url = url.to_string();
    for _ in 0..5 {
        if !url.starts_with("https://") {
            return Err(format!("refusing to download over an insecure connection: {url}"));
        }
        let (status, headers, body) = ayize_stdlib::http::request_full("GET", &url, &[], None, &limits)
            .map_err(|e| format!("could not download {url}: {e}"))?;
        match status {
            200 => return Ok(body),
            301 | 302 | 303 | 307 | 308 => {
                url = headers
                    .into_iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                    .map(|(_, v)| v)
                    .ok_or("the server redirected without saying where")?;
            }
            404 => return Err(format!("there is no package for this version of ayize at {url}")),
            s => return Err(format!("could not download {url}: HTTP {s}")),
        }
    }
    Err("too many redirects".into())
}

/// `ayize toolchain remove`: `false` se não estava instalado.
pub fn remove(t: &Target) -> Result<bool, String> {
    let mut removed = false;
    for kind in [Kind::Runtime, Kind::Native] {
        let path = package_path(t, kind)?;
        match std::fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not remove {}: {e}", path.display())),
        }
        // Só sai se ficou vazia: as staticlibs do AOT desta máquina vivem na mesma pasta.
        let _ = std::fs::remove_dir(path.parent().expect("lib/<triple>/"));
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair;

    fn key() -> (ring::signature::Ed25519KeyPair, [u8; 32]) {
        let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let public = pair.public_key().as_ref().try_into().unwrap();
        (pair, public)
    }

    fn package(version: &str, triple: &str, runtime: &[u8]) -> Vec<u8> {
        let manifest = format!(
            "ayize-runtime 1\nversion {version}\ntriple {triple}\npayload-format {}\nsize {}\nsha256 {}\n",
            super::super::payload::FORMAT_VERSION,
            runtime.len(),
            ayize_stdlib::hash::sha256_hex(runtime)
        );
        sign(&manifest, runtime)
    }

    fn sign(manifest: &str, content: &[u8]) -> Vec<u8> {
        let mut p = MAGIC.to_vec();
        p.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
        p.extend_from_slice(manifest.as_bytes());
        p.extend_from_slice(key().0.sign(manifest.as_bytes()).as_ref());
        p.extend_from_slice(content);
        p
    }

    fn native(files: &str, content: &[u8]) -> Vec<u8> {
        let head = format!("ayize-native 1\nversion 1.2.3\ntriple {MUSL}\nsize {}\nsha256 {}\n", content.len(), sha256_hex(content));
        sign(&(head + files), content)
    }

    #[test]
    fn as_bibliotecas_nativas() {
        let t = ayize_target::parse("linux-x64").unwrap();
        let v = |p: &[u8], kind| verify(p, t, kind, &[key().1], "1.2.3");
        let p = native("file 3 a.o\nfile 4 libc.a\n", b"AAACCCC");
        let (m, start) = v(&p, Kind::Native).unwrap();
        let libs = NativeLibs { package: p.clone(), start, files: m.files };
        assert_eq!((libs.file("a.o"), libs.file("libc.a"), libs.file("x")), (Some(&b"AAA"[..]), Some(&b"CCCC"[..]), None));
        // Um pacote não serve de outro.
        assert!(v(&p, Kind::Runtime).unwrap_err().contains("has the native libraries, not the runtime"));
        assert!(v(&package("1.2.3", MUSL, b"R"), Kind::Native).unwrap_err().contains("has the runtime, not the native"));
        // Os tamanhos dos ficheiros têm de dar o total.
        for bad in ["file 3 a.o\n", "file 8 a.o\n", "file x a.o\n", "file 7\n", "other\n"] {
            assert!(v(&native(bad, b"AAACCCC"), Kind::Native).unwrap_err().contains("invalid manifest"), "{bad}");
        }
    }

    const MUSL: &str = "x86_64-unknown-linux-musl";

    #[test]
    fn um_pacote_bom_e_aceite() {
        let t = ayize_target::parse("linux-x64").unwrap();
        let p = package("1.2.3", MUSL, b"RUNTIME");
        let (_, start) = verify(&p, t, Kind::Runtime, &[[0; 32], key().1], "1.2.3").unwrap();
        assert_eq!(&p[start..], b"RUNTIME");
    }

    /// Cada recusa tem a sua mensagem.
    #[test]
    fn o_que_nao_serve_e_recusado() {
        let t = ayize_target::parse("linux-x64").unwrap();
        let good = package("1.2.3", MUSL, b"RUNTIME");
        let e = |p: &[u8], keys: &[[u8; 32]], v: &str| verify(p, t, Kind::Runtime, keys, v).unwrap_err();
        let keys = [key().1];
        assert!(e(&good, &keys, "1.2.4").contains("from ayize 1.2.3, and this is ayize 1.2.4"));
        assert!(e(&good, &[[9; 32]], "1.2.3").contains("signature is not valid"));
        assert!(e(&good, &[], "1.2.3").contains("without a release key"));
        assert!(e(&package("1.2.3", "aarch64-apple-darwin", b"R"), &keys, "1.2.3").contains("is for aarch64-apple-darwin"));
        assert!(e(b"\x7fELF", &keys, "1.2.3").contains("not an ayize package"));
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(e(&bad, &keys, "1.2.3").contains("signed SHA-256"));
        let mut longer = good.clone();
        longer.push(0);
        assert!(e(&longer, &keys, "1.2.3").contains("signed SHA-256"));
    }

    /// Nenhum byte se altera e nenhum corte se faz sem ser recusado.
    #[test]
    fn qualquer_alteracao_e_recusada() {
        let t = ayize_target::parse("linux-x64").unwrap();
        let good = package("1.2.3", MUSL, b"RUNTIME");
        let keys = [key().1];
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x20;
            assert!(verify(&bad, t, Kind::Runtime, &keys, "1.2.3").is_err(), "byte {i}");
            assert!(verify(&good[..i], t, Kind::Runtime, &keys, "1.2.3").is_err(), "cortado em {i}");
        }
    }

    #[test]
    fn as_chaves_do_repositorio_sao_validas() {
        for l in RELEASE_KEYS.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
            assert!(parse_key(l).is_some(), "{l}");
        }
        assert!(parse_key("abc").is_none() && parse_key(&"é".repeat(32)).is_none());
    }
}
