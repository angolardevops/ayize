//! Device GPU portável via `wgpu` (Vulkan/Metal/DX/GL) — atrás da feature `gpu-wgpu`.
//!
//! Implementa `Device::matmul` num shader de compute (WGSL). É o primeiro passo da
//! Frente B do roteiro (acelerar a stdlib na GPU). Portável: corre em qualquer GPU
//! e até num adapter por software (Lavapipe), o que o torna testável sem hardware.

use crate::error::{limit, shape, GpuError, Poison};
use crate::Device;
use std::sync::{Arc, Mutex};
use wgpu::util::DeviceExt;

/// Limite de `k` para o GEMM int8: o acumulador do kernel é `i32` e cada termo é o produto de dois
/// int8 em `[-128, 127]`, cujo MÁXIMO em magnitude é `(-128)·(-128) = 128² = 16384` (NÃO 127²). Logo
/// `k·16384` transborda `i32::MAX = 2³¹−1` a partir de `k = 131072` (`131072·16384 = 2³¹`). O maior
/// `k` seguro é `131071` (`131071·16384 = 2_147_467_264 < 2³¹`). Acima disto falha-se LIMPO em vez de
/// devolver um f32 lixo num input adversarial todo-`-128` (painel Hugunin, re-review v0.33.0).
const INT8_GEMM_MAX_K: usize = 131_071;

/// Dimensões da matmul passadas ao shader (uniform). `_pad` alinha a 16 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Dims {
    m: u32,
    n: u32,
    k: u32,
    _pad: u32,
}

/// Dimensões da flash-attention (uniform, 16 bytes): nº de posições `s`, dimensão de cabeça `d`,
/// factor de escala (1/√d), e flag `causal` (0/1).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct AttnDims {
    s: u32,
    d: u32,
    scale: f32,
    causal: u32,
}

/// Dimensões da paged flash-attention (uniform, 32 bytes): igual a `AttnDims` mais o `block_size`
/// da cache paginada, completado a 32 bytes (alinhamento de uniform).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct AttnDimsPaged {
    s: u32,
    d: u32,
    scale: f32,
    causal: u32,
    bs: u32,
    kvlen: u32, // comprimento da cache K (= V começa em kvlen no buffer kv combinado)
    _p1: u32,
    _p2: u32,
}

const MATMUL_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read> b: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let row = gid.y;
    let col = gid.x;
    if (row >= d.m || col >= d.n) { return; }
    var acc = 0.0;
    for (var p: u32 = 0u; p < d.k; p = p + 1u) {
        acc = acc + a[row * d.k + p] * b[p * d.n + col];
    }
    out[row * d.n + col] = acc;
}
"#;

// BATCHED MATMUL (AEP-20, n-d): out[bi] = a[bi] @ b[bi] por lote (gid.z = batch). Leva o bmm n-d ao
// acelerador (antes era loop no host). `d.pad` carrega o nº de lotes. 1 thread/elemento de saída.
const BMM_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, batch: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read> b: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let col = gid.x; let row = gid.y; let bi = gid.z;
    if (bi >= d.batch || row >= d.m || col >= d.n) { return; }
    let ao = bi * d.m * d.k; let bo = bi * d.k * d.n;
    var acc = 0.0;
    for (var p: u32 = 0u; p < d.k; p = p + 1u) {
        acc = acc + a[ao + row * d.k + p] * b[bo + p * d.n + col];
    }
    out[bi * d.m * d.n + row * d.n + col] = acc;
}
"#;

// Kernel FUNDIDO (AEP-20): `C = act(A@B + bias)` num único launch — matmul + bias (por-coluna,
// broadcast nas linhas) + activação no epílogo, sem materializar os intermédios nem voltar à
// memória entre passos. `d.pad` codifica a activação: 0=nenhuma, 1=relu, 2=gelu (tanh-approx,
// idêntica ao GELU_WGSL). É a operação de uma camada *linear* de transformer (FFN). Bindings:
// a, b, bias, out, dims.
const MATMUL_BIAS_ACT_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, act: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read> b: array<f32>;
@group(0) @binding(2) var<storage, read> bias: array<f32>;
@group(0) @binding(3) var<storage, read_write> out: array<f32>;
@group(0) @binding(4) var<uniform> d: Dims;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let row = gid.y;
    let col = gid.x;
    if (row >= d.m || col >= d.n) { return; }
    var acc = 0.0;
    for (var p: u32 = 0u; p < d.k; p = p + 1u) {
        acc = acc + a[row * d.k + p] * b[p * d.n + col];
    }
    acc = acc + bias[col];
    if (d.act == 1u) {
        acc = max(acc, 0.0);
    } else if (d.act == 2u) {
        let inner = 0.7978846 * (acc + 0.044715 * acc * acc * acc);
        acc = 0.5 * acc * (1.0 + tanh(inner));
    }
    out[row * d.n + col] = acc;
}
"#;

// FLASH-ATTENTION (AEP-20): O = softmax(Q·Kᵀ · escala) · V SEM materializar a matriz de scores
// S×S — softmax ONLINE (running max/sum) por linha de query, um thread por query. Cada thread
// mantém só o acumulador O[i] (tamanho `d`) + 2 escalares (m, l), por isso a memória é O(S·d) e não
// O(S²) — é o kernel que torna o contexto longo viável. `head_dim` ≤ 128 (cap do array local).
// Causal opcional (`causal != 0`): a query `i` só atende às chaves `j ≤ i`. Bindings: q, k, v, out, dims.
const FLASH_ATTN_WGSL: &str = r#"
struct AttnDims { s: u32, d: u32, scale: f32, causal: u32 };
@group(0) @binding(0) var<storage, read> q: array<f32>;
@group(0) @binding(1) var<storage, read> k: array<f32>;
@group(0) @binding(2) var<storage, read> v: array<f32>;
@group(0) @binding(3) var<storage, read_write> out: array<f32>;
@group(0) @binding(4) var<uniform> dm: AttnDims;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if (i >= dm.s) { return; }
    let d = dm.d;
    var acc: array<f32, 128>;
    for (var t: u32 = 0u; t < d; t = t + 1u) { acc[t] = 0.0; }
    var m = -3.0e38;   // running max
    var l = 0.0;       // running sum dos exp
    let last = select(dm.s, i + 1u, dm.causal != 0u); // causal → só j ≤ i
    for (var j: u32 = 0u; j < last; j = j + 1u) {
        var s = 0.0;
        for (var t: u32 = 0u; t < d; t = t + 1u) {
            s = s + q[i * d + t] * k[j * d + t];
        }
        s = s * dm.scale;
        let m_new = max(m, s);
        let corr = exp(m - m_new);
        let p = exp(s - m_new);
        l = l * corr + p;
        for (var t: u32 = 0u; t < d; t = t + 1u) {
            acc[t] = acc[t] * corr + p * v[j * d + t];
        }
        m = m_new;
    }
    for (var t: u32 = 0u; t < d; t = t + 1u) {
        out[i * d + t] = acc[t] / l;
    }
}
"#;

// PAGED FLASH-ATTENTION (AEP-20, vLLM): igual ao FLASH_ATTN mas K/V vivem numa cache PAGINADA —
// blocos físicos não-contíguos. `bt[lb]` é o bloco físico do bloco lógico `lb`; a chave/valor da
// posição `j` está em `k/v[(bt[j/bs]*bs + j%bs)*d]`. Permite servir muitas sequências numa cache
// fragmentada sem cópia (o ganho central do vLLM). `bs` = block_size. head_dim ≤ 128.
// K e V partilham UM buffer `kv` (K em [0, kvlen), V em [kvlen, 2·kvlen)) para ficar dentro do
// limite de 4 storage buffers/stage do downlevel default do wgpu. `kvlen` vem no uniform.
const FLASH_ATTN_PAGED_WGSL: &str = r#"
struct AttnDims { s: u32, d: u32, scale: f32, causal: u32, bs: u32, kvlen: u32, p1: u32, p2: u32 };
@group(0) @binding(0) var<storage, read> q: array<f32>;
@group(0) @binding(1) var<storage, read> kv: array<f32>;
@group(0) @binding(2) var<storage, read> bt: array<u32>;
@group(0) @binding(3) var<storage, read_write> out: array<f32>;
@group(0) @binding(4) var<uniform> dm: AttnDims;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if (i >= dm.s) { return; }
    let d = dm.d;
    var acc: array<f32, 128>;
    for (var t: u32 = 0u; t < d; t = t + 1u) { acc[t] = 0.0; }
    var m = -3.0e38;
    var l = 0.0;
    let last = select(dm.s, i + 1u, dm.causal != 0u);
    for (var j: u32 = 0u; j < last; j = j + 1u) {
        let slot = (bt[j / dm.bs] * dm.bs + (j % dm.bs)) * d;
        var s = 0.0;
        for (var t: u32 = 0u; t < d; t = t + 1u) {
            s = s + q[i * d + t] * kv[slot + t];
        }
        s = s * dm.scale;
        let m_new = max(m, s);
        let corr = exp(m - m_new);
        let p = exp(s - m_new);
        l = l * corr + p;
        for (var t: u32 = 0u; t < d; t = t + 1u) {
            acc[t] = acc[t] * corr + p * kv[dm.kvlen + slot + t];
        }
        m = m_new;
    }
    for (var t: u32 = 0u; t < d; t = t + 1u) {
        out[i * d + t] = acc[t] / l;
    }
}
"#;

