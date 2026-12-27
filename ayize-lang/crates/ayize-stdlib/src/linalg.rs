//! Álgebra linear densa (`f64`) — a base de inferência/treino: o núcleo de uma
//! camada de atenção/MLP são `matmul`, `add`, `transpose`, `softmax`, `relu`.
//!
//! É a contraparte em runtime dos tensores tipados com forma (`tensor<f64>[s,d]`,
//! Parte 6): aqui a forma é verificada em runtime e o `matmul` reporta um
//! *shape mismatch* com causa raiz — nunca um resultado errado em silêncio.
//!
//! Com a feature `gpu`, o `matmul` de matrizes grandes despacha para a GPU (via o
//! HAL/wgpu); como `ag::matmul` (autograd) passa por aqui, o treino beneficia por
//! arrasto. Nota: GPU e CPU podem diferir ao nível do ULP (a GPU pode usar FMA),
//! por isso o determinismo é por-device (correr sempre na mesma classe de device).
use crate::codes::{err, Code};

/// Limiar **por omissão** de despacho para a GPU, em multiplicações-acumulações (`m·n·k`): a partir
/// daqui (`>=`) a operação vai para o device; abaixo, fica no CPU.
///
/// O ponto de equilíbrio real depende da máquina: cada chamada paga conversão f64→f32 e
/// cópia host↔device, e um CPU multi-core forte (ex.: Apple M5 Pro) chega a ganhar até `1024³`.
/// Por isso o limiar é CONFIGURÁVEL (ver [`gpu_threshold`]) em vez de uma constante mágica.
/// O valor por omissão fica baixo (64³) para que os testes exercitem o caminho GPU.
///
/// **CUIDADO — precisão depende do tamanho:** a partir do limiar a operação corre nos kernels GPU
/// (f32); abaixo, no CPU (f64). Logo o MESMO `matmul`/`linear`/`attention` muda de precisão à volta
/// do limiar (com o valor por omissão: 64×64×63 = f64; 64×64×64 = f32). Resultados diferem ao nível
/// do f32/ULP — esperado e documentado (ver ARCHITECTURE §10). Para validação f64 estrita, suba o
/// limiar (`linalg.set_gpu_threshold`) ou use um build sem features de GPU. O determinismo mantém-se
/// POR CLASSE DE DEVICE **e por limiar**.
pub const DEFAULT_GPU_MATMUL_THRESHOLD: usize = 1 << 18; // 262144 (ex.: 64×64×64)

/// Variável de ambiente que fixa o limiar inicial (inteiro ≥ 0, em `m·n·k`).
pub const GPU_THRESHOLD_ENV: &str = "AYIZE_GPU_THRESHOLD";

fn threshold_cell() -> &'static std::sync::atomic::AtomicUsize {
    use std::sync::atomic::AtomicUsize;
    use std::sync::OnceLock;
    static CELL: OnceLock<AtomicUsize> = OnceLock::new();
    CELL.get_or_init(|| AtomicUsize::new(threshold_from_env(std::env::var(GPU_THRESHOLD_ENV).ok().as_deref())))
}

/// Interpreta o valor de `AYIZE_GPU_THRESHOLD`. Um valor inválido NÃO é ignorado em silêncio:
/// avisa no stderr (uma vez, na primeira consulta) e usa o valor por omissão.
fn threshold_from_env(raw: Option<&str>) -> usize {
    match raw.map(str::trim) {
        None | Some("") => DEFAULT_GPU_MATMUL_THRESHOLD,
        Some(s) => match s.replace('_', "").parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                eprintln!(
                    "warning: {GPU_THRESHOLD_ENV}={s:?} is not an integer >= 0; using the default threshold {DEFAULT_GPU_MATMUL_THRESHOLD}"
                );
                DEFAULT_GPU_MATMUL_THRESHOLD
            }
        },
    }
}

/// Limiar ACTIVO de despacho para a GPU (`m·n·k`). Inicia em `AYIZE_GPU_THRESHOLD` (ou no valor
/// por omissão) e muda com [`set_gpu_threshold`]. Num build sem GPU é consultável mas não tem efeito
/// (tudo corre no CPU — ver [`device_name`]). Exposto em `.az` como `linalg.gpu_threshold()`.
pub fn gpu_threshold() -> usize {
    threshold_cell().load(std::sync::atomic::Ordering::Relaxed)
}

/// Fixa o limiar de despacho para a GPU e devolve o anterior. `0` = tudo para a GPU (se houver);
/// um valor muito alto desliga-a na prática. Global ao processo. Exposto em `.az` como
/// `linalg.set_gpu_threshold(n)`.
pub fn set_gpu_threshold(n: usize) -> usize {
    threshold_cell().swap(n, std::sync::atomic::Ordering::Relaxed)
}

// Tipos do device/tensor residente, **escolhidos por backend** (CUDA tem prioridade se as
// duas features estiverem ligadas). O resto do código residente (autograd incl.) usa estes
// aliases e fica agnóstico ao backend — as APIs dos dois tensores são idênticas.
#[cfg(feature = "gpu-cuda")]
pub(crate) type GpuDev = ayize_hal::CudaDevice;
#[cfg(feature = "gpu-cuda")]
pub(crate) type GpuTensor = ayize_hal::CudaTensor<'static>;
#[cfg(all(feature = "gpu", not(feature = "gpu-cuda")))]
pub(crate) type GpuDev = ayize_hal::WgpuDevice;
#[cfg(all(feature = "gpu", not(feature = "gpu-cuda")))]
pub(crate) type GpuTensor = ayize_hal::DeviceTensor<'static>;

/// O device GPU concreto, singleton global criado uma vez (`OnceLock`) — nunca corre
/// `Drop` (statics não são destruídos), evitando o crash do `Drop` do wgpu ao sair de uma
/// thread. `None` se não houver GPU/adapter (→ CPU). O tipo é o backend escolhido (`GpuDev`).
///
/// Depois de um erro FATAL do device (ex.: `CUDA_ERROR_ILLEGAL_ADDRESS`), o HAL envenena-o: o
/// device continua a ser devolvido aqui, e toda a operação despachada para ele falha com um `Err`
/// E0589 claro e persistente (citando a causa original) — nunca com comportamento indefinido.
/// `None` também dentro de [`cpu_only`] (recomputação no CPU de um chamador interno infalível).
#[cfg(feature = "gpu-resident")]
pub(crate) fn gpu_device() -> Option<&'static GpuDev> {
    use std::sync::OnceLock;
    static GPU: OnceLock<Option<GpuDev>> = OnceLock::new();
    if FORCE_CPU.with(|f| f.get()) {
        return None;
    }
    GPU.get_or_init(GpuDev::try_new).as_ref()
}

// ── Erros de GPU como VALORES (auditoria de segurança) ────────────────────────────────────────────
//
// O HAL devolve `Result<_, GpuError>` em toda a operação de device. Aqui:
//  * as funções públicas (`matmul`, `linear`, `attention`, `bmm`, `matmul_chain`, …) PROPAGAM o erro
//    ao programa Ayize como `Err` com código tipado (`gpu_err`: E0562 forma, E0534 limite do kernel,
//    E0589 device/driver);
//  * os chamadores INTERNOS infalíveis (o autograd, cujo API devolve valores) usam [`cpu_fallback`]:
//    os dados estão no host, por isso um erro de device recomputa no CPU (mesmo resultado; a GPU é
//    só uma optimização) e fica registado (aviso único no stderr). Se o erro DESTRUIU dados que só
//    existiam na GPU (tensor residente num device envenenado), não há recomputação possível: o
//    autograd regista a falha como irrecuperável ([`note_gpu_fault`]) e a ponte do interpretador
//    deve convertê-la num `Err` via [`take_gpu_fault`].

#[cfg(feature = "gpu-resident")]
thread_local! {
    /// `true` enquanto corre uma recomputação [`cpu_only`]: `gpu_device()` devolve `None`.
    static FORCE_CPU: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Primeira falha de GPU IRRECUPERÁVEL (dados residentes perdidos) ainda não reportada ao programa.
static GPU_FAULT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Converte um erro do HAL num erro da Ayize com código tipado.
#[cfg(feature = "gpu-resident")]
pub(crate) fn gpu_err(e: ayize_hal::GpuError) -> String {
    use ayize_hal::GpuError as G;
    let code = match e {
        G::Shape(_) => Code::E0562,
        G::Limit(_) => Code::E0534,
        G::Driver { .. } | G::Backend { .. } | G::Poisoned { .. } => Code::E0589,
    };
    err(code, e.to_string())
}

/// Resultado de um kernel one-shot para as funções públicas: `GpuError::Limit` (ex.: `batch > 65535`,
/// `head_dim > 128`) é um limite DO KERNEL, não do programa — `None` ⇒ o chamador calcula no CPU (antes
/// era `assert!`/pânico). Qualquer outro erro ⇒ `Some(Err)` com código tipado, propagado ao programa.
#[cfg(feature = "gpu-resident")]
fn gpu_res(r: Result<Vec<f32>, ayize_hal::GpuError>) -> Option<Result<Vec<f64>, String>> {
    match r {
        Err(ayize_hal::GpuError::Limit(_)) => None,
        r => Some(r.map(|v| v.into_iter().map(f64::from).collect()).map_err(gpu_err)),
    }
}

/// `true` se `e` (uma string de erro da stdlib) é um erro de DEVICE (E0589) — os únicos que uma
/// recomputação no CPU resolve (um erro de forma também falharia no CPU).
#[cfg(feature = "gpu-resident")]
pub(crate) fn is_gpu_device_error(e: &str) -> bool {
    e.starts_with(Code::E0589.as_str())
}

/// Corre `f` com o despacho para a GPU DESLIGADO nesta thread (só CPU).
#[cfg(feature = "gpu-resident")]
pub(crate) fn cpu_only<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCE_CPU.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(FORCE_CPU.with(|c| c.replace(true)));
    f()
}

/// Para chamadores internos infalíveis (autograd): corre `f`; se falhar por um erro de DEVICE,
/// avisa (uma vez) e repete `f` só no CPU. Erros de forma passam inalterados.
pub(crate) fn cpu_fallback<T>(f: impl Fn() -> Result<T, String>) -> Result<T, String> {
    match f() {
        #[cfg(feature = "gpu-resident")]
        Err(e) if is_gpu_device_error(&e) => {
            warn_gpu_fallback(&e);
            cpu_only(f)
        }
        r => r,
    }
}

/// Aviso ÚNICO (por processo) de que uma operação de GPU falhou e foi recomputada no CPU.
#[cfg(feature = "gpu-resident")]
pub(crate) fn warn_gpu_fallback(e: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("ayize: GPU operation failed ({e}); recomputed on the CPU. Further GPU failures are not reported.");
    }
}

/// Regista uma falha de GPU IRRECUPERÁVEL (o primeiro erro conta) para a ponte a reportar como `Err`.
#[cfg(feature = "gpu-resident")]
pub(crate) fn note_gpu_fault(e: &str) {
    let mut g = GPU_FAULT.lock().unwrap_or_else(|p| p.into_inner());
    if g.is_none() {
        eprintln!("ayize: unrecoverable GPU error — {e}");
        *g = Some(e.to_string());
    }
}

/// Consome a falha de GPU irrecuperável pendente (se houver): a ponte do interpretador chama-a depois
/// das operações de autograd/treino e devolve-a como `Err` (E0589) ao programa. `None` sem falha.
pub fn take_gpu_fault() -> Option<String> {
    GPU_FAULT.lock().unwrap_or_else(|p| p.into_inner()).take()
}

#[cfg(feature = "gpu-resident")]
fn gpu_matmul(a: &[f64], b: &[f64], m: usize, n: usize, k: usize) -> Option<Result<Vec<f64>, String>> {
    use ayize_hal::Device;
    // Os kernels GPU operam em f32; converte na fronteira (o Tensor é f64).
    let af: Vec<f32> = a.iter().map(|&x| x as f32).collect();
    let bf: Vec<f32> = b.iter().map(|&x| x as f32).collect();
    gpu_res(gpu_device()?.matmul(&af, &bf, m, n, k))
}

