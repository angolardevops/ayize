//! O ecossistema de pacotes da Ayize — estilo Go (descentralizado): git + lockfile,
//! sem registo central. "Publicar" = empurrar uma tag git que outros podem `ayize add`.
//!
//! Submódulos:
//! - [`semver`]   — versões, ordenação e constraints (sem dependências).
//! - [`manifest`] — parsing do `Ayize.toml` (via o TOML in-tree).
//! - [`lock`]     — `Ayize.lock` (pins reprodutíveis por SHA exacto).
//! - [`git`]      — fetch/cache de deps git via o binário `git` (content-addressed).
//! - [`resolve`]  — grafo transitivo + detecção de ciclos/conflitos.
//! - [`payload`]  — empacotamento self-contained (`ayize build`/`install`).

pub mod git;
pub mod lock;
pub mod manifest;
pub mod payload;
pub mod resolve;
pub mod semver;

use std::path::{Path, PathBuf};

pub use manifest::Manifest;
pub use resolve::Resolution;

/// Nome do env-var que a CLI usa para dizer ao interpretador onde estão os módulos
/// resolvidos (deps git/path do lock → caminho na cache). Formato: entradas
/// `nome=caminho` separadas por `\n`. O interpretador consulta-o em `import`.
pub const MODULE_PATH_ENV: &str = "AYIZE_MODULE_PATH";

/// Resolve as dependências de um projecto e escreve/actualiza o `Ayize.lock` +
/// materializa em `ayize_modules/`. Devolve a `Resolution`.
pub fn resolve_and_lock(project_dir: &Path, use_lock: bool) -> Result<Resolution, String> {
    let manifest = Manifest::load(&project_dir.join("Ayize.toml"))?;
    let res = resolve::resolve_project(project_dir, &manifest, use_lock)?;
    res.to_lockfile().write(project_dir)?;
    resolve::materialize_modules(project_dir, &res)?;
    Ok(res)
}

/// Constrói o valor do env-var `AYIZE_MODULE_PATH` a partir de uma resolução.
pub fn module_path_env(res: &Resolution) -> String {
    res.module_paths()
        .into_iter()
        .map(|(name, path)| format!("{name}={}", path.display()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Encontra a raiz do projecto (o diretório com `Ayize.toml`) a partir do CWD,
/// subindo a árvore. `None` se não estiver dentro de um projecto.
pub fn find_project_root() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join("Ayize.toml").is_file() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}
