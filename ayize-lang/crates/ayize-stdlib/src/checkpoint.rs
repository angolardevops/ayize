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

/// Carrega um *state dict* de bytes safetensors: nome → `Tensor` (`f64`). Aceita
/// `F64` (pesos da Ayize, sem perda) e `F32` (modelos externos, ex.: Hugging Face),
/// convertendo este último para `f64`.
pub fn load_state(bytes: &[u8]) -> Result<HashMap<String, Tensor>, String> {
    let infos = safetensors::load(bytes)?;
    infos
        .into_iter()
        .map(|i| {
            let data = match i.dtype.as_str() {
                "F64" => safetensors::le_bytes_to_f64(&i.data),
                "F32" => safetensors::le_bytes_to_f32(&i.data).into_iter().map(|x| x as f64).collect(),
                other => return Err(format!("checkpoint: unsupported dtype `{other}` (expected F64 or F32)")),
            };
            Ok((i.name, Tensor { shape: i.shape, data }))
        })
        .collect()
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
}
