//! Quantização int8 — a assinatura do ggml/llama.cpp para inferência eficiente.
//! Guarda os pesos como `i8` (4× menos memória que `f32`) com uma escala por linha;
//! a precisão é retida o suficiente para inferência. É a contraparte de eficiência
//! do `linalg` (que é f32).
//!
//! Esquema: quantização **simétrica por linha**. Para cada linha,
//! `scale = max(|x|)/127`; `q = round(x/scale)` em `[-127, 127]`;
//! desquantiza com `x ≈ q · scale`.

use crate::codes::{err, Code};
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
///
/// `Err` (E0562) se `t` não for 2-D: a escala é por linha.
pub fn quantize(t: &Tensor) -> Result<QTensor, String> {
    let (r, c) = dims_2d(t, "quantize")?;
    let mut data = vec![0i8; r * c];
    let mut scales = vec![0.0f32; r];
    for i in 0..r {
        let row = &t.data[i * c..(i + 1) * c];
        let amax = row.iter().fold(0.0f64, |m, &x| m.max(x.abs()));
        let scale = if amax > 0.0 { amax / 127.0 } else { 1.0 };
        scales[i] = scale as f32; // escalas guardadas em f32 (armazenamento compacto)
        for j in 0..c {
            let q = (row[j] / scale).round().clamp(-127.0, 127.0);
            data[i * c + j] = q as i8;
        }
    }
    Ok(QTensor { shape: t.shape.clone(), data, scales })
}

/// Desquantiza de volta para `f64` (aproximação do original).
pub fn dequantize(q: &QTensor) -> Tensor {
    let (r, c) = (q.shape[0], q.shape[1]);
    let mut data = vec![0.0f64; r * c];
    for i in 0..r {
        let s = q.scales[i] as f64;
        for j in 0..c {
            data[i * c + j] = q.data[i * c + j] as f64 * s;
        }
    }
    Tensor { shape: q.shape.clone(), data }
}

/// Matmul com o operando direito quantizado: `a @ dequant(qw)`. É como um modelo
/// quantizado infere — pesos em int8 na memória, desquantizados para o cálculo.
pub fn qmatmul(a: &Tensor, qw: &QTensor) -> Result<Tensor, String> {
    linalg::matmul(a, &dequantize(qw))
}

// ── int4 (Q4) — a quantização agressiva do llama.cpp (~8× menos que f32) ──

/// Um tensor quantizado a **4 bits** (simétrico, por linha): cada valor ocupa meio
/// byte. Dois nibbles (4 bits, complemento-a-2, alcance `[-7, 7]`) são empacotados
/// por byte. É a contraparte mais agressiva do `QTensor` int8 — metade da memória,
/// mais erro. Usado em pesos onde o tamanho domina (LLMs grandes em hardware modesto).
#[derive(Debug, Clone, PartialEq)]
pub struct Q4Tensor {
    pub shape: Vec<usize>, // [linhas, colunas]
    pub packed: Vec<u8>,   // 2 valores int4 por byte (low nibble = índice par)
    pub scales: Vec<f32>,  // uma por linha
}

impl Q4Tensor {
    /// Bytes ocupados (nibbles empacotados + escalas f32).
    pub fn bytes(&self) -> usize {
        self.packed.len() + self.scales.len() * 4
    }
}

/// Quantiza uma matriz 2D `f32` para int4 (simétrico, por linha, alcance `[-7,7]`).
/// `Err` (E0562) se `t` não for 2-D.
pub fn quantize_q4(t: &Tensor) -> Result<Q4Tensor, String> {
    let (r, c) = dims_2d(t, "quantize_q4")?;
    let mut packed = vec![0u8; r * c.div_ceil(2)];
    let mut scales = vec![0.0f32; r];
    let row_bytes = c.div_ceil(2);
    for (i, scale_i) in scales.iter_mut().enumerate() {
        let row = &t.data[i * c..(i + 1) * c];
        let amax = row.iter().fold(0.0f64, |m, &x| m.max(x.abs()));
        let scale = if amax > 0.0 { amax / 7.0 } else { 1.0 };
        *scale_i = scale as f32;
        for (j, &val) in row.iter().enumerate() {
            let q = (val / scale).round().clamp(-7.0, 7.0) as i8;
            let nib = (q as u8) & 0x0F; // complemento-a-2 de 4 bits
            let byte = i * row_bytes + j / 2;
            if j % 2 == 0 {
                packed[byte] = (packed[byte] & 0xF0) | nib;
            } else {
                packed[byte] = (packed[byte] & 0x0F) | (nib << 4);
            }
        }
    }
    Ok(Q4Tensor { shape: t.shape.clone(), packed, scales })
}

/// Desquantiza int4 de volta para `f64`.
pub fn dequantize_q4(q: &Q4Tensor) -> Tensor {
    let (r, c) = (q.shape[0], q.shape[1]);
    let row_bytes = c.div_ceil(2);
    let mut data = vec![0.0f64; r * c];
    for i in 0..r {
        let s = q.scales[i] as f64;
        for j in 0..c {
            let byte = q.packed[i * row_bytes + j / 2];
            let nib = if j % 2 == 0 { byte & 0x0F } else { byte >> 4 };
            // estende o sinal de 4 → 8 bits: nibbles >= 8 são negativos.
            let val = if nib >= 8 { nib as i8 - 16 } else { nib as i8 };
            data[i * c + j] = val as f64 * s;
        }
    }
    Tensor { shape: q.shape.clone(), data }
}

