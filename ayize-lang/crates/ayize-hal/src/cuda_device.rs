//! Backend **CUDA** (NVIDIA) via FFI direto à *driver API* (`libcuda`) + **NVRTC**
//! (`libnvrtc`) — **zero dependências de terceiros** (fiel ao pilar da Ayize). Os kernels
//! são escritos em CUDA C e compilados para PTX **em runtime** com o NVRTC (o mesmo padrão
//! do backend wgpu, que compila WGSL na inicialização), depois carregados via `cuModuleLoadData`.
//!
//! É a contraparte do `WgpuDevice` para NVIDIA: implementa a trait `Device` (matmul/add). O
//! contexto é o *primary context* do device, tornado corrente na thread chamadora a cada
//! operação (`cuCtxSetCurrent`) — o que torna o device partilhável num singleton global.
//!
//! **Erros como valores**: toda a operação pública devolve `Result<_, GpuError>`. Formas e limites
//! são validados no host antes de qualquer FFI (`Shape`/`Limit`); cada `CUresult` passa por
//! `CudaDevice::ck` (`Driver`). Depois de um erro *sticky* do driver (ex.: `ILLEGAL_ADDRESS`), o
//! contexto CUDA é inutilizável: o device fica ENVENENADO e todas as chamadas seguintes — incluindo
//! `to_vec()` de tensores residentes, cujo conteúdo se perdeu — falham com `GpuError::Poisoned`
//! (citando a causa original) sem voltar a tocar no driver. Recuperar exige reiniciar o processo.
//! Ver `crate::error`.

#![allow(non_camel_case_types)]

use crate::error::{limit, shape, GpuError, Poison};
use crate::Device;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::ptr;

/// Limite de `k` para o GEMM int8: o acumulador do kernel é `i32` e cada termo é o produto de dois
/// int8 em `[-128, 127]`, cujo MÁXIMO em magnitude é `(-128)·(-128) = 128² = 16384` (NÃO 127²). Logo
/// `k·16384` transborda `i32::MAX = 2³¹−1` a partir de `k = 131072` (`131072·16384 = 2³¹`). O maior
/// `k` seguro é `131071` (`131071·16384 = 2_147_467_264 < 2³¹`). Acima disto falha-se LIMPO em vez de
/// devolver um f32 lixo num input adversarial todo-`-128` (painel Hugunin, re-review v0.33.0).
const INT8_GEMM_MAX_K: usize = 131_071;

// ── Tipos opacos da driver API ────────────────────────────────────────────────
type CUresult = c_int;
type CUdevice = c_int;
type CUcontext = *mut c_void;
type CUmodule = *mut c_void;
type CUfunction = *mut c_void;
type CUdeviceptr = u64;
type CUstream = *mut c_void;
type nvrtcProgram = *mut c_void;
type nvrtcResult = c_int;

extern "C" {
    fn cuInit(flags: c_uint) -> CUresult;
    fn cuDeviceGet(device: *mut CUdevice, ordinal: c_int) -> CUresult;
    fn cuDeviceGetName(name: *mut c_char, len: c_int, dev: CUdevice) -> CUresult;
    fn cuDevicePrimaryCtxRetain(pctx: *mut CUcontext, dev: CUdevice) -> CUresult;
    fn cuCtxSetCurrent(ctx: CUcontext) -> CUresult;
    fn cuModuleLoadData(module: *mut CUmodule, image: *const c_void) -> CUresult;
    fn cuModuleGetFunction(
        func: *mut CUfunction,
        module: CUmodule,
        name: *const c_char,
    ) -> CUresult;
    fn cuMemAlloc_v2(dptr: *mut CUdeviceptr, bytesize: usize) -> CUresult;
    fn cuMemFree_v2(dptr: CUdeviceptr) -> CUresult;
    fn cuMemcpyHtoD_v2(dst: CUdeviceptr, src: *const c_void, n: usize) -> CUresult;
    fn cuMemcpyDtoH_v2(dst: *mut c_void, src: CUdeviceptr, n: usize) -> CUresult;
    fn cuMemcpyDtoD_v2(dst: CUdeviceptr, src: CUdeviceptr, n: usize) -> CUresult;
    #[allow(clippy::too_many_arguments)]
    fn cuLaunchKernel(
        f: CUfunction,
        gx: c_uint,
        gy: c_uint,
        gz: c_uint,
        bx: c_uint,
        by: c_uint,
        bz: c_uint,
        shmem: c_uint,
        stream: CUstream,
        params: *mut *mut c_void,
        extra: *mut *mut c_void,
    ) -> CUresult;
    fn cuCtxSynchronize() -> CUresult;
}

extern "C" {
    fn nvrtcCreateProgram(
        prog: *mut nvrtcProgram,
        src: *const c_char,
        name: *const c_char,
        num_headers: c_int,
        headers: *const *const c_char,
        include_names: *const *const c_char,
    ) -> nvrtcResult;
    fn nvrtcCompileProgram(
        prog: nvrtcProgram,
        num_options: c_int,
        options: *const *const c_char,
    ) -> nvrtcResult;
    fn nvrtcGetPTXSize(prog: nvrtcProgram, size: *mut usize) -> nvrtcResult;
    fn nvrtcGetPTX(prog: nvrtcProgram, ptx: *mut c_char) -> nvrtcResult;
    fn nvrtcGetProgramLogSize(prog: nvrtcProgram, size: *mut usize) -> nvrtcResult;
    fn nvrtcGetProgramLog(prog: nvrtcProgram, log: *mut c_char) -> nvrtcResult;
    fn nvrtcDestroyProgram(prog: *mut nvrtcProgram) -> nvrtcResult;
}

