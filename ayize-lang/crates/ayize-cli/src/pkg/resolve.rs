//! O resolver: a partir do manifesto de um projecto, constrói o grafo TRANSITIVO
//! de dependências (cada dep git/path pode ter o seu próprio `Ayize.toml`), fixa
//! cada uma a um SHA exacto (git) ou caminho (local), detecta ciclos e conflitos
//! de versão, e produz: (1) o `Ayize.lock`, (2) o mapa `nome → caminho .az` para a
//! resolução de `import`, e (3) materializa as deps em `ayize_modules/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::checksum;
use super::git;
use super::lock::{LockedDep, Lockfile};
use super::manifest::{DepSource, Dependency, GitRef, Manifest};
use super::semver::Constraint;

/// Uma dependência completamente resolvida.
#[derive(Debug, Clone)]
pub struct ResolvedDep {
    #[allow(dead_code)] // redundante com a chave do mapa, mas útil em Debug.
    pub name: String,
    /// O caminho RAIZ do pacote resolvido (contém o seu `Ayize.toml`).
    pub root: PathBuf,
    /// A entrada para o lockfile.
    pub locked: LockedDep,
    /// Os nomes das deps directas deste pacote (para `ayize tree`).
    pub children: Vec<String>,
}

/// O resultado de resolver: o grafo achatado + a raiz (nome do pacote do projecto).
#[derive(Debug, Clone)]
pub struct Resolution {
    pub root_name: String,
    /// Deps resolvidas, indexadas por nome (determinístico: BTreeMap).
    pub deps: BTreeMap<String, ResolvedDep>,
    /// Deps DIRECTAS do projecto (para a árvore).
    pub direct: Vec<String>,
}

impl Resolution {
    /// Constrói o `Lockfile` a partir da resolução.
    pub fn to_lockfile(&self) -> Lockfile {
        let mut packages: Vec<LockedDep> = self.deps.values().map(|d| d.locked.clone()).collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Lockfile { packages }
    }

    /// As bibliotecas nativas que as dependências pedem: `(pacote, biblioteca)` (AEP-0037). O `allow`
    /// de uma dependência não conta: um pacote não autoriza nada em nome de quem o usa.
    pub fn ffi_needs(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (name, dep) in &self.deps {
            if let Ok(man) = Manifest::load(&dep.root.join("Ayize.toml")) {
                out.extend(man.ffi_needs.into_iter().map(|lib| (name.clone(), lib)));
            }
        }
        out
    }

    /// Mapa `nome → caminho do ficheiro de entrada .az` da dep (para `import`).
    pub fn module_paths(&self) -> BTreeMap<String, PathBuf> {
        let mut m = BTreeMap::new();
        for (name, dep) in &self.deps {
            if let Ok(man) = Manifest::load(&dep.root.join("Ayize.toml")) {
                m.insert(name.clone(), dep.root.join(man.entry_file()));
            }
        }
        m
    }
}

/// Resolve o grafo completo de dependências de um projecto. Usa o lockfile
/// existente (se presente e `use_lock`) para pins reprodutíveis; caso contrário
/// re-resolve do zero (`ayize update`).
pub fn resolve_project(
    project_dir: &Path,
    manifest: &Manifest,
    use_lock: bool,
    allow_vendor: bool,
) -> Result<Resolution, String> {
    let existing_lock = if use_lock {
        Lockfile::load(project_dir)?.unwrap_or_default()
    } else {
        Lockfile::default()
    };

    let mut deps: BTreeMap<String, ResolvedDep> = BTreeMap::new();
    // pilha de resolução para detecção de ciclos.
    let mut stack: Vec<String> = Vec::new();
    // `vendor/` do PROJECTO (as deps transitivas também lá estão, achatadas por nome).
    // Só vale com o lock: é ele que diz que cópia é a certa (rev + checksum).
    let vendor = project_dir.join(VENDOR_DIR);
    let vendor = (use_lock && allow_vendor && vendor.join(VENDOR_MARKER).is_file()).then_some(vendor);

    let direct: Vec<String> = manifest.dependencies.iter().map(|d| d.name.clone()).collect();

    for dep in &manifest.dependencies {
        resolve_one(project_dir, dep, &existing_lock, vendor.as_deref(), &mut deps, &mut stack)?;
    }

    Ok(Resolution { root_name: manifest.name.clone(), deps, direct })
}

