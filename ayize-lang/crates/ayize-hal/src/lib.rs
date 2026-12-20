//! Hardware Abstraction Layer (HAL) da Ayize.
//!
//! Define o contrato `Device` e a implementação `CpuDevice` (o piso garantido).
//! Um device GPU **real e portável** (via `wgpu`) entra com a feature `gpu-wgpu`; o backend **CUDA**
//! (NVIDIA, FFI direto à driver API + NVRTC, zero crates) entra com `gpu-cuda`. Ambos implementam
//! kernels de produção AEP-20 (matmul+bias+act, flash-attention, softmax+CE, int8 GEMM, paged-attn).
//! A selecção em runtime degrada elegantemente CUDA → wgpu → CPU.

pub mod detect;
/// Erros de device como valores (`GpuError`), descodificação CUDA e envenenamento — sempre compilado.
pub mod error;
/// Validação de formas antes dos kernels de device (auditoria M5) — Rust puro, sempre compilado.
pub mod shape;
pub use detect::{detect, Caps};
pub use error::GpuError;

/// `(dQ, dK, dV)` devolvidos pelo backward da flash-attention (CUDA e wgpu).
pub type AttnGrads = (Vec<f32>, Vec<f32>, Vec<f32>);

#[cfg(feature = "gpu-wgpu")]
pub mod wgpu_device;
#[cfg(feature = "gpu-wgpu")]
pub use wgpu_device::{DeviceTensor, WgpuDevice};

#[cfg(feature = "gpu-cuda")]
pub mod cuda_device;
#[cfg(feature = "gpu-cuda")]
pub use cuda_device::{CudaDevice, CudaTensor};

/// Um dispositivo de computação. CPU, GPU ou NPU implementam isto.
/// `Send + Sync` para poder viver num singleton global (`OnceLock`) — o padrão para
/// um contexto GPU partilhado, sem recriar o device a cada chamada nem correr o
/// `Drop` do wgpu ao sair de uma thread (que tocaria em TLS já destruído).
///
/// **Falível de raiz** (auditoria de segurança): uma forma inválida, um OOM ou um erro do driver
/// chegam ao chamador como `Err(GpuError)` — nunca como pânico. Ver [`error`] para a semântica de
/// envenenamento depois de um erro fatal do device.
pub trait Device: Send + Sync {
    fn name(&self) -> &str;
    /// Soma elemento-a-elemento (`a.len() == b.len()`, senão `Err(GpuError::Shape)`).
    fn add(&self, a: &[f32], b: &[f32]) -> Result<Vec<f32>, GpuError>;
    /// Multiplicação de matrizes: `a` é m×k, `b` é k×n, resultado m×n (row-major). Comprimentos
    /// que não batem com `m`/`n`/`k` ⇒ `Err(GpuError::Shape)`.
    fn matmul(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError>;
    /// `true` se o device ficou inutilizável depois de um erro fatal (ver [`error::Poison`]). O CPU
    /// nunca fica.
    fn is_poisoned(&self) -> bool {
        false
    }
}

/// O device de CPU — sempre disponível. Os kernels (`add`/`matmul`) são **escalares**,
/// por isso o nome diz `cpu(scalar)` — honesto. As ISAs detectadas (`avx2`/`avx512`)
/// são anotadas como *disponíveis mas ainda não usadas*: kernels SIMD são trabalho
/// futuro, e o nome não deve afirmar uma aceleração que não acontece.
pub struct CpuDevice {
    name: String,
}

impl CpuDevice {
    pub fn new(caps: &Caps) -> Self {
        // O kernel é escalar — o nome reflecte o que CORRE, não o que o CPU suporta.
        let name = if caps.avx512 {
            "cpu(scalar; avx512 available, unused)"
        } else if caps.avx2 {
            "cpu(scalar; avx2 available, unused)"
        } else {
            "cpu(scalar)"
        };
        Self { name: name.to_string() }
    }
}

impl Device for CpuDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn add(&self, a: &[f32], b: &[f32]) -> Result<Vec<f32>, GpuError> {
        // Antes, `zip` truncava em silêncio para o operando mais curto.
        error::shape(shape::elementwise("add", a.len(), b.len()))?;
        Ok(a.iter().zip(b).map(|(x, y)| x + y).collect())
    }

    fn matmul(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Result<Vec<f32>, GpuError> {
        // Antes, comprimentos curtos davam pânico de índice; agora `Err` (mesmo contrato da GPU).
        error::shape(shape::gemm("matmul", a.len(), b.len(), m, n, k))?;
        let mut out = vec![0.0f32; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc = 0.0f32;
                for p in 0..k {
                    acc += a[i * k + p] * b[p * n + j];
                }
                out[i * n + j] = acc;
            }
        }
        Ok(out)
    }
}

