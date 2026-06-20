//! Leitor **ONNX** (Parte 16, interop de modelos) — parser de *protobuf* próprio (sem
//! dependências, à imagem do GGUF). Lê o `ModelProto`: metadados, o grafo (nós com
//! `op_type`/inputs/outputs) e os *initializers* (pesos) com forma e tipo; carrega os
//! tensores FLOAT para `f32`. A EXECUÇÃO do grafo (todos os ops) fica no roteiro — isto é
//! o leitor/inspetor + extrator de pesos, que é o que alimenta conversão e análise.

use crate::codes::Code;

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", Code::E0563.as_str())
}

/// Um nó do grafo: operação + ligações.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub op_type: String,
    pub name: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// Os dados de um *initializer* — preservados sem perda por tipo (não caem em silêncio).
#[derive(Debug, Clone, PartialEq)]
pub enum TensorData {
    Float(Vec<f32>), // data_type 1 (FLOAT)
    Int(Vec<i64>),   // data_type 7 (INT64) — índices, formas, etc.
    /// Pesos fora-de-linha (`data_location = EXTERNAL`) num ficheiro `.onnx_data` à parte.
    External,
    /// Tipo reconhecido mas ainda não descodificado (forma/tipo conhecidos; dados omissos).
    Unsupported,
}

/// Um *initializer* (peso) — nome, forma, tipo ONNX e os dados (preservados por tipo).
#[derive(Debug, Clone, PartialEq)]
pub struct Initializer {
    pub name: String,
    pub dims: Vec<usize>,
    pub data_type: i32, // ver onnx.proto: 1=FLOAT, 7=INT64, …
    pub data: TensorData,
}

/// O modelo lido.
#[derive(Debug, Clone)]
pub struct Model {
    pub ir_version: i64,
    pub opset_version: i64,
    pub producer: String,
    pub nodes: Vec<Node>,
    pub initializers: Vec<Initializer>,
    pub inputs: Vec<String>,  // nomes dos inputs do grafo (assinatura de I/O)
    pub outputs: Vec<String>, // nomes dos outputs do grafo
}

impl Model {
    pub fn initializer(&self, name: &str) -> Option<&Initializer> {
        self.initializers.iter().find(|t| t.name == name)
    }
}

/// Guarda defensiva de profundidade. Hoje os subgrafos (em `NodeProto.attribute.g`) NÃO
/// são descidos — `parse_node` salta os atributos — por isso não há recursão ilimitada;
/// se um dia se parsearem subgrafos, o contador `depth` tem de ser passado por aí.
const MAX_DEPTH: usize = 64;

/// Cursor de protobuf (wire format): varint, length-delimited, i32, i64.
struct Pb<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Pb<'a> {
    fn eof(&self) -> bool {
        self.pos >= self.b.len()
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *self.b.get(self.pos).ok_or_else(|| e("unexpected end of protobuf"))?;
            self.pos += 1;
            out |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
            if shift >= 64 {
                return Err(e("varint too long"));
            }
        }
    }

    /// (field_number, wire_type) ou `None` no fim.
    fn tag(&mut self) -> Option<Result<(u64, u8), String>> {
        if self.eof() {
            return None;
        }
        Some(self.varint().map(|t| (t >> 3, (t & 7) as u8)))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.varint()? as usize;
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| e("length out of bounds"))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn string(&mut self) -> Result<String, String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }

    /// String UTF-8 **estrita** — para nomes (usados como chaves de lookup): bytes
    /// inválidos dão erro em vez de virarem `U+FFFD` e partirem o `initializer(name)`.
    fn string_strict(&mut self) -> Result<String, String> {
        std::str::from_utf8(self.bytes()?).map(|s| s.to_string()).map_err(|_| e("name is not valid UTF-8"))
    }

    /// Salta um campo cujo conteúdo não nos interessa.
    fn skip(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => self.pos = self.pos.checked_add(8).filter(|&e| e <= self.b.len()).ok_or_else(|| e("eof"))?,
            2 => {
                self.bytes()?;
            }
            5 => self.pos = self.pos.checked_add(4).filter(|&e| e <= self.b.len()).ok_or_else(|| e("eof"))?,
            other => return Err(e(format!("unsupported protobuf wire type {other}"))),
        }
        Ok(())
    }
}

