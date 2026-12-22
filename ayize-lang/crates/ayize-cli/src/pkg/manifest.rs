//! Parsing do `Ayize.toml` — o manifesto do pacote (usa o parser TOML in-tree da
//! `ayize-stdlib`, sem nenhuma dependência de TOML externa).
//!
//! Estrutura suportada:
//! ```toml
//! [package]
//! name = "app"
//! version = "0.1.0"
//! edition = "2026"
//! entry = "src/main.az"        # binário  (OU)
//! lib   = "src/app.az"         # biblioteca
//! license = "MIT"              # opcional
//! description = "…"            # opcional
//! authors = ["…"]              # opcional
//!
//! [dependencies]
//! a = { git = "https://…", tag = "v1.2.0" }
//! b = { git = "https://…", rev = "<sha>" }
//! c = { path = "../local" }
//!
//! [workspace]
//! members = ["pkgA", "pkgB"]   # opcional
//! ```

use ayize_stdlib::json::Json;

/// A origem de uma dependência declarada no manifesto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepSource {
    /// `{ path = "../local" }` — pacote local (mantém o comportamento antigo).
    Path(String),
    /// `{ git = "…", tag = "vX.Y.Z" }` — pin por tag (resolve à mais alta compatível).
    Git { url: String, reference: GitRef },
}

/// A referência git pedida: tag, rev (sha) ou nenhuma (= `latest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRef {
    /// `tag = "vX.Y.Z"` (constraint semver: exacta/caret/latest).
    Tag(String),
    /// `rev = "<sha>"` — commit exacto (full ou short).
    Rev(String),
    /// nem tag nem rev → a tag semver mais alta.
    Latest,
}

/// Uma dependência: o seu nome (a chave) + a origem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub name: String,
    pub source: DepSource,
}

/// O manifesto `Ayize.toml` parseado.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    /// `edition = "2026"` (AEP-0038): validada no parse; `None` = a mais antiga suportada.
    #[allow(dead_code)] // lida por `read_edition`, que não precisa do manifesto inteiro.
    pub edition: Option<String>,
    // Metadados do pacote: parseados e validados, mas ainda não consumidos por todos
    // os comandos (ex.: `doc`/`publish` usarão description/authors no futuro).
    #[allow(dead_code)]
    pub license: Option<String>,
    #[allow(dead_code)]
    pub description: Option<String>,
    #[allow(dead_code)]
    pub authors: Vec<String>,
    /// `entry = "..."` (binário) — `None` numa biblioteca.
    pub entry: Option<String>,
    /// `lib = "..."` (biblioteca) — `None` num binário.
    pub lib: Option<String>,
    pub dependencies: Vec<Dependency>,
    /// `[workspace] members` (vazio se não houver workspace).
    #[allow(dead_code)]
    pub workspace_members: Vec<String>,
}

