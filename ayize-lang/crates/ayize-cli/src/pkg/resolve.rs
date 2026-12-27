//! O resolver: a partir do manifesto de um projecto, escolhe UMA versão de cada pacote por
//! *minimal version selection* (LE-011, AEP-0067) e produz: (1) o `Ayize.lock`, (2) o mapa
//! `nome → caminho .az` para a resolução de `import`, e (3) as ligações em `ayize_modules/`.
//!
//! PORQUÊ MVS: a versão escolhida é a mais alta das que alguém pediu, nunca uma que ninguém pediu.
//! O resultado depende só dos manifestos, não da ordem das dependências, da data nem das tags que
//! o remoto ganhou entretanto; e não precisa de um solver.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use super::checksum;
use super::git;
use super::lock::{LockedDep, Lockfile};
use super::manifest::{DepSource, Dependency, GitRef, Manifest};
use super::semver::{compat_name, Compat, Version};
use super::workspace::{relative, Project};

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

/// O resultado de resolver: o grafo achatado de todos os membros do projecto.
#[derive(Debug, Clone)]
pub struct Resolution {
    /// Deps resolvidas, indexadas por nome (determinístico: BTreeMap).
    pub deps: BTreeMap<String, ResolvedDep>,
    /// O nome de cada membro e as suas dependências directas.
    pub direct: Vec<(String, Vec<String>)>,
    /// O hash dos pedidos a que esta resolução responde (vai para o lock).
    pub requirements: String,
}

impl Resolution {
    /// Constrói o `Lockfile` a partir da resolução.
    pub fn to_lockfile(&self) -> Lockfile {
        let mut packages: Vec<LockedDep> = self.deps.values().map(|d| d.locked.clone()).collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Lockfile { requirements: Some(self.requirements.clone()), packages }
    }

