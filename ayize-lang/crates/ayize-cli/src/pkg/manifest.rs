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
//! ayize = "0.55.0"             # opcional: a versão mínima da toolchain
//! license = "MIT"              # opcional
//! description = "…"            # opcional
//! authors = ["…"]              # opcional
//!
//! [dependencies]
//! a = { git = "https://…", tag = "v1.2.0" }
//! b = { git = "https://…", rev = "<sha>" }
//! c = { path = "../local" }
//!
//! [ffi]                        # bibliotecas nativas (AEP-0037)
//! allow = ["z"]                # o que este programa pode carregar (só conta no projecto que se corre)
//! needs = ["rdkafka"]          # o que este pacote pede a quem o usa
//!
//! [tool.x]                     # livre, para ferramentas externas: o ayize não a lê
//!
//! [workspace]
//! members = ["pkgA", "pkgB"]   # ainda NÃO implementado: emite W0023 (LE-011)
//! ```

use super::semver::Version;
use ayize_stdlib::json::Json;

/// A origem de uma dependência declarada no manifesto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepSource {
    /// `{ path = "../local" }` — pacote local (mantém o comportamento antigo).
    Path(String),
    /// `{ git = "…", tag = "vX.Y.Z" }` ou `{ git = "…", rev = "<sha>" }`.
    Git { url: String, reference: GitRef },
}

/// A referência git pedida.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRef {
    /// `tag = "vX.Y.Z"`: esta versão ou superior compatível (MVS, AEP-0067).
    Tag { text: String, version: Version },
    /// `rev = "<sha>"` — commit exacto (full ou short).
    Rev(String),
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
    /// `ayize = "0.55.0"`: a versão mínima da toolchain (AEP-0068).
    pub ayize: Option<Version>,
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
    /// `true` se o manifesto tem uma secção `[workspace]`. Os workspaces ainda NÃO estão
    /// implementados: a secção é lida e não faz nada, por isso emite-se W0023 (LE-011).
    pub has_workspace: bool,
    /// `[ffi] allow`: só vale no manifesto do projecto que se corre. Numa dependência é ignorado.
    pub ffi_allow: Vec<String>,
    /// `[ffi] needs`: o que o pacote pede. Nunca autoriza.
    pub ffi_needs: Vec<String>,
}

/// W0023 (LE-011, ponto 4): `[workspace]` é lido e ignorado. Era uma promessa silenciosa;
/// pela política do LE-015 passa a aviso nesta release e a erro na seguinte, até os
/// workspaces existirem.
pub const W0023_WORKSPACE: &str = "[W0023] warning: `[workspace]` in Ayize.toml is ignored: \
workspaces are not implemented yet (members are not built, resolved or locked together)\n  \
hint: remove the `[workspace]` section and build each member from its own directory; \
this warning becomes an error in the next release";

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

        let ayize = match pkg.get("ayize") {
            None => None,
            Some(Json::Str(s)) if Version::parse(s).is_some() => Version::parse(s),
            Some(_) => {
                return Err("invalid Ayize.toml: `ayize` is the minimum toolchain version: write `ayize = \"0.55.0\"`".to_string())
            }
        };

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

        let has_workspace = root.get("workspace").is_some();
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

        let (ffi_allow, ffi_needs) = parse_ffi(root.get("ffi"))?;

        Ok(Manifest {
            name,
            version,
            edition,
            ayize,
            license: str_field(pkg, "license"),
            description: str_field(pkg, "description"),
            authors,
            entry,
            lib,
            dependencies,
            workspace_members,
            has_workspace,
            ffi_allow,
            ffi_needs,
        })
    }

    /// Avisos do manifesto, já formatados como os diagnósticos da CLI.
    pub fn warnings(&self) -> Vec<&'static str> {
        let mut w = Vec::new();
        if self.has_workspace {
            w.push(W0023_WORKSPACE);
        }
        w
    }

    /// O manifesto do PROJECTO onde se trabalha: além do [`parse`](Self::parse), recusa o que numa
    /// dependência se ignora (chaves desconhecidas, nomes que não se podem usar) e uma toolchain mais
    /// antiga do que a pedida (AEP-0068 §1).
    pub fn parse_project(content: &str) -> Result<Manifest, String> {
        // a versão primeiro: um manifesto mais novo pode ter chaves que este ayize não conhece.
        let root = ayize_stdlib::toml::parse(content).map_err(|e| format!("invalid Ayize.toml: {e}"))?;
        if let Some(v) = root.get("package").and_then(|p| str_field(p, "ayize")).and_then(|v| Version::parse(&v)) {
            check_toolchain("this project", &v, "update ayize")?;
        }
        check_keys(&root)?;
        let m = Manifest::parse(content)?;
        check_name(&m.name, m.is_lib()).map_err(|e| format!("invalid Ayize.toml: {e}"))?;
        Ok(m)
    }

    /// [`parse_project`](Self::parse_project) de um ficheiro no disco.
    pub fn load_project(path: &std::path::Path) -> Result<Manifest, String> {
        let content = std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
        Manifest::parse_project(&content)?;
        Manifest::load(path)
    }

    /// Lê o manifesto de um ficheiro no disco.
    pub fn load(path: &std::path::Path) -> Result<Manifest, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let m = Manifest::parse(&content)?;
        // O mesmo manifesto é lido várias vezes por comando (resolução, build, run): avisa
        // uma só vez por ficheiro e por processo.
        static WARNED: std::sync::Mutex<Vec<std::path::PathBuf>> =
            std::sync::Mutex::new(Vec::new());
        let ws = m.warnings();
        if !ws.is_empty() {
            let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            if let Ok(mut seen) = WARNED.lock() {
                if !seen.contains(&key) {
                    seen.push(key);
                    for w in ws {
                        eprintln!("{}: {w}", path.display());
                    }
                }
            }
        }
        Ok(m)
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

