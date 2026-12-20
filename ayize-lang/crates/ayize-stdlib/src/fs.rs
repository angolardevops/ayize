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
///
/// **Não segue symlinks** (como `filepath.WalkDir` do Go e o crate `walkdir`): um symlink
/// é listado como entrada mas não se desce por ele. Antes `walk` seguia-os — um link
/// para `/` ou um ciclo (`a/loop -> ..`) percorria o disco inteiro ou recursava até
/// rebentar a pilha. Ver `walk_follow` para o opt-in.
pub fn walk(root: &str) -> std::io::Result<Vec<String>> {
    walk_opts(root, false)
}

/// `walk` que SEGUE symlinks para diretórios, com deteção de ciclos: um link que aponta
/// para um diretório ancestral (pelo caminho canónico) é um `Err` (como o `walkdir`).
pub fn walk_follow(root: &str) -> std::io::Result<Vec<String>> {
    walk_opts(root, true)
}

fn walk_opts(root: &str, follow: bool) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    let root_id = std::fs::canonicalize(root)?;
    // pilha explícita (sem recursão: árvores muito fundas não esgotam a pilha nativa);
    // cada diretório leva a cadeia de ancestrais canónicos para detetar ciclos.
    let mut stack: Vec<(std::path::PathBuf, Vec<std::path::PathBuf>)> = vec![(Path::new(root).to_path_buf(), vec![root_id])];
    while let Some((dir, ancestors)) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?; // NÃO segue o link
            let is_dir = if ft.is_symlink() {
                follow && std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false)
            } else {
                ft.is_dir()
            };
            if is_dir {
                let id = std::fs::canonicalize(&path)?;
                if ancestors.contains(&id) {
                    return Err(std::io::Error::other(format!(
                        "filesystem loop: '{}' points to its ancestor '{}'",
                        path.display(),
                        id.display()
                    )));
                }
                let mut a = ancestors.clone();
                a.push(id);
                stack.push((path, a));
            } else {
                out.push(path.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path;

    #[cfg(unix)]
    #[test]
    fn audit_walk_nao_segue_symlinks_e_deteta_ciclos() {
        let root = tmp_root(&format!("links_{}", std::process::id()));
        let _ = remove_dir_all(&root);
        create_dir_all(&path::join(&root, "d/sub")).unwrap();
        std::fs::write(path::join(&root, "d/sub/f.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&root, path::join(&root, "d/loop")).unwrap(); // ciclo
        std::os::unix::fs::symlink("/", path::join(&root, "d/slash")).unwrap();
        std::os::unix::fs::symlink(path::join(&root, "d/sub"), path::join(&root, "alias")).unwrap();
        // antes: seguia `loop` até rebentar a pilha (ou percorria `/` inteiro).
        let got = walk(&root).unwrap();
        let rel: Vec<String> = got.iter().map(|p| p[root.len() + 1..].to_string()).collect();
        assert_eq!(rel, vec!["alias", "d/loop", "d/slash", "d/sub/f.txt"]);
        // opt-in: segue, mas um ciclo é Err
        assert!(walk_follow(&root).unwrap_err().to_string().contains("filesystem loop"));
        std::fs::remove_file(path::join(&root, "d/loop")).unwrap();
        std::fs::remove_file(path::join(&root, "d/slash")).unwrap();
        let rel: Vec<String> = walk_follow(&root).unwrap().iter().map(|p| p[root.len() + 1..].to_string()).collect();
        assert_eq!(rel, vec!["alias/f.txt", "d/sub/f.txt"]);
        remove_dir_all(&root).unwrap();
    }

    fn tmp_root(name: &str) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!("ayize_fs_test_{name}"));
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