/// Matmul com o operando direito quantizado a int4: `a @ dequant_q4(qw)`.
pub fn q4matmul(a: &Tensor, qw: &Q4Tensor) -> Result<Tensor, String> {
    linalg::matmul(a, &dequantize_q4(qw))
}

fn dims_2d(t: &Tensor, what: &str) -> Result<(usize, usize), String> {
    match t.shape.as_slice() {
        [r, c] => Ok((*r, *c)),
        other => Err(err(Code::E0562, format!("{what} expects a 2-D tensor [rows, cols], got shape {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel_close(a: &[f64], b: &[f64], tol: f64) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                let denom = x.abs().max(1.0);
                (x - y).abs() / denom < tol
            })
    }

    #[test]
    fn round_trip_aproxima_o_original() {
        let t = Tensor::matrix(2, 4, vec![1.0, -2.0, 3.5, 0.0, -10.0, 5.0, 2.5, -7.0]).unwrap();
        let q = quantize(&t).unwrap();
        let back = dequantize(&q);
        // erro de int8 por linha ~ amax/254 → ~0.5% relativo.
        assert!(rel_close(&back.data, &t.data, 0.02), "{:?} vs {:?}", back.data, t.data);
    }

    #[test]
    fn poupa_4x_de_memoria() {
        let t = Tensor::matrix(64, 64, vec![0.5; 64 * 64]).unwrap();
        let q = quantize(&t).unwrap();
        let f32_bytes = t.data.len() * 4;
        // i8 (1B) + escalas (64*4B) << f32 (4B): ~4x menos.
        assert!(q.bytes() * 3 < f32_bytes, "{} vs {}", q.bytes(), f32_bytes);
    }

    #[test]
    fn qmatmul_aproxima_o_f32() {
        let a = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, -1.0, 0.5, 2.0]).unwrap();
        let w = Tensor::matrix(3, 2, vec![0.5, -1.0, 2.0, 1.5, -0.5, 0.25]).unwrap();
        let exact = linalg::matmul(&a, &w).unwrap();
        let quant = qmatmul(&a, &quantize(&w).unwrap()).unwrap();
        assert!(rel_close(&quant.data, &exact.data, 0.03), "{:?} vs {:?}", quant.data, exact.data);
    }

    #[test]
    fn linha_de_zeros_nao_rebenta() {
        let t = Tensor::matrix(1, 3, vec![0.0, 0.0, 0.0]).unwrap();
        assert_eq!(dequantize(&quantize(&t).unwrap()).data, vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn int4_round_trip_dentro_de_meio_passo() {
        // A garantia honesta da quantização: o erro absoluto de cada valor é, no
        // máximo, meio passo de escala (amax/14 por linha). É exacto nos extremos
        // (±amax → ±7) e degrada no meio — o trade-off do int4.
        let t = Tensor::matrix(2, 5, vec![1.0, -2.0, 3.5, 0.0, 7.0, -10.0, 5.0, 2.5, -7.0, 1.0]).unwrap();
        let back = dequantize_q4(&quantize_q4(&t).unwrap());
        let (r, c) = (2, 5);
        for i in 0..r {
            let row = &t.data[i * c..(i + 1) * c];
            let amax = row.iter().fold(0.0f64, |m, &x| m.max(x.abs()));
            let half_step = amax / 14.0;
            for (j, &orig) in row.iter().enumerate() {
                let err = (back.data[i * c + j] - orig).abs();
                assert!(err <= half_step + 1e-4, "linha {i}: erro {err} > {half_step}");
            }
        }
    }

    #[test]
    fn int4_poupa_quase_8x() {
        // packed = r*ceil(c/2) bytes (0.5B/valor) + escalas → ~8x menos que f32.
        let t = Tensor::matrix(64, 64, vec![0.5; 64 * 64]).unwrap();
        let q = quantize_q4(&t).unwrap();
        let f32_bytes = t.data.len() * 4;
        assert!(q.bytes() * 7 < f32_bytes, "{} vs {}", q.bytes(), f32_bytes);
        // e é ~metade do int8
        assert!(q.bytes() * 3 < quantize(&t).unwrap().bytes() * 4);
    }

    #[test]
    fn int4_coluna_impar_empacota_certo() {
        // c ímpar: o último nibble do byte fica a zero mas não corrompe a leitura.
        let t = Tensor::matrix(1, 3, vec![7.0, -7.0, 3.0]).unwrap();
        let back = dequantize_q4(&quantize_q4(&t).unwrap());
        assert!(rel_close(&back.data, &t.data, 0.12), "{:?}", back.data);
    }

    #[test]
    fn q4matmul_aproxima_o_f32() {
        let a = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, -1.0, 0.5, 2.0]).unwrap();
        let w = Tensor::matrix(3, 2, vec![0.5, -1.0, 2.0, 1.5, -0.5, 0.25]).unwrap();
        let exact = linalg::matmul(&a, &w).unwrap();
        let quant = q4matmul(&a, &quantize_q4(&w).unwrap()).unwrap();
        assert!(rel_close(&quant.data, &exact.data, 0.15), "{:?} vs {:?}", quant.data, exact.data);
    }
}
