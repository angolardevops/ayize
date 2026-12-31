//! Gerir um projecto (AEP-0068 §1, §2, §4 e §6): o manifesto estrito, `new`, `remove`, `clean`, e o `check`, o
//! `lint` e o `fmt` do projecto inteiro.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ayize_project_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d.canonicalize().unwrap())
    }

    fn write(&self, file: &str, text: &str) {
        let p = self.0.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.0.join(file)).unwrap_or_default()
    }

    /// Corre `ayize` em `cwd`: `(sucesso, stdout + stderr)`.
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

    /// Um pacote biblioteca em `name/`, com mais linhas em `[package]` e no fim.
    fn lib(&self, name: &str, package: &str, rest: &str) {
        self.write(&format!("{name}/Ayize.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"1.5.0\"\nlib = \"src/{name}.az\"\n{package}\n{rest}"));
        self.write(&format!("{name}/src/{name}.az"), "fn v() { return 7 }\n");
    }
}

fn app(extra_package: &str, rest: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n{extra_package}\n{rest}")
}

const MAIN: &str = "fn main() { print(\"correu\") }\n";

#[test]
fn uma_chave_desconhecida_no_projecto_e_erro_em_todos_os_comandos() {
    let d = Dir::new("chaves");
    d.write("app/src/main.az", MAIN);
    for (toml, needles) in [
        (app("", "[dependecies]\n"), ["unknown key `dependecies`", "did you mean `dependencies`?"]),
        (app("versoin = \"1\"", ""), ["unknown key `versoin` in [package]", "did you mean `version`?"]),
        (app("", "[dependencies]\nc = { path = \"../c\", tga = \"v1.0.0\" }\n"), ["unknown key `tga` in dependency `c`", "did you mean `tag`?"]),
        (app("", "[scripts]\n"), ["unknown key `scripts`", "[tool.<name>]"]),
    ] {
        d.write("app/Ayize.toml", &toml);
        for cmd in ["run", "check", "lint", "fmt", "test", "build", "tree", "update", "vendor", "publish"] {
            d.fails("app", &[cmd], &needles);
        }
    }
    d.write("app/Ayize.toml", &app("", "[tool.x]\nlivre = 1\n"));
    assert!(d.ok("app", &["run"]).contains("correu"));
}

#[test]
fn uma_chave_desconhecida_numa_dependencia_e_ignorada() {
    let d = Dir::new("chaves_dep");
    d.lib("c", "nova = 1", "[futuro]\nx = 1\n");
    d.write("app/Ayize.toml", &app("", "[dependencies]\nc = { path = \"../c\" }\n"));
    d.write("app/src/main.az", "import c\nfn main() { print(c.v()) }\n");
    assert!(d.ok("app", &["run"]).contains('7'));
}

#[test]
fn a_versao_minima_da_toolchain_vale_no_projecto_e_nas_dependencias() {
    let d = Dir::new("minima");
    d.write("app/src/main.az", "sintaxe de amanhã\n");
    // antes das chaves: um manifesto mais novo pode ter algumas que este ayize não conhece.
    d.write("app/Ayize.toml", &app("ayize = \"99.0.0\"", "[futuro]\n"));
    for cmd in ["run", "check", "test", "build"] {
        d.fails("app", &[cmd], &["this project requires ayize 99.0.0 or newer", env!("CARGO_PKG_VERSION")]);
    }
    d.write("app/src/main.az", MAIN);
    d.write("app/Ayize.toml", &app(concat!("ayize = \"", env!("CARGO_PKG_VERSION"), "\""), ""));
    d.ok("app", &["run"]);
    d.write("app/Ayize.toml", &app("ayize = \">=1\"", ""));
    d.fails("app", &["run"], &["`ayize` is the minimum toolchain version"]);

    d.lib("c", "ayize = \"99.0.0\"", "");
    d.write("app/Ayize.toml", &app("", "[dependencies]\nc = { path = \"../c\" }\n"));
    d.fails("app", &["run"], &["`c` v1.5.0 requires ayize 99.0.0 or newer", "older version of `c`"]);
}