/// Caminho GPU do `linear` (AEP-20): `act(a@b + bias)` no kernel FUNDIDO `matmul_bias_act` (um
/// launch). `act`: 0=none, 1=relu, 2=gelu. `None` se não houver GPU; `Some(Err)` num erro de GPU.
#[cfg(feature = "gpu-resident")]
fn gpu_linear(
    a: &[f64],
    b: &[f64],
    bias: &[f64],
    m: usize,
    n: usize,
    k: usize,
    act: u32,
) -> Option<Result<Vec<f64>, String>> {
    let af: Vec<f32> = a.iter().map(|&x| x as f32).collect();
    let bf: Vec<f32> = b.iter().map(|&x| x as f32).collect();
    let bias_f: Vec<f32> = bias.iter().map(|&x| x as f32).collect();
    gpu_res(gpu_device()?.matmul_bias_act(&af, &bf, &bias_f, m, n, k, act))
}

/// Caminho GPU da atenção (AEP-20): FLASH-ATTENTION `softmax(Q·Kᵀ·scale)·V` sem materializar S×S.
/// `None` se não houver GPU. `head_dim` (d) ≤ 128 (limite do kernel).
#[cfg(feature = "gpu-resident")]
fn gpu_attention(q: &[f64], k: &[f64], v: &[f64], s: usize, d: usize, scale: f64, causal: bool) -> Option<Result<Vec<f64>, String>> {
    if d > 128 {
        return None;
    }
    let qf: Vec<f32> = q.iter().map(|&x| x as f32).collect();
    let kf: Vec<f32> = k.iter().map(|&x| x as f32).collect();
    let vf: Vec<f32> = v.iter().map(|&x| x as f32).collect();
    gpu_res(gpu_device()?.flash_attention(&qf, &kf, &vf, s, d, scale as f32, causal))
}

/// Despacha o `bmm` (batched matmul) para a GPU se o trabalho total justificar. `None` se não houver
/// device ou o lote for pequeno (→ caminho CPU). Os tensores são contíguos por lote (row-major).
#[cfg(feature = "gpu-resident")]
fn gpu_bmm(a: &[f64], b: &[f64], batch: usize, m: usize, n: usize, k: usize) -> Option<Result<Vec<f64>, String>> {
    if batch * m * n * k < gpu_threshold() {
        return None;
    }
    let dev = gpu_device()?;
    let af: Vec<f32> = a.iter().map(|&x| x as f32).collect();
    let bf: Vec<f32> = b.iter().map(|&x| x as f32).collect();
    gpu_res(dev.batched_matmul(&af, &bf, batch, m, n, k))
}

/// **Atenção** (forward): `O = softmax(Q·Kᵀ·scale (+ máscara causal)) · V`, com `q`/`k`/`v` [s, d].
/// Na GPU (sequência grande, head_dim≤128) usa o kernel FLASH (AEP-20) — sem materializar a matriz
/// S×S de scores; senão CPU (mesma matemática). É a operação de um bloco de atenção de transformer.
pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor, scale: f64, causal: bool) -> Result<Tensor, String> {
    if q.shape != k.shape || q.shape != v.shape {
        return Err(err(Code::E0562, format!("attention: q, k, v must share shape; got {:?} {:?} {:?}", q.shape, k.shape, v.shape)));
    }
    if q.shape.len() < 2 {
        return Err(err(Code::E0562, "attention requires q, k, v of rank >= 2"));
    }
    let (s, d) = (q.shape[q.shape.len() - 2], q.shape[q.shape.len() - 1]);
    // n-d (rank > 2): atenção por LOTE — as dims antes das 2 últimas são o lote; cada fatia `[s,d]`
    // corre a atenção 2-D (mesma matemática). Fecha o limite rank-2 da atenção (AEP-0024).
    if q.shape.len() > 2 {
        let batch: usize = q.shape[..q.shape.len() - 2].iter().product::<usize>().max(1);
        let mut out = vec![0.0f64; batch * s * d];
        for bi in 0..batch {
            let off = bi * s * d;
            let slice = attention_2d(
                &q.data[off..off + s * d],
                &k.data[off..off + s * d],
                &v.data[off..off + s * d],
                s, d, scale, causal, None,
            );
            out[off..off + s * d].copy_from_slice(&slice);
        }
        return Ok(Tensor { shape: q.shape.clone(), data: out });
    }
    #[cfg(feature = "gpu-resident")]
    if s * s * d >= gpu_threshold() {
        if let Some(data) = gpu_attention(&q.data, &k.data, &v.data, s, d, scale, causal) {
            return Ok(Tensor { shape: vec![s, d], data: data? });
        }
    }
    Ok(Tensor { shape: vec![s, d], data: attention_2d(&q.data, &k.data, &v.data, s, d, scale, causal, None) })
}

/// Atenção 2-D com **máscara de padding de chaves** (AEP-0024): `mask[j]==false` ignora a chave `j`
/// no softmax. Uma linha de query cujas chaves estejam TODAS mascaradas devolve zeros (guarda de
/// linha-zero — sem NaN/÷0). `q`/`k`/`v` são `[s, d]`; `mask` tem comprimento `s`. CPU (forward).
pub fn attention_masked(q: &Tensor, k: &Tensor, v: &Tensor, scale: f64, causal: bool, mask: &[bool]) -> Result<Tensor, String> {
    if q.shape != k.shape || q.shape != v.shape || q.shape.len() != 2 {
        return Err(err(Code::E0562, "attention_masked requires 2-D q, k, v of equal shape"));
    }
    let (s, d) = (q.shape[0], q.shape[1]);
    if mask.len() != s {
        return Err(err(Code::E0562, format!("attention_masked: mask length {} != seq len {s}", mask.len())));
    }
    Ok(Tensor { shape: vec![s, d], data: attention_2d(&q.data, &k.data, &v.data, s, d, scale, causal, Some(mask)) })
}

/// Atenção 2-D `softmax(scale·Q·Kᵀ [, causal] [, key_mask])·V` sobre fatias planas `[s,d]` — núcleo
/// partilhado pela atenção n-d. Por linha de query: softmax estável sobre as chaves (causal → só
/// `j ≤ i`; `key_mask[j]==false` → chave `j` ignorada). GUARDA de linha totalmente mascarada (soma
/// das exponenciais == 0) → linha de zeros (NUNCA NaN/÷0 — AEP-0024, painel Hugunin).
#[allow(clippy::too_many_arguments)] // núcleo de atenção: q/k/v + s/d/scale/causal/key_mask são intrínsecos
fn attention_2d(q: &[f64], k: &[f64], v: &[f64], s: usize, d: usize, scale: f64, causal: bool, key_mask: Option<&[bool]>) -> Vec<f64> {
    let mut out = vec![0.0f64; s * d];
    for i in 0..s {
        let last = if causal { i + 1 } else { s };
        // pontuações só para as chaves ATIVAS (não mascaradas); guardamos o índice real de cada uma.
        let mut idx: Vec<usize> = Vec::with_capacity(last);
        let mut scores: Vec<f64> = Vec::with_capacity(last);
        for j in 0..last {
            if key_mask.is_some_and(|m| !m[j]) {
                continue; // chave de padding → ignorada
            }
            let mut dot = 0.0;
            for t in 0..d {
                dot += q[i * d + t] * k[j * d + t];
            }
            idx.push(j);
            scores.push(dot * scale);
        }
        let mx = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut sum = 0.0;
        for sc in &mut scores {
            *sc = (*sc - mx).exp();
            sum += *sc;
        }
        // linha totalmente mascarada → soma 0: emite zeros em vez de dividir por zero (sem NaN).
        if sum == 0.0 {
            continue;
        }
        for (jj, &p) in scores.iter().enumerate() {
            let (j, w) = (idx[jj], p / sum);
            for t in 0..d {
                out[i * d + t] += w * v[j * d + t];
            }
        }
    }
    out
}

/// Camada **linear** (FFN): `out = act(x @ w + bias)` — `x` (m×k), `w` (k×n), `bias` (n, broadcast
/// nas linhas). `act`: 0=none, 1=relu, 2=gelu. Na GPU (matriz grande) usa o kernel FUNDIDO (AEP-20)
/// — matmul+bias+activação num só launch; senão CPU (mesma matemática).
pub fn linear(x: &Tensor, w: &Tensor, bias: &Tensor, act: u32) -> Result<Tensor, String> {
    if x.shape.len() != 2 || w.shape.len() != 2 {
        return Err(err(Code::E0562, "linear requires 2-D x and w"));
    }
    let (m, k) = (x.shape[0], x.shape[1]);
    let (k2, n) = (w.shape[0], w.shape[1]);
    if k != k2 {
        return Err(err(Code::E0562, format!("linear: inner dims mismatch: [{m},{k}] @ [{k2},{n}]")));
    }
    if bias.data.len() != n {
        return Err(err(Code::E0562, format!("linear: bias length {} != {n}", bias.data.len())));
    }
    let apply = |v: f64| -> f64 {
        match act {
            1 => v.max(0.0),
            2 => {
                let inner = 0.797_884_560_802_865_4 * (v + 0.044715 * v * v * v);
                0.5 * v * (1.0 + inner.tanh())
            }
            _ => v,
        }
    };
    #[cfg(feature = "gpu-resident")]
    if m * n * k >= gpu_threshold() {
        if let Some(data) = gpu_linear(&x.data, &w.data, &bias.data, m, n, k, act) {
            return Ok(Tensor { shape: vec![m, n], data: data? });
        }
    }
    let mm = matmul(x, w)?;
    let mut data = mm.data;
    for r in 0..m {
        for c in 0..n {
            data[r * n + c] = apply(data[r * n + c] + bias.data[c]);
        }
    }
    Ok(Tensor { shape: vec![m, n], data })
}

/// `A0 @ A1 @ … @ An` mantendo os **intermédios residentes na GPU** (um só round-trip
/// para toda a cadeia, em vez de um por matmul). As dimensões têm de encadear. Sem
/// device GPU, cai num produto sequencial no CPU. Disponível com a feature `gpu`.
#[cfg(feature = "gpu-resident")]
pub fn matmul_chain(mats: &[Tensor]) -> Result<Tensor, String> {
    if mats.is_empty() {
        return Err(err(Code::E0562, "matmul_chain requires at least one matrix"));
    }
    if mats.len() == 1 {
        return Ok(mats[0].clone());
    }
    for (i, t) in mats.iter().enumerate() {
        if t.shape.len() != 2 {
            return Err(err(Code::E0562, format!("matmul_chain: matrix {i} is not 2-D")));
        }
    }
    for (i, w) in mats.windows(2).enumerate() {
        if w[0].shape[1] != w[1].shape[0] {
            return Err(format!(
                "matmul_chain: dimensions do not chain at {i}: [_, {}] @ [{}, _]",
                w[0].shape[1], w[1].shape[0]
            ));
        }
    }
    let (m, cols) = (mats[0].shape[0], mats.last().unwrap().shape[1]);
    match gpu_device() {
        Some(dev) => {
            // Intermédios RESIDENTES no device (um round-trip para toda a cadeia). Agnóstico
            // ao backend: usa o `GpuTensor` (wgpu ou CUDA).
            // kernels GPU em f32: converte na fronteira (o Tensor é f64).
            let to_f32 = |d: &[f64]| -> Vec<f32> { d.iter().map(|&x| x as f32).collect() };
            let mut acc: GpuTensor = dev
                .tensor(&to_f32(&mats[0].data), mats[0].shape[0], mats[0].shape[1])
                .map_err(gpu_err)?;
            for t in &mats[1..] {
                let next = dev.tensor(&to_f32(&t.data), t.shape[0], t.shape[1]).map_err(gpu_err)?;
                acc = acc.matmul(&next).map_err(gpu_err)?;
            }
            Ok(Tensor {
                shape: vec![m, cols],
                data: acc.to_vec().map_err(gpu_err)?.into_iter().map(|x| x as f64).collect(),
            })
        }
        None => {
            // fallback CPU: produto sequencial.
            let mut acc = mats[0].clone();
            for t in &mats[1..] {
                acc = matmul(&acc, t)?;
            }
            Ok(acc)
        }
    }
}

