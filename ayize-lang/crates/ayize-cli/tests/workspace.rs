//! Workspaces (AEP-0068 §7): que membros há, em qual cada comando trabalha, e o lock único. A escolha de
//! versões entre membros, com repositórios git, está em `pkg_mvs.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Dir {
    /// `core` (biblioteca), `app` (programa que a usa) e `tools/gen` (biblioteca), com a raiz sem `[package]`.
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ayize_ws_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let d = Dir(d.canonicalize().unwrap());
        d.write("Ayize.toml", "[workspace]\nmembers = [\"core\", \"app\", \"tools/gen\"]\n");
        d.pkg("core", "core", true, "");
        d.write("core/src/core.az", "fn v() { return 7 }\n");
        d.pkg("app", "app", false, "[dependencies]\ncore = { path = \"../core\" }\n");
        d.write("app/src/main.az", "import core\n\nfn main() {\n    print(\"app ${core.v()}\")\n}\n");
        d.pkg("tools/gen", "gen", true, "");
        d.write("tools/gen/src/gen.az", "fn g() { return 1 }\n");
        d
    }

    fn write(&self, file: &str, text: &str) {
        let p = self.0.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn pkg(&self, dir: &str, name: &str, lib: bool, rest: &str) {
        let kind = if lib { format!("lib = \"src/{name}.az\"\n") } else { String::new() };
        self.write(&Path::new(dir).join("Ayize.toml").to_string_lossy(), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{kind}\n{rest}"));
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.0.join(file)).unwrap_or_default()
    }

    fn has(&self, file: &str) -> bool {
        self.0.join(file).exists()
    }

    fn ayize(&self, cwd: &str, args: &[&str]) -> (bool, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .args(args)
            .current_dir(self.0.join(cwd))
            .env("AYIZE_HOME", self.0.join(".home"))
            .env_remove("AYIZE_LANG")
            .output()
            .expect("ayize");
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    #[track_caller]
    fn ok(&self, cwd: &str, args: &[&str]) -> String {
        let (ok, text) = self.ayize(cwd, args);
        assert!(ok, "{args:?} falhou:\n{text}");
        text
    }

    #[track_caller]
    fn fails(&self, cwd: &str, args: &[&str], needles: &[&str]) {
        let (ok, text) = self.ayize(cwd, args);
        assert!(!ok, "{args:?} devia falhar:\n{text}");
        for n in needles {
            assert!(text.contains(n), "falta `{n}`:\n{text}");
        }
    }
}

#[test]
fn run_e_build_na_raiz_sao_do_unico_programa() {
    let d = Dir::new("run");
    for (cwd, args) in [("", &["run"][..]), ("app", &["run"]), ("tools/gen/src", &["run", "-p", "app"]), ("core", &["run", "-p", "app"])] {
        assert!(d.ok(cwd, args).contains("app 7"), "{cwd} {args:?}");
    }
    d.ok("", &["build"]);
    assert!(d.has("app/build") && !d.has("build"));
    // Um só lock, na raiz, com o caminho a partir dela.
    assert!(d.read("Ayize.lock").contains("source = \"path+core\""), "{}", d.read("Ayize.lock"));
    assert!(!d.has("app/Ayize.lock") && !d.has("ayize_modules"));

    d.ok("", &["clean"]);
    assert!(!d.has("app/build") && !d.has("app/ayize_modules"));

    d.fails("", &["run", "-p", "ap"], &["no package `ap` in this workspace", "did you mean `app`?"]);
    d.fails("", &["run", "-p", "app", "app/src/main.az"], &["not both"]);
    d.pkg("tools/gen", "gen", false, "");
    d.write("tools/gen/src/main.az", "fn main() { print(\"gen\") }\n");
    for cmd in ["run", "build"] {
        d.fails("", &[cmd], &["several programs: app, gen", "-p app"]);
    }
    assert!(d.ok("", &["run", "-p", "gen"]).contains("gen"));
}

#[test]
fn as_saidas_pedidas_nas_flags_ficam_onde_se_chamou() {
    let d = Dir::new("saidas");
    d.ok("tools", &["run", "-p", "app", "--trace=t.json", "--profile"]);
    assert!(d.has("tools/t.json") && d.has("tools/perfil.folded"));
}

#[test]
fn check_lint_e_fmt_na_raiz_sao_de_todos_os_membros() {
    let d = Dir::new("check");
    assert!(d.ok("", &["check"]).contains("3 files: no problems"));
    d.write("tools/gen/src/gen.az", "fn g() { return x }\n");
    d.write("core/src/core.az", "fn v() {   return 7 }\n");
    d.fails("", &["check"], &["tools/gen/src/gen.az", "3 files: 1 error(s)"]);
    d.fails("", &["lint"], &["tools/gen/src/gen.az:1"]);
    d.fails("", &["check", "--format", "json"], &["\"file\":\"tools/gen/src/gen.az\"", "\"files\":3"]);
    d.fails("", &["fmt", "--check"], &["core/src/core.az"]);
    // Só o membro escolhido, ou o da pasta.
    d.ok("", &["check", "-p", "app"]);
    d.ok("core", &["check"]);
    d.fails("app", &["check", "-p", "gen"], &["gen.az"]);
    d.ok("app", &["fmt", "--check"]);
}

/// O que passa na raiz tem de passar na pasta do membro.
#[test]
fn um_membro_so_ve_as_dependencias_que_declara() {
    let d = Dir::new("ambito");
    d.write("tools/gen/src/gen.az", "import core\nfn g() { return core.v() }\n");
    for (cwd, args) in [("", &["check"][..]), ("", &["check", "tools/gen/src/gen.az"]), ("", &["check", "tools"]), ("tools/gen", &["check"])] {
        d.fails(cwd, args, &["E0426", "core"]);
    }
    d.ok("", &["check", "app/src/main.az"]);
}

#[test]
fn test_na_raiz_corre_cada_membro_na_pasta_dele() {
    let d = Dir::new("test");
    d.fails("", &["test"], &["no tests found in this workspace"]);
    d.ok("", &["test", "--allow-empty"]);
    d.write("app/dados.txt", "olá\n");
    d.write("app/tests/a.az", "import io\nimport core\nfn test_le() {\n    assert(io.read_lines(\"dados.txt\")?.len() == 1)\n    assert(core.v() == 7)\n}\n");
    d.write("core/tests/c.az", "import core\nfn test_v() { assert(core.v() == 7) }\n");
    let text = d.ok("", &["test"]);
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("falta `{s}`:\n{text}"));
    assert!(at("core:") < at("app:") && at("app:") < at("gen: no tests"), "{text}");

    // Um que falha não pára os outros.
    d.write("core/tests/c.az", "fn test_v() { assert(false) }\n");
    d.fails("", &["test"], &["test_le", "failed in: core"]);
    d.ok("", &["test", "-p", "app"]);
}

