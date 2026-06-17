//! Ponte modelo ↔ `safetensors`: grava e carrega os pesos de um modelo no formato
//! Hugging Face. Fecha o eixo de interop — treinar na Ayize, gravar, recarregar e
//! inferir (ou carregar pesos de modelos do ecossistema).

use crate::linalg::Tensor;
use crate::safetensors::{self, TensorInfo};
use std::collections::HashMap;

/// Serializa um conjunto de tensores nomeados (o *state dict*) para bytes
/// safetensors. Cada tensor vira `F32` little-endian com a sua forma.
pub fn save_state(named: &[(String, Tensor)]) -> Vec<u8> {
    let infos: Vec<TensorInfo> = named
        .iter()
        .map(|(name, t)| TensorInfo {
            name: name.clone(),
            dtype: "F32".into(),
            shape: t.shape.clone(),
            data: safetensors::f32_to_le_bytes(&t.data),
        })
        .collect();
    safetensors::save(&infos)
}

/// Carrega um *state dict* de bytes safetensors: nome → `Tensor` (`f32`).
pub fn load_state(bytes: &[u8]) -> Result<HashMap<String, Tensor>, String> {
    let infos = safetensors::load(bytes)?;
    Ok(infos
        .into_iter()
        .map(|i| {
            let t = Tensor { shape: i.shape, data: safetensors::le_bytes_to_f32(&i.data) };
            (i.name, t)
        })
        .collect())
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