/// Recusa correr com uma toolchain mais antiga do que a que `who` pede.
pub fn check_toolchain(who: &str, min: &Version, hint: &str) -> Result<(), String> {
    let this = env!("CARGO_PKG_VERSION");
    match Version::parse(this) {
        Some(v) if v < *min => Err(format!("{who} requires ayize {min} or newer (this is {this})\n  hint: {hint}")),
        _ => Ok(()),
    }
}

/// As chaves de cada secção. `[tool]` é livre; `[ffi]` e os valores têm a sua própria validação.
fn check_keys(root: &Json) -> Result<(), String> {
    const ROOT: &[&str] = &["package", "dependencies", "workspace", "ffi", "tool"];
    const PACKAGE: &[&str] =
        &["name", "version", "edition", "ayize", "entry", "lib", "license", "description", "authors"];
    let check = |obj: Option<&Json>, known: &[&str], place: &str| -> Result<(), String> {
        let Some(Json::Object(pairs)) = obj else { return Ok(()) };
        for (k, _) in pairs {
            if !known.contains(&k.as_str()) {
                let hint = match ayize_parser::similar::closest(k, known.iter().copied()) {
                    Some(c) => format!("did you mean `{c}`?"),
                    None => format!("the keys here are {}; external tools use [tool.<name>]", known.join(", ")),
                };
                return Err(format!("invalid Ayize.toml: unknown key `{k}`{place}\n  hint: {hint}"));
            }
        }
        Ok(())
    };
    check(Some(root), ROOT, "")?;
    check(root.get("package"), PACKAGE, " in [package]")?;
    check(root.get("workspace"), &["members"], " in [workspace]")?;
    if let Some(Json::Object(deps)) = root.get("dependencies") {
        for (name, dep) in deps {
            check(Some(dep), &["path", "git", "tag", "rev"], &format!(" in dependency `{name}`"))?;
        }
    }
    Ok(())
}

