//! O projecto onde se trabalha: um pacote sozinho, ou os membros de um workspace (AEP-0068 §7).
//!
//! PORQUÊ um só tipo: um pacote sozinho é um workspace com um membro. O resolver, o lock e o `vendor/` só
//! conhecem a raiz e uma lista de pacotes, e não têm dois caminhos.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::manifest::{self, Manifest};

/// Um pacote do projecto.
#[derive(Debug, Clone)]
pub struct Member {
    /// A pasta, canónica.
    pub dir: PathBuf,
    pub manifest: Manifest,
}

#[derive(Debug, Clone)]
pub struct Project {
    /// Onde estão o `Ayize.lock` e o `vendor/`. Canónica.
    pub root: PathBuf,
    /// Num workspace: o pacote da raiz, se houver, e depois os de `members`, por essa ordem.
    pub members: Vec<Member>,
    pub workspace: bool,
    /// O membro da pasta onde se abriu. `None` numa raiz sem `[package]`.
    at: Option<usize>,
}

/// O utilizador escolheu um membro com `-p`: na raiz, isso distingue o pacote dela de todos os membros.
static CHOSEN: AtomicBool = AtomicBool::new(false);

impl Project {
    /// O projecto do pacote (ou da raiz de workspace) em `dir`, com todos os manifestos validados.
    pub fn open(dir: &Path) -> Result<Project, String> {
        let dir = dir.canonicalize().map_err(|e| format!("could not open `{}`: {e}", dir.display()))?;
        for up in dir.ancestors().skip(1) {
            let Ok(content) = std::fs::read_to_string(up.join("Ayize.toml")) else { continue };
            let listed = match manifest::workspace_members(&content) {
                Ok(m) => m.unwrap_or_default(),
                // Pode ser a raiz deste pacote: ignorá-la mudava as versões sem ninguém dar por isso.
                Err(e) if content.contains("[workspace]") => return Err(format!("{}: {e}", up.join("Ayize.toml").display())),
                Err(_) => continue,
            };
            if listed.iter().any(|m| up.join(m).canonicalize().is_ok_and(|p| p == dir)) {
                return Project::workspace(up, &content, &listed, &dir);
            }
        }
        let content = manifest::read(&dir.join("Ayize.toml"))?;
        match manifest::workspace_members(&content)? {
            Some(listed) => Project::workspace(&dir, &content, &listed, &dir),
            None => {
                let manifest = Manifest::parse_project(&content)?;
                Ok(Project { root: dir.clone(), members: vec![Member { dir, manifest }], workspace: false, at: Some(0) })
            }
        }
    }

    fn workspace(root: &Path, content: &str, listed: &[String], at: &Path) -> Result<Project, String> {
        let mut members: Vec<Member> = Vec::new();
        if manifest::check_workspace_root(content)? {
            members.push(Member { dir: root.to_path_buf(), manifest: Manifest::parse_project(content)? });
        }
        for m in listed {
            let bad = |why: &str| format!("workspace member `{m}`: {why}");
            if m.contains(['*', '?']) {
                return Err(bad("patterns are not supported\n  hint: write each folder in `members`"));
            }
            let dir = root.join(m).canonicalize().map_err(|_| bad("there is no such folder"))?;
            if dir == root {
                return Err(bad("it is the root itself\n  hint: remove it; the [package] of the root is always part of the workspace"));
            }
            if !dir.starts_with(root) {
                return Err(bad("it is outside the workspace root"));
            }
            if !dir.join("Ayize.toml").is_file() {
                return Err(bad("it is not a package (no Ayize.toml)"));
            }
            let content = manifest::read(&dir.join("Ayize.toml"))?;
            if manifest::workspace_members(&content).map_err(|e| bad(&e))?.is_some() {
                return Err(bad("it has a [workspace] of its own, and workspaces do not nest"));
            }
            let manifest = Manifest::parse_project(&content).map_err(|e| bad(&e))?;
            if let Some(other) = members.iter().find(|o| o.manifest.name == manifest.name) {
                let here = relative(root, &other.dir);
                return Err(bad(&format!("the name `{}` is already used by `{here}`", manifest.name)));
            }
            if dir.join("Ayize.lock").exists() {
                return Err(format!(
                    "`{m}/Ayize.lock`: a workspace has one Ayize.lock, at its root\n  hint: delete `{}`",
                    dir.join("Ayize.lock").display()
                ));
            }
            members.push(Member { dir, manifest });
        }
        let at = members.iter().position(|m| m.dir == at);
        Ok(Project { root: root.to_path_buf(), members, workspace: true, at })
    }