// FLASH-ATTENTION BACKWARD (AEP-20): dQ/dK/dV por RECOMPUTAÇÃO, sem materializar S×S. 3 kernels
// DETERMINISTAS (1 thread/linha-de-saída, sem atomics). As entradas q|k|v|o|dout estão EMPACOTADAS
// num único buffer `inb` (offsets q=0, k=s·d, v=2s·d, o=3s·d, dout=4s·d) e as saídas dk|dv noutro
// (`dkv`: dk=0, dv=s·d) — para caber no limite de 4 storage buffers/stage do downlevel wgpu.
// `stats` = [L (s) | D (s)]: L_i=logsumexp_j(scale·q_i·k_j), D_i=dO_i·O_i. head_dim<=128.
const ATTN_BWD_STATS_WGSL: &str = r#"
struct D { s: u32, d: u32, scale: f32, causal: u32 };
@group(0) @binding(0) var<storage, read> inb: array<f32>;
@group(0) @binding(1) var<storage, read_write> stats: array<f32>;
@group(0) @binding(2) var<uniform> dm: D;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x; if (i >= dm.s) { return; }
    let d = dm.d; let s = dm.s; let ko = s*d; let oo = 3u*s*d; let doo = 4u*s*d;
    let last = select(s, i + 1u, dm.causal != 0u);
    var m = -3.0e38;
    for (var j: u32 = 0u; j < last; j = j + 1u) {
        var sc = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { sc = sc + inb[i*d+t] * inb[ko + j*d+t]; }
        m = max(m, sc * dm.scale);
    }
    var l = 0.0;
    for (var j: u32 = 0u; j < last; j = j + 1u) {
        var sc = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { sc = sc + inb[i*d+t] * inb[ko + j*d+t]; }
        l = l + exp(sc * dm.scale - m);
    }
    stats[i] = m + log(l);
    var dacc = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { dacc = dacc + inb[doo + i*d+t] * inb[oo + i*d+t]; }
    stats[s + i] = dacc;
}
"#;
// dQ: 1 thread/query. dS_ij = p_ij·(dO_i·v_j − D_i); dQ_i = Σ_j scale·dS_ij·k_j.
const ATTN_BWD_DQ_WGSL: &str = r#"
struct D { s: u32, d: u32, scale: f32, causal: u32 };
@group(0) @binding(0) var<storage, read> inb: array<f32>;
@group(0) @binding(1) var<storage, read> stats: array<f32>;
@group(0) @binding(2) var<storage, read_write> dq: array<f32>;
@group(0) @binding(3) var<uniform> dm: D;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x; if (i >= dm.s) { return; }
    let d = dm.d; let s = dm.s; let ko = s*d; let vo = 2u*s*d; let doo = 4u*s*d;
    let last = select(s, i + 1u, dm.causal != 0u);
    var acc: array<f32, 128>; for (var t: u32 = 0u; t < d; t = t + 1u) { acc[t] = 0.0; }
    for (var j: u32 = 0u; j < last; j = j + 1u) {
        var sc = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { sc = sc + inb[i*d+t] * inb[ko + j*d+t]; }
        let p = exp(sc * dm.scale - stats[i]);
        var dP = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { dP = dP + inb[doo + i*d+t] * inb[vo + j*d+t]; }
        let dS = p * (dP - stats[s + i]);
        for (var t: u32 = 0u; t < d; t = t + 1u) { acc[t] = acc[t] + dm.scale * dS * inb[ko + j*d+t]; }
    }
    for (var t: u32 = 0u; t < d; t = t + 1u) { dq[i*d+t] = acc[t]; }
}
"#;
// dK,dV: 1 thread/key j. dV_j = Σ_i p_ij·dO_i; dK_j = Σ_i scale·dS_ij·q_i. (causal: i >= j.) Saídas em `dkv`.
const ATTN_BWD_DKV_WGSL: &str = r#"
struct D { s: u32, d: u32, scale: f32, causal: u32 };
@group(0) @binding(0) var<storage, read> inb: array<f32>;
@group(0) @binding(1) var<storage, read> stats: array<f32>;
@group(0) @binding(2) var<storage, read_write> dkv: array<f32>;
@group(0) @binding(3) var<uniform> dm: D;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let j = gid.x; if (j >= dm.s) { return; }
    let d = dm.d; let s = dm.s; let ko = s*d; let vo = 2u*s*d; let doo = 4u*s*d; let dvo = s*d;
    var dka: array<f32, 128>; var dva: array<f32, 128>;
    for (var t: u32 = 0u; t < d; t = t + 1u) { dka[t] = 0.0; dva[t] = 0.0; }
    for (var i: u32 = 0u; i < s; i = i + 1u) {
        if (dm.causal != 0u && j > i) { continue; }
        var sc = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { sc = sc + inb[i*d+t] * inb[ko + j*d+t]; }
        let p = exp(sc * dm.scale - stats[i]);
        for (var t: u32 = 0u; t < d; t = t + 1u) { dva[t] = dva[t] + p * inb[doo + i*d+t]; }
        var dP = 0.0; for (var t: u32 = 0u; t < d; t = t + 1u) { dP = dP + inb[doo + i*d+t] * inb[vo + j*d+t]; }
        let dS = p * (dP - stats[s + i]);
        for (var t: u32 = 0u; t < d; t = t + 1u) { dka[t] = dka[t] + dm.scale * dS * inb[i*d+t]; }
    }
    for (var t: u32 = 0u; t < d; t = t + 1u) { dkv[j*d+t] = dka[t]; dkv[dvo + j*d+t] = dva[t]; }
}
"#;

// SOFTMAX + CROSS-ENTROPY FUNDIDO (AEP-20): o passo final do treino de LLM. Por LINHA (um thread),
// calcula a softmax estável (max+sum num passo), a loss `-log(p[target])` e o gradiente
// `(softmax − onehot)` num único kernel, sem materializar as probabilidades numa segunda passagem.
// `d.m` = nº de linhas, `d.n` = vocab. `targets[r]` é o índice da classe correta (como f32). Saídas:
// `grad` (rows×vocab) e `loss` (rows). Bindings: logits, targets, grad, loss, dims.
const SOFTMAX_CE_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> logits: array<f32>;
@group(0) @binding(1) var<storage, read> targets: array<f32>;
@group(0) @binding(2) var<storage, read_write> grad: array<f32>;
@group(0) @binding(3) var<storage, read_write> loss: array<f32>;
@group(0) @binding(4) var<uniform> d: Dims;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let r = gid.x;
    if (r >= d.m) { return; }
    let base = r * d.n;
    var mx = -3.0e38;
    for (var c: u32 = 0u; c < d.n; c = c + 1u) { mx = max(mx, logits[base + c]); }
    var sum = 0.0;
    for (var c: u32 = 0u; c < d.n; c = c + 1u) { sum = sum + exp(logits[base + c] - mx); }
    let tgt = u32(targets[r]);
    for (var c: u32 = 0u; c < d.n; c = c + 1u) {
        let p = exp(logits[base + c] - mx) / sum;
        grad[base + c] = p - select(0.0, 1.0, c == tgt);
    }
    let pt = exp(logits[base + tgt] - mx) / sum;
    loss[r] = -log(pt);
}
"#;

