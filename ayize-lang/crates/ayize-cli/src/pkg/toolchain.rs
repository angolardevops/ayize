//! Os runtimes dos outros alvos: instalar, verificar e listar (AEP-0034, Fase 1).
//!
//! Um runtime é um executável que vai dentro de tudo o que o utilizador distribui, por isso nunca se usa
//! sem se provar de onde vem. Cada alvo é UM ficheiro, que se copia para uma máquina sem rede:
//!
//! ```text
//! "AYZTC001" | tamanho do manifesto (u32 LE) | manifesto | assinatura Ed25519 (64) | runtime
//! ```
//!
//! A assinatura cobre o manifesto, e o manifesto traz o tamanho e o SHA-256 do runtime. O ficheiro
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

/// O que o manifesto diz do runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub triple: String,
    payload_format: u64,
    size: usize,
    sha256: String,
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
        if field("ayize-runtime")? != "1" {
            return Err("this package needs a newer ayize".into());
        }
        let m = Manifest {
            version: field("version")?,
            triple: field("triple")?,
            payload_format: number(field("payload-format")?)?,
            size: usize::try_from(number(field("size")?)?).map_err(|_| "invalid manifest (size)")?,
            sha256: field("sha256")?,
        };
        if lines.next().is_some() {
            return Err("invalid manifest (extra lines)".into());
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

/// Abre um pacote: a assinatura, e só depois o conteúdo. Devolve o manifesto e onde começa o runtime.
fn open(package: &[u8], keys: &[[u8; 32]]) -> Result<(Manifest, usize), String> {
    let truncated = || "not an ayize runtime package, or truncated".to_string();
    let rest = package.strip_prefix(MAGIC.as_slice()).ok_or_else(truncated)?;
    let len = rest.get(..4).ok_or_else(truncated)?;
    let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
    if len > MAX_MANIFEST {
        return Err(truncated());
    }
    let manifest = rest.get(4..4 + len).ok_or_else(truncated)?;
    let signature = rest.get(4 + len..4 + len + SIGNATURE_LEN).ok_or_else(truncated)?;
    if keys.is_empty() {
        return Err("this ayize was built without a release key, so it can't verify runtimes (install a release)".into());
    }
    let signed = keys.iter().any(|k| {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, k).verify(manifest, signature).is_ok()
    });
    if !signed {
        return Err("the signature is not valid: the package was modified, or was not signed by the ayize release key".into());
    }
    let m = Manifest::parse(std::str::from_utf8(manifest).map_err(|_| "invalid manifest (not UTF-8)")?)?;
    let start = MAGIC.len() + 4 + len + SIGNATURE_LEN;
    let runtime = &package[start..];
    if runtime.len() != m.size || ayize_stdlib::hash::sha256_hex(runtime) != m.sha256 {
        return Err("the runtime does not match its signed SHA-256: the package was modified or is incomplete".into());
    }
    Ok((m, start))
}

/// O runtime serve a ESTE `ayize`? O programa vai dentro dele com o formato e a linguagem desta versão.
fn check_version(m: &Manifest, version: &str) -> Result<(), String> {
    if m.version != version || m.payload_format != super::payload::FORMAT_VERSION {
        return Err(format!("the runtime is from ayize {}, and this is ayize {version}", m.version));
    }
    Ok(())
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn package_path(t: &Target) -> Result<PathBuf, String> {
    let home = super::git::ayize_home()?;
    Ok(home.join("lib").join(t.triple).join("runtime.aytc"))
}

/// O runtime instalado de `t`, verificado: os bytes do executável.
pub fn runtime(t: &Target) -> Result<Vec<u8>, String> {
    let path = package_path(t)?;
    let name = t.name();
    let mut package = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("the runtime for {name} is not installed\n  fix: ayize toolchain add {name}"))
        }
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let start = verify(&package, t, &trusted_keys(), VERSION)
        .map_err(|e| format!("cannot use the installed runtime for {name}: {e}\n  fix: ayize toolchain add {name}"))?;
    package.drain(..start);
    Ok(package)
}

/// Tudo o que um pacote tem de cumprir para servir de runtime de `t`. Devolve onde o runtime começa.
fn verify(package: &[u8], t: &Target, keys: &[[u8; 32]], version: &str) -> Result<usize, String> {
    let (m, start) = open(package, keys)?;
    if m.triple != t.triple {
        return Err(format!("the package is for {}, not for {}", m.triple, t.triple));
    }
    check_version(&m, version)?;
    Ok(start)
}

