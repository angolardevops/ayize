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

/// Escreve `content` num ficheiro (cria/trunca).
pub fn write(path: &str, content: &str) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    f.write_all(content.as_bytes())
}

/// Lê um ficheiro e devolve as suas linhas.
pub fn read_lines(path: &str) -> std::io::Result<Vec<String>> {
    Ok(read_to_string(path)?.lines().map(|l| l.to_string()).collect())
}

/// Lê um ficheiro inteiro como bytes (para conteúdo binário: imagens, pesos, …).
pub fn read_bytes(path: &str) -> std::io::Result<Vec<u8>> {
    std::fs::read(path)
}

/// Escreve bytes num ficheiro (cria/trunca).
pub fn write_bytes(path: &str, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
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
