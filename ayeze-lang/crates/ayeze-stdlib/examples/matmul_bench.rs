//! Benchmark: matmul paralelo vs sequencial (eixo Gerganov — matmul rápido).
//! Resultado idêntico, mais rápido em matrizes grandes. Corre com:
//! cargo run --release -p ayeze-stdlib --example matmul_bench

use ayeze_stdlib::linalg::{self, Tensor};
use ayeze_stdlib::time::Stopwatch;

fn main() {
    let n = 320;
    let a = Tensor::matrix(n, n, (0..n * n).map(|i| (i % 17) as f32 * 0.1 - 0.8).collect()).unwrap();
    let b = Tensor::matrix(n, n, (0..n * n).map(|i| (i % 13) as f32 * 0.1 - 0.6).collect()).unwrap();
    let threads = linalg::num_threads();
    println!("matmul {n}x{n} @ {n}x{n}  ({threads} cores disponíveis)\n");

    let sw = Stopwatch::start();
    let seq = linalg::matmul(&a, &b).unwrap();
    let t_seq = sw.elapsed().millis();

    let sw = Stopwatch::start();
    let par = linalg::matmul_parallel(&a, &b, threads).unwrap();
    let t_par = sw.elapsed().millis();

    println!("sequencial: {t_seq} ms");
    println!("paralelo:   {t_par} ms  ({}x mais rápido)", if t_par > 0 { t_seq / t_par.max(1) } else { 0 });
    println!("idêntico ao sequencial: {}", seq == par);
    assert_eq!(seq, par);
}