/// O nome de uma biblioteca é o que se escreve no `import`, por isso é um identificador. O de um programa
/// é o nome do executável: letras, algarismos, `_` e `-`.
pub fn check_name(name: &str, lib: bool) -> Result<(), String> {
    if lib {
        let ident = |c: char| c.is_alphanumeric() || c == '_';
        // o parser decide: uma palavra reservada também não se importa.
        let importable = name.chars().all(ident)
            && ayize_lexer::tokenize(&format!("import {name}\n"))
                .ok()
                .and_then(|t| ayize_parser::Parser::new(t).parse_program().ok())
                .is_some_and(|p| p.imports.len() == 1 && p.imports[0].module == name);
        if importable {
            return Ok(());
        }
        return Err(format!("`{name}` cannot be imported: a library name is an identifier"));
    }
    let ok = !name.is_empty() && !name.starts_with('-') && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    if ok { Ok(()) } else { Err(format!("`{name}` is not a package name: use letters, digits, `_` and `-`")) }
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

/// O `[ffi] allow` de um `Ayize.toml`, sem exigir o resto do manifesto (como [`read_edition`]): um
/// ilegível não autoriza nada, e não deve partir um `ayize run x.az` que não usa o FFI. `Err`: um
/// `[ffi]` mal escrito.
pub fn read_ffi_allow(path: &std::path::Path) -> Result<Vec<String>, String> {
    let Ok(content) = std::fs::read_to_string(path) else { return Ok(Vec::new()) };
    let Ok(root) = ayize_stdlib::toml::parse(&content) else { return Ok(Vec::new()) };
    parse_ffi(root.get("ffi")).map(|(allow, _)| allow).map_err(|m| format!("{}: {m}", path.display()))
}

/// `[ffi]`: `(allow, needs)`. Estrito, ao contrário de outras secções: um erro de escrita numa lista de
/// autorizações não pode passar em silêncio.
fn parse_ffi(sec: Option<&Json>) -> Result<(Vec<String>, Vec<String>), String> {
    let Some(sec) = sec else { return Ok(Default::default()) };
    let Json::Object(pairs) = sec else {
        return Err("invalid Ayize.toml: `ffi` must be a section: [ffi]".to_string());
    };
    let (mut allow, mut needs) = (Vec::new(), Vec::new());
    for (k, v) in pairs {
        let out = match k.as_str() {
            "allow" => &mut allow,
            "needs" => &mut needs,
            _ => return Err(format!("invalid Ayize.toml: unknown key `{k}` in [ffi] (expected `allow` or `needs`)")),
        };
        let bad = || format!("invalid Ayize.toml: [ffi] `{k}` must be a list of library names, e.g. {k} = [\"z\"]");
        let Json::Array(items) = v else { return Err(bad()) };
        for it in items {
            let Json::Str(s) = it else { return Err(bad()) };
            ayize_ffi::policy::check_entry(s).map_err(|e| format!("invalid Ayize.toml: [ffi] {k}: {e}"))?;
            out.push(s.clone());
        }
    }
    Ok((allow, needs))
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
            (Some(text), None) => GitRef::Tag { version: parse_min_version(name, &text)?, text },
            (None, Some(rev)) => GitRef::Rev(rev),
            (None, None) => {
                return Err(format!(
                    "invalid Ayize.toml: dependency `{name}` needs a `tag` or a `rev`\n  \
                     hint: `ayize add {name} --git {url}` finds the newest version and writes it"
                ))
            }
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

/// A versão mínima de uma dependência. Os operadores de outros gestores recebem a forma a escrever.
fn parse_min_version(name: &str, text: &str) -> Result<Version, String> {
    if let Some(v) = Version::parse(text) {
        return Ok(v);
    }
    let bare = text.trim_start_matches(['^', '=', '~', '>', ' ']);
    let hint = if text.starts_with('=') && Version::parse(bare).is_some() {
        "a `tag` is a minimum version; to pin one exact commit, use `rev = \"<sha>\"`".to_string()
    } else if let Some(v) = Version::parse(bare) {
        format!("a `tag` is already a minimum version: write `tag = \"v{v}\"`")
    } else {
        "write the minimum version, e.g. `tag = \"v1.2.0\"`; `ayize update` raises it".to_string()
    };
    Err(format!("invalid Ayize.toml: dependency `{name}`: `{text}` is not a version\n  hint: {hint}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn so_ha_versoes_minimas() {
        let man = |dep: &str| Manifest::parse(&format!("[package]\nname = \"x\"\n[dependencies]\nc = {{ git = \"file:///c\"{dep} }}\n"));
        assert!(man(", tag = \"v1.2.0\"").is_ok());
        assert!(man(", tag = \"^1.2.0\"").unwrap_err().contains("write `tag = \"v1.2.0\"`"));
        assert!(man(", tag = \"=1.2.0\"").unwrap_err().contains("use `rev = "));
        for t in ["latest", "*"] {
            assert!(man(&format!(", tag = \"{t}\"")).unwrap_err().contains("is not a version"), "{t}");
        }
        assert!(man("").unwrap_err().contains("needs a `tag` or a `rev`"));
    }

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
                reference: GitRef::Tag { text: "v1.0.0".to_string(), version: Version::parse("1.0.0").unwrap() }
            }
        );
        let local = m.dependencies.iter().find(|d| d.name == "local").unwrap();
        assert_eq!(local.source, DepSource::Path("../local".to_string()));
    }

    #[test]
    fn ffi_e_estrito() {
        let base = "[package]\nname = \"x\"\n";
        let m = Manifest::parse(&format!("{base}[ffi]\nallow = [\"z\", \"./a.so\"]\nneeds = [\"k\"]\n")).unwrap();
        assert_eq!((m.ffi_allow, m.ffi_needs), (vec!["z".to_string(), "./a.so".into()], vec!["k".to_string()]));
        assert!(Manifest::parse(base).unwrap().ffi_allow.is_empty());
        for mau in ["alow = [\"z\"]", "allow = \"z\"", "allow = true", "allow = [1]", "allow = [\"*\"]", "allow = [\"\"]"] {
            assert!(Manifest::parse(&format!("{base}[ffi]\n{mau}\n")).is_err(), "{mau}");
        }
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
        // LE-011: a secção é lida mas não implementada — tem de avisar, nunca calar.
        assert!(m.has_workspace);
        assert_eq!(m.warnings(), vec![W0023_WORKSPACE]);
        assert!(W0023_WORKSPACE.starts_with("[W0023] warning:"));
    }

    #[test]
    fn sem_workspace_sem_aviso() {
        let m = Manifest::parse("[package]\nname = \"x\"\nentry = \"m.az\"\n").unwrap();
        assert!(!m.has_workspace);
        assert!(m.warnings().is_empty());
    }

    #[test]
    fn workspace_vazio_tambem_avisa() {
        let m = Manifest::parse("[package]\nname = \"x\"\nentry = \"m.az\"\n\n[workspace]\n").unwrap();
        assert!(m.has_workspace);
        assert_eq!(m.warnings().len(), 1);
    }
}
