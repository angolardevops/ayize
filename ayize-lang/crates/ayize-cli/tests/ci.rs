//! `ayize ci` e as extensões `ayize-foo` (AEP-0068 §8 e §9).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const BOM: &str = "fn dobro(x: int) -> int {\n    return x * 2\n}\n\nfn main() {\n    print(dobro(2))\n}\n";
const TESTE: &str = "fn test_soma() {\n    assert(1 + 1 == 2)\n}\n";

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ayize_ci_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d.canonicalize().unwrap())
    }

    /// Um projecto em que os três passos passam.
    fn project(name: &str) -> Dir {
        let d = Dir::new(name);
        d.package("", "app");
        d
    }

    fn package(&self, dir: &str, name: &str) {
        let at = |f: &str| Path::new(dir).join(f).to_string_lossy().into_owned();
        self.write(&at("Ayize.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"));
        self.write(&at("src/main.az"), BOM);
        self.write(&at("tests/a.az"), TESTE);
    }

    fn write(&self, file: &str, text: &str) {
        let p = self.0.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ayize"));
        c.args(args).current_dir(&self.0).env("AYIZE_HOME", self.0.join(".home")).env_remove("AYIZE_LANG");
        c
    }

    #[track_caller]
    fn run(&self, args: &[&str], code: i32) -> String {
        check(self.cmd(args).output().expect("ayize"), code)
    }
}

#[track_caller]
fn check(o: Output, code: i32) -> String {
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert_eq!(o.status.code(), Some(code), "{text}");
    text
}

// ── ayize ci ──

#[test]
fn com_tudo_bem_sai_uma_linha_por_passo() {
    let d = Dir::project("ok");
    assert_eq!(d.run(&["ci"], 0), "fmt    ok\nlint   ok\ntest   ok\n");
}

#[test]
fn os_tres_passos_correm_sempre_e_so_se_ve_o_que_falhou() {
    let d = Dir::project("falha");
    d.write("src/main.az", "fn main() {\n  print( 1 )\n}\n");
    d.write("tests/a.az", "fn test_soma() {\n    assert(1 + 1 == 3)\n}\n");
    let text = d.run(&["ci"], 1);
    assert!(text.starts_with("fmt    FAILED\nlint   ok\ntest   FAILED\n\n── fmt ──\n"), "{text}");
    assert!(text.contains("main.az: not formatted") && text.contains("FAIL test_soma") && !text.contains("── lint"), "{text}");
    assert!(text.ends_with("\nayize ci: 2 of 3 steps failed\n"), "{text}");
    // Só verifica: o ficheiro fica como estava.
    assert!(std::fs::read_to_string(d.0.join("src/main.az")).unwrap().contains("print( 1 )"));

    d.write("src/main.az", "fn main() {\n    print(nada)\n}\n");
    let text = d.run(&["ci"], 1);
    assert!(text.contains("lint   FAILED") && text.contains("nada") && text.contains("2 of 3"), "{text}");
}

#[test]
fn um_aviso_do_lint_nao_faz_falhar() {
    let d = Dir::project("aviso");
    d.write("src/main.az", "fn main() {\n    let mut x = 1\n    print(x)\n}\n");
    assert!(d.run(&["lint"], 0).contains("W0009"));
    assert_eq!(d.run(&["ci"], 0), "fmt    ok\nlint   ok\ntest   ok\n");
}

#[test]
fn sem_testes_falha_como_o_ayize_test() {
    let d = Dir::project("sem_testes");
    std::fs::remove_dir_all(d.0.join("tests")).unwrap();
    assert!(d.run(&["ci"], 1).contains("no tests found"));
}

#[test]
fn nunca_escreve_o_lock() {
    let d = Dir::project("lock");
    d.write("lib/Ayize.toml", "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nlib = \"src/lib.az\"\n");
    d.write("lib/src/lib.az", "fn um() {\n    return 1\n}\n");
    d.write("Ayize.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"lib\" }\n");
    let text = d.run(&["ci", "--offline"], 1);
    assert!(text.contains("Ayize.lock") && text.contains("--locked") && !d.0.join("Ayize.lock").exists(), "{text}");
    d.run(&["check"], 0);
    let lock = std::fs::read(d.0.join("Ayize.lock")).unwrap();
    d.run(&["ci", "--offline"], 0);
    assert_eq!(std::fs::read(d.0.join("Ayize.lock")).unwrap(), lock);
}

