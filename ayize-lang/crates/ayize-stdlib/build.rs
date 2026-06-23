//! Ligação de bibliotecas de sistema dos backends opcionais.
//!
//! Para `mpi` (AEP-21) ligamos `libmpi` (OpenMPI) — o transporte distribuído fala MPI por FFI
//! direto (ver `src/mpi_transport.rs`), sem dependências de terceiros em Rust, como o backend CUDA.

fn main() {
    if std::env::var("CARGO_FEATURE_MPI").is_ok() {
        println!("cargo:rustc-link-lib=dylib=mpi");
        for p in [
            "/lib/x86_64-linux-gnu",
            "/usr/lib/x86_64-linux-gnu",
            "/usr/lib/x86_64-linux-gnu/openmpi/lib",
        ] {
            if std::path::Path::new(p).exists() {
                println!("cargo:rustc-link-search=native={p}");
            }
        }
    }
}
