//! O ecossistema de pacotes da Ayize — estilo Go (descentralizado): git + lockfile,
//! sem registo central. "Publicar" = empurrar uma tag git que outros podem `ayize add`.
//!
//! Submódulos:
//! - [`semver`]   — versões, ordenação e constraints (sem dependências).
//! - [`manifest`] — parsing do `Ayize.toml` (via o TOML in-tree).
//! - [`lock`]     — `Ayize.lock` (pins reprodutíveis por SHA exacto).
//! - [`checksum`] — hash do conteúdo de um pacote (o `checksum` do lock) e cópia para `vendor/`.
//! - [`git`]      — fetch/cache de deps git via o binário `git` (content-addressed).
//! - [`resolve`]  — grafo transitivo + detecção de ciclos/conflitos.
//! - [`workspace`] — o projecto: um pacote, ou os membros de um workspace.
//! - [`payload`]  — empacotamento self-contained (`ayize build`/`install`).

pub mod checksum;
mod container;
pub mod git;
pub mod lock;
pub mod manifest;
pub mod payload;
pub mod resolve;
pub mod semver;
pub mod toolchain;
pub mod workspace;

use std::path::PathBuf;

pub use manifest::Manifest;
use manifest::{DepSource, GitRef};
pub use resolve::{Mode, Resolution};
pub use workspace::Project;

/// Nome do env-var que a CLI usa para dizer ao interpretador onde estão os módulos
/// resolvidos (deps git/path do lock → caminho na cache). Formato: entradas
/// `nome=caminho` separadas por `\n`. O interpretador consulta-o em `import`.
pub const MODULE_PATH_ENV: &str = "AYIZE_MODULE_PATH";

/// Resolve as dependências de um projecto, escreve o `Ayize.lock` e liga-as em `ayize_modules/`.
/// Se um lock que já existia mudar, diz o que mudou em stderr. Com `locked`, essa mudança é um erro, e
/// o lock nunca é escrito.
pub fn resolve_and_lock(project: &Project, locked: bool) -> Result<Resolution, String> {
    if locked {
        let res = resolve_locked(project, Mode::Normal)?;
        materialize(project, &res)?;
        return Ok(res);
    }
    let res = resolve::resolve_project(project, Mode::Normal)?;
    let had_lock = project.root.join("Ayize.lock").is_file();
    let changes = commit(project, &res)?;
    if had_lock && !changes.is_empty() {
        eprintln!("Ayize.lock updated to match Ayize.toml:");
        for (_, line) in changes {
            eprintln!("  {line}");
        }
    }
    Ok(res)
}

/// `--locked`: resolve, e falha se o resultado não for o que está no `Ayize.lock`. Não escreve nada.
fn resolve_locked(project: &Project, mode: Mode) -> Result<Resolution, String> {
    // na raiz de um workspace, o `ayize run` pode não saber que programa correr.
    let cmd = if project.workspace { "check" } else { "run" };
    let hint = format!("hint: run `ayize {cmd}` without --locked, and commit Ayize.lock");
    let Some(mut old) = lock::Lockfile::load(&project.root)? else {
        if !project.has_deps() {
            return resolve::resolve_project(project, mode);
        }
        return Err(format!("there is no Ayize.lock, and --locked does not create it\n  {hint}"));
    };
    let stale = |why: &str| format!("Ayize.lock is out of date, and --locked does not change it:\n{why}\n  {hint}");
    let res = resolve::resolve_project(project, mode).map_err(|e| {
        // Com um lock desactualizado, a causa é essa, e não a versão nova que não se conseguiu ir buscar.
        if resolve::lock_answers(project, &old) { e } else { stale(&format!("  {e}")) }
    })?;
    let new = res.to_lockfile();
    old.packages.sort_by(|a, b| a.name.cmp(&b.name));
    if old == new {
        return Ok(res);
    }
    let rows: Vec<String> = resolve::lock_changes(&old, &new).into_iter().map(|(_, line)| format!("  {line}")).collect();
    Err(stale(&if rows.is_empty() {
        "  the versions are the same, but the lock does not record the current requirements".to_string()
    } else {
        rows.join("\n")
    }))
}

