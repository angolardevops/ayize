//! Carimbo de ABI da ponte da stdlib (auditoria M2) — ver o `build.rs` do `ayize-rt`.
//!
//! PORQUÊ: a `libayize_rt_std.a` embute o interpretador e a stdlib (`ayize-interp`,
//! `ayize-stdlib`). Uma staticlib velha (de outro perfil/versão) ligada em silêncio daria um
//! binário nativo com uma stdlib diferente da do compilador. O carimbo cobre as fontes deste crate
//! E das duas dependências in-workspace que ele embute, mais as features activas (`sql`).
use std::path::Path;

fn main() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = [
        here.join("src"),
        here.join("../ayize-interp/src"),
        here.join("../ayize-stdlib/src"),
    ];
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=../ayize-interp/src");
    println!("cargo:rerun-if-changed=../ayize-stdlib/src");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(if std::env::var_os("CARGO_FEATURE_SQL").is_some() {
        b"sql"
    } else {
        b"nosql"
    });
    for (i, root) in roots.iter().enumerate() {
        let mut files = Vec::new();
        collect_rs(root, root, &mut files);
        files.sort();
        feed(&[i as u8]);
        for (rel, bytes) in &files {
            feed(rel.as_bytes());
            feed(&[0]);
            feed(bytes);
        }
    }
    println!("cargo:rustc-env=AYIZE_RT_STD_SRC_HASH={h:016x}");
}

fn collect_rs(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_rs(root, &p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, std::fs::read(&p).unwrap_or_default()));
        }
    }
}
