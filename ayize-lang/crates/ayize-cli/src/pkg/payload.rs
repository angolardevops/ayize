//! O mecanismo de `ayize build` / `ayize install` (estilo `deno compile`): produz
//! um executável SELF-CONTAINED sem precisar de toolchain no momento do build.
//!
//! Mecanismo: copia o próprio runtime `ayize` (localizado via `current_exe`) e
//! ANEXA-lhe um *payload* serializado — o conjunto de fontes do programa (entry +
//! módulos importados, incluindo deps git resolvidas) e o manifesto. No arranque,
//! o runtime lê o seu próprio ficheiro e, se detectar o *trailer* mágico, executa
//! o programa embebido em vez de fazer o parse normal da CLI.
//!
//! Formato do container (anexado ao fim do binário):
//! ```text
//!   [ binário runtime original ]
//!   [ bytes do payload         ]   ← formato definido em `serialize`
//!   [ trailer de 24 bytes      ]:
//!       magic    8 bytes  = b"AYZBNDL1"
//!       payload_len  u64 LE (8 bytes)
//!       version  u64 LE (8 bytes) = 2
//! ```
//! O payload em si é uma lista de registos: para cada um, `name_len u32 | name |
//! data_len u64 | data`. O nome diz o que é: `@entry` (o caminho da entry), `@manifest`,
//! `file:<caminho>` (um ficheiro) ou `dep:<nome>` (o caminho do ficheiro de entrada de uma
//! dependência). Os caminhos são relativos à pasta onde o programa se desempacota.
//!
//! Cada pacote fica na sua pasta, como no disco: `import x` procura primeiro ao lado de quem importa,
//! e duas bibliotecas podem ter ficheiros internos com o mesmo nome.

use std::path::{Path, PathBuf};

/// Magic do trailer (8 bytes).
pub const MAGIC: &[u8; 8] = b"AYZBNDL1";
const TRAILER_LEN: usize = 24; // magic(8) + payload_len(8) + version(8)
const FORMAT_VERSION: u64 = 2;

/// Um ficheiro do payload: caminho relativo + conteúdo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadFile {
    pub name: String,
    pub data: Vec<u8>,
}

/// O payload completo de um programa empacotado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// O caminho do ficheiro de entrada (`fn main`), que está em `files`.
    pub entry: String,
    /// Os ficheiros `.az` do programa e das dependências.
    pub files: Vec<PayloadFile>,
    /// Nome de cada dependência → caminho do seu ficheiro de entrada, em `files`.
    pub deps: Vec<(String, String)>,
    /// O manifesto `Ayize.toml` (informativo).
    pub manifest: Option<Vec<u8>>,
}

