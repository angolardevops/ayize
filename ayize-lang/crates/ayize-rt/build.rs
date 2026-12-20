//! Carimbo de ABI do runtime nativo (auditoria M2).
//!
//! PORQUÊ: o AOT (`ayize build --native`) liga o executável gerado contra a `libayize_rt.a` que o
//! cargo deixou em `target/<perfil>/`. Antes escolhia-se "o `deps/libayize_rt-<hash>.a` mais
//! recente" — um ficheiro de OUTRO build (outro perfil, outra versão do código) era ligado em
//! silêncio, com uma ABI possivelmente diferente da que o compilador emite. Este build script
//! calcula um carimbo determinístico (versão + hash FNV-1a das fontes) que fica embutido na
//! staticlib (`AYIZE_RT_ABI_STAMP`) E no compilador (que usa o rlib do MESMO build). O AOT só liga
//! uma staticlib que contenha exactamente o carimbo que o compilador conhece.
use std::path::Path;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
    let mut files = Vec::new();
    collect_rs(&dir, &dir, &mut files);
    files.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (rel, bytes) in &files {
        for b in rel
            .as_bytes()
            .iter()
            .chain([0u8].iter())
            .chain(bytes.iter())
        {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=AYIZE_RT_SRC_HASH={h:016x}");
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
