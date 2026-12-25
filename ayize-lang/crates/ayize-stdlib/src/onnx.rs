//! Leitor **ONNX** (Parte 16, interop de modelos) — parser de *protobuf* próprio (sem
//! dependências, à imagem do GGUF). Lê o `ModelProto`: metadados, o grafo (nós com
//! `op_type`/inputs/outputs) e os *initializers* (pesos) com forma e tipo; carrega os
//! tensores FLOAT para `f32`. A EXECUÇÃO do grafo (todos os ops) fica no roteiro — isto é
//! o leitor/inspetor + extrator de pesos, que é o que alimenta conversão e análise.

use crate::codes::Code;

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", Code::E0563.as_str())
}

/// O valor de um atributo de um nó (o subconjunto usado na execução Fase-1).
#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    Int(i64),
    Float(f64),
    Ints(Vec<i64>),
    Floats(Vec<f64>),
}

/// Um atributo de um nó (`alpha`, `transB`, `axis`, `perm`, …).
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub value: AttrValue,
}

/// Um nó do grafo: operação + ligações + atributos.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub op_type: String,
    pub name: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub attrs: Vec<Attribute>,
}

impl Node {
    pub fn attr_int(&self, name: &str, default: i64) -> i64 {
        match self.attrs.iter().find(|a| a.name == name).map(|a| &a.value) {
            Some(AttrValue::Int(n)) => *n,
            _ => default,
        }
    }
    pub fn attr_float(&self, name: &str, default: f64) -> f64 {
        match self.attrs.iter().find(|a| a.name == name).map(|a| &a.value) {
            Some(AttrValue::Float(f)) => *f,
            Some(AttrValue::Int(n)) => *n as f64,
            _ => default,
        }
    }
    pub fn attr_ints(&self, name: &str) -> Option<Vec<i64>> {
        match self.attrs.iter().find(|a| a.name == name).map(|a| &a.value) {
            Some(AttrValue::Ints(v)) => Some(v.clone()),
            _ => None,
        }
    }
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

    /// Lê 4 bytes little-endian como `f32` (wire type 5, fixed32).
    fn fixed32(&mut self) -> Result<f32, String> {
        let end = self.pos.checked_add(4).filter(|&e| e <= self.b.len()).ok_or_else(|| e("eof reading fixed32"))?;
        let c = &self.b[self.pos..end];
        self.pos = end;
        Ok(f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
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
    let mut n = Node { op_type: String::new(), name: String::new(), inputs: Vec::new(), outputs: Vec::new(), attrs: Vec::new() };
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 2) => n.inputs.push(p.string()?),
            (2, 2) => n.outputs.push(p.string()?),
            (3, 2) => n.name = p.string_strict()?,
            (4, 2) => n.op_type = p.string()?,
            (5, 2) => {
                if let Some(a) = parse_attribute(p.bytes()?)? {
                    n.attrs.push(a);
                }
            }
            (_, w) => p.skip(w)?,
        }
    }
    Ok(n)
}

/// Parseia um `AttributeProto` no subconjunto que a execução Fase-1 usa
/// (`i`/`f`/`ints`/`floats`). Atributos de outro tipo (tensores, strings, subgrafos)
/// devolvem `None` (são ignorados — o `op_type` que deles dependa erra na execução).
fn parse_attribute(bytes: &[u8]) -> Result<Option<Attribute>, String> {
    let mut p = Pb { b: bytes, pos: 0 };
    let mut name = String::new();
    let mut value: Option<AttrValue> = None;
    while let Some(tag) = p.tag() {
        let (field, wire) = tag?;
        match (field, wire) {
            (1, 2) => name = p.string_strict()?,            // name
            (2, 5) => value = Some(AttrValue::Float(p.fixed32()? as f64)), // f (float)
            (3, 0) => value = Some(AttrValue::Int(p.varint()? as i64)),    // i (int)
            (7, 2) => {
                // floats (packed fixed32)
                let chunk = p.bytes()?;
                value = Some(AttrValue::Floats(
                    chunk.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64).collect(),
                ));
            }
            (8, 2) => {
                // ints (packed varint)
                let mut q = Pb { b: p.bytes()?, pos: 0 };
                let mut v = Vec::new();
                while !q.eof() {
                    v.push(q.varint()? as i64);
                }
                value = Some(AttrValue::Ints(v));
            }
            (_, w) => p.skip(w)?,
        }
    }
    Ok(value.map(|value| Attribute { name, value }))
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

