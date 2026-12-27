//! `ayize bench train` (ADR-0010): o JSON do stdout é válido e segue o schema, e as flags do
//! benchmark de treino não são aceites em silêncio fora dele.

use ayize_stdlib::json::{self, Json};
use std::process::Command;

fn ayize() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ayize"))
}

fn get<'a>(j: &'a Json, k: &str) -> &'a Json {
    match j {
        Json::Object(m) => m
            .iter()
            .find(|(kk, _)| kk == k)
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("falta `{k}`")),
        _ => panic!("não é objecto"),
    }
}

#[test]
fn bench_train_produz_json_do_schema() {
    let dir = std::env::temp_dir().join(format!("ayize-bench-train-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out_file = dir.join("r.json");
    let out = ayize()
        .args([
            "bench",
            "train",
            "--preset",
            "tiny",
            "--steps",
            "1",
            "--peak-tflops",
            "1",
            "--out",
        ])
        .arg(&out_file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let j = json::parse(stdout.trim()).expect("stdout não é JSON");
    assert!(matches!(get(&j, "schema"), Json::Str(s) if s == "ayize.bench.train/1"));
    assert!(matches!(get(get(&j, "config"), "steps"), Json::Int(1)));
    assert!(
        !matches!(get(&j, "mfu"), Json::Null),
        "com --peak-tflops o MFU tem de existir"
    );
    // energia: ou medida (número), ou null com a razão — nunca ausente.
    match get(&j, "joules_per_token") {
        Json::Null => {
            get(&j, "energy_note");
        }
        Json::Num(x) => assert!(*x >= 0.0),
        Json::Int(x) => assert!(*x >= 0),
        other => panic!("joules_per_token inesperado: {other:?}"),
    }
    // --out grava o mesmo JSON.
    assert_eq!(
        std::fs::read_to_string(&out_file).unwrap().trim(),
        stdout.trim()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn flags_de_treino_fora_de_train_sao_erro() {
    let out = ayize()
        .args(["bench", "x.az", "--steps", "3"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--steps does not apply here: it can only apply to `ayize bench train`"));
}

#[test]
fn preset_desconhecido_e_erro_com_a_lista() {
    let out = ayize()
        .args(["bench", "train", "--preset", "enorme"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("unknown preset") && err.contains("tiny"),
        "{err}"
    );
}