/// Escreve o lock e as ligações de uma resolução; devolve o que mudou no lock, `(pacote, linha)`.
fn commit(project: &Project, res: &Resolution) -> Result<Vec<(String, String)>, String> {
    let old = lock::Lockfile::load(&project.root)?.unwrap_or_default();
    let new = res.to_lockfile();
    new.write(&project.root)?;
    materialize(project, res)?;
    Ok(resolve::lock_changes(&old, &new))
}

/// As ligações em `ayize_modules/`: cada membro tem as suas.
fn materialize(project: &Project, res: &Resolution) -> Result<(), String> {
    project.members.iter().try_for_each(|m| resolve::materialize_modules(&m.dir, &res.scope(&m.manifest.name)))
}

/// Resolve com os `Ayize.toml` novos de alguns membros, `(índice, conteúdo)`, e só depois os escreve: se a
/// resolução falhar, o projecto fica como estava. É o caminho do `ayize add` e do `ayize update`.
pub fn apply_manifests(project: &Project, edited: &[(usize, String)], mode: Mode) -> Result<(Resolution, Vec<(String, String)>), String> {
    let mut project = project.clone();
    for (i, content) in edited {
        project.members[*i].manifest = Manifest::parse_project(content)?;
    }
    let res = resolve::resolve_project(&project, mode)?;
    for (i, content) in edited {
        let path = project.members[*i].dir.join("Ayize.toml");
        std::fs::write(&path, content).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    }
    let changes = commit(&project, &res)?;
    Ok((res, changes))
}

/// A tag estável mais alta de um repositório: o que `ayize add --git <url>` escreve no manifesto.
pub fn newest_tag(url: &str) -> Result<String, String> {
    if git::offline() {
        // a mais alta da cache podia não ser a mais alta que existe, e ninguém daria por isso.
        return Err(format!("cannot look for the newest version of `{url}` with --offline\n  hint: ask for a version that is in the cache, with --tag or --rev"));
    }
    git::remote_tags(url)?
        .into_iter()
        .filter(|(_, v, _)| v.is_stable())
        .max_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)))
        .map(|t| t.0)
        .ok_or_else(|| format!("`{url}` has no stable version tag (vX.Y.Z)\n  hint: ask for a pre-release with --tag, or for a commit with --rev"))
}

/// Separa `github.com/u/axum@v1.2.0` em URL e versão. Sem esquema é `https://`, como no `go get`. O `@` de
/// `git@host:u/r` não é uma versão: uma versão não tem `/` nem `:`.
pub fn split_source(source: &str) -> Result<(String, Option<String>), String> {
    let (url, version) = match source.rsplit_once('@') {
        Some((u, v)) if !v.contains(['/', ':']) => (u, Some(v)),
        _ => (source, None),
    };
    if version == Some("") {
        return Err(format!("`{source}` has nothing after the `@`\n  hint: write a version, `{url}@v1.2.0`, or leave the `@` out for the newest"));
    }
    if url.starts_with(['.', '/', '~']) {
        return Err(format!("`{source}` is a local path\n  hint: ayize add <name> --path {url}"));
    }
    let scp = url.split('/').next().is_some_and(|h| h.contains('@') && h.contains(':'));
    let full = if url.contains("://") || scp {
        url.to_string()
    } else if url.split('/').next().is_some_and(|h| h.contains('.') || h.contains(':')) {
        format!("https://{url}")
    } else {
        return Err(format!("`{source}` does not say which host it is on\n  hint: ayize add github.com/{url}"));
    };
    git::validate_url(&full)?;
    Ok((full, version.map(String::from)))
}