// ─────────────────────────────────────────────────────────────────────────────
// Execução (AEP-10 Fase-1): corre o grafo sobre tensores `f64`, reutilizando o
// `linalg`. Op set mínimo de MLP/atenção. Um `op_type` não suportado é ERRO
// explícito — nunca um resultado errado em silêncio.
// ─────────────────────────────────────────────────────────────────────────────

use crate::linalg::Tensor;
use std::collections::HashMap;

/// Corre o grafo. `inputs` mapeia nome→tensor para cada input do grafo que não seja
/// um *initializer*. Devolve nome→tensor para cada output do grafo.
pub fn run(model: &Model, inputs: &HashMap<String, Tensor>) -> Result<HashMap<String, Tensor>, String> {
    let mut env: HashMap<String, Tensor> = HashMap::new();
    // Seed: initializers FLOAT (ampliados para f64) + os inputs fornecidos.
    for t in &model.initializers {
        if let TensorData::Float(d) = &t.data {
            // Um modelo forjado pode declarar `dims` que NÃO batem com o nº de elementos
            // dos dados; sem isto, os ops indexariam fora dos limites (OOB → pânico).
            // Validamos o produto das dims com multiplicação verificada (também trava um
            // `dims` enorme que transbordaria usize, anti-DoS) e exigimos == data.len().
            let mut count: usize = 1;
            for &dim in &t.dims {
                count = count.checked_mul(dim).ok_or_else(|| e(format!("initializer `{}`: shape overflow", t.name)))?;
            }
            if count != d.len() {
                return Err(e(format!("initializer `{}`: shape {:?} ({count} elements) does not match {} data values", t.name, t.dims, d.len())));
            }
            env.insert(t.name.clone(), Tensor { shape: t.dims.clone(), data: d.iter().map(|&x| x as f64).collect() });
        }
    }
    for (k, v) in inputs {
        env.insert(k.clone(), v.clone());
    }

    for node in &model.nodes {
        let out = eval_node(node, &env, model)
            .map_err(|m| e(format!("op `{}` ({}): {m}", node.op_type, if node.name.is_empty() { "<anon>" } else { &node.name })))?;
        for (name, t) in node.outputs.iter().zip(out) {
            env.insert(name.clone(), t);
        }
    }

    let mut result = HashMap::new();
    for name in &model.outputs {
        let t = env.get(name).ok_or_else(|| e(format!("output `{name}` was not produced by the graph")))?;
        result.insert(name.clone(), t.clone());
    }
    Ok(result)
}

fn get<'a>(env: &'a HashMap<String, Tensor>, name: &str) -> Result<&'a Tensor, String> {
    env.get(name).ok_or_else(|| format!("input `{name}` is not available (not an initializer, graph input, nor produced yet)"))
}

fn eval_node(node: &Node, env: &HashMap<String, Tensor>, model: &Model) -> Result<Vec<Tensor>, String> {
    let inp = |i: usize| -> Result<&Tensor, String> {
        let name = node.inputs.get(i).ok_or_else(|| format!("missing input #{i}"))?;
        get(env, name)
    };
    Ok(match node.op_type.as_str() {
        "MatMul" => vec![crate::linalg::matmul(inp(0)?, inp(1)?)?],
        "Gemm" => vec![op_gemm(node, inp(0)?, inp(1)?, node.inputs.get(2).map(|n| get(env, n)).transpose()?)?],
        "Add" => vec![broadcast(inp(0)?, inp(1)?, |a, b| a + b)?],
        "Sub" => vec![broadcast(inp(0)?, inp(1)?, |a, b| a - b)?],
        "Mul" => vec![broadcast(inp(0)?, inp(1)?, |a, b| a * b)?],
        "Div" => vec![broadcast(inp(0)?, inp(1)?, |a, b| a / b)?],
        "Relu" => vec![unary(inp(0)?, |x| x.max(0.0))],
        "Sigmoid" => vec![unary(inp(0)?, |x| 1.0 / (1.0 + (-x).exp()))],
        "Tanh" => vec![unary(inp(0)?, |x| x.tanh())],
        "Softmax" => vec![op_softmax(inp(0)?, node.attr_int("axis", -1))?],
        "Reshape" => vec![op_reshape(inp(0)?, shape_operand(node, env, model, 1)?)?],
        "Flatten" => vec![op_flatten(inp(0)?, node.attr_int("axis", 1))?],
        "Transpose" => vec![op_transpose(inp(0)?, node.attr_ints("perm"))?],
        "Concat" => {
            let mut ts = Vec::new();
            for i in 0..node.inputs.len() {
                ts.push(inp(i)?.clone());
            }
            vec![op_concat(&ts, node.attr_int("axis", 0))?]
        }
        other => return Err(format!("unsupported operator (phase 1): `{other}`")),
    })
}

