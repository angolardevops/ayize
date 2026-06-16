//! Quantização int8 (eixo Gerganov): 4× menos memória, precisão retida.
//! Corre com: cargo run -p ayeze-stdlib --example quant_demo

use ayeze_stdlib::linalg::{self, Tensor};
use ayeze_stdlib::quant;

fn main() {
    // um "peso" de modelo
    let w = Tensor::matrix(4, 4, (0..16).map(|i| (i as f32 - 8.0) * 0.7).collect()).unwrap();
    let q = quant::quantize(&w);

    let f32_bytes = w.data.len() * 4;
    println!("peso 4x4 f32: {f32_bytes} bytes  →  int8: {} bytes (~{}x menor)", q.bytes(), f32_bytes / q.bytes());

    // erro de round-trip
    let back = quant::dequantize(&q);
    let max_err = w.data.iter().zip(&back.data).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    println!("erro máximo de round-trip: {max_err:.4}");

    // matmul quantizado vs f32
    let x = Tensor::matrix(1, 4, vec![1.0, -2.0, 0.5, 3.0]).unwrap();
    let exact = linalg::matmul(&x, &w).unwrap();
    let qres = quant::qmatmul(&x, &q).unwrap();
    println!("x @ w  (f32)  = {:?}", exact.data);
    println!("x @ w  (int8) = {:?}", qres.data);
}
