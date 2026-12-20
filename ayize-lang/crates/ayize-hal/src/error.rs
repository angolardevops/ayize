//! Erros de device como **valores** (auditoria de segurança: "um erro de GPU deita abaixo o processo").
//!
//! PORQUÊ: antes, um `CUresult` de erro (OOM, kernel inválido, driver) e uma forma inválida acabavam
//! em `panic!` — a API pública do `Device`/tensores devolvia valores, não `Result`. Um único OOM na
//! GPU matava o processo inteiro (e o programa Ayize não tinha como o tratar). Agora toda a operação
//! de device devolve `Result<_, GpuError>` e a ponte stdlib converte-o num `Err` com código `E05xx`.
//!
//! Este módulo é Rust puro, **sem o gate das features GPU**: a descodificação dos códigos do driver
//! CUDA, a classificação "sticky" e o envenenamento do device são testados em qualquer máquina
//! (incluindo CI sem NVIDIA), e os backends limitam-se a chamá-los na fronteira FFI.
//!
//! ## Erros *sticky* e envenenamento
//! Na driver API do CUDA, alguns erros (ex.: `CUDA_ERROR_ILLEGAL_ADDRESS`, `LAUNCH_FAILED`) deixam o
//! **contexto inutilizável**: todas as chamadas seguintes devolvem o mesmo erro e os buffers
//! residentes deixam de ser legíveis — a única recuperação é destruir o contexto (na prática,
//! reiniciar o processo). Continuar a lançar kernels nesse contexto seria comportamento indefinido do
//! ponto de vista do programa. Por isso, o primeiro erro sticky **envenena** o device ([`Poison`]):
//! a partir daí, toda a operação falha IMEDIATAMENTE com [`GpuError::Poisoned`] (que cita a causa
//! original), sem voltar a tocar no driver. Erros não-sticky (OOM, valor inválido) só falham a
//! operação corrente — o device continua utilizável. Códigos desconhecidos são tratados, por
//! prudência, como sticky (um falso positivo desativa a GPU com uma mensagem clara; um falso
//! negativo continuaria num contexto corrompido).

use std::fmt;
use std::sync::OnceLock;

/// Um erro de uma operação de device (CPU, CUDA ou wgpu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    /// Forma inválida detectada no host ANTES de qualquer FFI (comprimentos/dimensões que não batem).
    /// O device continua utilizável.
    Shape(String),
    /// Um limite do kernel excedido (ex.: `head_dim > 128`, `batch > 65535`, `k` do int8). O device
    /// continua utilizável.
    Limit(String),
    /// Uma chamada à driver API falhou com um código numérico (CUDA). `sticky` ⇒ o contexto ficou
    /// inutilizável e o device foi envenenado.
    Driver {
        backend: &'static str,
        op: String,
        code: i32,
        name: &'static str,
        sticky: bool,
    },
    /// Erro do backend sem código numérico (wgpu: erro de validação, falha a mapear um buffer,
    /// device perdido). `fatal` ⇒ o device foi envenenado.
    Backend {
        backend: &'static str,
        msg: String,
        fatal: bool,
    },
    /// O device foi envenenado por um erro fatal anterior (citado em `first`): toda a operação
    /// seguinte falha assim, sem tocar no driver.
    Poisoned { first: Box<GpuError> },
}

impl GpuError {
    /// `true` se o device ficou inutilizável (erro sticky/fatal ou já envenenado).
    pub fn is_fatal(&self) -> bool {
        match self {
            GpuError::Driver { sticky, .. } => *sticky,
            GpuError::Backend { fatal, .. } => *fatal,
            GpuError::Poisoned { .. } => true,
            GpuError::Shape(_) | GpuError::Limit(_) => false,
        }
    }
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuError::Shape(m) | GpuError::Limit(m) => f.write_str(m),
            GpuError::Driver { backend, op, code, name, sticky } => {
                write!(f, "GPU ({backend}): {op} failed — {name} (code {code})")?;
                if *sticky {
                    f.write_str("; the GPU context is no longer usable")?;
                }
                Ok(())
            }
            GpuError::Backend { backend, msg, .. } => write!(f, "GPU ({backend}): {msg}"),
            GpuError::Poisoned { first } => write!(
                f,
                "GPU device unusable after an earlier fatal error ({first}); \
                 restart the process to use the GPU again"
            ),
        }
    }
}

impl std::error::Error for GpuError {}