fn unary(t: &Tensor, f: impl Fn(f64) -> f64) -> Tensor {
    Tensor { shape: t.shape.clone(), data: t.data.iter().map(|&x| f(x)).collect() }
}

/// Lê o operando de forma (`shape`) do `Reshape`: ou um tensor já no env, ou um
/// *initializer* INT64 (caso comum — a forma é uma constante do grafo).
fn shape_operand(node: &Node, env: &HashMap<String, Tensor>, model: &Model, i: usize) -> Result<Vec<i64>, String> {
    let name = node.inputs.get(i).ok_or_else(|| format!("missing shape input #{i}"))?;
    if let Some(t) = env.get(name) {
        return Ok(t.data.iter().map(|&x| x as i64).collect());
    }
    match model.initializer(name).map(|t| &t.data) {
        Some(TensorData::Int(v)) => Ok(v.clone()),
        _ => Err(format!("shape input `{name}` is not an INT64 initializer/tensor")),
    }
}

/// *Broadcasting* estilo numpy: alinha as formas pela direita; cada dimensão tem de
/// ser igual ou 1. Cobre escalar⊕tensor, bias⊕matriz, etc.
fn broadcast(a: &Tensor, b: &Tensor, f: impl Fn(f64, f64) -> f64) -> Result<Tensor, String> {
    let out_shape = broadcast_shape(&a.shape, &b.shape)?;
    let n: usize = out_shape.iter().product();
    let sa = strides_for(&a.shape, &out_shape);
    let sb = strides_for(&b.shape, &out_shape);
    let mut data = vec![0.0f64; n];
    let mut idx = vec![0usize; out_shape.len()];
    for (flat, slot) in data.iter_mut().enumerate() {
        // índice multidimensional (row-major) a partir do índice plano
        let mut rem = flat;
        for d in (0..out_shape.len()).rev() {
            idx[d] = rem % out_shape[d];
            rem /= out_shape[d];
        }
        let ia: usize = idx.iter().zip(&sa).map(|(i, s)| i * s).sum();
        let ib: usize = idx.iter().zip(&sb).map(|(i, s)| i * s).sum();
        *slot = f(a.data[ia], b.data[ib]);
    }
    Ok(Tensor { shape: out_shape, data })
}

fn broadcast_shape(a: &[usize], b: &[usize]) -> Result<Vec<usize>, String> {
    let n = a.len().max(b.len());
    let mut out = vec![0usize; n];
    for i in 0..n {
        let da = if i < n - a.len() { 1 } else { a[i - (n - a.len())] };
        let db = if i < n - b.len() { 1 } else { b[i - (n - b.len())] };
        out[i] = if da == db || db == 1 {
            da
        } else if da == 1 {
            db
        } else {
            return Err(format!("shapes are not broadcast-compatible: {a:?} vs {b:?}"));
        };
    }
    Ok(out)
}

