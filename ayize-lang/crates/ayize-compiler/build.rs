//! Compila a ponte para o `lld` (`src/lld.cpp`) e liga-o, só com a feature `llvm`.
//!
//! PORQUÊ embebido: com ele, gerar um executável Linux não precisa de um linker instalado, e o mesmo
//! `ayize` liga para Linux a partir de um Mac (AEP-0034, Fase 2). Vem da mesma instalação do LLVM que o
//! `llvm-sys` escolheu: as duas partes têm de ser da mesma versão.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/lld.cpp");
    #[cfg(feature = "llvm")]
    lld();
}

#[cfg(feature = "llvm")]
fn lld() {
    let config = std::env::var_os("DEP_LLVM_18_CONFIG_PATH").expect("llvm-sys says which LLVM it uses");
    let ask = |what: &str| {
        let o = std::process::Command::new(&config).arg(what).output().expect("llvm-config runs");
        assert!(o.status.success(), "llvm-config {what} failed");
        String::from_utf8(o.stdout).expect("a UTF-8 path").trim().to_string()
    };
    let (include, lib) = (ask("--includedir"), ask("--libdir"));
    assert!(
        std::path::Path::new(&lib).join("liblldELF.a").exists(),
        "the lld libraries are not in {lib} (install them: apt-get install liblld-18-dev; Homebrew's llvm@18 has them)"
    );
    // O `lld` inicia todas as arquitecturas do LLVM (para LTO, que não usamos), e só isso trazia mais 58 MB
    // para o binário. Com estas funções vazias no lugar das delas, as que não são alvos ficam de fora.
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let stubs = std::path::Path::new(&out).join("unused_targets.c");
    let mut code = String::new();
    for arch in ask("--targets-built").split_whitespace().filter(|a| !["X86", "AArch64"].contains(a)) {
        for part in ["TargetInfo", "Target", "TargetMC", "AsmPrinter", "AsmParser", "Disassembler"] {
            code.push_str(&format!("void LLVMInitialize{arch}{part}(void) {{}}\n"));
        }
    }
    std::fs::write(&stubs, code).expect("OUT_DIR is writable");
    cc::Build::new().file(&stubs).compile("ayize_unused_targets");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("src/lld.cpp")
        .flag("-isystem")
        .flag(&include)
        // Como o LLVM é compilado por omissão.
        .flag_if_supported("-fno-rtti")
        .flag_if_supported("-fno-exceptions")
        .compile("ayize_lld");
    println!("cargo:rustc-link-search=native={lib}");
    println!("cargo:rustc-link-lib=static=lldELF");
    println!("cargo:rustc-link-lib=static=lldCommon");
}
