//! Optimizers — dão o passo de atualização dos parâmetros a partir dos gradientes
//! calculados pelo `autograd`. `Sgd` (descida simples) e `Adam` (momentos
//! adaptativos, o padrão para treinar Transformers).
//!
//! Padrão de uso por iteração:
//! `opt.zero_grad(); let loss = forward(...); autograd::backward(&loss); opt.step();`

use crate::autograd::Var;
use crate::linalg::Tensor;

fn ewise(a: &Tensor, b: &Tensor, f: impl Fn(f64, f64) -> f64) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().zip(&b.data).map(|(x, y)| f(*x, *y)).collect() }
}
fn map(a: &Tensor, f: impl Fn(f64) -> f64) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().map(|x| f(*x)).collect() }
}

/// Descida do gradiente estocástica: `θ ← θ − lr · ∇θ`.
pub struct Sgd {
    params: Vec<Var>,
    lr: f64,
}

impl Sgd {
    /// Nº total de elementos dos parâmetros — o trabalho de um `step` (a ponte usa-o para correr
    /// um `step` grande fora do escalonador). Saturado.
    pub fn numel(&self) -> usize {
        self.params.iter().fold(0usize, |acc, p| {
            acc.saturating_add(p.shape().iter().fold(1usize, |n, &d| n.saturating_mul(d)))
        })
    }

    pub fn new(params: Vec<Var>, lr: f64) -> Self {
        Sgd { params, lr }
    }
    pub fn zero_grad(&self) {
        for p in &self.params {
            p.zero_grad();
        }
    }
    pub fn step(&self) {
        for p in &self.params {
            let updated = ewise(&p.value(), &p.grad(), |w, g| w - self.lr * g);
            p.set_value(updated);
        }
    }
}

/// Adam (Kingma & Ba): momentos de 1ª e 2ª ordem com correção de viés.
/// O optimizer padrão para Transformers.
pub struct Adam {
    params: Vec<Var>,
    lr: f64,
    beta1: f64,
    beta2: f64,
    eps: f64,
    m: Vec<Tensor>,
    v: Vec<Tensor>,
    t: u32,
}

impl Adam {
    /// Nº total de elementos dos parâmetros — o trabalho de um `step` (a ponte usa-o para correr
    /// um `step` grande fora do escalonador). Saturado.
    pub fn numel(&self) -> usize {
        self.params.iter().fold(0usize, |acc, p| {
            acc.saturating_add(p.shape().iter().fold(1usize, |n, &d| n.saturating_mul(d)))
        })
    }

    pub fn new(params: Vec<Var>, lr: f64) -> Self {
        let m = params.iter().map(|p| Tensor::zeros(p.value().shape)).collect();
        let v = params.iter().map(|p| Tensor::zeros(p.value().shape)).collect();
        Adam { params, lr, beta1: 0.9, beta2: 0.999, eps: 1e-8, m, v, t: 0 }
    }

    pub fn zero_grad(&self) {
        for p in &self.params {
            p.zero_grad();
        }
    }

    pub fn step(&mut self) {
        self.t += 1;
        let (b1, b2) = (self.beta1, self.beta2);
        let bc1 = 1.0 - b1.powi(self.t as i32); // correção de viés
        let bc2 = 1.0 - b2.powi(self.t as i32);
        for i in 0..self.params.len() {
            let g = self.params[i].grad();
            // m = b1·m + (1−b1)·g ;  v = b2·v + (1−b2)·g²
            self.m[i] = ewise(&self.m[i], &g, |m, g| b1 * m + (1.0 - b1) * g);
            self.v[i] = ewise(&self.v[i], &g, |v, g| b2 * v + (1.0 - b2) * g * g);
            let mhat = map(&self.m[i], |m| m / bc1);
            let vhat = map(&self.v[i], |v| v / bc2);
            let step = ewise(&mhat, &vhat, |m, v| self.lr * m / (v.sqrt() + self.eps));
            let updated = ewise(&self.params[i].value(), &step, |w, s| w - s);
            self.params[i].set_value(updated);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autograd::{self as ag};

    // Treina W para X @ W ≈ T e devolve (loss_inicial, loss_final).
    fn treina<O: FnMut(&Var)>(mut step_fn: O, iters: usize) -> (f64, f64) {
        let x = Tensor::matrix(4, 2, vec![1.0, 1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 4.0]).unwrap();
        let t = Tensor::matrix(4, 1, vec![3.0, 5.0, 7.0, 9.0]).unwrap(); // y = 2x+1
        let w = Var::new(Tensor::matrix(2, 1, vec![0.0, 0.0]).unwrap());
        let mut first = 0.0;
        let mut last = 0.0;
        for k in 0..iters {
            w.zero_grad();
            let loss = ag::mse(&ag::matmul(&Var::new(x.clone()), &w), &t);
            last = loss.value().data[0];
            if k == 0 {
                first = last;
            }
            ag::backward(&loss);
            step_fn(&w);
        }
        (first, last)
    }

    #[test]
    fn sgd_baixa_a_loss() {
        let (first, last) = treina(|w| Sgd::new(vec![w.clone()], 0.02).step(), 100);
        assert!(last < first * 0.01, "SGD: {first} -> {last}");
    }

    #[test]
    fn adam_converge() {
        // um Adam persistente (mantém os momentos) ao longo das iterações.
        let x = Tensor::matrix(4, 2, vec![1.0, 1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 4.0]).unwrap();
        let t = Tensor::matrix(4, 1, vec![3.0, 5.0, 7.0, 9.0]).unwrap();
        let w = Var::new(Tensor::matrix(2, 1, vec![0.0, 0.0]).unwrap());
        let mut opt = Adam::new(vec![w.clone()], 0.1);
        let mut first = 0.0;
        let mut last = 0.0;
        for k in 0..300 {
            opt.zero_grad();
            let loss = ag::mse(&ag::matmul(&Var::new(x.clone()), &w), &t);
            last = loss.value().data[0];
            if k == 0 {
                first = last;
            }
            ag::backward(&loss);
            opt.step();
        }
        assert!(last < 0.01 && last < first, "Adam: {first} -> {last}");
        // W aprendido ≈ [1, 2]
        let wf = w.value().data;
        assert!((wf[0] - 1.0).abs() < 0.2 && (wf[1] - 2.0).abs() < 0.2, "W = {wf:?}");
    }
}