// GEMM INT8 QUANTIZADO (AEP-20): out_f32[m,n] = (Σ_k a_i8[m,k]·b_i8[k,n]) · scale. Acumulação em
// i32 (exacta), dequantização final por `scale` (passado nos bits de `d.pad`). Os int8 chegam num
// `array<i32>` (um valor por slot; o CUDA já tem a variante 4×packed por aritmética — o equivalente
// wgpu é a fatia de perf seguinte). Bindings: a, b, out, dims (`d.pad` = bits do `scale` f32).
const INT8_GEMM_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, scale_bits: u32 };
@group(0) @binding(0) var<storage, read> a: array<i32>;
@group(0) @binding(1) var<storage, read> b: array<i32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let row = gid.y;
    let col = gid.x;
    if (row >= d.m || col >= d.n) { return; }
    var acc: i32 = 0;
    for (var p: u32 = 0u; p < d.k; p = p + 1u) {
        acc = acc + a[row * d.k + p] * b[p * d.n + col];
    }
    out[row * d.n + col] = f32(acc) * bitcast<f32>(d.scale_bits);
}
"#;

// Soma elemento-a-elemento (`d.m` = nº de elementos). Bindings: a, b, out, dims.
const ADD_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read> b: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let i = g.x; if (i >= d.m) { return; }
    out[i] = a[i] + b[i];
}
"#;

// ReLU elemento-a-elemento (`d.m` = nº de elementos). Bindings: a, out, dims.
const RELU_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let i = g.x; if (i >= d.m) { return; }
    out[i] = max(a[i], 0.0);
}
"#;

// GELU elemento-a-elemento (aprox. tanh do GPT). `d.m` = nº de elementos. Bindings: a, out, dims.
const GELU_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let i = g.x; if (i >= d.m) { return; }
    let x = a[i];
    let inner = 0.7978846 * (x + 0.044715 * x * x * x);
    out[i] = 0.5 * x * (1.0 + tanh(inner));
}
"#;

// Backward do ReLU: out = g · (x>0). Bindings: g, x, out, dims (`d.m` = nº de elementos).
const RELU_BWD_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> g: array<f32>;
@group(0) @binding(1) var<storage, read> x: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x; if (i >= d.m) { return; }
    out[i] = select(0.0, g[i], x[i] > 0.0);
}
"#;

// Backward do GELU: out = g · gelu'(x) (derivada da aprox. tanh). Bindings: g, x, out, dims.
const GELU_BWD_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> g: array<f32>;
@group(0) @binding(1) var<storage, read> x: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x; if (i >= d.m) { return; }
    let xx = x[i];
    let inner = 0.7978846 * (xx + 0.044715 * xx * xx * xx);
    let t = tanh(inner);
    let dinner = 0.7978846 * (1.0 + 3.0 * 0.044715 * xx * xx);
    let deriv = 0.5 * (1.0 + t) + 0.5 * xx * (1.0 - t * t) * dinner;
    out[i] = g[i] * deriv;
}
"#;

// Backward do softmax por LINHA: out_j = p_j·(g_j − Σ_k g_k p_k). Bindings: g, p, out, dims
// (`d.m` = nº de linhas, `d.n` = nº de colunas). Um thread por linha.
const SOFTMAX_BWD_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> g: array<f32>;
@group(0) @binding(1) var<storage, read> p: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let row = gid.x; if (row >= d.m) { return; }
    let base = row * d.n;
    var dot = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { dot = dot + g[base + j] * p[base + j]; }
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { out[base + j] = p[base + j] * (g[base + j] - dot); }
}
"#;

// Produto elemento-a-elemento (Hadamard): out = a · b. `d.m` = nº de elementos.
const MUL_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read> b: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let i = g.x; if (i >= d.m) { return; }
    out[i] = a[i] * b[i];
}
"#;

// x̂ por linha (normalizado, eps configurável em d.k via bitcast). Bindings: x, out, dims.
const LN_XHAT_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> x: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let row = g.x; if (row >= d.m) { return; }
    let base = row * d.n; let nf = f32(d.n); let eps = bitcast<f32>(d.k);
    var mean = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { mean = mean + x[base + j]; }
    mean = mean / nf;
    var v = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { let dd = x[base + j] - mean; v = v + dd * dd; }
    let rstd = 1.0 / sqrt(v / nf + eps);
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { out[base + j] = (x[base + j] - mean) * rstd; }
}
"#;

// Backward do LayerNorm (dx) por linha: dx̂_j = g_j·γ_j; dx_j = rstd·(dx̂_j − mean(dx̂) −
// x̂_j·mean(dx̂·x̂)). Bindings: g, x, gamma, out, dims (eps em d.k). γ é [d.n].
const LN_BWD_DX_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> g: array<f32>;
@group(0) @binding(1) var<storage, read> x: array<f32>;
@group(0) @binding(2) var<storage, read> gamma: array<f32>;
@group(0) @binding(3) var<storage, read_write> out: array<f32>;
@group(0) @binding(4) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let row = gid.x; if (row >= d.m) { return; }
    let base = row * d.n; let nf = f32(d.n); let eps = bitcast<f32>(d.k);
    var mean = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { mean = mean + x[base + j]; }
    mean = mean / nf;
    var v = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { let dd = x[base + j] - mean; v = v + dd * dd; }
    let rstd = 1.0 / sqrt(v / nf + eps);
    var m1 = 0.0; var m2 = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) {
        let xh = (x[base + j] - mean) * rstd;
        let dxh = g[base + j] * gamma[j];
        m1 = m1 + dxh; m2 = m2 + dxh * xh;
    }
    m1 = m1 / nf; m2 = m2 / nf;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) {
        let xh = (x[base + j] - mean) * rstd;
        let dxh = g[base + j] * gamma[j];
        out[base + j] = rstd * (dxh - m1 - xh * m2);
    }
}
"#;

// Transposta: `inp` é rows×cols (d.m=rows, d.n=cols) → out é cols×rows. Bindings: inp, out, dims.
const TRANSPOSE_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> inp: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<uniform> d: Dims;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let i = g.y; let j = g.x;
    if (i >= d.m || j >= d.n) { return; }
    out[j * d.m + i] = inp[i * d.n + j];
}
"#;

// Softmax por LINHA (d.m=rows, d.n=cols): um thread por linha, estável (subtrai o máximo).
const SOFTMAX_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let row = g.x; if (row >= d.m) { return; }
    let base = row * d.n;
    var mx = a[base];
    for (var j: u32 = 1u; j < d.n; j = j + 1u) { mx = max(mx, a[base + j]); }
    var sum = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { let e = exp(a[base + j] - mx); out[base + j] = e; sum = sum + e; }
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { out[base + j] = out[base + j] / sum; }
}
"#;

// LayerNorm por LINHA (normaliza para média 0 / variância 1, eps fixo). Sem gamma/beta.
const LAYERNORM_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let row = g.x; if (row >= d.m) { return; }
    let base = row * d.n;
    let nf = f32(d.n);
    var mean = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { mean = mean + a[base + j]; }
    mean = mean / nf;
    var v = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { let dd = a[base + j] - mean; v = v + dd * dd; }
    let inv = 1.0 / sqrt(v / nf + 0.00001);
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { out[base + j] = (a[base + j] - mean) * inv; }
}
"#;

// LayerNorm AFIM por linha: y = gamma·x̂ + beta, com eps configurável (passado em d.k via
// bitcast). gamma/beta são [d.n] (broadcast por linha). Bindings: x, gamma, beta, out, dims.
const LAYERNORM_AFFINE_WGSL: &str = r#"
struct Dims { m: u32, n: u32, k: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> x: array<f32>;
@group(0) @binding(1) var<storage, read> gamma: array<f32>;
@group(0) @binding(2) var<storage, read> beta: array<f32>;
@group(0) @binding(3) var<storage, read_write> out: array<f32>;
@group(0) @binding(4) var<uniform> d: Dims;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) g: vec3<u32>) {
    let row = g.x; if (row >= d.m) { return; }
    let base = row * d.n;
    let nf = f32(d.n);
    let eps = bitcast<f32>(d.k);
    var mean = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { mean = mean + x[base + j]; }
    mean = mean / nf;
    var v = 0.0;
    for (var j: u32 = 0u; j < d.n; j = j + 1u) { let dd = x[base + j] - mean; v = v + dd * dd; }
    let rstd = 1.0 / sqrt(v / nf + eps);
    for (var j: u32 = 0u; j < d.n; j = j + 1u) {
        out[base + j] = (x[base + j] - mean) * rstd * gamma[j] + beta[j];
    }
}
"#;

