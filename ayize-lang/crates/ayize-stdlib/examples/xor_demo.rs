//! Treina um MLP a resolver XOR (impossível para um modelo linear) — saída real.
//! Prova: camadas escondidas + autograd + Adam treinam de ponta a ponta.
//! Corre com: cargo run -p ayize-stdlib --example xor_demo

use ayize_stdlib::autograd::{self as ag, Var};
use ayize_stdlib::linalg::{self, Tensor};
use ayize_stdlib::model::Mlp;
use ayize_stdlib::optim::Adam;
use ayize_stdlib::random::Rng;

fn main() {
    let x = Tensor::matrix(4, 2, vec![0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0]).unwrap();
    let targets = [0usize, 1, 1, 0]; // XOR

    let mut rng = Rng::new(7);
    let net = Mlp::new(&[2, 8, 2], &mut rng); // 2 → 8 (relu) → 2
    let mut opt = Adam::new(net.params(), 0.05);

    println!("treino de MLP em XOR (2 → 8 → 2):");
    for step in 0..=1500 {
        opt.zero_grad();
        let loss = ag::cross_entropy(&net.forward(&Var::new(x.clone())), &targets);
        if step % 500 == 0 {
            println!("  step {step:>4}: loss = {:.5}", loss.value().data[0]);
        }
        ag::backward(&loss);
        opt.step();
    }

    let logits = net.forward(&Var::new(x.clone())).value();
    let preds: Vec<usize> = (0..4)
        .map(|i| linalg::argmax(&Tensor::vector(logits.data[i * 2..i * 2 + 2].to_vec())))
        .collect();
    println!("entradas: [00, 01, 10, 11]");
    println!("predições = {preds:?}  alvos = {targets:?}  (XOR)");
    assert_eq!(preds, targets);
    println!("✓ o MLP resolveu o XOR");
}