#[test]
fn new_aceita_a_pasta_actual_e_um_caminho() {
    let d = Dir::new("new");
    d.write("calc/LEIA.md", "olá");
    d.write("calc/.gitignore", "/segredo\n/build/\n");
    let text = d.ok("calc", &["new", "."]);
    assert!(text.contains("project 'calc' created") && text.contains("add to .gitignore: /ayize_modules/"), "{text}");
    assert_eq!((d.read("calc/LEIA.md").as_str(), d.read("calc/.gitignore").as_str()), ("olá", "/segredo\n/build/\n"));
    assert!(d.ok("calc", &["run"]).contains("Olá, Ayize!"));
    // uma segunda vez não altera nada.
    d.write("calc/src/main.az", MAIN);
    d.fails("calc", &["new", "."], &["Ayize.toml already exists"]);
    assert_eq!(d.read("calc/src/main.az"), MAIN);

    d.ok("", &["new", "a/b"]);
    assert!(d.read("a/b/Ayize.toml").contains("name = \"b\""));
    assert_eq!(d.read("a/b/.gitignore"), "/build/\n/ayize_modules/\n/.ayize/\n");
    // um ficheiro de entrada que já lá esteja também não é tocado.
    d.write("so_main/src/main.az", MAIN);
    d.fails("so_main", &["new", "."], &["main.az already exists"]);
    assert!(!d.0.join("so_main/Ayize.toml").exists());
}

#[test]
fn new_recusa_nomes_que_nao_se_podem_usar() {
    let d = Dir::new("nomes");
    d.fails("", &["new", "meu-pacote", "--lib"], &["`meu-pacote` cannot be imported", "ayize new meu_pacote --lib"]);
    d.fails("", &["new", "match", "--lib"], &["`match` cannot be imported"]);
    d.fails("", &["new", "json", "--lib"], &["`json` is a stdlib module"]);
    d.fails("", &["new", "1 x"], &["not a package name", "ayize new 1_x"]);
    assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 0, "um erro não cria nada");
    d.ok("", &["new", "meu-programa"]);
    d.ok("", &["new", "meu_pacote", "--lib"]);
    d.ok("meu_pacote", &["check"]);
}

#[test]
fn remove_tira_a_dependencia_e_conserva_o_manifesto() {
    let d = Dir::new("remove");
    d.lib("d", "", "");
    d.lib("c", "", "[dependencies]\nd = { path = \"../d\" }\n");
    let toml = app("", "# as minhas\n[dependencies]\n# a do costume\nc = { path = \"../c\" }\n\n[tool.x]\na = 1\n");
    d.write("app/Ayize.toml", &toml);
    d.write("app/src/main.az", "import c\nfn main() { print(c.v()) }\n");
    d.ok("app", &["run"]);
    d.fails("app", &["remove", "d"], &["`d` is not in Ayize.toml: it is a dependency of `c`"]);
    d.fails("app", &["remove", "zz"], &["`zz` is not a dependency of this project"]);
    assert_eq!(d.read("app/Ayize.toml"), toml);

    let text = d.ok("app/src", &["remove", "c"]);
    assert!(text.contains("removed `c`") && text.contains("src/main.az still imports it"), "{text}");
    assert_eq!(d.read("app/Ayize.toml"), toml.replace("c = { path = \"../c\" }\n", ""));
    assert!(!d.read("app/Ayize.lock").contains("[[package]]"));
    // a ligação antiga também sai: o `import` não pode continuar a funcionar.
    d.fails("app", &["run"], &["E0426"]);
    assert!(d.read("c/src/c.az").contains("fn v()"), "o pacote local fica");
}

#[test]
fn clean_so_apaga_o_que_o_ayize_volta_a_criar() {
    let d = Dir::new("clean");
    d.lib("c", "", "");
    d.write("app/Ayize.toml", &app("", "[dependencies]\nc = { path = \"../c\" }\n"));
    d.write("app/src/main.az", MAIN);
    d.write("app/vendor/nota", "fica");
    d.write(".home/cache/git/nota", "fica");
    d.write("app/build/x/y", "sai");
    d.ok("app", &["run"]);
    let text = d.ok("app/src", &["clean"]);
    assert!(text.contains("removed build, ayize_modules"), "{text}");
    assert!(!d.0.join("app/build").exists() && !d.0.join("app/ayize_modules").exists());
    for f in ["app/vendor/nota", ".home/cache/git/nota", "app/Ayize.lock", "c/src/c.az"] {
        assert!(d.0.join(f).exists(), "apagou {f}");
    }
    assert!(d.ok("app", &["clean"]).contains("nothing to clean"));
    d.fails("c/..", &["clean"], &["not inside a project"]);
}

