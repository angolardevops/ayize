//! Camadas neuronais **treináveis** sobre o `autograd` — a ponte entre os
//! gradientes e um modelo real. Uma `Linear` tem parâmetros `Var` (autograd); um
//! `Mlp` empilha-as com ReLU. `params()` dá a lista de `Var` ao `optim`.
//!
//! É o passo direto para o nanoGPT: empilhar blocos treináveis e otimizá-los.

use crate::autograd::{self as ag, Var};
use crate::linalg::Tensor;
use crate::random::Rng;

/// Camada densa treinável: `forward(x) = x @ w + b`. `w`: `[in, out]`, `b`: `[out]`.
pub struct Linear {
    pub w: Var,
    pub b: Var,
}

impl Linear {
    /// Inicialização tipo Xavier/uniforme em `±1/sqrt(in)` (seed reprodutível).
    pub fn new(in_dim: usize, out_dim: usize, rng: &mut Rng) -> Self {
        let k = 1.0 / (in_dim as f32).sqrt();
        let w: Vec<f32> = (0..in_dim * out_dim).map(|_| rng.uniform(-k as f64, k as f64) as f32).collect();
        Linear {
            w: Var::new(Tensor::matrix(in_dim, out_dim, w).expect("linear w")),
            b: Var::new(Tensor::zeros(vec![out_dim])),
        }
    }

    pub fn forward(&self, x: &Var) -> Var {
        ag::add_bias(&ag::matmul(x, &self.w), &self.b)
    }

    pub fn params(&self) -> Vec<Var> {
        vec![self.w.clone(), self.b.clone()]
    }
}

/// Perceptrão multicamada: `Linear → ReLU → … → Linear` (sem ReLU na última).
pub struct Mlp {
    pub layers: Vec<Linear>,
}

impl Mlp {
    /// Constrói um MLP com as dimensões dadas (ex.: `[2, 8, 2]` → 2 camadas).
    pub fn new(dims: &[usize], rng: &mut Rng) -> Self {
        let layers = dims.windows(2).map(|w| Linear::new(w[0], w[1], rng)).collect();
        Mlp { layers }
    }

    pub fn forward(&self, x: &Var) -> Var {
        let mut h = self.layers[0].forward(x);
        for layer in &self.layers[1..] {
            h = layer.forward(&ag::relu(&h)); // ReLU antes de cada camada seguinte
        }
        h
    }

    pub fn params(&self) -> Vec<Var> {
        self.layers.iter().flat_map(|l| l.params()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linalg;
    use crate::optim::Adam;

    #[test]
    fn linear_treinavel_tem_params() {
        let mut rng = Rng::new(1);
        let lin = Linear::new(3, 2, &mut rng);
        assert_eq!(lin.params().len(), 2); // w, b
        let x = Var::new(Tensor::matrix(1, 3, vec![1.0, 2.0, 3.0]).unwrap());
        assert_eq!(lin.forward(&x).value().shape, vec![1, 2]);
    }

    #[test]
    fn mlp_aprende_xor() {
        // XOR é IMPOSSÍVEL para um modelo linear → prova que as camadas escondidas
        // + o autograd treinam de ponta a ponta.
        let x = Tensor::matrix(4, 2, vec![0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0]).unwrap();
        let targets = [0usize, 1, 1, 0];

        let mut rng = Rng::new(7);
        let net = Mlp::new(&[2, 8, 2], &mut rng); // 2 → 8 (relu) → 2 classes
        let mut opt = Adam::new(net.params(), 0.05);

        let mut first = 0.0;
        let mut last = 0.0;
        for step in 0..1500 {
            opt.zero_grad();
            let logits = net.forward(&Var::new(x.clone()));
            let loss = ag::cross_entropy(&logits, &targets);
            last = loss.value().data[0];
            if step == 0 {
                first = last;
            }
            ag::backward(&loss);
            opt.step();
        }
        assert!(last < first * 0.1, "XOR não treinou: {first} -> {last}");

        // predições corretas em todos os 4 pontos
        let logits = net.forward(&Var::new(x.clone())).value();
        let preds: Vec<usize> = (0..4)
            .map(|i| linalg::argmax(&Tensor::vector(logits.data[i * 2..i * 2 + 2].to_vec())))
            .collect();
        assert_eq!(preds, targets, "XOR mal aprendido: {preds:?}");
    }
}