impl Manifest {
    /// Parseia o conteúdo de um `Ayize.toml`. Erro legível (inglês) se mal-formado.
    pub fn parse(content: &str) -> Result<Manifest, String> {
        let root = ayize_stdlib::toml::parse(content)
            .map_err(|e| format!("invalid Ayize.toml: {e}"))?;

        let pkg = root
            .get("package")
            .ok_or_else(|| "invalid Ayize.toml: missing [package] section".to_string())?;

        let name = str_field(pkg, "name")
            .ok_or_else(|| "invalid Ayize.toml: [package] is missing `name`".to_string())?;
        let version = str_field(pkg, "version").unwrap_or_else(|| "0.0.0".to_string());

        let entry = str_field(pkg, "entry");
        let lib = str_field(pkg, "lib");
        let edition = str_field(pkg, "edition");
        if let Some(e) = &edition {
            ayize_sema::edition::Edition::parse(e).map_err(|m| format!("invalid Ayize.toml: {m}"))?;
        }

        let authors = match pkg.get("authors") {
            Some(Json::Array(items)) => items
                .iter()
                .filter_map(|j| match j {
                    Json::Str(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };

        let dependencies = match root.get("dependencies") {
            Some(Json::Object(pairs)) => {
                let mut deps = Vec::new();
                for (name, val) in pairs {
                    deps.push(parse_dep(name, val)?);
                }
                deps
            }
            _ => Vec::new(),
        };

        let workspace_members = match root.get("workspace").and_then(|w| w.get("members")) {
            Some(Json::Array(items)) => items
                .iter()
                .filter_map(|j| match j {
                    Json::Str(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };

        Ok(Manifest {
            name,
            version,
            edition,
            license: str_field(pkg, "license"),
            description: str_field(pkg, "description"),
            authors,
            entry,
            lib,
            dependencies,
            workspace_members,
        })
    }

    /// Lê o manifesto de um ficheiro no disco.
    pub fn load(path: &std::path::Path) -> Result<Manifest, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        Manifest::parse(&content)
    }

    /// O ficheiro de entrada do pacote (entry para binário, lib para biblioteca).
    /// O default de um binário é `src/main.az`.
    pub fn entry_file(&self) -> String {
        if let Some(e) = &self.entry {
            return e.clone();
        }
        if let Some(l) = &self.lib {
            return l.clone();
        }
        "src/main.az".to_string()
    }

    /// `true` se é uma biblioteca (tem `lib`, não `entry`).
    #[allow(dead_code)] // usado em testes; útil para futuros comandos.
    pub fn is_lib(&self) -> bool {
        self.lib.is_some() && self.entry.is_none()
    }
}

/// A edição declarada num `Ayize.toml` (AEP-0038), sem exigir o resto do manifesto.
/// `Ok(None)`: sem campo, ou um manifesto ilegível — os outros comandos já reportam isso, e a
/// edição não deve partir um `ayize run x.az` que antes corria. `Err`: uma edição desconhecida.
pub fn read_edition(path: &std::path::Path) -> Result<Option<ayize_sema::edition::Edition>, String> {
    let Ok(content) = std::fs::read_to_string(path) else { return Ok(None) };
    let Ok(root) = ayize_stdlib::toml::parse(&content) else { return Ok(None) };
    match root.get("package").and_then(|p| str_field(p, "edition")) {
        None => Ok(None),
        Some(e) => ayize_sema::edition::Edition::parse(&e)
            .map(Some)
            .map_err(|m| format!("{}: {m}", path.display())),
    }
}

fn str_field(obj: &Json, key: &str) -> Option<String> {
    match obj.get(key) {
        Some(Json::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

/// Parseia uma entrada de `[dependencies]`. Tem de ser uma tabela inline com
/// `path`, ou `git` (+ opcional `tag`/`rev`).
fn parse_dep(name: &str, val: &Json) -> Result<Dependency, String> {
    let obj = match val {
        Json::Object(_) => val,
        _ => {
            return Err(format!(
                "invalid Ayize.toml: dependency `{name}` must be a table \
                 (e.g. {{ git = \"…\", tag = \"v1.0.0\" }} or {{ path = \"…\" }})"
            ))
        }
    };

    if let Some(Json::Str(path)) = obj.get("path") {
        return Ok(Dependency { name: name.to_string(), source: DepSource::Path(path.clone()) });
    }

    if let Some(Json::Str(url)) = obj.get("git") {
        let reference = match (str_field(obj, "tag"), str_field(obj, "rev")) {
            (Some(_), Some(_)) => {
                return Err(format!(
                    "invalid Ayize.toml: dependency `{name}` has both `tag` and `rev` \
                     (pick one)"
                ))
            }
            (Some(tag), None) => GitRef::Tag(tag),
            (None, Some(rev)) => GitRef::Rev(rev),
            (None, None) => GitRef::Latest,
        };
        return Ok(Dependency {
            name: name.to_string(),
            source: DepSource::Git { url: url.clone(), reference },
        });
    }

    Err(format!(
        "invalid Ayize.toml: dependency `{name}` must specify either `path` or `git`"
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn edition_desconhecida_e_erro() {
        let base = "[package]\nname = \"x\"\n";
        assert!(Manifest::parse(&format!("{base}edition = \"2026\"\n")).is_ok());
        assert_eq!(Manifest::parse(base).unwrap().edition, None);
        let e = Manifest::parse(&format!("{base}edition = \"2099\"\n")).unwrap_err();
        assert!(e.contains("unknown edition `2099`") && e.contains("supported: 2026"), "{e}");
    }

    use super::*;

    #[test]
    fn parse_binario_com_deps() {
        let m = Manifest::parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nentry = \"src/main.az\"\n\n\
             [dependencies]\n\
             greet = { git = \"file:///tmp/greet\", tag = \"v1.0.0\" }\n\
             local = { path = \"../local\" }\n",
        )
        .unwrap();
        assert_eq!(m.name, "app");
        assert_eq!(m.version, "0.1.0");
        assert_eq!(m.entry.as_deref(), Some("src/main.az"));
        assert!(!m.is_lib());
        assert_eq!(m.dependencies.len(), 2);
        let greet = m.dependencies.iter().find(|d| d.name == "greet").unwrap();
        assert_eq!(
            greet.source,
            DepSource::Git {
                url: "file:///tmp/greet".to_string(),
                reference: GitRef::Tag("v1.0.0".to_string())
            }
        );
        let local = m.dependencies.iter().find(|d| d.name == "local").unwrap();
        assert_eq!(local.source, DepSource::Path("../local".to_string()));
    }

    #[test]
    fn parse_biblioteca() {
        let m = Manifest::parse("[package]\nname = \"greet\"\nversion = \"1.0.0\"\nlib = \"src/greet.az\"\n").unwrap();
        assert!(m.is_lib());
        assert_eq!(m.entry_file(), "src/greet.az");
    }

    #[test]
    fn dep_git_por_rev() {
        let m = Manifest::parse(
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n\
             [dependencies]\nx = { git = \"file:///tmp/x\", rev = \"abc123\" }\n",
        )
        .unwrap();
        match &m.dependencies[0].source {
            DepSource::Git { reference, .. } => assert_eq!(*reference, GitRef::Rev("abc123".to_string())),
            other => panic!("esperava git rev, veio {other:?}"),
        }
    }

    #[test]
    fn dep_invalida_e_erro() {
        let err = Manifest::parse(
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n\
             [dependencies]\nx = { foo = \"bar\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("must specify either `path` or `git`"), "veio: {err}");
    }

    #[test]
    fn workspace_members() {
        let m = Manifest::parse(
            "[package]\nname = \"root\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n\
             [workspace]\nmembers = [\"a\", \"b\"]\n",
        )
        .unwrap();
        assert_eq!(m.workspace_members, vec!["a", "b"]);
    }
}