/// O nome que o pacote declara no `Ayize.toml` do commit pedido: o do `import`. O do repositório pode ser outro.
pub fn declared_name(url: &str, tag: Option<&str>, rev: Option<&str>) -> Result<String, String> {
    let commit = match (tag, rev) {
        (Some(t), _) => {
            let v = semver::Version::parse(t).ok_or_else(|| format!("`{t}` is not a version (vX.Y.Z)\n  hint: for a commit, use --rev"))?;
            git::find_tag(url, t, &v)?.1
        }
        (None, Some(r)) => r.to_string(),
        (None, None) => return Err(format!("`{url}`: no version to read")),
    };
    let at = git::ensure_checkout(url, &commit)?.path.join("Ayize.toml");
    if !at.is_file() {
        return Err(format!("`{url}` is not an Ayize package (no Ayize.toml at {})", tag.or(rev).unwrap_or("HEAD")));
    }
    let m = manifest::Manifest::load(&at)?;
    if !m.is_lib() {
        return Err(format!("`{}` ({url}) is a program, not a library: it has no `lib` in its Ayize.toml", m.name));
    }
    Ok(m.name)
}

/// O que o `ayize update` encontrou para uma dependência directa.
pub struct Upgrade {
    pub name: String,
    /// A tag escrita no manifesto.
    pub from: String,
    /// A versão compatível mais alta, se for superior.
    pub to: Option<String>,
    /// A versão estável mais alta, se não for compatível com a do manifesto.
    pub incompatible: Option<String>,
}

/// Sobe a versão mínima de cada dependência directa com `tag` para a compatível mais alta. Devolve o
/// `Ayize.toml` novo; não o escreve.
pub fn upgrades(content: &str) -> Result<(String, Vec<Upgrade>), String> {
    let mut out = content.to_string();
    let mut list = Vec::new();
    for dep in Manifest::parse_project(content)?.dependencies {
        let DepSource::Git { url, reference: GitRef::Tag { text, version } } = dep.source else { continue };
        let tags = git::remote_tags(&url).map_err(|e| format!("dependency `{}`: {e}", dep.name))?;
        let newest = |compatible: bool| {
            tags.iter()
                .filter(|(_, v, _)| v.is_stable() && *v > version && (v.compat() == version.compat()) == compatible)
                .max_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)))
                .map(|t| t.0.clone())
        };
        let (to, incompatible) = (newest(true), newest(false));
        if let Some(to) = &to {
            out = set_tag(&out, &dep.name, &text, to)?;
        }
        list.push(Upgrade { name: dep.name, from: text, to, incompatible });
    }
    Ok((out, list))
}

/// Troca só o valor da `tag` de uma dependência, na forma `c = { … }` ou `[dependencies.c]`; o resto
/// do ficheiro (comentários, ordem) fica igual.
fn set_tag(content: &str, name: &str, old: &str, new: &str) -> Result<String, String> {
    let (mut section, mut done) = (String::new(), false);
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with('[') {
            section = t.trim_matches(['[', ']']).replace(['"', ' '], "");
        }
        let key = t.split('=').next().unwrap_or("").trim().trim_matches('"');
        let here = (section == "dependencies" && key == name) || (section == format!("dependencies.{name}") && key == "tag");
        let quoted = ['"', '\''].map(|q| format!("{q}{old}{q}")).into_iter().find(|q| line.contains(q.as_str()));
        match quoted {
            Some(q) if here && !done => {
                // a última ocorrência: um URL igual à versão, se existisse, viria antes.
                let at = line.rfind(&q).unwrap_or(0);
                out.push_str(&line[..at]);
                out.push_str(&format!("\"{new}\""));
                out.push_str(&line[at + q.len()..]);
                done = true;
            }
            _ => out.push_str(line),
        }
    }
    let ok = done && Manifest::parse(&out).is_ok_and(|m| {
        m.dependencies.iter().any(|d| {
            d.name == name && matches!(&d.source, DepSource::Git { reference: GitRef::Tag { text, .. }, .. } if text == new)
        })
    });
    if ok { Ok(out) } else { Err(format!("could not rewrite the version of `{name}` in Ayize.toml: write `tag = \"{new}\"` by hand")) }
}

