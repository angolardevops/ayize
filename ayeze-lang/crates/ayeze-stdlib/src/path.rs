//! Manipulação de caminhos — puro, determinístico, sem tocar no disco.
//!
//! Assenta no `std::path::Path` (correto e portável), mas expõe uma API simples de
//! `String`/`Option`. As funções que podem não ter resultado devolvem `Option`
//! (o `?string` da Ayeze): `parent("a")` ou `ext("README")` podem ser ausentes.

use std::path::Path;

/// Junta dois componentes de caminho: `join("a", "b.az") == "a/b.az"`.
/// Se `b` for absoluto, substitui `a` (semântica padrão do SO).
pub fn join(a: &str, b: &str) -> String {
    Path::new(a).join(b).to_string_lossy().into_owned()
}

/// O diretório-pai: `parent("a/b/c") == Some("a/b")`. `None` se não houver.
pub fn parent(p: &str) -> Option<String> {
    Path::new(p)
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .map(|x| x.to_string_lossy().into_owned())
}

/// O último componente: `basename("a/b/c.az") == Some("c.az")`.
pub fn basename(p: &str) -> Option<String> {
    Path::new(p).file_name().map(|x| x.to_string_lossy().into_owned())
}

/// A extensão sem o ponto: `ext("modelo.safetensors") == Some("safetensors")`.
pub fn ext(p: &str) -> Option<String> {
    Path::new(p).extension().map(|x| x.to_string_lossy().into_owned())
}

/// O nome sem extensão: `stem("a/b/c.az") == Some("c")`.
pub fn stem(p: &str) -> Option<String> {
    Path::new(p).file_stem().map(|x| x.to_string_lossy().into_owned())
}

/// O caminho é absoluto?
pub fn is_absolute(p: &str) -> bool {
    Path::new(p).is_absolute()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_concatena() {
        assert_eq!(join("a", "b.az"), "a/b.az");
        assert_eq!(join("a/b", "c"), "a/b/c");
        // b absoluto substitui a.
        assert_eq!(join("a", "/etc"), "/etc");
    }

    #[test]
    fn parent_basename_ext_stem() {
        assert_eq!(parent("a/b/c.az").as_deref(), Some("a/b"));
        assert_eq!(parent("ficheiro"), None);
        assert_eq!(basename("a/b/c.az").as_deref(), Some("c.az"));
        assert_eq!(ext("modelo.safetensors").as_deref(), Some("safetensors"));
        assert_eq!(ext("README"), None);
        assert_eq!(stem("a/b/c.az").as_deref(), Some("c"));
    }

    #[test]
    fn absoluto_vs_relativo() {
        assert!(is_absolute("/usr/bin"));
        assert!(!is_absolute("rel/path"));
    }
}
