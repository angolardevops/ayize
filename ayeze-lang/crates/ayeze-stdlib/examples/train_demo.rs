//! Treino de um classificador (cross-entropy + Adam) — saída real.
//! Corre com: cargo run -p ayeze-stdlib --example train_demo

use ayeze_stdlib::autograd::{self as ag, Var};
use ayeze_stdlib::linalg::{self, Tensor};
use ayeze_stdlib::optim::Adam;

fn main() {
    // 4 pontos, 2 features (com bias na 1ª coluna), 2 classes linearmente separáveis.
    let x = Tensor::matrix(4, 2, vec![1.0, -2.0, 1.0, -1.0, 1.0, 1.0, 1.0, 2.0]).unwrap();
    let targets = [0usize, 0, 1, 1]; // classe 0 se feature<0, classe 1 se >0
    let w = Var::new(Tensor::matrix(2, 2, vec![0.0, 0.0, 0.0, 0.0]).unwrap()); // [features, classes]
    let mut opt = Adam::new(vec![w.clone()], 0.1);

    println!("treino de classificador (cross-entropy + Adam):");
    for step in 0..=80 {
        opt.zero_grad();
        let logits = ag::matmul(&Var::new(x.clone()), &w);
        let loss = ag::cross_entropy(&logits, &targets);
        if step % 20 == 0 {
            println!("  step {step:>2}: loss = {:.5}", loss.value().data[0]);
        }
        ag::backward(&loss);
        opt.step();
    }

    // predições finais: argmax dos logits por linha
    let logits = linalg::matmul(&x, &w.value()).unwrap();
    let preds: Vec<usize> = (0..4)
        .map(|i| linalg::argmax(&Tensor::vector(logits.data[i * 2..i * 2 + 2].to_vec())))
        .collect();
    println!("predições = {preds:?}  alvos = {targets:?}");
    assert_eq!(preds, targets, "o classificador devia ter aprendido");
    println!("✓ classificador aprendido correctamente");
}