/// Um tensor denso row-major: forma + dados contíguos.
#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: Vec<f64>,
}

impl Tensor {
    /// Um vetor 1D.
    pub fn vector(data: Vec<f64>) -> Self {
        Tensor { shape: vec![data.len()], data }
    }

    /// Uma matriz `rows × cols` (row-major). `Err` se os dados não baterem certo.
    pub fn matrix(rows: usize, cols: usize, data: Vec<f64>) -> Result<Self, String> {
        // `rows*cols` verificado: antes 2⁶²×4 dava a volta para 0, a matriz "vazia" era
        // aceite e a operação seguinte (`@`) entrava em pânico.
        let Some(n) = rows.checked_mul(cols) else {
            return Err(format!("matrix: {rows}×{cols} overflows the element count"));
        };
        if data.len() != n {
            return Err(format!(
                "matrix: {} values do not fit a {rows}×{cols} matrix ({n} expected)",
                data.len(),
            ));
        }
        Ok(Tensor { shape: vec![rows, cols], data })
    }

    /// Um tensor de zeros com a forma dada.
    pub fn zeros(shape: Vec<usize>) -> Self {
        let n = shape.iter().product();
        Tensor { data: vec![0.0; n], shape }
    }
}

/// `[m,k] @ [k,n] -> [m,n]`. Verifica as dimensões internas (erro com causa raiz).
pub fn matmul(a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    // n-d (rank > 2 em qualquer operando): difunde pelo `bmm` (semântica NumPy — AEP-0024):
    // `[B,m,k] @ [k,n]`, `[m,k] @ [B,k,n]`, `[B,H,m,k] @ [B,H,k,n]`, etc. O caminho 2-D×2-D
    // (otimizado: GPU / repartição por cores) mantém-se em baixo para o caso comum.
    if a.shape.len() > 2 || b.shape.len() > 2 {
        return bmm(a, b);
    }
    if a.shape.len() != 2 || b.shape.len() != 2 {
        return Err(err(Code::E0562, "matmul requires two 2-D tensors"));
    }
    let (m, k) = (a.shape[0], a.shape[1]);
    let (k2, n) = (b.shape[0], b.shape[1]);
    if k != k2 {
        return Err(err(
            Code::E0562,
            format!("matmul: inner dimensions do not match: [{m}, {k}] @ [{k2}, {n}] ({k} vs {k2})"),
        ));
    }
    // Caminho GPU (feature `gpu`): só para matrizes grandes e se houver device GPU.
    #[cfg(feature = "gpu-resident")]
    if m * n * k >= gpu_threshold() {
        if let Some(data) = gpu_matmul(&a.data, &b.data, m, n, k) {
            return Ok(Tensor { shape: vec![m, n], data: data? });
        }
    }
    // Sem GPU: para matrizes grandes, reparte as linhas pelos cores (resultado
    // bit-a-bit idêntico ao sequencial — mesma ordem de soma por elemento).
    let threads = num_threads();
    if threads > 1 && m >= 2 && (m * n * k) as u64 >= CPU_PARALLEL_MACS {
        return matmul_parallel(a, b, threads);
    }
    let mut data = vec![0.0f64; m * n];
    mm_rows(&a.data, &b.data, 0, m, n, k, &mut data);
    Ok(Tensor { shape: vec![m, n], data })
}

/// Arredonda um `f32` à precisão **IEEE binary16 (f16)** (round-to-nearest-even), de volta a `f32`.
/// Sem dependências (não há `f16` na std). Trata normais, subnormais, overflow→inf, NaN.
fn round_f16(x: f32) -> f32 {
    let bits = x.to_bits();
    let sign = bits & 0x8000_0000;
    let aexp = ((bits >> 23) & 0xff) as i32; // expoente f32 (com bias 127)
    let mant = bits & 0x007f_ffff;
    if aexp == 0xff {
        // Inf/NaN → preserva (NaN vira um NaN f32 qualquer; basta não ser finito).
        return f32::from_bits(sign | 0x7f80_0000 | if mant != 0 { 0x0040_0000 } else { 0 });
    }
    let e = aexp - 127 + 15; // rebias para f16
    let half: u32 = if e >= 0x1f {
        0x7c00 // overflow → inf (em half)
    } else if e <= 0 {
        if e < -10 {
            0 // demasiado pequeno → ±0
        } else {
            // subnormal half: mantissa com o 1 implícito, deslocada.
            let m = mant | 0x0080_0000;
            let shift = (14 - e) as u32;
            let h = m >> shift;
            // round-to-nearest-even pelo bit deslocado + sticky.
            let rem = m & ((1 << shift) - 1);
            let halfway = 1u32 << (shift - 1);
            if rem > halfway || (rem == halfway && (h & 1) == 1) { h + 1 } else { h }
        }
    } else {
        // normal: 10 bits de mantissa.
        let h = ((e as u32) << 10) | (mant >> 13);
        let rem = mant & 0x1fff;
        if rem > 0x1000 || (rem == 0x1000 && (h & 1) == 1) { h + 1 } else { h }
    };
    let h16 = (sign >> 16) | half;
    f16_to_f32(h16 as u16)
}

/// Converte bits IEEE binary16 → `f32`.
fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h as u32) & 0x8000) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = ((h & 0x3ff) as u32) << 13;
    let bits = if exp == 0 {
        if mant == 0 {
            sign // ±0
        } else {
            // subnormal → normaliza
            let mut e = 127 - 15 + 1;
            let mut m = mant;
            while (m & 0x0080_0000) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | (m & 0x007f_ffff)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | mant // Inf/NaN
    } else {
        sign | ((exp + 127 - 15) << 23) | mant
    };
    f32::from_bits(bits)
}

/// Arredonda um `f32` à precisão **bfloat16** (top 16 bits, round-to-nearest-even). Mesma gama do
/// f32, 7 bits de mantissa — trivial e exacto (o expoente é idêntico ao do f32).
fn round_bf16(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    let bits = x.to_bits();
    let rounding = 0x7fff + ((bits >> 16) & 1);
    f32::from_bits((bits + rounding) & 0xffff_0000)
}

/// GEMM de PRECISÃO MISTA f16 (AEP-0024): cada entrada é arredondada a f16, com acumulação em
/// `f64`/`f32` — a semântica de treino/inferência mixed-precision. Na GPU (CUDA) usa o kernel
/// `matmul_f16` (validado em hardware); sem GPU, arredonda no CPU e faz o produto (reprodutível
/// por classe de device). Exposto no `.az` como `a.matmul_f16(b)`.
pub fn matmul_f16(a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    matmul_mixed(a, b, false)
}

/// GEMM de precisão mista **bf16** — ver [`matmul_f16`]. `a.matmul_bf16(b)` no `.az`.
pub fn matmul_bf16(a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    matmul_mixed(a, b, true)
}

fn matmul_mixed(a: &Tensor, b: &Tensor, bf16: bool) -> Result<Tensor, String> {
    let round = if bf16 { round_bf16 } else { round_f16 };
    // Arredonda um tensor inteiro à precisão escolhida (f16/bf16) preservando a forma — usado pelos
    // caminhos n-d e CPU, que diferem só no destino da matmul (uma definição, sem duplicação).
    let rounded = |t: &Tensor| Tensor {
        shape: t.shape.clone(),
        data: t.data.iter().map(|&x| round(x as f32) as f64).collect(),
    };
    // n-d (rank>2): arredonda as entradas à precisão e difunde pelo `bmm` (NumPy) — dá à precisão
    // mista a MESMA generalidade n-d do `matmul` (painel Hugunin).
    // NOTA de precisão (Guido/Hugunin): o caminho n-d arredonda as entradas a f16/bf16 mas a matmul
    // corre em `bmm` (acumulação f64 no CPU / GEMM f32 no GPU) — NÃO usa os kernels half-precision
    // dedicados (que são só 2-D). Numericamente fiel (entradas já truncadas), mas sem o throughput
    // half-precision do caminho 2-D. Documentado em MODULES.md / REPRODUCIBILITY.md.
    if a.shape.len() > 2 || b.shape.len() > 2 {
        return bmm(&rounded(a), &rounded(b));
    }
    if a.shape.len() != 2 || b.shape.len() != 2 {
        return Err(err(Code::E0562, "matmul_f16/bf16 require tensors of rank >= 2"));
    }
    let (m, k) = (a.shape[0], a.shape[1]);
    let (k2, n) = (b.shape[0], b.shape[1]);
    if k != k2 {
        return Err(err(Code::E0562, format!("matmul mixed: inner dims do not match: [{m},{k}] @ [{k2},{n}]")));
    }
    // GPU CUDA 2-D: kernels f16/bf16 dedicados (half-precision multiply, acumulação f32), validados
    // em hardware.
    #[cfg(feature = "gpu-cuda")]
    if let Some(dev) = gpu_device() {
        let af: Vec<f32> = a.data.iter().map(|&x| x as f32).collect();
        let bf: Vec<f32> = b.data.iter().map(|&x| x as f32).collect();
        let r = if bf16 { dev.matmul_bf16(&af, &bf, m, n, k) } else { dev.matmul_f16(&af, &bf, m, n, k) }
            .map_err(gpu_err)?;
        return Ok(Tensor { shape: vec![m, n], data: r.into_iter().map(|x| x as f64).collect() });
    }
    // CPU 2-D: arredonda cada entrada à precisão escolhida, depois matmul (acumulação f64).
    let (ar, br) = (rounded(a), rounded(b));
    let mut data = vec![0.0f64; m * n];
    mm_rows(&ar.data, &br.data, 0, m, n, k, &mut data);
    Ok(Tensor { shape: vec![m, n], data })
}

/// Kernel de matmul para um intervalo de linhas, ordem **ikj** (cache-friendly: `b`
/// e a linha de saída são percorridos contiguamente). `out` tem `nrows·n` elementos
/// e corresponde às linhas `row0..row0+nrows` de `A@B`. A acumulação por elemento de
/// saída percorre `p = 0..k` por ordem crescente — exatamente como o laço sequencial
/// clássico — pelo que o resultado em `f64` é **idêntico**, sequencial ou paralelo.
#[inline]
fn mm_rows(a: &[f64], b: &[f64], row0: usize, nrows: usize, n: usize, k: usize, out: &mut [f64]) {
    for slot in out.iter_mut() {
        *slot = 0.0;
    }
    for ri in 0..nrows {
        let i = row0 + ri;
        let arow = &a[i * k..i * k + k];
        let orow = &mut out[ri * n..ri * n + n];
        for p in 0..k {
            let aip = arow[p];
            let brow = &b[p * n..p * n + n];
            for (slot, &bpj) in orow.iter_mut().zip(brow) {
                *slot += aip * bpj;
            }
        }
    }
}

/// A partir de quantas multiplicações-acumulações (`m·n·k`) compensa repartir o
/// `matmul` de CPU pelos cores (abaixo disto, o custo de criar threads domina).
const CPU_PARALLEL_MACS: u64 = 1 << 16; // 65536 (ex.: 40×40×40)

/// Quantos worker threads usar por defeito (cores disponíveis).
pub fn num_threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// Nome do device de cálculo ATIVO para as operações grandes: `"gpu-cuda(...)"`, `"gpu-wgpu(...)"`
/// ou `"cpu"`. Torna a escolha GPU-vs-CPU um FACTO consultável de `.az` em vez de uma troca de modo
/// silenciosa — se foi compilado com `gpu-cuda`/`gpu` mas o driver/adapter falhou, isto diz `"cpu"`,
/// não mente. (Exposto em `.az` como `linalg.device()`.)
pub fn device_name() -> String {
    #[cfg(feature = "gpu-resident")]
    {
        use ayize_hal::Device;
        if let Some(d) = gpu_device() {
            return d.name().to_string();
        }
    }
    "cpu".to_string()
}