/// Faz o parse de um `ModelProto` ONNX.
pub fn parse(bytes: &[u8]) -> Result<Model, String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut model = Model {
        ir_version: 0,
        opset_version: 0,
        producer: String::new(),
        nodes: Vec::new(),
        initializers: Vec::new(),
        inputs: Vec::new(),
        outputs: Vec::new(),
    };
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 0) => model.ir_version = p.varint()? as i64,
            (2, 2) => model.producer = p.string()?,
            (7, 2) => parse_graph(p.bytes()?, &mut model, 0)?, // graph
            (8, 2) => {
                // opset_import (OperatorSetIdProto): version é o campo 2.
                let mut q = Pb { b: p.bytes()?, pos: 0 };
                while let Some(t) = q.tag() {
                    let (f, w) = t?;
                    match (f, w) {
                        (2, 0) => model.opset_version = q.varint()? as i64,
                        (_, w) => q.skip(w)?,
                    }
                }
            }
            (_, w) => p.skip(w)?,
        }
    }
    Ok(model)
}

/// Nome (campo 1) de um `ValueInfoProto` (input/output do grafo).
fn value_info_name(bytes: &[u8]) -> Result<String, String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut name = String::new();
    while let Some(t) = p.tag() {
        let (f, w) = t?;
        match (f, w) {
            (1, 2) => name = p.string_strict()?,
            (_, w) => p.skip(w)?,
        }
    }
    Ok(name)
}

fn parse_graph(bytes: &[u8], model: &mut Model, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(e("graph nested too deep"));
    }
    let mut p = Pb { b: bytes, pos: 0 };
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 2) => model.nodes.push(parse_node(p.bytes()?)?),       // node (repeated)
            (5, 2) => model.initializers.push(parse_tensor(p.bytes()?)?), // initializer (repeated)
            (11, 2) => model.inputs.push(value_info_name(p.bytes()?)?),   // input (ValueInfoProto)
            (12, 2) => model.outputs.push(value_info_name(p.bytes()?)?),  // output
            (_, w) => p.skip(w)?,
        }
    }
    Ok(())
}

fn parse_node(bytes: &[u8]) -> Result<Node, String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut n = Node { op_type: String::new(), name: String::new(), inputs: Vec::new(), outputs: Vec::new() };
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 2) => n.inputs.push(p.string()?),
            (2, 2) => n.outputs.push(p.string()?),
            (3, 2) => n.name = p.string_strict()?,
            (4, 2) => n.op_type = p.string()?,
            (_, w) => p.skip(w)?,
        }
    }
    Ok(n)
}