/// Strides do tensor `shape` projetado na forma de saída `out` (0 onde a dimensão é
/// 1 e foi expandida — assim o índice não avança nessa dimensão).
fn strides_for(shape: &[usize], out: &[usize]) -> Vec<usize> {
    // 0 por omissão: as dimensões à esquerda em falta (e as de tamanho 1) não fazem o
    // índice avançar — é o que torna o broadcast correto.
    let mut full = vec![0usize; out.len()];
    let off = out.len() - shape.len();
    // strides row-major do tensor original
    let mut s = vec![1usize; shape.len()];
    for i in (0..shape.len().saturating_sub(1)).rev() {
        s[i] = s[i + 1] * shape[i + 1];
    }
    for (i, &dim) in shape.iter().enumerate() {
        full[off + i] = if dim == 1 { 0 } else { s[i] };
    }
    full
}

fn op_gemm(node: &Node, a: &Tensor, b: &Tensor, c: Option<&Tensor>) -> Result<Tensor, String> {
    let (alpha, beta) = (node.attr_float("alpha", 1.0), node.attr_float("beta", 1.0));
    let a = if node.attr_int("transA", 0) != 0 { crate::linalg::transpose(a)? } else { a.clone() };
    let b = if node.attr_int("transB", 0) != 0 { crate::linalg::transpose(b)? } else { b.clone() };
    let mut y = crate::linalg::matmul(&a, &b)?;
    for v in y.data.iter_mut() {
        *v *= alpha;
    }
    if let Some(c) = c {
        let bc = broadcast(&y, c, |yv, cv| yv + beta * cv)?;
        y = bc;
    }
    Ok(y)
}

fn op_softmax(t: &Tensor, axis: i64) -> Result<Tensor, String> {
    if t.shape.len() != 2 {
        return Err("Softmax (phase 1) only supports 2-D tensors".to_string());
    }
    let ax = norm_axis(axis, 2)?;
    if ax != 1 {
        return Err("Softmax (phase 1) only supports axis=-1 (the last dimension)".to_string());
    }
    let (r, c) = (t.shape[0], t.shape[1]);
    let mut data = vec![0.0f64; r * c];
    for i in 0..r {
        let row = &t.data[i * c..i * c + c];
        let max = row.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let mut sum = 0.0;
        for (j, &x) in row.iter().enumerate() {
            let ex = (x - max).exp();
            data[i * c + j] = ex;
            sum += ex;
        }
        for j in 0..c {
            data[i * c + j] /= sum;
        }
    }
    Ok(Tensor { shape: t.shape.clone(), data })
}

fn op_reshape(t: &Tensor, target: Vec<i64>) -> Result<Tensor, String> {
    let total = t.data.len();
    let mut dims = vec![0usize; target.len()];
    let mut infer: Option<usize> = None;
    let mut known = 1usize;
    for (i, &d) in target.iter().enumerate() {
        if d == -1 {
            if infer.is_some() {
                return Err("Reshape: at most one -1".to_string());
            }
            infer = Some(i);
        } else if d == 0 {
            // 0 = copia a dimensão correspondente da entrada (semântica ONNX).
            let dim = *t.shape.get(i).ok_or_else(|| "Reshape: 0 has no matching dimension".to_string())?;
            dims[i] = dim;
            known = known.checked_mul(dim).ok_or_else(|| format!("Reshape: forma {target:?} transborda"))?;
        } else if d < 0 {
            // Só `-1` (inferir) é uma dimensão negativa legal em ONNX. Um `d < -1`
            // vindo de um modelo não-confiável faria `d as usize` dar a volta para um
            // `usize` gigantesco → bomba de alocação a jusante. Recusa explícita.
            return Err(format!("Reshape: invalid dimension {d} (only -1 can be inferred)"));
        } else {
            dims[i] = d as usize;
            // verificado: um modelo não-confiável com dimensões enormes fazia `known`
            // transbordar (pânico em debug, valor errado em release).
            known = known.checked_mul(d as usize).ok_or_else(|| format!("Reshape: forma {target:?} transborda"))?;
        }
    }
    if let Some(i) = infer {
        if known == 0 || !total.is_multiple_of(known) {
            return Err(format!("Reshape: cannot infer -1 ({total} elements, the other dimensions multiply to {known})"));
        }
        dims[i] = total / known;
    } else if known != total {
        return Err(format!("Reshape: shape {target:?} ({known}) does not match {total} elements"));
    }
    Ok(Tensor { shape: dims, data: t.data.clone() })
}