/// `matmul` **paralelo**: divide as linhas do resultado pelos `threads` workers
/// (cada um escreve a sua fatia disjunta). Resultado **idêntico** ao `matmul`
/// sequencial (mesmas operações, só repartidas) — é o despacho de eficiência para
/// matrizes grandes, sem dependências externas (a HAL acrescenta GPU/NPU/BLAS).
pub fn matmul_parallel(a: &Tensor, b: &Tensor, threads: usize) -> Result<Tensor, String> {
    if a.shape.len() != 2 || b.shape.len() != 2 {
        return Err(err(Code::E0562, "matmul requires two 2-D tensors"));
    }
    let (m, k) = (a.shape[0], a.shape[1]);
    let (k2, n) = (b.shape[0], b.shape[1]);
    if k != k2 {
        return Err(err(
            Code::E0562,
            format!("matmul: inner dimensions do not match: [{m}, {k}] @ [{k2}, {n}] ({k} vs {k2})"),
        ));
    }
    let threads = threads.max(1);
    let mut data = vec![0.0f64; m * n];
    let rows_per = m.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (t, out_chunk) in data.chunks_mut(rows_per * n).enumerate() {
            let (a, b) = (&a, &b);
            let row0 = t * rows_per;
            let nrows = out_chunk.len() / n;
            s.spawn(move || {
                mm_rows(&a.data, &b.data, row0, nrows, n, k, out_chunk);
            });
        }
    });
    Ok(Tensor { shape: vec![m, n], data })
}

/// Soma elemento-a-elemento (formas iguais).
pub fn add(a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    if a.shape != b.shape {
        return Err(err(Code::E0562, format!("add: shapes differ: {:?} vs {:?}", a.shape, b.shape)));
    }
    let data = a.data.iter().zip(&b.data).map(|(x, y)| x + y).collect();
    Ok(Tensor { shape: a.shape.clone(), data })
}

/// Multiplica todos os elementos por um escalar.
pub fn scale(a: &Tensor, s: f64) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().map(|x| x * s).collect() }
}

/// Transposta de uma matriz 2D.
pub fn transpose(a: &Tensor) -> Result<Tensor, String> {
    if a.shape.len() != 2 {
        return Err(err(Code::E0562, "transpose requires a 2-D tensor"));
    }
    let (r, c) = (a.shape[0], a.shape[1]);
    let mut data = vec![0.0f64; r * c];
    for i in 0..r {
        for j in 0..c {
            data[j * r + i] = a.data[i * c + j];
        }
    }
    Ok(Tensor { shape: vec![c, r], data })
}

/// `G @ Bᵀ` — o gradiente `dA` do `matmul(A, B)` no backward. Com a feature `gpu` e um
/// device disponível (e matriz grande), a transposta de `B` fica **residente na GPU** e
/// encadeia direto no matmul: sem transpor no CPU nem trazer o intermédio de volta —
/// primeiro passo do autograd device-aware. Sem GPU, é `matmul(G, transpose(B))`.
pub fn matmul_nt(g: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    if g.shape.len() != 2 || b.shape.len() != 2 {
        return Err(err(Code::E0562, "matmul_nt requires two 2-D tensors"));
    }
    let (m, n) = (g.shape[0], g.shape[1]);
    let (bk, bn) = (b.shape[0], b.shape[1]);
    if n != bn {
        return Err(format!(
            "matmul_nt: inner dimensions do not match: [{m}, {n}] @ [{bk}, {bn}]ᵀ ({n} vs {bn})"
        ));
    }
    #[cfg(feature = "gpu-resident")]
    if m * bk * n >= gpu_threshold() {
        if let Some(dev) = gpu_device() {
            // Bᵀ ([n, bk]) fica residente; G @ Bᵀ = [m, bk]. Kernels GPU em f32.
            let to_f32 = |d: &[f64]| -> Vec<f32> { d.iter().map(|&x| x as f32).collect() };
            let bt = dev.tensor(&to_f32(&b.data), bk, bn).and_then(|t| t.transpose()).map_err(gpu_err)?;
            let gt = dev.tensor(&to_f32(&g.data), m, n).map_err(gpu_err)?;
            let out = gt.matmul(&bt).and_then(|o| o.to_vec()).map_err(gpu_err)?;
            return Ok(Tensor { shape: vec![m, bk], data: out.into_iter().map(|x| x as f64).collect() });
        }
    }
    matmul(g, &transpose(b)?)
}

/// `Aᵀ @ G` — o gradiente `dB` do `matmul(A, B)` no backward. Como `matmul_nt`, a
/// transposta de `A` fica **residente na GPU** (feature `gpu`, matriz grande). Sem GPU,
/// é `matmul(transpose(A), G)`.
pub fn matmul_tn(a: &Tensor, g: &Tensor) -> Result<Tensor, String> {
    if a.shape.len() != 2 || g.shape.len() != 2 {
        return Err(err(Code::E0562, "matmul_tn requires two 2-D tensors"));
    }
    let (am, ak) = (a.shape[0], a.shape[1]);
    let (gm, gn) = (g.shape[0], g.shape[1]);
    if am != gm {
        return Err(format!(
            "matmul_tn: outer dimensions do not match: [{am}, {ak}]ᵀ @ [{gm}, {gn}] ({am} vs {gm})"
        ));
    }
    #[cfg(feature = "gpu-resident")]
    if ak * gn * am >= gpu_threshold() {
        if let Some(dev) = gpu_device() {
            // Aᵀ ([ak, am]) fica residente; Aᵀ @ G = [ak, gn]. Kernels GPU em f32.
            let to_f32 = |d: &[f64]| -> Vec<f32> { d.iter().map(|&x| x as f32).collect() };
            let at = dev.tensor(&to_f32(&a.data), am, ak).and_then(|t| t.transpose()).map_err(gpu_err)?;
            let gt = dev.tensor(&to_f32(&g.data), gm, gn).map_err(gpu_err)?;
            let out = at.matmul(&gt).and_then(|o| o.to_vec()).map_err(gpu_err)?;
            return Ok(Tensor { shape: vec![ak, gn], data: out.into_iter().map(|x| x as f64).collect() });
        }
    }
    matmul(&transpose(a)?, g)
}

/// Produto interno de dois vetores 1D do mesmo comprimento.
pub fn dot(a: &Tensor, b: &Tensor) -> Result<f64, String> {
    if a.shape.len() != 1 || b.shape.len() != 1 || a.shape != b.shape {
        return Err(err(Code::E0562, format!("dot: needs two 1-D vectors of equal length: {:?} vs {:?}", a.shape, b.shape)));
    }
    Ok(a.data.iter().zip(&b.data).map(|(x, y)| x * y).sum())
}

/// ReLU elemento-a-elemento: `max(0, x)`.
pub fn relu(a: &Tensor) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().map(|x| x.max(0.0)).collect() }
}

/// Softmax 1D, **numericamente estável** (subtrai o máximo antes de exponenciar).
pub fn softmax(a: &Tensor) -> Tensor {
    let max = a.data.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = a.data.iter().map(|x| (x - max).exp()).collect();
    let sum: f64 = exps.iter().sum();
    Tensor { shape: a.shape.clone(), data: exps.iter().map(|e| e / sum).collect() }
}

/// Índice do maior valor (1D).
pub fn argmax(a: &Tensor) -> usize {
    let mut best = 0;
    for i in 1..a.data.len() {
        if a.data[i] > a.data[best] {
            best = i;
        }
    }
    best
}

// ── Núcleo n-d (R6): strides, broadcasting, ufuncs, reduções por eixo ──
//
// O `Tensor` já guarda uma forma de rank arbitrário; estas funções dão-lhe a
// **álgebra n-d** que faltava (Hugunin): broadcasting estilo NumPy, ufuncs
// elemento-a-elemento, reduções por eixo, reshape e permute. O caminho 2-D do ML
// (`matmul`, `@`) fica intacto.

/// Strides row-major (contíguo) de uma forma.
fn strides_of(shape: &[usize]) -> Vec<usize> {
    let mut s = vec![1usize; shape.len()];
    for i in (0..shape.len().saturating_sub(1)).rev() {
        s[i] = s[i + 1] * shape[i + 1];
    }
    s
}

/// Forma do broadcasting de duas formas (regras NumPy: alinha à direita; cada dim
/// tem de ser igual, ou uma delas 1). Erro se forem incompatíveis.
pub fn broadcast_shape(a: &[usize], b: &[usize]) -> Result<Vec<usize>, String> {
    let n = a.len().max(b.len());
    let mut out = vec![0usize; n];
    for i in 0..n {
        let da = if i + a.len() < n { 1 } else { a[i + a.len() - n] };
        let db = if i + b.len() < n { 1 } else { b[i + b.len() - n] };
        out[i] = if da == db || db == 1 {
            da
        } else if da == 1 {
            db
        } else {
            return Err(format!("{}: shapes {a:?} and {b:?} are not broadcastable (axis {i}: {da} vs {db})", Code::E0562.as_str()
            ));
        };
    }
    Ok(out)
}

/// Offset de um `coord` (na forma já difundida) dentro de um tensor `t` (com
/// broadcasting: dims de tamanho 1 contribuem 0).
fn bcast_offset(coord: &[usize], tshape: &[usize], tstr: &[usize]) -> usize {
    let lead = coord.len() - tshape.len();
    let mut o = 0;
    for j in 0..tshape.len() {
        let c = if tshape[j] == 1 { 0 } else { coord[lead + j] };
        o += c * tstr[j];
    }
    o
}

/// Operação binária elemento-a-elemento **com broadcasting**.
pub fn ewise(a: &Tensor, b: &Tensor, f: impl Fn(f64, f64) -> f64) -> Result<Tensor, String> {
    let shape = broadcast_shape(&a.shape, &b.shape)?;
    let n: usize = shape.iter().product();
    let st = strides_of(&shape);
    let (sa, sb) = (strides_of(&a.shape), strides_of(&b.shape));
    let nd = shape.len();
    let mut data = Vec::with_capacity(n);
    let mut coord = vec![0usize; nd];
    for lin in 0..n {
        for (d, c) in coord.iter_mut().enumerate() {
            *c = (lin / st[d]) % shape[d];
        }
        let oa = bcast_offset(&coord, &a.shape, &sa);
        let ob = bcast_offset(&coord, &b.shape, &sb);
        data.push(f(a.data[oa], b.data[ob]));
    }
    Ok(Tensor { shape, data })
}

/// Ufunc: aplica `f` a cada elemento (mantém a forma).
pub fn map_unary(a: &Tensor, f: impl Fn(f64) -> f64) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().map(|x| f(*x)).collect() }
}

/// Redução ao longo de um eixo (`Some(ax)`) ou de tudo (`None`). `mean` divide pela
/// contagem; `keepdims` mantém o eixo reduzido com tamanho 1.
pub fn reduce(
    a: &Tensor,
    axis: Option<usize>,
    keepdims: bool,
    init: f64,
    f: impl Fn(f64, f64) -> f64,
    mean: bool,
) -> Result<Tensor, String> {
    match axis {
        None => {
            let mut acc = init;
            for &x in &a.data {
                acc = f(acc, x);
            }
            if mean && !a.data.is_empty() {
                acc /= a.data.len() as f64;
            }
            let shape = if keepdims { vec![1; a.shape.len()] } else { vec![] };
            Ok(Tensor { shape, data: vec![acc] })
        }
        Some(ax) => {
            if ax >= a.shape.len() {
                return Err(format!("{}: axis {ax} out of range for a {}-D tensor", Code::E0562.as_str(),
                    a.shape.len()
                ));
            }
            let st = strides_of(&a.shape);
            let axis_len = a.shape[ax];
            let mut out_shape = a.shape.clone();
            if keepdims {
                out_shape[ax] = 1;
            } else {
                out_shape.remove(ax);
            }
            let out_n: usize = out_shape.iter().product::<usize>().max(1);
            let out_st = strides_of(&out_shape);
            let nd = a.shape.len();
            let mut acc = vec![init; out_n];
            let mut coord = vec![0usize; nd];
            for lin in 0..a.data.len() {
                for (d, c) in coord.iter_mut().enumerate() {
                    *c = (lin / st[d]) % a.shape[d];
                }
                let oidx = if keepdims {
                    let mut o = 0;
                    for d in 0..nd {
                        let cd = if d == ax { 0 } else { coord[d] };
                        o += cd * out_st[d];
                    }
                    o
                } else {
                    let mut o = 0;
                    let mut k = 0;
                    for (d, &cd) in coord.iter().enumerate() {
                        if d == ax {
                            continue;
                        }
                        o += cd * out_st[k];
                        k += 1;
                    }
                    o
                };
                acc[oidx] = f(acc[oidx], a.data[lin]);
            }
            if mean && axis_len > 0 {
                for v in &mut acc {
                    *v /= axis_len as f64;
                }
            }
            Ok(Tensor { shape: out_shape, data: acc })
        }
    }
}

