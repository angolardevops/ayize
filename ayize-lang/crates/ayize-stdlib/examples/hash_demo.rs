//! Demonstra o módulo `hash`: SHA-256 para checksums. Corre com:
//!   cargo run -p ayize-stdlib --example hash_demo

use ayize_stdlib::hash;

fn main() {
    for entrada in ["", "abc", "ayize", "o modelo treinou bem"] {
        println!("sha256({entrada:?})\n  = {}", hash::sha256_hex(entrada.as_bytes()));
    }

    // caso de uso: verificar a integridade de um "checkpoint"
    let pesos = b"\x00\x01\x02pesos-do-modelo-fingidos\xff";
    let checksum = hash::sha256_hex(pesos);
    println!("\nchecksum do checkpoint: {checksum}");
    println!("verificação: {}", if hash::sha256_hex(pesos) == checksum { "OK ✓" } else { "CORROMPIDO ✗" });
}
