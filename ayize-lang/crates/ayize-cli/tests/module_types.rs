//! A identidade dos tipos entre módulos (AEP-0075 §3): um tipo é o do ficheiro que o declara. Aqui estão os
//! erros de execução; os programas que correm estão em `conformance/93-tipos-de-modulos-homonimos.az`.

use std::path::PathBuf;
use std::process::Command;

/// Corre `main.az` num projecto novo com estes ficheiros. Devolve (código, stdout + stderr).
fn run(name: &str, files: &[(&str, &str)]) -> (i32, String) {
    run_with(name, files, &[])
}

fn run_with(name: &str, files: &[(&str, &str)], env: &[(&str, &str)]) -> (i32, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("module_types").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (path, src) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, src).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_ayize")).args(["run", "main.az"]).current_dir(&dir).envs(env.iter().copied()).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!text.contains('\u{1}'), "a marca interna do módulo apareceu:\n{text}");
    (out.status.code().unwrap_or(-1), text)
}

const UTIL_A: &str = "struct T { a: int }\nfn novo(a: int) -> T => T { a: a }\nfn le(t: T) -> int => t.a\n";
const UTIL_B: &str = "struct T { b: string }\nimpl T { fn nada(self) => 1 }\nfn novo(b: string) -> T => T { b: b }\n";
const MA: &str = "import util\nfn cria() => util.novo(1)\nfn le(t) => util.le(t)\n";
const MB: &str = "import util\nfn cria() => util.novo(\"x\")\nfn tipo() => util.T\n";

/// `body` corre num `main` que importa `imports`, dos quais `ma` e `mb` têm um `util.az` cada um.
fn homonyms(name: &str, imports: &[&str], body: &str) -> (i32, String) {
    let imports: String = imports.iter().map(|m| format!("import {m}\n")).collect();
    let main = format!("{imports}\nfn main() {{\n    {body}\n}}\n");
    run(name, &[
        ("main.az", main.as_str()),
        ("ayize_modules/ma/src/ma.az", MA),
        ("ayize_modules/ma/src/util.az", UTIL_A),
        ("ayize_modules/mb/src/mb.az", MB),
        ("ayize_modules/mb/src/util.az", UTIL_B),
    ])
}

#[test]
fn o_erro_entre_tipos_homonimos_diz_o_ficheiro_de_cada_um() {
    let (code, out) = homonyms("ficheiros", &["ma", "mb"], "print(ma.le(mb.cria()))");
    assert_ne!(code, 0, "{out}");
    assert!(
        out.contains(
            "[E0554] `le`: parameter `t` expects util.T (ayize_modules/ma/src/util.az), \
             got struct util.T (ayize_modules/mb/src/util.az)"
        ),
        "{out}"
    );
}

#[test]
fn com_um_so_tipo_na_mensagem_basta_o_nome() {
    let (code, out) = homonyms("um_so", &["ma", "mb"], "ma.cria()\n    print(mb.cria().falta)");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("[E0541] struct `util.T` has no field `falta`"), "{out}");
    let (_, out) = homonyms("json", &["json", "ma", "mb"], "ma.cria()\n    print(json.parse(\"\\{\\\"z\\\": 1\\}\", mb.tipo()))");
    assert!(out.contains("missing field `b` of util.T"), "{out}");
}

#[test]
fn um_enum_de_outro_modulo_nao_e_o_do_programa() {
    let (code, out) = run("enum", &[
        ("main.az", "import lib\nenum Cor { Lisa }\nfn f(c: Cor) -> int => 1\nfn main() {\n    print(f(Lisa))\n    print(f(lib.lisa()))\n}\n"),
        ("lib.az", "enum Cor { Lisa }\nfn lisa() -> Cor => Lisa\n"),
    ]);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("[E0554] `f`: parameter `c` expects Cor, got enum lib.Cor"), "{out}");
}