/// Nova forma com os mesmos dados (mesmo nº de elementos).
pub fn reshape(a: &Tensor, shape: Vec<usize>) -> Result<Tensor, String> {
    // O produto pode não caber em `usize`: então também não é o nº de elementos.
    let n = shape.iter().try_fold(1usize, |n, &d| n.checked_mul(d));
    if n != Some(a.data.len()) {
        return Err(format!("{}: cannot reshape {} elements into {shape:?}", Code::E0562.as_str(),
            a.data.len()
        ));
    }
    Ok(Tensor { shape, data: a.data.clone() })
}

/// Permuta os eixos (generaliza `transpose` para n-d).
pub fn permute(a: &Tensor, axes: &[usize]) -> Result<Tensor, String> {
    let nd = a.shape.len();
    if axes.len() != nd {
        return Err(format!("{}: permute needs {nd} axes, got {}", Code::E0562.as_str(), axes.len()));
    }
    let mut seen = vec![false; nd];
    for &ax in axes {
        if ax >= nd || seen[ax] {
            return Err(format!("{}: invalid permutation {axes:?} for {nd}-D tensor", Code::E0562.as_str()));
        }
        seen[ax] = true;
    }
    let st = strides_of(&a.shape);
    let new_shape: Vec<usize> = axes.iter().map(|&ax| a.shape[ax]).collect();
    let new_st = strides_of(&new_shape);
    let n = a.data.len();
    let mut data = vec![0f64; n];
    let mut newc = vec![0usize; nd];
    for (lin, slot) in data.iter_mut().enumerate() {
        for (d, c) in newc.iter_mut().enumerate() {
            *c = (lin / new_st[d]) % new_shape[d];
        }
        let mut old_off = 0;
        for i in 0..nd {
            old_off += newc[i] * st[axes[i]];
        }
        *slot = a.data[old_off];
    }
    Ok(Tensor { shape: new_shape, data })
}

/// Tensor preenchido com `v`.
pub fn full(shape: Vec<usize>, v: f64) -> Tensor {
    let n = shape.iter().product();
    Tensor { shape, data: vec![v; n] }
}

/// Vetor `[start, start+step, …)` com `n` elementos.
pub fn arange(n: usize, start: f64, step: f64) -> Tensor {
    Tensor { shape: vec![n], data: (0..n).map(|i| start + step * i as f64).collect() }
}

/// Um componente de `t[…]` como o programa o escreveu (AEP-0047 §1): uma posição, ou um
/// intervalo com os limites que tiver (`None` = o princípio ou o fim) e se é `..=`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sub {
    At(i64),
    Range(Option<i64>, Option<i64>, bool),
}

/// Um componente de `t[…]` já dentro do eixo: uma posição, ou `[início, fim)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pick {
    At(usize),
    Span(usize, usize),
}

fn show_shape(shape: &[usize]) -> String {
    format!("[{}]", shape.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", "))
}

/// Confere os componentes de `t[…]` contra a forma, eixo a eixo. Mais componentes do que eixos é
/// E0562; uma posição ou uma fatia fora do eixo é E0502. Não há índices negativos nem cortes
/// silenciosos: `t[-1]` e `t[0..99]` num eixo de 3 são erros.
pub fn resolve_subs(shape: &[usize], subs: &[Sub]) -> Result<Vec<Pick>, String> {
    if subs.len() > shape.len() {
        return Err(err(
            Code::E0562,
            format!("the index has {} components, but the tensor has {} axes (shape {})", subs.len(), shape.len(), show_shape(shape)),
        ));
    }
    subs.iter()
        .zip(shape)
        .enumerate()
        .map(|(axis, (sub, &len))| match *sub {
            Sub::At(i) => match usize::try_from(i) {
                Ok(u) if u < len => Ok(Pick::At(u)),
                _ => {
                    let hint = if i < 0 && len > 0 { format!("; there are no negative indices: the last is {}", len - 1) } else { String::new() };
                    Err(err(
                        Code::E0502,
                        format!("index {i} out of range for axis {axis} of a tensor of shape {} (0..{len}){hint}", show_shape(shape)),
                    ))
                }
            },
            Sub::Range(lo, hi, inclusive) => {
                let start = lo.unwrap_or(0);
                let end = match hi {
                    Some(h) if inclusive => h.checked_add(1),
                    Some(h) => Some(h),
                    None => i64::try_from(len).ok(),
                };
                match (usize::try_from(start), end.map(usize::try_from)) {
                    (Ok(a), Some(Ok(e))) if a <= e && e <= len => Ok(Pick::Span(a, e)),
                    (a, e) => {
                        let show = |x: Option<i64>| x.map_or(String::new(), |n| n.to_string());
                        let dots = if inclusive { "..=" } else { ".." };
                        let backwards = matches!((a, e), (Ok(a), Some(Ok(e))) if a > e && a <= len);
                        let why = if backwards { "starts after it ends" } else { "out of range" };
                        Err(err(
                            Code::E0502,
                            format!(
                                "slice {}{dots}{} {why} for axis {axis} of a tensor of shape {} (0..={len})",
                                show(lo),
                                show(hi),
                                show_shape(shape)
                            ),
                        ))
                    }
                }
            }
        })
        .collect()
}

/// A forma de `t[picks]` e, por ordem, a posição em `t.data` de cada elemento do resultado. Um
/// eixo com `At` sai da forma; um eixo sem componente fica inteiro. Com todos os eixos em `At`, a
/// forma é `[]` (um elemento).
pub fn pick_plan(shape: &[usize], picks: &[Pick]) -> (Vec<usize>, Vec<usize>) {
    let st = strides_of(shape);
    // Por eixo: o início e quantos se tiram, e se o eixo fica no resultado.
    let axes: Vec<(usize, usize, bool)> = (0..shape.len())
        .map(|d| match picks.get(d) {
            Some(Pick::At(i)) => (*i, 1, false),
            Some(Pick::Span(a, e)) => (*a, e - a, true),
            None => (0, shape[d], true),
        })
        .collect();
    let out_shape: Vec<usize> = axes.iter().filter(|a| a.2).map(|a| a.1).collect();
    let n: usize = axes.iter().map(|a| a.1).product();
    let mut offsets = Vec::with_capacity(n);
    let mut coord = vec![0usize; shape.len()];
    for _ in 0..n {
        offsets.push(coord.iter().zip(&axes).zip(&st).map(|((c, a), s)| (c + a.0) * s).sum());
        // O contador: o último eixo anda mais depressa.
        for d in (0..shape.len()).rev() {
            coord[d] += 1;
            if coord[d] < axes[d].1 {
                break;
            }
            coord[d] = 0;
        }
    }
    (out_shape, offsets)
}

/// `t[picks]`: uma cópia (o tensor não tem *strides*). Com todos os eixos em `At`, a forma é `[]`.
pub fn pick(t: &Tensor, picks: &[Pick]) -> Tensor {
    let (shape, offsets) = pick_plan(&t.shape, picks);
    Tensor { shape, data: offsets.iter().map(|&o| t.data[o]).collect() }
}

/// Junta `ts` no eixo `axis`, que tem de existir; as outras dimensões têm de ser iguais (E0562).
pub fn cat(ts: &[&Tensor], axis: usize) -> Result<Tensor, String> {
    let first = ts.first().ok_or_else(|| err(Code::E0562, "cat: the list of tensors is empty"))?;
    let nd = first.shape.len();
    if axis >= nd {
        return Err(err(Code::E0562, format!("cat: axis {axis} does not exist in a tensor of shape {}", show_shape(&first.shape))));
    }
    for (k, t) in ts.iter().enumerate() {
        let same = t.shape.len() == nd && (0..nd).all(|d| d == axis || t.shape[d] == first.shape[d]);
        if !same {
            return Err(err(
                Code::E0562,
                format!(
                    "cat: tensor {k} has shape {}, but on axis {axis} only that dimension may differ from {}",
                    show_shape(&t.shape),
                    show_shape(&first.shape)
                ),
            ));
        }
    }
    let outer: usize = first.shape[..axis].iter().product();
    let inner: usize = first.shape[axis + 1..].iter().product();
    let mut shape = first.shape.clone();
    shape[axis] = ts.iter().map(|t| t.shape[axis]).sum();
    let mut data = Vec::with_capacity(shape.iter().product());
    for o in 0..outer {
        for t in ts {
            let block = t.shape[axis] * inner;
            data.extend_from_slice(&t.data[o * block..(o + 1) * block]);
        }
    }
    Ok(Tensor { shape, data })
}

/// Empilha `ts`, todos da mesma forma, num eixo novo na posição `axis` (`0..=rank`).
pub fn stack(ts: &[&Tensor], axis: usize) -> Result<Tensor, String> {
    let first = ts.first().ok_or_else(|| err(Code::E0562, "stack: the list of tensors is empty"))?;
    if axis > first.shape.len() {
        return Err(err(
            Code::E0562,
            format!("stack: axis {axis} is past the new rank {} of shape {}", first.shape.len() + 1, show_shape(&first.shape)),
        ));
    }
    if let Some((k, t)) = ts.iter().enumerate().find(|(_, t)| t.shape != first.shape) {
        return Err(err(
            Code::E0562,
            format!("stack: tensor {k} has shape {}, but stack needs equal shapes ({})", show_shape(&t.shape), show_shape(&first.shape)),
        ));
    }
    let mut shape = first.shape.clone();
    shape.insert(axis, 1);
    let lifted: Vec<Tensor> = ts.iter().map(|t| Tensor { shape: shape.clone(), data: t.data.clone() }).collect();
    cat(&lifted.iter().collect::<Vec<_>>(), axis)
}

/// A máscara `n × n` com uns em `j <= i + k` (`lower`, o `tril`) ou em `j >= i + k` (o `triu`).
/// A máscara causal de uma atenção é `tri_mask(T, 0, true)`.
pub fn tri_mask(n: usize, k: i64, lower: bool) -> Tensor {
    let mut data = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..n {
            let (i, j) = (i as i64, j as i64);
            let keep = if lower { j <= i + k } else { j >= i + k };
            if keep {
                data[(i * n as i64 + j) as usize] = 1.0;
            }
        }
    }
    Tensor { shape: vec![n, n], data }
}

/// `t.tril(k)` / `t.triu(k)`: um tensor 2-D com zeros fora do triângulo.
pub fn tri_keep(t: &Tensor, k: i64, lower: bool) -> Result<Tensor, String> {
    let what = if lower { "tril" } else { "triu" };
    let [r, c] = t.shape[..] else {
        return Err(err(Code::E0562, format!("{what}: needs a 2-D tensor, got shape {}", show_shape(&t.shape))));
    };
    let mut out = t.clone();
    for i in 0..r {
        for j in 0..c {
            let (ii, jj) = (i as i64, j as i64);
            let keep = if lower { jj <= ii + k } else { jj >= ii + k };
            if !keep {
                out.data[i * c + j] = 0.0;
            }
        }
    }
    Ok(out)
}