/// Resolve uma dependência (e recursivamente as suas), preenchendo `deps`.
fn resolve_one(
    base_dir: &Path,
    dep: &Dependency,
    lock: &Lockfile,
    vendor: Option<&Path>,
    deps: &mut BTreeMap<String, ResolvedDep>,
    stack: &mut Vec<String>,
) -> Result<(), String> {
    // detecção de ciclo.
    if stack.contains(&dep.name) {
        let mut chain = stack.clone();
        chain.push(dep.name.clone());
        return Err(format!(
            "dependency cycle detected: {}",
            chain.join(" -> ")
        ));
    }

    // já resolvida? verifica conflito de versão (pin diferente).
    if let Some(existing) = deps.get(&dep.name) {
        check_conflict(dep, existing, base_dir)?;
        return Ok(());
    }

    let (root, locked) = match &dep.source {
        DepSource::Path(p) => {
            let root = if Path::new(p).is_absolute() {
                PathBuf::from(p)
            } else {
                base_dir.join(p)
            };
            let root = root
                .canonicalize()
                .map_err(|e| format!("dependency `{}`: cannot resolve path `{p}`: {e}", dep.name))?;
            if !root.join("Ayize.toml").is_file() {
                return Err(format!(
                    "dependency `{}`: `{p}` is not a package (no Ayize.toml)",
                    dep.name
                ));
            }
            let locked = LockedDep {
                name: dep.name.clone(),
                source: format!("path+{p}"),
                tag: None,
                rev: None,
                checksum: None,
            };
            (root, locked)
        }
        DepSource::Git { url, reference } => {
            let pinned = lock.get(&dep.name).filter(|l| l.source == format!("git+{url}"));
            // `vendor/<nome>` com o lock a fixar rev + checksum: usa a cópia, sem `git`.
            if let (Some(v), Some(l)) = (vendor, pinned) {
                let copy = v.join(&dep.name);
                if let (Some(rev), Some(sum), true) = (&l.rev, &l.checksum, copy.join("Ayize.toml").is_file()) {
                    verify(&dep.name, &copy, sum, "vendor/ copy")?;
                    let locked = LockedDep {
                        name: dep.name.clone(),
                        source: l.source.clone(),
                        tag: l.tag.clone(),
                        rev: Some(rev.clone()),
                        checksum: Some(sum.clone()),
                    };
                    return finish(copy, locked, dep, lock, vendor, deps, stack);
                }
            }
            // reprodutível: se o lock tem um rev para esta dep, usa-o tal-e-qual.
            let resolved = if let Some(l) = lock.get(&dep.name) {
                if let Some(rev) = &l.rev {
                    git::ensure_checkout(url, rev)?
                } else {
                    resolve_git_fresh(url, reference, &dep.name)?
                }
            } else {
                resolve_git_fresh(url, reference, &dep.name)?
            };
            // prefere a tag CONCRETA resolvida (ex.: v1.1.0 para `^1.0.0`); se a
            // resolução veio do lock (por rev), preserva a tag registada lá.
            let tag = resolved
                .tag
                .clone()
                .or_else(|| lock.get(&dep.name).and_then(|l| l.tag.clone()))
                .or_else(|| match reference {
                    GitRef::Tag(t) => Some(t.clone()),
                    _ => None,
                });
            // O conteúdo tem de ser o que o lock fixou (mesmo commit → mesmos bytes).
            let checksum = checksum::dir_hash(&resolved.path)?;
            if let Some(l) = pinned {
                if let (Some(rev), Some(sum)) = (&l.rev, &l.checksum) {
                    if *rev == resolved.sha && *sum != checksum {
                        return Err(mismatch(&dep.name, &resolved.path, sum, &checksum, "cached checkout"));
                    }
                }
            }
            let locked = LockedDep {
                name: dep.name.clone(),
                source: format!("git+{url}"),
                tag,
                rev: Some(resolved.sha.clone()),
                checksum: Some(checksum),
            };
            (resolved.path, locked)
        }
    };
    finish(root, locked, dep, lock, vendor, deps, stack)
}

/// Pasta das cópias (`ayize vendor`) e o marcador que diz que é gerida pelo ayize.
pub const VENDOR_DIR: &str = "vendor";
pub const VENDOR_MARKER: &str = "modules.txt";