/// Kernels CUDA C — compilados para PTX em runtime pelo NVRTC. `extern "C"` para os nomes
/// não serem *mangled* (assim `cuModuleGetFunction` encontra-os por nome).
const KERNELS: &str = r#"
#include <cuda_fp16.h>
#include <cuda_bf16.h>
extern "C" __global__ void matmul(const float* a, const float* b, float* out, int m, int n, int k) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        float acc = 0.0f;
        for (int p = 0; p < k; p++) acc += a[row * k + p] * b[p * n + col];
        out[row * n + col] = acc;
    }
}
// GEMM de PRECISÃO MISTA f16 (AEP-0024): cada entrada é arredondada a half (`__float2half`) antes do
// produto, com acumulação em f32 — a semântica padrão de treino/inferência mixed-precision. Entrada/
// saída f32 (a poupança de largura de banda por armazenamento f16 é fatia seguinte; aqui valida-se a
// PRECISÃO f16). NVRTC traz `cuda_fp16.h`.
extern "C" __global__ void matmul_f16(const float* a, const float* b, float* out, int m, int n, int k) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        float acc = 0.0f;
        for (int p = 0; p < k; p++) {
            acc += __half2float(__float2half(a[row * k + p])) * __half2float(__float2half(b[p * n + col]));
        }
        out[row * n + col] = acc;
    }
}
// GEMM de PRECISÃO MISTA bf16 (AEP-0024): igual ao f16 mas com bfloat16 (8 expoente, 7 mantissa —
// mesma gama do f32, menos precisão). Acumulação f32. Requer sm_80+ (Ada sm_89 ✓).
extern "C" __global__ void matmul_bf16(const float* a, const float* b, float* out, int m, int n, int k) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        float acc = 0.0f;
        for (int p = 0; p < k; p++) {
            acc += __bfloat162float(__float2bfloat16(a[row * k + p])) * __bfloat162float(__float2bfloat16(b[p * n + col]));
        }
        out[row * n + col] = acc;
    }
}
extern "C" __global__ void vadd(const float* a, const float* b, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) out[i] = a[i] + b[i];
}
// BATCHED MATMUL (AEP-20, n-d): out[bi] = a[bi] @ b[bi] para cada batch bi (blockIdx.z). Leva o
// bmm n-d ao acelerador (antes era loop no host). 1 thread/elemento de saída, acumulação sequencial.
extern "C" __global__ void bmm(const float* a, const float* b, float* out, int batch, int m, int n, int k) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    int bi = blockIdx.z;
    if (bi < batch && row < m && col < n) {
        const float* A = a + (long)bi * m * k;
        const float* B = b + (long)bi * k * n;
        float acc = 0.0f;
        for (int p = 0; p < k; p++) acc += A[row * k + p] * B[p * n + col];
        out[(long)bi * m * n + row * n + col] = acc;
    }
}
// FUNDIDO (AEP-20): out = act(a@b + bias). act: 0=none, 1=relu, 2=gelu (tanh-approx).
extern "C" __global__ void matmul_bias_act(const float* a, const float* b, const float* bias, float* out, int m, int n, int k, int act) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        float acc = 0.0f;
        for (int p = 0; p < k; p++) acc += a[row * k + p] * b[p * n + col];
        acc += bias[col];
        if (act == 1) acc = fmaxf(acc, 0.0f);
        else if (act == 2) { float inner = 0.7978846f * (acc + 0.044715f * acc * acc * acc); acc = 0.5f * acc * (1.0f + tanhf(inner)); }
        out[row * n + col] = acc;
    }
}
// FLASH-ATTENTION (AEP-20): O = softmax(Q·Kᵀ·scale)·V, softmax online, 1 thread/query, head_dim<=128.
extern "C" __global__ void flash_attn(const float* q, const float* k, const float* v, float* out, int s, int d, float scale, int causal) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= s) return;
    float acc[128];
    for (int t = 0; t < d; t++) acc[t] = 0.0f;
    float m = -3.0e38f, l = 0.0f;
    int last = causal ? (i + 1) : s;
    for (int j = 0; j < last; j++) {
        float sc = 0.0f;
        for (int t = 0; t < d; t++) sc += q[i * d + t] * k[j * d + t];
        sc *= scale;
        float mn = fmaxf(m, sc);
        float corr = expf(m - mn);
        float p = expf(sc - mn);
        l = l * corr + p;
        for (int t = 0; t < d; t++) acc[t] = acc[t] * corr + p * v[j * d + t];
        m = mn;
    }
    for (int t = 0; t < d; t++) out[i * d + t] = acc[t] / l;
}
// PAGED FLASH-ATTENTION (AEP-20, vLLM): como flash_attn mas K/V vivem numa cache PAGINADA
// (blocos físicos não-contíguos). bt[lb] = bloco físico do bloco lógico lb; chave/valor da
// posição j está em kc/vc[(bt[j/bs]*bs + j%bs)*d]. 1 thread/query, head_dim<=128.
extern "C" __global__ void flash_attn_paged(const float* q, const float* kc, const float* vc, const int* bt, float* out, int s, int d, int bs, float scale, int causal) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= s) return;
    float acc[128];
    for (int t = 0; t < d; t++) acc[t] = 0.0f;
    float m = -3.0e38f, l = 0.0f;
    int last = causal ? (i + 1) : s;
    for (int j = 0; j < last; j++) {
        int slot = (bt[j / bs] * bs + (j % bs)) * d;
        const float* kj = kc + slot;
        const float* vj = vc + slot;
        float sc = 0.0f;
        for (int t = 0; t < d; t++) sc += q[i * d + t] * kj[t];
        sc *= scale;
        float mn = fmaxf(m, sc);
        float corr = expf(m - mn);
        float p = expf(sc - mn);
        l = l * corr + p;
        for (int t = 0; t < d; t++) acc[t] = acc[t] * corr + p * vj[t];
        m = mn;
    }
    for (int t = 0; t < d; t++) out[i * d + t] = acc[t] / l;
}
// FLASH-ATTENTION BACKWARD (AEP-20): dQ/dK/dV por RECOMPUTAÇÃO, sem materializar S×S. 3 kernels
// DETERMINISTAS (um thread por LINHA DE SAÍDA, acumulação sequencial, sem atomics). Usa as
// estatísticas por linha de query: L_i = logsumexp_j(scale·q_i·k_j) e D_i = dO_i·O_i (identidade
// D_i = Σ_j p_ij·(dO_i·v_j)). head_dim <= 128.
// (1) estatísticas: L[i], D[i]. 1 thread/query.
extern "C" __global__ void attn_bwd_stats(const float* q, const float* k, const float* o, const float* dout, float* L, float* D, int s, int d, float scale, int causal) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= s) return;
    int last = causal ? (i + 1) : s;
    float m = -3.0e38f;
    for (int j = 0; j < last; j++) { float sc = 0.0f; for (int t = 0; t < d; t++) sc += q[i*d+t]*k[j*d+t]; sc *= scale; m = fmaxf(m, sc); }
    float l = 0.0f;
    for (int j = 0; j < last; j++) { float sc = 0.0f; for (int t = 0; t < d; t++) sc += q[i*d+t]*k[j*d+t]; sc *= scale; l += expf(sc - m); }
    L[i] = m + logf(l);
    float dacc = 0.0f; for (int t = 0; t < d; t++) dacc += dout[i*d+t]*o[i*d+t];
    D[i] = dacc;
}
// (2) dQ: 1 thread/query i. dS_ij = p_ij·(dO_i·v_j − D_i); dQ_i = Σ_j scale·dS_ij·k_j.
extern "C" __global__ void attn_bwd_dq(const float* q, const float* k, const float* v, const float* dout, const float* L, const float* D, float* dq, int s, int d, float scale, int causal) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= s) return;
    int last = causal ? (i + 1) : s;
    float acc[128]; for (int t = 0; t < d; t++) acc[t] = 0.0f;
    for (int j = 0; j < last; j++) {
        float sc = 0.0f; for (int t = 0; t < d; t++) sc += q[i*d+t]*k[j*d+t]; sc *= scale;
        float p = expf(sc - L[i]);
        float dP = 0.0f; for (int t = 0; t < d; t++) dP += dout[i*d+t]*v[j*d+t];
        float dS = p * (dP - D[i]);
        for (int t = 0; t < d; t++) acc[t] += scale * dS * k[j*d+t];
    }
    for (int t = 0; t < d; t++) dq[i*d+t] = acc[t];
}
// (3) dK,dV: 1 thread/key j. dV_j = Σ_i p_ij·dO_i; dK_j = Σ_i scale·dS_ij·q_i. (causal: i >= j.)
extern "C" __global__ void attn_bwd_dkv(const float* q, const float* k, const float* v, const float* dout, const float* L, const float* D, float* dk, float* dv, int s, int d, float scale, int causal) {
    int j = blockIdx.x * blockDim.x + threadIdx.x;
    if (j >= s) return;
    float dka[128], dva[128]; for (int t = 0; t < d; t++) { dka[t] = 0.0f; dva[t] = 0.0f; }
    for (int i = 0; i < s; i++) {
        if (causal && j > i) continue;
        float sc = 0.0f; for (int t = 0; t < d; t++) sc += q[i*d+t]*k[j*d+t]; sc *= scale;
        float p = expf(sc - L[i]);
        for (int t = 0; t < d; t++) dva[t] += p * dout[i*d+t];
        float dP = 0.0f; for (int t = 0; t < d; t++) dP += dout[i*d+t]*v[j*d+t];
        float dS = p * (dP - D[i]);
        for (int t = 0; t < d; t++) dka[t] += scale * dS * q[i*d+t];
    }
    for (int t = 0; t < d; t++) { dk[j*d+t] = dka[t]; dv[j*d+t] = dva[t]; }
}
// SOFTMAX + CROSS-ENTROPY FUNDIDO (AEP-20): loss = -log(p[target]); grad = softmax - onehot. 1 thread/linha.
extern "C" __global__ void softmax_ce(const float* logits, const float* targets, float* grad, float* loss, int rows, int vocab) {
    int r = blockIdx.x * blockDim.x + threadIdx.x;
    if (r >= rows) return;
    int base = r * vocab;
    float mx = -3.0e38f;
    for (int c = 0; c < vocab; c++) mx = fmaxf(mx, logits[base + c]);
    float sum = 0.0f;
    for (int c = 0; c < vocab; c++) sum += expf(logits[base + c] - mx);
    int tgt = (int) targets[r];
    for (int c = 0; c < vocab; c++) { float p = expf(logits[base + c] - mx) / sum; grad[base + c] = p - ((c == tgt) ? 1.0f : 0.0f); }
    loss[r] = -logf(expf(logits[base + tgt] - mx) / sum);
}
// GEMM INT8 QUANTIZADO (AEP-20): out_f32 = (Σ a_i8·b_i8)·scale, acumulação i32. int8 num int* (um por slot).
extern "C" __global__ void int8_gemm(const int* a, const int* b, float* out, int m, int n, int k, float scale) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        int acc = 0;
        for (int p = 0; p < k; p++) acc += a[row * k + p] * b[p * n + col];
        out[row * n + col] = (float) acc * scale;
    }
}
// GEMM INT8 PACKED (AEP-20): 4×int8 empacotados por int32 (1/4 da largura de banda de memória).
// `a` é m×kp, `b` é n×kp (B já PACKED-transposta: as 4 chaves consecutivas de cada coluna num int32,
// mesma ordem de lane que A). kp = k/4. Os 4 int8 (com sinal) são desempacotados por aritmética
// (shift+extensão de sinal) e o produto escalar acumula em i32 — portável (NÃO usa a intrínseca
// `__dp4a`, que exige headers do device que o NVRTC não inclui; dp4a fica como otimização futura).
extern "C" __global__ void int8_gemm_packed(const int* a, const int* b, float* out, int m, int n, int kp, float scale) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        int acc = 0;
        for (int p = 0; p < kp; p++) {
            int av = a[row * kp + p];
            int bv = b[col * kp + p];
            for (int s = 0; s < 4; s++) {
                int sh = 24 - 8 * s;
                int a8 = (av << sh) >> 24; // extrai o byte s com extensão de sinal
                int b8 = (bv << sh) >> 24;
                acc += a8 * b8;
            }
        }
        out[row * n + col] = (float) acc * scale;
    }
}
extern "C" __global__ void relu(const float* a, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) out[i] = fmaxf(a[i], 0.0f);
}
extern "C" __global__ void gelu(const float* a, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) {
        float x = a[i];
        float inner = 0.7978846f * (x + 0.044715f * x * x * x);
        out[i] = 0.5f * x * (1.0f + tanhf(inner));
    }
}
extern "C" __global__ void transpose(const float* in, float* out, int m, int n) {
    int j = blockIdx.x * blockDim.x + threadIdx.x;
    int i = blockIdx.y * blockDim.y + threadIdx.y;
    if (i < m && j < n) out[j * m + i] = in[i * n + j];
}
extern "C" __global__ void softmax(const float* a, float* out, int rows, int cols) {
    int r = blockIdx.x * blockDim.x + threadIdx.x;
    if (r >= rows) return;
    int base = r * cols;
    float mx = a[base];
    for (int j = 1; j < cols; j++) mx = fmaxf(mx, a[base + j]);
    float s = 0.0f;
    for (int j = 0; j < cols; j++) { float e = expf(a[base + j] - mx); out[base + j] = e; s += e; }
    for (int j = 0; j < cols; j++) out[base + j] /= s;
}
extern "C" __global__ void layernorm_affine(const float* x, const float* gamma, const float* beta, float* out, int rows, int cols, float eps) {
    int r = blockIdx.x * blockDim.x + threadIdx.x;
    if (r >= rows) return;
    int base = r * cols; float nf = (float)cols;
    float mean = 0.0f;
    for (int j = 0; j < cols; j++) mean += x[base + j];
    mean /= nf;
    float v = 0.0f;
    for (int j = 0; j < cols; j++) { float d = x[base + j] - mean; v += d * d; }
    float rstd = rsqrtf(v / nf + eps);
    for (int j = 0; j < cols; j++) out[base + j] = (x[base + j] - mean) * rstd * gamma[j] + beta[j];
}
extern "C" __global__ void relu_bwd(const float* g, const float* x, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) out[i] = x[i] > 0.0f ? g[i] : 0.0f;
}
extern "C" __global__ void gelu_bwd(const float* g, const float* x, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) {
        float xx = x[i];
        float inner = 0.7978846f * (xx + 0.044715f * xx * xx * xx);
        float t = tanhf(inner);
        float dinner = 0.7978846f * (1.0f + 3.0f * 0.044715f * xx * xx);
        float d = 0.5f * (1.0f + t) + 0.5f * xx * (1.0f - t * t) * dinner;
        out[i] = g[i] * d;
    }
}
extern "C" __global__ void mul(const float* a, const float* b, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) out[i] = a[i] * b[i];
}
extern "C" __global__ void softmax_bwd(const float* g, const float* p, float* out, int rows, int cols) {
    int r = blockIdx.x * blockDim.x + threadIdx.x;
    if (r >= rows) return;
    int base = r * cols;
    float dot = 0.0f;
    for (int j = 0; j < cols; j++) dot += g[base + j] * p[base + j];
    for (int j = 0; j < cols; j++) out[base + j] = p[base + j] * (g[base + j] - dot);
}
extern "C" __global__ void ln_xhat(const float* x, float* out, int rows, int cols, float eps) {
    int r = blockIdx.x * blockDim.x + threadIdx.x;
    if (r >= rows) return;
    int base = r * cols; float nf = (float)cols;
    float mean = 0.0f;
    for (int j = 0; j < cols; j++) mean += x[base + j];
    mean /= nf;
    float v = 0.0f;
    for (int j = 0; j < cols; j++) { float d = x[base + j] - mean; v += d * d; }
    float rstd = rsqrtf(v / nf + eps);
    for (int j = 0; j < cols; j++) out[base + j] = (x[base + j] - mean) * rstd;
}
extern "C" __global__ void ln_bwd_dx(const float* g, const float* x, const float* gamma, float* out, int rows, int cols, float eps) {
    int r = blockIdx.x * blockDim.x + threadIdx.x;
    if (r >= rows) return;
    int base = r * cols; float nf = (float)cols;
    float mean = 0.0f;
    for (int j = 0; j < cols; j++) mean += x[base + j];
    mean /= nf;
    float v = 0.0f;
    for (int j = 0; j < cols; j++) { float d = x[base + j] - mean; v += d * d; }
    float rstd = rsqrtf(v / nf + eps);
    float m1 = 0.0f, m2 = 0.0f;
    for (int j = 0; j < cols; j++) {
        float xh = (x[base + j] - mean) * rstd;
        float dxh = g[base + j] * gamma[j];
        m1 += dxh; m2 += dxh * xh;
    }
    m1 /= nf; m2 /= nf;
    for (int j = 0; j < cols; j++) {
        float xh = (x[base + j] - mean) * rstd;
        float dxh = g[base + j] * gamma[j];
        out[base + j] = rstd * (dxh - m1 - xh * m2);
    }
}
"#;

