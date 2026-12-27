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

/// Tensores com nome, pela ordem.
pub type Named = Vec<(String, Tensor)>;

/// O tipo dos números ao gravar com [`save_tensors`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dtype {
    F64,
    F32,
    Bf16,
    F16,
}

impl Dtype {
    /// `"f64"`, `"f32"`, `"bf16"` ou `"f16"`.
    pub fn parse(s: &str) -> Option<Dtype> {
        Some(match s {
            "f64" => Dtype::F64,
            "f32" => Dtype::F32,
            "bf16" => Dtype::Bf16,
            "f16" => Dtype::F16,
            _ => return None,
        })
    }
}

/// Grava tensores com nome e metadados (AEP-0045 §6), pela ordem dada. Em `f64` a ida e
/// volta é exacta (um treino retomado é bit-idêntico); `f32`, `bf16` e `f16` são para
/// exportar. Os dois de 16 bits passam por `f32` primeiro (o `f64 → f32` e o `f32 → 16 bits`
/// arredondam ambos ao mais próximo, com empates para o par), como o `.half()` do PyTorch a
/// partir de um `float64`.
pub fn save_tensors(named: &[(String, Tensor)], meta: &[(String, String)], dtype: Dtype) -> Vec<u8> {
    let infos: Vec<TensorInfo> = named
        .iter()
        .map(|(name, t)| {
            let (dt, data) = match dtype {
                Dtype::F64 => ("F64", safetensors::f64_to_le_bytes(&t.data)),
                Dtype::F32 => {
                    let v: Vec<f32> = t.data.iter().map(|&x| x as f32).collect();
                    ("F32", safetensors::f32_to_le_bytes(&v))
                }
                Dtype::Bf16 => ("BF16", t.data.iter().flat_map(|&x| safetensors::f32_to_bf16(x as f32).to_le_bytes()).collect()),
                Dtype::F16 => ("F16", t.data.iter().flat_map(|&x| safetensors::f32_to_f16(x as f32).to_le_bytes()).collect()),
            };
            TensorInfo { name: name.clone(), dtype: dt.into(), shape: t.shape.clone(), data }
        })
        .collect();
    safetensors::save_meta(&infos, meta)
}

