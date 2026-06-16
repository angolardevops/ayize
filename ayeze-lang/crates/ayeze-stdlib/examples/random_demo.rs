//! Demonstra o módulo `random`: seed determinística + distribuições. Corre com:
//!   cargo run -p ayeze-stdlib --example random_demo

use ayeze_stdlib::random::Rng;

fn main() {
    // Reprodutibilidade: a mesma seed dá sempre a mesma sequência.
    let mut a = Rng::new(42);
    let mut b = Rng::new(42);
    println!("seed 42, 3 inteiros [0,100): {:?} == {:?}",
        (0..3).map(|_| a.range(0, 100)).collect::<Vec<_>>(),
        (0..3).map(|_| b.range(0, 100)).collect::<Vec<_>>());

    let mut r = Rng::new(7);
    println!("\nuniforme [0,1): {:.4}", r.next_f64());
    println!("normal(0, 1):   {:.4}", r.normal(0.0, 1.0));

    let mut deck: Vec<i32> = (1..=10).collect();
    r.shuffle(&mut deck);
    println!("\nbaralhado: {deck:?}");

    // média de uma amostra normal converge para a média pedida
    let mut g = Rng::new(2024);
    let n = 100_000;
    let media: f64 = (0..n).map(|_| g.normal(5.0, 2.0)).sum::<f64>() / n as f64;
    println!("\nmédia de {n} normais(5, 2): {media:.3}  (≈ 5.0)");
}
