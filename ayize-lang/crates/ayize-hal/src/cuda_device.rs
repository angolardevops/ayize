//! Backend **CUDA** (NVIDIA) via FFI direto à *driver API* (`libcuda`) + **NVRTC**
//! (`libnvrtc`) — **zero dependências de terceiros** (fiel ao pilar da Ayize). Os kernels
//! são escritos em CUDA C e compilados para PTX **em runtime** com o NVRTC (o mesmo padrão
//! do backend wgpu, que compila WGSL na inicialização), depois carregados via `cuModuleLoadData`.
//!
//! É a contraparte do `WgpuDevice` para NVIDIA: implementa a trait `Device` (matmul/add). O
//! contexto é o *primary context* do device, tornado corrente na thread chamadora a cada
//! operação (`cuCtxSetCurrent`) — o que torna o device partilhável num singleton global.

#![allow(non_camel_case_types)]

use crate::Device;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::ptr;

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
extern "C" __global__ void matmul(const float* a, const float* b, float* out, int m, int n, int k) {
    int col = blockIdx.x * blockDim.x + threadIdx.x;
    int row = blockIdx.y * blockDim.y + threadIdx.y;
    if (row < m && col < n) {
        float acc = 0.0f;
        for (int p = 0; p < k; p++) acc += a[row * k + p] * b[p * n + col];
        out[row * n + col] = acc;
    }
}
extern "C" __global__ void vadd(const float* a, const float* b, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) out[i] = a[i] + b[i];
}
"#;

/// Um device CUDA pronto a usar (contexto + módulo com os kernels carregados).
pub struct CudaDevice {
    name: String,
    ctx: CUcontext,
    #[allow(dead_code)] // mantido vivo enquanto o device existir (as funções pertencem-lhe)
    module: CUmodule,
    matmul_fn: CUfunction,
    add_fn: CUfunction,
}

// O contexto é tornado corrente por-thread em cada operação (`with_ctx`), por isso é seguro
// partilhar o device entre threads (ex.: singleton global), como no `WgpuDevice`.
unsafe impl Send for CudaDevice {}
unsafe impl Sync for CudaDevice {}

/// Compila os kernels CUDA C para PTX com o NVRTC. `None` (com log em stderr) se falhar.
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
    let res = nvrtcCompileProgram(prog, 0, ptr::null());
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
            cuCtxSetCurrent(ctx);

            let ptx = compile_ptx(KERNELS)?;
            let mut module: CUmodule = ptr::null_mut();
            if cuModuleLoadData(&mut module, ptx.as_ptr() as *const c_void) != 0 {
                return None;
            }
            let matmul_fn = get_function(module, "matmul")?;
            let add_fn = get_function(module, "vadd")?;
            Some(CudaDevice {
                name: format!("gpu-cuda({raw})"),
                ctx,
                module,
                matmul_fn,
                add_fn,
            })
        }
    }

    /// Torna o contexto corrente nesta thread (necessário antes de qualquer operação CUDA
    /// vinda de uma thread arbitrária).
    unsafe fn bind(&self) {
        cuCtxSetCurrent(self.ctx);
    }

    /// Aloca `len` floats na GPU e copia `data` para lá.
    unsafe fn upload(&self, data: &[f32]) -> CUdeviceptr {
        let bytes = std::mem::size_of_val(data);
        let mut dptr: CUdeviceptr = 0;
        cuMemAlloc_v2(&mut dptr, bytes);
        cuMemcpyHtoD_v2(dptr, data.as_ptr() as *const c_void, bytes);
        dptr
    }

    /// Aloca `len` floats na GPU (sem inicializar).
    unsafe fn alloc(&self, len: usize) -> CUdeviceptr {
        let mut dptr: CUdeviceptr = 0;
        cuMemAlloc_v2(&mut dptr, len * std::mem::size_of::<f32>());
        dptr
    }

    /// Traz `len` floats da GPU para um `Vec`.
    unsafe fn download(&self, dptr: CUdeviceptr, len: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; len];
        cuMemcpyDtoH_v2(
            out.as_mut_ptr() as *mut c_void,
            dptr,
            len * std::mem::size_of::<f32>(),
        );
        out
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
    ) -> CUdeviceptr {
        self.bind();
        let (mut da, mut db, mut dout) = (a, b, self.alloc(m * n));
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
        );
        cuCtxSynchronize();
        dout
    }

    /// Carrega `data` para a GPU como um tensor **residente** `rows×cols`.
    pub fn tensor(&self, data: &[f32], rows: usize, cols: usize) -> CudaTensor<'_> {
        let buf = unsafe {
            self.bind();
            self.upload(data)
        };
        CudaTensor {
            dev: self,
            buf,
            rows,
            cols,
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
    pub fn matmul(&self, other: &CudaTensor<'d>) -> CudaTensor<'d> {
        let buf = unsafe {
            self.dev
                .matmul_into(self.buf, other.buf, self.rows, other.cols, self.cols)
        };
        CudaTensor {
            dev: self.dev,
            buf,
            rows: self.rows,
            cols: other.cols,
        }
    }

    /// Traz os valores de volta para o CPU (row-major).
    pub fn to_vec(&self) -> Vec<f32> {
        unsafe {
            self.dev.bind();
            self.dev.download(self.buf, self.rows * self.cols)
        }
    }
}

impl Drop for CudaTensor<'_> {
    fn drop(&mut self) {
        unsafe {
            self.dev.bind();
            cuMemFree_v2(self.buf);
        }
    }
}

/// Obtém uma função (kernel) do módulo por nome.
unsafe fn get_function(module: CUmodule, name: &str) -> Option<CUfunction> {
    let cname = CString::new(name).ok()?;
    let mut f: CUfunction = ptr::null_mut();
    if cuModuleGetFunction(&mut f, module, cname.as_ptr()) != 0 {
        return None;
    }
    Some(f)
}

impl Device for CudaDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn add(&self, a: &[f32], b: &[f32]) -> Vec<f32> {
        let n = a.len();
        unsafe {
            self.bind();
            let (mut da, mut db, mut dout) = (self.upload(a), self.upload(b), self.alloc(n));
            let mut ni = n as c_int;
            let mut params = [
                &mut da as *mut _ as *mut c_void,
                &mut db as *mut _ as *mut c_void,
                &mut dout as *mut _ as *mut c_void,
                &mut ni as *mut _ as *mut c_void,
            ];
            let bx = 256u32;
            cuLaunchKernel(
                self.add_fn,
                (n as u32).div_ceil(bx),
                1,
                1,
                bx,
                1,
                1,
                0,
                ptr::null_mut(),
                params.as_mut_ptr(),
                ptr::null_mut(),
            );
            cuCtxSynchronize();
            let out = self.download(dout, n);
            cuMemFree_v2(da);
            cuMemFree_v2(db);
            cuMemFree_v2(dout);
            out
        }
    }

    fn matmul(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Vec<f32> {
        unsafe {
            self.bind();
            let (da, db) = (self.upload(a), self.upload(b));
            let dout = self.matmul_into(da, db, m, n, k);
            let out = self.download(dout, m * n);
            cuMemFree_v2(da);
            cuMemFree_v2(db);
            cuMemFree_v2(dout);
            out
        }
    }
}