#[cfg(unix)]
#[test]
fn clean_nao_segue_ligacoes_simbolicas() {
    let d = Dir::new("clean_link");
    d.write("app/Ayize.toml", &app("", ""));
    d.write("fora/precioso", "fica");
    std::os::unix::fs::symlink(d.0.join("fora"), d.0.join("app/build")).unwrap();
    d.ok("app", &["clean"]);
    assert!(!Path::new(&d.0.join("app/build")).is_symlink());
    assert_eq!(d.read("fora/precioso"), "fica");
}

/// Um projecto com um erro de sintaxe num ficheiro que ninguém importa, e um aviso noutro.
fn com_erros(name: &str) -> Dir {
    let d = Dir::new(name);
    d.write("app/Ayize.toml", &app("", ""));
    d.write("app/src/main.az", MAIN);
    d.write("app/src/mau.az", "fn f( {\n");
    d.write("app/src/sub/x.az", "fn f(a: int) -> int {\n    let mut t = a\n    return t\n}\n");
    d.write("app/tests/t.az", "fn test_a() { print(naoexiste) }\n");
    d.write("app/vendor/v/src/v.az", "fn f( {\n");
    d.write("app/build/b.az", "fn f( {\n");
    d
}

#[test]
fn check_e_lint_veem_o_projecto_inteiro_e_nao_param_no_primeiro_erro() {
    let d = com_erros("check");
    for cmd in ["check", "lint"] {
        // de uma subpasta, e pela ordem do caminho.
        let (ok, text) = d.ayize("app/src/sub", &[cmd]);
        assert!(!ok, "{text}");
        let at = |n: &str| text.find(n).unwrap_or_else(|| panic!("{cmd}: falta `{n}`:\n{text}"));
        at("src/mau.az");
        at("W0009");
        at("E0425");
        at("4 files: 2 error(s), 1 warning(s)");
        assert!(!text.contains("vendor") && !text.contains("build"), "{text}");
    }
    let text = d.ayize("app", &["check"]).1;
    let order = ["src/mau.az", "src/sub/x.az", "tests/t.az"].map(|f| text.find(f).expect(f));
    assert!(order.is_sorted(), "{text}");
    // o `run` só vê o que o programa alcança.
    assert!(d.ok("app", &["run"]).contains("correu"));

    // só avisos: não falha.
    d.write("app/src/mau.az", MAIN);
    d.write("app/tests/t.az", MAIN);
    for cmd in ["check", "lint"] {
        assert!(d.ok("app", &[cmd]).contains("4 files: 0 error(s), 1 warning(s)"));
    }
}

#[test]
fn check_lint_e_fmt_aceitam_uma_pasta_ou_um_ficheiro() {
    let d = com_erros("pasta");
    for cmd in ["check", "lint", "fmt"] {
        d.fails("app", &[cmd, "src"], &["src/mau.az", "3 files"]);
        d.ok("app", &[cmd, "src/sub"]);
        d.ok("app", &[cmd, "src/sub/x.az"]);
        // um caminho enganado nunca é «sem problemas».
        d.write("app/vazia/nota.txt", "");
        d.fails("app", &[cmd, "vazia"], &["no .az files in vazia"]);
        d.fails("app", &[cmd, "naoha.az"], &["naoha.az"]);
        d.fails("", &[cmd], &["no Ayize.toml here or above", &format!("ayize {cmd} src/")]);
    }
}

#[test]
fn o_lint_diz_o_ficheiro_e_a_linha() {
    let d = com_erros("lint_linha");
    assert!(d.ok("app", &["lint", "src/sub/x.az"]).contains("src/sub/x.az:2: [W0009] warning: "));
}

