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

/// O nome que o formato reserva para os metadados: um tensor não o pode ter.
pub const METADATA: &str = "__metadata__";

/// Serializa tensores para o formato safetensors.
pub fn save(tensors: &[TensorInfo]) -> Vec<u8> {
    save_with(tensors, &[])
}

/// [`save`], com metadados de texto no `__metadata__`.
pub fn save_with(tensors: &[TensorInfo], meta: &[(String, String)]) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    let mut header: Vec<(String, Json)> = Vec::new();
    if !meta.is_empty() {
        let pairs = meta.iter().map(|(k, v)| (k.clone(), Json::Str(v.clone()))).collect();
        header.push((METADATA.into(), Json::Object(pairs)));
    }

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
    load_with(bytes).map(|(tensors, _)| tensors)
}

/// Os tensores e os metadados, pela ordem do ficheiro. Só entram os metadados de texto, os únicos que o
/// formato admite.
#[allow(clippy::type_complexity)]
pub fn load_with(bytes: &[u8]) -> Result<(Vec<TensorInfo>, Vec<(String, String)>), String> {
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
    let mut meta = Vec::new();
    for (name, info) in pairs {
        if name == METADATA {
            if let Json::Object(pairs) = info {
                meta.extend(pairs.into_iter().filter_map(|(k, v)| match v {
                    Json::Str(s) => Some((k, s)),
                    _ => None,
                }));
            }
            continue;
        }
        let dtype = match info.get("dtype") {
            Some(Json::Str(s)) => s.clone(),
            _ => return Err(format!("{}: '{name}': missing 'dtype'", Code::E0563.as_str())),
        };
        // Aceita inteiros ≥ 0 (Json::Int) e, por robustez, floats inteiros exactos
        // (Json::Num). Antes um `-1` virava usize::MAX e uma entrada inválida da shape
        // era descartada em silêncio (`filter_map`).
        let as_usize = |j: &Json| -> Option<usize> {
            match j {
                Json::Int(n) => usize::try_from(*n).ok(),
                Json::Num(n) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n < 9.007_199_254_740_992e15 => {
                    Some(*n as usize)
                }
                _ => None,
            }
        };
        let shape: Vec<usize> = match info.get("shape") {
            Some(Json::Array(a)) => a
                .iter()
                .map(&as_usize)
                .collect::<Option<_>>()
                .ok_or_else(|| format!("{}: '{name}': invalid 'shape' entry", Code::E0563.as_str()))?,
            _ => return Err(format!("{}: '{name}': missing 'shape'", Code::E0563.as_str())),
        };
        let (start, end) = match info.get("data_offsets") {
            Some(Json::Array(a)) if a.len() == 2 => match (as_usize(&a[0]), as_usize(&a[1])) {
                (Some(s), Some(e)) => (s, e),
                _ => return Err(format!("{}: '{name}': invalid 'data_offsets'", Code::E0563.as_str())),
            },
            _ => return Err(format!("{}: '{name}': invalid 'data_offsets'", Code::E0563.as_str())),
        };
        if start > end || end > data.len() {
            return Err(format!("{}: '{name}': offsets out of bounds", Code::E0563.as_str()));
        }
        // O nº de bytes TEM de ser produto(shape) × tamanho do dtype (como o crate
        // `safetensors` do Rust). Antes um ficheiro truncado/forjado carregava com
        // menos dados que a shape e o `infer` seguinte entrava em pânico (E0500).
        if let Some(sz) = dtype_size(&dtype) {
            let need = shape.iter().try_fold(sz, |acc, &d| acc.checked_mul(d));
            if need != Some(end - start) {
                return Err(format!(
                    "{}: '{name}': {} data bytes do not match shape {shape:?} × {dtype} ({} bytes)",
                    Code::E0563.as_str(),
                    end - start,
                    need.map_or("overflow".to_string(), |n| n.to_string())
                ));
            }
        }
        out.push(TensorInfo {
            name,
            dtype,
            shape,
            data: data[start..end].to_vec(),
        });
    }
    Ok((out, meta))
}