#[test]
fn add_remove_e_update_mexem_no_membro_escolhido() {
    let d = Dir::new("add");
    let root = d.read("Ayize.toml");
    // `--path` conta a partir de onde se está; no manifesto, a partir do membro.
    d.ok("", &["add", "core", "--path", "core", "-p", "gen"]);
    assert!(d.read("tools/gen/Ayize.toml").contains("core = { path = \"../../core\" }"), "{}", d.read("tools/gen/Ayize.toml"));
    d.write("tools/gen/src/gen.az", "import core\nfn g() { return core.v() }\n");
    d.ok("", &["check", "--locked"]);
    d.ok("tools/gen", &["add", "core", "--path", "../../core"]);
    d.ok("app", &["remove", "core", "-p", "gen"]);
    assert!(!d.read("tools/gen/Ayize.toml").contains("path"));
    for args in [&["add", "core", "--path", "core"][..], &["remove", "core"]] {
        d.fails("", args, &["root of a workspace", "`-p`: core, app, gen"]);
    }
    d.ok("", &["update"]);
    assert_eq!(d.read("Ayize.toml"), root);
}

/// Mudar as dependências de um membro que outro usa por `path`: o lock tem de ficar com os pedidos novos.
#[test]
fn o_lock_fica_actual_quando_muda_um_membro_de_que_outro_depende() {
    let d = Dir::new("lock");
    d.ok("", &["add", "gen", "--path", "tools/gen", "-p", "core"]);
    d.ok("", &["check", "--locked"]);
    d.ok("core", &["remove", "gen"]);
    d.ok("app", &["run", "--locked"]);
}

#[test]
fn a_raiz_tambem_pode_ser_um_pacote() {
    let d = Dir::new("raiz");
    d.pkg("", "tudo", false, "[workspace]\nmembers = [\"core\", \"app\"]\n");
    d.write("src/main.az", "fn main() { print(\"raiz\") }\n");
    d.fails("", &["run"], &["several programs: tudo, app"]);
    assert!(d.ok("app", &["run", "-p", "tudo"]).contains("raiz"));
    assert!(d.ok("", &["check"]).contains("3 files"));
    assert!(d.ok("app", &["check", "-p", "tudo"]).contains("src/main.az: no problems"));
    d.ok("", &["add", "core", "--path", "core"]);
    assert!(d.read("Ayize.toml").contains("core = { path = \"core\" }"));
}

