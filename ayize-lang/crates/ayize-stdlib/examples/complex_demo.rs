//! Números complexos: DFT de um sinal + uma porta quântica (Hadamard). Saída real.
//! Corre com: cargo run -p ayize-stdlib --example complex_demo

use ayize_stdlib::complex::{dft, Complex};

fn main() {
    // ── Sinal: DFT de um cosseno puro (freq 1) num bloco de 8 amostras ──
    let n = 8;
    let signal: Vec<Complex> = (0..n)
        .map(|t| Complex::new((2.0 * std::f64::consts::PI * t as f64 / n as f64).cos(), 0.0))
        .collect();
    let spec = dft(&signal);
    println!("DFT de cos(2πt/8) — magnitude por frequência:");
    for (k, s) in spec.iter().enumerate() {
        println!("  freq {k}: |X| = {:.2}", s.abs());
    }
    println!("(picos em k=1 e k=7 → é a frequência 1, como esperado)\n");

    // ── Quântica: aplicar Hadamard a |0⟩ → (|0⟩ + |1⟩)/√2 (superposição) ──
    let inv_sqrt2 = 1.0 / 2.0_f64.sqrt();
    // estado |0> = [1, 0]; H = (1/√2)[[1,1],[1,-1]]
    let (a0, a1) = (Complex::new(1.0, 0.0), Complex::new(0.0, 0.0));
    let h00 = Complex::new(inv_sqrt2, 0.0);
    let new0 = h00 * a0 + h00 * a1;
    let new1 = h00 * a0 + h00.scale(-1.0) * a1;
    println!("Hadamard|0⟩ = [{:.3}, {:.3}]  → probs [{:.2}, {:.2}]",
        new0.re, new1.re, new0.abs().powi(2), new1.abs().powi(2));
    println!("(superposição igual: 50%/50% — a base da computação quântica)");
}