    /// O membro onde se está.
    pub fn current(&self) -> Option<&Member> {
        self.at.map(|i| &self.members[i])
    }

    /// Está-se na raiz de um workspace, sem `-p`: o comando é para todos os membros.
    pub fn all(&self) -> bool {
        self.workspace && !CHOSEN.load(Ordering::Relaxed) && self.current().is_none_or(|m| m.dir == self.root)
    }

    /// `true` se há alguma coisa a resolver: dependências, ou um lock que pode ter ficado de outras.
    pub fn has_deps(&self) -> bool {
        self.members.iter().any(|m| !m.manifest.dependencies.is_empty()) || self.root.join("Ayize.lock").is_file()
    }

    /// O manifesto do pacote em `root`. O de um membro é o que está em memória: o `ayize add` resolve com ele
    /// antes de o escrever.
    pub fn manifest_at(&self, root: &Path) -> Result<Manifest, String> {
        match self.members.iter().find(|m| m.dir == root) {
            Some(m) => Ok(m.manifest.clone()),
            None => Manifest::load(&root.join("Ayize.toml")),
        }
    }

    /// `-p <name>`: passa para a pasta desse membro.
    pub fn enter(&self, name: &str) -> Result<(), String> {
        let names = || self.members.iter().map(|m| m.manifest.name.as_str());
        let Some(m) = self.members.iter().find(|m| m.manifest.name == name) else {
            let place = if self.workspace { "this workspace" } else { "this project" };
            let hint = match ayize_parser::similar::closest(name, names()) {
                Some(c) => format!("did you mean `{c}`?"),
                None => format!("it has {}", names().collect::<Vec<_>>().join(", ")),
            };
            return Err(format!("no package `{name}` in {place}\n  hint: {hint}"));
        };
        CHOSEN.store(true, Ordering::Relaxed);
        std::env::set_current_dir(&m.dir).map_err(|e| format!("could not enter `{}`: {e}", m.dir.display()))
    }

    /// Na raiz, o `run` e o `build` são do único membro que é um programa.
    pub fn only_program(&self) -> Result<&str, String> {
        let programs: Vec<&str> =
            self.members.iter().filter(|m| !m.manifest.is_lib()).map(|m| m.manifest.name.as_str()).collect();
        match programs.as_slice() {
            [one] => Ok(one),
            [] => Err("no member of this workspace is a program: they are all libraries".to_string()),
            many => Err(format!("this workspace has several programs: {}\n  hint: choose one with `-p {}`", many.join(", "), many[0])),
        }
    }
}

/// `path` a partir de `base` (ambos canónicos), com `/`: a forma que se escreve num `Ayize.toml`.
pub fn relative(base: &Path, path: &Path) -> String {
    let common = base.components().zip(path.components()).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return path.display().to_string(); // outro disco
    }
    let up = base.components().skip(common).map(|_| "..".to_string());
    let down = path.components().skip(common).filter_map(|c| match c {
        Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
        _ => None,
    });
    let parts: Vec<String> = up.chain(down).collect();
    if parts.is_empty() { ".".to_string() } else { parts.join("/") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_sobe_e_desce() {
        let rel = |a: &str, b: &str| relative(Path::new(a), Path::new(b));
        assert_eq!(rel("/w", "/w/core"), "core");
        assert_eq!(rel("/w/tools/gen", "/w/core"), "../../core");
        assert_eq!(rel("/w", "/x"), "../x");
        assert_eq!(rel("/w", "/w"), ".");
    }
}