impl Payload {
    /// Serializa o payload para bytes (sem o trailer).
    pub fn serialize(&self) -> Vec<u8> {
        let mut records: Vec<(String, &[u8])> = vec![("@entry".to_string(), self.entry.as_bytes())];
        records.extend(self.manifest.iter().map(|m| ("@manifest".to_string(), m.as_slice())));
        records.extend(self.files.iter().map(|f| (format!("file:{}", f.name), f.data.as_slice())));
        records.extend(self.deps.iter().map(|(name, path)| (format!("dep:{name}"), path.as_bytes())));
        let mut out = Vec::new();
        out.extend_from_slice(&(records.len() as u64).to_le_bytes());
        for (name, data) in records {
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(data.len() as u64).to_le_bytes());
            out.extend_from_slice(data);
        }
        out
    }

    /// Desserializa um payload a partir de bytes (sem o trailer).
    pub fn deserialize(bytes: &[u8]) -> Result<Payload, String> {
        let mut pos = 0usize;
        let read_u64 = |b: &[u8], pos: &mut usize| -> Result<u64, String> {
            if *pos + 8 > b.len() {
                return Err("corrupt payload (truncated u64)".to_string());
            }
            let v = u64::from_le_bytes(b[*pos..*pos + 8].try_into().unwrap());
            *pos += 8;
            Ok(v)
        };
        let read_u32 = |b: &[u8], pos: &mut usize| -> Result<u32, String> {
            if *pos + 4 > b.len() {
                return Err("corrupt payload (truncated u32)".to_string());
            }
            let v = u32::from_le_bytes(b[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            Ok(v)
        };

        let count = read_u64(bytes, &mut pos)?;
        let mut entry = None;
        let mut manifest = None;
        let mut files = Vec::new();
        let mut deps = Vec::new();
        let text = |data: Vec<u8>| String::from_utf8(data).map_err(|_| "corrupt payload (path is not UTF-8)".to_string());
        for _ in 0..count {
            let name_len = read_u32(bytes, &mut pos)? as usize;
            if pos + name_len > bytes.len() {
                return Err("corrupt payload (truncated name)".to_string());
            }
            let name = String::from_utf8_lossy(&bytes[pos..pos + name_len]).into_owned();
            pos += name_len;
            let data_len = read_u64(bytes, &mut pos)? as usize;
            if pos + data_len > bytes.len() {
                return Err("corrupt payload (truncated data)".to_string());
            }
            let data = bytes[pos..pos + data_len].to_vec();
            pos += data_len;

            if name == "@entry" {
                entry = Some(text(data)?);
            } else if name == "@manifest" {
                manifest = Some(data);
            } else if let Some(path) = name.strip_prefix("file:") {
                files.push(PayloadFile { name: path.to_string(), data });
            } else if let Some(dep) = name.strip_prefix("dep:") {
                deps.push((dep.to_string(), text(data)?));
            }
        }
        let entry = entry.ok_or_else(|| "corrupt payload (no entry)".to_string())?;
        Ok(Payload { entry, files, deps, manifest })
    }

    /// Escreve os ficheiros numa pasta nova dentro de `parent` e devolve-a.
    ///
    /// A pasta nunca é uma que já existisse: um processo antigo com o mesmo pid pode ter deixado a sua,
    /// e os módulos dela misturavam-se com os deste programa.
    pub fn unpack(&self, parent: &Path) -> std::io::Result<PathBuf> {
        let mut n = 0;
        let dir = loop {
            let dir = parent.join(format!("ayize-bundle-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(e),
            }
        };
        for f in &self.files {
            let path = dir.join(&f.name);
            let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, &f.data));
            if let Err(e) = written {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e);
            }
        }
        Ok(dir)
    }
}

/// Constrói o trailer para um payload de `payload_len` bytes.
fn trailer(payload_len: usize) -> Vec<u8> {
    let mut t = Vec::with_capacity(TRAILER_LEN);
    t.extend_from_slice(MAGIC);
    t.extend_from_slice(&(payload_len as u64).to_le_bytes());
    t.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    t
}

