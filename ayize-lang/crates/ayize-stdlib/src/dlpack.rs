//! **DLPack** — o protocolo C-ABI de interop *zero-copy* de tensores (PyTorch, JAX,
//! CuPy, …), Parte 15. Define as structs `#[repr(C)]` do standard e converte de/para um
//! `Tensor` da Ayize. Num embedder com runtime Python vivo, a `*mut DLManagedTensor` que
//! `to_managed` devolve é exatamente o ponteiro que `torch.from_dlpack` consome (e
//! vice-versa via `read`) — partilhando o buffer sem cópia. Aqui, sem Python no processo,
//! validamos o ABI por um round-trip em processo (export → import). Sem dependências.

use crate::codes::Code;
use crate::linalg::Tensor;
use std::os::raw::c_void;

/// `DLDevice` — onde vive o tensor. `device_type` segue o standard (1 = kDLCPU).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DLDevice {
    pub device_type: i32,
    pub device_id: i32,
}

/// `DLDataType` — tipo do elemento. (code 2 = kDLFloat; bits 32 = f64; lanes 1 = escalar.)
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DLDataType {
    pub code: u8,
    pub bits: u8,
    pub lanes: u16,
}

/// `DLTensor` — a vista sobre os dados: ponteiro + forma + strides (em elementos).
#[repr(C)]
pub struct DLTensor {
    pub data: *mut c_void,
    pub device: DLDevice,
    pub ndim: i32,
    pub dtype: DLDataType,
    pub shape: *mut i64,
    pub strides: *mut i64,
    pub byte_offset: u64,
}

/// `DLManagedTensor` — o `DLTensor` + um `deleter` que liberta os recursos do produtor.
#[repr(C)]
pub struct DLManagedTensor {
    pub dl_tensor: DLTensor,
    pub manager_ctx: *mut c_void,
    pub deleter: Option<unsafe extern "C" fn(*mut DLManagedTensor)>,
}

/// Contexto do produtor (Ayize): mantém vivos os buffers para onde os ponteiros apontam.
struct Ctx {
    data: Vec<f64>,
    shape: Vec<i64>,
    strides: Vec<i64>,
}

/// O `deleter` do standard: reconstitui e larga o `Box<DLManagedTensor>` + o `Ctx`.
unsafe extern "C" fn ayize_deleter(p: *mut DLManagedTensor) {
    if p.is_null() {
        return;
    }
    let m = Box::from_raw(p);
    if !m.manager_ctx.is_null() {
        drop(Box::from_raw(m.manager_ctx as *mut Ctx));
    }
}

