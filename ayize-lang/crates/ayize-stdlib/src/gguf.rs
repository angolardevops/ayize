//! Leitor **GGUF** (o formato do llama.cpp/ggml) — Parte 16, interop de pesos.
//!
//! Lê o cabeçalho (versão, metadata KV, infos dos tensores) de qualquer GGUF, e carrega
//! os dados de tensores **F32/F16** (o caso de interop em plena precisão). Tipos
//! quantizados (Q4_K, …) são reconhecidos no cabeçalho (nome/forma/dtype) mas a sua
//! desquantização por blocos fica no roteiro. Sem dependências — parser binário próprio.

use std::io::{Read, Seek, SeekFrom};

const MAGIC: u32 = 0x4655_4747; // "GGUF" em little-endian

/// Um valor de metadata GGUF (subconjunto representável; arrays achatam recursivamente).
#[derive(Debug, Clone, PartialEq)]
pub enum GVal {
    U64(u64),
    I64(i64),
    F64(f64),
    Bool(bool),
    Str(String),
    Arr(Vec<GVal>),
}

/// Info de um tensor: nome, forma e tipo ggml + offset (relativo ao início dos dados).
#[derive(Debug, Clone, PartialEq)]
pub struct TensorInfo {
    pub name: String,
    pub shape: Vec<usize>,
    pub dtype: u32,
    pub offset: u64,
}

/// Cabeçalho GGUF lido.
#[derive(Debug, Clone)]
pub struct Header {
    pub version: u32,
    pub metadata: Vec<(String, GVal)>,
    pub tensors: Vec<TensorInfo>,
    /// Offset (no ficheiro) onde começam os dados dos tensores (já alinhado).
    pub data_start: u64,
}

impl Header {
    /// Procura uma chave de metadata.
    pub fn meta(&self, key: &str) -> Option<&GVal> {
        self.metadata.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

/// Nome legível do tipo ggml (os mais comuns; o resto fica "ggml(N)").
pub fn dtype_name(t: u32) -> String {
    match t {
        0 => "f32".into(),
        1 => "f16".into(),
        2 => "q4_0".into(),
        3 => "q4_1".into(),
        6 => "q5_0".into(),
        7 => "q5_1".into(),
        8 => "q8_0".into(),
        9 => "q8_1".into(),
        10 => "q2_k".into(),
        11 => "q3_k".into(),
        12 => "q4_k".into(),
        13 => "q5_k".into(),
        14 => "q6_k".into(),
        15 => "q8_k".into(),
        other => format!("ggml({other})"),
    }
}

fn rd_u32(r: &mut impl Read) -> Result<u32, String> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).map_err(io)?;
    Ok(u32::from_le_bytes(b))
}
fn rd_u64(r: &mut impl Read) -> Result<u64, String> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).map_err(io)?;
    Ok(u64::from_le_bytes(b))
}
fn rd_string(r: &mut impl Read) -> Result<String, String> {
    let n = rd_u64(r)? as usize;
    if n > 64 * 1024 * 1024 {
        return Err(fmt("string length absurda (ficheiro corrupto?)"));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).map_err(io)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Lê um valor de metadata segundo o seu `type` GGUF.
fn rd_value(r: &mut impl Read, ty: u32) -> Result<GVal, String> {
    Ok(match ty {
        0 => GVal::U64(rd_u8(r)? as u64),
        1 => GVal::I64(rd_u8(r)? as i8 as i64),
        2 => GVal::U64(rd_u16(r)? as u64),
        3 => GVal::I64(rd_u16(r)? as i16 as i64),
        4 => GVal::U64(rd_u32(r)? as u64),
        5 => GVal::I64(rd_u32(r)? as i32 as i64),
        6 => GVal::F64(f32::from_bits(rd_u32(r)?) as f64),
        7 => GVal::Bool(rd_u8(r)? != 0),
        8 => GVal::Str(rd_string(r)?),
        9 => {
            let elem = rd_u32(r)?;
            let count = rd_u64(r)? as usize;
            if count > 16 * 1024 * 1024 {
                return Err(fmt("array de metadata absurdo"));
            }
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(rd_value(r, elem)?);
            }
            GVal::Arr(out)
        }
        10 => GVal::U64(rd_u64(r)?),
        11 => GVal::I64(rd_u64(r)? as i64),
        12 => GVal::F64(f64::from_bits(rd_u64(r)?)),
        other => return Err(fmt(format!("tipo de metadata GGUF desconhecido: {other}"))),
    })
}

fn rd_u8(r: &mut impl Read) -> Result<u8, String> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b).map_err(io)?;
    Ok(b[0])
}
fn rd_u16(r: &mut impl Read) -> Result<u16, String> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b).map_err(io)?;
    Ok(u16::from_le_bytes(b))
}

fn io(e: std::io::Error) -> String {
    fmt(format!("erro de leitura GGUF: {e}"))
}
fn fmt(m: impl Into<String>) -> String {
    format!("E0563: {}", m.into()) // parse/format (consistente com a taxonomia)
}