#[test]
fn um_import_que_nao_existe_e_erro_no_check_e_no_lint() {
    let d = Dir::new("imports");
    d.lib("c", "", "");
    d.write("app/Ayize.toml", &app("", "[dependencies]\nc = { path = \"../c\" }\n"));
    d.write("app/src/util.az", "fn dobro(n: int) -> int { return n * 2 }\n");
    // stdlib, vizinho, dependência (com alias), e um teste que importa de `src/`: tudo existe, num clone limpo.
    let main = "import math\nimport util\nimport c as k\nfn main() { print(math.floor(1.5), util.dobro(1), k.v()) }\n";
    d.write("app/src/main.az", main);
    d.write("app/tests/t.az", "import util\nfn test_a() { assert(util.dobro(1) == 2) }\n");
    d.ok("app", &["check"]);
    let _ = std::fs::remove_dir_all(d.0.join("app/ayize_modules"));
    d.ok("app", &["lint", "src/main.az"]);

    d.write("app/src/main.az", &format!("import math\nimport naoexiste\n{}", "fn main() { print(math.floor(1.5), naoexiste.f()) }\n"));
    d.fails("app", &["check"], &["line 2", "import naoexiste", "[E0426] error: module `naoexiste`: not found"]);
    d.fails("app", &["lint"], &["src/main.az:2: [E0426] error: module `naoexiste`: not found"]);
    d.fails("app", &["run"], &["E0426"]);
    d.write("app/src/main.az", "import serve\nfn main() { serve.x() }\n");
    d.fails("app", &["check"], &["E0426", "`serve` was removed", "http.serve"]);
}

/// `tests/calc.az` com `import calc`: o ficheiro ao lado ganha a `src/calc.az`, e é ele próprio.
#[test]
fn um_ficheiro_que_se_importa_a_si_proprio_e_e0427_em_todos_os_comandos() {
    let d = Dir::new("ciclo_proprio");
    d.write("app/Ayize.toml", &app("", ""));
    d.write("app/src/main.az", MAIN);
    d.write("app/src/calc.az", "fn dobro(x: int) -> int {\n    return x + x\n}\n");
    let test = "import calc\n\nfn test_dobro() {\n    assert(calc.dobro(3) == 6)\n}\n";
    d.write("app/tests/calc.az", test);
    let msg = "circular import of module `calc`: `tests/calc.az` imports itself";
    let hint = "hint: a module next to the file is found first";
    d.fails("app", &["check"], &["File \"tests/calc.az\", line 1", "^^^^^^^^^^^", &format!("[E0427] error: {msg}"), hint, "3 files: 1 error(s)"]);
    d.fails("app", &["lint"], &[&format!("tests/calc.az:1: [E0427] error: {msg}")]);
    d.fails("app", &["test"], &["E0427", msg]);
    d.fails("app", &["run", "tests/calc.az"], &["[E0427]", msg, hint]);
    for cmd in ["check", "lint"] {
        d.fails("app", &[cmd, "--format", "json"], &[
            &format!("\"file\":\"tests/calc.az\",\"severity\":\"error\",\"code\":\"E0427\",\"message\":\"{msg}\",\"line\":1,\"column\":1,\"end_line\":1,\"end_column\":12,\"hint\":\"a module"),
            "\"ok\":false,\"files\":3,\"errors\":1",
        ]);
    }
    // A sugestão resolve.
    std::fs::remove_file(d.0.join("app/tests/calc.az")).unwrap();
    d.write("app/tests/calc_test.az", test);
    d.ok("app", &["check"]);
    d.ok("app", &["test"]);
}

#[test]
fn fmt_reescreve_o_projecto_e_deixa_intacto_o_que_nao_passa_no_parser() {
    let d = com_erros("fmt");
    let ugly = "fn   test_a( ){return 1}\n";
    d.write("app/tests/t.az", ugly);
    d.ok("app", &["fmt", "src/main.az"]);
    // o `--check` nomeia todos e não escreve.
    d.fails("app", &["fmt", "--check"], &["tests/t.az: not formatted", "src/mau.az", "4 files: 2 failed"]);
    assert_eq!(d.read("app/tests/t.az"), ugly);

    let (ok, text) = d.ayize("app/src", &["fmt"]);
    assert!(!ok && text.contains("formatted: tests/t.az") && text.contains("src/mau.az\", line 1"), "{text}");
    assert!(!text.contains("formatted: src/main.az"), "só nomeia o que mudou: {text}");
    assert_eq!(d.read("app/src/mau.az"), "fn f( {\n");
    assert_eq!(d.read("app/vendor/v/src/v.az"), "fn f( {\n");
    assert_ne!(d.read("app/tests/t.az"), ugly);

    d.write("app/src/mau.az", "");
    d.ok("app", &["fmt"]);
    assert!(d.ok("app", &["fmt", "--check"]).contains("✓ 4 files formatted"));
}