/// Sub-região `[start, end)` ao longo de um eixo (cópia). Os outros eixos ficam inteiros.
pub fn slice(a: &Tensor, axis: usize, start: usize, end: usize) -> Result<Tensor, String> {
    if axis >= a.shape.len() {
        return Err(format!("{}: axis {axis} out of range for a {}-D tensor", Code::E0562.as_str(), a.shape.len()));
    }
    if start > end || end > a.shape[axis] {
        return Err(format!("{}: slice [{start},{end}) out of range for axis {axis} (len {})", Code::E0562.as_str(),
            a.shape[axis]
        ));
    }
    let mut out_shape = a.shape.clone();
    out_shape[axis] = end - start;
    let st = strides_of(&a.shape);
    let out_st = strides_of(&out_shape);
    let n: usize = out_shape.iter().product();
    let nd = a.shape.len();
    let mut data = vec![0f64; n];
    let mut coord = vec![0usize; nd];
    for (lin, slot) in data.iter_mut().enumerate() {
        for (d, c) in coord.iter_mut().enumerate() {
            *c = (lin / out_st[d]) % out_shape[d];
        }
        let mut src = 0;
        for d in 0..nd {
            let c = if d == axis { coord[d] + start } else { coord[d] };
            src += c * st[d];
        }
        *slot = a.data[src];
    }
    Ok(Tensor { shape: out_shape, data })
}

/// Matmul **em lote**: trata os 2 últimos eixos como matriz e itera os eixos de lote
/// (que têm de coincidir). `[..B.., m, k] @ [..B.., k, n] -> [..B.., m, n]`.
pub fn bmm(a: &Tensor, b: &Tensor) -> Result<Tensor, String> {
    if a.shape.len() < 2 || b.shape.len() < 2 {
        return Err(err(Code::E0562, "bmm needs tensors of rank >= 2"));
    }
    let (am, ak) = (a.shape[a.shape.len() - 2], a.shape[a.shape.len() - 1]);
    let (bk, bn) = (b.shape[b.shape.len() - 2], b.shape[b.shape.len() - 1]);
    if ak != bk {
        return Err(format!("{}: bmm inner dims differ ({ak} vs {bk})", Code::E0562.as_str()));
    }
    let abatch = &a.shape[..a.shape.len() - 2];
    let bbatch = &b.shape[..b.shape.len() - 2];
    // O lote difunde por regras NumPy (`[B,m,k] @ [k,n]`, `[1,m,k] @ [B,k,n]`, etc.) — AEP-0024.
    let (bshape, a_str, b_str) = bcast_batch(abatch, bbatch)?;
    let batch: usize = bshape.iter().product::<usize>().max(1);
    let mut out_shape = bshape.clone();
    out_shape.push(am);
    out_shape.push(bn);
    let (amat, bmat, omat) = (am * ak, bk * bn, am * bn);
    // Caminho rápido: lotes IDÊNTICOS (sem difusão) → kernel GPU (lote contíguo) / loop contíguo.
    if abatch == bbatch {
        #[cfg(feature = "gpu-resident")]
        if let Some(data) = gpu_bmm(&a.data, &b.data, batch, am, bn, ak) {
            return Ok(Tensor { shape: out_shape, data: data? });
        }
        let mut data = vec![0f64; batch * omat];
        for bi in 0..batch {
            bmm_one(&a.data, bi * amat, &b.data, bi * bmat, &mut data, bi * omat, am, bn, ak);
        }
        return Ok(Tensor { shape: out_shape, data });
    }
    // Caminho de DIFUSÃO (CPU): cada lote de saída mapeia, pelas strides difundidas, ao offset de
    // lote de cada operando (stride 0 num eixo difundido). O bmm GPU assume lotes contíguos por
    // operando, por isso a difusão fica no host (correto; sem mudar o kernel).
    let bl = bshape.len();
    let mut data = vec![0f64; batch * omat];
    for bi in 0..batch {
        // decodifica `bi` num multi-índice row-major sobre `bshape` e projeta nos operandos.
        let (mut a_bi, mut b_bi, mut rem) = (0usize, 0usize, bi);
        for ax in 0..bl {
            let stride_out: usize = bshape[ax + 1..].iter().product();
            let idx = rem / stride_out.max(1);
            rem %= stride_out.max(1);
            a_bi += idx * a_str[ax];
            b_bi += idx * b_str[ax];
        }
        bmm_one(&a.data, a_bi * amat, &b.data, b_bi * bmat, &mut data, bi * omat, am, bn, ak);
    }
    Ok(Tensor { shape: out_shape, data })
}

/// Um produto matriz-matriz `m×k @ k×n` row-major nos offsets dados (núcleo partilhado do `bmm`).
#[allow(clippy::too_many_arguments)]
fn bmm_one(a: &[f64], a_off: usize, b: &[f64], b_off: usize, out: &mut [f64], o_off: usize, m: usize, n: usize, k: usize) {
    for i in 0..m {
        for j in 0..n {
            let mut acc = 0.0f64;
            for p in 0..k {
                acc += a[a_off + i * k + p] * b[b_off + p * n + j];
            }
            out[o_off + i * n + j] = acc;
        }
    }
}

/// Forma de lote difundida + strides de lote de cada operando (`(bshape, strides_a, strides_b)`).
type BcastBatch = (Vec<usize>, Vec<usize>, Vec<usize>);

/// Difunde (broadcast NumPy) duas formas de LOTE. Devolve `(forma_difundida, strides_a, strides_b)`,
/// onde cada *stride de lote* mapeia um eixo da saída ao passo no espaço de lote do operando — `0` num
/// eixo difundido (dim 1) ou ausente. Erro E0562 se incompatíveis. AEP-0024.
fn bcast_batch(a: &[usize], b: &[usize]) -> Result<BcastBatch, String> {
    let l = a.len().max(b.len());
    let mut out = vec![0usize; l];
    for i in 0..l {
        let da = if i + a.len() < l { 1 } else { a[i + a.len() - l] };
        let db = if i + b.len() < l { 1 } else { b[i + b.len() - l] };
        out[i] = if da == db {
            da
        } else if da == 1 {
            db
        } else if db == 1 {
            da
        } else {
            return Err(err(Code::E0562, format!("bmm: batch dims not broadcastable ({a:?} vs {b:?})")));
        };
    }
    // strides contíguos (row-major) sobre as dims REAIS do operando (alinhadas à direita), a 0 onde
    // a dim é 1 → difusão (não avança no operando enquanto o índice de saída varre esse eixo).
    let strides = |d: &[usize]| -> Vec<usize> {
        let mut s = vec![0usize; l];
        let mut acc = 1usize;
        for i in (0..l).rev() {
            let dim = if i + d.len() < l { 1 } else { d[i + d.len() - l] };
            s[i] = if dim == 1 { 0 } else { acc };
            acc *= dim;
        }
        s
    };
    let (sa, sb) = (strides(a), strides(b));
    Ok((out, sa, sb))
}

