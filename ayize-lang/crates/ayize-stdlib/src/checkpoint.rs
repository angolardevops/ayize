//! Ponte modelo ↔ `safetensors`: grava e carrega os pesos de um modelo no formato
//! Hugging Face. Fecha o eixo de interop — treinar na Ayize, gravar, recarregar e
//! inferir (ou carregar pesos de modelos do ecossistema).

use crate::linalg::Tensor;
use crate::safetensors::{self, TensorInfo};
use std::collections::HashMap;

/// Serializa um conjunto de tensores nomeados (o *state dict*) para bytes
/// safetensors. Cada tensor vira `F64` little-endian com a sua forma — assim o
/// *round-trip* dos pesos `f64` da Ayize é **sem perda**.
pub fn save_state(named: &[(String, Tensor)]) -> Vec<u8> {
    let infos: Vec<TensorInfo> = named
        .iter()
        .map(|(name, t)| TensorInfo {
            name: name.clone(),
            dtype: "F64".into(),
            shape: t.shape.clone(),
            data: safetensors::f64_to_le_bytes(&t.data),
        })
        .collect();
    safetensors::save(&infos)
}

/// Carrega um *state dict* de bytes safetensors: nome → `Tensor` (`f64`). Aceita os
/// dtypes em que os modelos do ecossistema vêm: `F64` (pesos da Ayize, sem perda),
/// `F32`, e — o que destrava carregar modelos Hugging Face reais — **`F16`** (IEEE
/// half) e **`BF16`** (bfloat16). Todos são ampliados para `f64`.
pub fn load_state(bytes: &[u8]) -> Result<HashMap<String, Tensor>, String> {
    let infos = safetensors::load(bytes)?;
    infos
        .into_iter()
        .map(|i| {
            let data = match i.dtype.as_str() {
                "F64" => safetensors::le_bytes_to_f64(&i.data),
                "F32" => safetensors::le_bytes_to_f32(&i.data).into_iter().map(|x| x as f64).collect(),
                "F16" => safetensors::le_bytes_to_f16(&i.data),
                "BF16" => safetensors::le_bytes_to_bf16(&i.data),
                other => {
                    return Err(format!(
                        "checkpoint: unsupported dtype `{other}` (expected F64/F32/F16/BF16)"
                    ))
                }
            };
            Ok((i.name, Tensor { shape: i.shape, data }))
        })
        .collect()
}

/// Carrega um checkpoint **HuggingFace Llama** (safetensors) e mapeia-o para o *state
/// dict* do `Llama` da Ayize. Três conversões fecham a interop:
/// 1. **Transpõe** as matrizes `Linear` (HF guarda `[out, in]` e aplica `x·Wᵀ`; a Ayize
///    usa `[in, out]` e aplica `x·W`).
/// 2. **Permuta** as colunas de saída de `q_proj`/`k_proj` por cabeça, convertendo o
///    RoPE *rotate_half* do HF no RoPE *interleaved* da Ayize (são a mesma rotação numa
///    permutação das dimensões — sem isto, um checkpoint real dá lixo).
/// 3. **Amarra** `lm_head` ao *embedding* se o ficheiro não o trouxer (tied embeddings).
///
/// As projeções HF não têm viés → os `.b` ficam a zero (init da `Linear`).
/// `head_dim = d / n_heads`.
pub fn load_llama_hf(
    bytes: &[u8], n_heads: usize, n_kv_heads: usize, head_dim: usize,
) -> Result<HashMap<String, Tensor>, String> {
    let hf = load_state(bytes)?;
    let get = |name: &str| -> Result<Tensor, String> {
        hf.get(name).cloned().ok_or_else(|| format!("hf-llama: missing tensor `{name}`"))
    };
    let tr = |name: &str| -> Result<Tensor, String> { crate::linalg::transpose(&get(name)?) };
    let mut out = HashMap::new();

    out.insert("tok.table".into(), get("model.embed_tokens.weight")?); // [vocab, d] (sem transpor)
    out.insert("rmsf.gamma".into(), get("model.norm.weight")?);
    let head = match hf.get("lm_head.weight") {
        Some(t) => crate::linalg::transpose(t)?,
        None => crate::linalg::transpose(&get("model.embed_tokens.weight")?)?, // tied
    };
    out.insert("head.w".into(), head);

    let mut i = 0;
    while hf.contains_key(&format!("model.layers.{i}.input_layernorm.weight")) {
        let p = format!("model.layers.{i}");
        out.insert(format!("layers.{i}.rms1.gamma"), get(&format!("{p}.input_layernorm.weight"))?);
        out.insert(format!("layers.{i}.rms2.gamma"), get(&format!("{p}.post_attention_layernorm.weight"))?);
        // q/k: transpor E permutar colunas por cabeça (rotate_half → interleaved).
        out.insert(format!("layers.{i}.wq.w"), permute_qk_cols(&tr(&format!("{p}.self_attn.q_proj.weight"))?, n_heads, head_dim));
        out.insert(format!("layers.{i}.wk.w"), permute_qk_cols(&tr(&format!("{p}.self_attn.k_proj.weight"))?, n_kv_heads, head_dim));
        // v/o/mlp: só transpor.
        out.insert(format!("layers.{i}.wv.w"), tr(&format!("{p}.self_attn.v_proj.weight"))?);
        out.insert(format!("layers.{i}.wo.w"), tr(&format!("{p}.self_attn.o_proj.weight"))?);
        out.insert(format!("layers.{i}.gate.w"), tr(&format!("{p}.mlp.gate_proj.weight"))?);
        out.insert(format!("layers.{i}.up.w"), tr(&format!("{p}.mlp.up_proj.weight"))?);
        out.insert(format!("layers.{i}.down.w"), tr(&format!("{p}.mlp.down_proj.weight"))?);
        i += 1;
    }
    Ok(out)
}