/// Escreve um executável self-contained em `out_path`: o runtime atual + o payload
/// + o trailer. Marca o ficheiro como executável (Unix).
pub fn write_bundle(runtime: &Path, payload: &Payload, out_path: &Path) -> Result<(), String> {
    let mut bin = std::fs::read(runtime)
        .map_err(|e| format!("could not read runtime `{}`: {e}", runtime.display()))?;
    // se o runtime JÁ for um bundle (ex.: re-build), remove o payload antigo primeiro.
    if let Some((base, _)) = detect_in_bytes(&bin) {
        bin.truncate(base);
    }
    let body = payload.serialize();
    let trail = trailer(body.len());
    bin.extend_from_slice(&body);
    bin.extend_from_slice(&trail);

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(out_path, &bin)
        .map_err(|e| format!("could not write `{}`: {e}", out_path.display()))?;
    make_executable(out_path)?;
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| format!("could not stat `{}`: {e}", path.display()))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)
        .map_err(|e| format!("could not set permissions on `{}`: {e}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Se `trail` (os últimos bytes de um ficheiro com `file_len`) é um trailer válido, devolve
/// `(offset_do_payload, payload_len)`.
fn payload_range(trail: &[u8], file_len: u64) -> Option<(u64, u64)> {
    if trail.len() != TRAILER_LEN || &trail[0..8] != MAGIC {
        return None;
    }
    let payload_len = u64::from_le_bytes(trail[8..16].try_into().ok()?);
    let version = u64::from_le_bytes(trail[16..24].try_into().ok()?);
    if version != FORMAT_VERSION {
        return None;
    }
    let start = file_len.checked_sub(payload_len.checked_add(TRAILER_LEN as u64)?)?;
    Some((start, payload_len))
}

/// Se `bytes` termina num trailer válido, devolve `(offset_do_payload, payload_len)`.
fn detect_in_bytes(bytes: &[u8]) -> Option<(usize, usize)> {
    let trail = &bytes[bytes.len().checked_sub(TRAILER_LEN)?..];
    let (start, len) = payload_range(trail, bytes.len() as u64)?;
    Some((start as usize, len as usize))
}

/// O payload anexado ao executável em execução (`current_exe`). `None` = é o runtime normal (sem
/// payload).
///
/// Lê só o fim do ficheiro. Corre em todos os arranques, e o executável tem dezenas de MB: lê-lo
/// inteiro custava esse tempo e essa memória a cada `ayize run`, e bastava para passar um
/// `AYIZE_MEMLIMIT` pequeno antes de o programa começar.
pub fn detect_self() -> Option<Payload> {
    let mut exe = std::fs::File::open(std::env::current_exe().ok()?).ok()?;
    read_payload(&mut exe)
}

fn read_payload(f: &mut (impl std::io::Read + std::io::Seek)) -> Option<Payload> {
    use std::io::SeekFrom;
    let file_len = f.seek(SeekFrom::End(0)).ok()?;
    let mut trail = [0u8; TRAILER_LEN];
    f.seek(SeekFrom::Start(file_len.checked_sub(TRAILER_LEN as u64)?)).ok()?;
    f.read_exact(&mut trail).ok()?;
    let (start, len) = payload_range(&trail, file_len)?;
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = vec![0u8; usize::try_from(len).ok()?];
    f.read_exact(&mut bytes).ok()?;
    Payload::deserialize(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, data: &str) -> PayloadFile {
        PayloadFile { name: name.into(), data: data.into() }
    }

    #[test]
    fn payload_round_trip() {
        let p = Payload {
            entry: "app/main.az".into(),
            files: vec![file("app/main.az", "fn main() { print(\"hi\") }"), file("deps/0/greet.az", "fn hello() { return 1 }")],
            deps: vec![("greet".into(), "deps/0/greet.az".into())],
            manifest: Some(b"[package]\nname=\"x\"\n".to_vec()),
        };
        assert_eq!(Payload::deserialize(&p.serialize()).unwrap(), p);
    }

    #[test]
    fn unpack_nunca_usa_uma_pasta_que_ja_existe() {
        let parent = std::env::temp_dir().join(format!("ayize-unpack-{}", std::process::id()));
        std::fs::create_dir_all(&parent).unwrap();
        let p = Payload { entry: "app/a.az".into(), files: vec![file("app/a.az", "1")], deps: vec![], manifest: None };
        let (a, b) = (p.unpack(&parent).unwrap(), p.unpack(&parent).unwrap());
        assert_ne!(a, b);
        assert_eq!(std::fs::read(b.join("app/a.az")).unwrap(), b"1");
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn detect_em_bytes_com_e_sem_trailer() {
        // bytes "runtime" fictícios + payload + trailer.
        let p = Payload {
            entry: "app/main.az".into(),
            files: vec![file("app/main.az", "fn main(){}")],
            deps: vec![],
            manifest: None,
        };
        let body = p.serialize();
        let mut bin = b"FAKE-RUNTIME-BINARY".to_vec();
        let base = bin.len();
        bin.extend_from_slice(&body);
        bin.extend_from_slice(&trailer(body.len()));
        let (start, len) = detect_in_bytes(&bin).unwrap();
        assert_eq!(start, base);
        assert_eq!(len, body.len());
        let back = Payload::deserialize(&bin[start..start + len]).unwrap();
        assert_eq!(back, p);
        // sem trailer → None
        assert!(detect_in_bytes(b"just a normal binary").is_none());
        assert!(detect_in_bytes(b"curto").is_none());
        // ler só o fim do ficheiro dá o mesmo
        let read = |b: &[u8]| read_payload(&mut std::io::Cursor::new(b.to_vec()));
        assert_eq!(read(&bin).unwrap(), p);
        assert!(read(b"just a normal binary, long enough").is_none());
        assert!(read(b"").is_none());
        // um tamanho impossível no trailer não é um payload
        for len in [bin.len(), usize::MAX] {
            let mut bad = b"FAKE".to_vec();
            bad.extend_from_slice(&trailer(len));
            assert!(detect_in_bytes(&bad).is_none() && read(&bad).is_none());
        }
    }

    #[test]
    fn detecta_payload_corrompido_sem_panico() {
        assert!(Payload::deserialize(b"").is_err());
        assert!(Payload::deserialize(b"\x05\x00\x00\x00\x00\x00\x00\x00garbage").is_err());
    }
}