/// Exporta um tensor (f64, CPU, row-major contíguo) como `*mut DLManagedTensor`. O
/// chamador é dono e tem de invocar o `deleter` (o `read`/`Capsule` tratam disso).
pub fn to_managed(shape: &[usize], data: &[f64]) -> *mut DLManagedTensor {
    let dims: Vec<i64> = shape.iter().map(|&d| d as i64).collect();
    // strides row-major (em elementos): o último eixo tem stride 1.
    let mut strides = vec![1i64; dims.len().max(1)];
    for i in (0..dims.len().saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    strides.truncate(dims.len());
    let mut ctx = Box::new(Ctx { data: data.to_vec(), shape: dims, strides });
    let dl = DLTensor {
        data: ctx.data.as_mut_ptr() as *mut c_void,
        device: DLDevice { device_type: 1, device_id: 0 }, // kDLCPU
        ndim: ctx.shape.len() as i32,
        dtype: DLDataType { code: 2, bits: 64, lanes: 1 }, // kDLFloat, f64
        shape: ctx.shape.as_mut_ptr(),
        strides: ctx.strides.as_mut_ptr(),
        byte_offset: 0,
    };
    let ctx_ptr = Box::into_raw(ctx) as *mut c_void;
    Box::into_raw(Box::new(DLManagedTensor {
        dl_tensor: dl,
        manager_ctx: ctx_ptr,
        deleter: Some(ayize_deleter),
    }))
}

/// Lê (copia) a forma + dados f64 de uma `*mut DLManagedTensor`. **Valida** que é
/// f64 (code 2, bits 32, lanes 1), CPU e **contíguo row-major** — recusa (Err) um capsule
/// estrangeiro fora deste contrato (ex.: f16, CUDA, ou uma vista transposta/não-contígua),
/// em vez de devolver dados errados. Não consome o capsule.
///
/// # Safety
/// `p` tem de apontar para um `DLManagedTensor` válido produzido por um produtor DLPack.
pub unsafe fn read(p: *const DLManagedTensor) -> Result<(Vec<usize>, Vec<f64>), String> {
    let t = &(*p).dl_tensor;
    if t.dtype.code != 2 || t.dtype.bits != 64 || t.dtype.lanes != 1 {
        return Err(format!("{}: DLPack tensor is not f64 (only float64 is supported)", Code::E0531.as_str()));
    }
    if t.device.device_type != 1 {
        return Err(format!("{}: DLPack tensor is not on CPU (only kDLCPU is supported)", Code::E0531.as_str()));
    }
    let ndim = t.ndim.max(0) as usize;
    let shape: Vec<usize> = (0..ndim).map(|i| (*t.shape.add(i)).max(0) as usize).collect();
    // contíguo row-major: stride[i] == produto das dims seguintes (se houver strides).
    if !t.strides.is_null() {
        let mut expect = 1i64;
        for i in (0..ndim).rev() {
            if *t.strides.add(i) != expect {
                return Err(format!(
                    "{}: DLPack tensor is not row-major contiguous (strided views unsupported)",
                    Code::E0531.as_str()
                ));
            }
            expect *= shape[i] as i64;
        }
    }
    let n: usize = shape.iter().product::<usize>().max(1);
    let base = (t.data as *const u8).add(t.byte_offset as usize) as *const f64;
    let data: Vec<f64> = (0..n).map(|i| *base.add(i)).collect();
    Ok((shape, data))
}

/// Invoca o `deleter` de um capsule (liberta os recursos do produtor).
///
/// # Safety
/// `p` tem de ser um capsule válido e ainda não libertado.
pub unsafe fn release(p: *mut DLManagedTensor) {
    if let Some(d) = (*p).deleter {
        d(p);
    }
}

/// Dono seguro de um `*mut DLManagedTensor` para guardar como objeto opaco na linguagem:
/// liberta o capsule no `Drop` (chama o `deleter`).
pub struct Capsule {
    ptr: *mut DLManagedTensor,
}

impl Capsule {
    pub fn from_tensor(t: &Tensor) -> Self {
        Capsule { ptr: to_managed(&t.shape, &t.data) }
    }
    /// Vista (forma, dtype, device) sem copiar os dados.
    pub fn describe(&self) -> (Vec<usize>, String, String) {
        unsafe {
            let t = &(*self.ptr).dl_tensor;
            let shape = (0..t.ndim.max(0) as usize).map(|i| (*t.shape.add(i)).max(0) as usize).collect();
            let dtype = format!("{}{}", dtype_name(t.dtype.code), t.dtype.bits);
            let device = device_name(t.device.device_type).to_string();
            (shape, dtype, device)
        }
    }
    /// Importa de volta para um `Tensor` (copia; não consome — o capsule continua válido).
    /// Erra se o capsule não for f64/CPU/contíguo (ver `read`).
    pub fn to_tensor(&self) -> Result<Tensor, String> {
        let (shape, data) = unsafe { read(self.ptr) }?;
        Ok(Tensor { shape, data })
    }
}

impl Drop for Capsule {
    fn drop(&mut self) {
        unsafe { release(self.ptr) }
    }
}

fn dtype_name(code: u8) -> &'static str {
    match code {
        0 => "int",
        1 => "uint",
        2 => "float",
        4 => "bfloat",
        _ => "dtype",
    }
}
fn device_name(t: i32) -> &'static str {
    match t {
        1 => "cpu",
        2 => "cuda",
        8 => "metal",
        _ => "device",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_em_processo() {
        // Tensor → DLManagedTensor → Tensor: dados e forma idênticos (valida o ABI).
        let t = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        let cap = Capsule::from_tensor(&t);
        let (shape, dtype, device) = cap.describe();
        assert_eq!(shape, vec![2, 3]);
        assert_eq!(dtype, "float64");
        assert_eq!(device, "cpu");
        let back = cap.to_tensor().unwrap();
        assert_eq!(back.shape, t.shape);
        assert_eq!(back.data, t.data);
        // importar duas vezes é seguro (copia; não consome).
        assert_eq!(cap.to_tensor().unwrap().data, t.data);
    }

    #[test]
    fn strides_row_major() {
        let cap = Capsule::from_tensor(&Tensor::matrix(2, 3, vec![0.0; 6]).unwrap());
        unsafe {
            let t = &(*cap.ptr).dl_tensor;
            assert_eq!(*t.strides.add(0), 3); // linha salta 3 elementos
            assert_eq!(*t.strides.add(1), 1); // coluna salta 1
        }
    }

    #[test]
    fn raw_to_managed_e_read_e_release() {
        let m = to_managed(&[4], &[10.0, 20.0, 30.0, 40.0]);
        unsafe {
            let (s, d) = read(m).unwrap();
            assert_eq!(s, vec![4]);
            assert_eq!(d, vec![10.0, 20.0, 30.0, 40.0]);
            release(m); // não pode entrar em pânico / double-free
        }
    }
}
