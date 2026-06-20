//! Interop de pesos no formato **safetensors** (Hugging Face) — o lever de adopção:
//! carregar/gravar pesos de modelos do ecossistema, sem dependências.
//!
//! Formato: `[u64 LE: tamanho do header][header JSON][bytes dos tensores]`.
//! O header mapeia nome → `{ dtype, shape, data_offsets: [início, fim] }`, com
//! offsets relativos ao início da secção de dados.

use crate::json::{self, Json};
use crate::codes::{err, Code};

/// Um tensor: nome, dtype (ex.: "F32", "I64"), forma e os bytes em bruto.
#[derive(Debug, Clone, PartialEq)]
pub struct TensorInfo {
    pub name: String,
    pub dtype: String,
    pub shape: Vec<usize>,
    pub data: Vec<u8>,
}

/// Serializa tensores para o formato safetensors.
pub fn save(tensors: &[TensorInfo]) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    let mut header: Vec<(String, Json)> = Vec::new();

    for t in tensors {
        let start = data.len();
        data.extend_from_slice(&t.data);
        let end = data.len();
        let entry = Json::Object(vec![
            ("dtype".into(), Json::Str(t.dtype.clone())),
            (
                "shape".into(),
                Json::Array(t.shape.iter().map(|&d| Json::Int(d as i64)).collect()),
            ),
            (
                "data_offsets".into(),
                Json::Array(vec![Json::Int(start as i64), Json::Int(end as i64)]),
            ),
        ]);
        header.push((t.name.clone(), entry));
    }

    let header_str = json::to_string(&Json::Object(header));
    let mut out = Vec::with_capacity(8 + header_str.len() + data.len());
    out.extend_from_slice(&(header_str.len() as u64).to_le_bytes());
    out.extend_from_slice(header_str.as_bytes());
    out.extend_from_slice(&data);
    out
}

/// Carrega tensores de bytes no formato safetensors.
pub fn load(bytes: &[u8]) -> Result<Vec<TensorInfo>, String> {
    if bytes.len() < 8 {
        return Err(err(Code::E0563, "safetensors file too short"));
    }
    let mut len_buf = [0u8; 8];
    len_buf.copy_from_slice(&bytes[0..8]);
    let header_len = u64::from_le_bytes(len_buf) as usize;
    // Subtração segura: somar `8 + header_len` poderia transbordar usize com um
    // header_len malicioso/corrompido e causar panic. Comparamos contra o resto.
    if header_len > bytes.len() - 8 {
        return Err(err(Code::E0563, "truncated safetensors header"));
    }

    let header_str =
        std::str::from_utf8(&bytes[8..8 + header_len]).map_err(|_| "header is not UTF-8".to_string())?;
    let header = json::parse(header_str)?;
    let data = &bytes[8 + header_len..];

    let pairs = match header {
        Json::Object(p) => p,
        _ => return Err(err(Code::E0563, "the header is not a JSON object")),
    };

    let mut out = Vec::new();
    for (name, info) in pairs {
        if name == "__metadata__" {
            continue; // metadados opcionais, não são tensores
        }
        let dtype = match info.get("dtype") {
            Some(Json::Str(s)) => s.clone(),
            _ => return Err(format!("{}: '{name}': missing 'dtype'", Code::E0563.as_str())),
        };
        // Aceita inteiros (Json::Int) e, por robustez, floats redondos (Json::Num).
        let as_usize = |j: &Json| -> Option<usize> {
            match j {
                Json::Int(n) => Some(*n as usize),
                Json::Num(n) => Some(*n as usize),
                _ => None,
            }
        };
        let shape = match info.get("shape") {
            Some(Json::Array(a)) => a.iter().filter_map(&as_usize).collect(),
            _ => return Err(format!("{}: '{name}': missing 'shape'", Code::E0563.as_str())),
        };
        let (start, end) = match info.get("data_offsets") {
            Some(Json::Array(a)) if a.len() == 2 => {
                (as_usize(&a[0]).unwrap_or(0), as_usize(&a[1]).unwrap_or(0))
            }
            _ => return Err(format!("{}: '{name}': invalid 'data_offsets'", Code::E0563.as_str())),
        };
        if start > end || end > data.len() {
            return Err(format!("{}: '{name}': offsets out of bounds", Code::E0563.as_str()));
        }
        out.push(TensorInfo {
            name,
            dtype,
            shape,
            data: data[start..end].to_vec(),
        });
    }
    Ok(out)
}

