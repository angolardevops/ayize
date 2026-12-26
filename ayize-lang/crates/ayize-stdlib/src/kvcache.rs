//! KV-cache — a otimização central do llama.cpp para geração autoregressiva.
//!
//! Sem cache, cada novo token recomputa as projeções K e V de TODOS os tokens
//! anteriores (geração O(n²) em recomputação). Com cache, K e V de cada token são
//! calculados UMA vez e reutilizados: cada passo só projeta o token novo e atende
//! aos K/V em cache. É inferência pura (forward-only, `f64`), à parte do treino.

use crate::codes::{err, Code};
use crate::linalg::{self, Tensor};

/// Atenção causal com KV-cache: mantém K e V acumulados entre passos.
pub struct KvAttention {
    wq: Tensor, // [d, d]
    wk: Tensor,
    wv: Tensor,
    kc: Vec<f64>, // K em cache, achatado [t, d]
    vc: Vec<f64>, // V em cache, achatado [t, d]
    t: usize,     // tokens em cache
    d: usize,
}

fn row_proj(x: &[f64], w: &Tensor) -> Result<Vec<f64>, String> {
    let xt = Tensor::matrix(1, x.len(), x.to_vec())?;
    Ok(linalg::cpu_fallback(|| linalg::matmul(&xt, w))?.data)
}

impl KvAttention {
    /// `Err` (E0562) se as três matrizes não forem quadradas e do mesmo tamanho: a cache é lida em
    /// linhas de `d`, e com outras formas misturava tokens em silêncio.
    pub fn new(wq: Tensor, wk: Tensor, wv: Tensor) -> Result<Self, String> {
        let d = wq.shape.first().copied().unwrap_or(0);
        for (name, w) in [("wq", &wq), ("wk", &wk), ("wv", &wv)] {
            if d == 0 || w.shape != [d, d] {
                return Err(err(Code::E0562, format!(
                    "KvAttention: wq, wk and wv must be square matrices [d, d] of the same size, got {name} of shape {:?} (wq is {:?})",
                    w.shape, wq.shape
                )));
            }
        }
        Ok(KvAttention { wq, wk, wv, kc: Vec::new(), vc: Vec::new(), t: 0, d })
    }

    pub fn cache_len(&self) -> usize {
        self.t
    }

    /// Processa o próximo token `x_t` (`[d]`): projeta q/k/v, mete k/v em cache, e
    /// atende `q` a TODOS os k/v em cache (causal por construção). Devolve `[d]`.
    pub fn step(&mut self, x_t: &[f64]) -> Result<Vec<f64>, String> {
        let d = self.d;
        if x_t.len() != d {
            return Err(err(Code::E0562, format!("KvAttention.step: x must have {d} values (the model dimension), got {}", x_t.len())));
        }
        let q = row_proj(x_t, &self.wq)?;
        let k = row_proj(x_t, &self.wk)?;
        let v = row_proj(x_t, &self.wv)?;
        self.kc.extend_from_slice(&k); // K/V deste token: calculados UMA vez
        self.vc.extend_from_slice(&v);
        self.t += 1;

        // scores = q · k_i / sqrt(d), para cada k em cache
        let scale = 1.0 / (d as f64).sqrt();
        let mut scores: Vec<f64> = (0..self.t)
            .map(|i| {
                let ki = &self.kc[i * d..(i + 1) * d];
                q.iter().zip(ki).map(|(a, b)| a * b).sum::<f64>() * scale
            })
            .collect();
        // softmax estável
        let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut sum = 0.0;
        for s in scores.iter_mut() {
            *s = (*s - max).exp();
            sum += *s;
        }
        // saída = Σ_i w_i · v_i
        let mut out = vec![0.0f64; d];
        for (w, vrow) in scores.iter().zip(self.vc.chunks_exact(d)) {
            let w = w / sum;
            for (o, vj) in out.iter_mut().zip(vrow) {
                *o += w * vj;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Atenção causal completa (sem cache): projeta tudo, e cada query i atende a 0..=i.
    fn full_causal(x: &Tensor, wq: &Tensor, wk: &Tensor, wv: &Tensor) -> Tensor {
        let (s, d) = (x.shape[0], x.shape[1]);
        let q = linalg::matmul(x, wq).unwrap();
        let k = linalg::matmul(x, wk).unwrap();
        let v = linalg::matmul(x, wv).unwrap();
        let scale = 1.0 / (d as f64).sqrt();
        let mut out = vec![0.0f64; s * d];
        for i in 0..s {
            let mut scores = vec![0.0f64; i + 1];
            for (j, sc) in scores.iter_mut().enumerate() {
                *sc = (0..d).map(|t| q.data[i * d + t] * k.data[j * d + t]).sum::<f64>() * scale;
            }
            let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let mut sum = 0.0;
            for sc in scores.iter_mut() {
                *sc = (*sc - max).exp();
                sum += *sc;
            }
            for (j, &w) in scores.iter().enumerate() {
                for t in 0..d {
                    out[i * d + t] += (w / sum) * v.data[j * d + t];
                }
            }
        }
        Tensor { shape: vec![s, d], data: out }
    }

    #[test]
    fn cache_iguala_o_calculo_completo() {
        // O KV-cache passo-a-passo tem de dar EXATAMENTE o mesmo que a atenção
        // causal completa — provando que a otimização é correta.
        let d = 4;
        let x = Tensor::matrix(3, d, vec![0.5, -1.0, 2.0, 0.3, 1.0, 0.0, -0.5, 0.8, -0.2, 1.5, 0.1, -1.0]).unwrap();
        let wq = Tensor::matrix(d, d, (0..16).map(|i| 0.1 * i as f64 - 0.7).collect()).unwrap();
        let wk = Tensor::matrix(d, d, (0..16).map(|i| -0.05 * i as f64 + 0.3).collect()).unwrap();
        let wv = Tensor::matrix(d, d, (0..16).map(|i| 0.2 * (i % 5) as f64 - 0.4).collect()).unwrap();

        let full = full_causal(&x, &wq, &wk, &wv);
        let mut cache = KvAttention::new(wq, wk, wv).unwrap();
        for i in 0..3 {
            let out = cache.step(&x.data[i * d..(i + 1) * d]).unwrap();
            let expected = &full.data[i * d..(i + 1) * d];
            assert!(
                out.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-5),
                "passo {i}: {out:?} vs {expected:?}"
            );
        }
        assert_eq!(cache.cache_len(), 3); // K/V de cada token guardados uma vez
    }
}