/// Variância da população sobre todos os elementos (média dos desvios ao quadrado).
pub fn var_all(a: &Tensor) -> f64 {
    if a.data.is_empty() {
        return 0.0;
    }
    let mean = a.data.iter().sum::<f64>() / a.data.len() as f64;
    a.data.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / a.data.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: &[f64], b: &[f64]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    // Só a função pura: `set_gpu_threshold` é estado global do processo e mexer-lhe aqui
    // mudaria o caminho (GPU/CPU) de outros testes a correr em paralelo.
    #[test]
    fn limiar_gpu_lido_do_ambiente() {
        assert_eq!(threshold_from_env(None), DEFAULT_GPU_MATMUL_THRESHOLD);
        assert_eq!(threshold_from_env(Some("")), DEFAULT_GPU_MATMUL_THRESHOLD);
        assert_eq!(threshold_from_env(Some("0")), 0);
        assert_eq!(threshold_from_env(Some(" 1073741824 ")), 1 << 30);
        assert_eq!(threshold_from_env(Some("1_000_000")), 1_000_000);
        // Inválidos: aviso no stderr + valor por omissão (nunca um valor inventado).
        assert_eq!(threshold_from_env(Some("-5")), DEFAULT_GPU_MATMUL_THRESHOLD);
        assert_eq!(threshold_from_env(Some("muito")), DEFAULT_GPU_MATMUL_THRESHOLD);
    }

    // ── n-d (R6) ──

    #[test]
    fn broadcasting_2x3_mais_2x1() {
        let m = Tensor { shape: vec![2, 3], data: vec![0., 1., 2., 3., 4., 5.] };
        let col = Tensor { shape: vec![2, 1], data: vec![10., 20.] };
        let r = ewise(&m, &col, |x, y| x + y).unwrap();
        assert_eq!(r.shape, vec![2, 3]);
        assert!(approx(&r.data, &[10., 11., 12., 23., 24., 25.]));
    }

    #[test]
    fn broadcasting_linha_e_coluna() {
        // [3,1] + [1,4] -> [3,4] (outer sum)
        let a = Tensor { shape: vec![3, 1], data: vec![0., 10., 20.] };
        let b = Tensor { shape: vec![1, 4], data: vec![1., 2., 3., 4.] };
        let r = ewise(&a, &b, |x, y| x + y).unwrap();
        assert_eq!(r.shape, vec![3, 4]);
        assert!(approx(&r.data, &[1., 2., 3., 4., 11., 12., 13., 14., 21., 22., 23., 24.]));
    }

    #[test]
    fn broadcasting_incompativel_e_erro() {
        let a = Tensor { shape: vec![2, 3], data: vec![0.; 6] };
        let b = Tensor { shape: vec![2, 4], data: vec![0.; 8] };
        assert!(ewise(&a, &b, |x, y| x + y).is_err());
    }

    #[test]
    fn reducao_por_eixo() {
        let m = Tensor { shape: vec![2, 3], data: vec![1., 2., 3., 4., 5., 6.] };
        let s0 = reduce(&m, Some(0), false, 0.0, |a, b| a + b, false).unwrap();
        assert_eq!(s0.shape, vec![3]);
        assert!(approx(&s0.data, &[5., 7., 9.]));
        let s1 = reduce(&m, Some(1), false, 0.0, |a, b| a + b, false).unwrap();
        assert_eq!(s1.shape, vec![2]);
        assert!(approx(&s1.data, &[6., 15.]));
        // mean de tudo
        let all = reduce(&m, None, false, 0.0, |a, b| a + b, true).unwrap();
        assert!(approx(&all.data, &[3.5]));
    }

    #[test]
    fn reshape_e_permute() {
        let a = arange(6, 0.0, 1.0);
        let m = reshape(&a, vec![2, 3]).unwrap();
        assert_eq!(m.shape, vec![2, 3]);
        let t = permute(&m, &[1, 0]).unwrap();
        assert_eq!(t.shape, vec![3, 2]);
        // [[0,1,2],[3,4,5]]^T = [[0,3],[1,4],[2,5]]
        assert!(approx(&t.data, &[0., 3., 1., 4., 2., 5.]));
        assert!(reshape(&a, vec![4, 2]).is_err()); // 6 != 8
    }

    #[test]
    fn ufunc_mantem_forma() {
        let m = Tensor { shape: vec![2, 2], data: vec![0., 1., 2., 3.] };
        let e = map_unary(&m, |x| x.exp());
        assert_eq!(e.shape, vec![2, 2]);
        assert!((e.data[0] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn slice_por_eixo() {
        let m = reshape(&arange(12, 0.0, 1.0), vec![3, 4]).unwrap();
        let s = slice(&m, 1, 1, 3).unwrap(); // colunas 1..3
        assert_eq!(s.shape, vec![3, 2]);
        assert!(approx(&s.data, &[1., 2., 5., 6., 9., 10.]));
        assert!(slice(&m, 1, 2, 9).is_err()); // fora dos limites
    }

    #[test]
    fn bmm_em_lote() {
        // 2 lotes de 2x2 @ identidade-ish
        let a = reshape(&arange(8, 1.0, 1.0), vec![2, 2, 2]).unwrap();
        let b = full(vec![2, 2, 2], 1.0);
        let c = bmm(&a, &b).unwrap();
        assert_eq!(c.shape, vec![2, 2, 2]);
        assert!(approx(&c.data, &[3., 3., 7., 7., 11., 11., 15., 15.]));
        // dims de lote INCOMPATÍVEIS (2 vs 3, nenhum é 1) → erro
        assert!(bmm(&a, &full(vec![3, 2, 2], 1.0)).is_err());
    }

    #[test]
    fn round_f16_bf16_corretos() {
        // valores exactamente representáveis em f16/bf16 → inalterados.
        for &x in &[0.0f32, 1.0, -2.0, 0.5, 256.0] {
            assert_eq!(round_f16(x), x, "f16 exacto {x}");
            assert_eq!(round_bf16(x), x, "bf16 exacto {x}");
        }
        // f16 de 0.1 ≈ 0.099975586 (valor binary16 canónico).
        assert!((round_f16(0.1) - 0.099_975_586).abs() < 1e-6);
        // f16 overflow (> 65504) → inf.
        assert!(round_f16(1.0e5).is_infinite());
        // bf16 mantém a gama do f32 (não transborda); menos precisão que f16.
        assert!(round_bf16(1.0e5).is_finite());
        assert!((round_f16(1.0) - 1.0).abs() < 1e-9 && (round_bf16(1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn matmul_f16_bf16_cpu_proximo_de_f64() {
        // AEP-0024: caminho CPU (sem GPU) — arredonda a f16/bf16 e multiplica; perto da ref f64.
        let a = Tensor { shape: vec![2, 3], data: vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6] };
        let b = Tensor { shape: vec![3, 2], data: vec![0.7, 0.8, 0.9, 1.0, 1.1, 1.2] };
        let exact = matmul(&a, &b).unwrap();
        let f16 = matmul_f16(&a, &b).unwrap();
        let bf16 = matmul_bf16(&a, &b).unwrap();
        assert_eq!(f16.shape, vec![2, 2]);
        for i in 0..4 {
            assert!((f16.data[i] - exact.data[i]).abs() < 1e-2, "f16 ~ f64");
            assert!((bf16.data[i] - exact.data[i]).abs() < 5e-2, "bf16 ~ f64");
        }
        assert!(matmul_f16(&a, &a).is_err()); // dims incompatíveis

        // rank>2 (McKinney): valida VALORES, não só forma — `[B,m,k]@[k,n]` arredonda e difunde via
        // bmm; resultado == round-then-bmm e perto da ref f64 por lote.
        let a3 = Tensor { shape: vec![2, 2, 3], data: (0..12).map(|i| 0.1 * (i as f64 + 1.0)).collect() };
        let f16_3 = matmul_f16(&a3, &b).unwrap();
        assert_eq!(f16_3.shape, vec![2, 2, 2]);
        let exact3 = matmul(&a3, &b).unwrap(); // bmm f64
        for i in 0..f16_3.data.len() {
            assert!((f16_3.data[i] - exact3.data[i]).abs() < 1e-1, "f16 rank-3 ~ f64");
        }
    }

    #[test]
    fn attention_masked_guarda_linha_zero() {
        // AEP-0024: máscara de padding + guarda de linha totalmente mascarada → zeros, nunca NaN.
        let q = Tensor { shape: vec![2, 2], data: vec![1.0, 0.0, 0.0, 1.0] };
        // mask = [true, false]: a chave 1 é ignorada → ambas as queries só atendem à chave 0.
        let m = attention_masked(&q, &q, &q, 1.0, false, &[true, false]).unwrap();
        assert_eq!(m.shape, vec![2, 2]);
        // só a chave 0 ([1,0]) é atendida → toda a saída == v[0] = [1,0].
        assert!(approx(&m.data, &[1.0, 0.0, 1.0, 0.0]));
        assert!(m.data.iter().all(|x| x.is_finite()), "sem NaN/inf");
        // CAUSAL + mascarar a chave 0: a query 0 fica SEM chaves ativas (j≤0 e mask[0]=false) →
        // linha de zeros (guarda), não NaN.
        let z = attention_masked(&q, &q, &q, 1.0, true, &[false, true]).unwrap();
        assert!(approx(&z.data[..2], &[0.0, 0.0]), "linha totalmente mascarada → zeros");
        assert!(z.data.iter().all(|x| x.is_finite()), "guarda evita NaN");
        // comprimento de máscara errado → erro.
        assert!(attention_masked(&q, &q, &q, 1.0, false, &[true]).is_err());
    }

    #[test]
    fn attention_nd_por_lote() {
        // AEP-0024: atenção rank>2 corre por lote; cada fatia [s,d] == atenção 2-D.
        let q1 = Tensor { shape: vec![2, 2], data: vec![1., 0., 0., 1.] };
        let single = attention(&q1, &q1, &q1, 0.5, false).unwrap();
        // 2 lotes IGUAIS empilhados → cada lote == o resultado 2-D.
        let mut d = q1.data.clone();
        d.extend(q1.data.clone());
        let qb = Tensor { shape: vec![2, 2, 2], data: d };
        let batched = attention(&qb, &qb, &qb, 0.5, false).unwrap();
        assert_eq!(batched.shape, vec![2, 2, 2]);
        assert!(approx(&batched.data[..4], &single.data));
        assert!(approx(&batched.data[4..], &single.data));
        // formas divergentes → erro
        assert!(attention(&q1, &qb, &qb, 0.5, false).is_err());
    }

    #[test]
    fn matmul_nd_difunde_via_bmm() {
        // AEP-0024: matmul com rank>2 delega no bmm difundido; 2-D×2-D mantém o caminho otimizado.
        let a = reshape(&arange(8, 1.0, 1.0), vec![2, 2, 2]).unwrap();
        let nd = matmul(&a, &full(vec![2, 2], 1.0)).unwrap(); // [2,2,2] @ [2,2]
        assert_eq!(nd.shape, vec![2, 2, 2]);
        assert!(approx(&nd.data, &[3., 3., 7., 7., 11., 11., 15., 15.]));
        // 2-D continua a funcionar (caminho rápido inalterado).
        let m2 = matmul(&full(vec![2, 3], 2.0), &full(vec![3, 2], 1.0)).unwrap();
        assert_eq!(m2.shape, vec![2, 2]);
        assert!(approx(&m2.data, &[6., 6., 6., 6.]));
    }

    #[test]
    fn bmm_broadcasting() {
        // AEP-0024: difusão de lote NumPy.
        let a = reshape(&arange(8, 1.0, 1.0), vec![2, 2, 2]).unwrap(); // 2 lotes
        // `[2,2,2] @ [2,2]` — b (rank-2) difunde para os 2 lotes → == b difundido a [2,2,2].
        let c = bmm(&a, &full(vec![2, 2], 1.0)).unwrap();
        assert_eq!(c.shape, vec![2, 2, 2]);
        assert!(approx(&c.data, &[3., 3., 7., 7., 11., 11., 15., 15.]));
        // `[1,2,2] @ [2,2,2]` — a difunde para os 2 lotes de b.
        let a1 = Tensor { shape: vec![1, 2, 2], data: vec![1., 2., 3., 4.] };
        let b2 = Tensor { shape: vec![2, 2, 2], data: vec![1., 0., 0., 1., 2., 0., 0., 2.] }; // I, 2I
        let d = bmm(&a1, &b2).unwrap();
        assert_eq!(d.shape, vec![2, 2, 2]);
        assert!(approx(&d.data, &[1., 2., 3., 4., 2., 4., 6., 8.])); // a@I=a, a@2I=2a
        // dims de lote multi-eixo: `[2,1,m,k] @ [1,3,k,n]` → `[2,3,m,n]`.
        let x = full(vec![2, 1, 2, 2], 1.0);
        let y = full(vec![1, 3, 2, 2], 1.0);
        let z = bmm(&x, &y).unwrap();
        assert_eq!(z.shape, vec![2, 3, 2, 2]);
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn bmm_gpu_grande_igual_ao_cpu() {
        // Acima do limiar, bmm despacha para o kernel batched da GPU; o resultado tem de bater com
        // a referência CPU (triple-loop) dentro da tolerância f32. Salta sem device.
        if gpu_device().is_none() {
            eprintln!("sem device GPU — teste saltado");
            return;
        }
        let (batch, m, n, k) = (8usize, 16usize, 16usize, 128usize); // 8·16·16·128 = 2^18 ≥ limiar
        let a = Tensor {
            shape: vec![batch, m, k],
            data: (0..batch * m * k).map(|i| (i as f64 * 0.001).sin()).collect(),
        };
        let b = Tensor {
            shape: vec![batch, k, n],
            data: (0..batch * k * n).map(|i| (i as f64 * 0.002).cos()).collect(),
        };
        let got = bmm(&a, &b).unwrap();
        // referência CPU explícita (triple-loop f64).
        let mut want = vec![0.0f64; batch * m * n];
        for bi in 0..batch {
            for i in 0..m {
                for j in 0..n {
                    let mut acc = 0.0;
                    for p in 0..k {
                        acc += a.data[bi * m * k + i * k + p] * b.data[bi * k * n + p * n + j];
                    }
                    want[bi * m * n + i * n + j] = acc;
                }
            }
        }
        assert_eq!(got.shape, vec![batch, m, n]);
        for (x, w) in got.data.iter().zip(&want) {
            assert!((x - w).abs() < 1e-3, "bmm gpu {x} vs cpu {w}");
        }
    }

    #[test]
    fn var_populacional() {
        let v = arange(5, 1.0, 1.0); // [1,2,3,4,5], média 3
        assert!((var_all(&v) - 2.0).abs() < 1e-5);
    }

    #[test]
    fn matmul_3d_difunde_via_bmm() {
        // AEP-0024: matmul rank>2 já NÃO rejeita — delega no bmm (n-d). `[2,2,2] @ [2,2,2]` lote-igual.
        let a = Tensor { shape: vec![2, 2, 2], data: vec![1.; 8] };
        let r = matmul(&a, &a).unwrap();
        assert_eq!(r.shape, vec![2, 2, 2]);
        // inner dims incompatíveis continuam a errar (a: k=2; bad: k=3 ≠ 2).
        let bad = Tensor { shape: vec![2, 3, 4], data: vec![0.; 24] };
        assert!(matmul(&a, &bad).is_err());
    }

    #[test]
    fn matmul_2x2() {
        // [[1,2],[3,4]] @ [[5,6],[7,8]] = [[19,22],[43,50]]
        let a = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let b = Tensor::matrix(2, 2, vec![5.0, 6.0, 7.0, 8.0]).unwrap();
        let c = matmul(&a, &b).unwrap();
        assert_eq!(c.shape, vec![2, 2]);
        assert!(approx(&c.data, &[19.0, 22.0, 43.0, 50.0]));
    }

    #[test]
    fn matmul_nt_tn_corretos() {
        // dA = G @ Bᵀ e dB = Aᵀ @ G — têm de bater com a forma explícita
        // matmul(_, transpose(_)). (Caminho CPU; valida a matemática do helper.)
        let g = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        let b = Tensor::matrix(4, 3, (0..12).map(|i| i as f64).collect()).unwrap();
        let nt = matmul_nt(&g, &b).unwrap();
        let nt_ref = matmul(&g, &transpose(&b).unwrap()).unwrap();
        assert_eq!((nt.shape.clone(), nt.data.clone()), (nt_ref.shape, nt_ref.data));

        let a = Tensor::matrix(2, 5, (0..10).map(|i| i as f64).collect()).unwrap();
        let tn = matmul_tn(&a, &g).unwrap();
        let tn_ref = matmul(&transpose(&a).unwrap(), &g).unwrap();
        assert_eq!((tn.shape.clone(), tn.data.clone()), (tn_ref.shape, tn_ref.data));
    }

    #[test]
    fn matmul_nt_tn_shape_mismatch() {
        let g = Tensor::matrix(2, 3, vec![0.0; 6]).unwrap();
        let b = Tensor::matrix(4, 5, vec![0.0; 20]).unwrap(); // 3 ≠ 5
        assert!(matmul_nt(&g, &b).is_err());
        let a = Tensor::matrix(7, 5, vec![0.0; 35]).unwrap(); // 7 ≠ 2
        assert!(matmul_tn(&a, &g).is_err());
    }

    #[test]
    fn linear_cpu_bate_a_referencia() {
        // `linear` (CPU) == matmul + bias + act, para todas as activações. O caminho GPU usa o MESMO
        // kernel `matmul_bias_act` já validado no `ayize-hal` (o gpu-resident do autograd tem bit-rot
        // PRÉ-EXISTENTE que impede o teste end-to-end via esta crate).
        let (m, k, n) = (3usize, 4usize, 2usize);
        let x = Tensor { shape: vec![m, k], data: (0..m * k).map(|i| i as f64 * 0.3 - 1.0).collect() };
        let w = Tensor { shape: vec![k, n], data: (0..k * n).map(|i| i as f64 * 0.2 - 0.5).collect() };
        let bias = Tensor { shape: vec![n], data: (0..n).map(|i| i as f64 * 0.7 - 0.3).collect() };
        let gelu = |v: f64| {
            let inner = 0.797_884_560_802_865_4 * (v + 0.044715 * v * v * v);
            0.5 * v * (1.0 + inner.tanh())
        };
        let mm = matmul(&x, &w).unwrap();
        for act in 0u32..3 {
            let got = linear(&x, &w, &bias, act).unwrap();
            for r in 0..m {
                for c in 0..n {
                    let v = mm.data[r * n + c] + bias.data[c];
                    let want = match act {
                        1 => v.max(0.0),
                        2 => gelu(v),
                        _ => v,
                    };
                    assert!((got.data[r * n + c] - want).abs() < 1e-12, "linear act{act}");
                }
            }
        }
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn matmul_nt_tn_gpu_bate_o_cpu() {
        // Backward do matmul no device: a transposta fica residente na GPU e funde no
        // matmul. 64×64×64 (≥ threshold) → caminho GPU quando há adapter (Lavapipe).
        let n = 64usize;
        let g = Tensor {
            shape: vec![n, n],
            data: (0..n * n).map(|i| (i % 7) as f64 * 0.1 - 0.3).collect(),
        };
        let b = Tensor {
            shape: vec![n, n],
            data: (0..n * n).map(|i| (i % 5) as f64 * 0.2 - 0.4).collect(),
        };
        let nt = matmul_nt(&g, &b).unwrap();
        let nt_ref = matmul(&g, &transpose(&b).unwrap()).unwrap();
        assert_eq!(nt.shape, nt_ref.shape);
        for (x, y) in nt.data.iter().zip(&nt_ref.data) {
            assert!((x - y).abs() < 1e-2, "nt gpu {x} vs cpu {y}");
        }
        let tn = matmul_tn(&b, &g).unwrap();
        let tn_ref = matmul(&transpose(&b).unwrap(), &g).unwrap();
        for (x, y) in tn.data.iter().zip(&tn_ref.data) {
            assert!((x - y).abs() < 1e-2, "tn gpu {x} vs cpu {y}");
        }
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn matmul_gpu_bate_o_cpu() {
        // 64×64×64 (≥ threshold) → caminho GPU quando há adapter (ex.: Lavapipe).
        // O resultado tem de bater com a referência CPU (tolerância ULP, FMA da GPU).
        let (m, k, n) = (64usize, 64usize, 64usize);
        let a = Tensor {
            shape: vec![m, k],
            data: (0..m * k).map(|i| (i % 7) as f64 * 0.1 - 0.3).collect(),
        };
        let b = Tensor {
            shape: vec![k, n],
            data: (0..k * n).map(|i| (i % 5) as f64 * 0.2 - 0.4).collect(),
        };
        let got = matmul(&a, &b).unwrap();
        let mut cpu = vec![0.0f64; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc = 0.0f64;
                for p in 0..k {
                    acc += a.data[i * k + p] * b.data[p * n + j];
                }
                cpu[i * n + j] = acc;
            }
        }
        assert_eq!(got.shape, vec![m, n]);
        for (x, y) in got.data.iter().zip(&cpu) {
            assert!((x - y).abs() < 1e-2, "gpu {x} vs cpu {y}");
        }
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn matmul_chain_iguala_o_sequencial() {
        // A(2×3) @ B(3×4) @ C(4×2) — a cadeia mantém o intermédio residente na GPU;
        // o resultado tem de bater com o produto sequencial.
        let a = Tensor { shape: vec![2, 3], data: (0..6).map(|i| i as f64 * 0.1).collect() };
        let b = Tensor { shape: vec![3, 4], data: (0..12).map(|i| i as f64 * 0.2 - 1.0).collect() };
        let c = Tensor { shape: vec![4, 2], data: (0..8).map(|i| i as f64 * 0.3).collect() };
        let chained = matmul_chain(&[a.clone(), b.clone(), c.clone()]).unwrap();
        let seq = matmul(&matmul(&a, &b).unwrap(), &c).unwrap();
        assert_eq!(chained.shape, seq.shape);
        for (x, y) in chained.data.iter().zip(&seq.data) {
            assert!((x - y).abs() < 1e-3, "{x} vs {y}");
        }
    }

    #[test]
    fn matmul_retangular_e_shape() {
        // [2,3] @ [3,2] -> [2,2]
        let a = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        let b = Tensor::matrix(3, 2, vec![1.0, 0.0, 0.0, 1.0, 1.0, 1.0]).unwrap();
        let c = matmul(&a, &b).unwrap();
        assert_eq!(c.shape, vec![2, 2]);
        assert!(approx(&c.data, &[4.0, 5.0, 10.0, 11.0]));
    }

    #[test]
    fn matmul_paralelo_iguala_o_sequencial() {
        // resultado idêntico ao naïve, para várias formas (incl. linhas não
        // divisíveis pelo nº de threads).
        for (m, k, n) in [(5usize, 3usize, 4usize), (7, 7, 7), (1, 8, 2), (16, 4, 9)] {
            let a = Tensor::matrix(m, k, (0..m * k).map(|i| (i as f64 % 5.0) - 2.0).collect()).unwrap();
            let b = Tensor::matrix(k, n, (0..k * n).map(|i| (i as f64 % 3.0) - 1.0).collect()).unwrap();
            let seq = matmul(&a, &b).unwrap();
            for threads in [1, 2, 4, 8] {
                assert_eq!(matmul_parallel(&a, &b, threads).unwrap(), seq, "m{m} k{k} n{n} t{threads}");
            }
        }
    }

    #[test]
    fn matmul_ikj_bit_exato_vs_naive_ijp() {
        // A reordenação ikj + auto-paralelo tem de dar resultado BIT-A-BIT igual ao
        // laço naïve ijp (mesma ordem de soma por elemento). Tamanho grande para
        // accionar o caminho paralelo (m·n·k > 65536).
        let (m, k, n) = (64usize, 48usize, 50usize);
        let a = Tensor::matrix(m, k, (0..m * k).map(|i| ((i * 7 % 13) as f64) * 0.5 - 3.0).collect()).unwrap();
        let b = Tensor::matrix(k, n, (0..k * n).map(|i| ((i * 5 % 11) as f64) * 0.25 - 1.0).collect()).unwrap();
        let mut naive = vec![0.0f64; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc = 0.0f64;
                for p in 0..k {
                    acc += a.data[i * k + p] * b.data[p * n + j];
                }
                naive[i * n + j] = acc;
            }
        }
        let got = matmul(&a, &b).unwrap();
        assert_eq!(got.data, naive, "matmul (ikj/paralelo) difere bit-a-bit do naïve ijp");
    }

    #[test]
    fn matmul_shape_mismatch_e_erro() {
        let a = Tensor::matrix(2, 3, vec![0.0; 6]).unwrap();
        let b = Tensor::matrix(2, 2, vec![0.0; 4]).unwrap(); // 3 != 2
        let err = matmul(&a, &b).unwrap_err();
        assert!(err.contains("inner dimensions do not match"));
    }

    #[test]
    fn add_transpose_dot() {
        let a = Tensor::vector(vec![1.0, 2.0, 3.0]);
        let b = Tensor::vector(vec![4.0, 5.0, 6.0]);
        assert!(approx(&add(&a, &b).unwrap().data, &[5.0, 7.0, 9.0]));
        assert_eq!(dot(&a, &b).unwrap(), 32.0); // 4+10+18
        let m = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
        let t = transpose(&m).unwrap();
        assert_eq!(t.shape, vec![3, 2]);
        assert!(approx(&t.data, &[1.0, 4.0, 2.0, 5.0, 3.0, 6.0]));
    }

    #[test]
    fn relu_e_argmax() {
        let v = Tensor::vector(vec![-1.0, 0.0, 2.0, -3.0]);
        assert!(approx(&relu(&v).data, &[0.0, 0.0, 2.0, 0.0]));
        assert_eq!(argmax(&v), 2);
    }

    #[test]
    fn softmax_soma_um_e_e_estavel() {
        let s = softmax(&Tensor::vector(vec![1.0, 2.0, 3.0]));
        let sum: f64 = s.data.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
        // estabilidade: valores grandes não dão NaN/inf (subtrai-se o máximo).
        let big = softmax(&Tensor::vector(vec![1000.0, 1000.0]));
        assert!(approx(&big.data, &[0.5, 0.5]));
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_matrix_overflow_e_err() {
        // antes: matrix(2^62, 4, []) → Ok (4·2^62 dá a volta para 0).
        assert!(Tensor::matrix(1 << 62, 4, vec![]).unwrap_err().contains("overflow"));
        assert!(Tensor::matrix(usize::MAX, usize::MAX, vec![]).is_err());
        assert!(Tensor::matrix(2, 2, vec![1.0; 4]).is_ok());
        assert!(Tensor::matrix(0, 5, vec![]).is_ok());
    }

    // ── Regressão (auditoria de segurança): erros de GPU chegam como `Err`, nunca como pânico ──

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn gpu_err_mapeia_para_codigos_tipados() {
        use ayize_hal::GpuError as G;
        assert!(gpu_err(G::Shape("mm: bad".into())).starts_with("E0562: "));
        assert!(gpu_err(G::Limit("too big".into())).starts_with("E0534: "));
        let drv = ayize_hal::error::cuda_check(2, "cuMemAlloc_v2").unwrap_err();
        let e = gpu_err(drv);
        assert!(e.starts_with("E0589: ") && e.contains("CUDA_ERROR_OUT_OF_MEMORY"), "{e}");
        assert!(is_gpu_device_error(&e));
        let poisoned = G::Poisoned { first: Box::new(ayize_hal::error::cuda_check(700, "sync").unwrap_err()) };
        assert!(gpu_err(poisoned).starts_with("E0589: "));
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn cpu_fallback_recomputa_so_erros_de_device() {
        // erro de device → repete no CPU (aqui: com o despacho GPU desligado, a closure tem sucesso).
        let r = cpu_fallback(|| {
            if FORCE_CPU.with(|c| c.get()) { Ok(1) } else { Err(err(Code::E0589, "GPU (cuda): boom")) }
        });
        assert_eq!(r, Ok(1));
        assert!(!FORCE_CPU.with(|c| c.get()), "o modo só-CPU é restaurado");
        // erro de forma → passa inalterado (o CPU também falharia).
        let r: Result<i32, String> = cpu_fallback(|| Err(err(Code::E0562, "shape")));
        assert!(r.unwrap_err().starts_with("E0562"));
        // dentro de cpu_only, não há device.
        assert!(cpu_only(gpu_device).is_none());
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn bmm_acima_do_limite_do_grid_cai_no_cpu_em_vez_de_panico() {
        // batch > 65535 excede o eixo z do grid: antes `assert!` → pânico (processo abaixo). Agora o
        // HAL devolve `GpuError::Limit` e o `bmm` calcula no CPU — mesmo resultado, sem pânico.
        if gpu_device().is_none() {
            eprintln!("sem device GPU — teste saltado");
            return;
        }
        let (batch, m, n, k) = (70_000usize, 2usize, 2usize, 2usize);
        let a = Tensor { shape: vec![batch, m, k], data: (0..batch * m * k).map(|i| (i % 7) as f64).collect() };
        let b = Tensor { shape: vec![batch, k, n], data: (0..batch * k * n).map(|i| (i % 5) as f64).collect() };
        assert!(batch * m * n * k >= gpu_threshold(), "o teste tem de passar pelo caminho GPU");
        let got = bmm(&a, &b).unwrap();
        let mut want = vec![0.0f64; batch * m * n];
        for bi in 0..batch {
            bmm_one(&a.data, bi * m * k, &b.data, bi * k * n, &mut want, bi * m * n, m, n, k);
        }
        assert_eq!(got.data, want);
    }
}
