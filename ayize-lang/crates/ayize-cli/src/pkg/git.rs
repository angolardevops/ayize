//! Fetch + cache de dependências git, via o binário `git` (std::process — como o Go).
//!
//! Modelo content-addressed (Go-style, reprodutível): cada commit resolvido é
//! materializado UMA vez em `~/.ayize/cache/git/<host>/<path>/<sha>/`, imutável.
//! Resolver a mesma tag/rev devolve sempre o mesmo SHA → o `Ayize.lock` é estável.
//!
//! Cada URL tem um só espelho (`_repo.git`), de onde saem todos os commits: o MVS lê o manifesto
//! de várias versões do mesmo pacote, e um clone por versão repetiria o download.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use super::semver::Version;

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

static OFFLINE: AtomicBool = AtomicBool::new(false);

/// O erro de quando, com `--offline`, falta um commit ou uma tag na cache. Quem conhece o nome da
/// dependência troca-o por uma mensagem completa.
pub const NOT_CACHED: &str = "not in the cache, and --offline does not use the network";

/// `--offline`: daqui em diante, o processo só usa o que já está na cache. Vale para todo o processo, e
/// verifica-se no único sítio que fala com um remoto (`refresh`), para nenhum caminho escapar.
pub fn set_offline(on: bool) {
    OFFLINE.store(on, Ordering::Relaxed);
}

pub fn offline() -> bool {
    OFFLINE.load(Ordering::Relaxed)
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

/// Um URL sem o que não o distingue (`/` e `.git` finais): a identidade de um pacote git.
pub fn normalize_url(url: &str) -> &str {
    let u = url.trim_end_matches('/');
    u.strip_suffix(".git").unwrap_or(u)
}

/// O resultado de resolver uma dependência git: o SHA exacto e o caminho na cache
/// onde a árvore está materializada.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub sha: String,
    pub path: PathBuf,
}

fn run_git(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("{what} failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("{what} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn repo_dir(url: &str) -> Result<PathBuf, String> {
    Ok(git_cache_root()?.join(url_to_subpath(url)))
}

/// Traz os ramos e as tags do remoto para o espelho local, uma vez por processo e por URL. As tags
/// são forçadas: o espelho mostra sempre o estado do remoto, e é o lock que apanha uma tag movida. Com
/// `--offline`, o espelho fica como está.
fn refresh(url: &str) -> Result<PathBuf, String> {
    static DONE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    validate_url(url)?;
    let mirror = repo_dir(url)?.join("_repo.git");
    if offline() {
        // o `HEAD` é do `git init`: sem ele, este URL nunca foi descarregado.
        return if mirror.join("HEAD").is_file() { require_git().map(|()| mirror) } else { Err(NOT_CACHED.into()) };
    }
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if done.iter().any(|u| u == url) {
        return Ok(mirror);
    }
    require_git()?;
    std::fs::create_dir_all(&mirror).map_err(|e| format!("could not create cache dir {}: {e}", mirror.display()))?;
    // `init` + `fetch <url>` em vez de `clone`: o URL (que pode trazer credenciais) não fica
    // guardado na configuração do espelho. O `init` é idempotente.
    run_git(git().args(["init", "--quiet", "--bare"]).arg(&mirror), "git init")?;
    run_git(
        git()
            .arg("--git-dir")
            .arg(&mirror)
            .args(["fetch", "--quiet", "--prune", "--force", "--no-tags", "--", url])
            .args(["+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"]),
        &format!("git fetch for `{url}`"),
    )?;
    done.push(url.to_string());
    Ok(mirror)
}

/// As tags semver do remoto: `(nome, versão, commit)`. As outras são ignoradas.
pub fn remote_tags(url: &str) -> Result<Vec<(String, Version, String)>, String> {
    let mirror = refresh(url)?;
    let text = run_git(
        git().arg("--git-dir").arg(&mirror).args([
            "for-each-ref",
            "--format=%(refname:strip=2) %(objectname) %(*objectname)",
            "refs/tags",
        ]),
        "git for-each-ref",
    )?;
    let mut tags = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(tag), Some(obj)) = (it.next(), it.next()) else { continue };
        // as tags do remoto são não-confiáveis: ignora as que o git leria como opção.
        if validate_ref(tag).is_err() {
            continue;
        }
        if let Some(v) = Version::parse(tag) {
            // numa tag anotada, o terceiro campo é o commit para onde aponta.
            tags.push((tag.to_string(), v, it.next().unwrap_or(obj).to_string()));
        }
    }
    Ok(tags)
}

