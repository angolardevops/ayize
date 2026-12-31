//! `docs/CRIPTOGRAFIA.md` diz que versão de cada crate de criptografia o binário leva (AEP-0063). Mudar uma
//! versão obriga a voltar a ler os avisos e a auditoria dela, e este teste falha até a tabela o dizer.

use std::collections::BTreeMap;
use std::path::Path;

#[test]
fn a_tabela_tem_as_versoes_do_cargo_lock() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
    let mut locked: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for package in read("Cargo.lock").split("[[package]]").skip(1) {
        let field = |k: &str| {
            let line = package.lines().find_map(|l| l.strip_prefix(&format!("{k} = \"")));
            line.and_then(|l| l.strip_suffix('"')).unwrap_or_default().to_string()
        };
        locked.entry(field("name")).or_default().push(field("version"));
    }
    // | `crate` | versão | …
    let doc = read("../docs/CRIPTOGRAFIA.md");
    let rows: Vec<(&str, &str)> = doc
        .lines()
        .filter_map(|l| {
            let mut cells = l.strip_prefix("| `")?.split(" | ");
            Some((cells.next()?.strip_suffix('`')?, cells.next()?))
        })
        .collect();
    assert!(rows.len() >= 9, "a tabela de docs/CRIPTOGRAFIA.md não foi encontrada: {rows:?}");
    let wrong: Vec<String> = rows
        .iter()
        .filter(|(name, version)| !locked.get(*name).is_some_and(|v| v.iter().any(|x| x == version)))
        .map(|(name, version)| format!("{name}: a tabela diz {version}, o Cargo.lock tem {:?}", locked.get(*name)))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // Os crates de que o `ayize-stdlib` depende para criptografia têm de estar na tabela.
    let manifest = read("crates/ayize-stdlib/Cargo.toml");
    for name in ["rustls", "sha1", "sha2", "sha3", "blake3", "argon2", "md-5", "hmac", "pbkdf2", "getrandom", "chacha20poly1305", "hkdf", "x-wing", "aws-lc-rs", "subtle", "zeroize"] {
        assert!(manifest.contains(&format!("\n{name} = ")), "{name} já não é uma dependência");
        assert!(rows.iter().any(|(n, _)| *n == name), "{name} não está em docs/CRIPTOGRAFIA.md");
    }
}
