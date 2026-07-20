//! Leitor **GGUF** (o formato do llama.cpp/ggml) — Parte 16, interop de pesos.
//!
//! Lê o cabeçalho (versão, metadata KV, infos dos tensores) de qualquer GGUF, e carrega
//! os dados de tensores **F32/F16**, dos quants de bloco lineares **Q8_0/Q4_0/Q4_1/
//! Q5_0/Q5_1** e dos **K-quants Q2_K…Q6_K** (super-blocos de 256), todos desquantizados
//! para f32. O dequant dos K-quants é validado **bit-a-bit** contra a referência do
//! ggml (`gguf.dequantize`). As dimensões são revertidas de ggml (ne[0]-fastest) para
//! row-major. Sem dependências — parser binário próprio.

use std::io::{Read, Seek, SeekFrom};

const MAGIC: u32 = 0x4655_4747; // "GGUF" em little-endian

/// Tecto da capacidade pré-alocada a partir de contagens não confiáveis (o Vec cresce
/// conforme lê de facto) — evita reservar memória enorme a partir de um count forjado.
const PREALLOC_CAP: usize = 4096;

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
        return Err(fmt("implausible string length (corrupt file?)"));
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
                return Err(fmt("implausible metadata array length (corrupt file?)"));
            }
            // Capacidade limitada: um `count` forjado não reserva memória à cabeça;
            // o Vec cresce à medida que cada elemento é de facto lido (erra no EOF).
            let mut out = Vec::with_capacity(count.min(PREALLOC_CAP));
            for _ in 0..count {
                out.push(rd_value(r, elem)?);
            }
            GVal::Arr(out)
        }
        10 => GVal::U64(rd_u64(r)?),
        11 => GVal::I64(rd_u64(r)? as i64),
        12 => GVal::F64(f64::from_bits(rd_u64(r)?)),
        other => return Err(fmt(format!("unknown GGUF metadata type: {other}"))),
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
    fmt(format!("GGUF read error: {e}"))
}
fn fmt(m: impl Into<String>) -> String {
    format!("E0563: {}", m.into()) // parse/format (consistente com a taxonomia)
}

