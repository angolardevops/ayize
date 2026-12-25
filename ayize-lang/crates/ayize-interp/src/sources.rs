//! De onde se lêem os ficheiros `.az`: do disco, ou do programa que vem dentro do executável.
//!
//! Um executável do `ayize build` traz as suas fontes. Antes desempacotavam-se numa pasta temporária, e um
//! contentor sem `/tmp`, ou só de leitura, não as conseguia correr (AEP-0034, Fase 1). Agora ficam em
//! memória, sob uma raiz que não é um caminho de disco: aparece assim nos erros (`<bundle>/app/main.az`).

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

const ROOT: &str = "<bundle>";

struct Bundle {
    files: HashMap<String, Vec<u8>>,
    /// Nome de cada dependência → o seu ficheiro de entrada, em `files`.
    deps: HashMap<String, String>,
}

static BUNDLE: OnceLock<Bundle> = OnceLock::new();

/// Passa a ler o programa de `files` (caminho com `/` → conteúdo). Chama-se uma vez, antes de o correr.
/// Devolve o caminho de `entry`, para o dar a quem corre ficheiros.
pub fn mount(files: HashMap<String, Vec<u8>>, deps: HashMap<String, String>, entry: &str) -> PathBuf {
    let _ = BUNDLE.set(Bundle { files, deps });
    Path::new(ROOT).join(entry)
}

pub(crate) fn mounted() -> bool {
    BUNDLE.get().is_some()
}

/// O ficheiro de entrada da dependência `name` do programa embebido.
pub(crate) fn dependency(name: &str) -> Option<PathBuf> {
    BUNDLE.get()?.deps.get(name).map(|p| Path::new(ROOT).join(p))
}

fn embedded(path: &Path) -> Option<&'static [u8]> {
    let b = BUNDLE.get()?;
    let mut key = String::new();
    // Por componentes: em Windows, o `join` põe `\`.
    for c in path.strip_prefix(ROOT).ok()?.components() {
        let Component::Normal(c) = c else { return None };
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(c.to_str()?);
    }
    // Em macOS e Windows, `import Foo` encontra o `foo.az`. O executável aceita-o em todos os alvos: o que
    // corria no `ayize run` de quem o construiu não pode falhar só depois de distribuído.
    let same_name = || b.files.keys().filter(|k| k.to_lowercase() == key.to_lowercase()).min();
    b.files.get(&key).or_else(|| b.files.get(same_name()?)).map(Vec::as_slice)
}

fn is_embedded(path: &Path) -> bool {
    mounted() && path.starts_with(ROOT)
}

pub(crate) fn is_file(path: &Path) -> bool {
    if is_embedded(path) { embedded(path).is_some() } else { path.is_file() }
}

pub fn read(path: &Path) -> std::io::Result<String> {
    if is_embedded(path) {
        // O UTF-8 confere-se aqui, como no disco: um ficheiro que ninguém importa não impede o programa de correr.
        let data = embedded(path).ok_or(std::io::ErrorKind::NotFound)?;
        return String::from_utf8(data.to_vec())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"));
    }
    std::fs::read_to_string(path)
}

pub(crate) fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    if is_embedded(path) { Ok(path.to_path_buf()) } else { path.canonicalize() }
}