/// Converte um tensor de `f32` para bytes little-endian (dtype "F32").
pub fn f32_to_le_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Converte bytes little-endian de volta para `f32`.
pub fn le_bytes_to_f32(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// Converte um tensor de `f64` para bytes little-endian (dtype "F64").
pub fn f64_to_le_bytes(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Converte bytes little-endian de volta para `f64`.
pub fn le_bytes_to_f64(b: &[u8]) -> Vec<f64> {
    b.chunks_exact(8)
        .map(|c| f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
        .collect()
}

/// IEEE-754 *half* (F16, 16 bits) → `f32`. Trata subnormais, ±∞ e NaN.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = (h >> 15) & 1;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x3ff;
    let v = match exp {
        0 => (mant as f32) * 2.0f32.powi(-24),                 // zero / subnormal
        0x1f if mant == 0 => f32::INFINITY,                    // ±∞
        0x1f => f32::NAN,                                       // NaN
        _ => (1.0 + mant as f32 / 1024.0) * 2.0f32.powi(exp as i32 - 15),
    };
    if sign == 1 {
        -v
    } else {
        v
    }
}

/// Bytes little-endian de **F16** (IEEE half) → `f64` (amplia, sem perda).
pub fn le_bytes_to_f16(b: &[u8]) -> Vec<f64> {
    b.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])) as f64).collect()
}

/// Bytes little-endian de **BF16** (bfloat16 = 16 bits altos de um `f32`) → `f64`.
pub fn le_bytes_to_bf16(b: &[u8]) -> Vec<f64> {
    b.chunks_exact(2)
        .map(|c| f32::from_bits((u16::from_le_bytes([c[0], c[1]]) as u32) << 16) as f64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tensor(name: &str, shape: Vec<usize>, vals: &[f32]) -> TensorInfo {
        TensorInfo {
            name: name.into(),
            dtype: "F32".into(),
            shape,
            data: f32_to_le_bytes(vals),
        }
    }

    #[test]
    fn round_trip_um_tensor() {
        let t = tensor("peso", vec![2, 2], &[1.0, 2.0, 3.0, 4.0]);
        let bytes = save(std::slice::from_ref(&t));
        let lidos = load(&bytes).unwrap();
        assert_eq!(lidos.len(), 1);
        assert_eq!(lidos[0], t);
        assert_eq!(le_bytes_to_f32(&lidos[0].data), vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn round_trip_varios_tensores_preserva_ordem() {
        let ts = vec![
            tensor("layer0.w", vec![3], &[1.0, 2.0, 3.0]),
            tensor("layer0.b", vec![1], &[0.5]),
            tensor("layer1.w", vec![2, 2], &[1.0, 0.0, 0.0, 1.0]),
        ];
        let bytes = save(&ts);
        let lidos = load(&bytes).unwrap();
        assert_eq!(lidos, ts);
        assert_eq!(lidos.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
                   vec!["layer0.w", "layer0.b", "layer1.w"]);
    }

    #[test]
    fn layout_do_formato_esta_correcto() {
        // primeiros 8 bytes = tamanho do header (u64 LE); depois vem JSON válido.
        let bytes = save(&[tensor("x", vec![1], &[42.0])]);
        let header_len = u64::from_le_bytes(bytes[0..8].try_into().unwrap()) as usize;
        let header = std::str::from_utf8(&bytes[8..8 + header_len]).unwrap();
        let v = json::parse(header).unwrap();
        assert!(v.get("x").unwrap().get("dtype") == Some(&Json::Str("F32".into())));
    }

    #[test]
    fn erros_em_ficheiros_invalidos() {
        assert!(load(&[0, 1, 2]).is_err()); // < 8 bytes
        assert!(load(&[255; 8]).is_err()); // header_len gigante → truncado
    }
}