/// Um device CUDA pronto a usar (contexto + módulo com os kernels carregados).
pub struct CudaDevice {
    name: String,
    ctx: CUcontext,
    #[allow(dead_code)] // mantido vivo enquanto o device existir (as funções pertencem-lhe)
    module: CUmodule,
    matmul_fn: CUfunction,
    mm_f16_fn: CUfunction,      // GEMM de precisão mista f16 (AEP-0024)
    mm_bf16_fn: CUfunction,     // GEMM de precisão mista bf16 (AEP-0024)
    bmm_fn: CUfunction,         // batched matmul n-d (AEP-20)
    mm_bias_act_fn: CUfunction, // fundido matmul+bias+act (AEP-20)
    flash_fn: CUfunction,       // flash-attention (AEP-20)
    flash_paged_fn: CUfunction, // paged flash-attention (AEP-20, vLLM)
    attn_bwd_stats_fn: CUfunction, // flash-attention backward: L_i, D_i (AEP-20)
    attn_bwd_dq_fn: CUfunction,    // flash-attention backward: dQ (AEP-20)
    attn_bwd_dkv_fn: CUfunction,   // flash-attention backward: dK, dV (AEP-20)
    sm_ce_fn: CUfunction,       // softmax+cross-entropy fundido (AEP-20)
    int8_fn: CUfunction,        // GEMM int8 quantizado (AEP-20)
    int8_packed_fn: CUfunction, // GEMM int8 4×packed (desempacote aritmético; sem __dp4a) (AEP-20)
    add_fn: CUfunction,
    relu_fn: CUfunction,
    gelu_fn: CUfunction,
    tr_fn: CUfunction,
    sm_fn: CUfunction,
    ln_fn: CUfunction,
    relu_bwd_fn: CUfunction,
    gelu_bwd_fn: CUfunction,
    mul_fn: CUfunction,
    sm_bwd_fn: CUfunction,
    ln_xhat_fn: CUfunction,
    ln_bwd_dx_fn: CUfunction,
    /// Primeiro erro FATAL (sticky) do driver — depois dele o contexto é inutilizável e toda a
    /// operação falha com `GpuError::Poisoned` sem voltar a tocar no driver (ver `crate::error`).
    poison: Poison,
}

// O contexto é tornado corrente por-thread em cada operação (`with_ctx`), por isso é seguro
// partilhar o device entre threads (ex.: singleton global), como no `WgpuDevice`.
unsafe impl Send for CudaDevice {}
unsafe impl Sync for CudaDevice {}

/// Localiza um diretório de includes do CUDA toolkit que contenha `cuda_fp16.h`/`cuda_bf16.h`
/// (necessários aos kernels de precisão mista). Procura por env (`CUDA_HOME`/`CUDA_PATH`/`CUDA_ROOT`)
/// e depois pelos caminhos usuais. `None` se não encontrar — sem ele, o NVRTC sem headers built-in
/// falha a compilar TODO o módulo de kernels (e a GPU fica silenciosamente desativada).
fn cuda_include_dir() -> Option<String> {
    use std::path::Path;
    let mut cands: Vec<String> = Vec::new();
    for var in ["CUDA_HOME", "CUDA_PATH", "CUDA_ROOT"] {
        if let Ok(p) = std::env::var(var) {
            cands.push(format!("{p}/include"));
        }
    }
    cands.push("/usr/local/cuda/include".to_string());
    cands.push("/usr/include".to_string());
    // Os kernels incluem cuda_fp16.h E cuda_bf16.h — exige AMBOS, senão um `-I` "plausível" mas
    // incompleto deixaria o NVRTC falhar no segundo include (e a GPU desativava em silêncio na mesma).
    cands.into_iter().find(|d| {
        let p = Path::new(d);
        p.join("cuda_fp16.h").exists() && p.join("cuda_bf16.h").exists()
    })
}

/// `true` se o utilizador exigiu CUDA via `AYIZE_REQUIRE_CUDA` (modo estrito) — qualquer falha de
/// inicialização passa a ser um erro duro em vez de um *fallback* silencioso para CPU/wgpu.
fn strict_cuda() -> bool {
    std::env::var_os("AYIZE_REQUIRE_CUDA").is_some()
}

/// Avisa ALTO que o driver CUDA está presente mas um passo de inicialização falhou por um DEFEITO
/// (≠ ausência de hardware) e, em modo estrito, transforma-o num erro duro. **Fonte única** do
/// aviso/estrito — partilhada por `compile_ptx`, `cuModuleLoadData` e `get_function`, para que NENHUM
/// passo pós-`cuInit` possa desativar a GPU em silêncio (a falha-silenciosa que motivou este código).
fn cuda_defect_warn(reason: &str) {
    eprintln!(
        "ayize: the CUDA driver is present but the backend did not start: {reason}. Falling back to CPU/wgpu."
    );
    if strict_cuda() {
        panic!("AYIZE_REQUIRE_CUDA is set but the CUDA backend did not start: {reason}");
    }
}

/// Como `cuda_defect_warn`, mas devolve `None` para encadear com `?` nos sítios que constroem o
/// `CudaDevice` (ex.: `compile_ptx`/`cuModuleLoadData`).
fn cuda_defect(reason: &str) -> Option<CudaDevice> {
    cuda_defect_warn(reason);
    None
}

/// Compila os kernels CUDA C para PTX com o NVRTC (arquitetura default — os kernels só usam
/// construções portáveis, sem intrínsecas que exijam headers do device). `None` (com log em
/// stderr) se falhar. O driver faz JIT do PTX para o SASS do device real no `cuModuleLoadData`.
unsafe fn compile_ptx(src: &str) -> Option<Vec<u8>> {
    let csrc = CString::new(src).ok()?;
    let cname = CString::new("ayize_kernels.cu").ok()?;
    let mut prog: nvrtcProgram = ptr::null_mut();
    if nvrtcCreateProgram(
        &mut prog,
        csrc.as_ptr(),
        cname.as_ptr(),
        0,
        ptr::null(),
        ptr::null(),
    ) != 0
    {
        return None;
    }
    // Passa `-I<cuda>/include` ao NVRTC para que `#include <cuda_fp16.h>`/`<cuda_bf16.h>` resolvam
    // (os kernels f16/bf16 dependem deles). Sem isto e sem headers built-in, o módulo INTEIRO não
    // compila e a GPU desativa-se em silêncio.
    let inc_opt = cuda_include_dir().and_then(|d| CString::new(format!("-I{d}")).ok());
    let opts: Vec<*const c_char> = inc_opt.iter().map(|o| o.as_ptr()).collect();
    let (n_opts, opts_ptr) = if opts.is_empty() {
        (0, ptr::null())
    } else {
        (opts.len() as c_int, opts.as_ptr())
    };
    let res = nvrtcCompileProgram(prog, n_opts, opts_ptr);
    if res != 0 {
        let mut log_sz = 0usize;
        nvrtcGetProgramLogSize(prog, &mut log_sz);
        let mut log = vec![0u8; log_sz.max(1)];
        nvrtcGetProgramLog(prog, log.as_mut_ptr() as *mut c_char);
        eprintln!("nvrtc: {}", String::from_utf8_lossy(&log));
        nvrtcDestroyProgram(&mut prog);
        return None;
    }
    let mut ptx_sz = 0usize;
    nvrtcGetPTXSize(prog, &mut ptx_sz);
    let mut ptx = vec![0u8; ptx_sz];
    nvrtcGetPTX(prog, ptx.as_mut_ptr() as *mut c_char);
    nvrtcDestroyProgram(&mut prog);
    Some(ptx) // texto PTX terminado em '\0' (cuModuleLoadData aceita-o)
}