fn parse_tensor(bytes: &[u8]) -> Result<Initializer, String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut t = Initializer { name: String::new(), dims: Vec::new(), data_type: 0, data: TensorData::Unsupported };
    let mut float_data: Vec<f32> = Vec::new();
    let mut int_data: Vec<i64> = Vec::new();
    let mut raw: Option<Vec<u8>> = None;
    let mut external = false;
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 0) => t.dims.push(p.varint()? as usize),       // dims (não-packed)
            (1, 2) => {
                // dims packed
                let mut q = Pb { b: p.bytes()?, pos: 0 };
                while !q.eof() {
                    t.dims.push(q.varint()? as usize);
                }
            }
            (2, 0) => t.data_type = p.varint()? as i32,        // data_type
            (8, 2) => t.name = p.string_strict()?,             // name (chave — UTF-8 estrito)
            (9, 2) => raw = Some(p.bytes()?.to_vec()),         // raw_data (bytes)
            (4, 2) => {
                // float_data packed
                let chunk = p.bytes()?;
                float_data
                    .extend(chunk.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
            }
            (7, 2) => {
                // int64_data packed (varint)
                let mut q = Pb { b: p.bytes()?, pos: 0 };
                while !q.eof() {
                    int_data.push(q.varint()? as i64);
                }
            }
            (14, 0) => external = p.varint()? == 1,            // data_location: 1 = EXTERNAL
            (_, w) => p.skip(w)?,
        }
    }
    t.data = if external {
        TensorData::External
    } else {
        match t.data_type {
            1 => TensorData::Float(match raw {
                Some(b) => b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
                None => float_data,
            }),
            7 => TensorData::Int(match raw {
                Some(b) => b.chunks_exact(8).map(|c| i64::from_le_bytes(c.try_into().unwrap())).collect(),
                None => int_data,
            }),
            _ => TensorData::Unsupported,
        }
    };
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── mini-encoder de protobuf para construir um ModelProto de teste ──────────
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }
    fn tag(out: &mut Vec<u8>, field: u64, wire: u8) {
        varint(out, (field << 3) | wire as u64);
    }
    fn len_field(out: &mut Vec<u8>, field: u64, payload: &[u8]) {
        tag(out, field, 2);
        varint(out, payload.len() as u64);
        out.extend_from_slice(payload);
    }
    fn varint_field(out: &mut Vec<u8>, field: u64, v: u64) {
        tag(out, field, 0);
        varint(out, v);
    }

    fn tiny_model() -> Vec<u8> {
        // TensorProto initializer "W": dims [2], data_type FLOAT(1), raw_data [1.5, 2.5]
        let mut w = Vec::new();
        varint_field(&mut w, 1, 2); // dims = 2
        varint_field(&mut w, 2, 1); // data_type = FLOAT
        len_field(&mut w, 8, b"W"); // name
        let mut raw = Vec::new();
        raw.extend_from_slice(&1.5f32.to_le_bytes());
        raw.extend_from_slice(&2.5f32.to_le_bytes());
        len_field(&mut w, 9, &raw); // raw_data

        // NodeProto: op_type "Relu", input "W", output "Y", name "relu0"
        let mut node = Vec::new();
        len_field(&mut node, 1, b"W"); // input
        len_field(&mut node, 2, b"Y"); // output
        len_field(&mut node, 3, b"relu0"); // name
        len_field(&mut node, 4, b"Relu"); // op_type

        // GraphProto: node (field 1), initializer (field 5)
        let mut graph = Vec::new();
        len_field(&mut graph, 1, &node);
        len_field(&mut graph, 5, &w);

        // ModelProto: ir_version (1), producer (2), graph (7)
        let mut model = Vec::new();
        varint_field(&mut model, 1, 7); // ir_version = 7
        len_field(&mut model, 2, b"ayize"); // producer
        len_field(&mut model, 7, &graph); // graph
        model
    }

    #[test]
    fn le_modelo_grafo_e_pesos() {
        let m = parse(&tiny_model()).unwrap();
        assert_eq!(m.ir_version, 7);
        assert_eq!(m.producer, "ayize");
        assert_eq!(m.nodes.len(), 1);
        assert_eq!(m.nodes[0].op_type, "Relu");
        assert_eq!(m.nodes[0].name, "relu0");
        assert_eq!(m.nodes[0].inputs, vec!["W"]);
        assert_eq!(m.nodes[0].outputs, vec!["Y"]);
        assert_eq!(m.initializers.len(), 1);
        let w = m.initializer("W").unwrap();
        assert_eq!(w.dims, vec![2]);
        assert_eq!(w.data_type, 1);
        assert_eq!(w.data, TensorData::Float(vec![1.5, 2.5]));
    }

    #[test]
    fn int64_e_external_nao_caem_em_silencio() {
        // INT64 (data_type 7) via int64_data packed.
        let mut t = Vec::new();
        varint_field(&mut t, 1, 3); // dims = 3
        varint_field(&mut t, 2, 7); // data_type = INT64
        len_field(&mut t, 8, b"idx"); // name
        let mut packed = Vec::new();
        for v in [10u64, 20, 30] {
            varint(&mut packed, v);
        }
        len_field(&mut t, 7, &packed); // int64_data
        assert_eq!(parse_tensor(&t).unwrap().data, TensorData::Int(vec![10, 20, 30]));

        // EXTERNAL (data_location = 1) → marcado como External, não Float vazio.
        let mut x = Vec::new();
        varint_field(&mut x, 2, 1); // data_type FLOAT
        len_field(&mut x, 8, b"big"); // name
        varint_field(&mut x, 14, 1); // data_location = EXTERNAL
        assert_eq!(parse_tensor(&x).unwrap().data, TensorData::External);
    }

    #[test]
    fn bytes_invalidos_nao_entram_em_panico() {
        // truncagens e bytes arbitrários → Ok/Err, nunca pânico.
        let valid = tiny_model();
        for i in 0..=valid.len() {
            let _ = parse(&valid[..i]);
        }
        let mut seed: u64 = 0xABCDEF;
        for _ in 0..2000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = (seed >> 1) as usize % 64;
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    (seed >> 24) as u8
                })
                .collect();
            let _ = parse(&bytes);
        }
    }
}
