//! O contrato de modelo no `ayize check` (AEP-0069): o que se sabe pelos tipos recusa-se antes de correr, com o
//! mesmo código que em execução. O que corre bem está em `conformance/93-contrato-de-modelo.az`.

use std::path::PathBuf;
use std::process::Command;

fn file(name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ayize-model-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a pasta do teste");
    let path = dir.join("main.az");
    std::fs::write(&path, src).expect("escrever o programa");
    path
}

/// O estado de saída e tudo o que `ayize <cmd>` escreve.
fn ayize(cmd: &str, path: &PathBuf) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg(cmd)
        .arg(path)
        .output()
        .expect("correr o ayize");
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

const MODELS: &str = "struct Both { n: int }
impl Both {
    fn predict(self, _x: dyn) -> int { return self.n }
    fn generate(self, _p: list<int>, _m: int, _t: float, _s: int) -> list<int> { return [self.n] }
}
struct Short { n: int }
impl Short { fn predict(self) -> int { return self.n } }
fn typed(m: Predictor) -> dyn { return infer m on 1 }
";

/// O `check` e o `run` recusam `line` com `code` e com `text`.
fn refused(name: &str, line: &str, code: &str, text: &str) {
    let path = file(name, &format!("{MODELS}fn main() {{\n    let b = Both {{ n: 1 }}\n    let s = Short {{ n: 1 }}\n    print(b, s)\n    {line}\n}}\n"));
    for cmd in ["check", "run"] {
        let (ok, out) = ayize(cmd, &path);
        assert!(
            !ok && out.contains(code) && out.contains(text),
            "`ayize {cmd}` com `{line}`:\n{out}"
        );
    }
}

#[test]
fn o_check_recusa_um_modelo_sem_o_metodo() {
    refused(
        "infer",
        "print(infer s on 1)",
        "E0543",
        "its `predict` takes 0 argument(s)",
    );
    refused(
        "embed",
        "print(embed s on 1)",
        "E0543",
        "it has no `embed(input)`",
    );
    refused(
        "train",
        "print(train b { data: [1], steps: 1 })",
        "E0543",
        "it has no `train(data, config)`",
    );
}

#[test]
fn predict_e_generate_no_mesmo_modelo_sao_ambiguos() {
    refused(
        "ambiguo",
        "print(infer b on 1)",
        "E0630",
        "`predict` and `generate`",
    );
    // Dentro de uma interpolação, que é lida à parte.
    refused(
        "interpolado",
        "print(\"${infer b on 1}\")",
        "E0630",
        "`predict` and `generate`",
    );
}

#[test]
fn o_tipo_declarado_resolve_a_ambiguidade() {
    let path = file("declarado", &format!("{MODELS}fn text(m: Predictor) -> string {{ return \"${{infer m on 1}}\" }}\nfn main() {{\n    let b: Predictor = Both {{ n: 7 }}\n    print(typed(b), text(b), infer b on 1)\n    print(Short {{ n: 1 }})\n}}\n"));
    let (ok, out) = ayize("run", &path);
    assert!(ok && out.contains("7 7 7"), "{out}");
}

#[test]
fn os_structs_da_biblioteca_conferem_se_no_check() {
    refused(
        "campo",
        "print(TrainConfig { stesp: 1 })",
        "E0556",
        "no field `stesp`",
    );
    refused(
        "falta",
        "print(TrainResult { loss: 1.0 })",
        "E0556",
        "missing field(s): first_loss",
    );
}

#[test]
fn um_impl_de_um_contrato_builtin_e_verificado() {
    let src = "struct A { n: int }\nimpl Trainable for A { fn train(self, _data: dyn) -> int { return self.n } }\nfn main() { print(A { n: 1 }) }\n";
    let (ok, out) = ayize("check", &file("impl", src));
    assert!(
        !ok && out.contains("E0560")
            && out.contains("`train` takes 1 argument(s), and the contract has 2"),
        "{out}"
    );
}

/// Um tipo do programa com o nome de um contrato builtin ganha-lhe.
#[test]
fn um_tipo_do_programa_tapa_o_contrato() {
    let src = "struct Predictor { n: int }\nfn f(p: Predictor) -> int { return p.n }\nfn main() { print(f(Predictor { n: 4 })) }\n";
    let (ok, out) = ayize("run", &file("tapado", src));
    assert!(ok && out.contains('4'), "{out}");
}
