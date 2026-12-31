//! Nenhum caminho mostra o conteúdo de uma chave do `crypto` (AEP-0063 §1).
//!
//! Cada programa recebe uma chave de conteúdo conhecido e tenta mostrá-la. O teste procura-a em tudo o que o
//! `ayize` escreve, em texto, hexadecimal, Base64 e lista de números. O depurador está em `dap_e2e.rs`.

use std::path::PathBuf;
use std::process::Command;

const RAW: &str = "Zq7!Zq7!Zq7!Zq7!Zq7!Zq7!Zq7!Zq7!";

/// A chave constrói-se em execução, para o seu texto não aparecer no traceback da linha que a cria.
fn program(imports: &str, body: &str) -> String {
    let imports: String = imports.split(' ').filter(|m| !m.is_empty()).map(|m| format!("import {m}\n")).collect();
    format!(
        "import crypto\n{imports}fn attempt(k: dyn) {{\n    {body}\n}}\nfn main() {{\n    let k = crypto.seal_key(\"Zq7!\".repeat(8).to_bytes())?\n    attempt(k)\n}}\n"
    )
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize-secret-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn assert_hidden(what: &str, seen: &str) {
    let hex: String = RAW.bytes().take(4).map(|b| format!("{b:02x}")).collect();
    for leak in ["Zq7!Zq7!", hex.as_str(), "WnE3IVpxNyFa", "90, 113, 55, 33", "90,113,55,33"] {
        assert!(!seen.to_lowercase().contains(&leak.to_lowercase()), "{what} mostrou a chave ({leak}):\n{seen}");
    }
}

/// As outras chaves secretas seguem a mesma regra: nenhuma se mostra, e nenhuma se serializa ou compara com `==`.
#[test]
fn as_outras_chaves_tambem_nao_se_mostram() {
    let d = folder("kem");
    let made = "let s = crypto.kem_secret(\"Zq7!\".repeat(8).to_bytes())?\n    let (p, _) = crypto.kem_keypair()?\n    \
                let (_, shared) = p.encapsulate()?\n    \
                let signer = crypto.sign_secret(\"Zq7!\".repeat(16).to_bytes())?\n    \
                print(crypto.equal(s, s), crypto.equal(shared, shared), crypto.equal(signer, signer))\n    ";
    let cases = [
        ("print(s, shared, \"${s} ${shared}\", [s])", "<KemSecret> <SharedSecret> <KemSecret> <SharedSecret> [<KemSecret>]"),
        ("print(json.to_string({ \"k\": s }))", "E0535"),
        ("print(json.to_string({ \"k\": shared }))", "E0535"),
        ("let a: dyn = s\n    let b: dyn = s\n    print(a == b)", "E0510"),
        ("let a: dyn = shared\n    let b: dyn = shared\n    print(a != b)", "E0510"),
        ("print(signer, \"${signer}\", { \"k\": signer })", "<SignSecret> <SignSecret> {k: <SignSecret>}"),
        ("print(json.to_string({ \"k\": signer }))", "E0535"),
        ("let a: dyn = signer\n    let b: dyn = signer\n    print(a == b)", "E0510"),
        ("print(signer.sign(b\"x\", context: \"a\".repeat(256)))", "E0562"),
        ("let a: dyn = s\n    print(a.nada())", "E0542"),
        ("let a: dyn = s\n    print(crypto.derive(a, \"x\"))", "E0531"),
    ];
    for (i, (body, want)) in cases.iter().enumerate() {
        let file = d.join(format!("k{i}.az"));
        let json = if body.contains("json") { "import json\n" } else { "" };
        std::fs::write(&file, format!("import crypto\n{json}fn main() {{\n    {made}{body}\n}}\n")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").arg(&file).env_remove("AYIZE_LANG").output();
        let out = out.unwrap();
        let seen = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_hidden(body, &seen);
        assert!(seen.contains(want), "{body}: esperava {want}\n{seen}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// O que se espera ver: a saída, ou o código do erro.
const ATTEMPTS: &[(&str, &str, &str)] = &[
    ("", "print(k)", "<SealKey>"),
    ("", "print(\"${k}\", [k], { \"k\": k }, Ok(k), (k, 1))", "<SealKey>"),
    ("", "print(str(k))", "<SealKey>"),
    ("json", "print(json.to_string({ \"k\": k }))", "E0535"),
    ("json", "print(json.jq([k]))", "E0535"),
    ("yaml", "print(yaml.to_string({ \"k\": k }))", "E0535"),
    ("toml", "print(toml.to_string({ \"k\": k }))", "E0535"),
    ("", "print(k == k)", "E0510"),
    ("", "print(k != k)", "E0510"),
    ("", "print(k < k)", "E0510"),
    ("", "print(k + \"a\")", "E0510"),
    ("", "print(k[0])", "E0"),
    ("", "print(k.len())", "E0542"),
    ("", "for x in k { print(x) }", "E0"),
    ("hash", "print(hash.sha256_hex(k))", "E0"),
    ("encoding", "print(encoding.hex_encode(k))", "E0"),
    ("", "print(crypto.equal(k, b\"a\"))", "E0531"),
    ("", "let n: int = k\n    print(n)", "E0"),
    ("", "assert k == 1", "E0"),
];

#[test]
fn nenhum_caminho_mostra_a_chave() {
    let d = folder("run");
    let mut wrong = Vec::new();
    for (i, (imports, body, want)) in ATTEMPTS.iter().enumerate() {
        let file = d.join(format!("p{i}.az"));
        std::fs::write(&file, program(imports, body)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .arg("run")
            .arg(&file)
            .env_remove("AYIZE_LANG")
            .env("RUST_BACKTRACE", "1")
            .output()
            .unwrap();
        let seen = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_hidden(body, &seen);
        if !seen.contains(want) || out.status.success() != want.starts_with('<') {
            wrong.push(format!("{body}: esperava {want}\n{seen}"));
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A prova de que o teste acima sabe ver uma fuga.
#[test]
#[should_panic(expected = "mostrou a chave")]
fn o_teste_apanha_uma_fuga() {
    assert_hidden("export_secret", &format!("b\"{RAW}\""));
}

#[test]
fn o_rasto_nao_mostra_a_chave() {
    let d = folder("trace");
    let body = "let c = chan(1)\n    spawn relay(k, c)\n    print(<-c)";
    let src = program("", body) + "fn relay(k: SealKey, c: chan<SealKey>) { c <- k }\n";
    std::fs::write(d.join("p.az"), src).unwrap();
    let out =
        Command::new(env!("CARGO_BIN_EXE_ayize")).current_dir(&d).args(["run", "--trace", "p.az"]).output().unwrap();
    let trace = std::fs::read_to_string(d.join("traco.json")).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let _ = std::fs::remove_dir_all(&d);
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("<SealKey>"), "{out:?}");
    assert_hidden("--trace", &(trace + &String::from_utf8_lossy(&out.stderr)));
}
