//! Demonstra `nn`: camada Linear e atenção scaled dot-product (saída real).
//! Corre com: cargo run -p ayize-stdlib --example nn_demo

use ayize_stdlib::linalg::Tensor;
use ayize_stdlib::nn::{self, Linear};

fn main() {
    // camada linear: y = x @ w + b
    let lin = Linear::new(
        Tensor::matrix(2, 2, vec![1.0, 0.0, 0.0, 1.0]).unwrap(), // identidade
        Tensor::vector(vec![10.0, 20.0]),
    );
    let x = Tensor::matrix(1, 2, vec![1.0, 2.0]).unwrap();
    println!("linear([1,2]) = {:?}", lin.forward(&x).unwrap().data); // [11, 22]

    // atenção: q=k=0 → pesos uniformes → saída = média das linhas de v
    let z = Tensor::matrix(2, 2, vec![0.0, 0.0, 0.0, 0.0]).unwrap();
    let v = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
    let out = nn::attention(&z, &z, &v).unwrap();
    println!("attention(0,0,v) = {:?}  (média de v = [2,3])", out.data);
}