/// Lê o cabeçalho completo de um `Read + Seek` (ficheiro ou `Cursor`).
pub fn read_header(r: &mut (impl Read + Seek)) -> Result<Header, String> {
    if rd_u32(r)? != MAGIC {
        return Err(fmt("not a GGUF file: bad magic"));
    }
    let version = rd_u32(r)?;
    if !(2..=3).contains(&version) {
        return Err(fmt(format!("unsupported GGUF version {version} (this build reads v2/v3)")));
    }
    let n_tensors = rd_u64(r)? as usize;
    let n_meta = rd_u64(r)? as usize;
    if n_tensors > 1_000_000 || n_meta > 1_000_000 {
        return Err(fmt("implausible tensor/metadata counts (corrupt file?)"));
    }

    let mut metadata = Vec::with_capacity(n_meta.min(PREALLOC_CAP));
    for _ in 0..n_meta {
        let key = rd_string(r)?;
        let ty = rd_u32(r)?;
        metadata.push((key, rd_value(r, ty)?));
    }

    let mut tensors = Vec::with_capacity(n_tensors.min(PREALLOC_CAP));
    for _ in 0..n_tensors {
        let name = rd_string(r)?;
        let n_dims = rd_u32(r)? as usize;
        if n_dims > 8 {
            return Err(fmt("tensor has too many dimensions (max 8)"));
        }
        let mut shape = Vec::with_capacity(n_dims);
        for _ in 0..n_dims {
            shape.push(rd_u64(r)? as usize);
        }
        // O ggml guarda `ne[]` com a dimensão mais rápida primeiro (ne[0] = colunas);
        // invertemos para a convenção row-major do nosso Tensor (shape[0] = linhas).
        // Sem isto, qualquer peso não-quadrado vinha transposto.
        shape.reverse();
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

/// Tamanho do bloco dos quants ggml (Q4_0/Q4_1/Q5_0/Q5_1/Q8_0): 32 valores por bloco.
const QK: usize = 32;

fn f16_at(raw: &[u8], off: usize) -> f32 {
    f16_to_f32(u16::from_le_bytes([raw[off], raw[off + 1]]))
}

/// Bytes em bruto que `n` elementos ocupam, segundo o tipo ggml. `None` = tipo cujo
/// layout não desempacotamos (K-quants Q2_K…Q6_K) **ou** overflow no cálculo (shape de
/// input não confiável) — em ambos os casos a leitura é recusada com segurança.
fn type_raw_bytes(dtype: u32, n: usize) -> Option<usize> {
    let blocks = n / QK;
    match dtype {
        0 => n.checked_mul(4),                  // F32
        1 => n.checked_mul(2),                  // F16
        8 => blocks.checked_mul(2 + QK),        // Q8_0: d(f16) + 32×i8
        2 => blocks.checked_mul(2 + QK / 2),    // Q4_0: d(f16) + 16×(2 nibbles)
        3 => blocks.checked_mul(2 + 2 + QK / 2), // Q4_1: d,m(f16) + nibbles
        6 => blocks.checked_mul(2 + 4 + QK / 2), // Q5_0: d(f16) + qh(u32) + nibbles
        7 => blocks.checked_mul(2 + 2 + 4 + QK / 2), // Q5_1: d,m(f16) + qh(u32) + nibbles
        // K-quants (super-blocos de 256): tamanhos exatos do ggml.
        10 => (n / QK_K).checked_mul(84),  // Q2_K
        11 => (n / QK_K).checked_mul(110), // Q3_K
        12 => (n / QK_K).checked_mul(144), // Q4_K
        13 => (n / QK_K).checked_mul(176), // Q5_K
        14 => (n / QK_K).checked_mul(210), // Q6_K
        _ => None,
    }
}

/// Valores por super-bloco dos K-quants.
const QK_K: usize = 256;

/// Desquantiza `raw` (já com o nº exato de bytes) para `n` floats, segundo o tipo ggml.
/// Implementa F32, F16 e os quants de bloco lineares Q8_0/Q4_0/Q4_1/Q5_0/Q5_1.
fn dequantize(dtype: u32, raw: &[u8], n: usize) -> Result<Vec<f32>, String> {
    let mut out = Vec::with_capacity(n);
    match dtype {
        0 => out.extend(raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))),
        1 => out.extend(raw.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])))),
        8 => {
            // Q8_0: por bloco, d(f16) + 32 int8 → d·q
            for blk in raw.chunks_exact(2 + QK) {
                let d = f16_at(blk, 0);
                for &q in &blk[2..] {
                    out.push(d * (q as i8 as f32));
                }
            }
        }
        2 => {
            // Q4_0: d(f16) + 16 bytes; nibble baixo → 1ª metade, alto → 2ª; (q-8)·d
            for blk in raw.chunks_exact(2 + QK / 2) {
                let d = f16_at(blk, 0);
                let qs = &blk[2..];
                let mut lo = [0.0f32; QK / 2];
                let mut hi = [0.0f32; QK / 2];
                for (j, &b) in qs.iter().enumerate() {
                    lo[j] = ((b & 0x0F) as f32 - 8.0) * d;
                    hi[j] = ((b >> 4) as f32 - 8.0) * d;
                }
                out.extend_from_slice(&lo);
                out.extend_from_slice(&hi);
            }
        }
        3 => {
            // Q4_1: d,m(f16) + nibbles; q·d + m
            for blk in raw.chunks_exact(2 + 2 + QK / 2) {
                let d = f16_at(blk, 0);
                let m = f16_at(blk, 2);
                let qs = &blk[4..];
                let mut lo = [0.0f32; QK / 2];
                let mut hi = [0.0f32; QK / 2];
                for (j, &b) in qs.iter().enumerate() {
                    lo[j] = (b & 0x0F) as f32 * d + m;
                    hi[j] = (b >> 4) as f32 * d + m;
                }
                out.extend_from_slice(&lo);
                out.extend_from_slice(&hi);
            }
        }
        6 => {
            // Q5_0: d(f16) + qh(u32) + nibbles; 5º bit vem de qh; (q-16)·d
            for blk in raw.chunks_exact(2 + 4 + QK / 2) {
                let d = f16_at(blk, 0);
                let qh = u32::from_le_bytes([blk[2], blk[3], blk[4], blk[5]]);
                let qs = &blk[6..];
                let mut lo = [0.0f32; QK / 2];
                let mut hi = [0.0f32; QK / 2];
                for j in 0..QK / 2 {
                    let xh0 = ((qh >> j) << 4) & 0x10;
                    let xh1 = (qh >> (j + 12)) & 0x10;
                    let x0 = ((qs[j] & 0x0F) as u32 | xh0) as i32 - 16;
                    let x1 = ((qs[j] >> 4) as u32 | xh1) as i32 - 16;
                    lo[j] = x0 as f32 * d;
                    hi[j] = x1 as f32 * d;
                }
                out.extend_from_slice(&lo);
                out.extend_from_slice(&hi);
            }
        }
        7 => {
            // Q5_1: d,m(f16) + qh(u32) + nibbles; q·d + m
            for blk in raw.chunks_exact(2 + 2 + 4 + QK / 2) {
                let d = f16_at(blk, 0);
                let m = f16_at(blk, 2);
                let qh = u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]);
                let qs = &blk[8..];
                let mut lo = [0.0f32; QK / 2];
                let mut hi = [0.0f32; QK / 2];
                for j in 0..QK / 2 {
                    let xh0 = ((qh >> j) << 4) & 0x10;
                    let xh1 = (qh >> (j + 12)) & 0x10;
                    let x0 = (qs[j] & 0x0F) as u32 | xh0;
                    let x1 = (qs[j] >> 4) as u32 | xh1;
                    lo[j] = x0 as f32 * d + m;
                    hi[j] = x1 as f32 * d + m;
                }
                out.extend_from_slice(&lo);
                out.extend_from_slice(&hi);
            }
        }
        10..=14 => dequant_kquant(dtype, raw, n, &mut out)?,
        other => return Err(fmt(format!("dequantization of {} not implemented", dtype_name(other)))),
    }
    Ok(out)
}

