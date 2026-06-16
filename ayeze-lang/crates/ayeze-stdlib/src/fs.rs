//! Sistema de ficheiros: existência, tipo, listagem, criação, remoção e travessia.
//!
//! Complementa o `io` (ler/escrever conteúdo) com operações sobre a árvore de
//! ficheiros. Os predicados (`exists`/`is_dir`/`is_file`) nunca falham (devolvem
//! `bool`); as operações que tocam o disco devolvem `Result`.

use std::path::Path;

/// O caminho existe (ficheiro ou diretório)?
pub fn exists(p: &str) -> bool {
    Path::new(p).exists()
}

/// É um diretório?
pub fn is_dir(p: &str) -> bool {
    Path::new(p).is_dir()
}

/// É um ficheiro regular?
pub fn is_file(p: &str) -> bool {
    Path::new(p).is_file()
}

/// O tamanho de um ficheiro em bytes.
pub fn size(p: &str) -> std::io::Result<u64> {
    Ok(std::fs::metadata(p)?.len())
}

/// Os nomes das entradas de um diretório (não recursivo), ordenados.
pub fn read_dir(p: &str) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(p)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort(); // ordem determinística (read_dir não garante ordem)
    Ok(names)
}

/// Cria um diretório e todos os pais em falta (idempotente).
pub fn create_dir_all(p: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(p)
}

/// Remove um ficheiro.
pub fn remove_file(p: &str) -> std::io::Result<()> {
    std::fs::remove_file(p)
}

/// Remove um diretório e todo o seu conteúdo, recursivamente.
pub fn remove_dir_all(p: &str) -> std::io::Result<()> {
    std::fs::remove_dir_all(p)
}

/// Travessia recursiva: todos os caminhos de FICHEIRO sob `root`, ordenados.
/// Base de `glob`, indexadores e ferramentas de build.
pub fn walk(root: &str) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    walk_into(Path::new(root), &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_into(dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk_into(&path, out)?;
        } else {
            out.push(path.to_string_lossy().into_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path;

    fn tmp_root(name: &str) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!("ayeze_fs_test_{name}"));
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn cria_lista_e_remove() {
        let root = tmp_root("basico");
        let _ = remove_dir_all(&root); // limpa de uma corrida anterior
        create_dir_all(&path::join(&root, "sub")).unwrap();
        std::fs::write(path::join(&root, "a.txt"), "hello").unwrap();
        std::fs::write(path::join(&root, "sub/b.az"), "fn main() {}").unwrap();

        assert!(exists(&root) && is_dir(&root));
        assert!(is_file(&path::join(&root, "a.txt")));
        assert_eq!(size(&path::join(&root, "a.txt")).unwrap(), 5);
        assert_eq!(read_dir(&root).unwrap(), vec!["a.txt", "sub"]);

        // walk vê os ficheiros de todos os níveis (não os diretórios).
        let all = walk(&root).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|p| p.ends_with("a.txt")));
        assert!(all.iter().any(|p| p.ends_with("b.az")));

        remove_dir_all(&root).unwrap();
        assert!(!exists(&root));
    }

    #[test]
    fn predicados_em_inexistente() {
        let p = tmp_root("nao_existe_de_certeza");
        assert!(!exists(&p) && !is_dir(&p) && !is_file(&p));
        assert!(size(&p).is_err());
    }
}
