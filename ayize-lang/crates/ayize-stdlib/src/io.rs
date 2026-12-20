//! I/O de ficheiros — a base da stdlib (a superfície `with` em Ayize chama isto).
//!
//! O **tronco componível**: `copy` liga qualquer `Read` a qualquer `Write` (estilo
//! `io.Copy` do Go / `std::io::copy` do Rust). É a contrapartida em Rust das
//! interfaces `Reader`/`Writer` da Ayize (ver `examples/io_compose.az`).

use std::io::{Read, Write};

/// Lê um ficheiro inteiro para uma `String`.
pub fn read_to_string(path: &str) -> std::io::Result<String> {
    std::fs::read_to_string(path)
}

/// Escreve `content` num ficheiro, de forma **atómica** (ver `atomic_write`): um leitor
/// concorrente ou um crash a meio vê o conteúdo antigo ou o novo, nunca um ficheiro
/// truncado.
pub fn write(path: &str, content: &str) -> std::io::Result<()> {
    atomic_write(std::path::Path::new(path), content.as_bytes())
}

/// Escrita atómica de um ficheiro inteiro (o padrão "write-temp-fsync-rename" do
/// `renameio` do Go / `tempfile::persist` do Rust):
/// 1. resolve symlinks (escreve-se no ficheiro apontado; o symlink mantém-se);
/// 2. se o alvo existir e NÃO for um ficheiro regular (FIFO, `/dev/stdout`, …), escreve
///    diretamente nele — `rename` por cima de um dispositivo seria errado;
/// 3. senão cria um temporário único no MESMO diretório (`create_new`/O_EXCL: nunca segue
///    um symlink plantado), escreve, aplica o modo do ficheiro original (ficheiro novo: o
///    `0666 & !umask` habitual), `fsync`, `rename` por cima do alvo e `fsync` do diretório.
///
/// Limites honestos: o `rename` cria um inode novo — hard links para o ficheiro antigo
/// deixam de o ver, e o dono/ACLs passam a ser os do processo que escreve.
pub fn atomic_write(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let (real, existing) = match std::fs::symlink_metadata(path) {
        Ok(_) => {
            let real = std::fs::canonicalize(path)?;
            let meta = std::fs::metadata(&real)?;
            if !meta.is_file() {
                // dispositivo/FIFO/…: semântica de escrita directa (como antes).
                let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(&real)?;
                return f.write_all(data);
            }
            (real, Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (path.to_path_buf(), None),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    let mode = existing.as_ref().map(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o7777
    });
    #[cfg(not(unix))]
    let mode: Option<u32> = {
        let _ = &existing;
        None
    };
    atomic_replace(&real, data, mode)
}

/// Nome aleatório para o temporário (entropia do SO; sem ela, pid+tempo+contador).
fn temp_suffix() -> String {
    match crate::crypto::rand_bytes(12) {
        Ok(rnd) => rnd.iter().map(|b| format!("{b:02x}")).collect(),
        Err(_) => {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            format!("{}-{t}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        }
    }
}

/// Núcleo de `atomic_write` sobre um caminho JÁ resolvido (sem symlinks). `mode`: o
/// modo a aplicar ao ficheiro final (`None` → o de um ficheiro novo, `0666 & !umask`).
/// Partilhado com o writer SQLite.
pub fn atomic_replace(real: &std::path::Path, data: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    let dir = real.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
    let fname = real
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("'{}' is not a file path", real.display())))?
        .to_string_lossy()
        .into_owned();
    let tmp = dir.join(format!(".{fname}.ayize-tmp-{}", temp_suffix()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // com modo explícito, o temporário fica 0600 enquanto se escreve; sem modo, o
        // umask do processo aplica-se como num `File::create`.
        opts.mode(if mode.is_some() { 0o600 } else { 0o666 });
    }
    let mut f = opts.open(&tmp)?;
    let res = (|| -> std::io::Result<()> {
        f.write_all(data)?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(m))?;
        }
        f.sync_all()
    })();
    drop(f);
    if let Err(e) = res.and_then(|()| std::fs::rename(&tmp, real)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Lê um ficheiro e devolve as suas linhas.
pub fn read_lines(path: &str) -> std::io::Result<Vec<String>> {
    Ok(read_to_string(path)?.lines().map(|l| l.to_string()).collect())
}

/// Lê um ficheiro inteiro como bytes (para conteúdo binário: imagens, pesos, …).
pub fn read_bytes(path: &str) -> std::io::Result<Vec<u8>> {
    std::fs::read(path)
}

/// Escreve bytes num ficheiro, de forma atómica (ver `atomic_write`).
pub fn write_bytes(path: &str, data: &[u8]) -> std::io::Result<()> {
    atomic_write(std::path::Path::new(path), data)
}

/// Acrescenta texto ao fim de um ficheiro (cria se não existir).
pub fn append(path: &str, content: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(content.as_bytes())
}

/// Lê uma linha do stdin (sem o `\n` final). `None` em EOF.
pub fn read_line() -> std::io::Result<Option<String>> {
    let mut line = String::new();
    let n = std::io::stdin().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\n', '\r']).to_string()))
}

/// Copia tudo de um `Reader` para um `Writer`, em blocos, até ao EOF; devolve o
/// número de bytes copiados. É o tronco componível: qualquer fonte → qualquer
/// destino (ficheiro, socket, buffer...) sem código específico para cada par.
pub fn copy<R: Read, W: Write>(src: &mut R, dst: &mut W) -> std::io::Result<u64> {
    let mut buf = [0u8; 8 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            return Ok(total); // EOF
        }
        dst.write_all(&buf[..n])?;
        total += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(nome: &str) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!("ayize_io_test_{nome}"));
        p.to_string_lossy().to_string()
    }

    #[test]
    fn escrever_e_ler() {
        let path = tmp("rw.txt");
        write(&path, "olá\nayize").unwrap();
        assert_eq!(read_to_string(&path).unwrap(), "olá\nayize");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ler_linhas() {
        let path = tmp("linhas.txt");
        write(&path, "a\nb\nc").unwrap();
        assert_eq!(read_lines(&path).unwrap(), vec!["a", "b", "c"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn erro_ficheiro_inexistente() {
        assert!(read_to_string("/nao/existe/de/certeza.az").is_err());
    }

    #[test]
    fn copy_liga_reader_a_writer() {
        // qualquer Read → qualquer Write: aqui, &[u8] (fonte) → Vec<u8> (destino).
        let src = b"ayize stream of bytes";
        let mut reader = &src[..];
        let mut dst: Vec<u8> = Vec::new();
        let n = copy(&mut reader, &mut dst).unwrap();
        assert_eq!(n, src.len() as u64);
        assert_eq!(dst, src);
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ayize_io_audit_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn audit_write_e_atomico_e_preserva_modo_e_symlink() {
        let d = dir("atomic");
        let p = d.join("f.txt");
        let ps = p.to_str().unwrap();
        write(ps, "v1").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        let ino_before = std::fs::metadata(&p).unwrap();
        write(ps, "v2-longer").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "v2-longer");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let m = std::fs::metadata(&p).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o640);
            assert_ne!(m.ino(), ino_before.ino(), "must be replaced by rename, not truncated in place");
            // symlink: escreve no alvo, o symlink mantém-se
            let link = d.join("link.txt");
            std::os::unix::fs::symlink(&p, &link).unwrap();
            write(link.to_str().unwrap(), "v3").unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_to_string(&p).unwrap(), "v3");
        }
        write_bytes(ps, &[1, 2, 3]).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), vec![1, 2, 3]);
        // nenhum temporário sobra
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().contains("ayize-tmp")).collect();
        assert!(left.is_empty());
        // diretório inexistente → Err, sem pânico
        assert!(write(d.join("nope/x.txt").to_str().unwrap(), "x").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