    /// Só o que um membro usa: ele não importa, nem leva no executável, o que só outro pediu.
    pub fn scope(&self, member: &str) -> Resolution {
        let direct: Vec<_> = self.direct.iter().filter(|(n, _)| n == member).cloned().collect();
        let mut queue: Vec<&String> = direct.iter().flat_map(|(_, d)| d).collect();
        let mut deps = BTreeMap::new();
        while let Some(name) = queue.pop() {
            if let (false, Some(dep)) = (deps.contains_key(name), self.deps.get(name)) {
                deps.insert(name.clone(), dep.clone());
                queue.extend(&dep.children);
            }
        }
        Resolution { deps, direct, requirements: self.requirements.clone() }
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

/// O que uma resolução pode reaproveitar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Usa o lock tal como está se ele responder aos pedidos dos manifestos; senão, MVS.
    Normal,
    /// Como `Normal`, mas sem ler as cópias de `vendor/` (é o `ayize vendor` a refazê-las).
    IgnoreVendor,
    /// MVS a perguntar ao remoto por todas as tags (`ayize update`).
    Refresh,
}

/// Resolve o grafo de dependências de um projecto. Não escreve nada no projecto.
pub fn resolve_project(project: &Project, mode: Mode) -> Result<Resolution, String> {
    // Por pasta, e não pela ordem de `members`, que não pode mudar o lock.
    let mut project = project.clone();
    project.members.sort_by(|a, b| a.dir.cmp(&b.dir));
    let project = &project;
    let lock = Lockfile::load(&project.root)?.unwrap_or_default();
    let requirements = requirements(project)?;
    let mut deps = BTreeMap::new();
    let vendor = project.root.join(VENDOR_DIR);
    let vendor = (mode == Mode::Normal && vendor.join(VENDOR_MARKER).is_file()).then_some(vendor);
    let answers = mode != Mode::Refresh && lock.requirements.as_ref() == Some(&requirements);
    if !(answers && from_lock(project, &lock, vendor.as_deref(), &mut deps)?) {
        deps = Mvs { project, lock: &lock, refresh: mode == Mode::Refresh, pkgs: Vec::new(), index: BTreeMap::new() }.resolve()?;
    }
    let direct: Vec<(String, Vec<String>)> = project
        .members
        .iter()
        .map(|m| (m.manifest.name.clone(), m.manifest.dependencies.iter().map(|d| d.name.clone()).collect()))
        .collect();
    check_cycles(direct.iter().flat_map(|(_, d)| d), &deps)?;
    for (name, dep) in &deps {
        let man = project.manifest_at(&dep.root)?;
        if let Some(min) = &man.ayize {
            let who = format!("`{name}` v{}", man.version);
            super::manifest::check_toolchain(&who, min, &format!("update ayize, or ask for an older version of `{name}`"))?;
        }
    }
    Ok(Resolution { deps, direct, requirements })
}

/// `true` se o lock responde aos pedidos que os manifestos fazem agora.
pub fn lock_answers(project: &Project, lock: &Lockfile) -> bool {
    requirements(project).is_ok_and(|r| lock.requirements == Some(r))
}

/// A mensagem do `--offline` quando `wants` (uma versão ou um commit) de `name` não está na cache.
fn not_cached(name: &str, wants: &str) -> String {
    format!("`{name}` {wants} is {}\n  hint: run `ayize vendor` once with network access, and commit vendor/", git::NOT_CACHED)
}

/// O hash dos pedidos que os manifestos editáveis fazem: os do projecto e os das dependências `path`
/// (também as transitivas). Os manifestos dos pacotes git não entram: são imutáveis, e o checksum
/// já os fixa.
fn requirements(project: &Project) -> Result<String, String> {
    fn visit(project: &Project, dir: &Path, man: &Manifest, seen: &mut BTreeSet<PathBuf>, out: &mut BTreeSet<String>) -> Result<(), String> {
        for dep in &man.dependencies {
            let spec = match &dep.source {
                DepSource::Path(p) => format!("path+{p}"),
                DepSource::Git { url, reference: GitRef::Tag { version, .. } } => format!("git+{url} v{version}"),
                DepSource::Git { url, reference: GitRef::Rev(r) } => format!("git+{url} rev {r}"),
            };
            out.insert(format!("{} {} {spec}\n", man.name, dep.name));
            if let DepSource::Path(p) = &dep.source {
                let root = path_root(dir, &dep.name, p)?;
                if seen.insert(root.clone()) {
                    visit(project, &root, &project.manifest_at(&root)?, seen, out)?;
                }
            }
        }
        Ok(())
    }
    let mut out = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for m in &project.members {
        visit(project, &m.dir, &m.manifest, &mut seen, &mut out)?;
    }
    let text: String = out.into_iter().collect();
    Ok(format!("{}{}", checksum::PREFIX, ayize_stdlib::hash::sha256_hex(text.as_bytes())))
}

/// A raiz (canónica) de uma dependência `path`.
fn path_root(base: &Path, name: &str, p: &str) -> Result<PathBuf, String> {
    // `join` com um caminho absoluto devolve o próprio caminho.
    let root = base
        .join(p)
        .canonicalize()
        .map_err(|e| format!("dependency `{name}`: cannot resolve path `{p}`: {e}"))?;
    if !root.join("Ayize.toml").is_file() {
        return Err(format!("dependency `{name}`: `{p}` is not a package (no Ayize.toml)"));
    }
    Ok(root)
}

fn same_url(source: &str, url: &str) -> bool {
    source.strip_prefix("git+").is_some_and(|s| git::normalize_url(s) == git::normalize_url(url))
}

/// Reconstrói o grafo só com o lock: sem rede, e sem `git` se os commits estiverem em `vendor/` ou
/// na cache. `Ok(false)` se o lock não chega (foi editado à mão): resolve-se de novo.
fn from_lock(
    project: &Project,
    lock: &Lockfile,
    vendor: Option<&Path>,
    deps: &mut BTreeMap<String, ResolvedDep>,
) -> Result<bool, String> {
    let mut queue: VecDeque<(PathBuf, Dependency)> =
        project.members.iter().flat_map(|m| m.manifest.dependencies.iter().map(|d| (m.dir.clone(), d.clone()))).collect();
    while let Some((base, dep)) = queue.pop_front() {
        if deps.contains_key(&dep.name) {
            continue;
        }
        let Some(pin) = lock.get(&dep.name) else { return Ok(false) };
        let (root, locked) = match &dep.source {
            DepSource::Path(p) => {
                let root = path_root(&base, &dep.name, p)?;
                let entry = path_entry(project, &dep.name, p, &root);
                (root, entry)
            }
            DepSource::Git { url, .. } => {
                let (true, Some(rev)) = (same_url(&pin.source, url), &pin.rev) else { return Ok(false) };
                let copy = vendor.map(|v| v.join(&dep.name)).filter(|c| pin.checksum.is_some() && c.join("Ayize.toml").is_file());
                let (root, what) = match copy {
                    Some(c) => (c, "vendor/ copy"),
                    None => {
                        let co = git::ensure_checkout(url, rev).map_err(|e| match &pin.tag {
                            _ if e != git::NOT_CACHED => e,
                            Some(tag) => not_cached(&dep.name, tag),
                            None => not_cached(&dep.name, &format!("rev {rev}")),
                        })?;
                        (co.path, "cached checkout")
                    }
                };
                let sum = verified_hash(&dep.name, &root, pin.checksum.as_deref(), what)?;
                (root, LockedDep { checksum: Some(sum), ..pin.clone() })
            }
        };
        let man = project.manifest_at(&root)?;
        let children = man.dependencies.iter().map(|d| d.name.clone()).collect();
        queue.extend(man.dependencies.into_iter().map(|d| (root.clone(), d)));
        deps.insert(dep.name.clone(), ResolvedDep { name: dep.name, root, locked, children });
    }
    Ok(true)
}

/// Num workspace, o caminho conta a partir da raiz: cada membro escreve o seu, e o lock é um só.
fn path_entry(project: &Project, name: &str, p: &str, root: &Path) -> LockedDep {
    let p = if project.workspace { relative(&project.root, root) } else { p.to_string() };
    LockedDep { name: name.to_string(), source: format!("path+{p}"), tag: None, rev: None, checksum: None }
}

/// Pasta das cópias (`ayize vendor`) e o marcador que diz que é gerida pelo ayize.
pub const VENDOR_DIR: &str = "vendor";
pub const VENDOR_MARKER: &str = "modules.txt";

/// O hash do conteúdo em `path`; erro se o lock fixou outro.
fn verified_hash(name: &str, path: &Path, want: Option<&str>, what: &str) -> Result<String, String> {
    let got = checksum::dir_hash(path)?;
    match want {
        Some(want) if want != got => Err(format!(
            "checksum mismatch for dependency `{name}`: Ayize.lock pins {want}, but the {what} at {} hashes to {got}. \
             The files changed after the lock was written (a modified cache or vendor/ copy). \
             Restore them: delete that folder, or re-run `ayize vendor`",
            path.display()
        )),
        _ => Ok(got),
    }
}

/// Um pacote numa versão concreta: um nó do grafo de pedidos.
struct Pkg {
    /// O URL normalizado ou o caminho canónico. O nome não identifica: cada projecto escolhe o seu.
    id: String,
    /// `None` numa dependência `path`, que não tem versões entre as quais escolher.
    version: Option<Version>,
    root: PathBuf,
    /// Sem `name` nem `checksum`, que dependem de quem pede e de ser escolhido.
    locked: LockedDep,
    deps: Vec<Edge>,
}

struct Edge {
    name: String,
    /// O que o manifesto pediu (`v1.2.0`, `rev abc`, `path ../x`), para as mensagens.
    wants: String,
    /// O URL ou caminho, como foi escrito.
    source: String,
    pkg: usize,
}

type Slot = (String, Option<Compat>);

struct Mvs<'a> {
    project: &'a Project,
    lock: &'a Lockfile,
    refresh: bool,
    pkgs: Vec<Pkg>,
    /// `(id, versão ou commit)` → índice em `pkgs`.
    index: BTreeMap<(String, String), usize>,
}

