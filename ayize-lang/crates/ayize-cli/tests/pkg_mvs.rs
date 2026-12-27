//! Versões mínimas (MVS, AEP-0067 §1) de ponta a ponta, com repositórios git reais (`file://`).
//! Cada teste corresponde a uma linha da tabela «Versões» do AEP: todos falhavam no 0.54.0.
//!
//! Saltam (com aviso) se não houver `git` no PATH.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct World {
    base: PathBuf,
    home: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

impl World {
    /// Um mundo com o pacote `c` em v0.1.0, v0.2.0, v1.0.0, v1.2.0, v1.5.0 e v2.0.0.
    fn new(name: &str) -> Option<World> {
        if Command::new("git").arg("--version").output().is_err() {
            eprintln!("(sem git no PATH — teste saltado)");
            return None;
        }
        let base = std::env::temp_dir().join(format!("ayize-mvs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let w = World { home: base.join("home"), base: base.canonicalize().unwrap() };
        for v in ["0.1.0", "0.2.0", "1.0.0", "1.2.0", "1.5.0", "2.0.0"] {
            w.release("c", v, "");
        }
        Some(w)
    }

    fn git(&self, repo: &str, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(self.base.join(repo))
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn url(&self, repo: &str) -> String {
        format!("file://{}", self.base.join(repo).display())
    }

    fn dep(&self, name: &str, tag: &str) -> String {
        format!("{name} = {{ git = \"{}\", tag = \"{tag}\" }}\n", self.url(name))
    }

    /// Escreve a biblioteca (`v()` devolve `body`) sem submeter.
    fn write_lib(&self, repo: &str, version: &str, body: &str, deps: &str) {
        let dir = self.base.join(repo);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let man = format!("[package]\nname = \"{repo}\"\nversion = \"{version}\"\nlib = \"src/{repo}.az\"\n\n[dependencies]\n{deps}");
        std::fs::write(dir.join("Ayize.toml"), man).unwrap();
        std::fs::write(dir.join(format!("src/{repo}.az")), format!("fn v() {{ return \"{body}\" }}\n")).unwrap();
    }

    /// Submete e etiqueta uma versão; `v()` devolve-a.
    fn release(&self, repo: &str, version: &str, deps: &str) {
        self.write_lib(repo, version, version, deps);
        if !self.base.join(repo).join(".git").exists() {
            self.git(repo, &["init", "-q"]);
        }
        self.git(repo, &["add", "."]);
        self.git(repo, &["commit", "-q", "-m", version]);
        self.git(repo, &["tag", &format!("v{version}")]);
    }

    /// Um projecto que imprime a versão de `c` com que corre.
    fn app(&self, name: &str, deps: &str) -> PathBuf {
        let dir = self.base.join(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Ayize.toml"), format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n{deps}")).unwrap();
        std::fs::write(dir.join("src/main.az"), "import c\n\nfn main() { print(\"c=${c.v()}\") }\n").unwrap();
        dir
    }

    fn ayize_env(&self, app: &Path, args: &[&str], path: &str, home: &Path) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ayize"))
            .args(args)
            .current_dir(app)
            .env("AYIZE_HOME", home)
            .env("PATH", path)
            .output()
            .expect("ayize")
    }

    fn ayize(&self, app: &Path, args: &[&str]) -> Output {
        self.ayize_env(app, args, &std::env::var("PATH").unwrap_or_default(), &self.home)
    }

    #[track_caller]
    fn runs_with(&self, app: &Path, version: &str) {
        let o = self.ayize(app, &["run"]);
        assert!(o.status.success() && text(&o).contains(&format!("c={version}\n")), "esperava c={version}:\n{}", text(&o));
    }

    #[track_caller]
    fn fails(&self, app: &Path, args: &[&str], needles: &[&str]) {
        let o = self.ayize(app, args);
        assert!(!o.status.success(), "devia falhar:\n{}", text(&o));
        for n in needles {
            assert!(text(&o).contains(n), "falta `{n}`:\n{}", text(&o));
        }
    }
}

fn read(app: &Path, file: &str) -> String {
    std::fs::read_to_string(app.join(file)).unwrap_or_default()
}

#[test]
fn versoes_incompativeis_sao_erro_por_qualquer_ordem() {
    let Some(w) = World::new("incompat") else { return };
    w.release("a", "1.0.0", &w.dep("c", "v1.0.0"));
    w.release("b", "1.0.0", &w.dep("c", "v2.0.0"));
    let (a, b) = (w.dep("a", "v1.0.0"), w.dep("b", "v1.0.0"));
    let mut msgs = Vec::new();
    for (i, deps) in [format!("{a}{b}"), format!("{b}{a}")].iter().enumerate() {
        let app = w.app(&format!("app{i}"), deps);
        w.fails(&app, &["run"], &[
            "incompatible versions of `c`",
            "v1.0.0  required by app → a v1.0.0",
            "v2.0.0  required by app → b v1.0.0",
            "1.x and 2.x are not compatible",
        ]);
        assert!(!app.join("Ayize.lock").exists(), "um erro não escreve o lock");
        msgs.push(text(&w.ayize(&app, &["run"])));
    }
    assert_eq!(msgs[0], msgs[1], "a mensagem não depende da ordem");
    // em 0.x, um minor diferente é incompatível.
    w.release("a", "1.1.0", &w.dep("c", "v0.1.0"));
    let app = w.app("app-0x", &format!("{}{}", w.dep("a", "v1.1.0"), w.dep("c", "v0.2.0")));
    w.fails(&app, &["run"], &["0.1.x and 0.2.x are not compatible", "v0.2.0  required by app\n"]);
}

#[test]
fn diamante_escolhe_a_mais_alta_das_pedidas_e_nao_depende_de_nada_mais() {
    let Some(w) = World::new("diamante") else { return };
    w.release("a", "1.0.0", &w.dep("c", "v1.0.0"));
    w.release("b", "1.0.0", &w.dep("c", "v1.2.0"));
    let (a, b) = (w.dep("a", "v1.0.0"), w.dep("b", "v1.0.0"));
    let one = w.app("um", &format!("{a}{b}"));
    let two = w.app("dois", &format!("{b}{a}"));
    w.runs_with(&one, "1.2.0"); // e não 1.5.0, que ninguém pediu
    // outra ordem, outra cache, e o remoto com tags novas: o mesmo lock.
    w.release("c", "1.6.0", "");
    let path = std::env::var("PATH").unwrap_or_default();
    let o = w.ayize_env(&two, &["run"], &path, &w.base.join("home2"));
    assert!(text(&o).contains("c=1.2.0\n"), "{}", text(&o));
    assert_eq!(read(&one, "Ayize.lock"), read(&two, "Ayize.lock"));
    assert!(read(&one, "Ayize.lock").contains("version = 2\nrequirements = \"sha256:"));
}

#[test]
fn uma_versao_preterida_nao_cria_conflitos() {
    let Some(w) = World::new("preterida") else { return };
    // a 1.0 pede c 1; a 1.1 passou para c 2. Só a 1.1 fica, por isso não há conflito.
    w.release("a", "1.0.0", &w.dep("c", "v1.0.0"));
    w.release("a", "1.1.0", &w.dep("c", "v2.0.0"));
    w.release("b", "1.0.0", &w.dep("a", "v1.1.0"));
    let app = w.app("app", &format!("{}{}", w.dep("a", "v1.0.0"), w.dep("b", "v1.0.0")));
    w.runs_with(&app, "2.0.0");
}

#[test]
fn pre_release_so_entra_pelo_nome() {
    let Some(w) = World::new("pre") else { return };
    w.write_lib("c", "1.5.0", "rc", "");
    w.git("c", &["commit", "-q", "-am", "rc"]);
    w.git("c", &["tag", "v1.5.0-rc1"]);
    w.runs_with(&w.app("estavel", &w.dep("c", "v1.5.0")), "1.5.0");
    w.runs_with(&w.app("rc", &w.dep("c", "v1.5.0-rc1")), "rc");
}

#[test]
fn editar_o_manifesto_volta_a_resolver() {
    let Some(w) = World::new("editar") else { return };
    let app = w.app("app", &w.dep("c", "v1.0.0"));
    w.runs_with(&app, "1.0.0");
    w.app("app", &w.dep("c", "v2.0.0"));
    let o = w.ayize(&app, &["run"]);
    assert!(text(&o).contains("c=2.0.0\n") && text(&o).contains("c  v1.0.0 → v2.0.0"), "{}", text(&o));
    // outro URL: outro pacote, com o seu commit.
    w.release("fork", "2.0.0", "");
    w.app("app", &format!("c = {{ git = \"{}\", tag = \"v2.0.0\" }}\n", w.url("fork")));
    assert!(w.ayize(&app, &["run"]).status.success());
    let sha = w.git("fork", &["rev-parse", "v2.0.0"]);
    assert!(read(&app, "Ayize.lock").contains(&sha), "{}", read(&app, "Ayize.lock"));
}

#[test]
fn um_nome_so_pode_ser_um_pacote() {
    let Some(w) = World::new("nome") else { return };
    w.release("a", "1.0.0", &w.dep("c", "v1.0.0"));
    w.release("fork", "1.0.0", "");
    let app = w.app("urls", &format!("{}c = {{ git = \"{}\", tag = \"v1.0.0\" }}\n", w.dep("a", "v1.0.0"), w.url("fork")));
    w.fails(&app, &["run"], &["the name `c` refers to different packages", "required by app → a v1.0.0"]);
    for p in ["l1", "l2"] {
        w.write_lib(p, "1.0.0", p, "");
    }
    w.write_lib("m", "1.0.0", "m", "c = { path = \"../l2\" }\n");
    let app = w.app("paths", "c = { path = \"../l1\" }\nm = { path = \"../m\" }\n");
    w.fails(&app, &["run"], &["the name `c` refers to different packages"]);
    // o mesmo pacote por URLs equivalentes não é conflito.
    let app = w.app("iguais", &format!("{}c = {{ git = \"{}/\", tag = \"v1.2.0\" }}\n", w.dep("a", "v1.0.0"), w.url("c")));
    w.runs_with(&app, "1.2.0");
}

#[test]
fn rev_vale_pela_versao_que_declara() {
    let Some(w) = World::new("rev") else { return };
    w.release("a", "1.0.0", &w.dep("c", "v1.2.0"));
    let pin = |v: &str| format!("c = {{ git = \"{}\", rev = \"{}\" }}\n", w.url("c"), w.git("c", &["rev-parse", v]));
    w.runs_with(&w.app("serve", &format!("{}{}", pin("v1.5.0"), w.dep("a", "v1.0.0"))), "1.5.0");
    let app = w.app("curto", &format!("{}{}", pin("v1.0.0"), w.dep("a", "v1.0.0")));
    w.fails(&app, &["run"], &["is pinned to commit", "(version v1.0.0), but another package requires v1.2.0"]);
    let app = w.app("major", &format!("{}{}", pin("v2.0.0"), w.dep("a", "v1.0.0")));
    w.fails(&app, &["run"], &["1.x and 2.x are not compatible"]);
}

#[test]
fn add_so_mexe_no_que_se_pede_e_so_escreve_se_resolver() {
    let Some(w) = World::new("add") else { return };
    w.release("a", "1.0.0", "");
    let app = w.app("app", &w.dep("c", "v1.0.0"));
    w.runs_with(&app, "1.0.0");
    let (man, lock) = (read(&app, "Ayize.toml"), read(&app, "Ayize.lock"));
    w.fails(&app, &["add", "a", "--git", &w.url("a"), "--tag", "v9.9.9"], &["has no tag `v9.9.9`", "available: v1.0.0"]);
    assert_eq!((man, lock), (read(&app, "Ayize.toml"), read(&app, "Ayize.lock")));
    // sem versão: escreve a estável mais alta, e `c` fica como estava.
    w.git("a", &["tag", "v1.1.0-rc1"]);
    let o = w.ayize(&app, &["add", "a", "--git", &w.url("a")]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(read(&app, "Ayize.toml").contains(&w.dep("a", "v1.0.0")), "{}", read(&app, "Ayize.toml"));
    w.runs_with(&app, "1.0.0");
}

#[test]
fn update_sobe_os_minimos_no_manifesto() {
    let Some(w) = World::new("update") else { return };
    let app = w.app("app", &w.dep("c", "v1.0.0"));
    w.runs_with(&app, "1.0.0");
    let o = w.ayize(&app, &["update"]);
    assert!(o.status.success() && text(&o).contains("c  v1.0.0 → v1.5.0  (v2.0.0 exists, not compatible)"), "{}", text(&o));
    assert!(read(&app, "Ayize.toml").contains("tag = \"v1.5.0\""));
    w.runs_with(&app, "1.5.0");
    let o = w.ayize(&app, &["update"]);
    assert!(text(&o).contains("c  v1.5.0 (up to date; v2.0.0 exists, not compatible)"), "{}", text(&o));
}

#[test]
fn tag_movida_e_recusada_e_o_lock_protege_o_run() {
    let Some(w) = World::new("movida") else { return };
    let app = w.app("app", &w.dep("c", "v1.5.0"));
    w.runs_with(&app, "1.5.0");
    w.git("c", &["tag", "-f", "v1.5.0", "v2.0.0"]);
    w.runs_with(&app, "1.5.0");
    w.fails(&app, &["update"], &["tag v1.5.0 of `c` moved", "delete the `c` entry"]);
}

#[test]
fn com_o_lock_corre_sem_git_da_cache_e_do_vendor() {
    let Some(w) = World::new("semgit") else { return };
    // `c` 1.0.0 é preterida: com o lock, o manifesto dela não faz falta.
    w.release("a", "1.0.0", &w.dep("c", "v1.0.0"));
    let app = w.app("app", &format!("{}{}", w.dep("a", "v1.0.0"), w.dep("c", "v1.2.0")));
    w.runs_with(&app, "1.2.0");
    let empty = w.base.join("vazio");
    std::fs::create_dir_all(&empty).unwrap();
    let no_git = empty.to_str().unwrap();
    let o = w.ayize_env(&app, &["run"], no_git, &w.home);
    assert!(text(&o).contains("c=1.2.0\n"), "da cache:\n{}", text(&o));
    assert!(w.ayize(&app, &["vendor"]).status.success());
    let o = w.ayize_env(&app, &["run"], no_git, &empty);
    assert!(text(&o).contains("c=1.2.0\n"), "do vendor:\n{}", text(&o));
}

#[test]
fn lock_da_versao_1_e_convertido_sem_mudar_o_commit() {
    let Some(w) = World::new("v1") else { return };
    let app = w.app("app", &w.dep("c", "v1.0.0"));
    w.runs_with(&app, "1.0.0");
    let v2 = read(&app, "Ayize.lock");
    let v1: String = v2.lines().filter(|l| !l.starts_with("requirements")).map(|l| l.replace("version = 2", "version = 1") + "\n").collect();
    std::fs::write(app.join("Ayize.lock"), v1).unwrap();
    w.runs_with(&app, "1.0.0");
    assert_eq!(read(&app, "Ayize.lock"), v2);
}

#[test]
fn ciclos_e_formas_antigas_sao_erro() {
    let Some(w) = World::new("ciclo") else { return };
    w.write_lib("x", "1.0.0", "x", "y = { path = \"../y\" }\n");
    w.write_lib("y", "1.0.0", "y", "x = { path = \"../x\" }\n");
    w.fails(&w.app("app", "x = { path = \"../x\" }\n"), &["run"], &["dependency cycle detected: x -> y -> x"]);
    w.fails(&w.app("caret", &w.dep("c", "^1.0.0")), &["run"], &["write `tag = \"v1.0.0\"`"]);
    w.fails(&w.app("latest", &w.dep("c", "latest")), &["run"], &["is not a version"]);
}

#[test]
fn mudar_a_tag_vale_logo_no_ayize_test() {
    let Some(w) = World::new("tag-test") else { return };
    let app = w.app("app", &w.dep("c", "v1.0.0"));
    std::fs::create_dir_all(app.join("tests")).unwrap();
    std::fs::write(app.join("tests/t.az"), "import c\nfn test_v() { assert(c.v() == \"1.2.0\", c.v()) }\n").unwrap();
    w.fails(&app, &["test"], &["1.0.0"]);
    // sem um `ayize run` pelo meio.
    std::fs::write(app.join("Ayize.toml"), read(&app, "Ayize.toml").replace("v1.0.0", "v1.2.0")).unwrap();
    let o = w.ayize(&app, &["test"]);
    assert!(o.status.success() && text(&o).contains("1 passed"), "{}", text(&o));
    assert!(read(&app, "Ayize.lock").contains("v1.2.0"));
}

// ── `--offline` e `--locked` (AEP-0068 §3) ──

/// Os comandos que aceitam as duas flags e correm no projecto de [`World::app`].
const RESOLVING: [&[&str]; 9] =
    [&["run"], &["test"], &["check"], &["lint"], &["build"], &["install"], &["vendor"], &["tree"], &["bench"]];

fn with<'a>(cmd: &[&'a str], flags: &[&'a str]) -> Vec<&'a str> {
    [cmd, flags].concat()
}

#[cfg(unix)]
#[test]
fn offline_com_a_cache_vazia_falha_sem_chamar_o_git() {
    use std::os::unix::fs::PermissionsExt;
    let Some(w) = World::new("offline-vazia") else { return };
    let app = w.app("app", &w.dep("c", "v1.2.0"));
    // um `git` que regista as chamadas e passa-as ao verdadeiro.
    let (bin, log) = (w.base.join("bin"), w.base.join("git.log"));
    std::fs::create_dir_all(&bin).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let fake = bin.join("git");
    std::fs::write(&fake, format!("#!/bin/sh\necho \"$@\" >> '{}'\nPATH='{path}' exec git \"$@\"\n", log.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{path}", bin.display());
    for lock in [false, true] {
        if lock {
            // com lock, mas noutra máquina (outra cache).
            assert!(w.ayize_env(&app, &["tree"], &path, &w.home).status.success());
            assert!(std::fs::read_to_string(&log).unwrap().contains("fetch"), "o git falso não registou nada");
            std::fs::remove_file(&log).unwrap();
        }
        for cmd in RESOLVING {
            let o = w.ayize_env(&app, &with(cmd, &["--offline"]), &path, &w.base.join("home-vazia"));
            assert!(!o.status.success(), "{cmd:?}: {}", text(&o));
            for n in ["`c` v1.2.0 is not in the cache, and --offline does not use the network", "hint: run `ayize vendor` once with network access"] {
                assert!(text(&o).contains(n), "{cmd:?}: {}", text(&o));
            }
            assert!(!log.exists(), "{cmd:?} chamou o git: {}", std::fs::read_to_string(&log).unwrap_or_default());
        }
        assert_eq!(app.join("Ayize.lock").exists(), lock);
    }
}

#[test]
fn offline_usa_a_cache_e_o_vendor_e_nunca_o_remoto() {
    let Some(w) = World::new("offline") else { return };
    let app = w.app("app", &w.dep("c", "v1.0.0"));
    w.runs_with(&app, "1.0.0");
    // o remoto desaparece: só pode vir da cache.
    std::fs::rename(w.base.join("c"), w.base.join("c-fora")).unwrap();
    for cmd in RESOLVING.into_iter().filter(|c| c[0] != "test") {
        let o = w.ayize(&app, &with(cmd, &["--offline", "--locked"]));
        assert!(o.status.success(), "{cmd:?}: {}", text(&o));
    }
    // uma versão que nunca foi usada, mas que veio no mesmo descarregamento.
    std::fs::write(app.join("Ayize.toml"), read(&app, "Ayize.toml").replace("v1.0.0", "v1.2.0")).unwrap();
    let o = w.ayize(&app, &["run", "--offline"]);
    assert!(text(&o).contains("c=1.2.0\n"), "{}", text(&o));
    // e uma que não veio.
    std::fs::write(app.join("Ayize.toml"), read(&app, "Ayize.toml").replace("v1.2.0", "v1.9.0")).unwrap();
    w.fails(&app, &["run", "--offline"], &["`c` v1.9.0 is not in the cache"]);
    // com um `rev`, a mensagem diz o commit.
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let app = w.app("rev", &format!("c = {{ git = \"{}\", rev = \"{sha}\" }}\n", w.url("c")));
    w.fails(&app, &["run", "--offline"], &[&format!("`c` rev {sha} is not in the cache")]);
}

#[test]
fn add_e_update_offline() {
    let Some(w) = World::new("offline-add") else { return };
    w.runs_with(&w.app("outro", &w.dep("c", "v1.0.0")), "1.0.0");
    w.write_lib("l", "1.0.0", "l", "");
    w.release("n", "1.0.0", "");
    let app = w.app("app", "");
    let url = w.url("c");
    let ok = |args: &[&str]| {
        let o = w.ayize(&app, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
    };
    ok(&["add", "l", "--path", "../l", "--offline"]);
    ok(&["add", "c", "--git", &url, "--tag", "v1.5.0", "--offline"]);
    let before = (read(&app, "Ayize.toml"), read(&app, "Ayize.lock"));
    w.fails(&app, &["add", "n", "--git", &w.url("n"), "--tag", "v1.0.0", "--offline"], &["`n` v1.0.0 is not in the cache"]);
    // sem versão, a mais alta da cache podia não ser a mais alta que existe.
    w.fails(&app, &["add", "c", "--git", &url, "--offline"], &["cannot look for the newest version", "--tag or --rev"]);
    w.fails(&app, &["update", "--offline"], &["it looks for new versions, and --offline does not use the network"]);
    for cmd in [&["update", "--locked"][..], &["add", "c", "--path", "../l", "--locked"], &["remove", "c", "--locked"]] {
        w.fails(&app, cmd, &["unexpected argument '--locked'"]);
    }
    assert_eq!(before, (read(&app, "Ayize.toml"), read(&app, "Ayize.lock")));
}

#[test]
fn locked_nunca_escreve_o_lock_nem_o_manifesto() {
    let Some(w) = World::new("locked") else { return };
    let app = w.app("app", &w.dep("c", "v1.2.0"));
    let all = |why: &str, needles: &[&str]| {
        let before = (read(&app, "Ayize.toml"), read(&app, "Ayize.lock"));
        // o `test` não encontra testes neste projecto, e isso não é o que se verifica aqui.
        for cmd in RESOLVING.into_iter().filter(|c| c[0] != "test" || !needles.is_empty()) {
            let args = with(cmd, &["--locked"]);
            if needles.is_empty() {
                let o = w.ayize(&app, &args);
                assert!(o.status.success(), "{why}, {cmd:?}: {}", text(&o));
            } else {
                w.fails(&app, &args, needles);
            }
            assert_eq!(before, (read(&app, "Ayize.toml"), read(&app, "Ayize.lock")), "{why}, {cmd:?}");
        }
    };
    all("sem lock", &["there is no Ayize.lock, and --locked does not create it", "hint: run `ayize run` without --locked"]);
    assert!(!app.join("Ayize.lock").exists() && !app.join("vendor").exists());
    w.runs_with(&app, "1.2.0");
    let lock = read(&app, "Ayize.lock");
    // um comentário no lock não o torna desactualizado, e fica lá.
    std::fs::write(app.join("Ayize.lock"), format!("# meu\n{lock}")).unwrap();
    all("em dia", &[]);
    std::fs::write(app.join("Ayize.toml"), read(&app, "Ayize.toml").replace("v1.2.0", "v1.5.0")).unwrap();
    let vendored = read(&app, "vendor/c/Ayize.toml");
    all("pedido mudado", &["Ayize.lock is out of date, and --locked does not change it:\n  c  v1.2.0 → v1.5.0\n"]);
    assert_eq!(read(&app, "vendor/c/Ayize.toml"), vendored, "o vendor/ ficou como estava");
    // também com um ficheiro explícito.
    w.fails(&app, &["run", "--locked", "src/main.az"], &["Ayize.lock is out of date"]);
    // sem rede, a causa continua a ser o lock.
    std::fs::write(app.join("Ayize.toml"), read(&app, "Ayize.toml").replace("v1.5.0", "v1.9.0")).unwrap();
    all("versão que não existe", &["Ayize.lock is out of date"]);
    w.fails(&app, &["run", "--locked", "--offline"], &["Ayize.lock is out of date", "`c` v1.9.0 is not in the cache"]);
    // o formato antigo é convertido no `run`, por isso no --locked é erro.
    std::fs::write(app.join("Ayize.toml"), read(&app, "Ayize.toml").replace("v1.9.0", "v1.2.0")).unwrap();
    let v1: String = lock.lines().filter(|l| !l.starts_with("requirements")).map(|l| l.replace("version = 2", "version = 1") + "\n").collect();
    std::fs::write(app.join("Ayize.lock"), v1).unwrap();
    all("lock antigo", &["the versions are the same, but the lock does not record the current requirements"]);
}

#[test]
fn locked_sem_dependencias() {
    let Some(w) = World::new("locked-vazio") else { return };
    let app = w.app("app", "");
    std::fs::write(app.join("src/main.az"), "fn main() { print(\"ok\") }\n").unwrap();
    for cmd in ["run", "tree", "build", "vendor"] {
        let o = w.ayize(&app, &[cmd, "--locked"]);
        assert!(o.status.success() && !app.join("Ayize.lock").exists(), "{cmd}: {}", text(&o));
    }
    // um lock que ficou de dependências apagadas à mão: o --locked recusa-o e o `run` actualiza-o.
    w.runs_with(&w.app("outro", &w.dep("c", "v1.2.0")), "1.2.0");
    std::fs::copy(w.base.join("outro/Ayize.lock"), app.join("Ayize.lock")).unwrap();
    w.fails(&app, &["run", "--locked"], &["Ayize.lock is out of date", "c  removed"]);
    assert!(w.ayize(&app, &["run"]).status.success());
    assert!(w.ayize(&app, &["run", "--locked"]).status.success());
}

#[test]
fn as_flags_nao_se_juntam_aos_benchmarks_do_proprio_ayize() {
    let Some(w) = World::new("bench-flags") else { return };
    w.fails(&w.app("app", ""), &["bench", "claims", "--locked"], &["only apply to the benchmarks of a project"]);
}

/// AEP-0068 §7: num workspace há uma versão de cada pacote, seja qual for a ordem dos membros.
#[test]
fn os_membros_de_um_workspace_partilham_uma_versao_por_qualquer_ordem() {
    let Some(w) = World::new("workspace") else { return };
    let mut locks = Vec::new();
    for (i, members) in ["\"um\", \"dois\"", "\"dois\", \"um\""].iter().enumerate() {
        let ws = format!("ws{i}");
        let root = w.base.join(&ws);
        for (m, tag) in [("um", "v1.0.0"), ("dois", "v1.2.0")] {
            let dir = w.app(&format!("{ws}/{m}"), &w.dep("c", tag));
            let toml = read(&dir, "Ayize.toml").replace("name = \"app\"", &format!("name = \"{m}\""));
            std::fs::write(dir.join("Ayize.toml"), toml).unwrap();
        }
        std::fs::write(root.join("Ayize.toml"), format!("[workspace]\nmembers = [{members}]\n")).unwrap();
        w.runs_with(&root.join("um"), "1.2.0");
        w.runs_with(&root.join("dois"), "1.2.0");
        locks.push(read(&root, "Ayize.lock"));

        // `vendor/` na raiz serve todos, sem rede nem cache.
        let o = w.ayize(&root.join("um"), &["vendor"]);
        assert!(o.status.success() && root.join("vendor/c").is_dir() && !root.join("um/vendor").exists(), "{}", text(&o));
        let o = w.ayize_env(&root, &["run", "-p", "dois", "--offline", "--locked"], "", &w.base.join("vazia"));
        assert!(text(&o).contains("c=1.2.0"), "{}", text(&o));

        // O `update` na raiz sobe todos.
        let o = w.ayize(&root, &["update"]);
        let out = text(&o);
        assert!(o.status.success() && out.contains("um\n  c  v1.0.0 → v1.5.0") && out.contains("dois\n  c  v1.2.0 → v1.5.0"), "{out}");

        // Um conflito entre membros diz quem pede o quê, e não toca no lock.
        let before = read(&root, "Ayize.lock");
        let um = root.join("um/Ayize.toml");
        std::fs::write(&um, std::fs::read_to_string(&um).unwrap().replace("v1.5.0", "v2.0.0")).unwrap();
        w.fails(&root, &["check"], &["incompatible versions of `c`", "v2.0.0  required by um", "v1.5.0  required by dois", "a workspace uses one version"]);
        assert_eq!(read(&root, "Ayize.lock"), before);
    }
    assert_eq!(locks[0], locks[1]);
}

#[test]
fn add_so_com_o_endereco_le_o_nome_do_pacote() {
    let Some(w) = World::new("endereco") else { return };
    // o repositório chama-se `ayize-c`, e o pacote chama-se `c`.
    std::fs::rename(w.base.join("c"), w.base.join("ayize-c")).unwrap();
    let url = w.url("ayize-c");
    let app = w.app("app", "");
    let at = format!("{url}@v1.0.0");
    let o = w.ayize(&app, &["add", &at]);
    assert!(o.status.success() && text(&o).contains("import c"), "{}", text(&o));
    assert!(read(&app, "Ayize.toml").contains(&format!("c = {{ git = \"{url}\", tag = \"v1.0.0\" }}")));
    w.runs_with(&app, "1.0.0");
    // sem versão, a estável mais alta; `--rev` também serve.
    assert!(w.ayize(&app, &["add", &url]).status.success());
    w.runs_with(&app, "2.0.0");
    let sha = w.git("ayize-c", &["rev-parse", "v1.2.0"]);
    assert!(w.ayize(&app, &["add", &url, "--rev", &sha]).status.success());
    w.runs_with(&app, "1.2.0");

    let before = read(&app, "Ayize.toml");
    w.fails(&app, &["add", &format!("{url}@v9.9.9")], &["has no tag `v9.9.9`", "available:"]);
    w.fails(&app, &["add", &at, "--tag", "v1.2.0"], &["written twice"]);
    w.fails(&app, &["add", &at, "--rev", &sha], &["not both"]);
    w.fails(&app, &["add", &at, "--git", &url], &["already says where"]);
    w.fails(&app, &["add", "u/c"], &["ayize add github.com/u/c"]);
    w.fails(&app, &["add", "../c"], &["--path ../c"]);
    w.fails(&app, &["add", "c"], &["say where `c` comes from"]);
    assert_eq!(read(&app, "Ayize.toml"), before, "um erro não muda o manifesto");
}

#[test]
fn add_so_com_o_endereco_recusa_o_que_nao_se_importa() {
    let Some(w) = World::new("naolib") else { return };
    let app = w.app("app", "");
    for (repo, toml, why) in [
        ("prog", "[package]\nname = \"prog\"\nversion = \"1.0.0\"\nentry = \"src/main.az\"\n", "is a program, not a library"),
        ("nada", "", "is not an Ayize package"),
    ] {
        std::fs::create_dir_all(w.base.join(repo)).unwrap();
        std::fs::write(w.base.join(repo).join("LEIAME"), "x").unwrap();
        if !toml.is_empty() {
            std::fs::write(w.base.join(repo).join("Ayize.toml"), toml).unwrap();
        }
        w.git(repo, &["init", "-q"]);
        w.git(repo, &["add", "."]);
        w.git(repo, &["commit", "-q", "-m", "1"]);
        w.git(repo, &["tag", "v1.0.0"]);
        w.fails(&app, &["add", &w.url(repo)], &[why]);
    }
}