/// A tag que tem exactamente a versão pedida: `(nome, commit)`. Prefere o nome escrito no
/// manifesto; `v1.2` e `v1.2.0` são a mesma versão.
pub fn find_tag(url: &str, wanted: &str, version: &Version) -> Result<(String, String), String> {
    let tags = remote_tags(url)?;
    let mut same: Vec<_> = tags.iter().filter(|(_, v, _)| v == version).collect();
    same.sort_by_key(|(name, ..)| (name == wanted, name.clone()));
    match same.last() {
        Some((name, _, sha)) => Ok((name.clone(), sha.clone())),
        None if offline() => Err(NOT_CACHED.into()),
        None => {
            let mut avail: Vec<_> = tags.iter().map(|(n, v, _)| (v, n.as_str())).collect();
            avail.sort();
            let names: Vec<&str> = avail.into_iter().map(|(_, n)| n).collect();
            let list = if names.is_empty() { "it has no version tags".into() } else { format!("available: {}", names.join(", ")) };
            Err(format!("`{url}` has no tag `{wanted}` ({list})"))
        }
    }
}

/// Garante que o commit `sha_or_ref` do repo `url` está materializado na cache; devolve o SHA
/// exacto e o caminho. Um commit já em cache não precisa de rede nem do `git`.
pub fn ensure_checkout(url: &str, sha_or_ref: &str) -> Result<Resolved, String> {
    validate_url(url)?;
    validate_ref(sha_or_ref)?;
    let repo_dir = repo_dir(url)?;
    let cached = |sha: &str| {
        let dest = repo_dir.join(sha);
        dest.join(".git_ok").is_file().then(|| Resolved { sha: sha.to_string(), path: dest })
    };
    if is_full_sha(sha_or_ref) {
        if let Some(r) = cached(sha_or_ref) {
            return Ok(r);
        }
    }
    let mirror = refresh(url)?;
    let sha = run_git(
        git().arg("--git-dir").arg(&mirror).args(["rev-parse", "--verify", "--quiet"]).arg(format!("{sha_or_ref}^{{commit}}")),
        "git rev-parse",
    )
    .map_err(|_| if offline() { NOT_CACHED.into() } else { format!("commit `{sha_or_ref}` was not found in `{url}`") })?
    .trim()
    .to_string();
    if let Some(r) = cached(&sha) {
        return Ok(r);
    }
    // Numa pasta própria deste processo, e só depois promovida: dois `ayize` em paralelo não se pisam.
    let staging = repo_dir.join(format!("_staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let made = run_git(
        git().args(["clone", "--quiet", "--shared", "--no-checkout", "--"]).arg(&mirror).arg(&staging),
        &format!("git clone for `{url}`"),
    )
    .and_then(|_| {
        run_git(
            git().arg("-C").arg(&staging).args(["checkout", "--quiet", "--detach", &sha, "--"]),
            &format!("git checkout `{sha_or_ref}` in `{url}`"),
        )
    });
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    // O histórico não é preciso na cache imutável.
    let _ = std::fs::remove_dir_all(staging.join(".git"));
    std::fs::write(staging.join(".git_ok"), &sha).map_err(|e| format!("could not write cache marker: {e}"))?;
    let dest = repo_dir.join(&sha);
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_dir_all(&staging);
        // outro processo acabou primeiro com o mesmo commit: serve o dele.
        return cached(&sha).ok_or_else(|| format!("could not finalize cache entry {}: {e}", dest.display()));
    }
    Ok(Resolved { sha, path: dest })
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
        // `ensure_checkout`/`remote_tags` recusam ANTES de lançar o git.
        let marker = std::env::temp_dir().join(format!("ayize-pwn-{}", std::process::id()));
        let url = format!("--upload-pack=touch {};", marker.display());
        assert!(remote_tags(&url).is_err());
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