/// Nome simbólico de um `CUresult` (subconjunto relevante da driver API; `cuda.h`).
pub fn cuda_error_name(code: i32) -> &'static str {
    match code {
        0 => "CUDA_SUCCESS",
        1 => "CUDA_ERROR_INVALID_VALUE",
        2 => "CUDA_ERROR_OUT_OF_MEMORY",
        3 => "CUDA_ERROR_NOT_INITIALIZED",
        4 => "CUDA_ERROR_DEINITIALIZED",
        46 => "CUDA_ERROR_DEVICE_UNAVAILABLE",
        100 => "CUDA_ERROR_NO_DEVICE",
        101 => "CUDA_ERROR_INVALID_DEVICE",
        200 => "CUDA_ERROR_INVALID_IMAGE",
        201 => "CUDA_ERROR_INVALID_CONTEXT",
        209 => "CUDA_ERROR_NO_BINARY_FOR_GPU",
        214 => "CUDA_ERROR_ECC_UNCORRECTABLE",
        218 => "CUDA_ERROR_INVALID_PTX",
        400 => "CUDA_ERROR_INVALID_HANDLE",
        500 => "CUDA_ERROR_NOT_FOUND",
        600 => "CUDA_ERROR_NOT_READY",
        700 => "CUDA_ERROR_ILLEGAL_ADDRESS",
        701 => "CUDA_ERROR_LAUNCH_OUT_OF_RESOURCES",
        702 => "CUDA_ERROR_LAUNCH_TIMEOUT",
        714 => "CUDA_ERROR_HARDWARE_STACK_ERROR",
        715 => "CUDA_ERROR_ILLEGAL_INSTRUCTION",
        716 => "CUDA_ERROR_MISALIGNED_ADDRESS",
        717 => "CUDA_ERROR_INVALID_ADDRESS_SPACE",
        718 => "CUDA_ERROR_INVALID_PC",
        719 => "CUDA_ERROR_LAUNCH_FAILED",
        999 => "CUDA_ERROR_UNKNOWN",
        _ => "CUDA_ERROR (unrecognised code)",
    }
}

/// `true` se o erro deixa o contexto CUDA inutilizável (ver o comentário do módulo). Os erros de
/// recurso/argumento (OOM, valor inválido, handle inválido, sem recursos para o launch, PTX
/// inválido) NÃO são sticky: a operação falha, o device continua. Desconhecido ⇒ sticky (prudência).
pub fn cuda_error_is_sticky(code: i32) -> bool {
    !matches!(code, 0 | 1 | 2 | 200 | 209 | 218 | 400 | 500 | 600 | 701)
}

/// Converte um `CUresult` em `Result`: `0` ⇒ `Ok`; senão um [`GpuError::Driver`] com a operação,
/// o código, o nome simbólico e a classificação sticky.
pub fn cuda_check(code: i32, op: &str) -> Result<(), GpuError> {
    if code == 0 {
        return Ok(());
    }
    Err(GpuError::Driver {
        backend: "cuda",
        op: op.to_string(),
        code,
        name: cuda_error_name(code),
        sticky: cuda_error_is_sticky(code),
    })
}

/// Estado de envenenamento de um device: guarda o PRIMEIRO erro fatal (as corridas entre threads
/// resolvem-se pelo `OnceLock` — ganha um, os outros são descartados, todos veem o mesmo).
#[derive(Debug, Default)]
pub struct Poison(OnceLock<GpuError>);

impl Poison {
    pub fn new() -> Self {
        Self(OnceLock::new())
    }

    /// `Err(Poisoned)` se o device já foi envenenado — a chamar ANTES de tocar no driver.
    pub fn check(&self) -> Result<(), GpuError> {
        match self.0.get() {
            Some(first) => Err(GpuError::Poisoned { first: Box::new(first.clone()) }),
            None => Ok(()),
        }
    }

    /// `true` se o device foi envenenado.
    pub fn is_poisoned(&self) -> bool {
        self.0.get().is_some()
    }

    /// O erro que envenenou o device, se houver.
    pub fn cause(&self) -> Option<&GpuError> {
        self.0.get()
    }

    /// Regista `e` se for fatal (só o primeiro conta) e devolve-o, para encadear com `?`.
    pub fn record(&self, e: GpuError) -> GpuError {
        if e.is_fatal() && !matches!(e, GpuError::Poisoned { .. }) {
            let _ = self.0.set(e.clone());
        }
        e
    }

