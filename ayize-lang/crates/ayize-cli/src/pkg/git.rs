//! Fetch + cache de dependências git, via o binário `git` (std::process — como o Go).
//!
//! Modelo content-addressed (Go-style, reprodutível): cada commit resolvido é
//! materializado UMA vez em `~/.ayize/cache/git/<host>/<path>/<sha>/`, imutável.
//! Resolver a mesma tag/rev devolve sempre o mesmo SHA → o `Ayize.lock` é estável.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::semver::{Constraint, Version};

/// O diretório `~/.ayize` (raiz da cache e dos binários instalados).
pub fn ayize_home() -> Result<PathBuf, String> {
    if let Ok(h) = std::env::var("AYIZE_HOME") {
        return Ok(PathBuf::from(h));
    }
    let home = std::env::var("HOME").map_err(|_| {
        "cannot locate home directory (set HOME or AYIZE_HOME)".to_string()
    })?;
    Ok(PathBuf::from(home).join(".ayize"))
}

/// A raiz da cache git: `~/.ayize/cache/git`.
pub fn git_cache_root() -> Result<PathBuf, String> {
    Ok(ayize_home()?.join("cache").join("git"))
}

/// Verifica que o binário `git` existe. Erro limpo (inglês) se faltar.
pub fn require_git() -> Result<(), String> {
    Command::new("git")
        .arg("--version")
        .output()
        .map_err(|_| {
            "the `git` command is required for git dependencies but was not found in PATH \
             (install git and try again)"
                .to_string()
        })
        .map(|_| ())
}

/// Um `git` endurecido para dados não-confiáveis: URLs e refs vêm do `Ayize.toml` de
/// QUALQUER dependência (incluindo transitivas) e as tags vêm do remoto. Desliga os
/// transportes que executam comandos (`ext::`, `fd::`) e o prompt de credenciais.
fn git() -> Command {
    let mut c = Command::new("git");
    c.args(["-c", "protocol.ext.allow=never", "-c", "protocol.fd.allow=never"])
        .env("GIT_TERMINAL_PROMPT", "0");
    c
}

/// Valida um URL de dependência git ANTES de o passar ao `git`. Um valor começado por
/// `-` seria lido como opção (`--upload-pack=<cmd>` → execução de comandos), e um
/// segmento `..` faria a cache escrever fora de `~/.ayize/cache`. Só aceitamos
/// `https://`, `http://`, `ssh://`, `git://`, `file://` ou a forma scp `user@host:path`.
pub fn validate_url(url: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("invalid git dependency URL `{url}`: {why}"));
    if url.is_empty() {
        return bad("empty");
    }
    if url.starts_with('-') {
        return bad("must not start with `-` (it would be read as a git option)");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return bad("contains whitespace or control characters");
    }
    let rest = ["https://", "http://", "ssh://", "git://", "file://"]
        .iter()
        .find_map(|p| url.strip_prefix(p));
    let path = match rest {
        Some(r) => r,
        None => {
            // forma scp `[user@]host:path` — o host não pode ter `/` nem começar por `-`.
            match url.split_once(':') {
                Some((host, path))
                    if !host.is_empty()
                        && !host.contains('/')
                        && !host.starts_with('-')
                        && !path.starts_with(':') =>
                {
                    path
                }
                _ => return bad("expected https://, http://, ssh://, git://, file:// or user@host:path"),
            }
        }
    };
    if path.split(['/', '\\']).any(|seg| seg == "..") {
        return bad("must not contain `..` path segments");
    }
    Ok(())
}

/// Valida uma ref (tag, rev, branch) — vinda do manifesto ou do remoto — antes de a
/// passar ao `git checkout`. Recusa valores que o git leria como opções.
pub fn validate_ref(r: &str) -> Result<(), String> {
    let ok = !r.is_empty()
        && r.len() <= 255
        && !r.starts_with('-')
        && !r.contains("..")
        && r.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/+-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(format!("invalid git ref `{r}` (allowed: letters, digits, `._/+-`; must not start with `-`)"))
    }
}

/// Deriva um caminho de cache estável a partir de um URL git (`<host>/<path>`).
/// Ex.: `https://github.com/u/r.git` → `github.com/u/r`. URLs `file://` mapeiam
/// para `local/<caminho-sanitizado>`. Determinístico.
fn url_to_subpath(url: &str) -> String {
    let mut s = url;
    for prefix in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            let cleaned = s.trim_end_matches('/').trim_end_matches(".git");
            return cleaned.replace(':', "_");
        }
    }
    if let Some(rest) = url.strip_prefix("file://") {
        let cleaned = rest.trim_end_matches('/').trim_end_matches(".git");
        let san: String = cleaned
            .chars()
            .map(|c| if c == '/' { '/' } else if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
            .collect();
        return format!("local/{}", san.trim_start_matches('/'));
    }
    // scp-style git@host:path ou outro — sanitiza por segurança.
    url.replace([':', '@'], "_").trim_end_matches(".git").to_string()
}

