//! Pacotes (F7) de ponta a ponta, com um repositório git REAL (`file://`):
//! - o `Ayize.lock` guarda o hash do conteúdo de cada dep git, e uma cache alterada
//!   depois do lock é recusada com a causa;
//! - um lock antigo (sem `checksum`) ganha-o na resolução seguinte;
//! - `ayize vendor` copia as deps para `vendor/`, e daí em diante o projecto corre
//!   SEM `git` (PATH vazio) e sem a cache; uma cópia editada é recusada.
//!
//! Salta (com aviso) se não houver `git` no PATH da máquina de testes.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn ayize() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ayize"))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// Corre `ayize <args>` no projecto, com a cache em `home` e o PATH dado.
fn run(app: &Path, home: &Path, path_env: &str, args: &[&str]) -> Output {
    Command::new(ayize())
        .args(args)
        .current_dir(app)
        .env("AYIZE_HOME", home)
        .env("PATH", path_env)
        .output()
        .expect("ayize")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn checksum_no_lock_e_vendor_sem_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("(sem git no PATH — teste saltado)");
        return;
    }
    let base = std::env::temp_dir().join(format!("ayize-f7-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (lib, app, home) = (base.join("greet"), base.join("app"), base.join("home"));
    std::fs::create_dir_all(lib.join("src")).unwrap();
    std::fs::create_dir_all(app.join("src")).unwrap();
    let path_env = std::env::var("PATH").unwrap_or_default();

    // A biblioteca: um repo git com a tag v1.0.0.
    std::fs::write(lib.join("Ayize.toml"), "[package]\nname = \"greet\"\nversion = \"1.0.0\"\nlib = \"src/greet.az\"\n").unwrap();
    let original = "fn hello(n) {\n    return \"ola \" + n\n}\n";
    std::fs::write(lib.join("src/greet.az"), original).unwrap();
    git(&lib, &["init", "-q"]);
    git(&lib, &["add", "."]);
    git(&lib, &["commit", "-q", "-m", "v1"]);
    git(&lib, &["tag", "v1.0.0"]);

    // A aplicação que a usa.
    std::fs::write(app.join("Ayize.toml"), "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n").unwrap();
    std::fs::write(app.join("src/main.az"), "import greet\n\nfn main() {\n    print(greet.hello(\"mundo\"))\n}\n").unwrap();
    let url = format!("file://{}", lib.display());
    let o = run(&app, &home, &path_env, &["add", "greet", "--git", &url, "--tag", "v1.0.0"]);
    assert!(o.status.success(), "{}", text(&o));
    let lock = std::fs::read_to_string(app.join("Ayize.lock")).unwrap();
    let sum_line = lock.lines().find(|l| l.starts_with("checksum = \"sha256:")).unwrap_or_else(|| panic!("sem checksum:\n{lock}"));
    let o = run(&app, &home, &path_env, &["run"]);
    assert!(o.status.success() && text(&o).contains("ola mundo"), "{}", text(&o));

    // Um lock antigo, sem checksum, ganha-o (o mesmo) na resolução seguinte.
    let old: String = lock.lines().filter(|l| !l.starts_with("checksum")).map(|l| format!("{l}\n")).collect();
    std::fs::write(app.join("Ayize.lock"), old).unwrap();
    assert!(run(&app, &home, &path_env, &["run"]).status.success());
    assert!(std::fs::read_to_string(app.join("Ayize.lock")).unwrap().contains(sum_line));

    // A cache alterada depois do lock: recusada, com a causa.
    let cached = find_file(&home.join("cache/git"), "greet.az").expect("o checkout na cache");
    std::fs::write(&cached, "fn hello(n) {\n    return \"adulterado\"\n}\n").unwrap();
    let o = run(&app, &home, &path_env, &["run"]);
    assert!(!o.status.success(), "devia recusar a cache alterada:\n{}", text(&o));
    assert!(text(&o).contains("checksum mismatch for dependency `greet`") && text(&o).contains("cached checkout"), "{}", text(&o));
    std::fs::write(&cached, original).unwrap();
    assert!(run(&app, &home, &path_env, &["run"]).status.success());

    // `ayize vendor`: as cópias + o marcador; depois corre SEM git e SEM cache.
    let o = run(&app, &home, &path_env, &["vendor"]);
    assert!(o.status.success() && text(&o).contains("vendored 1 git dependency"), "{}", text(&o));
    assert!(app.join("vendor/greet/src/greet.az").is_file());
    assert!(std::fs::read_to_string(app.join("vendor/modules.txt")).unwrap().contains("greet "));
    std::fs::remove_dir_all(home.join("cache")).unwrap();
    let empty_path = base.join("sem-git");
    std::fs::create_dir_all(&empty_path).unwrap();
    let o = run(&app, &home, empty_path.to_str().unwrap(), &["run"]);
    assert!(o.status.success() && text(&o).contains("ola mundo"), "sem git, a partir de vendor/:\n{}", text(&o));

    // Uma cópia editada em vendor/: recusada.
    std::fs::write(app.join("vendor/greet/src/greet.az"), "fn hello(n) {\n    return \"x\"\n}\n").unwrap();
    let o = run(&app, &home, empty_path.to_str().unwrap(), &["run"]);
    assert!(!o.status.success() && text(&o).contains("vendor/ copy"), "{}", text(&o));

    // Um `vendor/` que não é nosso não é apagado.
    std::fs::remove_dir_all(app.join("vendor")).unwrap();
    std::fs::create_dir_all(app.join("vendor")).unwrap();
    std::fs::write(app.join("vendor/meu.txt"), "não apagar").unwrap();
    let o = run(&app, &home, &path_env, &["vendor"]);
    assert!(!o.status.success() && text(&o).contains("was not made by `ayize vendor`"), "{}", text(&o));
    assert!(app.join("vendor/meu.txt").is_file());

    let _ = std::fs::remove_dir_all(&base);
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}
