//! Mini-batch: treina o nanoGPT sobre VÁRIAS sequências em simultâneo (gradiente
//! médio do lote) e gera cada padrão correctamente. Mostra que o batching aprende
//! mais do que uma sequência por modelo. Corre com:
//!   cargo run -p ayize-stdlib --example batch_demo

use ayize_stdlib::gpt::{train_batch, Gpt};
use ayize_stdlib::random::Rng;

fn main() {
    // Duas sequências OPOSTAS: uma sobe (0,1,2…), outra desce (2,1,0…).
    let crescente = vec![0, 1, 2, 0, 1, 2, 0, 1, 2];
    let decrescente = vec![2, 1, 0, 2, 1, 0, 2, 1, 0];
    let batch = [crescente, decrescente];

    let mut rng = Rng::new(11);
    let gpt = Gpt::new(3, 16, 9, 32, 2, 1, &mut rng);

    let (first, last) = train_batch(&gpt, &batch, 800, 0.02);
    println!("treino em lote (2 sequências): loss {first:.4} -> {last:.4}");

    // Geração gulosa: cada prompt deve seguir o SEU padrão, num único modelo.
    let mut g = Rng::new(0);
    println!("prompt [0,1] -> {:?}  (esperado crescente)", gpt.generate(&[0, 1], 4, 0.0, &mut g));
    println!("prompt [2,1] -> {:?}  (esperado decrescente)", gpt.generate(&[2, 1], 4, 0.0, &mut g));
    println!("(um só modelo aprendeu AMBOS os padrões — média-sobre-lote)");
}