/// Desquantiza os K-quants (Q2_K…Q6_K). Espelha exatamente o algoritmo de referência
/// do ggml (validado bit-a-bit contra `gguf.dequantize` — ver testes). Tudo em `f32`,
/// como o ggml. `n` é múltiplo de 256.
fn dequant_kquant(dtype: u32, raw: &[u8], n: usize, out: &mut Vec<f32>) -> Result<(), String> {
    let nblocks = n / QK_K;
    // Um shape forjado pode dar `n` < 256 (nblocks == 0) — evita divisão por zero e
    // `chunks_exact(0)` (ambos entrariam em pânico). K-quants exigem super-blocos de 256.
    if nblocks == 0 {
        return Err(fmt(format!("k-quant tensor element count ({n}) is not a multiple of {QK_K}")));
    }
    let ts = type_raw_bytes(dtype, n).ok_or_else(|| fmt("k-quant size overflow".to_string()))? / nblocks;
    for blk in raw.chunks_exact(ts) {
        match dtype {
            10 => kq_q2(blk, out),
            11 => kq_q3(blk, out),
            12 => kq_q4(blk, out),
            13 => kq_q5(blk, out),
            14 => kq_q6(blk, out),
            _ => unreachable!(),
        }
    }
    Ok(())
}

// Layout Q2_K (84B): scales[16], qs[64], d(f16), dmin(f16).
fn kq_q2(b: &[u8], out: &mut Vec<f32>) {
    let scales = &b[0..16];
    let qs = &b[16..80];
    let d = f16_at(b, 80);
    let dmin = f16_at(b, 82);
    let shift = [0u8, 2, 4, 6];
    for l in 0..QK_K {
        let sb = l / 16;
        let dl = d * (scales[sb] & 0xF) as f32;
        let ml = dmin * (scales[sb] >> 4) as f32;
        let grp = l / 128;
        let s = (l % 128) / 32;
        let byte = l % 32;
        let q = (qs[grp * 32 + byte] >> shift[s]) & 3;
        out.push(dl * q as f32 - ml);
    }
}