/// O estado de um alvo, para o `toolchain list` e o `doctor`. `None` se não estiver instalado.
pub fn installed(t: &Target) -> Option<Result<String, String>> {
    let package = std::fs::read(package_path(t).ok()?).ok()?;
    Some(verify(&package, t, &trusted_keys(), VERSION).map(|_| VERSION.to_string()))
}

/// Instala um pacote já em memória. Só escreve depois de verificar, e de uma vez.
fn install(package: &[u8], t: &Target) -> Result<PathBuf, String> {
    verify(package, t, &trusted_keys(), VERSION)?;
    let path = package_path(t)?;
    let dir = path.parent().expect("lib/<triple>/");
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    ayize_stdlib::io::atomic_replace(&path, package, None)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(path)
}

/// `ayize toolchain add --file`: o alvo vem no manifesto. Se `expected` vier, tem de ser esse.
pub fn add_file(file: &Path, expected: Option<&'static Target>) -> Result<&'static Target, String> {
    let package = std::fs::read(file).map_err(|e| format!("could not read {}: {e}", file.display()))?;
    let (m, _) = open(&package, &trusted_keys()).map_err(|e| format!("{}: {e}", file.display()))?;
    let t = match expected {
        Some(t) => t,
        None => ayize_target::parse(&m.triple)?,
    };
    install(&package, t).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(t)
}

/// `ayize toolchain add <alvo>`: descarrega o pacote da release desta versão.
pub fn add_download(t: &'static Target) -> Result<(), String> {
    let url = format!(
        "https://github.com/angolardevops/ayize/releases/download/v{VERSION}/ayize-runtime-{VERSION}-{}.aytc",
        t.triple
    );
    println!("downloading {url}");
    let package = download(&url)?;
    install(&package, t).map(|_| ())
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
            404 => return Err(format!("there is no runtime for this version of ayize at {url}")),
            s => return Err(format!("could not download {url}: HTTP {s}")),
        }
    }
    Err("too many redirects".into())
}

/// `ayize toolchain remove`: `false` se não estava instalado.
pub fn remove(t: &Target) -> Result<bool, String> {
    let path = package_path(t)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("could not remove {}: {e}", path.display())),
    }
    // Só sai se ficou vazia: as staticlibs do AOT vivem na mesma pasta.
    let _ = std::fs::remove_dir(path.parent().expect("lib/<triple>/"));
    Ok(true)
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
        let mut p = MAGIC.to_vec();
        p.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
        p.extend_from_slice(manifest.as_bytes());
        p.extend_from_slice(key().0.sign(manifest.as_bytes()).as_ref());
        p.extend_from_slice(runtime);
        p
    }

    const MUSL: &str = "x86_64-unknown-linux-musl";

    #[test]
    fn um_pacote_bom_e_aceite() {
        let t = ayize_target::parse("linux-x64").unwrap();
        let p = package("1.2.3", MUSL, b"RUNTIME");
        let start = verify(&p, t, &[[0; 32], key().1], "1.2.3").unwrap();
        assert_eq!(&p[start..], b"RUNTIME");
    }

    /// Cada recusa tem a sua mensagem.
    #[test]
    fn o_que_nao_serve_e_recusado() {
        let t = ayize_target::parse("linux-x64").unwrap();
        let good = package("1.2.3", MUSL, b"RUNTIME");
        let e = |p: &[u8], keys: &[[u8; 32]], v: &str| verify(p, t, keys, v).unwrap_err();
        let keys = [key().1];
        assert!(e(&good, &keys, "1.2.4").contains("from ayize 1.2.3, and this is ayize 1.2.4"));
        assert!(e(&good, &[[9; 32]], "1.2.3").contains("signature is not valid"));
        assert!(e(&good, &[], "1.2.3").contains("without a release key"));
        assert!(e(&package("1.2.3", "aarch64-apple-darwin", b"R"), &keys, "1.2.3").contains("is for aarch64-apple-darwin"));
        assert!(e(b"\x7fELF", &keys, "1.2.3").contains("not an ayize runtime package"));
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
            assert!(verify(&bad, t, &keys, "1.2.3").is_err(), "byte {i}");
            assert!(verify(&good[..i], t, &keys, "1.2.3").is_err(), "cortado em {i}");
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
