//! Demonstra o autograd: TREINO real — descida do gradiente a baixar a loss.
//! Corre com: cargo run -p ayeze-stdlib --example autograd_demo

use ayeze_stdlib::autograd::{self as ag, Var};
use ayeze_stdlib::linalg::{self, Tensor};

fn main() {
    // Aprender W tal que X @ W ≈ T (regressão linear), via SGD.
    let x = Tensor::matrix(4, 2, vec![1.0, 1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 4.0]).unwrap();
    let t = Tensor::matrix(4, 1, vec![3.0, 5.0, 7.0, 9.0]).unwrap(); // y = 2x + 1
    let mut w = Tensor::matrix(2, 1, vec![0.0, 0.0]).unwrap();
    let lr = 0.02;

    println!("treino (regressão linear, alvo y = 2x + 1):");
    for step in 0..=60 {
        let wv = Var::new(w.clone());
        let pred = ag::matmul(&Var::new(x.clone()), &wv);
        let loss = ag::mse(&pred, &t);
        if step % 20 == 0 {
            println!("  step {step:>2}: loss = {:.5}", loss.value().data[0]);
        }
        ag::backward(&loss);
        // SGD: W -= lr * dW
        w = linalg::add(&w, &linalg::scale(&wv.grad(), -lr)).unwrap();
    }
    println!("W aprendido = {:?}  (esperado ≈ [1, 2])", w.data);
}