pub struct WgpuDevice {
    name: String,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline, // matmul
    bmm_pipe: wgpu::ComputePipeline, // batched matmul n-d (AEP-20)
    mm_bias_act_pipe: wgpu::ComputePipeline, // matmul + bias + activação (fundido, AEP-20)
    flash_pipe: wgpu::ComputePipeline,         // flash-attention (AEP-20)
    flash_paged_pipe: wgpu::ComputePipeline,   // paged flash-attention (AEP-20, vLLM)
    attn_bwd_stats_pipe: wgpu::ComputePipeline, // flash-attention backward: L,D (AEP-20)
    attn_bwd_dq_pipe: wgpu::ComputePipeline,    // flash-attention backward: dQ (AEP-20)
    attn_bwd_dkv_pipe: wgpu::ComputePipeline,   // flash-attention backward: dK,dV (AEP-20)
    sm_ce_pipe: wgpu::ComputePipeline,         // softmax+cross-entropy fundido (AEP-20)
    int8_gemm_pipe: wgpu::ComputePipeline,     // GEMM int8 quantizado (AEP-20)
    add_pipe: wgpu::ComputePipeline,
    relu_pipe: wgpu::ComputePipeline,
    tr_pipe: wgpu::ComputePipeline,
    sm_pipe: wgpu::ComputePipeline,
    ln_pipe: wgpu::ComputePipeline,
    ln_aff_pipe: wgpu::ComputePipeline,
    gelu_pipe: wgpu::ComputePipeline,
    relu_bwd_pipe: wgpu::ComputePipeline,
    gelu_bwd_pipe: wgpu::ComputePipeline,
    sm_bwd_pipe: wgpu::ComputePipeline,
    mul_pipe: wgpu::ComputePipeline,
    ln_xhat_pipe: wgpu::ComputePipeline,
    ln_bwd_dx_pipe: wgpu::ComputePipeline,
    /// Primeiro erro reportado pelo wgpu desde a última verificação (validação/OOM). Instalado como
    /// `on_uncaptured_error` — o handler por omissão do wgpu faz `panic!`, o que deitava abaixo o
    /// processo inteiro num erro de GPU. As operações públicas consomem-no em `check()` → `Err`.
    pending: Arc<Mutex<Option<GpuError>>>,
    /// Envenenamento: um device PERDIDO (driver reiniciado, GPU removida) é fatal — as operações
    /// seguintes falham com `GpuError::Poisoned` (ver `crate::error`).
    poison: Arc<Poison>,
}

/// Constrói um pipeline de compute a partir de um shader WGSL (entry `main`).
fn make_pipe(device: &wgpu::Device, src: &str, label: &str) -> wgpu::ComputePipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: None,
        module: &shader,
        entry_point: "main",
        compilation_options: Default::default(),
        cache: None,
    })
}