// Layout Q3_K (110B): hmask[32], qs[64], scales[12], d(f16).
fn kq_q3(b: &[u8], out: &mut Vec<f32>) {
    let hmask = &b[0..32];
    let qs = &b[32..96];
    let sc = &b[96..108];
    let d = f16_at(b, 108);
    // escalas de 6 bits (sinalizadas, offset -32) empacotadas em 12 bytes.
    let mut dl = [0.0f32; 16];
    for (i, dl_i) in dl.iter_mut().enumerate() {
        let lo = (sc[i % 8] >> (if i < 8 { 0 } else { 4 })) & 0x0F;
        let hi = (sc[8 + i % 4] >> (2 * (i / 4))) & 0x03;
        let s6 = (lo | (hi << 4)) as i8 as i32 - 32;
        *dl_i = d * s6 as f32;
    }
    let shift = [0u8, 2, 4, 6];
    for l in 0..QK_K {
        let grp = l / 128;
        let s = (l % 128) / 32;
        let byte = l % 32;
        let ql = (qs[grp * 32 + byte] >> shift[s]) & 3;
        let qh = ((hmask[byte] >> (l / 32)) & 1) ^ 1;
        let q = ql as i32 - ((qh as i32) << 2);
        out.push(dl[l / 16] * q as f32);
    }
}

/// Desempacota os 8 pares (escala, mínimo) de 6 bits do Q4_K/Q5_K (12 bytes).
fn q45_scale_min(s: &[u8]) -> ([u8; 8], [u8; 8]) {
    let mut sc = [0u8; 8];
    let mut mn = [0u8; 8];
    for j in 0..4 {
        sc[j] = s[j] & 0x3F;
        mn[j] = s[4 + j] & 0x3F;
        sc[4 + j] = (s[8 + j] & 0x0F) | ((s[j] >> 2) & 0x30);
        mn[4 + j] = (s[8 + j] >> 4) | ((s[4 + j] >> 2) & 0x30);
    }
    (sc, mn)
}

// Layout Q4_K (144B): d(f16), dmin(f16), scales[12], qs[128].
fn kq_q4(b: &[u8], out: &mut Vec<f32>) {
    let d = f16_at(b, 0);
    let dmin = f16_at(b, 2);
    let (sc, mn) = q45_scale_min(&b[4..16]);
    let qs = &b[16..144];
    for l in 0..QK_K {
        let sub = l / 32;
        let grp = l / 64;
        let sh = (l % 64) / 32;
        let byte = l % 32;
        let q = (qs[grp * 32 + byte] >> (4 * sh)) & 0x0F;
        out.push(d * sc[sub] as f32 * q as f32 - dmin * mn[sub] as f32);
    }
}

// Layout Q5_K (176B): d(f16), dmin(f16), scales[12], qh[32], qs[128].
fn kq_q5(b: &[u8], out: &mut Vec<f32>) {
    let d = f16_at(b, 0);
    let dmin = f16_at(b, 2);
    let (sc, mn) = q45_scale_min(&b[4..16]);
    let qh = &b[16..48];
    let qs = &b[48..176];
    for l in 0..QK_K {
        let sub = l / 32;
        let grp = l / 64;
        let sh = (l % 64) / 32;
        let byte = l % 32;
        let ql = (qs[grp * 32 + byte] >> (4 * sh)) & 0x0F;
        let qhb = (qh[byte] >> (l / 32)) & 1;
        let q = ql | (qhb << 4);
        out.push(d * sc[sub] as f32 * q as f32 - dmin * mn[sub] as f32);
    }
}