fn op_flatten(t: &Tensor, axis: i64) -> Result<Tensor, String> {
    let rank = t.shape.len() as i64;
    let ax = if axis < 0 { (axis + rank).max(0) as usize } else { axis as usize };
    // `axis` vem de atributos não-confiáveis: `ax > rank` fatiaria `t.shape` fora dos
    // limites (OOB → pânico). A semântica do Flatten exige 0 <= axis <= rank.
    if ax > t.shape.len() {
        return Err(format!("Flatten: axis {axis} is out of range for rank {rank}"));
    }
    let rows: usize = t.shape[..ax].iter().product::<usize>().max(1);
    let cols: usize = t.shape[ax..].iter().product::<usize>().max(1);
    Ok(Tensor { shape: vec![rows, cols], data: t.data.clone() })
}

fn op_transpose(t: &Tensor, perm: Option<Vec<i64>>) -> Result<Tensor, String> {
    let rank = t.shape.len();
    let perm: Vec<usize> = match perm {
        Some(p) => p.iter().map(|&x| x as usize).collect(),
        None => (0..rank).rev().collect(),
    };
    if perm.len() != rank {
        return Err(format!("Transpose: perm has {} entries for a tensor of rank {rank}", perm.len()));
    }
    // `perm` vem de atributos não-confiáveis: um índice fora do intervalo indexaria
    // `t.shape`/`in_strides` fora dos limites (OOB → pânico).
    if perm.iter().any(|&p| p >= rank) {
        return Err(format!("Transpose: perm {perm:?} has an index out of range for rank {rank}"));
    }
    let out_shape: Vec<usize> = perm.iter().map(|&p| t.shape[p]).collect();
    let in_strides = row_major_strides(&t.shape);
    let n: usize = out_shape.iter().product();
    let mut data = vec![0.0f64; n];
    let mut idx = vec![0usize; rank];
    for (flat, slot) in data.iter_mut().enumerate() {
        let mut rem = flat;
        for d in (0..rank).rev() {
            idx[d] = rem % out_shape[d];
            rem /= out_shape[d];
        }
        let src: usize = (0..rank).map(|d| idx[d] * in_strides[perm[d]]).sum();
        *slot = t.data[src];
    }
    Ok(Tensor { shape: out_shape, data })
}

fn op_concat(ts: &[Tensor], axis: i64) -> Result<Tensor, String> {
    let first = ts.first().ok_or_else(|| "Concat: no inputs".to_string())?;
    let rank = first.shape.len();
    let ax = norm_axis(axis, rank)?;
    // forma de saída: soma na dimensão `ax`, igual nas restantes.
    let mut out_shape = first.shape.clone();
    let mut concat_dim = 0;
    for t in ts {
        if t.shape.len() != rank {
            return Err("Concat: ranks diferentes".to_string());
        }
        for (d, (&x, &y)) in t.shape.iter().zip(&first.shape).enumerate() {
            if d != ax && x != y {
                return Err(format!("Concat: dimension {d} differs ({x} vs {y})"));
            }
        }
        concat_dim += t.shape[ax];
    }
    out_shape[ax] = concat_dim;
    // copia por blocos: outer × (dim do tensor) × inner.
    let outer: usize = first.shape[..ax].iter().product::<usize>().max(1);
    let inner: usize = first.shape[ax + 1..].iter().product::<usize>().max(1);
    let mut data = vec![0.0f64; out_shape.iter().product()];
    let out_block = concat_dim * inner;
    for t in ts {
        let dim = t.shape[ax];
        let t_block = dim * inner;
        // posição de início desta peça dentro do bloco de saída
        let start = {
            // soma dos dims anteriores * inner
            let mut s = 0;
            for prev in ts {
                if std::ptr::eq(prev, t) {
                    break;
                }
                s += prev.shape[ax] * inner;
            }
            s
        };
        for o in 0..outer {
            let dst = o * out_block + start;
            let srcb = o * t_block;
            data[dst..dst + t_block].copy_from_slice(&t.data[srcb..srcb + t_block]);
        }
    }
    Ok(Tensor { shape: out_shape, data })
}