/// O resultado de resolver uma dependência git: o SHA exacto e o caminho na cache
/// onde a árvore está materializada.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub sha: String,
    pub path: PathBuf,
    /// O nome de tag concreto escolhido (ex.: `v1.1.0` quando a constraint era
    /// `^1.0.0`). `None` se a resolução foi por rev directo.
    pub tag: Option<String>,
}

/// Lista as tags do repositório remoto, parseadas como versões semver (com o nome
/// original da tag preservado, para o checkout). Tags não-semver são ignoradas.
fn list_semver_tags(url: &str) -> Result<Vec<(String, Version)>, String> {
    validate_url(url)?;
    let out = git()
        .args(["ls-remote", "--tags", "--", url])
        .output()
        .map_err(|e| format!("git ls-remote failed for `{url}`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-remote failed for `{url}`: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut tags = Vec::new();
    for line in text.lines() {
        // formato: "<sha>\trefs/tags/<tag>" (ignoramos os "^{}" desreferenciados)
        let Some((_, refname)) = line.split_once('\t') else { continue };
        let Some(tag) = refname.strip_prefix("refs/tags/") else { continue };
        if tag.ends_with("^{}") || validate_ref(tag).is_err() {
            continue; // tags do remoto são não-confiáveis: ignora as que o git leria como opção
        }
        if let Some(v) = Version::parse(tag) {
            tags.push((tag.to_string(), v));
        }
    }
    Ok(tags)
}

/// Resolve uma constraint de tag para o nome de tag git concreto (a mais alta que
/// satisfaz). Erro legível se nenhuma tag servir.
pub fn resolve_tag(url: &str, constraint: &Constraint) -> Result<String, String> {
    let tags = list_semver_tags(url)?;
    if tags.is_empty() {
        return Err(format!("`{url}` has no semver tags to select from"));
    }
    let versions: Vec<Version> = tags.iter().map(|(_, v)| *v).collect();
    let chosen = constraint.select(&versions).ok_or_else(|| {
        let avail: Vec<String> = tags.iter().map(|(t, _)| t.clone()).collect();
        format!(
            "no tag of `{url}` satisfies the requested version (available: {})",
            avail.join(", ")
        )
    })?;
    // devolve o NOME de tag original correspondente à versão escolhida (a mais alta
    // — ordenação estável).
    let name = tags
        .iter()
        .filter(|(_, v)| v == chosen)
        .map(|(t, _)| t.clone())
        .max() // determinístico se houver "v1.0" e "v1.0.0"
        .unwrap();
    Ok(name)
}

/// Garante que o commit `sha_or_ref` do repo `url` está materializado na cache;
/// devolve o SHA exacto + o caminho. Idempotente: se já existir (pelo SHA), não
/// volta a clonar.
pub fn ensure_checkout(url: &str, sha_or_ref: &str) -> Result<Resolved, String> {
    validate_url(url)?;
    validate_ref(sha_or_ref)?;
    require_git()?;
    let root = git_cache_root()?;
    let repo_dir = root.join(url_to_subpath(url));

    // Se `sha_or_ref` já parece um SHA completo e a árvore existe, reutiliza-a.
    if is_full_sha(sha_or_ref) {
        let dest = repo_dir.join(sha_or_ref);
        if dest.join(".git_ok").is_file() {
            return Ok(Resolved { sha: sha_or_ref.to_string(), path: dest, tag: None });
        }
    }

    // Clona (uma vez) para um "bare-ish" working repo partilhado por este URL, e dele
    // faz checkout do ref num diretório por-SHA. Para simplicidade e robustez,
    // clonamos um working tree numa staging e resolvemos o SHA aí.
    let staging = repo_dir.join("_staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&repo_dir)
        .map_err(|e| format!("could not create cache dir {}: {e}", repo_dir.display()))?;

    let clone = git()
        .args(["clone", "--quiet", "--", url])
        .arg(&staging)
        .output()
        .map_err(|e| format!("git clone failed for `{url}`: {e}"))?;
    if !clone.status.success() {
        return Err(format!(
            "git clone failed for `{url}`: {}",
            String::from_utf8_lossy(&clone.stderr).trim()
        ));
    }

    let co = git()
        .args(["-C"])
        .arg(&staging)
        .args(["checkout", "--quiet", sha_or_ref, "--"])
        .output()
        .map_err(|e| format!("git checkout `{sha_or_ref}` failed: {e}"))?;
    if !co.status.success() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "git checkout `{sha_or_ref}` failed in `{url}`: {}",
            String::from_utf8_lossy(&co.stderr).trim()
        ));
    }

    // SHA exacto agora.
    let rev = git()
        .args(["-C"])
        .arg(&staging)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("git rev-parse failed: {e}"))?;
    let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    if sha.is_empty() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("could not resolve commit SHA for `{url}`@`{sha_or_ref}`"));
    }

    let dest = repo_dir.join(&sha);
    if dest.join(".git_ok").is_file() {
        // já existia (corrida ou re-resolução) — descarta a staging.
        let _ = std::fs::remove_dir_all(&staging);
        return Ok(Resolved { sha, path: dest, tag: None });
    }
    // remove o histórico git (não é preciso na cache imutável) e promove a staging.
    let _ = std::fs::remove_dir_all(staging.join(".git"));
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&staging, &dest)
        .map_err(|e| format!("could not finalize cache entry {}: {e}", dest.display()))?;
    // marca como completa.
    std::fs::write(dest.join(".git_ok"), &sha)
        .map_err(|e| format!("could not write cache marker: {e}"))?;

    Ok(Resolved { sha, path: dest, tag: None })
}

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `true` se `dir` é um repositório git (tem `.git`).
pub fn is_git_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// O que está por submeter em `dir` (o `git status --porcelain`); vazio se nada.
pub fn uncommitted(dir: &Path) -> Result<String, String> {
    let out = git()
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain", "--", "."])
        .output()
        .map_err(|e| format!("git status failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("git status failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Cria uma tag anotada `tag` no repositório em `dir`.
pub fn create_annotated_tag(dir: &Path, tag: &str, message: &str) -> Result<(), String> {
    let out = Command::new("git")
        .args(["-C"])
        .arg(dir)
        .args(["tag", "-a", tag, "-m", message])
        .output()
        .map_err(|e| format!("git tag failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("git tag `{tag}` failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// `true` se o repositório em `dir` tem um remote configurado.
pub fn has_remote(dir: &Path) -> bool {
    Command::new("git")
        .args(["-C"])
        .arg(dir)
        .args(["remote"])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

/// Faz `git push --tags`.
pub fn push_tags(dir: &Path) -> Result<(), String> {
    let out = Command::new("git")
        .args(["-C"])
        .arg(dir)
        .args(["push", "--tags"])
        .output()
        .map_err(|e| format!("git push failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("git push --tags failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_para_subpath_estavel() {
        assert_eq!(url_to_subpath("https://github.com/u/r.git"), "github.com/u/r");
        assert_eq!(url_to_subpath("https://github.com/u/r"), "github.com/u/r");
        assert!(url_to_subpath("file:///tmp/greet").starts_with("local/"));
    }

    #[test]
    fn url_recusa_opcoes_e_travessia() {
        // regressão (auditoria 2026-12): um URL de dep transitiva `--upload-pack=<cmd>`
        // executava o comando no `git ls-remote`.
        assert!(validate_url("--upload-pack=touch /tmp/x;").is_err());
        assert!(validate_url("-uevil").is_err());
        assert!(validate_url("ext::sh -c touch% /tmp/x").is_err());
        assert!(validate_url("https://h/a/../../../tmp").is_err());
        assert!(validate_url("https://h/a\nb").is_err()); // carácter de controlo
        assert!(validate_url("../local/repo").is_err());
        assert!(validate_url("https://github.com/u/r.git").is_ok());
        assert!(validate_url("file:///tmp/greet").is_ok());
        assert!(validate_url("git@github.com:u/r.git").is_ok());
        assert!(validate_url("ssh://git@h/u/r").is_ok());
    }

    #[test]
    fn ref_recusa_opcoes() {
        assert!(validate_ref("--orphan=x").is_err());
        assert!(validate_ref("-b").is_err());
        assert!(validate_ref("v1..2").is_err());
        assert!(validate_ref("v1.2.0").is_ok());
        assert!(validate_ref("0123456789abcdef0123456789abcdef01234567").is_ok());
        assert!(validate_ref("release/1.x").is_ok());
    }

    #[test]
    fn dep_transitiva_maliciosa_nao_executa_comando() {
        // `ensure_checkout`/`resolve_tag` recusam ANTES de lançar o git.
        let marker = std::env::temp_dir().join(format!("ayize-pwn-{}", std::process::id()));
        let url = format!("--upload-pack=touch {};", marker.display());
        assert!(resolve_tag(&url, &Constraint::Latest).is_err());
        assert!(ensure_checkout(&url, "v1.0.0").is_err());
        assert!(ensure_checkout("https://h/r", "--orphan=x").is_err());
        assert!(!marker.exists(), "o comando injectado correu");
    }

    #[test]
    fn full_sha_detecta() {
        assert!(is_full_sha("0123456789abcdef0123456789abcdef01234567"));
        assert!(!is_full_sha("abc123"));
        assert!(!is_full_sha("0123456789abcdef0123456789abcdef0123456g"));
    }
}
