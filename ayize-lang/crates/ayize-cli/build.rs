// (O antigo aviso "a feature `jit` precisa de LTO desligado" foi removido: o segfault do
// JIT com thin-LTO era o MCJIT descartado pelo linker + um double free no caminho de erro
// do inkwell — corrigido em `ayize-compiler/src/llvm.rs` (`jit_engine`).)
fn main() {
    // Commit do código, para o `ayize bench train` (ADR-0010) dizer de que versão vêm os
    // números. Sem git (tarball), o campo fica "unknown" — nunca inventado.
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    if let Some(commit) = git(&["rev-parse", "--short=12", "HEAD"]) {
        let dirty =
            git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
        println!(
            "cargo:rustc-env=AYIZE_COMMIT={commit}{}",
            if dirty { "-dirty" } else { "" }
        );
    }
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/logs/HEAD");
    }
    println!("cargo:rerun-if-changed=build.rs");
    // O sítio onde o `ayize build` diz ao runtime onde está o programa, e a stack do avaliador: em
    // WebAssembly fixa-se ao ligar (ver `pkg/container.rs` e `MAX_CALL_DEPTH`).
    if std::env::var("CARGO_CFG_TARGET_FAMILY").is_ok_and(|f| f == "wasm") {
        println!("cargo:rustc-link-arg-bins=--export=AYIZE_PAYLOAD");
        println!("cargo:rustc-link-arg-bins=-zstack-size=67108864");
    }
    // Espaço no cabeçalho para o segmento que o `ayize build` acrescenta (ver `pkg/container.rs`).
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-headerpad,0x1000");
    }
}
