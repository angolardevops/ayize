//! Quantização (eixo Gerganov): int8 (4×) e int4 (~8×) menos memória — o trade-off
//! tamanho↔precisão do llama.cpp. Corre com: cargo run -p ayize-stdlib --example quant_demo

use ayize_stdlib::linalg::{self, Tensor};
use ayize_stdlib::quant;

fn main() {
    // um "peso" de modelo maior, para os bytes serem representativos
    let w = Tensor::matrix(64, 64, (0..64 * 64).map(|i| (i as f64 % 17.0 - 8.0) * 0.3).collect()).unwrap();
    let f64_bytes = w.data.len() * 4;

    let q8 = quant::quantize(&w).unwrap();
    let q4 = quant::quantize_q4(&w).unwrap();
    println!("peso 64x64:");
    println!("  f64  : {f64_bytes} bytes");
    println!("  int8 : {} bytes  (~{}x menor)", q8.bytes(), f64_bytes / q8.bytes());
    println!("  int4 : {} bytes  (~{}x menor)", q4.bytes(), f64_bytes / q4.bytes());

    // erro de round-trip: int4 troca precisão por tamanho
    let err = |back: &Tensor| {
        w.data.iter().zip(&back.data).map(|(a, b)| (a - b).abs()).fold(0.0f64, f64::max)
    };
    println!(
        "erro máximo de round-trip:  int8 = {:.4}   int4 = {:.4}",
        err(&quant::dequantize(&q8)),
        err(&quant::dequantize_q4(&q4))
    );

    // matmul quantizado vs f64 (agregado: o erro do int4 sai-se bem na soma)
    let x = Tensor::matrix(1, 64, (0..64).map(|i| (i as f64 % 5.0) - 2.0).collect()).unwrap();
    let exact = linalg::matmul(&x, &w).unwrap();
    let r8 = quant::qmatmul(&x, &q8).unwrap();
    let r4 = quant::q4matmul(&x, &q4).unwrap();
    let mre = |r: &Tensor| {
        exact
            .data
            .iter()
            .zip(&r.data)
            .map(|(a, b)| (a - b).abs() / a.abs().max(1.0))
            .fold(0.0f64, f64::max)
    };
    println!("erro relativo de (x @ w):   int8 = {:.3}   int4 = {:.3}", mre(&r8), mre(&r4));
}
