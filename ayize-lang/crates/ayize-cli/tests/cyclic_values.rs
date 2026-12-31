//! Dados que se contêm a si próprios, ou demasiado fundos: um erro com código, e não o fim do processo.

use std::process::Command;

fn run(tag: &str, files: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let d = std::env::temp_dir().join(format!("ayize-cyclic-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    for (f, text) in files {
        std::fs::write(d.join(f), text).unwrap();
    }
    let o = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").arg(d.join("m.az")).output().unwrap();
    let _ = std::fs::remove_dir_all(&d);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (o.status.code(), text(&o.stdout), text(&o.stderr))
}

#[test]
fn dados_ciclicos_dao_um_erro() {
    let cases = [
        ("json", "import json", "let m: map<string, dyn> = {\"a\": 1}\n m[\"eu\"] = [m]\n print(json.to_string(m))", "[E0535]"),
        ("yaml", "import yaml", "let m: map<string, dyn> = {\"a\": 1}\n m[\"eu\"] = m\n print(yaml.to_string(m))", "[E0535]"),
        ("queue", "import queue", "let a: list<dyn> = [1]\n a.push({\"x\": a})\n let q = queue.new()\n q <- a", "E0571"),
        ("fundo", "import json", "let mut a: dyn = []\n for _i in 0..5000 { a = [a] }\n print(json.to_string(a))", "deeper than 256"),
    ];
    for (tag, import, body, want) in cases {
        let (code, _, err) = run(tag, &[("m.az", &format!("{import}\nfn main() {{\n {body}\n}}\n"))]);
        assert_eq!(code, Some(1), "{tag}: {err}");
        assert!(err.contains(want), "{tag}: {err}");
    }
}

/// O mesmo valor duas vezes não é um ciclo.
#[test]
fn valores_partilhados_continuam_a_passar() {
    let src = "import json\nimport queue\nfn main() {\n let a = [1]\n let b: map<string, dyn> = {\"x\": a, \"y\": [a, a]}\n print(json.to_string(b))\n let q = queue.new()\n q <- b\n print(<- q)\n}\n";
    let (code, out, err) = run("partilha", &[("m.az", src)]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "{\"x\":[1],\"y\":[[1],[1]]}\n{x: [1], y: [[1], [1]]}\n");
}

/// O handler de um módulo com o nome de uma função do programa: antes corria a do programa.
#[test]
fn http_serve_nao_troca_o_handler_de_um_modulo() {
    let main = "import http\nimport util\nfn app(_req: dyn) -> string { return \"main\" }\nfn main() {\n print(app(1))\n http.serve(\"127.0.0.1:0\", util.app)?\n}\n";
    let (code, _, err) = run("http", &[("m.az", main), ("util.az", "fn app(_req: dyn) -> string { return \"util\" }\n")]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("of the main program"), "{err}");
}
