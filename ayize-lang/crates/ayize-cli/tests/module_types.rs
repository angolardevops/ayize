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
        ("main.az", "import lib\nenum Cor { Lisa }\nfn f(c: Cor) => 1\nfn main() {\n    print(f(Lisa))\n    print(f(lib.lisa()))\n}\n"),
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