impl CudaDevice {
    /// Tenta inicializar a GPU NVIDIA. `None` se não houver driver/GPU/CUDA disponível
    /// (a selecção em runtime cai então no wgpu ou no CPU).
    pub fn try_new() -> Option<Self> {
        unsafe {
            if cuInit(0) != 0 {
                // Ausência legítima de driver/GPU → skip silencioso (a rota cai p/ wgpu/CPU). MAS se o
                // utilizador EXIGIU CUDA (`AYIZE_REQUIRE_CUDA`), é um erro duro — não mascarar.
                if strict_cuda() {
                    panic!("AYIZE_REQUIRE_CUDA is set but there is no CUDA driver (cuInit failed)");
                }
                return None;
            }
            let mut dev: CUdevice = 0;
            if cuDeviceGet(&mut dev, 0) != 0 {
                return None;
            }
            let mut name_buf = [0i8; 256];
            cuDeviceGetName(name_buf.as_mut_ptr(), 256, dev);
            let raw = CStr::from_ptr(name_buf.as_ptr())
                .to_string_lossy()
                .into_owned();

            let mut ctx: CUcontext = ptr::null_mut();
            if cuDevicePrimaryCtxRetain(&mut ctx, dev) != 0 {
                return None;
            }
            if cuCtxSetCurrent(ctx) != 0 {
                return None;
            }

            // O driver existe (cuInit/cuDeviceGet/ctx OK). A partir daqui, uma falha NÃO é "sem
            // hardware" — é um DEFEITO (tipicamente cuda_fp16.h/cuda_bf16.h não encontrados pelo NVRTC).
            // Falar ALTO em vez de degradar para CPU em silêncio (a falha-silenciosa que este arco caça).
            let ptx = match compile_ptx(KERNELS) {
                Some(p) => p,
                None => return cuda_defect("the NVRTC kernels did not compile (cuda_fp16.h/cuda_bf16.h not found? set CUDA_HOME/CUDA_PATH or install the CUDA toolkit)"),
            };
            let mut module: CUmodule = ptr::null_mut();
            if cuModuleLoadData(&mut module, ptx.as_ptr() as *const c_void) != 0 {
                return cuda_defect("cuModuleLoadData failed (PTX not valid for this device?)");
            }
            let matmul_fn = get_function(module, "matmul")?;
            let mm_f16_fn = get_function(module, "matmul_f16")?;
            let mm_bf16_fn = get_function(module, "matmul_bf16")?;
            let bmm_fn = get_function(module, "bmm")?;
            let mm_bias_act_fn = get_function(module, "matmul_bias_act")?;
            let flash_fn = get_function(module, "flash_attn")?;
            let flash_paged_fn = get_function(module, "flash_attn_paged")?;
            let attn_bwd_stats_fn = get_function(module, "attn_bwd_stats")?;
            let attn_bwd_dq_fn = get_function(module, "attn_bwd_dq")?;
            let attn_bwd_dkv_fn = get_function(module, "attn_bwd_dkv")?;
            let sm_ce_fn = get_function(module, "softmax_ce")?;
            let int8_fn = get_function(module, "int8_gemm")?;
            let int8_packed_fn = get_function(module, "int8_gemm_packed")?;
            let add_fn = get_function(module, "vadd")?;
            let relu_fn = get_function(module, "relu")?;
            let gelu_fn = get_function(module, "gelu")?;
            let tr_fn = get_function(module, "transpose")?;
            let sm_fn = get_function(module, "softmax")?;
            let ln_fn = get_function(module, "layernorm_affine")?;
            let relu_bwd_fn = get_function(module, "relu_bwd")?;
            let gelu_bwd_fn = get_function(module, "gelu_bwd")?;
            let mul_fn = get_function(module, "mul")?;
            let sm_bwd_fn = get_function(module, "softmax_bwd")?;
            let ln_xhat_fn = get_function(module, "ln_xhat")?;
            let ln_bwd_dx_fn = get_function(module, "ln_bwd_dx")?;
            Some(CudaDevice {
                name: format!("gpu-cuda({raw})"),
                ctx,
                module,
                matmul_fn,
                mm_f16_fn,
                mm_bf16_fn,
                bmm_fn,
                mm_bias_act_fn,
                flash_fn,
                flash_paged_fn,
                attn_bwd_stats_fn,
                attn_bwd_dq_fn,
                attn_bwd_dkv_fn,
                sm_ce_fn,
                int8_fn,
                int8_packed_fn,
                add_fn,
                relu_fn,
                gelu_fn,
                tr_fn,
                sm_fn,
                ln_fn,
                relu_bwd_fn,
                gelu_bwd_fn,
                mul_fn,
                sm_bwd_fn,
                ln_xhat_fn,
                ln_bwd_dx_fn,
                poison: Poison::new(),
            })
        }
    }

    /// Verifica um `CUresult` da driver API: `0` ⇒ `Ok`; senão `Err(GpuError::Driver)` com a causa
    /// descodificada (`crate::error::cuda_error_name`). Um erro **sticky** (ex.: `ILLEGAL_ADDRESS`,
    /// `LAUNCH_FAILED`) envenena o device: o contexto CUDA fica inutilizável e as chamadas seguintes
    /// falham com `GpuError::Poisoned` em vez de lançarem kernels num contexto corrompido. Um erro
    /// não-sticky (OOM, valor inválido) falha só esta operação; os `DevBuf` já alocados são libertados
    /// no `Drop` ao sair pelo `?`.
    fn ck(&self, res: CUresult, what: &str) -> Result<(), GpuError> {
        self.poison.cuda(res, what)
    }

    /// Torna o contexto corrente nesta thread (necessário antes de qualquer operação CUDA
    /// vinda de uma thread arbitrária). É a PRIMEIRA chamada de toda a operação pública, por isso é
    /// também aqui que um device envenenado falha logo, sem tocar no driver.
    unsafe fn bind(&self) -> Result<(), GpuError> {
        self.poison.check()?;
        self.ck(cuCtxSetCurrent(self.ctx), "cuCtxSetCurrent")
    }

    /// Aloca `len` floats na GPU (sem inicializar), num guarda RAII ([`DevBuf`]) que liberta o buffer
    /// no `Drop` — incluindo quando uma operação seguinte falha e a função sai pelo `?`.
    unsafe fn alloc_buf(&self, len: usize) -> Result<DevBuf, GpuError> {
        let bytes = len
            .checked_mul(std::mem::size_of::<f32>())
            .ok_or_else(|| GpuError::Limit(format!("CUDA alloc: {len} floats overflow usize")))?;
        let mut dptr: CUdeviceptr = 0;
        self.ck(cuMemAlloc_v2(&mut dptr, bytes), "cuMemAlloc_v2")?;
        Ok(DevBuf { ptr: dptr })
    }

    /// Aloca e copia `data` para a GPU ([`DevBuf`] RAII: se a cópia falhar, o buffer é libertado).
    unsafe fn upload_buf(&self, data: &[f32]) -> Result<DevBuf, GpuError> {
        let buf = self.alloc_buf(data.len())?;
        self.ck(
            cuMemcpyHtoD_v2(buf.raw(), data.as_ptr() as *const c_void, std::mem::size_of_val(data)),
            "cuMemcpyHtoD_v2",
        )?;
        Ok(buf)
    }

    /// Traz `len` floats da GPU para um `Vec`.
    unsafe fn download(&self, dptr: CUdeviceptr, len: usize) -> Result<Vec<f32>, GpuError> {
        let mut out = vec![0.0f32; len];
        self.ck(
            cuMemcpyDtoH_v2(out.as_mut_ptr() as *mut c_void, dptr, len * std::mem::size_of::<f32>()),
            "cuMemcpyDtoH_v2",
        )?;
        Ok(out)
    }

