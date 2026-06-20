//! Camadas de rede neuronal sobre `linalg` — o caminho para inferência real.
//! `Linear`, `relu`, `layernorm` e atenção *scaled dot-product* são os blocos de
//! um Transformer. Compõe diretamente com `linalg::Tensor`.

use crate::linalg::{self, Tensor};
use crate::codes::{err, Code};

/// Uma camada linear (densa): `y = x @ w + b`.
/// `w`: `[in, out]`, `b`: `[out]`. `forward(x: [n, in]) -> [n, out]`.
pub struct Linear {
    pub w: Tensor,
    pub b: Tensor,
}

impl Linear {
    pub fn new(w: Tensor, b: Tensor) -> Self {
        Linear { w, b }
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor, String> {
        let mut y = linalg::matmul(x, &self.w)?; // [n, out]
        add_bias(&mut y, &self.b)?;
        Ok(y)
    }
}

/// Soma um vetor de bias `[out]` a cada linha de uma matriz `[n, out]`.
fn add_bias(m: &mut Tensor, b: &Tensor) -> Result<(), String> {
    if m.shape.len() != 2 {
        return Err(err(Code::E0562, "add_bias: expected a 2-D tensor"));
    }
    let (n, out) = (m.shape[0], m.shape[1]);
    if b.shape != vec![out] {
        return Err(format!("add_bias: bias shape {:?} != [{out}]", b.shape));
    }
    for i in 0..n {
        for j in 0..out {
            m.data[i * out + j] += b.data[j];
        }
    }
    Ok(())
}

/// ReLU elemento-a-elemento (reexporta `linalg::relu`).
pub fn relu(x: &Tensor) -> Tensor {
    linalg::relu(x)
}

/// Softmax por LINHA de uma matriz `[r, c]` (estável). Base da atenção.
pub fn softmax_rows(m: &Tensor) -> Result<Tensor, String> {
    if m.shape.len() != 2 {
        return Err(err(Code::E0562, "softmax_rows: expected a 2-D tensor"));
    }
    let (r, c) = (m.shape[0], m.shape[1]);
    let mut data = vec![0.0f64; r * c];
    for i in 0..r {
        let row = &m.data[i * c..(i + 1) * c];
        let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exps: Vec<f64> = row.iter().map(|x| (x - max).exp()).collect();
        let sum: f64 = exps.iter().sum();
        for j in 0..c {
            data[i * c + j] = exps[j] / sum;
        }
    }
    Ok(Tensor { shape: vec![r, c], data })
}

/// Layer normalization por linha: `(x - média) / sqrt(var + eps) * gamma + beta`.
/// `x`: `[n, d]`; `gamma`, `beta`: `[d]`.
pub fn layernorm(x: &Tensor, gamma: &Tensor, beta: &Tensor, eps: f64) -> Result<Tensor, String> {
    if x.shape.len() != 2 {
        return Err(err(Code::E0562, "layernorm: expected a 2-D tensor"));
    }
    let (n, d) = (x.shape[0], x.shape[1]);
    if gamma.shape != vec![d] || beta.shape != vec![d] {
        return Err(format!("layernorm: gamma/beta must be [{d}]"));
    }
    let mut data = vec![0.0f64; n * d];
    for i in 0..n {
        let row = &x.data[i * d..(i + 1) * d];
        let mean: f64 = row.iter().sum::<f64>() / d as f64;
        let var: f64 = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / d as f64;
        let denom = (var + eps).sqrt();
        for j in 0..d {
            data[i * d + j] = (row[j] - mean) / denom * gamma.data[j] + beta.data[j];
        }
    }
    Ok(Tensor { shape: vec![n, d], data })
}

/// Atenção *scaled dot-product* (uma cabeça): `softmax(q @ kᵀ / sqrt(d)) @ v`.
/// `q`, `k`, `v`: `[s, d]` → resultado `[s, d]`.
pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Result<Tensor, String> {
    if q.shape.len() != 2 {
        return Err(err(Code::E0562, "attention: q must be 2-D [s, d]"));
    }
    let d = q.shape[1];
    let kt = linalg::transpose(k)?; // [d, s]
    let scores = linalg::matmul(q, &kt)?; // [s, s]
    let scaled = linalg::scale(&scores, 1.0 / (d as f64).sqrt());
    let weights = softmax_rows(&scaled)?; // [s, s], normalizado por linha
    linalg::matmul(&weights, v) // [s, d]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: &[f64], b: &[f64]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn linear_forward() {
        // x=[1,2] (1×2), w=identidade 2×2, b=[10,20] → [11,22]
        let x = Tensor::matrix(1, 2, vec![1.0, 2.0]).unwrap();
        let w = Tensor::matrix(2, 2, vec![1.0, 0.0, 0.0, 1.0]).unwrap();
        let b = Tensor::vector(vec![10.0, 20.0]);
        let y = Linear::new(w, b).forward(&x).unwrap();
        assert_eq!(y.shape, vec![1, 2]);
        assert!(approx(&y.data, &[11.0, 22.0]));
    }

    #[test]
    fn softmax_rows_normaliza_cada_linha() {
        let m = Tensor::matrix(2, 2, vec![1.0, 1.0, 0.0, 100.0]).unwrap();
        let s = softmax_rows(&m).unwrap();
        // linha 0: [0.5, 0.5]; linha 1: ~[0, 1]
        assert!(approx(&s.data[0..2], &[0.5, 0.5]));
        assert!((s.data[2] - 0.0).abs() < 1e-4 && (s.data[3] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn layernorm_normaliza() {
        // row [1,2,3]: mean 2 → normalizado tem média ~0.
        let x = Tensor::matrix(1, 3, vec![1.0, 2.0, 3.0]).unwrap();
        let g = Tensor::vector(vec![1.0, 1.0, 1.0]);
        let b = Tensor::vector(vec![0.0, 0.0, 0.0]);
        let y = layernorm(&x, &g, &b, 1e-5).unwrap();
        let mean: f64 = y.data.iter().sum::<f64>() / 3.0;
        assert!(mean.abs() < 1e-4);
        // simétrico: primeiro e último elementos são opostos.
        assert!((y.data[0] + y.data[2]).abs() < 1e-4);
    }

    #[test]
    fn attention_forma_e_media_ponderada() {
        // q=k=0 → scores 0 → softmax uniforme → saída = média das linhas de v.
        let q = Tensor::matrix(2, 2, vec![0.0, 0.0, 0.0, 0.0]).unwrap();
        let k = q.clone();
        let v = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let out = attention(&q, &k, &v).unwrap();
        assert_eq!(out.shape, vec![2, 2]);
        // cada linha = média de v = [2, 3]
        assert!(approx(&out.data, &[2.0, 3.0, 2.0, 3.0]));
    }

    #[test]
    fn linear_shape_mismatch_e_erro() {
        let x = Tensor::matrix(1, 3, vec![0.0; 3]).unwrap(); // in=3
        let w = Tensor::matrix(2, 2, vec![0.0; 4]).unwrap(); // espera in=2
        let b = Tensor::vector(vec![0.0, 0.0]);
        assert!(Linear::new(w, b).forward(&x).is_err());
    }
}
