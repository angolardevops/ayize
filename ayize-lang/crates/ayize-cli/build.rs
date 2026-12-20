// Aviso de build: o backend JIT (feature `jit`, LLVM via inkwell) segfaulta quando
// o binário é linkado com ThinLTO (o perfil release do workspace usa `lto = "thin"`).
// É uma interação conhecida LLVM-JIT × LTO. Constrói a feature com o LTO desligado:
//   CARGO_PROFILE_RELEASE_LTO=off cargo install --path crates/ayize-cli --features jit
fn main() {
    if std::env::var_os("CARGO_FEATURE_JIT").is_some() {
        println!(
            "cargo:warning=a feature `jit` precisa de LTO desligado \
             (build com CARGO_PROFILE_RELEASE_LTO=off) — o JIT do LLVM segfaulta com thin-LTO"
        );
    }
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
}