/// Selecção em runtime: o melhor device disponível, com fallback garantido p/ CPU.
/// Ordem: CUDA (`gpu-cuda`) → wgpu (`gpu-wgpu`) → CPU. Cada backend só é tentado se a sua feature
/// estiver compilada E o device existir; caso contrário degrada para o seguinte.
pub fn best_device() -> Box<dyn Device> {
    // CUDA (NVIDIA) primeiro — performance máxima quando disponível.
    #[cfg(feature = "gpu-cuda")]
    if let Some(gpu) = cuda_device::CudaDevice::try_new() {
        return Box::new(gpu);
    }
    // Depois o wgpu portável (Vulkan/Metal/DX) ou um adapter por software.
    #[cfg(feature = "gpu-wgpu")]
    if let Some(gpu) = wgpu_device::WgpuDevice::try_new() {
        return Box::new(gpu);
    }
    Box::new(CpuDevice::new(&detect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matmul_2x2() {
        // [[1,2],[3,4]] @ [[5,6],[7,8]] = [[19,22],[43,50]]
        let a = [1.0, 2.0, 3.0, 4.0];
        let b = [5.0, 6.0, 7.0, 8.0];
        let dev = CpuDevice::new(&Caps::default());
        assert_eq!(dev.matmul(&a, &b, 2, 2, 2).unwrap(), vec![19.0, 22.0, 43.0, 50.0]);
    }

    #[test]
    fn matmul_nao_quadrada() {
        // (2x3) @ (3x2) = (2x2)
        let a = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]; // 2x3
        let b = [7.0, 8.0, 9.0, 10.0, 11.0, 12.0]; // 3x2
        let dev = CpuDevice::new(&Caps::default());
        // linha0: [1*7+2*9+3*11, 1*8+2*10+3*12] = [58, 64]
        // linha1: [4*7+5*9+6*11, 4*8+5*10+6*12] = [139, 154]
        assert_eq!(dev.matmul(&a, &b, 2, 2, 3).unwrap(), vec![58.0, 64.0, 139.0, 154.0]);
    }

    #[test]
    fn soma_elemento_a_elemento() {
        let dev = CpuDevice::new(&Caps::default());
        assert_eq!(dev.add(&[1.0, 2.0, 3.0], &[10.0, 20.0, 30.0]).unwrap(), vec![11.0, 22.0, 33.0]);
    }

    #[cfg(not(any(feature = "gpu-wgpu", feature = "gpu-cuda")))]
    #[test]
    fn best_device_e_sempre_cpu_garantido() {
        // Sem nenhum backend GPU compilado, o melhor device é SEMPRE o CPU (garantia de fallback).
        // Com `gpu-wgpu`/`gpu-cuda` e hardware presente, `best_device` escolhe a GPU — daí o gate.
        let dev = best_device();
        assert!(dev.name().starts_with("cpu"));
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_matmul_igual_ao_cpu() {
        // A matmul da GPU tem de bater com a do CPU. Corre num adapter por software
        // (Lavapipe) quando não há GPU física — valida o caminho de compute real.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let cpu = CpuDevice::new(&detect());
        let (m, k, n) = (3usize, 4usize, 2usize);
        let a: Vec<f32> = (0..m * k).map(|i| i as f32 * 0.5 - 1.0).collect();
        let b: Vec<f32> = (0..k * n).map(|i| i as f32 * 0.25).collect();
        let g = gpu.matmul(&a, &b, m, n, k).unwrap();
        let c = cpu.matmul(&a, &b, m, n, k).unwrap();
        assert_eq!(g.len(), c.len());
        for (x, y) in g.iter().zip(&c) {
            assert!((x - y).abs() < 1e-4, "gpu {x} vs cpu {y}");
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_matmul_bias_act_fundido_igual_ao_cpu() {
        // Kernel FUNDIDO (AEP-20): act(A@B + bias) num launch == matmul+bias+act no CPU, para
        // todas as activações (0=none, 1=relu, 2=gelu). Adapter por software (Lavapipe) se preciso.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let cpu = CpuDevice::new(&detect());
        let (m, k, n) = (3usize, 4usize, 2usize);
        let a: Vec<f32> = (0..m * k).map(|i| i as f32 * 0.3 - 1.0).collect();
        let b: Vec<f32> = (0..k * n).map(|i| i as f32 * 0.2 - 0.5).collect();
        let bias: Vec<f32> = (0..n).map(|i| i as f32 * 0.7 - 0.3).collect();
        let gelu = |x: f32| {
            let inner = 0.797_884_6 * (x + 0.044715 * x * x * x);
            0.5 * x * (1.0 + inner.tanh())
        };
        for act in 0u32..3 {
            let got = gpu.matmul_bias_act(&a, &b, &bias, m, n, k, act).unwrap();
            // referência CPU: matmul → +bias (por coluna) → activação.
            let mm = cpu.matmul(&a, &b, m, n, k).unwrap();
            let mut want = vec![0.0f32; m * n];
            for r in 0..m {
                for c in 0..n {
                    let v = mm[r * n + c] + bias[c];
                    want[r * n + c] = match act {
                        1 => v.max(0.0),
                        2 => gelu(v),
                        _ => v,
                    };
                }
            }
            assert_eq!(got.len(), want.len());
            for (x, y) in got.iter().zip(&want) {
                assert!((x - y).abs() < 1e-4, "act {act}: fundido {x} vs cpu {y}");
            }
        }
    }

    #[cfg(any(feature = "gpu-wgpu", feature = "gpu-cuda"))]
    fn bmm_cpu_ref(a: &[f32], b: &[f32], batch: usize, m: usize, n: usize, k: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; batch * m * n];
        for bi in 0..batch {
            for i in 0..m {
                for j in 0..n {
                    let mut acc = 0.0f32;
                    for p in 0..k {
                        acc += a[bi * m * k + i * k + p] * b[bi * k * n + p * n + j];
                    }
                    out[bi * m * n + i * n + j] = acc;
                }
            }
        }
        out
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_bmm_igual_ao_cpu() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (batch, m, n, k) = (3usize, 4usize, 5usize, 6usize);
        let a: Vec<f32> = (0..batch * m * k).map(|i| (i as f32 * 0.13).sin()).collect();
        let b: Vec<f32> = (0..batch * k * n).map(|i| (i as f32 * 0.07).cos()).collect();
        let got = gpu.batched_matmul(&a, &b, batch, m, n, k).unwrap();
        let want = bmm_cpu_ref(&a, &b, batch, m, n, k);
        for (x, y) in got.iter().zip(&want) {
            assert!((x - y).abs() < 1e-4, "bmm {x} vs {y}");
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_bmm_igual_ao_cpu() {
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (batch, m, n, k) = (3usize, 4usize, 5usize, 6usize);
        let a: Vec<f32> = (0..batch * m * k).map(|i| (i as f32 * 0.13).sin()).collect();
        let b: Vec<f32> = (0..batch * k * n).map(|i| (i as f32 * 0.07).cos()).collect();
        let got = gpu.batched_matmul(&a, &b, batch, m, n, k).unwrap();
        let want = bmm_cpu_ref(&a, &b, batch, m, n, k);
        for (x, y) in got.iter().zip(&want) {
            assert!((x - y).abs() < 1e-4, "bmm {x} vs {y}");
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_flash_attention_igual_ao_naive() {
        // Flash-attention (sem materializar S×S) == atenção ingénua softmax(QKᵀ·scale)V no CPU,
        // com e sem máscara causal. Adapter por software (Lavapipe) se preciso.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (s, d) = (5usize, 4usize);
        let scale = 1.0f32 / (d as f32).sqrt();
        let q: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.11).sin()).collect();
        let k: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.07).cos()).collect();
        let v: Vec<f32> = (0..s * d).map(|i| i as f32 * 0.05 - 0.3).collect();
        // referência ingénua no CPU.
        let naive = |causal: bool| -> Vec<f32> {
            let mut out = vec![0.0f32; s * d];
            for i in 0..s {
                let last = if causal { i + 1 } else { s };
                let mut scores = vec![0.0f32; last];
                for (j, sc) in scores.iter_mut().enumerate() {
                    let mut dot = 0.0;
                    for t in 0..d {
                        dot += q[i * d + t] * k[j * d + t];
                    }
                    *sc = dot * scale;
                }
                let mx = scores.iter().cloned().fold(f32::MIN, f32::max);
                let exps: Vec<f32> = scores.iter().map(|x| (x - mx).exp()).collect();
                let sum: f32 = exps.iter().sum();
                for t in 0..d {
                    let mut acc = 0.0;
                    for (j, e) in exps.iter().enumerate() {
                        acc += (e / sum) * v[j * d + t];
                    }
                    out[i * d + t] = acc;
                }
            }
            out
        };
        for causal in [false, true] {
            let got = gpu.flash_attention(&q, &k, &v, s, d, scale, causal).unwrap();
            let want = naive(causal);
            assert_eq!(got.len(), want.len());
            for (x, y) in got.iter().zip(&want) {
                assert!((x - y).abs() < 1e-4, "causal={causal}: flash {x} vs naive {y}");
            }
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_paged_attention_igual_a_flash_contigua() {
        // Paged flash-attention (cache K/V em blocos físicos NÃO-contíguos, via block_table) ==
        // flash-attention contígua sobre os mesmos K/V. Espalhamos os blocos lógicos por blocos
        // físicos baralhados — se a indireção da tabela estiver certa, o resultado é idêntico.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (s, d, bs) = (6usize, 4usize, 2usize); // 3 blocos lógicos de 2 posições
        let scale = 1.0f32 / (d as f32).sqrt();
        let q: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.11).sin()).collect();
        let k: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.07).cos()).collect();
        let v: Vec<f32> = (0..s * d).map(|i| i as f32 * 0.05 - 0.3).collect();
        // Layout físico baralhado: bloco lógico 0→físico 4, 1→1, 2→3 (5 blocos físicos no total).
        let phys = [4u32, 1u32, 3u32];
        let num_blocks = 5usize;
        let mut kc = vec![0.0f32; num_blocks * bs * d];
        let mut vc = vec![0.0f32; num_blocks * bs * d];
        for (lb, &pb) in phys.iter().enumerate() {
            for off in 0..bs {
                let logical = lb * bs + off;
                let slot = (pb as usize * bs + off) * d;
                kc[slot..slot + d].copy_from_slice(&k[logical * d..logical * d + d]);
                vc[slot..slot + d].copy_from_slice(&v[logical * d..logical * d + d]);
            }
        }
        for causal in [false, true] {
            let contig = gpu.flash_attention(&q, &k, &v, s, d, scale, causal).unwrap();
            let paged = gpu.flash_attention_paged(&q, &kc, &vc, &phys, s, d, bs, scale, causal).unwrap();
            assert_eq!(paged.len(), contig.len());
            for (x, y) in paged.iter().zip(&contig) {
                assert!((x - y).abs() < 1e-4, "causal={causal}: paged {x} vs contígua {y}");
            }
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_flash_attention_backward_igual_ao_cpu() {
        // Backward da flash-attention no wgpu (dQ/dK/dV por recomputação) == backward analítico CPU.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (s, d) = (5usize, 4usize);
        let scale = 1.0f32 / (d as f32).sqrt();
        let q: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.11).sin()).collect();
        let k: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.07).cos()).collect();
        let v: Vec<f32> = (0..s * d).map(|i| i as f32 * 0.05 - 0.3).collect();
        let dpo: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.09).cos() * 0.5).collect();
        for causal in [false, true] {
            // referência CPU (forward O + backward analítico).
            let mut o = vec![0.0f32; s * d];
            let (mut dq, mut dk, mut dv) = (vec![0.0f32; s * d], vec![0.0f32; s * d], vec![0.0f32; s * d]);
            for i in 0..s {
                let last = if causal { i + 1 } else { s };
                let mut sco = vec![0.0f32; last];
                for (j, sc) in sco.iter_mut().enumerate() {
                    let mut dot = 0.0;
                    for t in 0..d {
                        dot += q[i * d + t] * k[j * d + t];
                    }
                    *sc = dot * scale;
                }
                let mx = sco.iter().cloned().fold(f32::MIN, f32::max);
                let ex: Vec<f32> = sco.iter().map(|x| (x - mx).exp()).collect();
                let sm: f32 = ex.iter().sum();
                let p: Vec<f32> = ex.iter().map(|x| x / sm).collect();
                for t in 0..d {
                    for (j, &pj) in p.iter().enumerate() {
                        o[i * d + t] += pj * v[j * d + t];
                    }
                }
                let di: f32 = (0..d).map(|t| dpo[i * d + t] * o[i * d + t]).sum();
                for (j, &pj) in p.iter().enumerate() {
                    let dpij: f32 = (0..d).map(|t| dpo[i * d + t] * v[j * d + t]).sum();
                    let ds = pj * (dpij - di);
                    for t in 0..d {
                        dv[j * d + t] += pj * dpo[i * d + t];
                        dq[i * d + t] += scale * ds * k[j * d + t];
                        dk[j * d + t] += scale * ds * q[i * d + t];
                    }
                }
            }
            let (gq, gk, gv) = gpu.flash_attention_backward(&q, &k, &v, &o, &dpo, s, d, scale, causal).unwrap();
            for (got, want) in gq.iter().zip(&dq) {
                assert!((got - want).abs() < 1e-3, "causal={causal}: dQ {got} vs {want}");
            }
            for (got, want) in gk.iter().zip(&dk) {
                assert!((got - want).abs() < 1e-3, "causal={causal}: dK {got} vs {want}");
            }
            for (got, want) in gv.iter().zip(&dv) {
                assert!((got - want).abs() < 1e-3, "causal={causal}: dV {got} vs {want}");
            }
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_kernels_sao_deterministas() {
        // Pilar da Ayize: as reduções na GPU TÊM de ser reprodutíveis. Os kernels de produção usam
        // um thread por elemento de saída com acumulação SEQUENCIAL (sem atomics/ordem não-determinista)
        // → correr 2× dá BIT-A-BIT o mesmo resultado.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (m, k, n) = (4usize, 6usize, 3usize);
        let a: Vec<f32> = (0..m * k).map(|i| (i as f32 * 0.13).sin()).collect();
        let b: Vec<f32> = (0..k * n).map(|i| (i as f32 * 0.09).cos()).collect();
        let bias: Vec<f32> = (0..n).map(|i| i as f32 * 0.2).collect();
        assert_eq!(gpu.matmul(&a, &b, m, n, k).unwrap(), gpu.matmul(&a, &b, m, n, k).unwrap());
        assert_eq!(
            gpu.matmul_bias_act(&a, &b, &bias, m, n, k, 2).unwrap(),
            gpu.matmul_bias_act(&a, &b, &bias, m, n, k, 2).unwrap()
        );
        let scale = 1.0f32 / (k as f32).sqrt();
        let qa: Vec<f32> = (0..m * k).map(|i| (i as f32 * 0.05).sin()).collect();
        assert_eq!(
            gpu.flash_attention(&qa, &qa, &qa, m, k, scale, true).unwrap(),
            gpu.flash_attention(&qa, &qa, &qa, m, k, scale, true).unwrap()
        );
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_kernels_sao_deterministas() {
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (m, k, n) = (4usize, 6usize, 3usize);
        let a: Vec<f32> = (0..m * k).map(|i| (i as f32 * 0.13).sin()).collect();
        let b: Vec<f32> = (0..k * n).map(|i| (i as f32 * 0.09).cos()).collect();
        let bias: Vec<f32> = (0..n).map(|i| i as f32 * 0.2).collect();
        assert_eq!(
            gpu.matmul_bias_act(&a, &b, &bias, m, n, k, 2).unwrap(),
            gpu.matmul_bias_act(&a, &b, &bias, m, n, k, 2).unwrap()
        );
        let scale = 1.0f32 / (k as f32).sqrt();
        let qa: Vec<f32> = (0..m * k).map(|i| (i as f32 * 0.05).sin()).collect();
        assert_eq!(
            gpu.flash_attention(&qa, &qa, &qa, m, k, scale, true).unwrap(),
            gpu.flash_attention(&qa, &qa, &qa, m, k, scale, true).unwrap()
        );
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_int8_gemm_igual_ao_cpu() {
        // GEMM int8 quantizado: out = (A_i8 @ B_i8)·scale. Para inteiros pequenos e scale=1, é EXACTO
        // face à matmul i32 no CPU; com scale arbitrário, == (A@B)·scale.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (m, k, n) = (3usize, 4usize, 2usize);
        let a: Vec<i8> = (0..m * k).map(|i| (i as i8 % 7) - 3).collect();
        let b: Vec<i8> = (0..k * n).map(|i| (i as i8 % 5) - 2).collect();
        let scale = 0.25f32;
        let got = gpu.int8_gemm(&a, &b, m, n, k, scale).unwrap();
        for r in 0..m {
            for c in 0..n {
                let mut acc = 0i32;
                for p in 0..k {
                    acc += i32::from(a[r * k + p]) * i32::from(b[p * n + c]);
                }
                let want = acc as f32 * scale;
                assert!((got[r * n + c] - want).abs() < 1e-5, "int8 gemm {} vs {want}", got[r * n + c]);
            }
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_int8_gemm_packed_igual_ao_cpu() {
        // GEMM int8 PACKED (4×int8/int32, desempacotado por aritmética) na RTX == matmul i32 · scale
        // no CPU (exato). k múltiplo de 4. Valida o empacotamento (A direto + B transposta).
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (m, k, n) = (3usize, 8usize, 4usize); // k % 4 == 0
        let a: Vec<i8> = (0..m * k).map(|i| (i as i8 % 7) - 3).collect();
        let b: Vec<i8> = (0..k * n).map(|i| (i as i8 % 5) - 2).collect();
        let scale = 0.5f32;
        let got = gpu.int8_gemm_packed(&a, &b, m, n, k, scale).unwrap();
        for r in 0..m {
            for c in 0..n {
                let mut acc = 0i32;
                for p in 0..k {
                    acc += i32::from(a[r * k + p]) * i32::from(b[p * n + c]);
                }
                assert!((got[r * n + c] - acc as f32 * scale).abs() < 1e-5, "dp4a int8 {} vs {}", got[r * n + c], acc as f32 * scale);
            }
        }
        // e tem de bater o caminho int8 não-packed.
        let plain = gpu.int8_gemm(&a, &b, m, n, k, scale).unwrap();
        for (x, y) in got.iter().zip(&plain) {
            assert!((x - y).abs() < 1e-6, "packed vs plain int8");
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_matmul_f16_proximo_do_cpu_f64() {
        // AEP-0024: GEMM de precisão mista f16 (arredonda entradas a half, acumula f32). O resultado
        // tem de bater com a referência CPU f64 dentro da tolerância f16 (~1e-2 relativo) — prova que
        // o caminho de precisão mista corre correto no acelerador.
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (m, k, n) = (4usize, 5usize, 3usize);
        let a: Vec<f32> = (0..m * k).map(|i| 0.1 + (i as f32) * 0.07).collect();
        let b: Vec<f32> = (0..k * n).map(|i| -0.3 + (i as f32) * 0.05).collect();
        let got = gpu.matmul_f16(&a, &b, m, n, k).unwrap();
        for r in 0..m {
            for c in 0..n {
                let mut acc = 0.0f64; // referência f64
                for p in 0..k {
                    acc += a[r * k + p] as f64 * b[p * n + c] as f64;
                }
                let tol = 1e-2 * acc.abs().max(1.0);
                assert!(
                    (got[r * n + c] as f64 - acc).abs() < tol,
                    "cuda matmul_f16 [{r},{c}]: got {} vs f64 {acc}",
                    got[r * n + c]
                );
            }
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_matmul_bf16_proximo_do_cpu_f64() {
        // AEP-0024: GEMM bf16 (8 expoente, 7 mantissa). Mais grosso que f16 → tolerância maior (~5e-2).
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (m, k, n) = (4usize, 5usize, 3usize);
        let a: Vec<f32> = (0..m * k).map(|i| 0.1 + (i as f32) * 0.07).collect();
        let b: Vec<f32> = (0..k * n).map(|i| -0.3 + (i as f32) * 0.05).collect();
        let got = gpu.matmul_bf16(&a, &b, m, n, k).unwrap();
        for r in 0..m {
            for c in 0..n {
                let mut acc = 0.0f64;
                for p in 0..k {
                    acc += a[r * k + p] as f64 * b[p * n + c] as f64;
                }
                let tol = 5e-2 * acc.abs().max(1.0);
                assert!((got[r * n + c] as f64 - acc).abs() < tol, "cuda matmul_bf16 [{r},{c}]");
            }
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_int8_gemm_igual_ao_cpu() {
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (m, k, n) = (3usize, 4usize, 2usize);
        let a: Vec<i8> = (0..m * k).map(|i| (i as i8 % 7) - 3).collect();
        let b: Vec<i8> = (0..k * n).map(|i| (i as i8 % 5) - 2).collect();
        let scale = 0.25f32;
        let got = gpu.int8_gemm(&a, &b, m, n, k, scale).unwrap();
        for r in 0..m {
            for c in 0..n {
                let mut acc = 0i32;
                for p in 0..k {
                    acc += i32::from(a[r * k + p]) * i32::from(b[p * n + c]);
                }
                assert!((got[r * n + c] - acc as f32 * scale).abs() < 1e-5, "cuda int8 gemm");
            }
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_softmax_cross_entropy_fundido_igual_ao_cpu() {
        // Softmax+CE fundido: loss = -log(p[target]) e grad = softmax - onehot, == CPU.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let (rows, vocab) = (3usize, 5usize);
        let logits: Vec<f32> = (0..rows * vocab).map(|i| (i as f32 * 0.21).sin() * 2.0).collect();
        let targets = [0usize, 4, 2];
        let (loss, grad) = gpu.softmax_cross_entropy(&logits, &targets, rows, vocab).unwrap();
        // referência CPU.
        for r in 0..rows {
            let base = r * vocab;
            let mx = (0..vocab).map(|c| logits[base + c]).fold(f32::MIN, f32::max);
            let exps: Vec<f32> = (0..vocab).map(|c| (logits[base + c] - mx).exp()).collect();
            let sum: f32 = exps.iter().sum();
            let want_loss = -((exps[targets[r]] / sum).ln());
            assert!((loss[r] - want_loss).abs() < 1e-4, "loss {} vs {want_loss}", loss[r]);
            for c in 0..vocab {
                let p = exps[c] / sum;
                let want = p - if c == targets[r] { 1.0 } else { 0.0 };
                assert!((grad[base + c] - want).abs() < 1e-4, "grad {} vs {want}", grad[base + c]);
            }
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn matmul_residente_encadeado() {
        // A @ B @ C com o intermédio B@C a ficar RESIDENTE na GPU (sem download).
        // C é a identidade → B@C = B → A@B = [[19,22],[43,50]].
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let a = [1.0f32, 2.0, 3.0, 4.0];
        let b = [5.0f32, 6.0, 7.0, 8.0];
        let ident = [1.0f32, 0.0, 0.0, 1.0];
        let (ba, bb, bc) = (gpu.upload(&a), gpu.upload(&b), gpu.upload(&ident));
        // B@C fica na GPU e é entrada directa da matmul seguinte (sem voltar ao CPU).
        let bc_res = gpu.matmul_into(&bb, &bc, 2, 2, 2).unwrap();
        let abc = gpu.matmul_into(&ba, &bc_res, 2, 2, 2).unwrap();
        let got = gpu.read(&abc, 4).unwrap();
        for (x, y) in got.iter().zip(&[19.0f32, 22.0, 43.0, 50.0]) {
            assert!((x - y).abs() < 1e-3, "{x} vs {y}");
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_composavel_residente() {
        // `DeviceTensor`: A @ B @ C com a API composável; os intermédios ficam na GPU.
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let a = gpu.tensor(&[1.0, 2.0, 3.0, 4.0], 2, 2).unwrap();
        let b = gpu.tensor(&[5.0, 6.0, 7.0, 8.0], 2, 2).unwrap();
        let ident = gpu.tensor(&[1.0, 0.0, 0.0, 1.0], 2, 2).unwrap();
        // a.matmul(&b).unwrap().matmul(&ident).unwrap() — cada passo devolve um tensor residente.
        let got = a.matmul(&b).unwrap().matmul(&ident).unwrap().to_vec().unwrap();
        for (x, y) in got.iter().zip(&[19.0f32, 22.0, 43.0, 50.0]) {
            assert!((x - y).abs() < 1e-3, "{x} vs {y}");
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_add_relu_transpose() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        // forward de uma "camada": relu(x + b) no device, tudo residente.
        let x = gpu.tensor(&[1.0, -2.0, 3.0, -4.0], 2, 2).unwrap();
        let bias = gpu.tensor(&[0.5, 0.5, 0.5, 0.5], 2, 2).unwrap();
        let y = x.add(&bias).unwrap().relu().unwrap().to_vec().unwrap();
        // (1.5, -1.5, 3.5, -3.5) → relu → (1.5, 0, 3.5, 0)
        assert_eq!(y, vec![1.5, 0.0, 3.5, 0.0]);
        // transposta de uma matriz não-quadrada (2×3 → 3×2).
        let m = gpu.tensor(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 2, 3).unwrap();
        let t = m.transpose().unwrap();
        assert_eq!((t.rows, t.cols), (3, 2));
        assert_eq!(t.to_vec().unwrap(), vec![1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_softmax_layernorm() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        // softmax por linha: 2 linhas iguais [1,2,3] → cada → ~[0.0900, 0.2447, 0.6652].
        let s = gpu.tensor(&[1.0, 2.0, 3.0, 1.0, 2.0, 3.0], 2, 3).unwrap().softmax().unwrap().to_vec().unwrap();
        let want = [0.09003057, 0.24472847, 0.66524096];
        for r in 0..2 {
            let mut sum = 0.0;
            for j in 0..3 {
                let v = s[r * 3 + j];
                sum += v;
                assert!((v - want[j]).abs() < 1e-4, "softmax {v} vs {}", want[j]);
            }
            assert!((sum - 1.0).abs() < 1e-4); // cada linha soma 1
        }
        // layernorm de [1,2,3]: média 2, var 2/3 → (x-2)/sqrt(2/3+eps) ≈ [-1.2247, 0, 1.2247].
        let l = gpu.tensor(&[1.0, 2.0, 3.0], 1, 3).unwrap().layernorm().unwrap().to_vec().unwrap();
        for (v, w) in l.iter().zip(&[-1.2247356f32, 0.0, 1.2247356]) {
            assert!((v - w).abs() < 1e-3, "layernorm {v} vs {w}");
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_gelu() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        // GELU (aprox. tanh): bate a fórmula no CPU. gelu(0)=0, gelu(grande)≈x, gelu(-grande)≈0.
        let xs = [-3.0f32, -1.0, 0.0, 0.5, 1.0, 3.0];
        let g = gpu.tensor(&xs, 1, xs.len()).unwrap().gelu().unwrap().to_vec().unwrap();
        let cpu = |x: f32| {
            let inner = 0.7978846 * (x + 0.044715 * x * x * x);
            0.5 * x * (1.0 + inner.tanh())
        };
        for (got, &x) in g.iter().zip(&xs) {
            assert!((got - cpu(x)).abs() < 1e-4, "gelu({x}) {got} vs {}", cpu(x));
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_relu_gelu_grad() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        let xs = [-2.0f32, -0.5, 0.0, 0.7, 3.0];
        let gs = [1.0f32, 2.0, -1.0, 0.5, -3.0]; // gradiente a montante
        let (gt, xt) = (gpu.tensor(&gs, 1, 5).unwrap(), gpu.tensor(&xs, 1, 5).unwrap());
        // relu_grad = g·(x>0)
        let r = gt.relu_grad(&xt).unwrap().to_vec().unwrap();
        for i in 0..5 {
            let want = if xs[i] > 0.0 { gs[i] } else { 0.0 };
            assert!((r[i] - want).abs() < 1e-5, "relu_grad {} vs {want}", r[i]);
        }
        // gelu_grad = g·gelu'(x)
        let gg = gt.gelu_grad(&xt).unwrap().to_vec().unwrap();
        let dgelu = |x: f32| {
            let inner = 0.7978846 * (x + 0.044715 * x * x * x);
            let t = inner.tanh();
            let dinner = 0.7978846 * (1.0 + 3.0 * 0.044715 * x * x);
            0.5 * (1.0 + t) + 0.5 * x * (1.0 - t * t) * dinner
        };
        for i in 0..5 {
            let want = gs[i] * dgelu(xs[i]);
            assert!((gg[i] - want).abs() < 1e-4, "gelu_grad {} vs {want}", gg[i]);
        }
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_softmax_grad_e_copy() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        // softmax_grad por linha: out_j = p_j·(g_j − Σ g_k p_k).
        let p = [0.2f32, 0.3, 0.5]; // 1 linha (já normalizada)
        let g = [1.0f32, 0.0, -1.0];
        let out = gpu.tensor(&g, 1, 3).unwrap().softmax_grad(&gpu.tensor(&p, 1, 3).unwrap()).unwrap().to_vec().unwrap();
        let dot: f32 = (0..3).map(|j| g[j] * p[j]).sum();
        for j in 0..3 {
            let want = p[j] * (g[j] - dot);
            assert!((out[j] - want).abs() < 1e-5, "softmax_grad {} vs {want}", out[j]);
        }
        // copy: duplica o buffer na GPU (mesmos valores, buffer independente).
        let src = gpu.tensor(&[1.0, 2.0, 3.0, 4.0], 2, 2).unwrap();
        assert_eq!(src.copy().unwrap().to_vec().unwrap(), vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn device_tensor_layernorm_affine() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        // y = gamma·x̂ + beta. Linha [1,2,3]: x̂≈[-1.2247,0,1.2247]; gamma=[2,1,0.5], beta=[0.1,0,-0.1].
        let y = gpu.tensor(&[1.0, 2.0, 3.0], 1, 3).unwrap().layernorm_affine(&[2.0, 1.0, 0.5], &[0.1, 0.0, -0.1], 1e-5).unwrap().to_vec().unwrap();
        let xhat = [-1.2247356f32, 0.0, 1.2247356];
        let (gamma, beta) = ([2.0f32, 1.0, 0.5], [0.1f32, 0.0, -0.1]);
        for j in 0..3 {
            let want = xhat[j] * gamma[j] + beta[j];
            assert!((y[j] - want).abs() < 2e-3, "ln_affine {} vs {want}", y[j]);
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_kernels_fundidos_iguais_ao_cpu() {
        // Paridade CUDA (na RTX real) dos 3 kernels de produção (AEP-20) com a referência CPU.
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let cpu = CpuDevice::new(&detect());
        // (1) matmul + bias + act.
        let (m, k, n) = (3usize, 4usize, 2usize);
        let a: Vec<f32> = (0..m * k).map(|i| i as f32 * 0.3 - 1.0).collect();
        let b: Vec<f32> = (0..k * n).map(|i| i as f32 * 0.2 - 0.5).collect();
        let bias: Vec<f32> = (0..n).map(|i| i as f32 * 0.7 - 0.3).collect();
        let gelu = |x: f32| {
            let inner = 0.797_884_6 * (x + 0.044715 * x * x * x);
            0.5 * x * (1.0 + inner.tanh())
        };
        for act in 0u32..3 {
            let got = gpu.matmul_bias_act(&a, &b, &bias, m, n, k, act).unwrap();
            let mm = cpu.matmul(&a, &b, m, n, k).unwrap();
            for r in 0..m {
                for c in 0..n {
                    let v = mm[r * n + c] + bias[c];
                    let want = match act {
                        1 => v.max(0.0),
                        2 => gelu(v),
                        _ => v,
                    };
                    assert!((got[r * n + c] - want).abs() < 1e-3, "cuda mm_bias_act act{act}");
                }
            }
        }
        // (2) flash-attention == naive.
        let (s, d) = (5usize, 4usize);
        let scale = 1.0f32 / (d as f32).sqrt();
        let q: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.11).sin()).collect();
        let kk: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.07).cos()).collect();
        let vv: Vec<f32> = (0..s * d).map(|i| i as f32 * 0.05 - 0.3).collect();
        for causal in [false, true] {
            let got = gpu.flash_attention(&q, &kk, &vv, s, d, scale, causal).unwrap();
            for i in 0..s {
                let last = if causal { i + 1 } else { s };
                let mut sco = vec![0.0f32; last];
                for (j, sc) in sco.iter_mut().enumerate() {
                    let mut dot = 0.0;
                    for t in 0..d {
                        dot += q[i * d + t] * kk[j * d + t];
                    }
                    *sc = dot * scale;
                }
                let mx = sco.iter().cloned().fold(f32::MIN, f32::max);
                let ex: Vec<f32> = sco.iter().map(|x| (x - mx).exp()).collect();
                let sm: f32 = ex.iter().sum();
                for t in 0..d {
                    let mut acc = 0.0;
                    for (j, e) in ex.iter().enumerate() {
                        acc += (e / sm) * vv[j * d + t];
                    }
                    assert!((got[i * d + t] - acc).abs() < 1e-3, "cuda flash causal={causal}");
                }
            }
        }
        // (3) softmax + cross-entropy fundido.
        let (rows, vocab) = (3usize, 5usize);
        let logits: Vec<f32> = (0..rows * vocab).map(|i| (i as f32 * 0.21).sin() * 2.0).collect();
        let targets = [0usize, 4, 2];
        let (loss, grad) = gpu.softmax_cross_entropy(&logits, &targets, rows, vocab).unwrap();
        for r in 0..rows {
            let base = r * vocab;
            let mx = (0..vocab).map(|c| logits[base + c]).fold(f32::MIN, f32::max);
            let ex: Vec<f32> = (0..vocab).map(|c| (logits[base + c] - mx).exp()).collect();
            let sm: f32 = ex.iter().sum();
            assert!((loss[r] + (ex[targets[r]] / sm).ln()).abs() < 1e-3, "cuda ce loss");
            for c in 0..vocab {
                let want = ex[c] / sm - if c == targets[r] { 1.0 } else { 0.0 };
                assert!((grad[base + c] - want).abs() < 1e-3, "cuda ce grad");
            }
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_paged_attention_igual_a_flash_contigua() {
        // Paridade CUDA (RTX): paged flash-attention (K/V em blocos físicos baralhados via block_table)
        // == flash-attention contígua sobre os mesmos K/V. Valida a indireção da tabela de blocos.
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (s, d, bs) = (6usize, 4usize, 2usize); // 3 blocos lógicos de 2 posições
        let scale = 1.0f32 / (d as f32).sqrt();
        let q: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.11).sin()).collect();
        let k: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.07).cos()).collect();
        let v: Vec<f32> = (0..s * d).map(|i| i as f32 * 0.05 - 0.3).collect();
        let phys = [4i32, 1, 3]; // bloco lógico → bloco físico (baralhado), 5 blocos no total
        let num_blocks = 5usize;
        let mut kc = vec![0.0f32; num_blocks * bs * d];
        let mut vc = vec![0.0f32; num_blocks * bs * d];
        for (lb, &pb) in phys.iter().enumerate() {
            for off in 0..bs {
                let logical = lb * bs + off;
                let slot = (pb as usize * bs + off) * d;
                kc[slot..slot + d].copy_from_slice(&k[logical * d..logical * d + d]);
                vc[slot..slot + d].copy_from_slice(&v[logical * d..logical * d + d]);
            }
        }
        for causal in [false, true] {
            let contig = gpu.flash_attention(&q, &k, &v, s, d, scale, causal).unwrap();
            let paged = gpu.flash_attention_paged(&q, &kc, &vc, &phys, s, d, bs, scale, causal).unwrap();
            assert_eq!(paged.len(), contig.len());
            for (x, y) in paged.iter().zip(&contig) {
                assert!((x - y).abs() < 1e-4, "causal={causal}: paged {x} vs contígua {y}");
            }
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_flash_attention_backward_igual_ao_cpu() {
        // Backward da flash-attention na GPU (dQ/dK/dV por recomputação) == backward analítico no CPU.
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let (s, d) = (5usize, 4usize);
        let scale = 1.0f32 / (d as f32).sqrt();
        let q: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.11).sin()).collect();
        let k: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.07).cos()).collect();
        let v: Vec<f32> = (0..s * d).map(|i| i as f32 * 0.05 - 0.3).collect();
        let dpo: Vec<f32> = (0..s * d).map(|i| (i as f32 * 0.09).cos() * 0.5).collect();
        let cpu_bwd = |causal: bool| -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>) {
            // forward O + backward (referência ingénua f32).
            let mut o = vec![0.0f32; s * d];
            let (mut dq, mut dk, mut dv) = (vec![0.0f32; s * d], vec![0.0f32; s * d], vec![0.0f32; s * d]);
            for i in 0..s {
                let last = if causal { i + 1 } else { s };
                let mut sco = vec![0.0f32; last];
                for (j, sc) in sco.iter_mut().enumerate() {
                    let mut dot = 0.0;
                    for t in 0..d {
                        dot += q[i * d + t] * k[j * d + t];
                    }
                    *sc = dot * scale;
                }
                let mx = sco.iter().cloned().fold(f32::MIN, f32::max);
                let ex: Vec<f32> = sco.iter().map(|x| (x - mx).exp()).collect();
                let sm: f32 = ex.iter().sum();
                let p: Vec<f32> = ex.iter().map(|x| x / sm).collect();
                for t in 0..d {
                    for (j, &pj) in p.iter().enumerate() {
                        o[i * d + t] += pj * v[j * d + t];
                    }
                }
                let di: f32 = (0..d).map(|t| dpo[i * d + t] * o[i * d + t]).sum();
                for (j, &pj) in p.iter().enumerate() {
                    let dpij: f32 = (0..d).map(|t| dpo[i * d + t] * v[j * d + t]).sum();
                    let ds = pj * (dpij - di);
                    for t in 0..d {
                        dv[j * d + t] += pj * dpo[i * d + t];
                        dq[i * d + t] += scale * ds * k[j * d + t];
                        dk[j * d + t] += scale * ds * q[i * d + t];
                    }
                }
            }
            (o, dq, dk, dv)
        };
        for causal in [false, true] {
            let (o, dq, dk, dv) = cpu_bwd(causal);
            let (gq, gk, gv) = gpu.flash_attention_backward(&q, &k, &v, &o, &dpo, s, d, scale, causal).unwrap();
            for (got, want) in gq.iter().zip(&dq) {
                assert!((got - want).abs() < 1e-3, "causal={causal}: dQ {got} vs {want}");
            }
            for (got, want) in gk.iter().zip(&dk) {
                assert!((got - want).abs() < 1e-3, "causal={causal}: dK {got} vs {want}");
            }
            for (got, want) in gv.iter().zip(&dv) {
                assert!((got - want).abs() < 1e-3, "causal={causal}: dV {got} vs {want}");
            }
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_matmul_e_add_iguais_ao_cpu() {
        // O backend CUDA (FFI + NVRTC) tem de bater com o CPU. Corre na GPU NVIDIA real;
        // se não houver driver/GPU, o teste é saltado.
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let cpu = CpuDevice::new(&detect());
        let (m, k, n) = (17usize, 23usize, 13usize); // não-múltiplos do bloco (testa as bordas)
        let a: Vec<f32> = (0..m * k).map(|i| (i % 9) as f32 * 0.3 - 1.0).collect();
        let b: Vec<f32> = (0..k * n).map(|i| (i % 7) as f32 * 0.2 - 0.5).collect();
        let g = gpu.matmul(&a, &b, m, n, k).unwrap();
        let c = cpu.matmul(&a, &b, m, n, k).unwrap();
        assert_eq!(g.len(), c.len());
        for (x, y) in g.iter().zip(&c) {
            assert!((x - y).abs() < 1e-3, "cuda matmul {x} vs cpu {y}");
        }
        // add elemento-a-elemento.
        let va: Vec<f32> = (0..100).map(|i| i as f32).collect();
        let vb: Vec<f32> = (0..100).map(|i| (i * 2) as f32).collect();
        let s = gpu.add(&va, &vb).unwrap();
        for i in 0..100 {
            assert!((s[i] - (va[i] + vb[i])).abs() < 1e-5);
        }
        assert!(gpu.name().starts_with("gpu-cuda("));
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_tensor_residente_encadeado() {
        // CudaTensor: A @ B @ C com os intermédios RESIDENTES na GPU (sem download entre ops).
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let a = gpu.tensor(&[1.0, 2.0, 3.0, 4.0], 2, 2).unwrap();
        let b = gpu.tensor(&[5.0, 6.0, 7.0, 8.0], 2, 2).unwrap();
        let ident = gpu.tensor(&[1.0, 0.0, 0.0, 1.0], 2, 2).unwrap();
        // a.matmul(&b).unwrap().matmul(&ident).unwrap() — cada passo devolve um tensor residente.
        let got = a.matmul(&b).unwrap().matmul(&ident).unwrap().to_vec().unwrap();
        // [[1,2],[3,4]] @ [[5,6],[7,8]] = [[19,22],[43,50]]; @ I mantém-se.
        for (x, y) in got.iter().zip(&[19.0f32, 22.0, 43.0, 50.0]) {
            assert!((x - y).abs() < 1e-3, "{x} vs {y}");
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_tensor_ops_residentes() {
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        // add + relu residentes: relu((x)+(b)).
        let x = gpu.tensor(&[1.0, -2.0, 3.0, -4.0], 2, 2).unwrap();
        let b = gpu.tensor(&[0.5, 0.5, 0.5, 0.5], 2, 2).unwrap();
        assert_eq!(x.add(&b).unwrap().relu().unwrap().to_vec().unwrap(), vec![1.5, 0.0, 3.5, 0.0]);
        // transposta 2×3 → 3×2.
        let t = gpu.tensor(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 2, 3).unwrap().transpose().unwrap();
        assert_eq!((t.rows, t.cols), (3, 2));
        assert_eq!(t.to_vec().unwrap(), vec![1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
        // softmax por linha de [1,2,3].
        let s = gpu.tensor(&[1.0, 2.0, 3.0], 1, 3).unwrap().softmax().unwrap().to_vec().unwrap();
        for (v, w) in s.iter().zip(&[0.09003057f32, 0.24472847, 0.66524096]) {
            assert!((v - w).abs() < 1e-4, "softmax {v} vs {w}");
        }
        // gelu(0)=0; layernorm afim de [1,2,3] com gamma=1,beta=0 → x̂ ≈ [-1.2247,0,1.2247].
        assert!(gpu.tensor(&[0.0], 1, 1).unwrap().gelu().unwrap().to_vec().unwrap()[0].abs() < 1e-6);
        let l = gpu.tensor(&[1.0, 2.0, 3.0], 1, 3).unwrap().layernorm_affine(&[1.0, 1.0, 1.0], &[0.0, 0.0, 0.0], 1e-5).unwrap().to_vec().unwrap();
        for (v, w) in l.iter().zip(&[-1.2247356f32, 0.0, 1.2247356]) {
            assert!((v - w).abs() < 1e-3, "layernorm {v} vs {w}");
        }
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_tensor_backward_residente() {
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        let g = [1.0f32, -2.0, 3.0, -4.0];
        let x = [0.5f32, -0.5, 2.0, -1.0];
        let (gt, xt) = (gpu.tensor(&g, 2, 2).unwrap(), gpu.tensor(&x, 2, 2).unwrap());
        // relu_grad = g·(x>0)
        let r = gt.relu_grad(&xt).unwrap().to_vec().unwrap();
        for i in 0..4 {
            assert!((r[i] - if x[i] > 0.0 { g[i] } else { 0.0 }).abs() < 1e-6);
        }
        // mul (Hadamard)
        let m = gt.mul(&xt).unwrap().to_vec().unwrap();
        for i in 0..4 {
            assert!((m[i] - g[i] * x[i]).abs() < 1e-6);
        }
        // copy
        assert_eq!(gt.copy().unwrap().to_vec().unwrap(), g.to_vec());
        // softmax_grad: p=[0.2,0.3,0.5], g=[1,0,-1] → p_j(g_j − Σ g p)
        let p = [0.2f32, 0.3, 0.5];
        let gg = [1.0f32, 0.0, -1.0];
        let out = gpu.tensor(&gg, 1, 3).unwrap().softmax_grad(&gpu.tensor(&p, 1, 3).unwrap()).unwrap().to_vec().unwrap();
        let dot: f32 = (0..3).map(|j| gg[j] * p[j]).sum();
        for j in 0..3 {
            assert!((out[j] - p[j] * (gg[j] - dot)).abs() < 1e-5);
        }
        // ln_grad_x: bate o backward analítico do CPU (dγ/dβ por ones@· validados via ln_xhat+mul+matmul).
        let xv = [1.0f32, 2.0, 3.0, 4.0, 5.0, 7.0];
        let gv = [0.1f32, -0.2, 0.3, 0.0, 0.5, -0.1];
        let gamma = [1.0f32, 0.5, 2.0];
        let eps = 1e-5f32;
        let dx = gpu.tensor(&gv, 2, 3).unwrap().ln_grad_x(&gpu.tensor(&xv, 2, 3).unwrap(), &gamma, eps).unwrap().to_vec().unwrap();
        // referência CPU
        let mut want = [0.0f32; 6];
        for i in 0..2 {
            let row = &xv[i * 3..i * 3 + 3];
            let mean = row.iter().sum::<f32>() / 3.0;
            let var = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / 3.0;
            let rstd = 1.0 / (var + eps).sqrt();
            let (mut m1, mut m2) = (0.0f32, 0.0f32);
            for j in 0..3 {
                let xh = (row[j] - mean) * rstd;
                let dxh = gv[i * 3 + j] * gamma[j];
                m1 += dxh;
                m2 += dxh * xh;
            }
            m1 /= 3.0;
            m2 /= 3.0;
            for j in 0..3 {
                let xh = (row[j] - mean) * rstd;
                let dxh = gv[i * 3 + j] * gamma[j];
                want[i * 3 + j] = rstd * (dxh - m1 - xh * m2);
            }
        }
        for i in 0..6 {
            assert!((dx[i] - want[i]).abs() < 1e-4, "ln dx {} vs {}", dx[i], want[i]);
        }
    }

    #[test]
    fn detect_nao_entra_em_panico() {
        let _caps = detect(); // só tem de correr sem panic
    }

    // ── Regressão (auditoria de segurança): erros de device são VALORES, nunca pânico ──────────

    #[test]
    fn cpu_forma_invalida_e_err_nao_panico() {
        let dev = CpuDevice::new(&Caps::default());
        // antes: pânico de índice (a.len() < m*k) / truncagem silenciosa do `zip`.
        let e = dev.matmul(&[1.0, 2.0, 3.0], &[1.0; 4], 2, 2, 2).unwrap_err();
        assert!(matches!(e, GpuError::Shape(ref m) if m.contains("`a` has 3 elements, expected 4")), "{e}");
        assert!(matches!(dev.add(&[1.0, 2.0], &[1.0]), Err(GpuError::Shape(_))));
        assert!(!dev.is_poisoned());
    }

    #[cfg(feature = "gpu-wgpu")]
    #[test]
    fn wgpu_formas_e_limites_invalidos_sao_err_e_o_device_continua() {
        let Some(gpu) = wgpu_device::WgpuDevice::try_new() else {
            eprintln!("sem adapter wgpu — teste saltado");
            return;
        };
        assert!(matches!(gpu.matmul(&[1.0; 3], &[1.0; 4], 2, 2, 2), Err(GpuError::Shape(_))));
        let (a, b) = (gpu.tensor(&[1.0; 6], 2, 3).unwrap(), gpu.tensor(&[1.0; 4], 2, 2).unwrap());
        assert!(matches!(a.matmul(&b), Err(GpuError::Shape(ref m)) if m.contains("inner dimensions")));
        assert!(matches!(a.add(&b), Err(GpuError::Shape(_))));
        assert!(matches!(gpu.tensor(&[1.0; 5], 2, 3), Err(GpuError::Shape(_))));
        // alvo fora do vocabulário: antes `panic!`, agora `Err`.
        assert!(matches!(a.softmax_cross_entropy(&[0, 3]), Err(GpuError::Shape(_))));
        assert!(matches!(
            gpu.flash_attention(&[0.0; 129], &[0.0; 129], &[0.0; 129], 1, 129, 1.0, false),
            Err(GpuError::Limit(_))
        ));
        // nenhum destes erros envenena o device: a operação seguinte funciona.
        assert!(!gpu.is_poisoned());
        assert_eq!(gpu.matmul(&[1.0, 2.0, 3.0, 4.0], &[5.0, 6.0, 7.0, 8.0], 2, 2, 2).unwrap(), vec![19.0, 22.0, 43.0, 50.0]);
    }

    #[cfg(feature = "gpu-cuda")]
    #[test]
    fn cuda_formas_e_limites_invalidos_sao_err_e_o_device_continua() {
        let Some(gpu) = cuda_device::CudaDevice::try_new() else {
            eprintln!("sem GPU CUDA — teste saltado");
            return;
        };
        assert!(matches!(gpu.matmul(&[1.0; 3], &[1.0; 4], 2, 2, 2), Err(GpuError::Shape(_))));
        let (a, b) = (gpu.tensor(&[1.0; 6], 2, 3).unwrap(), gpu.tensor(&[1.0; 4], 2, 2).unwrap());
        assert!(matches!(a.matmul(&b), Err(GpuError::Shape(ref m)) if m.contains("inner dimensions")));
        assert!(matches!(a.softmax_cross_entropy(&[0, 3]), Err(GpuError::Shape(_))));
        assert!(matches!(gpu.batched_matmul(&[], &[], 70_000, 0, 0, 0), Err(GpuError::Limit(_))));
        assert!(matches!(gpu.int8_gemm_packed(&[0; 6], &[0; 6], 2, 2, 3, 1.0), Err(GpuError::Limit(_))));
        assert!(!gpu.is_poisoned());
        assert_eq!(gpu.matmul(&[1.0, 2.0, 3.0, 4.0], &[5.0, 6.0, 7.0, 8.0], 2, 2, 2).unwrap(), vec![19.0, 22.0, 43.0, 50.0]);
    }
}
