//! Demonstra `safetensors`: gravar e carregar pesos (round-trip real).
//! Corre com: cargo run -p ayize-stdlib --example safetensors_demo

use ayize_stdlib::safetensors::{self, TensorInfo};
use ayize_stdlib::hash;

fn main() {
    // "pesos" de um modelo fingido
    let tensores = vec![
        TensorInfo { name: "embed.weight".into(), dtype: "F32".into(), shape: vec![2, 3],
                     data: safetensors::f32_to_le_bytes(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]) },
        TensorInfo { name: "head.bias".into(), dtype: "F32".into(), shape: vec![2],
                     data: safetensors::f32_to_le_bytes(&[0.0, 1.0]) },
    ];

    // serializar (formato safetensors, compatível com HF)
    let bytes = safetensors::save(&tensores);
    println!("ficheiro safetensors: {} bytes", bytes.len());
    println!("checksum sha256: {}", hash::sha256_hex(&bytes));

    // carregar de volta e mostrar
    println!("\ntensores carregados:");
    for t in safetensors::load(&bytes).unwrap() {
        let vals = safetensors::le_bytes_to_f32(&t.data);
        println!("  {} : {} {:?} = {:?}", t.name, t.dtype, t.shape, vals);
    }
}
