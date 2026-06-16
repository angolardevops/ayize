//! I/O de ficheiros — a base da stdlib (a superfície `with` em Ayeze chama isto).

use std::io::Write;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(nome: &str) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!("ayeze_io_test_{nome}"));
        p.to_string_lossy().to_string()
    }

    #[test]
    fn escrever_e_ler() {
        let path = tmp("rw.txt");
        write(&path, "olá\nayeze").unwrap();
        assert_eq!(read_to_string(&path).unwrap(), "olá\nayeze");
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
}