fn mismatch(name: &str, path: &Path, want: &str, got: &str, what: &str) -> String {
    format!(
        "checksum mismatch for dependency `{name}`: Ayize.lock pins {want}, but the {what} at {} hashes to {got}. \
         The files changed after the lock was written (a modified cache or vendor/ copy). \
         Restore them (delete the cache entry, or re-run `ayize vendor`), or run `ayize update` if the new content is intended",
        path.display()
    )
}

fn verify(name: &str, path: &Path, want: &str, what: &str) -> Result<(), String> {
    let got = checksum::dir_hash(path)?;
    if got != want {
        return Err(mismatch(name, path, want, &got, what));
    }
    Ok(())
}

/// Regista a dep resolvida e desce às SUAS dependências.
fn finish(
    root: PathBuf,
    locked: LockedDep,
    dep: &Dependency,
    lock: &Lockfile,
    vendor: Option<&Path>,
    deps: &mut BTreeMap<String, ResolvedDep>,
    stack: &mut Vec<String>,
) -> Result<(), String> {

    // carrega o manifesto da dep para descobrir as SUAS deps (transitividade).
    let child_manifest = Manifest::load(&root.join("Ayize.toml"))?;
    let children: Vec<String> = child_manifest.dependencies.iter().map(|d| d.name.clone()).collect();

    // insere ANTES de recorrer (permite diamantes; o ciclo é apanhado pela `stack`).
    deps.insert(
        dep.name.clone(),
        ResolvedDep { name: dep.name.clone(), root: root.clone(), locked, children: children.clone() },
    );

    stack.push(dep.name.clone());
    for child in &child_manifest.dependencies {
        resolve_one(&root, child, lock, vendor, deps, stack)?;
    }
    stack.pop();

    Ok(())
}

/// Resolve uma dep git "do zero" (sem lock): tag→tag concreta→SHA, rev→SHA.
fn resolve_git_fresh(url: &str, reference: &GitRef, name: &str) -> Result<git::Resolved, String> {
    match reference {
        GitRef::Tag(tag) => {
            let constraint = Constraint::parse(tag)
                .ok_or_else(|| format!("dependency `{name}`: invalid version `{tag}`"))?;
            // escolhe a tag mais alta compatível com a constraint (exacta/caret/latest).
            let tag_name = git::resolve_tag(url, &constraint)?;
            let mut r = git::ensure_checkout(url, &tag_name)?;
            r.tag = Some(tag_name);
            Ok(r)
        }
        GitRef::Rev(rev) => git::ensure_checkout(url, rev),
        GitRef::Latest => {
            let tag_name = git::resolve_tag(url, &Constraint::Latest)?;
            let mut r = git::ensure_checkout(url, &tag_name)?;
            r.tag = Some(tag_name);
            Ok(r)
        }
    }
}

/// Reporta conflito se a mesma dep for pedida com pins incompatíveis.
fn check_conflict(dep: &Dependency, existing: &ResolvedDep, _base: &Path) -> Result<(), String> {
    let new_src = match &dep.source {
        DepSource::Path(p) => format!("path+{p}"),
        DepSource::Git { url, .. } => format!("git+{url}"),
    };
    // só reportamos conflito se a ORIGEM (url/path tipo) divergir; pins diferentes
    // do mesmo url são reconciliados pela primeira resolução (Go MVS-style: a já
    // fixada vence, de forma determinística).
    let existing_src_kind = existing.locked.source.split('+').next().unwrap_or("");
    let new_src_kind = new_src.split('+').next().unwrap_or("");
    if existing_src_kind != new_src_kind {
        return Err(format!(
            "version conflict for `{}`: already resolved as `{}`, but also requested as `{}`",
            dep.name, existing.locked.source, new_src
        ));
    }
    Ok(())
}

/// Materializa as deps resolvidas em `ayize_modules/<nome>` (symlink → raiz na
/// cache/caminho local), de onde o interpretador resolve `import <nome>`.
pub fn materialize_modules(project_dir: &Path, res: &Resolution) -> Result<(), String> {
    let modules = project_dir.join("ayize_modules");
    std::fs::create_dir_all(&modules)
        .map_err(|e| format!("could not create ayize_modules/: {e}"))?;
    for (name, dep) in &res.deps {
        let link = modules.join(name);
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&link);
        symlink_dir(&dep.root, &link)
            .map_err(|e| format!("could not link ayize_modules/{name}: {e}"))?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}