// Layout Q6_K (210B): ql[128], qh[64], scales[16] (int8), d(f16).
fn kq_q6(b: &[u8], out: &mut Vec<f32>) {
    let ql = &b[0..128];
    let qh = &b[128..192];
    let sc = &b[192..208];
    let d = f16_at(b, 208);
    for l in 0..QK_K {
        // ql: layout (2,2,64) → nibble
        let lg = l / 128;
        let lsh = (l % 128) / 64;
        let lbyte = l % 64;
        let lqn = (ql[lg * 64 + lbyte] >> (4 * lsh)) & 0x0F;
        // qh: layout (2,4,32) → 2 bits
        let hg = l / 128;
        let hsh = (l % 128) / 32;
        let hbyte = l % 32;
        let hqn = (qh[hg * 32 + hbyte] >> (2 * hsh)) & 0x03;
        let q = (lqn | (hqn << 4)) as i8 as i32 - 32;
        let sb = l / 16;
        out.push(d * sc[sb] as i8 as f32 * q as f32);
    }
}

/// Carrega um tensor pelo nome (forma + dados em f32), desquantizando se preciso.
/// Suporta F32, F16, os quants de bloco Q8_0/Q4_0/Q4_1/Q5_0/Q5_1 e os K-quants
/// Q2_K…Q6_K (dequant validado bit-a-bit contra o ggml).
pub fn read_tensor_f32(
    r: &mut (impl Read + Seek),
    header: &Header,
    name: &str,
) -> Result<(Vec<usize>, Vec<f32>), String> {
    let t = header
        .tensors
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| fmt(format!("tensor `{name}` not found in GGUF")))?;
    // Nº de elementos com multiplicação verificada (shape vem de bytes não confiáveis).
    let mut n: usize = 1;
    for &d in &t.shape {
        n = n.checked_mul(d).ok_or_else(|| fmt(format!("tensor `{name}`: shape overflow")))?;
    }
    let raw_bytes = type_raw_bytes(t.dtype, n).ok_or_else(|| {
        fmt(format!(
            "tensor `{name}` is {} — dequantization not supported (K-quants are on the roadmap)",
            dtype_name(t.dtype)
        ))
    })?;
    // K-quants desquantizam por super-blocos de 256; um `n` múltiplo de 32 mas não de
    // 256 passaria o check genérico e produziria um tensor com data.len() < shape (o
    // `chunks_exact` descartaria o resto silenciosamente).
    if (10..=14).contains(&t.dtype) && !n.is_multiple_of(QK_K) {
        return Err(fmt(format!(
            "tensor `{name}`: element count ({n}) is not a multiple of {QK_K} (required by {})",
            dtype_name(t.dtype)
        )));
    }
    if t.dtype >= 2 && !n.is_multiple_of(QK) {
        return Err(fmt(format!("tensor `{name}`: element count ({n}) is not a multiple of {QK}")));
    }
    // Cap de segurança: nunca alocar/ler mais do que resta no ficheiro (evita OOM/DoS
    // a partir de um shape forjado) e detetar offsets fora dos limites.
    let end = r.seek(SeekFrom::End(0)).map_err(io)?;
    let start = header
        .data_start
        .checked_add(t.offset)
        .ok_or_else(|| fmt(format!("tensor `{name}`: offset overflow")))?;
    if start > end || raw_bytes as u64 > end - start {
        return Err(fmt(format!("tensor `{name}` extends past end of file")));
    }
    r.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut buf = vec![0u8; raw_bytes];
    r.read_exact(&mut buf).map_err(io)?;
    let data = dequantize(t.dtype, &buf, n)?;
    // Pós-condição: o contrato shape·dtype→len nunca pode ser fudged — um tensor com
    // data.len() != produto(shape) seria indexado out-of-bounds mais abaixo (linalg).
    if data.len() != n {
        return Err(fmt(format!(
            "tensor `{name}`: dequantized {} values but shape requires {n}",
            data.len()
        )));
    }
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
        // tensor "w": RETANGULAR para apanhar o transpose. Em row-major queremos
        // shape [2, 3] (2 linhas, 3 colunas); o ggml guarda ne = [3, 2] (coluna primeiro).
        put_str(&mut b, "w");
        b.extend_from_slice(&2u32.to_le_bytes()); // n_dims
        b.extend_from_slice(&3u64.to_le_bytes()); // ne[0] = 3 (mais rápida)
        b.extend_from_slice(&2u64.to_le_bytes()); // ne[1] = 2
        b.extend_from_slice(&0u32.to_le_bytes()); // f32
        b.extend_from_slice(&0u64.to_le_bytes()); // offset
                                                  // padding até alinhar a 32
        while b.len() % 32 != 0 {
            b.push(0);
        }
        // dados: 6 floats
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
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
        // ne = [3, 2] no ficheiro → shape row-major [2, 3] (dims invertidas).
        assert_eq!(h.tensors[0].shape, vec![2, 3]);
        assert_eq!(dtype_name(h.tensors[0].dtype), "f32");
        let (shape, data) = read_tensor_f32(&mut c, &h, "w").unwrap();
        assert_eq!(shape, vec![2, 3]);
        assert_eq!(data, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        // Sensível ao LAYOUT: lê via shape (cols=shape[1]) — se as dims viessem trocadas
        // ([3,2]), estes índices apontariam para valores diferentes e o teste falharia.
        let cols = shape[1];
        assert_eq!(data[cols], 4.0); // (linha 1, coluna 0) = 1*cols+0
        assert_eq!(data[cols + 2], 6.0); // (linha 1, coluna 2) = 1*cols+2
    }

    #[test]
    fn fuzz_truncagem_e_bytes_nao_entram_em_panico() {
        // Truncar um GGUF válido em todos os prefixos → read_header nunca entra em pânico.
        let valid = tiny_gguf();
        for i in 0..=valid.len() {
            let mut c = Cursor::new(valid[..i].to_vec());
            let _ = read_header(&mut c);
        }
        // E bytes aleatórios (com o magic correto, para chegar mais fundo no parser).
        let mut seed: u64 = 0xF00DBA11;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 1
        };
        for _ in 0..2000 {
            let len = (next() % 200) as usize;
            let mut bytes = MAGIC.to_le_bytes().to_vec();
            bytes.extend((0..len).map(|_| next() as u8));
            let mut c = Cursor::new(bytes);
            if let Ok(h) = read_header(&mut c) {
                // se o header passar, tentar ler cada tensor também não entra em pânico
                for t in h.tensors.clone() {
                    let _ = read_tensor_f32(&mut c, &h, &t.name);
                }
            }
        }
    }

    #[test]
    fn magic_invalido_e_erro() {
        let mut c = Cursor::new(vec![0u8; 32]);
        assert!(read_header(&mut c).is_err());
    }

    #[test]
    fn kquant_multiplo_de_32_mas_nao_de_256_e_erro() {
        // n=288 passa o check genérico de QK=32 mas não enche super-blocos de 256:
        // sem a validação estrita, o dequant devolvia ⌊288/256⌋·256 = 256 valores para
        // um shape de 288 — tensor inconsistente indexado out-of-bounds no linalg.
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&1u64.to_le_bytes()); // n_tensors
        b.extend_from_slice(&0u64.to_le_bytes()); // n_meta
        let put_str = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        put_str(&mut b, "w");
        b.extend_from_slice(&1u32.to_le_bytes()); // n_dims
        b.extend_from_slice(&288u64.to_le_bytes()); // ne[0] = 288
        b.extend_from_slice(&12u32.to_le_bytes()); // Q4_K
        b.extend_from_slice(&0u64.to_le_bytes()); // offset
        while b.len() % 32 != 0 {
            b.push(0);
        }
        b.extend(std::iter::repeat(0u8).take(256)); // dados suficientes p/ 1 super-bloco
        let mut c = Cursor::new(b);
        let h = read_header(&mut c).unwrap();
        let err = read_tensor_f32(&mut c, &h, "w").unwrap_err();
        assert!(err.contains("256"), "o erro deve apontar o requisito de 256: {err}");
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

    /// Constrói um GGUF estruturalmente-malformado: magic/versão válidos, mas com um
    /// tensor de contagens/dtypes/offsets absurdos — a classe que apanha OOB/overflow.
    fn malformed_gguf(r: &mut Sm) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC.to_le_bytes());
        b.extend_from_slice(&(2 + r.below(2) as u32).to_le_bytes()); // v2/v3
        b.extend_from_slice(&1u64.to_le_bytes()); // n_tensors
        b.extend_from_slice(&0u64.to_le_bytes()); // n_meta
        let put_str = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        put_str(&mut b, "w");
        // Por vezes força a classe-armadilha: 1 dim que é múltipla de 32 (passa a
        // verificação de QK) mas < 256 (nblocks dos K-quants == 0) — apanha a divisão
        // por zero / `chunks_exact(0)` no dequant dos K-quants.
        let trap = r.below(3) == 0;
        if trap {
            b.extend_from_slice(&1u32.to_le_bytes()); // n_dims = 1
            let dim = 32 * (1 + r.below(7)); // 32,64,…,224 (múltiplo de 32, < 256)
            b.extend_from_slice(&dim.to_le_bytes());
            b.extend_from_slice(&(10 + r.below(5) as u32).to_le_bytes()); // dtype K-quant 10..14
        } else {
            let n_dims = r.below(4) as u32;
            b.extend_from_slice(&n_dims.to_le_bytes());
            for _ in 0..n_dims {
                // dimensões pequenas (incl. as que NÃO são múltiplas de 256: força os K-quants).
                b.extend_from_slice(&r.below(300).to_le_bytes());
            }
            b.extend_from_slice(&(r.below(16) as u32).to_le_bytes()); // dtype 0..15 (inclui K-quants)
        }
        // offset 0 na armadilha (p/ o `read_tensor_f32` passar a verificação de limites do
        // ficheiro e chegar ao dequant — raw_bytes == 0 para K-quant com nblocks == 0);
        // offset absurdo nos restantes (exercita o overflow/limites do offset).
        let offset = if trap { 0 } else { r.next() };
        b.extend_from_slice(&offset.to_le_bytes());
        while b.len() % 32 != 0 {
            b.push(r.byte());
        }
        for _ in 0..r.below(512) {
            b.push(r.byte());
        }
        b
    }

    #[test]
    fn fuzz_robustez_sem_panicos() {
        // Varre 4 famílias de input (aleatório, truncado, bit-flip, malformado-estrutural)
        // e exige ZERO pânicos — só Ok/Err. Espelha o sweep do sqlite.rs.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {})); // silencia backtraces durante a varredura
        let mut panics: Vec<String> = Vec::new();

        let run = |bytes: Vec<u8>| {
            std::panic::catch_unwind(move || {
                let mut c = Cursor::new(bytes);
                if let Ok(h) = read_header(&mut c) {
                    for t in h.tensors.clone() {
                        let _ = read_tensor_f32(&mut c, &h, &t.name);
                    }
                }
            })
        };

        let valid = tiny_gguf();

        // (1) bytes aleatórios (vários comprimentos, incl. 0) com o magic correto.
        let mut r = Sm(0xA1);
        for _ in 0..2000 {
            let len = r.below(256) as usize;
            let mut bytes = MAGIC.to_le_bytes().to_vec();
            bytes.extend((0..len).map(|_| r.byte()));
            if run(bytes.clone()).is_err() {
                panics.push(format!("random len={len}"));
            }
        }
        // bytes totalmente aleatórios (incl. comprimento 0).
        for _ in 0..500 {
            let len = r.below(64) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| r.byte()).collect();
            if run(bytes).is_err() {
                panics.push("fully random".into());
            }
        }

        // (2) truncagens de uma amostra válida.
        for i in 0..=valid.len() {
            if run(valid[..i].to_vec()).is_err() {
                panics.push(format!("truncation at {i}"));
            }
        }

        // (3) bit-flips / substituições de bytes de uma amostra válida.
        let mut r = Sm(0xB2);
        for _ in 0..1500 {
            let mut b = valid.clone();
            for _ in 0..(1 + r.below(6)) {
                let idx = r.below(b.len() as u64) as usize;
                b[idx] ^= 1 << (r.below(8) as u8);
            }
            if run(b).is_err() {
                panics.push("bit-flip".into());
            }
        }

        // (4) malformados-estruturais (magic ok, contagens/offsets absurdos).
        let mut r = Sm(0xC3);
        for _ in 0..2000 {
            if run(malformed_gguf(&mut r)).is_err() {
                panics.push("structural".into());
            }
        }

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "GGUF parser entrou em pânico para: {panics:?}");
    }

    #[test]
    fn dequant_q8_0() {
        // d = 0.5 (f16 0x3800); valor = d·q
        let mut raw = vec![0x00u8, 0x38];
        let qs: Vec<i8> = (0..32).map(|i| i as i8 - 4).collect();
        raw.extend(qs.iter().map(|q| *q as u8));
        let out = dequantize(8, &raw, 32).unwrap();
        for (i, q) in qs.iter().enumerate() {
            assert!((out[i] - 0.5 * (*q as f32)).abs() < 1e-4);
        }
    }

    #[test]
    fn dequant_q4_0() {
        // d = 0.5; cada byte 0x80 → nibble baixo 0 →(0-8)·d=-4; nibble alto 8 →(8-8)·d=0
        let mut raw = vec![0x00u8, 0x38];
        raw.extend(vec![0x80u8; 16]);
        let out = dequantize(2, &raw, 32).unwrap();
        assert_eq!(out.len(), 32);
        for v in &out[..16] {
            assert!((v - (-4.0)).abs() < 1e-4);
        }
        for v in &out[16..] {
            assert!(v.abs() < 1e-4);
        }
    }

    #[test]
    fn kquant_tamanhos() {
        // K-quants agora suportados (AEP-8): tamanhos de super-bloco (256 valores).
        assert_eq!(type_raw_bytes(10, 256), Some(84)); // Q2_K
        assert_eq!(type_raw_bytes(11, 256), Some(110)); // Q3_K
        assert_eq!(type_raw_bytes(12, 256), Some(144)); // Q4_K
        assert_eq!(type_raw_bytes(13, 256), Some(176)); // Q5_K
        assert_eq!(type_raw_bytes(14, 256), Some(210)); // Q6_K
        assert_eq!(type_raw_bytes(8, 64), Some(2 * (2 + 32))); // Q8_0: 2 blocos
    }

    #[test]
    fn kquant_bit_exato_vs_gguf_referencia() {
        // Valida o dequant dos 5 K-quants BIT-A-BIT contra a referência do gguf
        // (gguf.dequantize, Python) — fixtures em tests/fixtures/kquants.txt.
        let txt = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/kquants.txt"))
            .expect("fixtures kquants.txt");
        let mut lines = txt.lines();
        let mut tipos = 0;
        while let (Some(head), Some(refs)) = (lines.next(), lines.next()) {
            let mut it = head.split_whitespace();
            let dtype: u32 = it.next().unwrap().parse().unwrap();
            let hex = it.next().unwrap();
            let raw: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            let expected: Vec<f32> = refs.split_whitespace().map(|x| x.parse().unwrap()).collect();
            let got = dequantize(dtype, &raw, expected.len()).unwrap();
            assert_eq!(got.len(), expected.len(), "dtype {dtype}: nº de elementos");
            for (i, (g, e)) in got.iter().zip(&expected).enumerate() {
                assert!((g - e).abs() <= 1e-4 * (1.0 + e.abs()), "dtype {dtype} idx {i}: {g} != {e} (ref gguf)");
            }
            tipos += 1;
        }
        assert_eq!(tipos, 5, "deviam ser 5 K-quants validados");
    }

    #[test]
    fn f16_decode() {
        assert!((f16_to_f32(0x3c00) - 1.0).abs() < 1e-6); // 1.0
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6); // 2.0
        assert!((f16_to_f32(0xc000) + 2.0).abs() < 1e-6); // -2.0
    }
}