/// Permuta as colunas de saída de `[in, n_heads·head_dim]` (já transposta) para converter
/// o RoPE *rotate_half* (HF: par `(j, j+hd/2)`) no *interleaved* (Ayize: par `(2j, 2j+1)`):
/// por cabeça, `nova[2j] = velha[j]` e `nova[2j+1] = velha[j+hd/2]`.
fn permute_qk_cols(w: &Tensor, n_heads: usize, head_dim: usize) -> Tensor {
    let (rows, cols) = (w.shape[0], w.shape[1]);
    let half = head_dim / 2;
    let mut data = vec![0.0f64; rows * cols];
    for r in 0..rows {
        for h in 0..n_heads {
            let base = h * head_dim;
            for j in 0..half {
                data[r * cols + base + 2 * j] = w.data[r * cols + base + j];
                data[r * cols + base + 2 * j + 1] = w.data[r * cols + base + half + j];
            }
        }
    }
    Tensor { shape: vec![rows, cols], data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_de_state_dict() {
        let named = vec![
            ("layer.w".to_string(), Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap()),
            ("layer.b".to_string(), Tensor::vector(vec![0.5, -0.5])),
        ];
        let bytes = save_state(&named);
        let loaded = load_state(&bytes).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded["layer.w"], named[0].1);
        assert_eq!(loaded["layer.b"], named[1].1);
    }

    /// Constrói um ficheiro safetensors com um dtype/bytes arbitrários (simula um
    /// modelo externo) e carrega-o.
    fn load_one(dtype: &str, shape: Vec<usize>, data: Vec<u8>) -> Tensor {
        let bytes = safetensors::save(&[safetensors::TensorInfo {
            name: "w".into(),
            dtype: dtype.into(),
            shape,
            data,
        }]);
        load_state(&bytes).unwrap().remove("w").unwrap()
    }

    #[test]
    fn carrega_f16_bf16_de_modelo_externo() {
        // F16: 1.0 = 0x3C00, -2.0 = 0xC000, 0.5 = 0x3800 (little-endian)
        let f16 = load_one("F16", vec![3], vec![0x00, 0x3C, 0x00, 0xC0, 0x00, 0x38]);
        assert_eq!(f16.data, vec![1.0, -2.0, 0.5]);

        // BF16 = 16 bits altos de um f32: 1.0=0x3F80, -2.0=0xC000, 0.5=0x3F00
        let bf16 = load_one("BF16", vec![3], vec![0x80, 0x3F, 0x00, 0xC0, 0x00, 0x3F]);
        assert_eq!(bf16.data, vec![1.0, -2.0, 0.5]);

        // dtype desconhecido → erro claro (não silêncio)
        let bytes = safetensors::save(&[safetensors::TensorInfo {
            name: "w".into(),
            dtype: "I8".into(),
            shape: vec![1],
            data: vec![0],
        }]);
        assert!(load_state(&bytes).is_err());
    }
}