impl Mvs<'_> {
    fn resolve(mut self) -> Result<BTreeMap<String, ResolvedDep>, String> {
        let project = self.project;
        // 1. Todos os pedidos, também os das versões que não vierem a ser escolhidas.
        let mut direct = Vec::new();
        for m in &project.members {
            direct.push((m.manifest.name.as_str(), self.edges(&m.dir, &m.manifest)?));
        }
        let mut next = 0;
        while next < self.pkgs.len() {
            let root = self.pkgs[next].root.clone();
            let man = project.manifest_at(&root)?;
            self.pkgs[next].deps = self.edges(&root, &man)?;
            next += 1;
        }
        // 2. Por pacote e classe de compatibilidade, a versão mais alta das pedidas.
        let chosen = self.select()?;
        // 3. O que se alcança a partir do projecto só pelas versões escolhidas.
        self.reach(&direct, &chosen)
    }

    fn edges(&mut self, base: &Path, man: &Manifest) -> Result<Vec<Edge>, String> {
        let mut out = Vec::new();
        for dep in &man.dependencies {
            let (pkg, wants, source) = match &dep.source {
                DepSource::Path(p) => {
                    let root = path_root(base, &dep.name, p)?;
                    let id = root.display().to_string();
                    let entry = path_entry(self.project, "", p, &root);
                    let pkg = self.add((id, String::new()), None, root, entry);
                    (pkg, format!("path {p}"), p.clone())
                }
                DepSource::Git { url, reference } => {
                    let (pkg, wants) = self.git(&dep.name, url, reference)?;
                    (pkg, wants, url.clone())
                }
            };
            out.push(Edge { name: dep.name.clone(), wants, source, pkg });
        }
        Ok(out)
    }

    fn add(&mut self, key: (String, String), version: Option<Version>, root: PathBuf, locked: LockedDep) -> usize {
        if let Some(i) = self.index.get(&key) {
            return *i;
        }
        self.pkgs.push(Pkg { id: key.0.clone(), version, root, locked, deps: Vec::new() });
        self.index.insert(key, self.pkgs.len() - 1);
        self.pkgs.len() - 1
    }

    fn git(&mut self, name: &str, url: &str, reference: &GitRef) -> Result<(usize, String), String> {
        let id = git::normalize_url(url).to_string();
        let wants = match reference {
            GitRef::Rev(r) => format!("rev {r}"),
            GitRef::Tag { version, .. } => format!("v{version}"),
        };
        let fail = |e: String| if e == git::NOT_CACHED { not_cached(name, &wants) } else { format!("dependency `{name}`: {e}") };
        let (tag, rev) = match reference {
            GitRef::Rev(r) => (None, r.clone()),
            GitRef::Tag { text, version } => {
                if let Some(i) = self.index.get(&(id.clone(), wants.clone())) {
                    return Ok((*i, wants));
                }
                // Um lock fixa o commit de cada tag que escolheu: uma tag movida não muda o build.
                let pin = self.lock.packages.iter().find_map(|l| {
                    let (tag, rev) = (l.tag.clone()?, l.rev.clone()?);
                    (same_url(&l.source, url) && Version::parse(&tag).as_ref() == Some(version)).then_some((tag, rev))
                });
                let (tag, rev) = match pin {
                    Some(p) if !self.refresh => p,
                    pin => {
                        let now = git::find_tag(url, text, version).map_err(fail)?;
                        if let Some((tag, rev)) = pin.filter(|p| p.1 != now.1) {
                            return Err(format!(
                                "tag {tag} of `{name}` moved: Ayize.lock pins commit {rev}, but {url} now has {}\n  \
                                 hint: a published tag must not change; ask for a new version, or, if you trust \
                                 the new content, delete the `{name}` entry from Ayize.lock and try again",
                                now.1
                            ));
                        }
                        now
                    }
                };
                (Some(tag), rev)
            }
        };
        let co = git::ensure_checkout(url, &rev).map_err(fail)?;
        let version = match reference {
            GitRef::Tag { version, .. } => version.clone(),
            // Um commit solto vale pela versão que declara: é o que permite compará-lo aos mínimos.
            GitRef::Rev(_) => {
                let man = Manifest::load(&co.path.join("Ayize.toml"))?;
                Version::parse(&man.version)
                    .ok_or_else(|| fail(format!("the package at {rev} declares an invalid version `{}`", man.version)))?
            }
        };
        let key = if tag.is_some() { wants.clone() } else { format!("rev {}", co.sha) };
        let locked = LockedDep { name: String::new(), source: format!("git+{url}"), tag, rev: Some(co.sha), checksum: None };
        Ok((self.add((id, key), Some(version), co.path, locked), wants))
    }

    fn slot(&self, i: usize) -> Slot {
        (self.pkgs[i].id.clone(), self.pkgs[i].version.as_ref().map(Version::compat))
    }

    /// O pacote escolhido para cada `(id, classe)`. Um `rev` fixa o commit, desde que satisfaça todos
    /// os mínimos da classe.
    fn select(&self) -> Result<BTreeMap<Slot, usize>, String> {
        let mut slots: BTreeMap<Slot, Vec<usize>> = BTreeMap::new();
        for i in 0..self.pkgs.len() {
            slots.entry(self.slot(i)).or_default().push(i);
        }
        let mut chosen = BTreeMap::new();
        for (slot, list) in slots {
            let (revs, tags): (Vec<usize>, Vec<usize>) =
                list.into_iter().partition(|i| self.pkgs[*i].version.is_some() && self.pkgs[*i].locked.tag.is_none());
            let highest = tags.into_iter().max_by(|a, b| self.pkgs[*a].version.cmp(&self.pkgs[*b].version));
            let sha = |i: usize| self.pkgs[i].locked.rev.as_deref().unwrap_or_default();
            let pick = match (revs.as_slice(), highest) {
                ([], Some(t)) => t,
                ([r], t) => match t.filter(|t| self.pkgs[*t].version > self.pkgs[*r].version) {
                    Some(t) => {
                        return Err(format!(
                            "`{}` is pinned to commit {} (version {}), but another package requires {}\n  \
                             hint: pin a commit whose Ayize.toml declares at least that version, or use a `tag`",
                            slot.0, sha(*r), show(&self.pkgs[*r].version), show(&self.pkgs[t].version)
                        ))
                    }
                    None => *r,
                },
                (many, _) => {
                    let shas: Vec<&str> = many.iter().map(|i| sha(*i)).collect();
                    return Err(format!("`{}` is pinned to different commits: {}", slot.0, shas.join(", ")));
                }
            };
            chosen.insert(slot, pick);
        }
        Ok(chosen)
    }

    fn reach(&self, direct: &[(&str, Vec<Edge>)], chosen: &BTreeMap<Slot, usize>) -> Result<BTreeMap<String, ResolvedDep>, String> {
        // nome → os pedidos que chegam até ele: (pacote escolhido, pedido, quem pede).
        let mut by_name: BTreeMap<&str, Vec<(usize, &Edge, String)>> = BTreeMap::new();
        let mut by_id: BTreeMap<&str, Vec<(usize, &Edge, String)>> = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut queue: VecDeque<(&[Edge], String)> = direct.iter().map(|(name, e)| (e.as_slice(), name.to_string())).collect();
        while let Some((edges, via)) = queue.pop_front() {
            for e in edges {
                let Some(&pick) = chosen.get(&self.slot(e.pkg)) else { continue };
                by_name.entry(&e.name).or_default().push((pick, e, via.clone()));
                by_id.entry(&self.pkgs[pick].id).or_default().push((pick, e, via.clone()));
                if seen.insert(pick) {
                    let label = self.pkgs[pick].version.as_ref().map(|v| format!(" v{v}")).unwrap_or_default();
                    queue.push_back((&self.pkgs[pick].deps, format!("{via} → {}{label}", e.name)));
                }
            }
        }
        let table = |reqs: &[(usize, &Edge, String)], what: fn(&Edge) -> String| {
            let mut rows: Vec<(String, &str)> = reqs.iter().map(|(_, e, via)| (what(e), via.as_str())).collect();
            rows.sort();
            rows.dedup();
            let w = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
            rows.iter().map(|(a, via)| format!("  {a:w$}  required by {via}\n")).collect::<String>()
        };
        let differ = |reqs: &[(usize, &Edge, String)]| reqs.iter().any(|r| r.0 != reqs[0].0);
        let whole = if self.project.workspace { "workspace" } else { "program" };
        for (id, reqs) in &by_id {
            if differ(reqs) {
                let classes: BTreeSet<Compat> = reqs.iter().filter_map(|r| self.pkgs[r.0].version.as_ref()).map(Version::compat).collect();
                let names: Vec<String> = classes.into_iter().map(compat_name).collect();
                return Err(format!(
                    "incompatible versions of `{}` ({id}):\n{}  {} are not compatible, and a {whole} uses one version of each package\n  \
                     hint: choose versions of the packages above that agree on one of them",
                    reqs[0].1.name, table(reqs, |e| e.wants.clone()), names.join(" and ")
                ));
            }
        }
        for (name, reqs) in &by_name {
            if differ(reqs) {
                return Err(format!(
                    "the name `{name}` refers to different packages:\n{}  hint: `import {name}` can only mean one of them; use the same source everywhere",
                    table(reqs, |e| e.source.clone())
                ));
            }
        }
        let mut deps = BTreeMap::new();
        for (name, reqs) in by_name {
            let p = &self.pkgs[reqs[0].0];
            let mut locked = LockedDep { name: name.to_string(), ..p.locked.clone() };
            if let Some(rev) = &locked.rev {
                let pin = self.lock.packages.iter().find(|l| l.rev.as_ref() == Some(rev) && l.name == name);
                let want = pin.and_then(|l| l.checksum.as_deref());
                locked.checksum = Some(verified_hash(name, &p.root, want, "cached checkout")?);
            }
            let children = p.deps.iter().map(|e| e.name.clone()).collect();
            deps.insert(name.to_string(), ResolvedDep { name: name.to_string(), root: p.root.clone(), locked, children });
        }
        Ok(deps)
    }
}