/// Tira uma dependência do `Ayize.toml`, na forma `c = { … }` ou `[dependencies.c]`; o resto do ficheiro
/// (comentários, ordem) fica igual. Não o escreve.
pub fn remove_dep(content: &str, name: &str) -> Result<String, String> {
    let before = Manifest::parse_project(content)?;
    let mut section = String::new();
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with('[') {
            section = t.split('#').next().unwrap_or("").trim().trim_matches(['[', ']']).replace(['"', ' '], "");
        }
        let key = t.split('=').next().unwrap_or("").trim().trim_matches('"');
        let gone = if section == format!("dependencies.{name}") {
            !t.is_empty() && !t.starts_with('#')
        } else {
            section == "dependencies" && t.contains('=') && key == name
        };
        if !gone {
            out.push_str(line);
        }
    }
    let want: Vec<_> = before.dependencies.into_iter().filter(|d| d.name != name).collect();
    match Manifest::parse_project(&out) {
        Ok(m) if m.dependencies == want => Ok(out),
        _ => Err(format!("could not remove `{name}` from Ayize.toml: delete its lines by hand, then run `ayize run`")),
    }
}

/// `ayize vendor`: copia cada dependência git resolvida (pelo lock, a partir da cache —
/// NUNCA das cópias antigas) para `vendor/<nome>/`, verifica o checksum de cada cópia
/// e escreve `vendor/modules.txt`. Daí em diante, a resolução com lock usa as cópias,
/// sem `git` nem rede. As deps `path` não são copiadas (já vivem no disco do projecto).
/// Devolve `(copiadas, deps path ignoradas)`. Com `locked`, um lock desactualizado é erro, antes de
/// tocar em `vendor/`.
pub fn vendor(project: &Project, locked: bool) -> Result<(usize, Vec<String>), String> {
    use resolve::{VENDOR_DIR, VENDOR_MARKER};
    let res = if locked {
        resolve_locked(project, Mode::IgnoreVendor)?
    } else {
        resolve::resolve_project(project, Mode::IgnoreVendor)?
    };
    let dir = project.root.join(VENDOR_DIR);
    if dir.exists() {
        let managed = dir.join(VENDOR_MARKER).is_file();
        let empty = std::fs::read_dir(&dir).map(|mut d| d.next().is_none()).unwrap_or(false);
        if !managed && !empty {
            return Err(format!(
                "{} exists and was not made by `ayize vendor` (no {VENDOR_DIR}/{VENDOR_MARKER}); \
                 move it away first — `ayize vendor` replaces the whole folder",
                dir.display()
            ));
        }
        std::fs::remove_dir_all(&dir).map_err(|e| format!("cannot clear {}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut listing = String::from(
        "# Generated by `ayize vendor`: the dependencies copied here, pinned by Ayize.lock.\n\
         # Do not edit the copies; their content hash is checked on every resolution.\n",
    );
    let (mut copied, mut skipped) = (0, Vec::new());
    for (name, dep) in &res.deps {
        let (Some(rev), Some(sum)) = (&dep.locked.rev, &dep.locked.checksum) else {
            skipped.push(name.clone());
            continue;
        };
        let dest = dir.join(name);
        checksum::copy_tree(&dep.root, &dest)?;
        let got = checksum::dir_hash(&dest)?;
        if got != *sum {
            return Err(format!("vendor/{name}: the copy hashes to {got}, but Ayize.lock pins {sum}"));
        }
        listing.push_str(&format!("{name} {rev} {sum} {}\n", dep.locked.source));
        copied += 1;
    }
    std::fs::write(dir.join(VENDOR_MARKER), listing)
        .map_err(|e| format!("cannot write {VENDOR_DIR}/{VENDOR_MARKER}: {e}"))?;
    if !locked {
        res.to_lockfile().write(&project.root)?;
    }
    // As ligações de `ayize_modules/` passam a apontar para as cópias.
    resolve_and_lock(project, locked)?;
    Ok((copied, skipped))
}

/// Constrói o valor do env-var `AYIZE_MODULE_PATH` a partir de uma resolução.
pub fn module_path_env(res: &Resolution) -> String {
    module_path_lines(res.module_paths())
}

/// O formato do `AYIZE_MODULE_PATH`: uma linha `nome=caminho` por dependência.
pub fn module_path_lines<N: std::fmt::Display>(paths: impl IntoIterator<Item = (N, PathBuf)>) -> String {
    let lines: Vec<String> = paths.into_iter().map(|(name, path)| format!("{name}={}", path.display())).collect();
    lines.join("\n")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_source_separa_o_url_da_versao() {
        let ok = |s: &str| split_source(s).unwrap();
        assert_eq!(ok("github.com/u/axum"), ("https://github.com/u/axum".into(), None));
        assert_eq!(ok("github.com/u/axum@v1.2.0"), ("https://github.com/u/axum".into(), Some("v1.2.0".into())));
        assert_eq!(ok("git@github.com:u/axum"), ("git@github.com:u/axum".into(), None));
        assert_eq!(ok("git@github.com:u/axum@v1.0.0").1.as_deref(), Some("v1.0.0"));
        assert_eq!(ok("file:///tmp/r@v0.1.0"), ("file:///tmp/r".into(), Some("v0.1.0".into())));
        for (s, hint) in [("u/axum", "github.com/u/axum"), ("../axum", "--path ../axum"), ("github.com/u/axum@", "nothing after")] {
            assert!(split_source(s).unwrap_err().contains(hint), "{s}");
        }
        assert!(split_source("https://h/a/../../x").is_err());
    }

    #[test]
    fn remove_dep_conserva_o_resto() {
        let base = "[package]\nname = \"x\" # nome\n\n[dependencies]\n# local\na = { path = \"../a\" }\nab = { path = \"../ab\" }  # fica\n";
        assert_eq!(remove_dep(base, "a").unwrap(), base.replace("a = { path = \"../a\" }\n", ""));
        let table = format!("{base}\n[dependencies.c]\n# porquê\npath = \"../c\"\n\n[tool.z]\na = 1\n");
        let out = remove_dep(&table, "c").unwrap();
        assert!(out.contains("# porquê\n\n[tool.z]\na = 1\n") && !out.contains("../c"), "{out}");
        assert!(remove_dep(&table, "a").unwrap().ends_with("[tool.z]\na = 1\n"));
        // uma forma que não se sabe editar não estraga o ficheiro.
        assert!(remove_dep("dependencies.a.path = \"../a\"\n[package]\nname = \"x\"\n", "a").is_err());
    }

    #[test]
    fn set_tag_so_muda_a_versao() {
        let base = "[package]\nname = \"x\"  # v1.0.0\n\n[dependencies]\n";
        let inline = format!("{base}b = {{ git = \"file:///b\", tag = \"v1.0.0\" }}\nc = {{ git = \"file:///c\", tag = \"v1.0.0\" }} # fixo\n");
        let out = set_tag(&inline, "c", "v1.0.0", "v1.4.0").unwrap();
        assert_eq!(out, inline.replace("c\", tag = \"v1.0.0\"", "c\", tag = \"v1.4.0\""));
        let table = "[package]\nname = \"x\"\n[dependencies.c]\ngit = \"file:///c\"\ntag = \"v1.0.0\"\n";
        assert_eq!(set_tag(table, "c", "v1.0.0", "v1.4.0").unwrap(), table.replace("v1.0.0", "v1.4.0"));
        assert!(set_tag(table, "d", "v1.0.0", "v1.4.0").is_err());
    }
}