#[test]
fn membros_invalidos_sao_erro() {
    let d = Dir::new("invalidos");
    let ws = |m: &str| format!("[workspace]\nmembers = [{m}]\n");
    d.write("solto/LEIA.md", "");
    d.pkg("outro", "core", true, "");
    d.pkg("ninho", "ninho", true, "[workspace]\nmembers = [\"x\"]\n");
    d.pkg("engano", "engano", true, "[dependecies]\n");
    let fora = std::env::temp_dir().canonicalize().unwrap();
    for (toml, needles) in [
        (ws("\"nada\""), ["`nada`", "no such folder"]),
        (ws("\"solto\""), ["`solto`", "no Ayize.toml"]),
        (ws("\"*\""), ["`*`", "patterns are not supported"]),
        (ws("\".\""), ["`.`", "root itself"]),
        (ws(&format!("{:?}", fora.display().to_string())), ["workspace member", "outside the workspace root"]),
        (ws("\"core\", \"outro\""), ["`outro`", "already used by `core`"]),
        (ws("\"ninho\""), ["`ninho`", "do not nest"]),
        (ws("\"engano\""), ["`engano`", "did you mean `dependencies`?"]),
        (ws(""), ["[workspace]", "needs a list of folders"]),
        (ws("\"core\"") + "[dependencies]\n", ["[dependencies]", "no [package]"]),
        (ws("\"core\"") + "[scripts]\n", ["unknown key `scripts`", "[tool.<name>]"]),
    ] {
        d.write("Ayize.toml", &toml);
        for cmd in ["check", "run", "test", "update", "tree", "vendor"] {
            d.fails("", &[cmd], &needles);
        }
    }
}

#[test]
fn um_lock_na_pasta_de_um_membro_e_erro() {
    let d = Dir::new("lock_membro");
    d.write("app/Ayize.lock", "version = 2\n");
    for (cwd, cmd) in [("", "check"), ("app", "run"), ("core", "tree")] {
        d.fails(cwd, &[cmd], &["one Ayize.lock, at its root", "hint: delete"]);
    }
}

#[test]
fn um_pacote_que_a_raiz_nao_lista_e_independente() {
    let d = Dir::new("independente");
    let text = d.ok("", &["new", "solto"]);
    assert!(text.contains("add \"solto\" to `members`"), "{text}");
    // Um que a raiz já lista não precisa do aviso.
    d.write("lista/Ayize.toml", "[workspace]\nmembers = [\"x\"]\n");
    assert!(!d.ok("lista", &["new", "x"]).contains("members"));
    d.ok("solto", &["add", "core", "--path", "../core"]);
    assert!(d.has("solto/Ayize.lock") && !d.has("Ayize.lock"));
    d.fails("solto", &["run", "-p", "app"], &["no package `app` in this project"]);
    // Uma raiz que não se lê pode ser a deste pacote: não se ignora.
    d.write("Ayize.toml", "[workspace]\nmembers = [\"solto\"\n");
    d.fails("solto", &["run"], &["Ayize.toml: invalid Ayize.toml"]);
}

#[test]
fn um_membro_nao_se_publica() {
    let d = Dir::new("publish");
    d.fails("core", &["publish"], &["`core` is a member of a workspace", "hint:"]);
    d.fails("", &["publish"], &["no [package]"]);
}

#[test]
fn tree_mostra_cada_membro() {
    let d = Dir::new("tree");
    let text = d.ok("", &["tree"]);
    assert!(text.contains("app\n  core (path core)\n") && text.contains("gen\n"), "{text}");
    assert_eq!(d.ok("app", &["tree"]), "app\n  core (path core)\n");
}

/// O `[ffi] allow` de um membro não autoriza os outros.
#[test]
fn o_ffi_allow_e_so_do_membro_que_corre() {
    let d = Dir::new("ffi");
    let open = "import ffi\nfn main() { print(ffi.open(\"nao_existe_xyz\")) }\n";
    d.pkg("core", "core", true, "[ffi]\nallow = [\"nao_existe_xyz\"]\n");
    d.write("app/src/main.az", open);
    let (_, denied) = d.ayize("", &["run"]);
    assert!(denied.contains("To allow it, add to Ayize.toml"), "{denied}");
    d.pkg("app", "app", false, "[ffi]\nallow = [\"nao_existe_xyz\"]\n");
    let (_, text) = d.ayize("", &["run"]);
    assert!(!text.contains("To allow it"), "{text}");
}