    /// BATCHED MATMUL (AEP-20, n-d): `out[bi] = a[bi] (m×k) @ b[bi] (k×n)` para `batch` lotes
    /// (grid z = batch). Leva o `bmm` n-d ao acelerador. == bmm CPU (testado).
    pub fn batched_matmul(&self, a: &[f32], b: &[f32], batch: usize, m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        // O eixo z do grid (= batch) está limitado a 65535 (CUDA). Acima disso, o launch falhava;
        // falha-se LIMPO antes (painel Hugunin). Os offsets do kernel já usam `long`.
        limit(batch <= 65535, || format!("batched_matmul: batch {batch} exceeds the CUDA grid z-dim limit of 65535"))?;
        shape(crate::shape::bmm("batched_matmul", a.len(), b.len(), batch, m, n, k))?; // auditoria M5
        unsafe {
            self.bind()?;
            let (a_buf, b_buf, out_buf) = (self.upload_buf(a)?, self.upload_buf(b)?, self.alloc_buf(batch * m * n)?);
            let (mut da, mut db, mut dout) = (a_buf.raw(), b_buf.raw(), out_buf.raw());
            let (mut bi, mut mi, mut ni, mut ki) = (batch as c_int, m as c_int, n as c_int, k as c_int);
            let mut params = [
                &mut da as *mut _ as *mut c_void,
                &mut db as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut bi as *mut _ as *mut c_void,
                &mut mi as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
                &mut ki as *mut _ as *mut c_void,
            ];
            let (bx, by) = (16u32, 16u32);
            self.ck(
                cuLaunchKernel(
                    self.bmm_fn,
                    (n as u32).div_ceil(bx),
                    (m as u32).div_ceil(by),
                    batch as u32,
                    bx,
                    by,
                    1,
                    0,
                    ptr::null_mut(),
                    params.as_mut_ptr(),
                    ptr::null_mut(),
                ),
                "cuLaunchKernel (bmm)",
            )?;
            self.ck(cuCtxSynchronize(), "cuCtxSynchronize (bmm)")?;
            
            self.download(out_buf.raw(), batch * m * n) // a_buf/b_buf/out_buf libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// Núcleo partilhado de um GEMM `m×k @ k×n` (saída f32) por um kernel `f` com a assinatura
    /// `(a, b, out, m, n, k)` — usado pelos GEMMs de precisão mista (painel Pike: as variantes
    /// f16/bf16 eram byte-a-byte idênticas a menos da função). DevBuf RAII (free-on-error).
    unsafe fn gemm_launch(&self, f: CUfunction, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        self.bind()?;
        let (a_buf, b_buf, out_buf) = (self.upload_buf(a)?, self.upload_buf(b)?, self.alloc_buf(m * n)?);
        let (mut da, mut db, mut dout) = (a_buf.raw(), b_buf.raw(), out_buf.raw());
        let (mut mi, mut ni, mut ki) = (m as c_int, n as c_int, k as c_int);
        let mut params = [
            &mut da as *mut _ as *mut c_void,
            &mut db as *mut _ as *mut c_void,
            &mut dout as *mut _ as *mut c_void,
            &mut mi as *mut _ as *mut c_void,
            &mut ni as *mut _ as *mut c_void,
            &mut ki as *mut _ as *mut c_void,
        ];
        self.launch(f, &mut params, (n as u32).div_ceil(16), (m as u32).div_ceil(16), 16, 16)?;
        self.download(out_buf.raw(), m * n)
    }

    /// GEMM de PRECISÃO MISTA f16 (AEP-0024): `out_f32 = round_f16(a) @ round_f16(b)` com acumulação
    /// f32 — a semântica de treino/inferência mixed-precision. == matmul CPU dentro da tolerância f16.
    pub fn matmul_f16(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        shape(crate::shape::gemm("matmul_f16", a.len(), b.len(), m, n, k))?; // auditoria M5
        unsafe { self.gemm_launch(self.mm_f16_fn, a, b, m, n, k) }
    }

    /// GEMM de PRECISÃO MISTA bf16 (AEP-0024): como `matmul_f16` mas com bfloat16 (mesma gama do f32,
    /// menos mantissa). Acumulação f32. == matmul CPU dentro da tolerância bf16.
    pub fn matmul_bf16(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        shape(crate::shape::gemm("matmul_bf16", a.len(), b.len(), m, n, k))?; // auditoria M5
        unsafe { self.gemm_launch(self.mm_bf16_fn, a, b, m, n, k) }
    }

    /// `a` (m×k) @ `b` (k×n) → buffer de saída **residente** (m×n), na GPU. Os buffers de
    /// entrada não são libertados (pertencem ao chamador). Base dos tensores residentes.
    unsafe fn matmul_into(
        &self,
        a: CUdeviceptr,
        b: CUdeviceptr,
        m: usize,
        n: usize,
        k: usize,
    ) -> Result<DevBuf, GpuError> {
        self.bind()?;
        // `a`/`b` são RESIDENTES do chamador (não se libertam aqui). `dout` é novo: guardado por
        // RAII até `into_raw()` transferir a posse ao tensor residente devolvido (free-on-error).
        let out_buf = self.alloc_buf(m * n)?;
        let (mut da, mut db, mut dout) = (a, b, out_buf.raw());
        let (mut mi, mut ni, mut ki) = (m as c_int, n as c_int, k as c_int);
        let mut params = [
            &mut da as *mut _ as *mut c_void,
            &mut db as *mut _ as *mut c_void,
            &mut dout as *mut _ as *mut c_void,
            &mut mi as *mut _ as *mut c_void,
            &mut ni as *mut _ as *mut c_void,
            &mut ki as *mut _ as *mut c_void,
        ];
        let (bx, by) = (16u32, 16u32);
        self.ck(
            cuLaunchKernel(
                self.matmul_fn,
                (n as u32).div_ceil(bx),
                (m as u32).div_ceil(by),
                1,
                bx,
                by,
                1,
                0,
                ptr::null_mut(),
                params.as_mut_ptr(),
                ptr::null_mut(),
            ),
            "cuLaunchKernel (matmul)",
        )?;
        self.ck(cuCtxSynchronize(), "cuCtxSynchronize (matmul)")?;
        Ok(out_buf) // o chamador decide: `into_raw()` (residente) ou guarda (one-shot)
    }

    /// Lança um kernel (grid `gx×gy`, blocos `bx×by`) e sincroniza. `params` são ponteiros
    /// para os argumentos, na ordem do kernel.
    unsafe fn launch(
        &self,
        f: CUfunction,
        params: &mut [*mut c_void],
        gx: u32,
        gy: u32,
        bx: u32,
        by: u32,
    ) -> Result<(), GpuError> {
        self.ck(
            cuLaunchKernel(f, gx, gy, 1, bx, by, 1, 0, ptr::null_mut(), params.as_mut_ptr(), ptr::null_mut()),
            "cuLaunchKernel",
        )?;
        // Os erros de execução do kernel (ex.: ILLEGAL_ADDRESS) só aparecem na sincronização.
        self.ck(cuCtxSynchronize(), "cuCtxSynchronize")
    }

    /// FUNDIDO (AEP-20): `act(a@b + bias)` num launch — paridade CUDA do `WgpuDevice::matmul_bias_act`.
    #[allow(clippy::too_many_arguments)]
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
        shape(crate::shape::gemm("matmul_bias_act", a.len(), b.len(), m, n, k))?; // auditoria M5
        shape(crate::shape::elementwise("matmul_bias_act (bias)", n, bias.len()))?;
        unsafe {
            self.bind()?;
            let (a_buf, b_buf, bias_buf, out_buf) =
                (self.upload_buf(a)?, self.upload_buf(b)?, self.upload_buf(bias)?, self.alloc_buf(m * n)?);
            let (mut da, mut db, mut dbias, mut dout) =
                (a_buf.raw(), b_buf.raw(), bias_buf.raw(), out_buf.raw());
            let (mut mi, mut ni, mut ki, mut ai) =
                (m as c_int, n as c_int, k as c_int, act as c_int);
            let mut params = [
                &mut da as *mut _ as *mut c_void,
                &mut db as *mut _ as *mut c_void,
                &mut dbias as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut mi as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
                &mut ki as *mut _ as *mut c_void,
                &mut ai as *mut _ as *mut c_void,
            ];
            self.launch(self.mm_bias_act_fn, &mut params, (n as u32).div_ceil(16), (m as u32).div_ceil(16), 16, 16)?;
            
            self.download(out_buf.raw(), m * n) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// FLASH-ATTENTION (AEP-20): `softmax(Q·Kᵀ·scale)·V` — paridade CUDA do `WgpuDevice::flash_attention`.
    #[allow(clippy::too_many_arguments)]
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
        limit(d <= 128, || format!("flash_attention: head_dim {d} exceeds the kernel cap of 128 (acc[128])"))?;
        shape(crate::shape::attention("flash_attention", &[("q", q.len()), ("k", k.len()), ("v", v.len())], s, d))?;
        unsafe {
            self.bind()?;
            let (q_buf, k_buf, v_buf, out_buf) =
                (self.upload_buf(q)?, self.upload_buf(k)?, self.upload_buf(v)?, self.alloc_buf(s * d)?);
            let (mut dq, mut dk, mut dv, mut dout) =
                (q_buf.raw(), k_buf.raw(), v_buf.raw(), out_buf.raw());
            let (mut si, mut di, mut sc, mut ca) =
                (s as c_int, d as c_int, scale, c_int::from(causal));
            let mut params = [
                &mut dq as *mut _ as *mut c_void,
                &mut dk as *mut _ as *mut c_void,
                &mut dv as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut si as *mut _ as *mut c_void,
                &mut di as *mut _ as *mut c_void,
                &mut sc as *mut _ as *mut c_void,
                &mut ca as *mut _ as *mut c_void,
            ];
            self.launch(self.flash_fn, &mut params, (s as u32).div_ceil(64), 1, 64, 1)?;
            
            self.download(out_buf.raw(), s * d) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// PAGED FLASH-ATTENTION (AEP-20, vLLM): attention sobre uma cache K/V **paginada** (blocos
    /// físicos não-contíguos). `kc`/`vc` são as caches físicas (`num_blocks·block_size·d`), e
    /// `block_table[lb]` = bloco físico do bloco lógico `lb`. Com a tabela identidade e a cache
    /// densa, o resultado é idêntico ao `flash_attention` contíguo (provado por teste). `d<=128`.
    #[allow(clippy::too_many_arguments)]
    pub fn flash_attention_paged(
        &self,
        q: &[f32],
        kc: &[f32],
        vc: &[f32],
        block_table: &[i32],
        s: usize,
        d: usize,
        block_size: usize,
        scale: f32,
        causal: bool,
    ) -> Result<Vec<f32>, GpuError> {
        limit(d <= 128, || format!("flash_attention_paged: head_dim {d} exceeds the kernel cap of 128 (acc[128])"))?;
        // auditoria M5: o kernel lê `kc[(bt[j/bs]*bs + j%bs)*d]` sem verificar — ids/tamanhos validados aqui.
        shape(crate::shape::paged_attention("flash_attention_paged", q.len(), kc.len(), vc.len(), block_table, s, d, block_size))?;
        unsafe {
            self.bind()?;
            // a tabela de blocos viaja como i32 reinterpretado em f32 (a GPU lê-a como `int`).
            let btf = std::slice::from_raw_parts(block_table.as_ptr() as *const f32, block_table.len());
            let (q_buf, k_buf, v_buf, bt_buf, out_buf) = (
                self.upload_buf(q)?,
                self.upload_buf(kc)?,
                self.upload_buf(vc)?,
                self.upload_buf(btf)?,
                self.alloc_buf(s * d)?,
            );
            let (mut dq, mut dk, mut dv, mut dbt, mut dout) =
                (q_buf.raw(), k_buf.raw(), v_buf.raw(), bt_buf.raw(), out_buf.raw());
            let (mut si, mut di, mut bsi, mut sc, mut ca) =
                (s as c_int, d as c_int, block_size as c_int, scale, c_int::from(causal));
            let mut params = [
                &mut dq as *mut _ as *mut c_void,
                &mut dk as *mut _ as *mut c_void,
                &mut dv as *mut _ as *mut c_void,
                &mut dbt as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut si as *mut _ as *mut c_void,
                &mut di as *mut _ as *mut c_void,
                &mut bsi as *mut _ as *mut c_void,
                &mut sc as *mut _ as *mut c_void,
                &mut ca as *mut _ as *mut c_void,
            ];
            self.launch(self.flash_paged_fn, &mut params, (s as u32).div_ceil(64), 1, 64, 1)?;
            
            self.download(out_buf.raw(), s * d) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// FLASH-ATTENTION **BACKWARD** (AEP-20): dado q/k/v, a saída `o` do forward e o gradiente `dout`,
    /// devolve `(dQ, dK, dV)` por RECOMPUTAÇÃO (sem materializar S×S). Três kernels deterministas
    /// (stats → dQ por query → dK/dV por key). `d` (head_dim) ≤ 128. == backward CPU f64 (testado).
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
        unsafe {
            self.bind()?;
            // Guardas RAII (free-on-error); os blocos abaixo usam os endereços `raw()` (Copy u64).
            let (q_buf, k_buf, v_buf, o_buf) =
                (self.upload_buf(q)?, self.upload_buf(k)?, self.upload_buf(v)?, self.upload_buf(o)?);
            let do_buf = self.upload_buf(dout)?;
            let (l_buf, d_buf) = (self.alloc_buf(s)?, self.alloc_buf(s)?);
            let (dq_buf, dk_buf, dv_buf) =
                (self.alloc_buf(s * d)?, self.alloc_buf(s * d)?, self.alloc_buf(s * d)?);
            let (dqb, dkb, dvb, dob, ddo, dl, dd, ddq, ddk, ddv) = (
                q_buf.raw(), k_buf.raw(), v_buf.raw(), o_buf.raw(), do_buf.raw(),
                l_buf.raw(), d_buf.raw(), dq_buf.raw(), dk_buf.raw(), dv_buf.raw(),
            );
            let (mut si, mut di, mut sc, mut ca) = (s as c_int, d as c_int, scale, c_int::from(causal));
            // (1) estatísticas L_i, D_i.
            {
                let (mut a, mut b, mut c, mut e, mut l, mut dd2) = (dqb, dkb, dob, ddo, dl, dd);
                let mut params = [
                    &mut a as *mut _ as *mut c_void,
                    &mut b as *mut _ as *mut c_void,
                    &mut c as *mut _ as *mut c_void,
                    &mut e as *mut _ as *mut c_void,
                    &mut l as *mut _ as *mut c_void,
                    &mut dd2 as *mut _ as *mut c_void,
                    &mut si as *mut _ as *mut c_void,
                    &mut di as *mut _ as *mut c_void,
                    &mut sc as *mut _ as *mut c_void,
                    &mut ca as *mut _ as *mut c_void,
                ];
                self.launch(self.attn_bwd_stats_fn, &mut params, (s as u32).div_ceil(64), 1, 64, 1)?;
            }
            // (2) dQ (1 thread/query).
            {
                let (mut a, mut b, mut c, mut e, mut l, mut dd2, mut out) = (dqb, dkb, dvb, ddo, dl, dd, ddq);
                let mut params = [
                    &mut a as *mut _ as *mut c_void,
                    &mut b as *mut _ as *mut c_void,
                    &mut c as *mut _ as *mut c_void,
                    &mut e as *mut _ as *mut c_void,
                    &mut l as *mut _ as *mut c_void,
                    &mut dd2 as *mut _ as *mut c_void,
                    &mut out as *mut _ as *mut c_void,
                    &mut si as *mut _ as *mut c_void,
                    &mut di as *mut _ as *mut c_void,
                    &mut sc as *mut _ as *mut c_void,
                    &mut ca as *mut _ as *mut c_void,
                ];
                self.launch(self.attn_bwd_dq_fn, &mut params, (s as u32).div_ceil(64), 1, 64, 1)?;
            }
            // (3) dK, dV (1 thread/key).
            {
                let (mut a, mut b, mut c, mut e, mut l, mut dd2, mut o1, mut o2) =
                    (dqb, dkb, dvb, ddo, dl, dd, ddk, ddv);
                let mut params = [
                    &mut a as *mut _ as *mut c_void,
                    &mut b as *mut _ as *mut c_void,
                    &mut c as *mut _ as *mut c_void,
                    &mut e as *mut _ as *mut c_void,
                    &mut l as *mut _ as *mut c_void,
                    &mut dd2 as *mut _ as *mut c_void,
                    &mut o1 as *mut _ as *mut c_void,
                    &mut o2 as *mut _ as *mut c_void,
                    &mut si as *mut _ as *mut c_void,
                    &mut di as *mut _ as *mut c_void,
                    &mut sc as *mut _ as *mut c_void,
                    &mut ca as *mut _ as *mut c_void,
                ];
                self.launch(self.attn_bwd_dkv_fn, &mut params, (s as u32).div_ceil(64), 1, 64, 1)?;
            }
            let gq = self.download(ddq, s * d)?;
            let gk = self.download(ddk, s * d)?;
            let gv = self.download(ddv, s * d)?;
            // todos os buffers libertados no `Drop` dos guardas (caminho feliz e de erro)
            Ok((gq, gk, gv))
        }
    }

    /// SOFTMAX+CROSS-ENTROPY FUNDIDO (AEP-20): `(loss, grad=softmax−onehot)` — paridade CUDA.
    pub fn softmax_cross_entropy(
        &self,
        logits: &[f32],
        targets: &[usize],
        rows: usize,
        vocab: usize,
    ) -> Result<(Vec<f32>, Vec<f32>), GpuError> {
        // Um alvo fora de `[0, vocab)` lia fora dos limites no kernel (UB em CUDA) e produzia uma
        // loss/grad sem sentido em SILÊNCIO — viola o invariante "nunca um resultado errado em
        // silêncio" (painel Hugunin). Valida-se no host antes do dispatch.
        // + auditoria M5: `logits.len() == rows*vocab` e um alvo por linha (o kernel lê por `rows`).
        shape(crate::shape::cross_entropy("softmax_cross_entropy", logits.len(), targets, rows, vocab))?;
        unsafe {
            self.bind()?;
            let tf: Vec<f32> = targets.iter().map(|&t| t as f32).collect();
            let (l_buf, t_buf, grad_buf, loss_buf) =
                (self.upload_buf(logits)?, self.upload_buf(&tf)?, self.alloc_buf(rows * vocab)?, self.alloc_buf(rows)?);
            let (mut dl, mut dt, mut dgrad, mut dloss) =
                (l_buf.raw(), t_buf.raw(), grad_buf.raw(), loss_buf.raw());
            let (mut ri, mut vi) = (rows as c_int, vocab as c_int);
            let mut params = [
                &mut dl as *mut _ as *mut c_void,
                &mut dt as *mut _ as *mut c_void,
                &mut dgrad as *mut _ as *mut c_void,
                &mut dloss as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut vi as *mut _ as *mut c_void,
            ];
            self.launch(self.sm_ce_fn, &mut params, (rows as u32).div_ceil(64), 1, 64, 1)?;
            let loss = self.download(loss_buf.raw(), rows)?;
            let grad = self.download(grad_buf.raw(), rows * vocab)?;
            Ok((loss, grad)) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// GEMM INT8 QUANTIZADO (AEP-20): `out_f32 = (a_i8 @ b_i8)·scale` — paridade CUDA. Os int8 são
    /// enviados como i32 (um por slot); o upload reinterpreta os bytes (a GPU lê-os como `int`).
    pub fn int8_gemm(&self, a: &[i8], b: &[i8], m: usize, n: usize, k: usize, scale: f32) -> Result<Vec<f32>, GpuError> {
        shape(crate::shape::gemm("int8_gemm", a.len(), b.len(), m, n, k))?; // auditoria M5
        limit(k <= INT8_GEMM_MAX_K, || format!("int8_gemm: k {k} exceeds {INT8_GEMM_MAX_K} (i32 accumulator would overflow)"))?;
        unsafe {
            self.bind()?;
            let a32: Vec<i32> = a.iter().map(|&x| i32::from(x)).collect();
            let b32: Vec<i32> = b.iter().map(|&x| i32::from(x)).collect();
            // upload por reinterpretação de bytes (i32 → f32 mesmo layout); a GPU lê como int.
            let af = std::slice::from_raw_parts(a32.as_ptr() as *const f32, a32.len());
            let bf = std::slice::from_raw_parts(b32.as_ptr() as *const f32, b32.len());
            let (a_buf, b_buf, out_buf) = (self.upload_buf(af)?, self.upload_buf(bf)?, self.alloc_buf(m * n)?);
            let (mut da, mut db, mut dout) = (a_buf.raw(), b_buf.raw(), out_buf.raw());
            let (mut mi, mut ni, mut ki, mut sc) = (m as c_int, n as c_int, k as c_int, scale);
            let mut params = [
                &mut da as *mut _ as *mut c_void,
                &mut db as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut mi as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
                &mut ki as *mut _ as *mut c_void,
                &mut sc as *mut _ as *mut c_void,
            ];
            self.launch(self.int8_fn, &mut params, (n as u32).div_ceil(16), (m as u32).div_ceil(16), 16, 16)?;
            
            self.download(out_buf.raw(), m * n) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// GEMM INT8 **PACKED** (AEP-20): `out_f32 = (A_i8 @ B_i8)·scale` com 4×int8 empacotados por
    /// int32 (1/4 da largura de banda de memória). O desempacotamento é por ARITMÉTICA (shift +
    /// extensão de sinal) — NÃO usa a intrínseca `__dp4a` (o NVRTC não inclui os headers de device
    /// que a definem); o dp4a por inline-PTX é otimização futura. Requer `k` múltiplo de 4. `a` é
    /// m×k, `b` é k×n (row-major); o empacotamento (A direto, B transposto) é no host. == `int8_gemm`/CPU.
    pub fn int8_gemm_packed(&self, a: &[i8], b: &[i8], m: usize, n: usize, k: usize, scale: f32) -> Result<Vec<f32>, GpuError> {
        shape(crate::shape::gemm("int8_gemm_packed", a.len(), b.len(), m, n, k))?; // auditoria M5
        limit(k.is_multiple_of(4), || format!("int8_gemm_packed requires k divisible by 4 (got {k})"))?;
        limit(k <= INT8_GEMM_MAX_K, || format!("int8_gemm_packed: k {k} exceeds {INT8_GEMM_MAX_K} (i32 accumulator would overflow)"))?;
        let kp = k / 4;
        let pack = |x0: i8, x1: i8, x2: i8, x3: i8| -> i32 {
            (x0 as u8 as i32) | ((x1 as u8 as i32) << 8) | ((x2 as u8 as i32) << 16) | ((x3 as u8 as i32) << 24)
        };
        // A: m×kp (4 chaves consecutivas de cada linha por int32).
        let mut ap = vec![0i32; m * kp];
        for row in 0..m {
            for p in 0..kp {
                let base = row * k + 4 * p;
                ap[row * kp + p] = pack(a[base], a[base + 1], a[base + 2], a[base + 3]);
            }
        }
        // B PACKED-transposta: n×kp (as 4 chaves consecutivas de cada COLUNA por int32).
        let mut bp = vec![0i32; n * kp];
        for col in 0..n {
            for p in 0..kp {
                bp[col * kp + p] =
                    pack(b[(4 * p) * n + col], b[(4 * p + 1) * n + col], b[(4 * p + 2) * n + col], b[(4 * p + 3) * n + col]);
            }
        }
        unsafe {
            self.bind()?;
            let af = std::slice::from_raw_parts(ap.as_ptr() as *const f32, ap.len());
            let bf = std::slice::from_raw_parts(bp.as_ptr() as *const f32, bp.len());
            let (a_buf, b_buf, out_buf) = (self.upload_buf(af)?, self.upload_buf(bf)?, self.alloc_buf(m * n)?);
            let (mut da, mut db, mut dout) = (a_buf.raw(), b_buf.raw(), out_buf.raw());
            let (mut mi, mut ni, mut kpi, mut sc) = (m as c_int, n as c_int, kp as c_int, scale);
            let mut params = [
                &mut da as *mut _ as *mut c_void,
                &mut db as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut mi as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
                &mut kpi as *mut _ as *mut c_void,
                &mut sc as *mut _ as *mut c_void,
            ];
            self.launch(self.int8_packed_fn, &mut params, (n as u32).div_ceil(16), (m as u32).div_ceil(16), 16, 16)?;
            
            self.download(out_buf.raw(), m * n) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    /// Carrega `data` para a GPU como um tensor **residente** `rows×cols`.
    pub fn tensor(&self, data: &[f32], rows: usize, cols: usize) -> Result<CudaTensor<'_>, GpuError> {
        shape(crate::shape::tensor("CudaDevice::tensor", data.len(), rows, cols))?; // auditoria M5
        let buf = unsafe {
            self.bind()?;
            self.upload_buf(data)?.into_raw()
        };
        Ok(CudaTensor {
            dev: self,
            buf,
            rows,
            cols,
        })
    }
}

/// Guarda RAII de um buffer de memória de device CUDA. Liberta-o com `cuMemFree_v2` no `Drop` — no
/// caminho feliz E quando uma operação sai mais cedo por `?` (erro do driver a meio de uma sequência
/// upload → launch → download), sem `cuMemFree_v2` manuais que só correriam no caminho feliz. `raw()`
/// dá o endereço para o kernel (a posse fica no guarda); `into_raw()` transfere a posse para um
/// buffer residente. Num contexto envenenado o `cuMemFree_v2` devolve erro (ignorado): é definido.
struct DevBuf {
    ptr: CUdeviceptr,
}

impl DevBuf {
    /// O endereço do buffer (para marshalar ao kernel). A posse continua no guarda.
    fn raw(&self) -> CUdeviceptr {
        self.ptr
    }
    /// Transfere a posse (não liberta no `Drop`) — para buffers RESIDENTES devolvidos ao chamador.
    fn into_raw(self) -> CUdeviceptr {
        let p = self.ptr;
        std::mem::forget(self);
        p
    }
}

impl Drop for DevBuf {
    fn drop(&mut self) {
        if self.ptr != 0 {
            // SAFETY: `ptr` foi alocado por `cuMemAlloc_v2` e ainda não foi libertado (posse única).
            unsafe {
                let _ = cuMemFree_v2(self.ptr);
            }
        }
    }
}

/// Um tensor que vive na GPU NVIDIA (buffer CUDA). As operações produzem novos tensores
/// **residentes** — só se volta ao CPU com `to_vec()`. Contraparte CUDA do `DeviceTensor`
/// do wgpu. O buffer é libertado no `Drop` (`cuMemFree`).
pub struct CudaTensor<'d> {
    dev: &'d CudaDevice,
    buf: CUdeviceptr,
    pub rows: usize,
    pub cols: usize,
}

impl<'d> CudaTensor<'d> {
    /// `self` (rows×cols) @ `other` (cols×other.cols) → novo tensor residente.
    pub fn matmul(&self, other: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        if self.cols != other.rows {
            return Err(GpuError::Shape(format!(
                "CudaTensor::matmul: inner dimensions differ ({}×{} @ {}×{})",
                self.rows, self.cols, other.rows, other.cols
            ))); // auditoria M5: o kernel leria fora do buffer de `other`
        }
        let buf = unsafe {
            self.dev
                .matmul_into(self.buf, other.buf, self.rows, other.cols, self.cols)?
                .into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows: self.rows,
            cols: other.cols,
        })
    }

    /// Soma elemento-a-elemento (mesma forma) → novo tensor residente.
    pub fn add(&self, other: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        shape(crate::shape::elementwise("CudaTensor::add", n, other.rows * other.cols))?; // auditoria M5
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(n)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut a, mut b, mut od, mut ni) = (self.buf, other.buf, out_buf.raw(), n as c_int);
            let mut params = [
                &mut a as *mut _ as *mut c_void,
                &mut b as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.add_fn,
                &mut params,
                (n as u32).div_ceil(256),
                1,
                256,
                1,
            )?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// SOFTMAX + CROSS-ENTROPY FUNDIDO **RESIDENTE** (AEP-20): `self` são os logits (rows×vocab) já
    /// na GPU. Devolve `(loss_por_linha no host, grad = softmax − onehot RESIDENTE)`. A *head* do
    /// treino fica no device — os logits nunca descem ao host e o gradiente fica residente para o
    /// backward. Paridade CUDA do `DeviceTensor::softmax_cross_entropy` do backend wgpu.
    pub fn softmax_cross_entropy(&self, targets: &[usize]) -> Result<(Vec<f32>, CudaTensor<'d>), GpuError> {
        let (rows, vocab) = (self.rows, self.cols);
        // Valida o alvo ANTES do dispatch — esta é a variante RESIDENTE que o loop de treino usa; sem
        // o check, um alvo ≥ vocab lia fora dos limites no kernel (UB) com loss/grad em silêncio
        // (painel Hugunin, re-review v0.33.0 — a free-fn já validava, esta faltava).
        shape(crate::shape::cross_entropy(
            "CudaTensor::softmax_cross_entropy",
            rows * vocab,
            targets,
            rows,
            vocab,
        ))?; // + auditoria M5: um alvo por linha
        unsafe {
            self.dev.bind()?;
            let tf: Vec<f32> = targets.iter().map(|&t| t as f32).collect();
            let t_buf = self.dev.upload_buf(&tf)?; // temporário
            let grad_buf = self.dev.alloc_buf(rows * vocab)?; // residente (devolvido)
            let loss_buf = self.dev.alloc_buf(rows)?; // temporário (descarregado)
            let (mut dl, mut dtb, mut dg, mut dls, mut ri, mut vi) =
                (self.buf, t_buf.raw(), grad_buf.raw(), loss_buf.raw(), rows as c_int, vocab as c_int);
            let mut params = [
                &mut dl as *mut _ as *mut c_void,
                &mut dtb as *mut _ as *mut c_void,
                &mut dg as *mut _ as *mut c_void,
                &mut dls as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut vi as *mut _ as *mut c_void,
            ];
            self.dev.launch(self.dev.sm_ce_fn, &mut params, (rows as u32).div_ceil(64), 1, 64, 1)?;
            let loss = self.dev.download(loss_buf.raw(), rows)?;
            // t_buf/loss_buf libertados no `Drop`; grad_buf transfere posse ao tensor residente.
            Ok((loss, CudaTensor { dev: self.dev, buf: grad_buf.into_raw(), rows, cols: vocab }))
        }
    }

    /// ReLU elemento-a-elemento → residente.
    pub fn relu(&self) -> Result<CudaTensor<'d>, GpuError> {
        self.elementwise(self.dev.relu_fn)
    }

    /// GELU (aprox. tanh) elemento-a-elemento → residente.
    pub fn gelu(&self) -> Result<CudaTensor<'d>, GpuError> {
        self.elementwise(self.dev.gelu_fn)
    }

    /// Op elementwise de 1 entrada (`out[i] = f(self[i])`) → residente.
    fn elementwise(&self, f: CUfunction) -> Result<CudaTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(n)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut a, mut od, mut ni) = (self.buf, out_buf.raw(), n as c_int);
            let mut params = [
                &mut a as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
            ];
            self.dev
                .launch(f, &mut params, (n as u32).div_ceil(256), 1, 256, 1)?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Transposta (`rows×cols` → `cols×rows`) → residente.
    pub fn transpose(&self) -> Result<CudaTensor<'d>, GpuError> {
        let (m, n) = (self.rows, self.cols);
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(m * n)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut inp, mut od, mut mi, mut ni) = (self.buf, out_buf.raw(), m as c_int, n as c_int);
            let mut params = [
                &mut inp as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut mi as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.tr_fn,
                &mut params,
                (n as u32).div_ceil(16),
                (m as u32).div_ceil(16),
                16,
                16,
            )?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows: n,
            cols: m,
        })
    }

    /// Softmax por linha (estável) → residente (mesma forma).
    pub fn softmax(&self) -> Result<CudaTensor<'d>, GpuError> {
        let (rows, cols) = (self.rows, self.cols);
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(rows * cols)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut a, mut od, mut ri, mut ci) = (self.buf, out_buf.raw(), rows as c_int, cols as c_int);
            let mut params = [
                &mut a as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut ci as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.sm_fn,
                &mut params,
                (rows as u32).div_ceil(256),
                1,
                256,
                1,
            )?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows,
            cols,
        })
    }

    /// LayerNorm afim por linha: `y = gamma·x̂ + beta` (eps configurável) → residente.
    /// `gamma`/`beta` são `[cols]`.
    pub fn layernorm_affine(&self, gamma: &[f32], beta: &[f32], eps: f32) -> Result<CudaTensor<'d>, GpuError> {
        let (rows, cols) = (self.rows, self.cols);
        shape(crate::shape::elementwise("layernorm_affine (gamma)", cols, gamma.len()))?; // auditoria M5
        shape(crate::shape::elementwise("layernorm_affine (beta)", cols, beta.len()))?;
        let buf = unsafe {
            self.dev.bind()?;
            let (g_buf, b_buf) = (self.dev.upload_buf(gamma)?, self.dev.upload_buf(beta)?); // temporários
            let out_buf = self.dev.alloc_buf(rows * cols)?; // residente (devolvido)
            let (mut x, mut gd, mut bd, mut od) = (self.buf, g_buf.raw(), b_buf.raw(), out_buf.raw());
            let (mut ri, mut ci, mut e) = (rows as c_int, cols as c_int, eps);
            let mut params = [
                &mut x as *mut _ as *mut c_void,
                &mut gd as *mut _ as *mut c_void,
                &mut bd as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut ci as *mut _ as *mut c_void,
                &mut e as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.ln_fn,
                &mut params,
                (rows as u32).div_ceil(256),
                1,
                256,
                1,
            )?;
            // g_buf/b_buf libertados no `Drop`; out_buf transfere posse ao tensor residente.
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows,
            cols,
        })
    }

    /// Produto elemento-a-elemento (Hadamard) → residente.
    pub fn mul(&self, other: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        self.elementwise2(self.dev.mul_fn, other)
    }

    /// Backward do ReLU: `self` (= gradiente) `· (x>0)` → residente.
    pub fn relu_grad(&self, x: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        self.elementwise2(self.dev.relu_bwd_fn, x)
    }

    /// Backward do GELU: `self` (= gradiente) `· gelu'(x)` → residente.
    pub fn gelu_grad(&self, x: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        self.elementwise2(self.dev.gelu_bwd_fn, x)
    }

    /// Op elementwise de 2 entradas (`out[i] = f(self[i], other[i])`) → residente.
    fn elementwise2(&self, f: CUfunction, other: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        shape(crate::shape::elementwise("CudaTensor (elementwise)", n, other.rows * other.cols))?; // auditoria M5
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(n)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut a, mut b, mut od, mut ni) = (self.buf, other.buf, out_buf.raw(), n as c_int);
            let mut params = [
                &mut a as *mut _ as *mut c_void,
                &mut b as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
            ];
            self.dev
                .launch(f, &mut params, (n as u32).div_ceil(256), 1, 256, 1)?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Backward do softmax por linha: `self` (= gradiente) e `p` (= saída) → residente.
    pub fn softmax_grad(&self, p: &CudaTensor<'d>) -> Result<CudaTensor<'d>, GpuError> {
        let (rows, cols) = (self.rows, self.cols);
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(rows * cols)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut g, mut pp, mut od, mut ri, mut ci) =
                (self.buf, p.buf, out_buf.raw(), rows as c_int, cols as c_int);
            let mut params = [
                &mut g as *mut _ as *mut c_void,
                &mut pp as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut ci as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.sm_bwd_fn,
                &mut params,
                (rows as u32).div_ceil(256),
                1,
                256,
                1,
            )?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows,
            cols,
        })
    }

    /// `x̂` por linha (normalizado, eps configurável). `self` é a entrada `x`.
    pub fn ln_xhat(&self, eps: f32) -> Result<CudaTensor<'d>, GpuError> {
        let (rows, cols) = (self.rows, self.cols);
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(rows * cols)?; // residente; into_raw() transfere a posse (free-on-error)
            let (mut x, mut od, mut ri, mut ci, mut e) =
                (self.buf, out_buf.raw(), rows as c_int, cols as c_int, eps);
            let mut params = [
                &mut x as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut ci as *mut _ as *mut c_void,
                &mut e as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.ln_xhat_fn,
                &mut params,
                (rows as u32).div_ceil(256),
                1,
                256,
                1,
            )?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows,
            cols,
        })
    }

    /// Backward (dx) do LayerNorm. `self` = gradiente; `x` = entrada; `gamma` = `[cols]`.
    pub fn ln_grad_x(&self, x: &CudaTensor<'d>, gamma: &[f32], eps: f32) -> Result<CudaTensor<'d>, GpuError> {
        let (rows, cols) = (self.rows, self.cols);
        shape(crate::shape::elementwise("ln_grad_x (gamma)", cols, gamma.len()))?; // auditoria M5
        shape(crate::shape::elementwise("ln_grad_x (x)", rows * cols, x.rows * x.cols))?;
        let buf = unsafe {
            self.dev.bind()?;
            let g_buf = self.dev.upload_buf(gamma)?; // temporário
            let out_buf = self.dev.alloc_buf(rows * cols)?; // residente (devolvido)
            let (mut g, mut xx, mut gm, mut od) = (self.buf, x.buf, g_buf.raw(), out_buf.raw());
            let (mut ri, mut ci, mut e) = (rows as c_int, cols as c_int, eps);
            let mut params = [
                &mut g as *mut _ as *mut c_void,
                &mut xx as *mut _ as *mut c_void,
                &mut gm as *mut _ as *mut c_void,
                &mut od as *mut _ as *mut c_void,
                &mut ri as *mut _ as *mut c_void,
                &mut ci as *mut _ as *mut c_void,
                &mut e as *mut _ as *mut c_void,
            ];
            self.dev.launch(
                self.dev.ln_bwd_dx_fn,
                &mut params,
                (rows as u32).div_ceil(256),
                1,
                256,
                1,
            )?;
            // g_buf libertado no `Drop`; out_buf transfere posse ao tensor residente.
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows,
            cols,
        })
    }

    /// Cópia residente do buffer (device-to-device, sem passar pelo CPU).
    pub fn copy(&self) -> Result<CudaTensor<'d>, GpuError> {
        let n = self.rows * self.cols;
        let buf = unsafe {
            self.dev.bind()?;
            let out_buf = self.dev.alloc_buf(n)?; // residente; into_raw() transfere a posse (free-on-error)
            self.dev.ck(cuMemcpyDtoD_v2(out_buf.raw(), self.buf, n * std::mem::size_of::<f32>()), "cuMemcpyDtoD_v2")?;
            out_buf.into_raw()
        };
        Ok(CudaTensor {
            dev: self.dev,
            buf,
            rows: self.rows,
            cols: self.cols,
        })
    }

    /// Traz os valores de volta para o CPU (row-major).
    pub fn to_vec(&self) -> Result<Vec<f32>, GpuError> {
        unsafe {
            self.dev.bind()?;
            self.dev.download(self.buf, self.rows * self.cols)
        }
    }
}