fn norm_axis(axis: i64, rank: usize) -> Result<usize, String> {
    let r = rank as i64;
    let a = if axis < 0 { axis + r } else { axis };
    if a < 0 || a >= r {
        return Err(format!("axis {axis} is out of range for rank {rank}"));
    }
    Ok(a as usize)
}

fn row_major_strides(shape: &[usize]) -> Vec<usize> {
    let mut s = vec![1usize; shape.len()];
    for i in (0..shape.len().saturating_sub(1)).rev() {
        s[i] = s[i + 1] * shape[i + 1];
    }
    s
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

    // ── helpers extra para grafos executáveis ──────────────────────────────────
    fn fbytes(xs: &[f32]) -> Vec<u8> {
        let mut v = Vec::new();
        for x in xs {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    }
    fn float_init(name: &[u8], dims: &[u64], vals: &[f32]) -> Vec<u8> {
        let mut t = Vec::new();
        for &d in dims {
            varint_field(&mut t, 1, d);
        }
        varint_field(&mut t, 2, 1); // FLOAT
        len_field(&mut t, 8, name);
        len_field(&mut t, 9, &fbytes(vals)); // raw_data
        t
    }
    fn attr_int_pb(name: &[u8], v: u64) -> Vec<u8> {
        let mut a = Vec::new();
        len_field(&mut a, 1, name);
        varint_field(&mut a, 3, v); // i
        a
    }
    fn value_info(name: &[u8]) -> Vec<u8> {
        let mut vi = Vec::new();
        len_field(&mut vi, 1, name);
        vi
    }

    #[test]
    fn executa_gemm_transb_relu() {
        // X(1×2) · Wᵀ + B, depois Relu. Wᵀ = [[-1,0,1],[-1,1,1]] (W guardado 3×2).
        // X=[[1,2]] → X·Wᵀ = [-3, 2, 3]; +0.5 = [-2.5, 2.5, 3.5]; Relu → [0, 2.5, 3.5].
        let w = float_init(b"W", &[3, 2], &[-1.0, -1.0, 0.0, 1.0, 1.0, 1.0]);
        let b = float_init(b"B", &[3], &[0.5, 0.5, 0.5]);

        let mut gemm = Vec::new();
        len_field(&mut gemm, 1, b"X");
        len_field(&mut gemm, 1, b"W");
        len_field(&mut gemm, 1, b"B");
        len_field(&mut gemm, 2, b"G");
        len_field(&mut gemm, 4, b"Gemm");
        len_field(&mut gemm, 5, &attr_int_pb(b"transB", 1));

        let mut relu = Vec::new();
        len_field(&mut relu, 1, b"G");
        len_field(&mut relu, 2, b"Y");
        len_field(&mut relu, 4, b"Relu");

        let mut graph = Vec::new();
        len_field(&mut graph, 1, &gemm);
        len_field(&mut graph, 1, &relu);
        len_field(&mut graph, 5, &w);
        len_field(&mut graph, 5, &b);
        len_field(&mut graph, 11, &value_info(b"X")); // input
        len_field(&mut graph, 12, &value_info(b"Y")); // output

        let mut model = Vec::new();
        varint_field(&mut model, 1, 7);
        len_field(&mut model, 7, &graph);

        let m = parse(&model).unwrap();
        assert_eq!(m.nodes[0].attr_int("transB", 0), 1);
        let mut inputs = HashMap::new();
        inputs.insert("X".to_string(), Tensor { shape: vec![1, 2], data: vec![1.0, 2.0] });
        let out = run(&m, &inputs).unwrap();
        let y = &out["Y"];
        assert_eq!(y.shape, vec![1, 3]);
        assert_eq!(y.data, vec![0.0, 2.5, 3.5]);
    }

    #[test]
    fn op_nao_suportado_erra_explicitamente() {
        let mut conv = Vec::new();
        len_field(&mut conv, 1, b"X");
        len_field(&mut conv, 2, b"Y");
        len_field(&mut conv, 4, b"Conv");
        let mut graph = Vec::new();
        len_field(&mut graph, 1, &conv);
        len_field(&mut graph, 11, &value_info(b"X"));
        len_field(&mut graph, 12, &value_info(b"Y"));
        let mut model = Vec::new();
        varint_field(&mut model, 1, 7);
        len_field(&mut model, 7, &graph);
        let m = parse(&model).unwrap();
        let mut inputs = HashMap::new();
        inputs.insert("X".to_string(), Tensor { shape: vec![1], data: vec![1.0] });
        let err = run(&m, &inputs).unwrap_err();
        assert!(err.contains("Conv"), "erro devia nomear o op: {err}");
        assert!(err.contains("unsupported operator"));
    }

    #[test]
    fn softmax_relu_broadcast_diretos() {
        // Softmax 2-D: cada linha soma 1; valor conhecido para [0,0] → [0.5,0.5].
        let s = op_softmax(&Tensor { shape: vec![2, 2], data: vec![0.0, 0.0, 0.0, 1.0] }, -1).unwrap();
        assert!((s.data[0] - 0.5).abs() < 1e-12 && (s.data[1] - 0.5).abs() < 1e-12);
        assert!((s.data[2] + s.data[3] - 1.0).abs() < 1e-12);
        assert!(s.data[3] > s.data[2]); // 1.0 > 0.0
        // Relu
        let r = unary(&Tensor { shape: vec![3], data: vec![-1.0, 0.0, 2.0] }, |x| x.max(0.0));
        assert_eq!(r.data, vec![0.0, 0.0, 2.0]);
        // Broadcast: matriz 2×2 + bias [10,20] (linha).
        let bc = broadcast(
            &Tensor { shape: vec![2, 2], data: vec![1.0, 2.0, 3.0, 4.0] },
            &Tensor { shape: vec![2], data: vec![10.0, 20.0] },
            |a, b| a + b,
        ).unwrap();
        assert_eq!(bc.data, vec![11.0, 22.0, 13.0, 24.0]);
    }

    #[test]
    fn reshape_transpose_concat_diretos() {
        // Reshape com -1.
        let r = op_reshape(&Tensor { shape: vec![2, 3], data: (0..6).map(|x| x as f64).collect() }, vec![3, -1]).unwrap();
        assert_eq!(r.shape, vec![3, 2]);
        assert_eq!(r.data, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        // Transpose 2×3 → 3×2.
        let t = op_transpose(&Tensor { shape: vec![2, 3], data: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0] }, None).unwrap();
        assert_eq!(t.shape, vec![3, 2]);
        assert_eq!(t.data, vec![1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
        // Concat axis=0 de duas 1×2.
        let c = op_concat(
            &[
                Tensor { shape: vec![1, 2], data: vec![1.0, 2.0] },
                Tensor { shape: vec![1, 2], data: vec![3.0, 4.0] },
            ],
            0,
        ).unwrap();
        assert_eq!(c.shape, vec![2, 2]);
        assert_eq!(c.data, vec![1.0, 2.0, 3.0, 4.0]);
        // Concat axis=1.
        let c1 = op_concat(
            &[
                Tensor { shape: vec![2, 1], data: vec![1.0, 3.0] },
                Tensor { shape: vec![2, 1], data: vec![2.0, 4.0] },
            ],
            1,
        ).unwrap();
        assert_eq!(c1.shape, vec![2, 2]);
        assert_eq!(c1.data, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn reshape_rejeita_dimensao_negativa_ilegal() {
        // Um `d < -1` vindo de um modelo não-confiável fazia `d as usize` dar a volta
        // para um `usize` gigante → bomba de alocação. Só `-1` (inferir) é legal.
        let t = Tensor { shape: vec![2, 3], data: (0..6).map(|x| x as f64).collect() };
        let err = op_reshape(&t, vec![-5, 2]).unwrap_err();
        assert!(err.contains("invalid dimension"), "veio: {err}");
        // `-1` continua a funcionar (inferência normal).
        assert!(op_reshape(&t, vec![-1, 2]).is_ok());
    }

    #[test]
    fn audit_reshape_overflow_e_err() {
        // antes: `known *= d` transbordava (pânico em debug, aceitação errada em release).
        let t = Tensor { shape: vec![2, 3], data: (0..6).map(|x| x as f64).collect() };
        let e = op_reshape(&t, vec![i64::MAX, i64::MAX, 4]).unwrap_err();
        assert!(e.contains("transborda"), "{e}");
        assert!(op_reshape(&t, vec![-1, i64::MAX, i64::MAX]).is_err());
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

    /// Constrói um ModelProto estruturalmente-malformado: um grafo cujo único nó é um
    /// op suportado, mas cujos *initializers* têm `dims` que NÃO batem com o nº de
    /// elementos dos dados — a classe que apanha OOB na EXECUÇÃO do grafo.
    fn malformed_model(r: &mut Sm) -> Vec<u8> {
        let ops: [&[u8]; 9] = [b"Relu", b"Sigmoid", b"Tanh", b"Add", b"Mul", b"MatMul", b"Softmax", b"Transpose", b"Flatten"];
        let op = ops[r.below(ops.len() as u64) as usize];
        let ndims = r.below(4);
        let mut dims = Vec::new();
        for _ in 0..ndims {
            dims.push(r.below(8));
        }
        let nvals = r.below(6); // dados curtos de propósito (raramente == produto das dims)
        let vals: Vec<f32> = (0..nvals).map(|_| r.byte() as f32).collect();
        let a = float_init(b"A", &dims, &vals);
        let b = float_init(b"B", &dims, &vals);

        let mut node = Vec::new();
        len_field(&mut node, 1, b"A");
        if r.below(2) == 0 {
            len_field(&mut node, 1, b"B");
        }
        len_field(&mut node, 2, b"Y");
        len_field(&mut node, 4, op);
        // Por vezes um atributo `perm`/`axis` forjado (testa os limites do Transpose/Flatten).
        if r.below(2) == 0 {
            len_field(&mut node, 5, &attr_int_pb(b"axis", r.below(10)));
        }

        let mut graph = Vec::new();
        len_field(&mut graph, 1, &node);
        len_field(&mut graph, 5, &a);
        len_field(&mut graph, 5, &b);
        len_field(&mut graph, 12, &value_info(b"Y"));

        let mut model = Vec::new();
        varint_field(&mut model, 1, 7);
        len_field(&mut model, 7, &graph);
        model
    }

    #[test]
    fn fuzz_robustez_sem_panicos() {
        // 4 famílias de input → ZERO pânicos. Cobre `parse` E `run` (a execução do
        // grafo é onde um shape forjado num initializer poderia indexar fora dos limites).
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut panics: Vec<String> = Vec::new();

        let run_once = |bytes: Vec<u8>| {
            std::panic::catch_unwind(move || {
                if let Ok(m) = parse(&bytes) {
                    let _ = run(&m, &HashMap::new());
                }
            })
        };

        let valid = tiny_model();

        // (1) bytes aleatórios (vários comprimentos, incl. 0).
        let mut r = Sm(0x51);
        for _ in 0..2000 {
            let len = r.below(96) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| r.byte()).collect();
            if run_once(bytes).is_err() {
                panics.push(format!("random len={len}"));
            }
        }

        // (2) truncagens de uma amostra válida.
        for i in 0..=valid.len() {
            if run_once(valid[..i].to_vec()).is_err() {
                panics.push(format!("truncation at {i}"));
            }
        }

        // (3) bit-flips de uma amostra válida.
        let mut r = Sm(0x62);
        for _ in 0..1500 {
            let mut b = valid.clone();
            for _ in 0..(1 + r.below(5)) {
                let idx = r.below(b.len() as u64) as usize;
                b[idx] ^= 1 << (r.below(8) as u8);
            }
            if run_once(b).is_err() {
                panics.push("bit-flip".into());
            }
        }

        // (4) malformados-estruturais (dims vs dados incompatíveis → testa `run`).
        let mut r = Sm(0x73);
        for _ in 0..3000 {
            if run_once(malformed_model(&mut r)).is_err() {
                panics.push("structural".into());
            }
        }

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "ONNX parser/run entrou em pânico para: {panics:?}");
    }
}
