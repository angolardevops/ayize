//! O hash do CONTEÚDO de um pacote (o `checksum` do `Ayize.lock`).
//!
//! PORQUÊ: o lock fixa o SHA do commit, mas o SHA só prova o que o `git` diz. Uma tag
//! movida para outro commit é apanhada pelo SHA. Uma cache local alterada à mão, ou
//! uma cópia em `vendor/` editada, já não: o caminho por SHA na cache é reutilizado
//! sem voltar a perguntar ao `git`. O hash do conteúdo fecha esse buraco: o que corre
//! é byte a byte o que foi fixado quando o lock foi escrito.
//!
//! O formato segue a ideia do `h1:` do Go: uma linha `<sha256 do ficheiro>  <caminho>`
//! por ficheiro, ordenada pelo caminho (com `/`), e o sha256 dessa listagem. Ficam de
//! fora `.git/`, o marcador `.git_ok` da cache e `ayize_modules/` (ligações geradas).

use std::path::Path;

/// Prefixo do algoritmo: um lock com outro prefixo (futuro) não é comparável a este.
pub const PREFIX: &str = "sha256:";

/// Nomes ignorados em QUALQUER nível da árvore.
fn ignored(name: &str) -> bool {
    matches!(name, ".git" | ".git_ok" | "ayize_modules")
}

/// O hash do conteúdo da árvore `root`: `sha256:<hex>`.
pub fn dir_hash(root: &Path) -> Result<String, String> {
    let mut lines: Vec<(String, String)> = Vec::new();
    walk(root, root, &mut lines)?;
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    let mut listing = String::new();
    for (path, h) in &lines {
        listing.push_str(h);
        listing.push_str("  ");
        listing.push_str(path);
        listing.push('\n');
    }
    Ok(format!("{PREFIX}{}", ayize_stdlib::hash::sha256_hex(listing.as_bytes())))
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if ignored(&name) {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|_| format!("{} is outside {}", path.display(), root.display()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            // Uma ligação conta pelo ALVO que guarda (não se segue: podia sair da árvore).
            let target = std::fs::read_link(&path).map_err(|e| format!("cannot read link {}: {e}", path.display()))?;
            let text = format!("symlink:{}", target.to_string_lossy());
            out.push((rel, ayize_stdlib::hash::sha256_hex(text.as_bytes())));
        } else if meta.is_dir() {
            walk(root, &path, out)?;
        } else {
            let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            out.push((rel, ayize_stdlib::hash::sha256_hex(&bytes)));
        }
    }
    Ok(())
}

/// Copia a árvore de um pacote para `dest` (sem os nomes ignorados), para o `vendor/`.
/// As ligações simbólicas são recriadas com o mesmo alvo.
pub fn copy_tree(src: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("cannot read {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", src.display()))?;
        let name = entry.file_name();
        if ignored(&name.to_string_lossy()) {
            continue;
        }
        let (from, to) = (entry.path(), dest.join(&name));
        let meta = std::fs::symlink_metadata(&from).map_err(|e| format!("cannot stat {}: {e}", from.display()))?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&from).map_err(|e| format!("cannot read link {}: {e}", from.display()))?;
            symlink(&target, &to).map_err(|e| format!("cannot create link {}: {e}", to.display()))?;
        } else if meta.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}
#[cfg(not(any(unix, windows)))]
fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ayize-checksum-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        d
    }

    #[test]
    fn hash_estavel_e_sensivel_ao_conteudo() {
        let d = tmp("a");
        std::fs::write(d.join("Ayize.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::write(d.join("src/x.az"), "fn f() { return 1 }\n").unwrap();
        let h1 = dir_hash(&d).unwrap();
        assert!(h1.starts_with("sha256:") && h1.len() == 7 + 64, "{h1}");
        assert_eq!(dir_hash(&d).unwrap(), h1, "determinístico");
        // ignorados: o histórico git, o marcador da cache e as ligações geradas.
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::write(d.join(".git/HEAD"), "ref").unwrap();
        std::fs::write(d.join(".git_ok"), "sha").unwrap();
        assert_eq!(dir_hash(&d).unwrap(), h1);
        // um byte muda → muda o hash; um ficheiro novo também; e mudar o NOME também.
        std::fs::write(d.join("src/x.az"), "fn f() { return 2 }\n").unwrap();
        let h2 = dir_hash(&d).unwrap();
        assert_ne!(h2, h1);
        std::fs::rename(d.join("src/x.az"), d.join("src/y.az")).unwrap();
        assert_ne!(dir_hash(&d).unwrap(), h2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copia_preserva_o_hash() {
        let d = tmp("b");
        std::fs::write(d.join("Ayize.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::write(d.join("src/x.az"), "fn f() { return 1 }\n").unwrap();
        std::fs::write(d.join(".git_ok"), "sha").unwrap();
        let dest = d.with_extension("copia");
        let _ = std::fs::remove_dir_all(&dest);
        copy_tree(&d, &dest).unwrap();
        assert!(!dest.join(".git_ok").exists());
        assert_eq!(dir_hash(&dest).unwrap(), dir_hash(&d).unwrap());
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&dest);
    }
}