/// Bytes por elemento de um dtype safetensors conhecido (`None` = desconhecido: o
/// consumidor decide se o aceita).
pub fn dtype_size(dtype: &str) -> Option<usize> {
    Some(match dtype {
        "F64" | "I64" | "U64" => 8,
        "F32" | "I32" | "U32" => 4,
        "F16" | "BF16" | "I16" | "U16" => 2,
        "I8" | "U8" | "BOOL" | "F8_E4M3" | "F8_E5M2" => 1,
        _ => return None,
    })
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

/// `f64` → **F16**, arredondado ao mais próximo (empate para o par). `None` se um valor finito não couber.
pub fn f64_to_f16(x: f64) -> Option<u16> {
    let sign = if x.is_sign_negative() { 0x8000 } else { 0 };
    if x.is_nan() {
        return Some(sign | 0x7e00);
    }
    if x.is_infinite() {
        return Some(sign | 0x7c00);
    }
    let a = x.abs();
    // O expoente do menor normal é -14: abaixo dele o passo é fixo (subnormais).
    let exp = ((a.to_bits() >> 52) as i32 - 1023).max(-14);
    // Uma potência de 2: a divisão é exacta, e só o `round` arredonda.
    let steps = (a / 2f64.powi(exp - 10)).round_ties_even() as i64;
    // Um subnormal tem menos de 1024 passos. O transporte para o expoente seguinte sai certo da soma.
    let bits = (i64::from(exp + 14) << 10) + steps;
    (bits < 0x7c00).then_some(sign | bits as u16)
}

/// `f64` → **BF16**, arredondado ao mais próximo (empate para o par). `None` se um valor finito não couber.
pub fn f64_to_bf16(x: f64) -> Option<u16> {
    let sign = if x.is_sign_negative() { 0x8000 } else { 0 };
    if x.is_nan() {
        return Some(sign | 0x7fc0);
    }
    if x.is_infinite() {
        return Some(sign | 0x7f80);
    }
    let a = x.abs();
    let exp = ((a.to_bits() >> 52) as i32 - 1023).max(-126);
    let steps = (a / 2f64.powi(exp - 7)).round_ties_even() as i64;
    let bits = (i64::from(exp + 126) << 7) + steps;
    (bits < 0x7f80).then_some(sign | bits as u16)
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

    /// Cada F16 e BF16 volta a si próprio, e o meio entre dois vizinhos vai para o par.
    #[test]
    fn f16_e_bf16_arredondam_ao_mais_proximo() {
        let bf16 = |h: u16| f32::from_bits((h as u32) << 16) as f64;
        for h in 0..0x7c00u16 {
            let x = f16_to_f32(h) as f64;
            assert_eq!(f64_to_f16(x), Some(h));
            assert_eq!(f64_to_f16(-x), Some(h | 0x8000));
            if h + 1 < 0x7c00 {
                let half = (x + f16_to_f32(h + 1) as f64) / 2.0;
                assert_eq!(f64_to_f16(half), Some(h + (h & 1)), "{h:#x}");
                assert_eq!(f64_to_f16(half.next_up()), Some(h + 1), "{h:#x}");
            }
        }
        for h in 0..0x7f80u16 {
            assert_eq!(f64_to_bf16(bf16(h)), Some(h));
            if h + 1 < 0x7f80 {
                let half = (bf16(h) + bf16(h + 1)) / 2.0;
                assert_eq!(f64_to_bf16(half), Some(h + (h & 1)), "{h:#x}");
            }
        }
        // 65504 é o maior F16: 65519 ainda arredonda para ele, 65520 já não cabe.
        assert_eq!(f64_to_f16(65519.0), Some(0x7bff));
        assert_eq!(f64_to_f16(65520.0), None);
        assert_eq!(f64_to_bf16(1e39), None);
        assert_eq!(f64_to_f16(f64::INFINITY), Some(0x7c00));
        assert!(f16_to_f32(f64_to_f16(f64::NAN).unwrap()).is_nan());
        assert_eq!(f64_to_f16(1e-300), Some(0));
    }

    #[test]
    fn os_metadados_voltam_pela_ordem() {
        let meta = vec![("b".to_string(), "1".to_string()), ("a".to_string(), "\"x\"\n".to_string())];
        let bytes = save_with(&[tensor("w", vec![1], &[1.0])], &meta);
        let (tensors, got) = load_with(&bytes).unwrap();
        assert_eq!((tensors.len(), got), (1, meta));
        assert_eq!(load(&bytes).unwrap().len(), 1);
    }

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

    /// PRNG determinista (SplitMix64) — sem deps, sem entropia do sistema.
    struct Sm(u64);
    impl Sm {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            z ^ (z >> 31)
        }
        fn byte(&mut self) -> u8 {
            self.next() as u8
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// safetensors válido com header forjado: data_offsets absurdos / dtypes/shapes
    /// estranhos — a classe que apanha offsets fora dos limites e overflow de soma.
    fn malformed(r: &mut Sm) -> Vec<u8> {
        let s = (r.next() as i64).wrapping_abs() % 1_000_000;
        let e = (r.next() as i64).wrapping_abs() % 1_000_000;
        let header = format!(
            "{{\"t\":{{\"dtype\":\"F32\",\"shape\":[{}],\"data_offsets\":[{s},{e}]}}}}",
            r.below(100)
        );
        let mut out = Vec::new();
        out.extend_from_slice(&(header.len() as u64).to_le_bytes());
        out.extend_from_slice(header.as_bytes());
        for _ in 0..r.below(64) {
            out.push(r.byte());
        }
        out
    }

    #[test]
    fn fuzz_robustez_sem_panicos() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut panics: Vec<String> = Vec::new();

        let run = |bytes: Vec<u8>| std::panic::catch_unwind(move || { let _ = load(&bytes); });

        let valid = save(&[tensor("x", vec![2, 2], &[1.0, 2.0, 3.0, 4.0])]);

        // (1) bytes aleatórios (vários comprimentos, incl. 0).
        let mut r = Sm(0x11);
        for _ in 0..2000 {
            let len = r.below(128) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| r.byte()).collect();
            if run(bytes).is_err() {
                panics.push("random".into());
            }
        }
        // (2) truncagens da amostra válida.
        for i in 0..=valid.len() {
            if run(valid[..i].to_vec()).is_err() {
                panics.push(format!("trunc {i}"));
            }
        }
        // (3) bit-flips da amostra válida.
        let mut r = Sm(0x22);
        for _ in 0..1500 {
            let mut b = valid.clone();
            for _ in 0..(1 + r.below(5)) {
                let idx = r.below(b.len() as u64) as usize;
                b[idx] ^= 1 << (r.below(8) as u8);
            }
            if run(b).is_err() {
                panics.push("bit-flip".into());
            }
        }
        // (4) headers estruturalmente-malformados (offsets/shape absurdos).
        let mut r = Sm(0x33);
        for _ in 0..2000 {
            if run(malformed(&mut r)).is_err() {
                panics.push("structural".into());
            }
        }

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "safetensors load entrou em pânico para: {panics:?}");
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    fn file(header: &str, data: &[u8]) -> Vec<u8> {
        let mut b = (header.len() as u64).to_le_bytes().to_vec();
        b.extend_from_slice(header.as_bytes());
        b.extend_from_slice(data);
        b
    }

    #[test]
    fn audit_bytes_nao_batem_com_a_shape() {
        // antes: 4 bytes para shape [2,2] F32 (precisa 16) → Ok; o `infer` crashava.
        let bad = file(r#"{"w":{"dtype":"F32","shape":[2,2],"data_offsets":[0,4]}}"#, &[0; 4]);
        assert!(load(&bad).unwrap_err().contains("do not match"));
        let ok = file(r#"{"w":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, &[0; 16]);
        assert_eq!(load(&ok).unwrap()[0].shape, vec![2, 2]);
        let neg = file(r#"{"w":{"dtype":"F32","shape":[-1],"data_offsets":[0,4]}}"#, &[0; 4]);
        assert!(load(&neg).is_err());
        let huge = file(r#"{"w":{"dtype":"F32","shape":[4611686018427387904,4],"data_offsets":[0,4]}}"#, &[0; 4]);
        assert!(load(&huge).is_err());
        let off = file(r#"{"w":{"dtype":"F32","shape":[1],"data_offsets":[-4,4]}}"#, &[0; 4]);
        assert!(load(&off).is_err());
        // checkpoint herda a verificação
        assert!(crate::checkpoint::load_state(&bad).is_err());
    }
}
