//! Interop de pesos no formato **safetensors** (Hugging Face) — o lever de adopção:
//! carregar/gravar pesos de modelos do ecossistema, sem dependências.
//!
//! Formato: `[u64 LE: tamanho do header][header JSON][bytes dos tensores]`.
//! O header mapeia nome → `{ dtype, shape, data_offsets: [início, fim] }`, com
//! offsets relativos ao início da secção de dados.

use crate::json::{self, Json};
use crate::codes::{err, Code};

/// Os metadados de um ficheiro (`__metadata__`), pela ordem do ficheiro.
pub type Meta = Vec<(String, String)>;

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
    save_meta(tensors, &[])
}

/// Serializa tensores e metadados (`__metadata__`, um objecto de strings, como o `safetensors`
/// do Python exige). Sem metadados, o cabeçalho não leva a chave.
pub fn save_meta(tensors: &[TensorInfo], meta: &[(String, String)]) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    let mut header: Vec<(String, Json)> = Vec::new();
    if !meta.is_empty() {
        let m = meta.iter().map(|(k, v)| (k.clone(), Json::Str(v.clone()))).collect();
        header.push(("__metadata__".into(), Json::Object(m)));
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
    load_meta(bytes).map(|(t, _)| t)
}

/// Carrega tensores e os metadados (`__metadata__`), pela ordem do ficheiro. Um valor de
/// metadados que não seja uma string é E0563, como no `safetensors` do Python.
pub fn load_meta(bytes: &[u8]) -> Result<(Vec<TensorInfo>, Meta), String> {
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
        if name == "__metadata__" {
            // metadados opcionais, não são tensores
            let Json::Object(kv) = info else {
                return Err(err(Code::E0563, "`__metadata__` is not a JSON object"));
            };
            for (k, v) in kv {
                match v {
                    Json::Str(v) => meta.push((k, v)),
                    _ => return Err(format!("{}: `__metadata__`: the value of '{k}' is not a string", Code::E0563.as_str())),
                }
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

/// `f32` → IEEE half (F16), arredondado ao mais próximo, empates para o par (como o
/// `torch.Tensor.half()`). Acima de 65504 (depois de arredondar) é ±∞; NaN fica NaN.
pub fn f32_to_f16(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let mant = b & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    let round = |half: u32, rem: u32, halfway: u32| if rem > halfway || (rem == halfway && half & 1 == 1) { half + 1 } else { half };
    if e <= 0 {
        // subnormal (ou zero) em F16: o valor em unidades de 2⁻²⁴
        if e < -10 {
            return sign;
        }
        let m = mant | 0x80_0000;
        let shift = (14 - e) as u32;
        let r = round(m >> shift, m & ((1 << shift) - 1), 1 << (shift - 1));
        return sign | r as u16;
    }
    // um transporte do arredondamento passa para o expoente (e, no topo, dá ∞): é o correcto
    let r = round(((e as u32) << 10) | (mant >> 13), mant & 0x1fff, 0x1000);
    sign | r as u16
}

/// `f32` → bfloat16 (os 16 bits altos), arredondado ao mais próximo, empates para o par.
pub fn f32_to_bf16(x: f32) -> u16 {
    let b = x.to_bits();
    if x.is_nan() {
        return ((b >> 16) as u16) | 0x40;
    }
    let lsb = (b >> 16) & 1;
    (b.wrapping_add(0x7fff + lsb) >> 16) as u16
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
mod conversao_tests {
    use super::*;

    /// Todos os F16 que não são NaN voltam a si próprios, e o ponto médio entre dois vizinhos
    /// vai para o que tem o bit baixo a 0 (empate para o par).
    #[test]
    fn f16_ida_e_volta_e_empates_para_o_par() {
        for h in 0u16..=0xffff {
            let x = f16_to_f32(h);
            if x.is_nan() {
                assert!(f32_to_f16(x) & 0x7c00 == 0x7c00 && f32_to_f16(x) & 0x3ff != 0);
                continue;
            }
            assert_eq!(f32_to_f16(x), h, "{h:#06x} = {x}");
            let next = h.wrapping_add(1);
            let y = f16_to_f32(next);
            if h & 0x7fff < 0x7bff && h & 0x8000 == next & 0x8000 && y.is_finite() {
                let mid = ((x as f64 + y as f64) / 2.0) as f32; // exacto: dois F16 vizinhos cabem em f32
                let want = if h & 1 == 0 { h } else { next };
                assert_eq!(f32_to_f16(mid), want, "meio de {h:#06x} e {next:#06x}");
            }
        }
        assert_eq!(f32_to_f16(65520.0), 0x7c00); // arredonda para cima, para lá de 65504: ∞
        assert_eq!(f32_to_f16(65519.0), 0x7bff);
        assert_eq!(f32_to_f16(1e-8), 0); // abaixo de metade do menor subnormal
    }

    #[test]
    fn bf16_ida_e_volta_e_empates_para_o_par() {
        for h in 0u16..=0xffff {
            let x = f32::from_bits((h as u32) << 16);
            if x.is_nan() {
                assert!(f32::from_bits((f32_to_bf16(x) as u32) << 16).is_nan());
                continue;
            }
            assert_eq!(f32_to_bf16(x), h);
            let mid = f32::from_bits(((h as u32) << 16) | 0x8000);
            if mid.is_finite() && h & 0x7f80 != 0x7f80 {
                let want = if h & 1 == 0 { h } else { h.wrapping_add(1) };
                assert_eq!(f32_to_bf16(mid), want, "meio a seguir a {h:#06x}");
            }
        }
    }

    #[test]
    fn metadados_ida_e_volta_pela_ordem() {
        let t = TensorInfo { name: "w".into(), dtype: "F64".into(), shape: vec![1], data: 1.5f64.to_le_bytes().to_vec() };
        let meta = vec![("step".to_string(), "7".to_string()), ("a".to_string(), "x".to_string())];
        let (ts, m) = load_meta(&save_meta(std::slice::from_ref(&t), &meta)).unwrap();
        assert_eq!(ts, vec![t]);
        assert_eq!(m, meta);
        // um valor que não é string é recusado
        let mau = br#"{"__metadata__":{"step":7}}"#;
        let mut f = (mau.len() as u64).to_le_bytes().to_vec();
        f.extend_from_slice(mau);
        assert!(load_meta(&f).unwrap_err().contains("the value of 'step' is not a string"));
    }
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
