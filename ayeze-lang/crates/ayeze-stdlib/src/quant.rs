//! Quantização int8 — a assinatura do ggml/llama.cpp para inferência eficiente.
//! Guarda os pesos como `i8` (4× menos memória que `f32`) com uma escala por linha;
//! a precisão é retida o suficiente para inferência. É a contraparte de eficiência
//! do `linalg` (que é f32).
//!
//! Esquema: quantização **simétrica por linha**. Para cada linha,
//! `scale = max(|x|)/127`; `q = round(x/scale)` em `[-127, 127]`;
//! desquantiza com `x ≈ q · scale`.

use crate::linalg::{self, Tensor};

/// Um tensor quantizado: dados `i8` + uma escala `f32` por linha.
#[derive(Debug, Clone, PartialEq)]
pub struct QTensor {
    pub shape: Vec<usize>, // [linhas, colunas]
    pub data: Vec<i8>,
    pub scales: Vec<f32>, // uma por linha
}

impl QTensor {
    /// Bytes ocupados (i8 dados + f32 escalas) — para comparar com o f32 original.
    pub fn bytes(&self) -> usize {
        self.data.len() + self.scales.len() * 4
    }
}

/// Quantiza uma matriz 2D `f32` para int8 (simétrico, por linha).
pub fn quantize(t: &Tensor) -> QTensor {
    assert!(t.shape.len() == 2, "quantize espera um tensor 2D");
    let (r, c) = (t.shape[0], t.shape[1]);
    let mut data = vec![0i8; r * c];
    let mut scales = vec![0.0f32; r];
    for i in 0..r {
        let row = &t.data[i * c..(i + 1) * c];
        let amax = row.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        let scale = if amax > 0.0 { amax / 127.0 } else { 1.0 };
        scales[i] = scale;
        for j in 0..c {
            let q = (row[j] / scale).round().clamp(-127.0, 127.0);
            data[i * c + j] = q as i8;
        }
    }
    QTensor { shape: t.shape.clone(), data, scales }
}

/// Desquantiza de volta para `f32` (aproximação do original).
pub fn dequantize(q: &QTensor) -> Tensor {
    let (r, c) = (q.shape[0], q.shape[1]);
    let mut data = vec![0.0f32; r * c];
    for i in 0..r {
        let s = q.scales[i];
        for j in 0..c {
            data[i * c + j] = q.data[i * c + j] as f32 * s;
        }
    }
    Tensor { shape: q.shape.clone(), data }
}

/// Matmul com o operando direito quantizado: `a @ dequant(qw)`. É como um modelo
/// quantizado infere — pesos em int8 na memória, desquantizados para o cálculo.
pub fn qmatmul(a: &Tensor, qw: &QTensor) -> Result<Tensor, String> {
    linalg::matmul(a, &dequantize(qw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel_close(a: &[f32], b: &[f32], tol: f32) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                let denom = x.abs().max(1.0);
                (x - y).abs() / denom < tol
            })
    }

    #[test]
    fn round_trip_aproxima_o_original() {
        let t = Tensor::matrix(2, 4, vec![1.0, -2.0, 3.5, 0.0, -10.0, 5.0, 2.5, -7.0]).unwrap();
        let q = quantize(&t);
        let back = dequantize(&q);
        // erro de int8 por linha ~ amax/254 → ~0.5% relativo.
        assert!(rel_close(&back.data, &t.data, 0.02), "{:?} vs {:?}", back.data, t.data);
    }

    #[test]
    fn poupa_4x_de_memoria() {
        let t = Tensor::matrix(64, 64, vec![0.5; 64 * 64]).unwrap();
        let q = quantize(&t);
        let f32_bytes = t.data.len() * 4;
        // i8 (1B) + escalas (64*4B) << f32 (4B): ~4x menos.
        assert!(q.bytes() * 3 < f32_bytes, "{} vs {}", q.bytes(), f32_bytes);
    }

    #[test]
    fn qmatmul_aproxima_o_f32() {
        let a = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, -1.0, 0.5, 2.0]).unwrap();
        let w = Tensor::matrix(3, 2, vec![0.5, -1.0, 2.0, 1.5, -0.5, 0.25]).unwrap();
        let exact = linalg::matmul(&a, &w).unwrap();
        let quant = qmatmul(&a, &quantize(&w)).unwrap();
        assert!(rel_close(&quant.data, &exact.data, 0.03), "{:?} vs {:?}", quant.data, exact.data);
    }

    #[test]
    fn linha_de_zeros_nao_rebenta() {
        let t = Tensor::matrix(1, 3, vec![0.0, 0.0, 0.0]).unwrap();
        assert_eq!(dequantize(&quantize(&t)).data, vec![0.0, 0.0, 0.0]);
    }
}