/// Só o stdout: `(sucesso, linhas)`.
fn json_lines(d: &Dir, args: &[&str]) -> (bool, Vec<String>) {
    let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(args)
        .current_dir(d.0.join("app"))
        .env("AYIZE_HOME", d.0.join(".home"))
        .env_remove("AYIZE_LANG")
        .output()
        .expect("ayize");
    (o.status.success(), String::from_utf8(o.stdout).expect("utf-8").lines().map(String::from).collect())
}

#[test]
fn format_json_tem_um_objecto_por_linha_e_o_resumo_no_fim() {
    let d = Dir::new("json");
    d.write("app/Ayize.toml", &app("", ""));
    d.write("app/src/main.az", MAIN);
    // a coluna conta caracteres, e não bytes.
    d.write("app/src/a.az", "fn f() {\n    print(\"é\", b)\n}\n");
    d.write("app/src/fim.az", "fn f() {\n    print(1)\n");
    d.write("app/src/nota.az", "@zz\nfn f() {}\n");
    d.write("app/src/w.az", "fn f(a: int) -> int {\n    let mut t = a\n    return t\n}\n");
    std::fs::write(d.0.join("app/src/x.az"), [0xff]).unwrap();
    for cmd in ["check", "lint"] {
        let (ok, lines) = json_lines(&d, &[cmd, "--format", "json"]);
        assert!(!ok);
        assert_eq!(lines.len(), 6, "{lines:#?}");
        assert_eq!(lines[0], r#"{"type":"diagnostic","file":"src/a.az","severity":"error","code":"E0425","message":"name `b` is not in scope","line":2,"column":16,"end_line":2,"end_column":17,"hint":null}"#);
        // uma `}` em falta aponta para o fim do ficheiro; a sintaxe não tem código.
        assert!(lines[1].contains(r#""code":null,"message":"missing `}`"#) && lines[1].contains(r#""line":2,"column":12"#), "{}", lines[1]);
        assert!(lines[2].contains(r#""code":"E0618","message":"annotation"#), "{}", lines[2]);
        assert!(lines[3].contains(r#""severity":"warning","code":"W0009""#), "{}", lines[3]);
        assert!(lines[4].contains("src/x.az") && lines[4].contains(r#""line":null,"column":null,"end_line":null,"end_column":null"#), "{}", lines[4]);
        assert_eq!(lines[5], format!(r#"{{"type":"summary","schema":1,"command":"{cmd}","ok":false,"files":6,"errors":4,"warnings":1}}"#));

        // só avisos: sai com 0, como no texto.
        let (ok, lines) = json_lines(&d, &[cmd, "src/w.az", "--format=json"]);
        assert!(ok && lines.len() == 2 && lines[1].contains(r#""ok":true"#), "{lines:?}");
        // um ficheiro que não existe é um diagnóstico; uma pasta sem `.az` não tem o que resumir.
        assert_eq!(json_lines(&d, &[cmd, "naoha.az", "--format", "json"]).1.len(), 2);
        d.write("app/vazia/n.txt", "");
        assert_eq!(json_lines(&d, &[cmd, "vazia", "--format", "json"]), (false, vec![]));
    }

    // cada linha é aceite pelo `json.parse` da própria Ayize.
    let (_, lines) = json_lines(&d, &["check", "--format", "json"]);
    d.write("saida.txt", &lines.join("\n"));
    d.write("ler.az", "import io\nimport json\nfn main() {\n    for l in io.read_lines(\"saida.txt\")? { print(json.parse(l)?[\"type\"]) }\n}\n");
    assert_eq!(d.ok("", &["run", "ler.az"]).matches("diagnostic").count(), 5);
}