impl Drop for CudaTensor<'_> {
    fn drop(&mut self) {
        // Num device ENVENENADO (erro sticky anterior) o contexto já não é utilizável: não se volta a
        // chamar o driver — a VRAM do contexto é recuperada quando o processo termina. Fora disso, o
        // erro de um `cuMemFree` no `Drop` não tem para onde ir (e não deve virar pânico).
        unsafe {
            if self.dev.bind().is_ok() {
                let _ = cuMemFree_v2(self.buf);
            }
        }
    }
}

/// Obtém uma função (kernel) do módulo por nome.
unsafe fn get_function(module: CUmodule, name: &str) -> Option<CUfunction> {
    let cname = CString::new(name).ok()?;
    let mut f: CUfunction = ptr::null_mut();
    if cuModuleGetFunction(&mut f, module, cname.as_ptr()) != 0 {
        // O módulo já compilou+carregou — um símbolo de kernel ausente é um DEFEITO de build, não
        // ausência de hardware. Rota ÚNICA de falha-silenciosa: mesmo aviso/estrito que
        // `compile_ptx`/`cuModuleLoadData` acima, via a fonte partilhada.
        cuda_defect_warn(&format!("kernel '{name}' is missing from the compiled module (build defect)"));
        return None;
    }
    Some(f)
}

