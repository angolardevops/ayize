// Aviso de build: o backend JIT (feature `jit`, LLVM via inkwell) segfaulta quando
// o binário é linkado com ThinLTO (o perfil release do workspace usa `lto = "thin"`).
// É uma interação conhecida LLVM-JIT × LTO. Constrói a feature com o LTO desligado:
//   CARGO_PROFILE_RELEASE_LTO=off cargo install --path crates/ayeze-cli --features jit
fn main() {
    if std::env::var_os("CARGO_FEATURE_JIT").is_some() {
        println!(
            "cargo:warning=a feature `jit` precisa de LTO desligado \
             (build com CARGO_PROFILE_RELEASE_LTO=off) — o JIT do LLVM segfaulta com thin-LTO"
        );
    }
}