#[test]
fn num_workspace_corre_todos_ou_o_do_p() {
    let d = Dir::new("ws");
    d.write("Ayize.toml", "[workspace]\nmembers = [\"um\", \"dois\"]\n");
    d.package("um", "um");
    d.package("dois", "dois");
    d.run(&["ci"], 0);
    d.write("dois/tests/a.az", "fn test_mau() {\n    assert(false)\n}\n");
    assert!(d.run(&["ci"], 1).contains("failed in: dois"));
    d.run(&["ci", "-p", "um"], 0);
    d.run(&["ci", "-p", "dois"], 1);
    assert!(d.run(&["ci", "-p", "tres"], 1).contains("tres"));
}

#[test]
fn um_erro_do_projecto_diz_se_uma_vez() {
    let d = Dir::new("manifesto");
    assert!(d.run(&["ci"], 1).contains("not inside a project"));
    d.write("Ayize.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencias]\n");
    let text = d.run(&["ci"], 1);
    assert_eq!(text.matches("dependencias").count(), 1, "{text}");
}

// ── Extensões ──

/// Um `ayize-<name>` que escreve os argumentos e o `AYIZE`, e sai com 7. Quem o escreve é outro processo: um
/// `fork` de outro teste, a meio da escrita, herdava o ficheiro aberto, e o Linux recusava executá-lo (ETXTBSY).
#[cfg(unix)]
fn extension(d: &Dir, dir: &str, name: &str) {
    let dir = d.0.join(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let script = "#!/bin/sh\necho \"ext:$#:$1:$2\"\necho \"exe:$AYIZE\"\nexit 7\n";
    let ok = Command::new("sh")
        .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh", script])
        .arg(dir.join(format!("ayize-{name}")))
        .status()
        .unwrap();
    assert!(ok.success());
}

#[cfg(unix)]
#[test]
fn a_extensao_recebe_os_argumentos_e_da_o_codigo_de_saida() {
    let d = Dir::new("ext");
    extension(&d, "bin", "foo");
    let run = |args: &[&str], code| check(d.cmd(args).env("PATH", d.0.join("bin")).output().unwrap(), code);
    let text = run(&["foo", "a b", "--help"], 7);
    assert!(text.starts_with("ext:2:a b:--help\n"), "{text}");
    let exe = text.lines().find_map(|l| l.strip_prefix("exe:")).unwrap();
    assert_eq!(Path::new(exe).canonicalize().unwrap(), Path::new(env!("CARGO_BIN_EXE_ayize")).canonicalize().unwrap());

    // Uma flag antes do nome perdia-se.
    assert!(run(&["--edition", "2026", "foo"], 2).contains("write `ayize foo` first"));
}

#[cfg(unix)]
#[test]
fn os_comandos_do_ayize_ganham_sempre() {
    let d = Dir::new("ganham");
    for name in ["check", "help", "ci"] {
        extension(&d, "bin", name);
    }
    for (args, code) in [(&["check", "--nada"][..], 2), (&["help"], 0), (&["ci"], 1)] {
        let text = check(d.cmd(args).env("PATH", d.0.join("bin")).output().unwrap(), code);
        assert!(!text.contains("ext:"), "{text}");
    }
}

#[cfg(unix)]
#[test]
fn so_se_procura_nas_entradas_absolutas_do_path() {
    let d = Dir::project("path");
    for dir in [".", "bin", "vendor/lib", "ayize_modules/lib"] {
        extension(&d, dir, "foo");
    }
    d.write("outra/ayize-foo", "sem permissão para executar\n");
    let outra = d.0.join("outra");
    for path in [String::new(), ".".into(), "bin".into(), format!(":bin::{}", outra.display())] {
        let text = check(d.cmd(&["foo"]).env("PATH", &path).output().unwrap(), 2);
        assert!(text.contains("unrecognized subcommand 'foo'"), "PATH={path}: {text}");
    }
    // A sugestão do comando parecido continua.
    assert!(d.run(&["chek"], 2).contains("check"));
}