/// Lê o cabeçalho completo de um `Read + Seek` (ficheiro ou `Cursor`).
pub fn read_header(r: &mut (impl Read + Seek)) -> Result<Header, String> {
    if rd_u32(r)? != MAGIC {
        return Err(fmt("não é um ficheiro GGUF (magic inválido)"));
    }
    let version = rd_u32(r)?;
    if !(2..=3).contains(&version) {
        return Err(fmt(format!("versão GGUF não suportada: {version}")));
    }
    let n_tensors = rd_u64(r)? as usize;
    let n_meta = rd_u64(r)? as usize;
    if n_tensors > 1_000_000 || n_meta > 1_000_000 {
        return Err(fmt("contagens absurdas (ficheiro corrupto?)"));
    }

    let mut metadata = Vec::with_capacity(n_meta);
    for _ in 0..n_meta {
        let key = rd_string(r)?;
        let ty = rd_u32(r)?;
        metadata.push((key, rd_value(r, ty)?));
    }

    let mut tensors = Vec::with_capacity(n_tensors);
    for _ in 0..n_tensors {
        let name = rd_string(r)?;
        let n_dims = rd_u32(r)? as usize;
        if n_dims > 8 {
            return Err(fmt("tensor com demasiadas dimensões"));
        }
        let mut shape = Vec::with_capacity(n_dims);
        for _ in 0..n_dims {
            shape.push(rd_u64(r)? as usize);
        }
        let dtype = rd_u32(r)?;
        let offset = rd_u64(r)?;
        tensors.push(TensorInfo { name, shape, dtype, offset });
    }

    // Alinhamento dos dados (default 32; pode vir de general.alignment).
    let align = metadata
        .iter()
        .find(|(k, _)| k == "general.alignment")
        .and_then(|(_, v)| match v {
            GVal::U64(n) => Some(*n),
            _ => None,
        })
        .unwrap_or(32)
        .max(1);
    let pos = r.stream_position().map_err(io)?;
    let data_start = pos.div_ceil(align) * align;

    Ok(Header { version, metadata, tensors, data_start })
}

/// Decodifica um `f16` (IEEE half) para `f32`.
fn f16_to_f32(h: u16) -> f32 {
    let sign = (h >> 15) & 1;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x3ff;
    let val = if exp == 0 {
        // subnormal
        (mant as f32) * 2f32.powi(-24)
    } else if exp == 0x1f {
        if mant == 0 {
            f32::INFINITY
        } else {
            f32::NAN
        }
    } else {
        (1.0 + mant as f32 / 1024.0) * 2f32.powi(exp as i32 - 15)
    };
    if sign == 1 {
        -val
    } else {
        val
    }
}

/// Carrega um tensor **F32/F16** pelo nome (forma + dados em f32). Erro para tipos
/// quantizados (reconhecidos pelo cabeçalho, mas a desquantização fica no roteiro).
pub fn read_tensor_f32(
    r: &mut (impl Read + Seek),
    header: &Header,
    name: &str,
) -> Result<(Vec<usize>, Vec<f32>), String> {
    let t = header
        .tensors
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| fmt(format!("tensor `{name}` não existe no GGUF")))?;
    let n: usize = t.shape.iter().product::<usize>().max(if t.shape.is_empty() { 0 } else { 1 });
    r.seek(SeekFrom::Start(header.data_start + t.offset)).map_err(io)?;
    let data = match t.dtype {
        0 => {
            let mut buf = vec![0u8; n * 4];
            r.read_exact(&mut buf).map_err(io)?;
            buf.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
        }
        1 => {
            let mut buf = vec![0u8; n * 2];
            r.read_exact(&mut buf).map_err(io)?;
            buf.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect()
        }
        other => {
            return Err(fmt(format!(
                "tensor `{name}` é {} — só F32/F16 são lidos (desquantização no roteiro)",
                dtype_name(other)
            )))
        }
    };
    Ok((t.shape.clone(), data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // Constrói um GGUF mínimo em memória: 1 metadata (string) + 1 tensor F32 [2,2].
    fn tiny_gguf() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes()); // versão
        b.extend_from_slice(&1u64.to_le_bytes()); // n_tensors
        b.extend_from_slice(&1u64.to_le_bytes()); // n_meta
        // metadata: "general.name" (type 8 string) = "tiny"
        let put_str = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        put_str(&mut b, "general.name");
        b.extend_from_slice(&8u32.to_le_bytes());
        put_str(&mut b, "tiny");
        // tensor: "w" dims [2,2] type 0 (f32) offset 0
        put_str(&mut b, "w");
        b.extend_from_slice(&2u32.to_le_bytes()); // n_dims
        b.extend_from_slice(&2u64.to_le_bytes());
        b.extend_from_slice(&2u64.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // f32
        b.extend_from_slice(&0u64.to_le_bytes()); // offset
                                                  // padding até alinhar a 32
        while b.len() % 32 != 0 {
            b.push(0);
        }
        // dados: 4 floats
        for v in [1.0f32, 2.0, 3.0, 4.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b
    }

    #[test]
    fn le_cabecalho_e_tensor_f32() {
        let bytes = tiny_gguf();
        let mut c = Cursor::new(bytes);
        let h = read_header(&mut c).unwrap();
        assert_eq!(h.version, 3);
        assert_eq!(h.meta("general.name"), Some(&GVal::Str("tiny".into())));
        assert_eq!(h.tensors.len(), 1);
        assert_eq!(h.tensors[0].name, "w");
        assert_eq!(h.tensors[0].shape, vec![2, 2]);
        assert_eq!(dtype_name(h.tensors[0].dtype), "f32");
        let (shape, data) = read_tensor_f32(&mut c, &h, "w").unwrap();
        assert_eq!(shape, vec![2, 2]);
        assert_eq!(data, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn magic_invalido_e_erro() {
        let mut c = Cursor::new(vec![0u8; 32]);
        assert!(read_header(&mut c).is_err());
    }

    #[test]
    fn f16_decode() {
        assert!((f16_to_f32(0x3c00) - 1.0).abs() < 1e-6); // 1.0
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6); // 2.0
        assert!((f16_to_f32(0xc000) + 2.0).abs() < 1e-6); // -2.0
    }
}