impl Device for CudaDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_poisoned(&self) -> bool {
        self.poison.is_poisoned()
    }

    fn add(&self, a: &[f32], b: &[f32]) -> Result<Vec<f32>, GpuError> {
        let n = a.len();
        shape(crate::shape::elementwise("add", n, b.len()))?; // auditoria M5
        unsafe {
            self.bind()?;
            let (a_buf, b_buf, out_buf) = (self.upload_buf(a)?, self.upload_buf(b)?, self.alloc_buf(n)?);
            let (mut da, mut db, mut dout) = (a_buf.raw(), b_buf.raw(), out_buf.raw());
            let mut ni = n as c_int;
            let mut params = [
                &mut da as *mut _ as *mut c_void,
                &mut db as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
            ];
            let bx = 256u32;
            self.ck(
                cuLaunchKernel(self.add_fn, (n as u32).div_ceil(bx), 1, 1, bx, 1, 1, 0, ptr::null_mut(), params.as_mut_ptr(), ptr::null_mut()),
                "cuLaunchKernel (add)",
            )?;
            self.ck(cuCtxSynchronize(), "cuCtxSynchronize (add)")?;
            
            self.download(out_buf.raw(), n) // buffers libertados no `Drop` (caminho feliz e de erro)
        }
    }

    fn matmul(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        shape(crate::shape::gemm("matmul", a.len(), b.len(), m, n, k))?; // auditoria M5
        unsafe {
            self.bind()?;
            let (a_buf, b_buf) = (self.upload_buf(a)?, self.upload_buf(b)?);
            // `matmul_into` devolve o buffer de saída num guarda: liberta-se no `Drop` tal como os inputs.
            let out_buf = self.matmul_into(a_buf.raw(), b_buf.raw(), m, n, k)?;
            self.download(out_buf.raw(), m * n) // buffers libertados no `Drop`
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regressão (auditoria de segurança): um OOM do driver é um `Err` com a causa descodificada —
    /// antes era `panic!` e matava o processo — e NÃO envenena o device (não é sticky): a operação
    /// seguinte corre normalmente. Só corre com GPU NVIDIA (job `gpu-cuda` do CI).
    #[test]
    fn oom_do_driver_e_err_e_o_device_continua() {
        let Some(gpu) = CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        // ~4 EiB: nenhuma GPU tem isto — `cuMemAlloc_v2` devolve CUDA_ERROR_OUT_OF_MEMORY.
        let e = unsafe {
            gpu.bind().unwrap();
            gpu.alloc_buf(usize::MAX / 8).err().expect("devia falhar")
        };
        assert!(matches!(e, GpuError::Driver { code: 2, sticky: false, .. }), "{e}");
        assert!(e.to_string().contains("CUDA_ERROR_OUT_OF_MEMORY"));
        assert!(!gpu.is_poisoned());
        assert_eq!(gpu.matmul(&[1.0, 2.0, 3.0, 4.0], &[5.0, 6.0, 7.0, 8.0], 2, 2, 2).unwrap(), vec![19.0, 22.0, 43.0, 50.0]);
    }

    /// Depois de um erro sticky, o device fica envenenado: as chamadas seguintes falham com
    /// `Poisoned` (citando a causa) SEM tocar no driver. Simula-se o erro sticky registando-o.
    #[test]
    fn device_envenenado_falha_todas_as_operacoes_seguintes() {
        let Some(gpu) = CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let t = gpu.tensor(&[1.0, 2.0, 3.0, 4.0], 2, 2).unwrap();
        let _ = gpu.ck(700, "cuCtxSynchronize (simulado)");
        assert!(gpu.is_poisoned());
        for r in [gpu.matmul(&[1.0; 4], &[1.0; 4], 2, 2, 2).map(|_| ()), t.to_vec().map(|_| ()), t.relu().map(|_| ())] {
            let e = r.unwrap_err();
            assert!(matches!(e, GpuError::Poisoned { .. }), "{e}");
            assert!(e.to_string().contains("CUDA_ERROR_ILLEGAL_ADDRESS"));
        }
        drop(t); // o Drop num device envenenado não toca no driver nem entra em pânico
    }
}
