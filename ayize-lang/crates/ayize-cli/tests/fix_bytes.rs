//! `ayize fix` sobre as formas que devolvem listas de bytes (W0028, AEP-0041 F3), de ponta a
//! ponta: o programa reescrito tem de dar o mesmo resultado que o original.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn ayize(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(args)
        .current_dir(dir)
        .env_remove("AYIZE_LANG")
        .output()
        .expect("ayize")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize-fix-bytes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

const SRC: &str = r#"// comentário que fica
import hash
import encoding
type Par {
    a: int
}
fn dobro(s: string) {
    let l = s.bytes()
    l.push(300)
    return l.map(fn(b) => b * 2)
}
fn main() {
    let s = "olá"
    print(hash.sha256_hex(s.bytes()), encoding.hex_encode(bytes("x" + s)))
    print(dobro(s), s.bytes() == [111, 108, 195, 161], s.bytes()[0], bytes(s).len())
    let mut n = 0
    for b in s.bytes() { n += b }
    print(n, from_bytes(bytes(s))?, 108 in bytes(s), Par { a: 1 }.a)
}
"#;

#[test]
fn o_programa_reescrito_faz_o_mesmo() {
    let d = tmp("igual");
    let f = d.join("x.az");
    std::fs::write(&f, SRC).unwrap();
    let before = ayize(&d, &["run", "x.az"]);
    assert!(before.status.success(), "{}", text(&before));

    // `--check` mostra e não escreve.
    let o = ayize(&d, &["fix", "--check", "x.az"]);
    assert!(!o.status.success() && text(&o).contains("9 byte list(s) → `bytes`"), "{}", text(&o));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), SRC);

    let o = ayize(&d, &["fix", "x.az"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("1 record `type`") && text(&o).contains("--native"), "{}", text(&o));
    let new = std::fs::read_to_string(&f).unwrap();
    assert!(new.starts_with("// comentário que fica\n") && new.contains("struct Par"), "{new}");
    assert!(new.contains("hash.sha256_hex(s.to_bytes())"), "{new}");
    assert!(new.contains("let l = s.to_bytes().to_list()"), "{new}");

    let after = ayize(&d, &["run", "x.az"]);
    assert_eq!(String::from_utf8_lossy(&before.stdout), String::from_utf8_lossy(&after.stdout), "{new}");
    assert!(!text(&ayize(&d, &["check", "x.az"])).contains("W0028"), "{new}");
    let o = ayize(&d, &["fix", "x.az"]);
    assert!(o.status.success() && text(&o).contains("nothing to migrate"), "{}", text(&o));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn o_que_nao_e_mecanico_fica_e_e_dito() {
    let d = tmp("mao");
    let src = "import io\nfn main() {\n    print(is_ok(io.read_bytes(\"nada\")))\n}\n";
    std::fs::write(d.join("x.az"), src).unwrap();
    let o = ayize(&d, &["fix", "x.az"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("1 byte-list form(s) left for you"), "{}", text(&o));
    assert_eq!(std::fs::read_to_string(d.join("x.az")).unwrap(), src);
    let _ = std::fs::remove_dir_all(&d);
}