/// Lê tensores e metadados pela ordem do ficheiro, ampliados para `f64` (F64, F32, F16, BF16).
pub fn load_tensors(bytes: &[u8]) -> Result<(Named, safetensors::Meta), String> {
    let (infos, meta) = safetensors::load_meta(bytes)?;
    let ts = infos
        .into_iter()
        .map(|i| {
            let data = match i.dtype.as_str() {
                "F64" => safetensors::le_bytes_to_f64(&i.data),
                "F32" => safetensors::le_bytes_to_f32(&i.data).into_iter().map(|x| x as f64).collect(),
                "F16" => safetensors::le_bytes_to_f16(&i.data),
                "BF16" => safetensors::le_bytes_to_bf16(&i.data),
                other => return Err(format!("checkpoint: `{}` has dtype `{other}`; expected F64, F32, F16 or BF16", i.name)),
            };
            Ok((i.name, Tensor { shape: i.shape, data }))
        })
        .collect::<Result<_, String>>()?;
    Ok((ts, meta))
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
        out.insert(format!("layers.{i}.wq.w"), permute_qk_cols(&tr(&format!("{p}.self_attn.q_proj.weight"))?, n_heads, head_dim, &format!("{p}.self_attn.q_proj"))?);
        out.insert(format!("layers.{i}.wk.w"), permute_qk_cols(&tr(&format!("{p}.self_attn.k_proj.weight"))?, n_kv_heads, head_dim, &format!("{p}.self_attn.k_proj"))?);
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

/// Converte um checkpoint **HuggingFace GPT-2** (`model.safetensors` do `openai-community/gpt2`
/// e afins) nos nomes do [`crate::gpt::Gpt`] com cabeça partilhada. O GPT-2 guarda as projecções
/// como `Conv1D` em `[in, out]` — o mesmo layout da `Linear` da Ayize, por isso nada é transposto.
/// O `c_attn` `[d, 3d]` é cortado em Q, K e V (colunas `[0,d)`, `[d,2d)`, `[2d,3d)`). O buffer
/// `attn.bias` (a máscara causal) é ignorado: a atenção da Ayize já é causal.
pub fn load_gpt2_hf(bytes: &[u8]) -> Result<HashMap<String, Tensor>, String> {
    let hf = load_state(bytes)?;
    // Os checkpoints `GPT2LMHeadModel` gravados pelo `save_pretrained` levam o prefixo
    // `transformer.`; o do `openai-community/gpt2` não.
    let prefix = if hf.contains_key("transformer.wte.weight") { "transformer." } else { "" };
    let get = |name: &str| -> Result<Tensor, String> {
        hf.get(&format!("{prefix}{name}"))
            .cloned()
            .ok_or_else(|| format!("hf-gpt2: missing tensor `{prefix}{name}`"))
    };
    let mut out = HashMap::new();
    out.insert("tok.table".into(), get("wte.weight")?);
    out.insert("pos.table".into(), get("wpe.weight")?);
    out.insert("lnf.gamma".into(), get("ln_f.weight")?);
    out.insert("lnf.beta".into(), get("ln_f.bias")?);
    let mut i = 0;
    while hf.contains_key(&format!("{prefix}h.{i}.ln_1.weight")) {
        let (p, o) = (format!("h.{i}"), format!("blocks.{i}"));
        out.insert(format!("{o}.ln1.gamma"), get(&format!("{p}.ln_1.weight"))?);
        out.insert(format!("{o}.ln1.beta"), get(&format!("{p}.ln_1.bias"))?);
        out.insert(format!("{o}.ln2.gamma"), get(&format!("{p}.ln_2.weight"))?);
        out.insert(format!("{o}.ln2.beta"), get(&format!("{p}.ln_2.bias"))?);
        let w = get(&format!("{p}.attn.c_attn.weight"))?;
        let b = get(&format!("{p}.attn.c_attn.bias"))?;
        if w.shape.len() != 2 || w.shape[1] % 3 != 0 || b.shape != [w.shape[1]] {
            return Err(format!("hf-gpt2: `{p}.attn.c_attn` must be [d, 3d] with a [3d] bias, got {:?} / {:?}", w.shape, b.shape));
        }
        let d = w.shape[1] / 3;
        for (j, name) in ["wq", "wk", "wv"].iter().enumerate() {
            out.insert(format!("{o}.{name}.w"), cols(&w, j * d, d));
            out.insert(format!("{o}.{name}.b"), Tensor { shape: vec![d], data: b.data[j * d..(j + 1) * d].to_vec() });
        }
        for (ours, theirs) in [("wo", "attn.c_proj"), ("fc1", "mlp.c_fc"), ("fc2", "mlp.c_proj")] {
            out.insert(format!("{o}.{ours}.w"), get(&format!("{p}.{theirs}.weight"))?);
            out.insert(format!("{o}.{ours}.b"), get(&format!("{p}.{theirs}.bias"))?);
        }
        i += 1;
    }
    if i == 0 {
        return Err("hf-gpt2: no transformer blocks (`h.0.ln_1.weight`) found".into());
    }
    Ok(out)
}

/// Colunas `[start, start+n)` de uma matriz `[rows, cols]`.
fn cols(w: &Tensor, start: usize, n: usize) -> Tensor {
    let (rows, c) = (w.shape[0], w.shape[1]);
    let data = (0..rows).flat_map(|r| w.data[r * c + start..r * c + start + n].iter().copied()).collect();
    Tensor { shape: vec![rows, n], data }
}

/// Permuta as colunas de saída de `[in, n_heads·head_dim]` (já transposta) para converter
/// o RoPE *rotate_half* (HF: par `(j, j+hd/2)`) no *interleaved* (Ayize: par `(2j, 2j+1)`):
/// por cabeça, `nova[2j] = velha[j]` e `nova[2j+1] = velha[j+hd/2]`.
///
/// A forma vem do ficheiro e a geometria (`n_heads`, `head_dim`) do chamador: se não baterem
/// certo é `Err` — antes indexava fora dos limites (pânico, achado pelo cargo-fuzz) e, com
/// `head_dim` ímpar, deixava a última coluna de cada cabeça a zero em silêncio.
fn permute_qk_cols(w: &Tensor, n_heads: usize, head_dim: usize, name: &str) -> Result<Tensor, String> {
    let want = n_heads.checked_mul(head_dim);
    if w.shape.len() != 2 || head_dim == 0 || !head_dim.is_multiple_of(2) || want != Some(w.shape[1]) || w.shape[0].checked_mul(w.shape[1]) != Some(w.data.len()) {
        return Err(format!(
            "hf-llama: `{name}` has shape {:?} (transposed) but the model expects [d, n_heads·head_dim] = [d, {n_heads}·{head_dim}] with an even, non-zero head_dim",
            w.shape
        ));
    }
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
    Ok(Tensor { shape: vec![rows, cols], data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llama_hf_com_geometria_errada_e_erro_nao_panico() {
        // Regressão (cargo-fuzz, alvo `checkpoint`): um `q_proj` cuja largura não é
        // `n_heads·head_dim` fazia o `permute_qk_cols` indexar fora dos limites (pânico).
        let m = |r: usize, c: usize| Tensor::matrix(r, c, vec![0.5; r * c]).unwrap();
        let v = |n: usize| Tensor { shape: vec![n], data: vec![1.0; n] };
        let named = vec![
            ("model.embed_tokens.weight".to_string(), m(3, 2)),
            ("model.norm.weight".to_string(), v(2)),
            ("model.layers.0.input_layernorm.weight".to_string(), v(2)),
            ("model.layers.0.post_attention_layernorm.weight".to_string(), v(2)),
            // HF guarda [out, in]: depois de transposto fica [2, 4].
            ("model.layers.0.self_attn.q_proj.weight".to_string(), m(4, 2)),
            ("model.layers.0.self_attn.k_proj.weight".to_string(), m(4, 2)),
        ];
        let bytes = save_state(&named);
        // 4 cabeças × head_dim 2 = 8 colunas pedidas, o ficheiro só tem 4.
        let err = load_llama_hf(&bytes, 4, 4, 2).expect_err("forma incompatível tem de ser Err");
        assert!(err.contains("q_proj"), "{err}");
        // head_dim ímpar: antes a última coluna de cada cabeça ficava a zero em silêncio.
        let err = load_llama_hf(&bytes, 4, 4, 1).expect_err("head_dim ímpar tem de ser Err");
        assert!(err.contains("even"), "{err}");
    }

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

    /// Um checkpoint com os nomes do HF GPT-2 (d=4, 1 bloco, vocab 7, contexto 5, hidden 8).
    fn hf_gpt2_tiny(skip: Option<&str>) -> Vec<u8> {
        let (v, d, ctx, h) = (7usize, 4usize, 5usize, 8usize);
        let mk = |shape: Vec<usize>, base: f64| {
            let n: usize = shape.iter().product();
            Tensor { shape, data: (0..n).map(|k| base + k as f64).collect() }
        };
        let named: Vec<(String, Tensor)> = [
            ("wte.weight", mk(vec![v, d], 0.0)),
            ("wpe.weight", mk(vec![ctx, d], 100.0)),
            ("ln_f.weight", mk(vec![d], 200.0)),
            ("ln_f.bias", mk(vec![d], 300.0)),
            ("h.0.ln_1.weight", mk(vec![d], 400.0)),
            ("h.0.ln_1.bias", mk(vec![d], 500.0)),
            ("h.0.ln_2.weight", mk(vec![d], 600.0)),
            ("h.0.ln_2.bias", mk(vec![d], 700.0)),
            ("h.0.attn.bias", mk(vec![1, 1, ctx, ctx], 0.0)),
            ("h.0.attn.c_attn.weight", mk(vec![d, 3 * d], 1000.0)),
            ("h.0.attn.c_attn.bias", mk(vec![3 * d], 2000.0)),
            ("h.0.attn.c_proj.weight", mk(vec![d, d], 3000.0)),
            ("h.0.attn.c_proj.bias", mk(vec![d], 4000.0)),
            ("h.0.mlp.c_fc.weight", mk(vec![d, h], 5000.0)),
            ("h.0.mlp.c_fc.bias", mk(vec![h], 6000.0)),
            ("h.0.mlp.c_proj.weight", mk(vec![h, d], 7000.0)),
            ("h.0.mlp.c_proj.bias", mk(vec![d], 8000.0)),
        ]
        .into_iter()
        .filter(|(k, _)| Some(*k) != skip)
        .map(|(k, t)| (k.to_string(), t))
        .collect();
        save_state(&named)
    }

    #[test]
    fn gpt2_hf_corta_c_attn_em_q_k_v_por_colunas() {
        let m = load_gpt2_hf(&hf_gpt2_tiny(None)).unwrap();
        // c_attn.weight [4, 12] com valores 1000 + linha*12 + coluna.
        for (j, name) in ["wq", "wk", "wv"].iter().enumerate() {
            let w = &m[&format!("blocks.0.{name}.w")];
            assert_eq!(w.shape, vec![4, 4]);
            for r in 0..4 {
                for c in 0..4 {
                    assert_eq!(w.data[r * 4 + c], 1000.0 + (r * 12 + j * 4 + c) as f64, "{name}[{r},{c}]");
                }
            }
            assert_eq!(m[&format!("blocks.0.{name}.b")].data[0], 2000.0 + (j * 4) as f64);
        }
        assert_eq!(m["blocks.0.fc2.w"].shape, vec![8, 4]);
        assert!(!m.keys().any(|k| k.contains("attn.bias")), "a máscara causal não é um peso");
    }

    #[test]
    fn gpt2_hf_constroi_o_modelo_e_falha_com_tensor_em_falta() {
        let g = crate::gpt::Gpt::from_gpt2_hf(&hf_gpt2_tiny(None), 2).unwrap();
        assert!(g.is_tied());
        assert_eq!((g.vocab, g.d, g.block_size, g.n_layers, g.hidden()), (7, 4, 5, 1, 8));
        assert_eq!(g.forward(&[1, 2, 3]).shape(), vec![3, 7]);
        let e = crate::gpt::Gpt::from_gpt2_hf(&hf_gpt2_tiny(Some("h.0.mlp.c_fc.bias")), 2).err().unwrap();
        assert!(e.contains("c_fc.bias"), "{e}");
        assert!(crate::gpt::Gpt::from_gpt2_hf(&hf_gpt2_tiny(None), 3).is_err(), "d=4 não divide por 3 cabeças");
    }

}

#[cfg(test)]
mod tensors_tests {
    use super::*;

    fn t(shape: Vec<usize>, data: Vec<f64>) -> Tensor {
        Tensor { shape, data }
    }

    #[test]
    fn ida_e_volta_em_f64_e_exacta_e_pela_ordem() {
        let named = vec![
            ("z".to_string(), t(vec![2, 2], vec![0.1, -1e-300, f64::MAX, std::f64::consts::PI])),
            ("a".to_string(), t(vec![3], vec![1.0 / 3.0, -0.0, 5e-324])),
        ];
        let meta = vec![("step".to_string(), "12".to_string())];
        let (back, m) = load_tensors(&save_tensors(&named, &meta, Dtype::F64)).unwrap();
        assert_eq!(m, meta);
        assert_eq!(back.len(), 2);
        for ((n1, a), (n2, b)) in named.iter().zip(&back) {
            assert_eq!(n1, n2);
            assert_eq!(a.shape, b.shape);
            let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&a.data), bits(&b.data), "{n1}");
        }
    }

    #[test]
    fn exportar_arredonda_em_cada_dtype() {
        let named = vec![("w".to_string(), t(vec![3], vec![0.1, 1.0, 65519.0]))];
        let lido = |d| load_tensors(&save_tensors(&named, &[], d)).unwrap().0[0].1.data.clone();
        assert_eq!(lido(Dtype::F32), vec![0.1f32 as f64, 1.0, 65519.0]);
        assert_eq!(lido(Dtype::F16), vec![0.0999755859375, 1.0, 65504.0]);
        assert_eq!(lido(Dtype::Bf16), vec![0.10009765625, 1.0, 65536.0]);
    }
}
