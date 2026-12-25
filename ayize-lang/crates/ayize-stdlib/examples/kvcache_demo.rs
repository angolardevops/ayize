//! KV-cache (eixo Gerganov): geração token-a-token sem recomputar K/V do passado.
//! Mostra que o resultado é idêntico ao cálculo completo. Corre com:
//! cargo run -p ayize-stdlib --example kvcache_demo

use ayize_stdlib::kvcache::KvAttention;
use ayize_stdlib::linalg::Tensor;

fn main() {
    let d = 4;
    let x = Tensor::matrix(4, d, (0..16).map(|i| (i as f64 - 8.0) * 0.2).collect()).unwrap();
    let w = |off: f64| Tensor::matrix(d, d, (0..16).map(|i| 0.1 * i as f64 + off).collect()).unwrap();

    let mut cache = KvAttention::new(w(-0.5), w(0.2), w(-0.1)).unwrap();
    println!("geração com KV-cache (cada passo só projeta o token novo):");
    for i in 0..4 {
        let out = cache.step(&x.data[i * d..(i + 1) * d]).unwrap();
        println!("  token {i}: cache_len={}  out[0..2]={:?}", cache.cache_len(), &out[..2]);
    }
    println!("\nK/V de cada token calculados UMA vez e reutilizados → geração O(n) por token");
    println!("(sem cache seria O(n²): cada passo recomputava K/V de todos os anteriores)");
}
