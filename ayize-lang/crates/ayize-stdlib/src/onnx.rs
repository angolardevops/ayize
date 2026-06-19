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

/// Um *initializer* (peso) — forma, tipo ONNX e dados em f32 (se for FLOAT).
#[derive(Debug, Clone, PartialEq)]
pub struct Initializer {
    pub name: String,
    pub dims: Vec<usize>,
    pub data_type: i32, // 1 = FLOAT (ver onnx.proto)
    pub data: Vec<f32>,
}

/// O modelo lido.
#[derive(Debug, Clone)]
pub struct Model {
    pub ir_version: i64,
    pub producer: String,
    pub nodes: Vec<Node>,
    pub initializers: Vec<Initializer>,
}

impl Model {
    pub fn initializer(&self, name: &str) -> Option<&Initializer> {
        self.initializers.iter().find(|t| t.name == name)
    }
}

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
    let mut model = Model { ir_version: 0, producer: String::new(), nodes: Vec::new(), initializers: Vec::new() };
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 0) => model.ir_version = p.varint()? as i64,
            (2, 2) => model.producer = p.string()?,
            (7, 2) => parse_graph(p.bytes()?, &mut model, 0)?, // graph
            (_, w) => p.skip(w)?,
        }
    }
    Ok(model)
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
            (3, 2) => n.name = p.string()?,
            (4, 2) => n.op_type = p.string()?,
            (_, w) => p.skip(w)?,
        }
    }
    Ok(n)
}

fn parse_tensor(bytes: &[u8]) -> Result<Initializer, String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut t = Initializer { name: String::new(), dims: Vec::new(), data_type: 0, data: Vec::new() };
    let mut float_data: Vec<f32> = Vec::new();
    let mut raw: Option<Vec<u8>> = None;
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
            (8, 2) => t.name = p.string()?,                    // name
            (9, 2) => raw = Some(p.bytes()?.to_vec()),         // raw_data (bytes)
            (4, 2) => {
                // float_data packed
                let chunk = p.bytes()?;
                float_data
                    .extend(chunk.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
            }
            (_, w) => p.skip(w)?,
        }
    }
    // FLOAT (data_type 1): prefere raw_data, senão float_data.
    if t.data_type == 1 {
        t.data = match raw {
            Some(b) => b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
            None => float_data,
        };
    }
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
        assert_eq!(w.data, vec![1.5, 2.5]);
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
