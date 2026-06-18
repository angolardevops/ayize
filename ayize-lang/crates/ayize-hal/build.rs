//! Ligação dos backends opcionais que dependem de bibliotecas do sistema.
//!
//! Para `gpu-cuda` ligamos a **driver API** (`libcuda`) e o **NVRTC** (`libnvrtc`) — ambos
//! parte do toolkit CUDA. Não há dependências de terceiros em Rust: o backend CUDA fala
//! com a GPU por FFI direto (ver `src/cuda_device.rs`).

fn main() {
    if std::env::var("CARGO_FEATURE_GPU_CUDA").is_ok() {
        println!("cargo:rustc-link-lib=dylib=cuda");
        println!("cargo:rustc-link-lib=dylib=nvrtc");
        for p in [
            "/lib/x86_64-linux-gnu",
            "/usr/lib/x86_64-linux-gnu",
            "/usr/local/cuda/lib64",
            "/usr/local/cuda/lib64/stubs",
        ] {
            if std::path::Path::new(p).exists() {
                println!("cargo:rustc-link-search=native={p}");
            }
        }
    }
}