    /// `cuda_check` + registo: o caminho de TODAS as chamadas ao driver CUDA.
    pub fn cuda(&self, code: i32, op: &str) -> Result<(), GpuError> {
        cuda_check(code, op).map_err(|e| self.record(e))
    }
}

/// Converte uma validação de forma (`crate::shape`) num `GpuError::Shape`.
pub fn shape(r: Result<(), String>) -> Result<(), GpuError> {
    r.map_err(GpuError::Shape)
}

/// `Err(GpuError::Limit)` se `cond` for falso — substitui os antigos `assert!` de limites do kernel.
pub fn limit(cond: bool, msg: impl FnOnce() -> String) -> Result<(), GpuError> {
    if cond {
        Ok(())
    } else {
        Err(GpuError::Limit(msg()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sucesso_e_ok() {
        assert_eq!(cuda_check(0, "x"), Ok(()));
    }

    #[test]
    fn oom_descodificado_e_nao_sticky() {
        let e = cuda_check(2, "cuMemAlloc_v2 (upload)").unwrap_err();
        assert!(!e.is_fatal());
        let s = e.to_string();
        assert!(s.contains("CUDA_ERROR_OUT_OF_MEMORY"), "{s}");
        assert!(s.contains("cuMemAlloc_v2 (upload)") && s.contains("code 2"), "{s}");
        assert!(!s.contains("no longer usable"), "{s}");
    }

    #[test]
    fn erros_de_kernel_sao_sticky() {
        for code in [700, 702, 714, 715, 716, 717, 718, 719, 4, 3, 201, 999] {
            let e = cuda_check(code, "cuCtxSynchronize").unwrap_err();
            assert!(e.is_fatal(), "código {code} devia ser sticky");
            assert!(e.to_string().contains("no longer usable"));
        }
        assert_eq!(cuda_error_name(700), "CUDA_ERROR_ILLEGAL_ADDRESS");
        assert_eq!(cuda_error_name(719), "CUDA_ERROR_LAUNCH_FAILED");
    }

    #[test]
    fn erros_de_recurso_nao_sao_sticky() {
        for code in [1, 2, 200, 209, 218, 400, 500, 600, 701] {
            assert!(!cuda_error_is_sticky(code), "código {code} não devia ser sticky");
        }
    }

    #[test]
    fn codigo_desconhecido_e_sticky_por_prudencia() {
        let e = cuda_check(12345, "op").unwrap_err();
        assert!(e.is_fatal());
        assert!(e.to_string().contains("unrecognised code") && e.to_string().contains("12345"));
    }

    #[test]
    fn oom_nao_envenena_o_device() {
        let p = Poison::new();
        assert!(p.cuda(2, "cuMemAlloc_v2").is_err());
        assert!(!p.is_poisoned());
        assert_eq!(p.check(), Ok(()));
    }

    #[test]
    fn erro_sticky_envenena_e_e_persistente() {
        let p = Poison::new();
        let first = p.cuda(700, "cuCtxSynchronize (matmul)").unwrap_err();
        assert!(p.is_poisoned());
        // todas as chamadas seguintes falham com Poisoned, citando a causa ORIGINAL…
        for _ in 0..3 {
            let e = p.check().unwrap_err();
            assert_eq!(e, GpuError::Poisoned { first: Box::new(first.clone()) });
            let s = e.to_string();
            assert!(s.contains("CUDA_ERROR_ILLEGAL_ADDRESS") && s.contains("restart"), "{s}");
        }
        // …e um segundo erro sticky não substitui o primeiro.
        let _ = p.cuda(719, "cuLaunchKernel");
        assert_eq!(p.cause(), Some(&first));
    }

    #[test]
    fn forma_e_limite_nao_envenenam() {
        let p = Poison::new();
        let e = p.record(shape(crate::shape::gemm("mm", 1, 1, 2, 2, 2)).unwrap_err());
        assert!(matches!(e, GpuError::Shape(ref m) if m.contains("`a` has 1 elements")));
        let l = p.record(limit(false, || "head_dim 200 exceeds 128".into()).unwrap_err());
        assert!(matches!(l, GpuError::Limit(_)));
        assert!(!p.is_poisoned());
    }

    #[test]
    fn backend_fatal_envenena() {
        let p = Poison::new();
        p.record(GpuError::Backend { backend: "wgpu", msg: "device lost".into(), fatal: true });
        assert!(p.check().is_err());
    }
}