fn show(v: &Option<Version>) -> String {
    v.as_ref().map(|v| format!("v{v}")).unwrap_or_default()
}

/// Um ciclo entre pacotes é erro: os `import` não o conseguiriam carregar (E0427).
fn check_cycles<'a>(direct: impl IntoIterator<Item = &'a String>, deps: &BTreeMap<String, ResolvedDep>) -> Result<(), String> {
    fn visit(name: &str, deps: &BTreeMap<String, ResolvedDep>, stack: &mut Vec<String>, done: &mut BTreeSet<String>) -> Result<(), String> {
        if stack.iter().any(|s| s == name) {
            stack.push(name.to_string());
            return Err(format!("dependency cycle detected: {}", stack.join(" -> ")));
        }
        if !done.contains(name) {
            stack.push(name.to_string());
            for c in deps.get(name).map(|d| d.children.as_slice()).unwrap_or_default() {
                visit(c, deps, stack, done)?;
            }
            stack.pop();
            done.insert(name.to_string());
        }
        Ok(())
    }
    let mut done = BTreeSet::new();
    direct.into_iter().try_for_each(|n| visit(n, deps, &mut Vec::new(), &mut done))
}

/// O que muda de um lock para o seguinte, uma linha por pacote.
pub fn lock_changes(old: &Lockfile, new: &Lockfile) -> Vec<(String, String)> {
    let label = |l: &LockedDep| match (&l.tag, &l.rev) {
        (Some(t), _) => t.clone(),
        (None, Some(r)) => r.chars().take(12).collect(),
        _ => l.source.replacen("path+", "path ", 1),
    };
    let names: BTreeSet<&str> = old.packages.iter().chain(&new.packages).map(|p| p.name.as_str()).collect();
    names
        .into_iter()
        .filter_map(|n| {
            let line = match (old.get(n), new.get(n)) {
                (Some(a), Some(b)) if a.source != b.source => format!("{n}  {} ({}) → {} ({})", label(a), a.source, label(b), b.source),
                (Some(a), Some(b)) if a.rev != b.rev => format!("{n}  {} → {}", label(a), label(b)),
                (None, Some(b)) => format!("{n}  added ({})", label(b)),
                (Some(_), None) => format!("{n}  removed"),
                _ => return None,
            };
            Some((n.to_string(), line))
        })
        .collect()
}

/// Materializa as deps resolvidas em `ayize_modules/<nome>` (symlink → raiz na
/// cache/caminho local), de onde o interpretador resolve `import <nome>`.
pub fn materialize_modules(project_dir: &Path, res: &Resolution) -> Result<(), String> {
    let modules = project_dir.join("ayize_modules");
    if res.deps.is_empty() && !modules.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&modules)
        .map_err(|e| format!("could not create ayize_modules/: {e}"))?;
    // as ligações de dependências que já não existem: senão, um `import` delas continuava a funcionar.
    for old in std::fs::read_dir(&modules).map_err(|e| format!("could not read ayize_modules/: {e}"))?.flatten() {
        let is_link = old.file_type().is_ok_and(|t| t.is_symlink());
        if is_link && !res.deps.contains_key(old.file_name().to_string_lossy().as_ref()) {
            let _ = std::fs::remove_file(old.path());
        }
    }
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

#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}
#[cfg(not(any(unix, windows)))]
fn symlink_dir(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