impl WgpuDevice {
    /// Tenta inicializar um device GPU. Devolve `None` se não houver adapter
    /// (a selecção em runtime cai então para o CPU).
    pub fn try_new() -> Option<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))?;
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("ayize-gpu"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .ok()?;

        // Erros do wgpu como VALORES (auditoria de segurança): sem isto, o handler por omissão faz
        // `panic!` em qualquer erro de validação/OOM. Guarda-se o primeiro até à próxima `check()`.
        let pending: Arc<Mutex<Option<GpuError>>> = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&pending);
        device.on_uncaptured_error(Box::new(move |e: wgpu::Error| {
            let mut g = slot.lock().unwrap_or_else(|p| p.into_inner());
            if g.is_none() {
                let msg = match &e {
                    wgpu::Error::OutOfMemory { .. } => "out of GPU memory".to_string(),
                    other => other.to_string(),
                };
                *g = Some(GpuError::Backend { backend: "wgpu", msg, fatal: false });
            }
        }));
        let poison = Arc::new(Poison::new());
        let lost = Arc::clone(&poison);
        device.set_device_lost_callback(move |reason, msg| {
            // `Destroyed` = o próprio device a ser libertado (Drop normal) — não é um erro.
            if !matches!(reason, wgpu::DeviceLostReason::Destroyed) {
                lost.record(GpuError::Backend {
                    backend: "wgpu",
                    msg: format!("device lost ({reason:?}): {msg}"),
                    fatal: true,
                });
            }
        });

        let pipeline = make_pipe(&device, MATMUL_WGSL, "matmul");
        let bmm_pipe = make_pipe(&device, BMM_WGSL, "bmm");
        let mm_bias_act_pipe = make_pipe(&device, MATMUL_BIAS_ACT_WGSL, "matmul_bias_act");
        let flash_pipe = make_pipe(&device, FLASH_ATTN_WGSL, "flash_attn");
        let flash_paged_pipe = make_pipe(&device, FLASH_ATTN_PAGED_WGSL, "flash_attn_paged");
        let attn_bwd_stats_pipe = make_pipe(&device, ATTN_BWD_STATS_WGSL, "attn_bwd_stats");
        let attn_bwd_dq_pipe = make_pipe(&device, ATTN_BWD_DQ_WGSL, "attn_bwd_dq");
        let attn_bwd_dkv_pipe = make_pipe(&device, ATTN_BWD_DKV_WGSL, "attn_bwd_dkv");
        let sm_ce_pipe = make_pipe(&device, SOFTMAX_CE_WGSL, "softmax_ce");
        let int8_gemm_pipe = make_pipe(&device, INT8_GEMM_WGSL, "int8_gemm");
        let add_pipe = make_pipe(&device, ADD_WGSL, "add");
        let relu_pipe = make_pipe(&device, RELU_WGSL, "relu");
        let tr_pipe = make_pipe(&device, TRANSPOSE_WGSL, "transpose");
        let sm_pipe = make_pipe(&device, SOFTMAX_WGSL, "softmax");
        let ln_pipe = make_pipe(&device, LAYERNORM_WGSL, "layernorm");
        let ln_aff_pipe = make_pipe(&device, LAYERNORM_AFFINE_WGSL, "layernorm_affine");
        let gelu_pipe = make_pipe(&device, GELU_WGSL, "gelu");
        let relu_bwd_pipe = make_pipe(&device, RELU_BWD_WGSL, "relu_bwd");
        let gelu_bwd_pipe = make_pipe(&device, GELU_BWD_WGSL, "gelu_bwd");
        let sm_bwd_pipe = make_pipe(&device, SOFTMAX_BWD_WGSL, "softmax_bwd");
        let mul_pipe = make_pipe(&device, MUL_WGSL, "mul");
        let ln_xhat_pipe = make_pipe(&device, LN_XHAT_WGSL, "ln_xhat");
        let ln_bwd_dx_pipe = make_pipe(&device, LN_BWD_DX_WGSL, "ln_bwd_dx");
        // Um shader que não compila já não faz `panic!` (o handler acima captura-o): um device com
        // pipelines inválidos não serve — avisa ALTO e degrada para o CPU, como o backend CUDA.
        if let Some(e) = pending.lock().unwrap_or_else(|p| p.into_inner()).take() {
            eprintln!("ayize: the wgpu adapter is present but the kernels did not compile: {e}. Falling back to CPU.");
            return None;
        }

        Some(WgpuDevice {
            name: format!("gpu-wgpu({})", info.name),
            device,
            queue,
            pipeline,
            bmm_pipe,
            mm_bias_act_pipe,
            flash_pipe,
            flash_paged_pipe,
            attn_bwd_stats_pipe,
            attn_bwd_dq_pipe,
            attn_bwd_dkv_pipe,
            sm_ce_pipe,
            int8_gemm_pipe,
            add_pipe,
            relu_pipe,
            tr_pipe,
            sm_pipe,
            ln_pipe,
            ln_aff_pipe,
            gelu_pipe,
            relu_bwd_pipe,
            gelu_bwd_pipe,
            sm_bwd_pipe,
            mul_pipe,
            ln_xhat_pipe,
            ln_bwd_dx_pipe,
            pending,
            poison,
        })
    }

    /// Consome o erro pendente do wgpu (se houver) e falha se o device estiver envenenado. Chamado no
    /// fim de cada operação pública: o wgpu nativo reporta os erros de validação/OOM de forma síncrona
    /// ao `on_uncaptured_error`, por isso um erro desta operação já está aqui quando ela retorna.
    fn check(&self) -> Result<(), GpuError> {
        self.poison.check()?;
        let taken = self.pending.lock().unwrap_or_else(|p| p.into_inner()).take();
        match taken {
            Some(e) => Err(self.poison.record(e)),
            None => Ok(()),
        }
    }

    // ── Tensores RESIDENTES no device ────────────────────────────────────────────
    // Buffers que vivem na GPU entre operações: o resultado de uma matmul pode ser a
    // entrada da seguinte sem voltar ao CPU. É a base para acelerar o treino a sério
    // (evita o round-trip CPU↔GPU por operação).

    /// Carrega `data` para um buffer GPU residente (entrada de matmul e legível).
    pub fn upload(&self, data: &[f32]) -> wgpu::Buffer {
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("resident"),
                contents: bytemuck::cast_slice(data),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            })
    }

    /// `a` (m×k) @ `b` (k×n) → buffer m×n que **fica na GPU** (sem download).
    /// Encadeável: o resultado serve de entrada a outra matmul sem passar pelo CPU.
    pub fn matmul_into(
        &self,
        a: &wgpu::Buffer,
        b: &wgpu::Buffer,
        m: usize,
        n: usize,
        k: usize,
    ) -> Result<wgpu::Buffer, GpuError> {
        // auditoria M5: os buffers têm de ter os elementos que `m`/`n`/`k` dizem.
        shape(crate::shape::gemm("matmul", buf_len(a), buf_len(b), m, n, k))?;
        let dev = &self.device;
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("out"),
            size: (m * n * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = Dims {
            m: m as u32,
            n: n as u32,
            k: k as u32,
            _pad: 0,
        };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.pipeline.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("matmul-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: b.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: out.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buf_dims.as_entire_binding(),
                },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("matmul-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((n as u32).div_ceil(8), (m as u32).div_ceil(8), 1);
        }
        self.queue.submit(Some(enc.finish()));
        self.check()?;
        Ok(out)
    }

    /// Kernel FUNDIDO (AEP-20): `out = act(a (m×k) @ b (k×n) + bias (n))` num único launch, residente
    /// na GPU. `act`: 0=nenhuma, 1=relu, 2=gelu. Poupa 2 launches e 2 round-trips de memória face a
    /// `matmul` → `add` → `gelu` separados. O `bias` é por-coluna (broadcast nas linhas).
    #[allow(clippy::too_many_arguments)] // parâmetros de kernel (a, b, bias, m, n, k, act)
    pub fn matmul_bias_act_into(
        &self,
        a: &wgpu::Buffer,
        b: &wgpu::Buffer,
        bias: &wgpu::Buffer,
        m: usize,
        n: usize,
        k: usize,
        act: u32,
    ) -> Result<wgpu::Buffer, GpuError> {
        shape(crate::shape::gemm("matmul_bias_act", buf_len(a), buf_len(b), m, n, k))?;
        shape(crate::shape::elementwise("matmul_bias_act (bias)", n, buf_len(bias)))?;
        let dev = &self.device;
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mm_bias_act_out"),
            size: (m * n * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        // `_pad` da `Dims` transporta o código de activação (m, n, k, act).
        let dims = Dims { m: m as u32, n: n as u32, k: k as u32, _pad: act };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.mm_bias_act_pipe.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mm_bias_act-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: a.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: b.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: bias.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("mm_bias_act-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.mm_bias_act_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((n as u32).div_ceil(8), (m as u32).div_ceil(8), 1);
        }
        self.queue.submit(Some(enc.finish()));
        self.check()?;
        Ok(out)
    }

    /// Conveniência (sobretudo para testes): `act(a@b + bias)` a partir de fatias no CPU, devolvendo
    /// o resultado já lido de volta. Em produção usar `matmul_bias_act_into` (mantém residente).
    #[allow(clippy::too_many_arguments)] // parâmetros de kernel (a, b, bias, m, n, k, act)
    pub fn matmul_bias_act(
        &self,
        a: &[f32],
        b: &[f32],
        bias: &[f32],
        m: usize,
        n: usize,
        k: usize,
        act: u32,
    ) -> Result<Vec<f32>, GpuError> {
        let ab = self.upload(a);
        let bb = self.upload(b);
        let biasb = self.upload(bias);
        let out = self.matmul_bias_act_into(&ab, &bb, &biasb, m, n, k, act)?;
        self.read(&out, m * n)
    }

    /// BATCHED MATMUL (AEP-20, n-d): `out[bi] = a[bi] (m×k) @ b[bi] (k×n)` por lote (gid.z = batch).
    /// Leva o `bmm` n-d ao acelerador. == bmm CPU (testado). `a`/`b` row-major contíguos por lote.
    pub fn batched_matmul(&self, a: &[f32], b: &[f32], batch: usize, m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        // O kernel WGSL endereça em u32 (WGSL não tem inteiros de 64 bits no perfil base, ao
        // contrário do lado CUDA que usa `long`). Um offset `bi*m*k`/`bi*k*n`/`bi*m*n` que
        // transborde u32 leria o lote errado SEM erro (painel Hugunin). Falha-se LIMPO antes do
        // launch. E o eixo z do grid está limitado a 65535 em ambas as APIs.
        limit(batch <= 65535, || format!("batched_matmul: batch {batch} exceeds the grid z-dim limit of 65535"))?;
        shape(crate::shape::bmm("batched_matmul", a.len(), b.len(), batch, m, n, k))?; // auditoria M5 (+ overflow)
        let u32_max = u32::MAX as usize;
        limit(
            batch * m * k <= u32_max && batch * k * n <= u32_max && batch * m * n <= u32_max,
            || format!(
                "batched_matmul: an index (batch*m*k / k*n / m*n) overflows u32 addressing \
                 (batch={batch}, m={m}, n={n}, k={k}); split the batch"
            ),
        )?;
        let dev = &self.device;
        let (ab, bb) = (self.upload(a), self.upload(b));
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bmm_out"),
            size: (batch * m * n * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = Dims { m: m as u32, n: n as u32, k: k as u32, _pad: batch as u32 };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bmm_dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bmm-binds"),
            layout: &self.bmm_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ab.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: bb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("bmm-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.bmm_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((n as u32).div_ceil(8), (m as u32).div_ceil(8), batch as u32);
        }
        self.queue.submit(Some(enc.finish()));
        self.read(&out, batch * m * n)
    }

    /// FLASH-ATTENTION (AEP-20): `O = softmax(Q·Kᵀ·scale)·V` sem materializar a matriz S×S, residente.
    /// `q`/`k`/`v` são buffers `s×d` (row-major); devolve um buffer `s×d` que fica na GPU. `causal`
    /// limita a query `i` às chaves `j ≤ i`. `d` (head_dim) ≤ 128.
    #[allow(clippy::too_many_arguments)] // parâmetros de kernel (q, k, v, s, d, scale, causal)
    pub fn flash_attention_into(
        &self,
        q: &wgpu::Buffer,
        k: &wgpu::Buffer,
        v: &wgpu::Buffer,
        s: usize,
        d: usize,
        scale: f32,
        causal: bool,
    ) -> Result<wgpu::Buffer, GpuError> {
        limit(d <= 128, || format!("flash_attention: head_dim {d} exceeds the kernel cap of 128 (acc array<f32,128>)"))?;
        shape(crate::shape::attention(
            "flash_attention",
            &[("q", buf_len(q)), ("k", buf_len(k)), ("v", buf_len(v))],
            s,
            d,
        ))?;
        let dev = &self.device;
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("flash_out"),
            size: (s * d * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = AttnDims { s: s as u32, d: d as u32, scale, causal: u32::from(causal) };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("attn_dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.flash_pipe.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("flash-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: q.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: k.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("flash-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.flash_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((s as u32).div_ceil(64), 1, 1);
        }
        self.queue.submit(Some(enc.finish()));
        self.check()?;
        Ok(out)
    }

    /// Conveniência (testes): flash-attention a partir de fatias no CPU, devolvendo `O` lido de volta.
    #[allow(clippy::too_many_arguments)] // parâmetros de kernel (q, k, v, s, d, scale, causal)
    pub fn flash_attention(
        &self,
        q: &[f32],
        k: &[f32],
        v: &[f32],
        s: usize,
        d: usize,
        scale: f32,
        causal: bool,
    ) -> Result<Vec<f32>, GpuError> {
        let (qb, kb, vb) = (self.upload(q), self.upload(k), self.upload(v));
        let out = self.flash_attention_into(&qb, &kb, &vb, s, d, scale, causal)?;
        self.read(&out, s * d)
    }

    /// PAGED FLASH-ATTENTION (AEP-20, vLLM): attention sobre uma cache K/V **paginada**. `kc`/`vc`
    /// são as caches físicas (`num_blocks·block_size·d`), e `block_table[lb]` = bloco físico do bloco
    /// lógico `lb`. Com a tabela identidade e a cache densa, o resultado coincide com o `flash_attention`
    /// contíguo (provado por teste). Devolve `O` (s×d) lido de volta. `d` (head_dim) ≤ 128.
    #[allow(clippy::too_many_arguments)] // parâmetros de kernel (q, kc, vc, block_table, s, d, …)
    pub fn flash_attention_paged(
        &self,
        q: &[f32],
        kc: &[f32],
        vc: &[f32],
        block_table: &[u32],
        s: usize,
        d: usize,
        block_size: usize,
        scale: f32,
        causal: bool,
    ) -> Result<Vec<f32>, GpuError> {
        limit(d <= 128, || format!("flash_attention_paged: head_dim {d} exceeds the kernel cap of 128 (acc array<f32,128>)"))?;
        // auditoria M5: mesmas regras do CUDA (ids de bloco dentro da cache, tabela completa).
        let bt_i32: Vec<i32> = block_table.iter().map(|&x| i32::try_from(x).unwrap_or(-1)).collect();
        shape(crate::shape::paged_attention(
            "flash_attention_paged", q.len(), kc.len(), vc.len(), &bt_i32, s, d, block_size,
        ))?;
        let dev = &self.device;
        let qb = self.upload(q);
        // K e V partilham um buffer (limite de 4 storage buffers/stage): [K..., V...].
        let mut kv = Vec::with_capacity(kc.len() + vc.len());
        kv.extend_from_slice(kc);
        kv.extend_from_slice(vc);
        let kvb = self.upload(&kv);
        let btb = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("block_table"),
            contents: bytemuck::cast_slice(block_table),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("flash_paged_out"),
            size: (s * d * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = AttnDimsPaged {
            s: s as u32,
            d: d as u32,
            scale,
            causal: u32::from(causal),
            bs: block_size as u32,
            kvlen: kc.len() as u32,
            _p1: 0,
            _p2: 0,
        };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("attn_dims_paged"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.flash_paged_pipe.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("flash-paged-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: qb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: kvb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: btb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("flash-paged-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.flash_paged_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((s as u32).div_ceil(64), 1, 1);
        }
        self.queue.submit(Some(enc.finish()));
        self.read(&out, s * d)
    }

    /// FLASH-ATTENTION **BACKWARD** (AEP-20): dado q/k/v, a saída `o` do forward e o gradiente `dout`
    /// (todos s×d), devolve `(dQ, dK, dV)` por recomputação (sem materializar S×S). 3 passes
    /// deterministas. Entradas empacotadas num buffer (q|k|v|o|dout) e saídas dk|dv noutro p/ caber
    /// no limite de 4 storage/stage do downlevel wgpu. `d` (head_dim) ≤ 128. == backward CPU (testado).
    #[allow(clippy::too_many_arguments)]
    pub fn flash_attention_backward(
        &self,
        q: &[f32],
        k: &[f32],
        v: &[f32],
        o: &[f32],
        dout: &[f32],
        s: usize,
        d: usize,
        scale: f32,
        causal: bool,
    ) -> Result<crate::AttnGrads, GpuError> {
        limit(d <= 128, || format!("flash_attention_backward: head_dim {d} exceeds the kernel cap of 128"))?;
        shape(crate::shape::attention(
            "flash_attention_backward",
            &[("q", q.len()), ("k", k.len()), ("v", v.len()), ("o", o.len()), ("dout", dout.len())],
            s,
            d,
        ))?;
        let dev = &self.device;
        // Empacota entradas: [q | k | v | o | dout].
        let mut inb = Vec::with_capacity(5 * s * d);
        for buf in [q, k, v, o, dout] {
            inb.extend_from_slice(buf);
        }
        let inbuf = self.upload(&inb);
        let mk = |label: &str, len: usize| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (len * std::mem::size_of::<f32>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        };
        let stats = mk("attn_bwd_stats", 2 * s);
        let dq = mk("attn_bwd_dq", s * d);
        let dkv = mk("attn_bwd_dkv", 2 * s * d);
        let dims = AttnDims { s: s as u32, d: d as u32, scale, causal: u32::from(causal) };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("attn_bwd_dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        // helper: corre um pass com os bindings dados.
        let run = |pipe: &wgpu::ComputePipeline, entries: &[wgpu::BindGroupEntry]| {
            let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("attn_bwd_binds"),
                layout: &pipe.get_bind_group_layout(0),
                entries,
            });
            let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("attn_bwd_pass"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups((s as u32).div_ceil(64), 1, 1);
            }
            self.queue.submit(Some(enc.finish()));
        };
        // (1) stats: inb, stats(rw), dims.
        run(&self.attn_bwd_stats_pipe, &[
            wgpu::BindGroupEntry { binding: 0, resource: inbuf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: stats.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: buf_dims.as_entire_binding() },
        ]);
        // (2) dQ: inb, stats(r), dq(rw), dims.
        run(&self.attn_bwd_dq_pipe, &[
            wgpu::BindGroupEntry { binding: 0, resource: inbuf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: stats.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: dq.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: buf_dims.as_entire_binding() },
        ]);
        // (3) dK,dV: inb, stats(r), dkv(rw), dims.
        run(&self.attn_bwd_dkv_pipe, &[
            wgpu::BindGroupEntry { binding: 0, resource: inbuf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: stats.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: dkv.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: buf_dims.as_entire_binding() },
        ]);
        let gq = self.read(&dq, s * d)?;
        let kv = self.read(&dkv, 2 * s * d)?;
        let gk = kv[..s * d].to_vec();
        let gv = kv[s * d..].to_vec();
        Ok((gq, gk, gv))
    }

    /// SOFTMAX + CROSS-ENTROPY FUNDIDO (AEP-20): dado `logits` (rows×vocab) e `targets` (rows, índice
    /// da classe correta por linha), devolve `(loss_por_linha, grad)` onde `grad = softmax − onehot`
    /// (rows×vocab) — num único kernel, sem materializar as probabilidades. É a *head* do treino LLM.
    pub fn softmax_cross_entropy(
        &self,
        logits: &[f32],
        targets: &[usize],
        rows: usize,
        vocab: usize,
    ) -> Result<(Vec<f32>, Vec<f32>), GpuError> {
        // Um alvo fora de `[0, vocab)` lia fora dos limites no kernel (clamp/lixo em wgpu) e produzia
        // uma loss/grad sem sentido em SILÊNCIO (painel Hugunin). Valida-se no host antes do dispatch.
        // + auditoria M5: `logits.len() == rows*vocab` e um alvo por linha.
        shape(crate::shape::cross_entropy("softmax_cross_entropy", logits.len(), targets, rows, vocab))?;
        let dev = &self.device;
        let lb = self.upload(logits);
        let tf: Vec<f32> = targets.iter().map(|&t| t as f32).collect();
        let tb = self.upload(&tf);
        let grad = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ce_grad"),
            size: (rows * vocab * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let loss = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ce_loss"),
            size: (rows * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = Dims { m: rows as u32, n: vocab as u32, k: 0, _pad: 0 };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.sm_ce_pipe.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ce-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: lb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: tb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: grad.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: loss.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ce-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.sm_ce_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((rows as u32).div_ceil(64), 1, 1);
        }
        self.queue.submit(Some(enc.finish()));
        Ok((self.read(&loss, rows)?, self.read(&grad, rows * vocab)?))
    }

    /// GEMM INT8 QUANTIZADO (AEP-20): `out_f32 = (a_i8 (m×k) @ b_i8 (k×n)) · scale`, acumulação i32
    /// exacta + dequantização. Inferência quantizada. (Packing 4×int8/u32 = fatia de perf seguinte no wgpu.)
    pub fn int8_gemm(&self, a: &[i8], b: &[i8], m: usize, n: usize, k: usize, scale: f32) -> Result<Vec<f32>, GpuError> {
        shape(crate::shape::gemm("int8_gemm", a.len(), b.len(), m, n, k))?; // auditoria M5
        limit(k <= INT8_GEMM_MAX_K, || format!("int8_gemm: k {k} exceeds {INT8_GEMM_MAX_K} (i32 accumulator would overflow)"))?;
        let dev = &self.device;
        let a32: Vec<i32> = a.iter().map(|&x| i32::from(x)).collect();
        let b32: Vec<i32> = b.iter().map(|&x| i32::from(x)).collect();
        let ab = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("a_i8"),
            contents: bytemuck::cast_slice(&a32),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let bb = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("b_i8"),
            contents: bytemuck::cast_slice(&b32),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("int8_out"),
            size: (m * n * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = Dims { m: m as u32, n: n as u32, k: k as u32, _pad: scale.to_bits() };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.int8_gemm_pipe.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("int8-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ab.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: bb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("int8-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.int8_gemm_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((n as u32).div_ceil(8), (m as u32).div_ceil(8), 1);
        }
        self.queue.submit(Some(enc.finish()));
        self.read(&out, m * n)
    }

    /// Multiplica uma **cadeia** de matrizes `A0 @ A1 @ … @ An` mantendo os intermédios
    /// RESIDENTES na GPU (só lê o resultado final). Cada matriz é `(dados row-major,
    /// linhas, colunas)`; as dimensões têm de encadear (`cols[i] == rows[i+1]`), o que o
    /// chamador valida. É o ganho da residência: um único round-trip para toda a cadeia.
    pub fn matmul_chain(&self, mats: &[(&[f32], usize, usize)]) -> Result<Vec<f32>, GpuError> {
        let Some(first) = mats.first() else {
            return Err(GpuError::Shape("matmul_chain requires at least one matrix".into()));
        };
        shape(crate::shape::tensor("matmul_chain", first.0.len(), first.1, first.2))?;
        let mut acc = self.upload(first.0);
        let m = mats[0].1; // linhas do resultado (constantes ao longo da cadeia)
        let mut k = mats[0].2; // dimensão interna corrente (= colunas da matriz anterior)
        for &(data, _r, c) in &mats[1..] {
            let b = self.upload(data);
            acc = self.matmul_into(&acc, &b, m, c, k)?; // (m×k) @ (k×c) = m×c, fica na GPU (formas validadas)
            k = c;
        }
        self.read(&acc, m * k)
    }

    /// Lê `len` floats de um buffer residente de volta para o CPU.
    pub fn read(&self, buf: &wgpu::Buffer, len: usize) -> Result<Vec<f32>, GpuError> {
        let dev = &self.device;
        let staging = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("staging"),
            size: (len * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_buffer_to_buffer(buf, 0, &staging, 0, staging.size());
        self.queue.submit(Some(enc.finish()));
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        dev.poll(wgpu::Maintain::Wait);
        // Antes: `rx.recv().ok()` ignorava a falha do mapeamento e o `get_mapped_range` seguinte
        // fazia `panic!` num buffer não mapeado. Agora é um `Err` (e um erro de validação anterior
        // desta operação — ex.: a cópia — também, via `check`).
        let mapped = rx.recv();
        self.check()?;
        match mapped {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                return Err(self.poison.record(GpuError::Backend {
                    backend: "wgpu",
                    msg: format!("reading a buffer back failed: {e}"),
                    fatal: false,
                }))
            }
            Err(_) => {
                return Err(GpuError::Backend {
                    backend: "wgpu",
                    msg: "reading a buffer back failed: the map callback never ran".into(),
                    fatal: false,
                })
            }
        }
        let data = slice.get_mapped_range();
        let out: Vec<f32> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging.unmap();
        Ok(out)
    }

    /// Cria um **tensor residente** `rows×cols` na GPU a partir de dados do CPU.
    pub fn tensor(&self, data: &[f32], rows: usize, cols: usize) -> Result<DeviceTensor<'_>, GpuError> {
        shape(crate::shape::tensor("WgpuDevice::tensor", data.len(), rows, cols))?;
        let buffer = self.upload(data);
        self.check()?;
        Ok(DeviceTensor {
            dev: self,
            buffer,
            rows,
            cols,
        })
    }

    /// Despacho genérico: `inputs` nos bindings `0..k`, a saída (`out_len` floats) em `k`
    /// e o uniform `dims` em `k+1`. Devolve o buffer de saída, RESIDENTE na GPU.
    fn dispatch(
        &self,
        pipe: &wgpu::ComputePipeline,
        inputs: &[&wgpu::Buffer],
        out_len: usize,
        dims: Dims,
        gx: u32,
        gy: u32,
    ) -> wgpu::Buffer {
        let dev = &self.device;
        let out = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("out"),
            size: (out_len * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut entries: Vec<wgpu::BindGroupEntry> = inputs
            .iter()
            .enumerate()
            .map(|(i, b)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: b.as_entire_binding(),
            })
            .collect();
        entries.push(wgpu::BindGroupEntry {
            binding: inputs.len() as u32,
            resource: out.as_entire_binding(),
        });
        entries.push(wgpu::BindGroupEntry {
            binding: inputs.len() as u32 + 1,
            resource: buf_dims.as_entire_binding(),
        });
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("binds"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(gx, gy, 1);
        }
        self.queue.submit(Some(enc.finish()));
        out
    }
}

/// Um tensor que vive na GPU. As operações (`matmul`) produzem novos tensores
/// **residentes** — só se volta ao CPU com `to_vec()`. É a base composável para o
/// autograd device-aware (fase 1): um `Var` poderá guardar um `DeviceTensor` e manter
/// o forward/backward no device, sem cópias por operação.
pub struct DeviceTensor<'d> {
    dev: &'d WgpuDevice,
    buffer: wgpu::Buffer,
    pub rows: usize,
    pub cols: usize,
}

impl<'d> DeviceTensor<'d> {
    /// `self` (rows×cols) @ `other` (cols×other.cols) → novo tensor residente rows×other.cols.
    pub fn matmul(&self, other: &DeviceTensor<'d>) -> Result<DeviceTensor<'d>, GpuError> {
        if self.cols != other.rows {
            return Err(GpuError::Shape(format!(
                "DeviceTensor::matmul: inner dimensions differ ({}×{} @ {}×{})",
                self.rows, self.cols, other.rows, other.cols
            )));
        }
        let out = self.dev.matmul_into(
            &self.buffer,
            &other.buffer,
            self.rows,
            other.cols,
            self.cols,
        )?;
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: other.cols,
        })
    }

    /// Soma elemento-a-elemento (mesma forma) → novo tensor residente.
    pub fn add(&self, other: &DeviceTensor<'d>) -> Result<DeviceTensor<'d>, GpuError> {
        shape(crate::shape::elementwise("DeviceTensor::add", self.rows * self.cols, other.rows * other.cols))?; // auditoria M5
        let n = self.rows * self.cols;
        let dims = Dims {
            m: n as u32,
            n: 0,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.add_pipe,
            &[&self.buffer, &other.buffer],
            n,
            dims,
            (n as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// ReLU elemento-a-elemento → novo tensor residente.
    pub fn relu(&self) -> Result<DeviceTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        let dims = Dims {
            m: n as u32,
            n: 0,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.relu_pipe,
            &[&self.buffer],
            n,
            dims,
            (n as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// GELU elemento-a-elemento (aprox. tanh) → novo tensor residente.
    pub fn gelu(&self) -> Result<DeviceTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        let dims = Dims {
            m: n as u32,
            n: 0,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.gelu_pipe,
            &[&self.buffer],
            n,
            dims,
            (n as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// SOFTMAX + CROSS-ENTROPY FUNDIDO **RESIDENTE** (AEP-20): `self` são os logits (rows×vocab) já
    /// na GPU. Devolve `(loss_por_linha no host, grad = softmax − onehot RESIDENTE)`. É a *head* do
    /// treino mantida no device — os logits nunca descem ao host, e o gradiente fica residente para
    /// alimentar o backward sem round-trip. Fecha a última fronteira host↔device do ciclo de treino.
    pub fn softmax_cross_entropy(&self, targets: &[usize]) -> Result<(Vec<f32>, DeviceTensor<'d>), GpuError> {
        let (rows, vocab) = (self.rows, self.cols);
        // Valida o alvo ANTES do dispatch — esta é a variante RESIDENTE que o loop de treino usa; sem
        // o check, um alvo ≥ vocab lia fora dos limites no kernel (lixo em silêncio) (painel Hugunin,
        // re-review v0.33.0 — a free-fn já validava, esta faltava).
        shape(crate::shape::cross_entropy(
            "DeviceTensor::softmax_cross_entropy",
            rows * vocab,
            targets,
            rows,
            vocab,
        ))?; // + auditoria M5: um alvo por linha
        let dev = &self.dev.device;
        let tf: Vec<f32> = targets.iter().map(|&t| t as f32).collect();
        let tb = self.dev.upload(&tf);
        let grad = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ce_grad_res"),
            size: (rows * vocab * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let loss = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ce_loss_res"),
            size: (rows * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dims = Dims { m: rows as u32, n: vocab as u32, k: 0, _pad: 0 };
        let buf_dims = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dims"),
            contents: bytemuck::bytes_of(&dims),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.dev.sm_ce_pipe.get_bind_group_layout(0);
        let bind = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ce-res-binds"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: tb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: grad.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: loss.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: buf_dims.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ce-res-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.dev.sm_ce_pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((rows as u32).div_ceil(64), 1, 1);
        }
        self.dev.queue.submit(Some(enc.finish()));
        let loss_host = self.dev.read(&loss, rows)?;
        Ok((loss_host, DeviceTensor { dev: self.dev, buffer: grad, rows, cols: vocab }))
    }

    /// Backward do ReLU: `self` (= gradiente) `· (x>0)` → residente. `x` é a entrada.
    pub fn relu_grad(&self, x: &DeviceTensor<'d>) -> Result<DeviceTensor<'d>, GpuError> {
        self.elementwise_grad(&self.dev.relu_bwd_pipe, x)
    }

    /// Backward do GELU: `self` (= gradiente) `· gelu'(x)` → residente. `x` é a entrada.
    pub fn gelu_grad(&self, x: &DeviceTensor<'d>) -> Result<DeviceTensor<'d>, GpuError> {
        self.elementwise_grad(&self.dev.gelu_bwd_pipe, x)
    }

    /// Backward do softmax por linha: `self` (= gradiente) e `p` (= saída do softmax) →
    /// `out_j = p_j·(g_j − Σ_k g_k p_k)` residente.
    pub fn softmax_grad(&self, p: &DeviceTensor<'d>) -> Result<DeviceTensor<'d>, GpuError> {
        shape(crate::shape::elementwise("DeviceTensor::softmax_grad", self.rows * self.cols, p.rows * p.cols))?; // auditoria M5
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.sm_bwd_pipe,
            &[&self.buffer, &p.buffer],
            self.rows * self.cols,
            dims,
            (self.rows as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Produto elemento-a-elemento (Hadamard) `self · other` (mesma forma) → residente.
    pub fn mul(&self, other: &DeviceTensor<'d>) -> Result<DeviceTensor<'d>, GpuError> {
        shape(crate::shape::elementwise("DeviceTensor::mul", self.rows * self.cols, other.rows * other.cols))?; // auditoria M5
        let n = self.rows * self.cols;
        let dims = Dims {
            m: n as u32,
            n: 0,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.mul_pipe,
            &[&self.buffer, &other.buffer],
            n,
            dims,
            (n as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// `x̂` por linha (normalizado, eps configurável) → residente. `self` é a entrada `x`.
    pub fn ln_xhat(&self, eps: f32) -> Result<DeviceTensor<'d>, GpuError> {
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: eps.to_bits(),
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.ln_xhat_pipe,
            &[&self.buffer],
            self.rows * self.cols,
            dims,
            (self.rows as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Backward (dx) do LayerNorm por linha. `self` = gradiente `g`; `x` = entrada;
    /// `gamma` = escala `[cols]`; `eps` configurável → `dx` residente.
    pub fn ln_grad_x(&self, x: &DeviceTensor<'d>, gamma: &[f32], eps: f32) -> Result<DeviceTensor<'d>, GpuError> {
        shape(crate::shape::elementwise("ln_grad_x (gamma)", self.cols, gamma.len()))?; // auditoria M5
        shape(crate::shape::elementwise("ln_grad_x (x)", self.rows * self.cols, x.rows * x.cols))?;
        let gbuf = self.dev.upload(gamma);
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: eps.to_bits(),
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.ln_bwd_dx_pipe,
            &[&self.buffer, &x.buffer, &gbuf],
            self.rows * self.cols,
            dims,
            (self.rows as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Cópia residente do buffer (buffer-to-buffer na GPU, sem passar pelo CPU). Útil para
    /// dar o mesmo gradiente a dois pais (ex.: backward do `add`).
    pub fn copy(&self) -> Result<DeviceTensor<'d>, GpuError> {
        let bytes = (self.rows * self.cols * std::mem::size_of::<f32>()) as u64;
        let out = self.dev.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = self
            .dev
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_buffer_to_buffer(&self.buffer, 0, &out, 0, bytes);
        self.dev.queue.submit(Some(enc.finish()));
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Backward elementwise de 2 entradas (gradiente `self`, entrada `x`) → residente.
    fn elementwise_grad(
        &self,
        pipe: &wgpu::ComputePipeline,
        x: &DeviceTensor<'d>,
    ) -> Result<DeviceTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        shape(crate::shape::elementwise("DeviceTensor (elementwise)", self.rows * self.cols, x.rows * x.cols))?; // auditoria M5
        let dims = Dims {
            m: n as u32,
            n: 0,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            pipe,
            &[&self.buffer, &x.buffer],
            n,
            dims,
            (n as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// LayerNorm AFIM por linha: `y = gamma·x̂ + beta` (`x̂` normalizado, eps configurável).
    /// `gamma`/`beta` são `[cols]`. Tudo num shader → resultado residente.
    pub fn layernorm_affine(&self, gamma: &[f32], beta: &[f32], eps: f32) -> Result<DeviceTensor<'d>, GpuError> {
        shape(crate::shape::elementwise("layernorm_affine (gamma)", self.cols, gamma.len()))?; // auditoria M5
        shape(crate::shape::elementwise("layernorm_affine (beta)", self.cols, beta.len()))?;
        let gbuf = self.dev.upload(gamma);
        let bbuf = self.dev.upload(beta);
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: eps.to_bits(), // eps via bitcast no shader
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.ln_aff_pipe,
            &[&self.buffer, &gbuf, &bbuf],
            self.rows * self.cols,
            dims,
            (self.rows as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Transposta (`rows×cols` → `cols×rows`) → novo tensor residente.
    pub fn transpose(&self) -> Result<DeviceTensor<'d>, GpuError> {
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.tr_pipe,
            &[&self.buffer],
            self.rows * self.cols,
            dims,
            (self.cols as u32).div_ceil(8),
            (self.rows as u32).div_ceil(8),
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.cols,
            cols: self.rows,
        })
    }

    /// Softmax por linha → novo tensor residente (mesma forma).
    pub fn softmax(&self) -> Result<DeviceTensor<'d>, GpuError> {
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.sm_pipe,
            &[&self.buffer],
            self.rows * self.cols,
            dims,
            (self.rows as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// LayerNorm por linha (média 0 / variância 1, eps fixo; sem gamma/beta) → residente.
    pub fn layernorm(&self) -> Result<DeviceTensor<'d>, GpuError> {
        let dims = Dims {
            m: self.rows as u32,
            n: self.cols as u32,
            k: 0,
            _pad: 0,
        };
        let out = self.dev.dispatch(
            &self.dev.ln_pipe,
            &[&self.buffer],
            self.rows * self.cols,
            dims,
            (self.rows as u32).div_ceil(64),
            1,
        );
        self.dev.check()?;
        Ok(DeviceTensor {
            dev: self.dev,
            buffer: out,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Traz os valores de volta para o CPU (row-major).
    pub fn to_vec(&self) -> Result<Vec<f32>, GpuError> {
        self.dev.read(&self.buffer, self.rows * self.cols)
    }
}

impl Device for WgpuDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn add(&self, a: &[f32], b: &[f32]) -> Result<Vec<f32>, GpuError> {
        // `add` não é o caminho quente; fica no CPU (correto e simples).
        shape(crate::shape::elementwise("add", a.len(), b.len()))?;
        Ok(a.iter().zip(b).map(|(x, y)| x + y).collect())
    }

    fn matmul(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        // one-shot = upload + matmul residente + download (reutiliza os primitivos).
        let ba = self.upload(a);
        let bb = self.upload(b);
        let out = self.matmul_into(&ba, &bb, m, n, k)?;
        self.read(&out, m * n)
    }

    fn is_poisoned(&self) -> bool {
        self.poison.is_poisoned()
    }
}

/// Nº de `f32` de um buffer (para validar as formas das APIs que recebem buffers residentes).
fn buf_len(b: &wgpu::Buffer) -> usize {
    (b.size() as usize) / std::mem::size_of::<f32>()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regressão (auditoria de segurança): um erro de validação do wgpu (aqui, um buffer acima do
    /// limite do device) chegava ao handler por omissão, que faz `panic!`. Agora é capturado e
    /// devolvido como `Err` pela próxima verificação — e não envenena o device.
    #[test]
    fn erro_de_validacao_do_wgpu_e_err_nao_panico() {
        let Some(gpu) = WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let _big = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("demasiado-grande"),
            size: u64::MAX / 4,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let e = gpu.check().unwrap_err();
        assert!(matches!(e, GpuError::Backend { backend: "wgpu", fatal: false, .. }), "{e}");
        assert!(!gpu.is_poisoned());
        assert_eq!(gpu.matmul(&[1.0, 2.0, 3.0, 4.0], &[5.0, 6.0, 7.0, 8.0], 2, 2, 2).unwrap(), vec![19.0, 22.0, 43.0, 50.0]);
    }
}
