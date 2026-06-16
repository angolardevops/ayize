//! Demonstra `linalg`: matmul, softmax e um passo de atenção (saída real).
//! Corre com: cargo run -p ayeze-stdlib --example linalg_demo

use ayeze_stdlib::linalg::{self, Tensor};

fn main() {
    let a = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
    let b = Tensor::matrix(2, 2, vec![5.0, 6.0, 7.0, 8.0]).unwrap();
    let c = linalg::matmul(&a, &b).unwrap();
    println!("[[1,2],[3,4]] @ [[5,6],[7,8]] = {:?}  shape {:?}", c.data, c.shape);

    let s = linalg::softmax(&Tensor::vector(vec![1.0, 2.0, 3.0]));
    println!("softmax([1,2,3]) = {:?}  (soma {:.3})", s.data, s.data.iter().sum::<f32>());

    // shape mismatch → erro com causa raiz (não resultado errado)
    let bad = linalg::matmul(
        &Tensor::matrix(2, 3, vec![0.0; 6]).unwrap(),
        &Tensor::matrix(2, 2, vec![0.0; 4]).unwrap(),
    );
    println!("matmul [2,3]@[2,2] -> {:?}", bad.err().unwrap());
}