/// `AYIZE_MODULE_PATH` é como a CLI liga o nome de uma dependência ao ficheiro de entrada dela.
#[test]
fn um_ficheiro_importado_com_dois_nomes_tem_um_so_tipo() {
    let files = [
        ("main.az", "import lib\nimport pac\nfn main() {\n    print(lib.novo(1) == pac.novo(1), lib.le(pac.novo(2)), pac.novo(3))\n}\n"),
        ("lib.az", "struct P { x: int }\nfn novo(x: int) -> P => P { x: x }\nfn le(p: P) -> int => p.x\n"),
    ];
    let (code, out) = run_with("dois_nomes", &files, &[("AYIZE_MODULE_PATH", "pac=lib.az")]);
    assert_eq!((code, out.trim()), (0, "true 2 lib.P { x: 3 }"));
}

const LIB: &str = "struct P { x: int }\nstruct Conta { dono: string, _saldo: int }\nenum Cor { Verde, Tom(int) }\n\
    enum Ok2 { Ok(int) }\nfn conta() -> Conta => Conta { dono: \"Ana\", _saldo: 1 }\nfn p() -> P => P { x: 1 }\n\
    fn tom(n: int) -> Cor => Tom(n)\nfn eh_tom(c: dyn) -> bool => match c { Tom(_) => true, _ => false }\n";

fn with_lib(name: &str, decls: &str, body: &str) -> (i32, String) {
    let main = format!("import lib\n{decls}\nfn main() {{\n    {body}\n}}\n");
    run(name, &[("main.az", main.as_str()), ("lib.az", LIB)])
}

#[test]
fn um_campo_privado_nao_se_usa_de_fora() {
    for (i, body) in [
        "print(lib.conta()._saldo)",
        "let c = lib.conta()\n    c._saldo = 2",
        "let c = lib.conta()\n    c._saldo += 2",
        "print([lib.conta()].map(fn(c) => c._saldo))",
    ]
    .iter()
    .enumerate()
    {
        let (code, out) = with_lib(&format!("privado_{i}"), "", body);
        assert_ne!(code, 0, "{body}\n{out}");
        assert!(out.contains("[E0557] the field `lib.Conta._saldo` is private to module `lib`"), "{body}\n{out}");
    }
}

#[test]
fn um_campo_privado_do_programa_usa_se_no_programa() {
    let (code, out) = with_lib("privado_meu", "struct M { _a: int }", "let m = M { _a: 1 }\n    m._a += lib.p().x\n    print(m._a)");
    assert_eq!((code, out.trim()), (0, "2"));
}

#[test]
fn as_anotacoes_com_prefixo_verificam_se_ao_correr() {
    let (code, out) = with_lib("anota", "fn f(c: lib.Cor) -> int => 1", "print(f(lib.p()))");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("[E0554] `f`: parameter `c` expects lib.Cor, got struct lib.P"), "{out}");
    let (code, out) = with_lib("campo", "", "let x: dyn = \"a\"\n    print(lib.P { x: x })");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("[E0556]"), "{out}");
}

/// O módulo não pode casar com a variante homónima de quem o usa.
#[test]
fn a_variante_sem_prefixo_num_modulo_e_a_do_modulo() {
    let (code, out) = with_lib("variante", "enum Meu { Tom(int) }", "print(lib.eh_tom(Tom(1)), lib.eh_tom(lib.tom(1)), lib.eh_tom(lib.Tom(1)))");
    assert_eq!((code, out.trim()), (0, "false true true"));
}

/// Nos workers os padrões resolvem-se com os nomes do módulo de cada função.
#[test]
fn nos_workers_os_nomes_querem_dizer_o_mesmo() {
    let decls = "import parallel\nenum Meu { Tom(int) }\nfn minha(c: dyn) -> int => match c { Tom(_) => 1, lib.Tom(_) => 2, _ => 3 }";
    let body = "let xs: list<dyn> = [Tom(1), lib.Tom(1), lib.Verde]\n    \
        print(parallel.map(xs, minha), parallel.map(xs, lib.eh_tom), parallel.map(xs, fn(c) => minha(c) * 10))";
    let (code, out) = with_lib("workers", decls, body);
    assert_eq!((code, out.trim()), (0, "[1, 2, 3] [false, true, false] [10, 20, 30]"));
}
