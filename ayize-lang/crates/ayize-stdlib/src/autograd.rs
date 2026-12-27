//! Motor de **autograd** (diferenciação automática reverse-mode), estilo micrograd
//! mas ao nível de tensor — a peça fundadora do TREINO (Raschka/Karpathy).
//!
//! Um `Var` é um nó num grafo de computação: guarda o valor (forward), o gradiente
//! acumulado e como o distribuir aos pais (backward). `backward()` faz a ordenação
//! topológica e propaga `d(loss)/d(·)` da raiz (escalar) até às folhas (parâmetros).
//!
//! A correção é garantida por **gradient checking** numérico nos testes — o padrão
//! de ouro para validar um autograd.

use crate::codes::{err, Code};
use crate::linalg::{self, Tensor};
use crate::random::Rng;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// O gradiente acumulado de um nó. Pode viver no CPU ou (com `gpu`) **residente na GPU**
/// — assim o gradiente flui pela cadeia de `matmul`s sem voltar ao CPU.
enum Grad {
    Cpu(Tensor),
    #[cfg(feature = "gpu-resident")]
    Dev(linalg::GpuTensor),
}

/// Um tensor residente na GPU com tempo de vida do device singleton.
#[cfg(feature = "gpu-resident")]
type DevT = linalg::GpuTensor;

// Conversões na fronteira device↔host: os tensores residentes (GpuTensor) operam em f32 (os kernels
// GPU são f32); o `Tensor` do autograd é f64. Estes helpers fazem a ponte sem perder o resto do
// código agnóstico ao backend.
#[cfg(feature = "gpu-resident")]
fn dev_to_f64(v: Vec<f32>) -> Vec<f64> {
    v.into_iter().map(f64::from).collect()
}
#[cfg(feature = "gpu-resident")]
fn host_to_f32(v: &[f64]) -> Vec<f32> {
    v.iter().map(|&x| x as f32).collect()
}

/// Backward que opera com o gradiente residente na GPU (só o `matmul` o define).
#[cfg(feature = "gpu-resident")]
type DevBackward = Box<dyn Fn(&DevT)>;

// ── Erros de GPU no autograd (auditoria de segurança) ─────────────────────────────────────────────
// O API do autograd devolve VALORES (`value()`, `grad()`, `backward()`), e os tensores residentes
// são uma optimização. Por isso: um erro de device numa op residente ⇒ `None`/fallback, e a op é
// RECOMPUTADA no CPU a partir dos dados do host (mesmo resultado; aviso único no stderr). Só quando
// o erro destruiu dados que viviam APENAS na GPU (device envenenado) não há recomputação: `download`
// regista a falha irrecuperável (`linalg::note_gpu_fault` → `linalg::take_gpu_fault`, que a ponte
// devolve como `Err` E0589) e devolve NaN — nunca um valor plausível em silêncio, nunca pânico.

/// Resultado de uma op de device → `Option`; um `Err` avisa (uma vez) e devolve `None` (→ CPU).
#[cfg(feature = "gpu-resident")]
fn dev_ok<T>(r: Result<T, ayize_hal::GpuError>) -> Option<T> {
    r.map_err(|e| linalg::warn_gpu_fallback(&linalg::gpu_err(e))).ok()
}

/// Descarrega um tensor residente para o host. Se falhar, o conteúdo perdeu-se (só existia na GPU):
/// regista a falha irrecuperável e devolve um tensor NaN da mesma forma.
#[cfg(feature = "gpu-resident")]
fn download(d: &DevT) -> Tensor {
    match d.to_vec() {
        Ok(v) => Tensor { shape: vec![d.rows, d.cols], data: dev_to_f64(v) },
        Err(e) => {
            linalg::note_gpu_fault(&linalg::gpu_err(e));
            Tensor { shape: vec![d.rows, d.cols], data: vec![f64::NAN; d.rows * d.cols] }
        }
    }
}

impl Grad {
    /// Materializa no CPU (descarrega se estiver na GPU).
    fn cpu(&self) -> Tensor {
        match self {
            Grad::Cpu(t) => t.clone(),
            #[cfg(feature = "gpu-resident")]
            Grad::Dev(d) => download(d),
        }
    }
}

struct Node {
    /// Valor no CPU. `None` ⇒ o valor vive **só na GPU** (`dev`), descarregado sob procura
    /// por `value()`. É o caminho **lazy**: o resultado de um `matmul` residente não volta
    /// ao CPU enquanto não for preciso (ex.: alimenta outro `matmul`). Invariante: pelo
    /// menos um de `value`/`dev` é `Some`.
    value: RefCell<Option<Tensor>>,
    /// Forma do valor — sempre disponível, **sem forçar download** (p/ inicializar grads
    /// e decidir o threshold da GPU).
    shape: Vec<usize>,
    /// Gradiente acumulado. `None` = ainda zero (evita criar um tensor de zeros à toa, e
    /// deixa a 1ª contribuição definir o lado — CPU ou device — sem mistura).
    grad: Option<Grad>,
    parents: Vec<Var>,
    /// Dado o gradiente DESTE nó (no CPU), acumula nos gradientes dos pais.
    backward: Box<dyn Fn(&Tensor)>,
    /// Backward que opera com o gradiente **residente na GPU** (feature `gpu`): só o `matmul`
    /// o define. O driver prefere-o quando o gradiente deste nó está residente, mantendo o
    /// gradiente no device ao longo da cadeia (sem download/upload por aresta).
    #[cfg(feature = "gpu-resident")]
    backward_dev: Option<DevBackward>,
    /// **Valor residente na GPU** (feature `gpu`): quando este nó é entrada de outro
    /// `matmul`, o buffer já está na GPU e não é re-enviado; e o resultado de um `matmul`
    /// residente fica aqui sem descarregar (com `value = None`). Invalidado em `set_value`.
    /// É o autograd device-aware: um `Var` guarda um `DeviceTensor`.
    #[cfg(feature = "gpu-resident")]
    dev: RefCell<Option<linalg::GpuTensor>>,
}

/// Um nó diferenciável do grafo (partilhado e mutável).
#[derive(Clone)]
pub struct Var(Rc<RefCell<Node>>);

impl Var {
    /// A identidade deste nó: dois `Var` com o mesmo `id` são o mesmo parâmetro (pesos
    /// partilhados), mesmo vindos de caminhos diferentes do modelo.
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }

    /// Uma folha (parâmetro ou entrada): valor sem pais.
    pub fn new(value: Tensor) -> Self {
        let shape = value.shape.clone();
        Var(Rc::new(RefCell::new(Node {
            value: RefCell::new(Some(value)),
            shape,
            grad: None,
            parents: Vec::new(),
            backward: Box::new(|_| {}),
            #[cfg(feature = "gpu-resident")]
            backward_dev: None,
            #[cfg(feature = "gpu-resident")]
            dev: RefCell::new(None),
        })))
    }

    /// O valor (forward) deste nó. Se viver só na GPU (caminho lazy), descarrega-o agora
    /// e cacheia-o no CPU.
    pub fn value(&self) -> Tensor {
        let node = self.0.borrow();
        if let Some(v) = node.value.borrow().as_ref() {
            return v.clone();
        }
        #[cfg(feature = "gpu-resident")]
        {
            let t = {
                let dt = node.dev.borrow();
                let d = dt.as_ref().expect("Var has no value on the CPU or the GPU");
                download(d)
            };
            *node.value.borrow_mut() = Some(t.clone());
            t
        }
        #[cfg(not(feature = "gpu-resident"))]
        unreachable!("Var has no value on the CPU: impossible without the gpu feature")
    }

    /// O gradiente acumulado (após `backward`). Materializa no CPU (descarrega se residente).
    pub fn grad(&self) -> Tensor {
        let node = self.0.borrow();
        match &node.grad {
            Some(g) => {
                let mut t = g.cpu();
                // um gradiente residente é 2-D (`[1, d]` p/ vetores como γ/β) — restaura a
                // forma do nó (mesmo nº de elementos) p/ bater com o parâmetro.
                if t.data.len() == node.shape.iter().product() {
                    t.shape = node.shape.clone();
                }
                t
            }
            None => Tensor::zeros(node.shape.clone()),
        }
    }

    /// A forma do valor (sem forçar download).
    pub fn shape(&self) -> Vec<usize> {
        self.0.borrow().shape.clone()
    }

    /// Zera o gradiente deste nó (antes de um novo passo).
    pub fn zero_grad(&self) {
        self.0.borrow_mut().grad = None;
    }

    /// Substitui o gradiente acumulado por `t` (no CPU). Usado pelo treino DISTRIBUÍDO (AEP-21):
    /// depois do `backward`, o gradiente LOCAL é all-reduced (média) entre os ranks e re-escrito
    /// aqui antes do `step` — todos os ranks aplicam o MESMO gradiente médio (== lote completo).
    pub fn set_grad(&self, t: Tensor) {
        self.0.borrow_mut().grad = Some(Grad::Cpu(t));
    }

    /// Substitui o valor deste nó (usado pelo optimizer para atualizar parâmetros
    /// in-place entre passos, mantendo o mesmo `Var` no grafo).
    pub fn set_value(&self, value: Tensor) {
        let mut n = self.0.borrow_mut();
        n.shape = value.shape.clone();
        *n.value.borrow_mut() = Some(value);
        // o valor residente fica obsoleto — invalida-o (o próximo matmul re-envia).
        #[cfg(feature = "gpu-resident")]
        {
            *n.dev.borrow_mut() = None;
        }
    }

    fn from(value: Tensor, parents: Vec<Var>, backward: Box<dyn Fn(&Tensor)>) -> Var {
        let shape = value.shape.clone();
        Var(Rc::new(RefCell::new(Node {
            value: RefCell::new(Some(value)),
            shape,
            grad: None,
            parents,
            backward,
            #[cfg(feature = "gpu-resident")]
            backward_dev: None,
            #[cfg(feature = "gpu-resident")]
            dev: RefCell::new(None),
        })))
    }

    /// Constrói um nó cujo valor vive **só na GPU** (caminho lazy): `value = None`, o
    /// `DeviceTensor` é a fonte de verdade até alguém chamar `value()`.
    #[cfg(feature = "gpu-resident")]
    fn from_resident(
        shape: Vec<usize>,
        dev: linalg::GpuTensor,
        parents: Vec<Var>,
        backward: Box<dyn Fn(&Tensor)>,
    ) -> Var {
        Var(Rc::new(RefCell::new(Node {
            value: RefCell::new(None),
            shape,
            grad: None,
            parents,
            backward,
            backward_dev: None,
            dev: RefCell::new(Some(dev)),
        })))
    }
}

// ── Helpers elemento-a-elemento (formas garantidas iguais por construção) ──
fn ewise_add(a: &Tensor, b: &Tensor) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().zip(&b.data).map(|(x, y)| x + y).collect() }
}
fn ewise_mul(a: &Tensor, b: &Tensor) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().zip(&b.data).map(|(x, y)| x * y).collect() }
}
/// `dst.grad += contribution` (contribuição no CPU). A 1ª contribuição define o gradiente;
/// se já houver um residente na GPU, mistura-se baixando-o para o CPU.
fn accumulate(v: &Var, contribution: Tensor) {
    let mut node = v.0.borrow_mut();
    node.grad = Some(match node.grad.take() {
        None => Grad::Cpu(contribution),
        Some(Grad::Cpu(t)) => Grad::Cpu(ewise_add(&t, &contribution)),
        #[cfg(feature = "gpu-resident")]
        Some(Grad::Dev(d)) => Grad::Cpu(ewise_add(&download(&d), &contribution)),
    });
}

/// `dst.grad += contribution` com a contribuição **residente na GPU** — fica no device
/// (sem download). Se já houver um gradiente CPU, mistura-se baixando a contribuição.
#[cfg(feature = "gpu-resident")]
fn accumulate_dev(v: &Var, contribution: linalg::GpuTensor) {
    let mut node = v.0.borrow_mut();
    node.grad = Some(match node.grad.take() {
        None => Grad::Dev(contribution),
        // soma no device; se falhar, soma no host (ambos ainda legíveis salvo device envenenado).
        Some(Grad::Dev(d)) => match dev_ok(d.add(&contribution)) {
            Some(sum) => Grad::Dev(sum),
            None => Grad::Cpu(ewise_add(&download(&d), &download(&contribution))),
        },
        Some(Grad::Cpu(t)) => Grad::Cpu(ewise_add(&t, &download(&contribution))),
    });
}

// ── Broadcasting: redução do gradiente de volta à forma original ────────────
//
// O backward de uma op com broadcast é uma **soma-redução** sobre cada eixo que foi
// difundido (eixo de tamanho 1 ou ausente no operando original). Sem isto, o gradiente
// teria a forma difundida (ex.: `[N, D]`) em vez da forma do parâmetro (ex.: `[D]`) — a
// fonte clássica de bugs silenciosos de gradiente. `sum_to_shape` reduz `g` (na forma
// difundida) de volta a `target` (a forma original do operando).
fn sum_to_shape(g: &Tensor, target: &[usize]) -> Tensor {
    if g.shape == target {
        return g.clone();
    }
    let mut out = g.clone();
    // 1) Eixos LÍDER (presentes na forma difundida, ausentes no operando): soma-os.
    //    Ex.: g=[N, D], target=[D] → soma o eixo 0.
    while out.shape.len() > target.len() {
        out = linalg::reduce(&out, Some(0), false, 0.0, |a, b| a + b, false)
            .expect("sum_to_shape: leading-axis reduction");
    }
    // 2) Eixos com tamanho 1 no operando que foram expandidos: soma mantendo a dim 1.
    //    Ex.: g=[N, M], target=[N, 1] → soma o eixo 1 com keepdims.
    for (ax, &tdim) in target.iter().enumerate() {
        if tdim == 1 && out.shape[ax] != 1 {
            out = linalg::reduce(&out, Some(ax), true, 0.0, |a, b| a + b, false)
                .expect("sum_to_shape: kept-axis reduction");
        }
    }
    // A forma resultante já tem os mesmos elementos que `target` (pode diferir só na
    // representação se houve dims ausentes vs tamanho 1) — fixa-a explicitamente.
    debug_assert_eq!(
        out.data.len(),
        target.iter().product::<usize>(),
        "sum_to_shape: element-count mismatch"
    );
    out.shape = target.to_vec();
    out
}

// ── Operações diferenciáveis ───────────────────────────────────────────────

/// Soma elemento-a-elemento **com broadcasting NumPy** (`[N,D] + [D]`, `[N,1] + [1,M]`,
/// …). `d/da = d/db = 1`, mas o gradiente de cada operando é **somado-reduzido** de volta
/// à sua forma original sobre os eixos difundidos.
pub fn add(a: &Var, b: &Var) -> Var {
    try_add(a, b).expect("autograd add: caller must pre-validate shapes (use try_add for user input)")
}

/// Versão falível de [`add`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_add(a: &Var, b: &Var) -> Result<Var, String> {
    // Residente na GPU se pelo menos uma entrada já lá estiver (não puxar p/ CPU só p/ somar).
    // O caminho residente só dispara quando `a.shape == b.shape` (sem broadcast) — caso
    // contrário cai aqui no caminho CPU com broadcasting.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = add_resident(a, b) {
        return Ok(out);
    }
    let (av, bv) = (a.value(), b.value());
    let value = linalg::ewise(&av, &bv, |x, y| x + y)?;
    let (ac, bc) = (a.clone(), b.clone());
    let (ashape, bshape) = (av.shape.clone(), bv.shape.clone());
    Ok(Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            accumulate(&ac, sum_to_shape(g, &ashape));
            accumulate(&bc, sum_to_shape(g, &bshape));
        }),
    ))
}

/// Subtração elemento-a-elemento **com broadcasting**. `d/da = 1`, `d/db = -1`
/// (reduzidos de volta às formas originais).
pub fn sub(a: &Var, b: &Var) -> Var {
    try_sub(a, b).expect("autograd sub: caller must pre-validate shapes (use try_sub for user input)")
}

/// Versão falível de [`sub`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_sub(a: &Var, b: &Var) -> Result<Var, String> {
    let (av, bv) = (a.value(), b.value());
    let value = linalg::ewise(&av, &bv, |x, y| x - y)?;
    let (ac, bc) = (a.clone(), b.clone());
    let (ashape, bshape) = (av.shape.clone(), bv.shape.clone());
    Ok(Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            accumulate(&ac, sum_to_shape(g, &ashape));
            let neg = Tensor { shape: g.shape.clone(), data: g.data.iter().map(|x| -x).collect() };
            accumulate(&bc, sum_to_shape(&neg, &bshape));
        }),
    ))
}

/// Divisão elemento-a-elemento **com broadcasting**. `c = a / b`;
/// `da = g / b`, `db = -g · a / b²` (reduzidos de volta às formas originais).
pub fn div(a: &Var, b: &Var) -> Var {
    try_div(a, b).expect("autograd div: caller must pre-validate shapes (use try_div for user input)")
}

/// Versão falível de [`div`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_div(a: &Var, b: &Var) -> Result<Var, String> {
    let (av, bv) = (a.value(), b.value());
    let value = linalg::ewise(&av, &bv, |x, y| x / y)?;
    let (ac, bc) = (a.clone(), b.clone());
    let (ashape, bshape) = (av.shape.clone(), bv.shape.clone());
    Ok(Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            // da = g / b  (broadcast de b para a forma de g)
            let da = linalg::ewise(g, &bv, |gi, bi| gi / bi).expect("autograd div da (forward-validated)");
            accumulate(&ac, sum_to_shape(&da, &ashape));
            // db = -g · a / b²  (a e b difundidos para a forma de g)
            let ga = linalg::ewise(g, &av, |gi, ai| gi * ai).expect("autograd div db num (forward-validated)");
            let db = linalg::ewise(&ga, &bv, |n, bi| -n / (bi * bi)).expect("autograd div db (forward-validated)");
            accumulate(&bc, sum_to_shape(&db, &bshape));
        }),
    ))
}

/// `add` residente: soma dois buffers na GPU → resultado lazy. `None` se nenhuma entrada
/// estiver residente ou as formas diferirem (→ caminho CPU). O backward (`d=1` para ambos)
/// não precisa dos valores, por isso não descarrega nada.
#[cfg(feature = "gpu-resident")]
fn add_resident(a: &Var, b: &Var) -> Option<Var> {
    let dev = linalg::gpu_device()?;
    let resident = a.0.borrow().dev.borrow().is_some() || b.0.borrow().dev.borrow().is_some();
    if !resident || a.shape() != b.shape() {
        return None;
    }
    if !ensure_resident(dev, a) || !ensure_resident(dev, b) {
        return None;
    }
    let cdt = {
        let (ab, bb) = (a.0.borrow(), b.0.borrow());
        let (adt, bdt) = (ab.dev.borrow(), bb.dev.borrow());
        dev_ok(adt.as_ref()?.add(bdt.as_ref()?))?
    };
    let shape = vec![cdt.rows, cdt.cols];
    let (ac, bc) = (a.clone(), b.clone());
    let out = Var::from_resident(
        shape,
        cdt,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            accumulate(&ac, g.clone());
            accumulate(&bc, g.clone());
        }),
    );
    // backward no device: `add` propaga o gradiente identidade aos dois pais (cópia residente).
    let (ad, bd) = (a.clone(), b.clone());
    out.0.borrow_mut().backward_dev = Some(Box::new(move |gd| {
        for p in [&ad, &bd] {
            match dev_ok(gd.copy()) {
                Some(c) => accumulate_dev(p, c),
                None => accumulate(p, download(gd)),
            }
        }
    }));
    Some(out)
}

/// Produto de matrizes `[m,k] @ [k,n] -> [m,n]` (e n-d com difusão de lote — AEP-0024).
/// `dA = G @ Bᵀ`, `dB = Aᵀ @ G`; no caso n-d, via `bmm` com o gradiente **somado-reduzido**
/// de volta à forma de cada operando (eixos de lote difundidos).
///
/// Para shapes controlados pela biblioteca (camadas do gpt/model, já validadas). Shapes
/// vindos do utilizador (`.az`) devem entrar por [`try_matmul`], que devolve `Err` E0562
/// em vez de pânico.
pub fn matmul(a: &Var, b: &Var) -> Var {
    try_matmul(a, b).expect("autograd matmul: caller must pre-validate shapes (use try_matmul for user input)")
}

/// Versão falível de [`matmul`] — a porta de entrada dos shapes do utilizador: shape
/// incompatível é `Err` (E0562), nunca pânico.
pub fn try_matmul(a: &Var, b: &Var) -> Result<Var, String> {
    // Forward RESIDENTE e LAZY na GPU (feature `gpu`, matriz grande): reaproveita buffers já
    // na GPU (sem re-upload) e devolve um resultado que vive SÓ na GPU (sem descarregar) —
    // o próximo matmul usa-o direto; o download só acontece se alguém chamar `value()`.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = matmul_resident(a, b) {
        return Ok(out);
    }
    let av = a.value();
    let bv = b.value();
    // erro de GPU → recomputa no CPU (o `matmul` infalível do autograd não pode entrar em pânico).
    let value = linalg::cpu_fallback(|| linalg::matmul(&av, &bv))?;
    let (ac, bc) = (a.clone(), b.clone());
    if av.shape.len() == 2 && bv.shape.len() == 2 {
        // Caminho 2-D otimizado: dA = G @ Bᵀ, dB = Aᵀ @ G — com a feature `gpu`, a
        // transposta fica residente no device e funde no matmul (sem round-trip).
        // Os shapes foram validados pelo forward, e G tem sempre a forma da saída.
        return Ok(Var::from(
            value,
            vec![a.clone(), b.clone()],
            Box::new(move |g| {
                accumulate(&ac, linalg::cpu_fallback(|| linalg::matmul_nt(g, &bv)).expect("autograd dA (forward-validated 2-D)"));
                accumulate(&bc, linalg::cpu_fallback(|| linalg::matmul_tn(&av, g)).expect("autograd dB (forward-validated 2-D)"));
            }),
        ));
    }
    // Caminho n-d (rank > 2 em qualquer operando): o forward passou pelo `bmm` com
    // difusão de lote, logo o backward é `dA = G @ swap(B)` e `dB = swap(A) @ G`
    // (swap = transpõe os dois últimos eixos), com cada gradiente somado-reduzido de
    // volta à forma do operando sobre os eixos de lote difundidos.
    let (ashape, bshape) = (av.shape.clone(), bv.shape.clone());
    Ok(Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            let bt = swap_last_axes(&bv);
            let at = swap_last_axes(&av);
            let da = linalg::cpu_fallback(|| linalg::bmm(g, &bt)).expect("autograd n-d dA (forward-validated)");
            let db = linalg::cpu_fallback(|| linalg::bmm(&at, g)).expect("autograd n-d dB (forward-validated)");
            accumulate(&ac, sum_to_shape(&da, &ashape));
            accumulate(&bc, sum_to_shape(&db, &bshape));
        }),
    ))
}

/// Transpõe os DOIS ÚLTIMOS eixos de um tensor rank ≥ 2 (a "transposta de matriz" de
/// cada lote). Só é chamada no backward do matmul n-d, onde o forward já validou rank ≥ 2.
fn swap_last_axes(t: &Tensor) -> Tensor {
    let r = t.shape.len();
    let mut axes: Vec<usize> = (0..r).collect();
    axes.swap(r - 2, r - 1);
    linalg::permute(t, &axes).expect("swap_last_axes: rank >= 2 (forward-validated)")
}

/// Camada **linear** (FFN, AEP-20): `out = x @ w + bias` (`bias` [n] broadcast nas linhas), com o
/// FORWARD a usar o kernel FUNDIDO `matmul_bias_act` na GPU (matmul+bias num launch). O backward
/// reusa os mesmos colectores residentes do `matmul` (dx = G@wᵀ, dw = xᵀ@G) e soma G por coluna para
/// `dbias`. A activação aplica-se a seguir (`gelu`/`relu`, que já têm o seu backward) — assim não é
/// preciso guardar o pré-activação. Equivale a `add(matmul(x, w), bias)` em valor e gradientes.
pub fn linear(x: &Var, w: &Var, bias: &Var) -> Var {
    let xv = x.value();
    let wv = w.value();
    let bv = bias.value();
    let value = linalg::cpu_fallback(|| linalg::linear(&xv, &wv, &bv, 0)).expect("autograd linear shape invariant");
    let (n, m) = (wv.shape[1], xv.shape[0]);
    let (xc, wc, bc) = (x.clone(), w.clone(), bias.clone());
    Var::from(
        value,
        vec![x.clone(), w.clone(), bias.clone()],
        Box::new(move |g| {
            accumulate(&xc, linalg::cpu_fallback(|| linalg::matmul_nt(g, &wv)).expect("autograd linear dx"));
            accumulate(&wc, linalg::cpu_fallback(|| linalg::matmul_tn(&xv, g)).expect("autograd linear dw"));
            // dbias[c] = Σ_r g[r,c] (soma por coluna).
            let mut db = vec![0.0f64; n];
            for r in 0..m {
                for (c, dbc) in db.iter_mut().enumerate() {
                    *dbc += g.data[r * n + c];
                }
            }
            accumulate(&bc, Tensor { shape: vec![n], data: db });
        }),
    )
}

/// **Atenção** (AEP-20): `O = softmax(Q·Kᵀ·scale (+ causal)) · V`, `q`/`k`/`v` [s,d]. O FORWARD usa o
/// kernel FLASH na GPU (sem materializar a matriz S×S — `linalg::attention`); o BACKWARD recalcula os
/// scores+softmax por linha de query e devolve dQ/dK/dV analíticos (igual à composição
/// `matmul(softmax(scale·q@kᵀ + máscara), v)`, validado). Substitui o trio matmul→softmax→matmul do
/// bloco de atenção por uma só operação memory-efficient.
pub fn attention(q: &Var, k: &Var, v: &Var, scale: f64, causal: bool) -> Var {
    attention_impl(q, k, v, scale, causal, None)
}

/// Atenção com **máscara de padding de chaves**: `key_mask[j] == false` ⇒ a chave `j` é ignorada no
/// softmax (posição de *padding*). Alcançável a partir do grafo autograd — forward+backward CPU f64,
/// com gradiente **zero** nas chaves mascaradas. O caminho GPU é saltado quando há máscara (o kernel
/// flash não a suporta). Uma linha totalmente mascarada → zeros, sem gradiente (consistente com
/// `linalg::attention_masked` e a guarda de linha-zero do núcleo).
pub fn attention_masked(q: &Var, k: &Var, v: &Var, scale: f64, causal: bool, key_mask: Vec<bool>) -> Var {
    attention_impl(q, k, v, scale, causal, Some(key_mask))
}

fn attention_impl(q: &Var, k: &Var, v: &Var, scale: f64, causal: bool, key_mask: Option<Vec<bool>>) -> Var {
    let qv = q.value();
    let kv = k.value();
    let vv = v.value();
    let value = match &key_mask {
        Some(m) => linalg::attention_masked(&qv, &kv, &vv, scale, causal, m)
            .expect("attention shape invariant"),
        None => linalg::cpu_fallback(|| linalg::attention(&qv, &kv, &vv, scale, causal)).expect("attention shape invariant"),
    };
    let (s, d) = (qv.shape[0], qv.shape[1]);
    let (qc, kc, vc) = (q.clone(), k.clone(), v.clone());
    // O forward (para o caminho GPU do backward, que precisa de O para D_i = dO_i·O_i).
    #[cfg(feature = "gpu-resident")]
    let out_data = value.data.clone();
    Var::from(
        value,
        vec![q.clone(), k.clone(), v.clone()],
        Box::new(move |g| {
            // Caminho GPU (feature `gpu`, problema grande): backward da flash-attention no device
            // (dQ/dK/dV por recomputação, sem materializar S×S) — mesmo gate do forward. f32 na
            // fronteira. Validação (honesta): o kernel é comparado a uma referência INGÉNUA em f32
            // no HAL (`< 1e-3`); a equivalência ao backward CPU f64 é coberta ao nível do autograd no
            // caso não-causal `dO=1` (`attention_backward_gpu_grande_igual_ao_cpu`) E no caso CAUSAL
            // com `dO` não-trivial (`attention_backward_gpu_causal_do_nao_trivial_igual_ao_cpu`), ambos
            // `2e-2`. O backward CPU analítico (este, na rota por omissão) é gradient-checked (causal e não).
            #[cfg(feature = "gpu-resident")]
            if key_mask.is_none() && s * s * d >= linalg::gpu_threshold() {
                if let Some(dev) = linalg::gpu_device() {
                    let to32 = |x: &[f64]| -> Vec<f32> { x.iter().map(|&y| y as f32).collect() };
                    // erro de device → `None` → cai no backward CPU abaixo (dados no host).
                    if let Some((gq, gk, gv)) = dev_ok(dev.flash_attention_backward(
                        &to32(&qv.data), &to32(&kv.data), &to32(&vv.data),
                        &to32(&out_data), &to32(&g.data), s, d, scale as f32, causal,
                    )) {
                    let to64 = |x: Vec<f32>| -> Vec<f64> { x.into_iter().map(|y| y as f64).collect() };
                    accumulate(&qc, Tensor { shape: vec![s, d], data: to64(gq) });
                    accumulate(&kc, Tensor { shape: vec![s, d], data: to64(gk) });
                    accumulate(&vc, Tensor { shape: vec![s, d], data: to64(gv) });
                    return;
                    }
                }
            }
            // recompute por linha: scores → softmax(p), depois os gradientes analíticos.
            let mut dq = vec![0.0f64; s * d];
            let mut dk = vec![0.0f64; s * d];
            let mut dv = vec![0.0f64; s * d];
            for i in 0..s {
                let last = if causal { i + 1 } else { s };
                // p[j] = softmax dos scores (j ≤ last).
                let mut p = vec![0.0f64; last];
                for (j, pj) in p.iter_mut().enumerate() {
                    let mut dot = 0.0;
                    for t in 0..d {
                        dot += qv.data[i * d + t] * kv.data[j * d + t];
                    }
                    *pj = dot * scale;
                }
                // Máscara de chaves: as posições mascaradas saem do softmax (−∞ ⇒ exp=0). Uma linha
                // totalmente mascarada não contribui gradiente (o forward deu zeros — guarda linha-zero).
                if let Some(m) = &key_mask {
                    if !(0..last).any(|j| m[j]) {
                        continue;
                    }
                    for (j, pj) in p.iter_mut().enumerate() {
                        if !m[j] {
                            *pj = f64::NEG_INFINITY;
                        }
                    }
                }
                let mx = p.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let mut sum = 0.0;
                for pj in &mut p {
                    *pj = (*pj - mx).exp();
                    sum += *pj;
                }
                for pj in &mut p {
                    *pj /= sum;
                }
                // dP[j] = Σ_t g[i,t]·v[j,t]; e dV[j] += p[j]·g[i].
                let mut dp = vec![0.0f64; last];
                for (j, dpj) in dp.iter_mut().enumerate() {
                    let mut acc = 0.0;
                    for t in 0..d {
                        acc += g.data[i * d + t] * vv.data[j * d + t];
                        dv[j * d + t] += p[j] * g.data[i * d + t];
                    }
                    *dpj = acc;
                }
                // dscore[j] = p[j]·(dP[j] − Σ_j' p[j']·dP[j'])  (jacobiano do softmax).
                let dot_pdp: f64 = (0..last).map(|j| p[j] * dp[j]).sum();
                for j in 0..last {
                    let ds = p[j] * (dp[j] - dot_pdp);
                    // dQ[i] += ds·k[j]·scale ; dK[j] += ds·q[i]·scale.
                    for t in 0..d {
                        dq[i * d + t] += ds * kv.data[j * d + t] * scale;
                        dk[j * d + t] += ds * qv.data[i * d + t] * scale;
                    }
                }
            }
            accumulate(&qc, Tensor { shape: vec![s, d], data: dq });
            accumulate(&kc, Tensor { shape: vec![s, d], data: dk });
            accumulate(&vc, Tensor { shape: vec![s, d], data: dv });
        }),
    )
}

/// Backward do `matmul` **inteiramente no device**: o gradiente `gd` já está residente,
/// as entradas continuam residentes (do forward), e `dA = gd@Bᵀ` / `dB = Aᵀ@gd` são
/// acumulados **no device** (`accumulate_dev`) — sem qualquer download/upload. `false` se
/// alguma entrada já não estiver na GPU (→ o chamador faz fallback CPU).
#[cfg(feature = "gpu-resident")]
fn matmul_grads(a: &Var, b: &Var, gd: &linalg::GpuTensor) -> bool {
    let (da, db) = {
        let (ab, bb) = (a.0.borrow(), b.0.borrow());
        let (adt, bdt) = (ab.dev.borrow(), bb.dev.borrow());
        let (Some(at), Some(bt)) = (adt.as_ref(), bdt.as_ref()) else {
            return false;
        };
        // dA, dB; um erro de device → `false` (o chamador faz fallback CPU).
        let da = bt.transpose().and_then(|btt| gd.matmul(&btt));
        let db = at.transpose().and_then(|att| att.matmul(gd));
        match (dev_ok(da), dev_ok(db)) {
            (Some(da), Some(db)) => (da, db),
            _ => return false,
        }
    };
    accumulate_dev(a, da);
    accumulate_dev(b, db);
    true
}

/// Garante que `v` tem o seu valor residente na GPU (upload uma só vez; se já estiver
/// residente, não faz nada). 2-D apenas. `false` se o upload falhar (→ o chamador usa o CPU).
#[cfg(feature = "gpu-resident")]
fn ensure_resident(dev: &'static linalg::GpuDev, v: &Var) -> bool {
    let node = v.0.borrow();
    if node.dev.borrow().is_none() {
        let vb = node.value.borrow();
        let t = vb.as_ref().expect("ensure_resident: node has no value on the CPU or the GPU");
        match dev_ok(dev.tensor(&host_to_f32(&t.data), t.shape[0], t.shape[1])) {
            Some(dt) => *node.dev.borrow_mut() = Some(dt),
            None => return false,
        }
    }
    true
}

/// Matmul com forward residente e lazy na GPU. `None` se não houver device ou a matriz
/// for pequena (→ caminho CPU).
#[cfg(feature = "gpu-resident")]
fn matmul_resident(a: &Var, b: &Var) -> Option<Var> {
    let dev = linalg::gpu_device()?;
    let (sa, sb) = (a.shape(), b.shape());
    if sa.len() != 2 || sb.len() != 2 {
        return None;
    }
    let (m, k, n) = (sa[0], sa[1], sb[1]);
    if m * n * k < linalg::gpu_threshold() {
        return None;
    }
    if !ensure_resident(dev, a) || !ensure_resident(dev, b) {
        return None;
    }
    // multiplica os dois buffers residentes → resultado residente (não depende dos
    // empréstimos das entradas: `matmul` devolve um DeviceTensor novo). Erro → CPU.
    let cdt = {
        let (ab, bb) = (a.0.borrow(), b.0.borrow());
        let (adt, bdt) = (ab.dev.borrow(), bb.dev.borrow());
        dev_ok(adt.as_ref()?.matmul(bdt.as_ref()?))?
    };
    let shape = vec![cdt.rows, cdt.cols];
    let (ac, bc) = (a.clone(), b.clone());
    // O resultado fica SÓ na GPU (value=None). backward (CPU): sobe o gradiente e usa o
    // caminho device (entradas residentes). backward_dev: o gradiente JÁ está no device →
    // tudo residente, sem download/upload — o driver prefere-o quando o grad é residente.
    let out = Var::from_resident(
        shape,
        cdt,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            if let Some(dev) = linalg::gpu_device() {
                if let Some(gd) = dev_ok(dev.tensor(&host_to_f32(&g.data), g.shape[0], g.shape[1])) {
                    if matmul_grads(&ac, &bc, &gd) {
                        return;
                    }
                }
            }
            let (av, bv) = (ac.value(), bc.value());
            accumulate(&ac, linalg::cpu_fallback(|| linalg::matmul_nt(g, &bv)).expect("autograd dA"));
            accumulate(&bc, linalg::cpu_fallback(|| linalg::matmul_tn(&av, g)).expect("autograd dB"));
        }),
    );
    let (ad, bd) = (a.clone(), b.clone());
    out.0.borrow_mut().backward_dev = Some(Box::new(move |gd| {
        if !matmul_grads(&ad, &bd, gd) {
            // fallback: entradas já não residentes → trata o gradiente como CPU.
            let g = download(gd);
            let (av, bv) = (ad.value(), bd.value());
            accumulate(&ad, linalg::cpu_fallback(|| linalg::matmul_nt(&g, &bv)).expect("autograd dA"));
            accumulate(&bd, linalg::cpu_fallback(|| linalg::matmul_tn(&av, &g)).expect("autograd dB"));
        }
    }));
    Some(out)
}

/// ReLU elemento-a-elemento. `d/dx = 1 se x>0, senão 0`.
pub fn relu(a: &Var) -> Var {
    // Se a entrada já está na GPU, faz o relu lá e mantém o resultado residente.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = relu_resident(a) {
        return out;
    }
    let av = a.value();
    let value = linalg::relu(&av);
    let mask = Tensor {
        shape: av.shape.clone(),
        data: av.data.iter().map(|x| if *x > 0.0 { 1.0 } else { 0.0 }).collect(),
    };
    let ac = a.clone();
    Var::from(
        value,
        vec![a.clone()],
        Box::new(move |g| accumulate(&ac, ewise_mul(g, &mask))),
    )
}

/// Derivada do ReLU: `1` se `x>0`, senão `0`.
#[cfg(feature = "gpu-resident")]
fn relu_deriv(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else {
        0.0
    }
}

/// Liga ao nó residente `out` um `backward_dev` elementwise `dx = g · f'(x)`: corre no
/// device se a entrada continuar residente (`dev_op`), senão materializa no CPU (`cpu_deriv`).
#[cfg(feature = "gpu-resident")]
fn set_ewise_backward_dev(
    out: &Var,
    input: &Var,
    dev_op: fn(&DevT, &DevT) -> Result<DevT, ayize_hal::GpuError>,
    cpu_deriv: fn(f64) -> f64,
) {
    let xc = input.clone();
    out.0.borrow_mut().backward_dev = Some(Box::new(move |gd| {
        let dx = {
            let xb = xc.0.borrow();
            let xdt = xb.dev.borrow();
            xdt.as_ref().and_then(|x| dev_ok(dev_op(gd, x)))
        };
        if let Some(dx) = dx {
            accumulate_dev(&xc, dx);
        } else {
            // entrada já não residente, ou erro de device → CPU.
            let xv = xc.value();
            let g = download(gd);
            let deriv = Tensor {
                shape: xv.shape.clone(),
                data: xv.data.iter().map(|&x| cpu_deriv(x)).collect(),
            };
            accumulate(&xc, ewise_mul(&g, &deriv));
        }
    }));
}

/// `relu` residente: só quando a entrada **já está na GPU** (senão `None` → CPU; não vale
/// a pena subir só para um relu). Resultado lazy; o backward corre no device (`dx = g·(x>0)`).
#[cfg(feature = "gpu-resident")]
fn relu_resident(a: &Var) -> Option<Var> {
    let rdt = {
        let ab = a.0.borrow();
        let adt = ab.dev.borrow();
        dev_ok(adt.as_ref()?.relu())?
    };
    let shape = vec![rdt.rows, rdt.cols];
    let ac = a.clone();
    let out = Var::from_resident(
        shape,
        rdt,
        vec![a.clone()],
        Box::new(move |g| {
            let xv = ac.value(); // fallback CPU: download sob procura
            let mask = Tensor {
                shape: xv.shape.clone(),
                data: xv.data.iter().map(|x| if *x > 0.0 { 1.0 } else { 0.0 }).collect(),
            };
            accumulate(&ac, ewise_mul(g, &mask));
        }),
    );
    set_ewise_backward_dev(&out, a, |gd, x| gd.relu_grad(x), relu_deriv);
    Some(out)
}

/// A forma `[linhas, colunas]`; outra é E0562. `what` diz qual é o argumento.
fn dims_2d_of(shape: &[usize], what: &str) -> Result<(usize, usize), String> {
    match shape {
        [r, c] => Ok((*r, *c)),
        other => Err(err(Code::E0562, format!("{what} must be 2-D [rows, cols], got shape {other:?}"))),
    }
}
fn dims_2d(t: &Tensor, what: &str) -> Result<(usize, usize), String> {
    dims_2d_of(&t.shape, what)
}

/// Um parâmetro por coluna de `x`: `[d]` ou `[1, d]`. Um mais comprido usava só os primeiros valores,
/// sem erro.
fn check_row(p: &Tensor, d: usize, x: &Tensor, what: &str) -> Result<(), String> {
    if p.shape == [d] || p.shape == [1, d] {
        return Ok(());
    }
    Err(err(Code::E0562, format!(
        "{what} must have shape [{d}] or [1, {d}] for x of shape {:?}, got {:?}", x.shape, p.shape
    )))
}

/// Soma um bias `[out]` a cada linha de `x` `[n, out]` (broadcast).
/// `dx = G`; `db = soma das linhas de G` (soma por coluna).
pub fn add_bias(x: &Var, b: &Var) -> Var {
    try_add_bias(x, b).expect("autograd add_bias: caller must pre-validate shapes (use try_add_bias for user input)")
}

/// Versão falível de [`add_bias`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_add_bias(x: &Var, b: &Var) -> Result<Var, String> {
    let xv = x.value();
    let bv = b.value();
    let (n, out) = dims_2d(&xv, "add_bias: x")?;
    check_row(&bv, out, &xv, "add_bias: bias")?;
    let bshape = bv.shape.clone();
    let mut data = xv.data.clone();
    for i in 0..n {
        for j in 0..out {
            data[i * out + j] += bv.data[j];
        }
    }
    let xc = x.clone();
    let bc = b.clone();
    Ok(Var::from(
        Tensor { shape: vec![n, out], data },
        vec![x.clone(), b.clone()],
        Box::new(move |g| {
            accumulate(&xc, g.clone());
            let mut db = vec![0.0f64; out];
            for row in g.data.chunks_exact(out) {
                for (db_j, val) in db.iter_mut().zip(row) {
                    *db_j += val;
                }
            }
            accumulate(&bc, Tensor { shape: bshape.clone(), data: db });
        }),
    ))
}

/// Transposta de uma matriz 2D. `dA = transpose(G)`.
pub fn transpose(a: &Var) -> Var {
    try_transpose(a).expect("autograd transpose: caller must pre-validate shapes (use try_transpose for user input)")
}

/// Versão falível de [`transpose`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_transpose(a: &Var) -> Result<Var, String> {
    let value = linalg::transpose(&a.value())?;
    let ac = a.clone();
    Ok(Var::from(
        value,
        vec![a.clone()],
        Box::new(move |g| accumulate(&ac, linalg::transpose(g).expect("autograd transpose back"))),
    ))
}

/// **Reshape**: reinterpreta os mesmos dados com uma nova forma (mesmo nº de elementos).
/// É uma *view* sobre o mesmo layout row-major; o backward só reinterpreta o gradiente de
/// volta à forma original (sem mover dados — o layout linear é preservado).
pub fn reshape(a: &Var, shape: Vec<usize>) -> Var {
    try_reshape(a, shape).expect("autograd reshape: caller must pre-validate shapes (use try_reshape for user input)")
}

/// Versão falível de [`reshape`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_reshape(a: &Var, shape: Vec<usize>) -> Result<Var, String> {
    let av = a.value();
    let orig = av.shape.clone();
    let value = linalg::reshape(&av, shape)?;
    let ac = a.clone();
    Ok(Var::from(
        value,
        vec![a.clone()],
        Box::new(move |g| {
            // o gradiente chega na forma nova; reinterpreta-o na forma original (mesma ordem
            // linear) — backward de um reshape é outro reshape.
            accumulate(&ac, linalg::reshape(g, orig.clone()).expect("autograd reshape back"));
        }),
    ))
}

/// **Permute** (generaliza `transpose` para n-d): reordena os eixos. O backward aplica a
/// **permutação inversa** ao gradiente, dispersando-o de volta ao layout original.
pub fn permute(a: &Var, axes: &[usize]) -> Var {
    try_permute(a, axes).expect("autograd permute: caller must pre-validate shapes (use try_permute for user input)")
}

/// Versão falível de [`permute`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_permute(a: &Var, axes: &[usize]) -> Result<Var, String> {
    let value = linalg::permute(&a.value(), axes)?;
    // inversa: inv[axes[i]] = i  (desfaz a reordenação no backward).
    let mut inv = vec![0usize; axes.len()];
    for (i, &ax) in axes.iter().enumerate() {
        inv[ax] = i;
    }
    let ac = a.clone();
    Ok(Var::from(
        value,
        vec![a.clone()],
        Box::new(move |g| {
            accumulate(&ac, linalg::permute(g, &inv).expect("autograd permute back"));
        }),
    ))
}

/// Multiplica por um escalar constante `s`. `dA = s · G`.
pub fn scale(a: &Var, s: f64) -> Var {
    let value = linalg::scale(&a.value(), s);
    let ac = a.clone();
    Var::from(value, vec![a.clone()], Box::new(move |g| accumulate(&ac, linalg::scale(g, s))))
}

/// Softmax por LINHA de `[r, c]` (estável). Jacobiano-vetor por linha:
/// `dx_j = p_j · (g_j − Σ_k g_k p_k)`.
pub fn softmax_rows(a: &Var) -> Var {
    try_softmax_rows(a).expect("autograd softmax_rows: caller must pre-validate shapes (use try_softmax_rows for user input)")
}

/// Versão falível de [`softmax_rows`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_softmax_rows(a: &Var) -> Result<Var, String> {
    dims_2d_of(&a.shape(), "softmax_rows: x")?;
    // Se a entrada já está na GPU, faz o softmax por linha lá e mantém o resultado lazy.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = softmax_rows_resident(a) {
        return Ok(out);
    }
    let av = a.value();
    let (r, c) = (av.shape[0], av.shape[1]);
    let mut probs = vec![0.0f64; r * c];
    for i in 0..r {
        let row = &av.data[i * c..(i + 1) * c];
        let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exps: Vec<f64> = row.iter().map(|x| (x - max).exp()).collect();
        let sum: f64 = exps.iter().sum();
        for j in 0..c {
            probs[i * c + j] = exps[j] / sum;
        }
    }
    let ac = a.clone();
    Ok(Var::from(
        Tensor { shape: vec![r, c], data: probs.clone() },
        vec![a.clone()],
        Box::new(move |g| {
            let mut grad = vec![0.0f64; r * c];
            for i in 0..r {
                let gp: f64 = (0..c).map(|j| g.data[i * c + j] * probs[i * c + j]).sum();
                for j in 0..c {
                    grad[i * c + j] = probs[i * c + j] * (g.data[i * c + j] - gp);
                }
            }
            accumulate(&ac, Tensor { shape: vec![r, c], data: grad });
        }),
    ))
}

/// GELU (aproximação tanh do GPT). `0.5x(1 + tanh(√(2/π)(x + 0.044715x³)))`.
pub fn gelu(a: &Var) -> Var {
    const C: f64 = 0.797_884_560_802_865_4; // sqrt(2/pi)
    const A: f64 = 0.044715;
    // Se a entrada já está na GPU, faz o gelu lá e mantém o resultado lazy.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = gelu_resident(a) {
        return out;
    }
    let av = a.value();
    let value: Vec<f64> = av.data.iter().map(|&x| {
        let inner = C * (x + A * x * x * x);
        0.5 * x * (1.0 + inner.tanh())
    }).collect();
    let xs = av.data.clone();
    let shape = av.shape.clone();
    let ac = a.clone();
    Var::from(
        Tensor { shape: shape.clone(), data: value },
        vec![a.clone()],
        Box::new(move |g| {
            let grad: Vec<f64> = xs.iter().zip(&g.data).map(|(&x, &gi)| {
                let inner = C * (x + A * x * x * x);
                let t = inner.tanh();
                let dinner = C * (1.0 + 3.0 * A * x * x);
                let d = 0.5 * (1.0 + t) + 0.5 * x * (1.0 - t * t) * dinner;
                gi * d
            }).collect();
            accumulate(&ac, Tensor { shape: shape.clone(), data: grad });
        }),
    )
}

/// Produto **elemento-a-elemento com broadcasting** (`[N,1] * [1,M]`, `[N,D] * [D]`, …):
/// `c = a ⊙ b`. `da = g ⊙ b`, `db = g ⊙ a`, cada um somado-reduzido de volta à forma do
/// operando. Base do *gating* do SwiGLU (que usa formas iguais — caminho byte-idêntico).
pub fn mul(a: &Var, b: &Var) -> Var {
    try_mul(a, b).expect("autograd mul: caller must pre-validate shapes (use try_mul for user input)")
}

/// Versão falível de [`mul`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_mul(a: &Var, b: &Var) -> Result<Var, String> {
    let (av, bv) = (a.value(), b.value());
    let value = linalg::ewise(&av, &bv, |x, y| x * y)?;
    let (ac, bc) = (a.clone(), b.clone());
    let (ashape, bshape) = (av.shape.clone(), bv.shape.clone());
    let (a_data, b_data) = (av, bv);
    Ok(Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            // da = g ⊙ b (b difundido para a forma de g), depois reduzido à forma de a.
            let da = linalg::ewise(g, &b_data, |gi, bi| gi * bi).expect("autograd mul da (forward-validated)");
            accumulate(&ac, sum_to_shape(&da, &ashape));
            let db = linalg::ewise(g, &a_data, |gi, ai| gi * ai).expect("autograd mul db (forward-validated)");
            accumulate(&bc, sum_to_shape(&db, &bshape));
        }),
    ))
}

/// SiLU / swish: `x·σ(x)`. Derivada: `σ(x)·(1 + x·(1−σ(x)))`. A não-linearidade do
/// SwiGLU (Llama/Mistral).
pub fn silu(a: &Var) -> Var {
    let av = a.value();
    let sig = |x: f64| 1.0 / (1.0 + (-x).exp());
    let value: Vec<f64> = av.data.iter().map(|&x| x * sig(x)).collect();
    let xs = av.data.clone();
    let shape = av.shape.clone();
    let ac = a.clone();
    Var::from(
        Tensor { shape: shape.clone(), data: value },
        vec![a.clone()],
        Box::new(move |g| {
            let grad: Vec<f64> = xs.iter().zip(&g.data).map(|(&x, &gi)| {
                let s = sig(x);
                gi * (s * (1.0 + x * (1.0 - s)))
            }).collect();
            accumulate(&ac, Tensor { shape: shape.clone(), data: grad });
        }),
    )
}

/// `softmax_rows` residente: só quando a entrada **já está na GPU**. O resultado fica lazy;
/// o backward recalcula `probs` a partir do input (descarregado sob procura) e aplica o
/// jacobiano-vetor por linha `dx_j = p_j·(g_j − Σ_k g_k p_k)`.
#[cfg(feature = "gpu-resident")]
fn softmax_rows_resident(a: &Var) -> Option<Var> {
    let sdt = {
        let ab = a.0.borrow();
        let adt = ab.dev.borrow();
        dev_ok(adt.as_ref()?.softmax())?
    };
    let (r, c) = (sdt.rows, sdt.cols);
    let ac = a.clone();
    let out = Var::from_resident(
        vec![r, c],
        sdt,
        vec![a.clone()],
        Box::new(move |g| {
            let av = ac.value(); // fallback CPU: download sob procura
            let mut probs = vec![0.0f64; r * c];
            for i in 0..r {
                let row = &av.data[i * c..(i + 1) * c];
                let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let exps: Vec<f64> = row.iter().map(|x| (x - max).exp()).collect();
                let sum: f64 = exps.iter().sum();
                for j in 0..c {
                    probs[i * c + j] = exps[j] / sum;
                }
            }
            let mut grad = vec![0.0f64; r * c];
            for i in 0..r {
                let gp: f64 = (0..c).map(|j| g.data[i * c + j] * probs[i * c + j]).sum();
                for j in 0..c {
                    grad[i * c + j] = probs[i * c + j] * (g.data[i * c + j] - gp);
                }
            }
            accumulate(&ac, Tensor { shape: vec![r, c], data: grad });
        }),
    );
    // backward no device: recalcula p = softmax(x) residente e aplica o jacobiano-vetor.
    let ad = a.clone();
    out.0.borrow_mut().backward_dev = Some(Box::new(move |gd| {
        let dx = {
            let xb = ad.0.borrow();
            let xdt = xb.dev.borrow();
            xdt.as_ref().and_then(|xt| dev_ok(xt.softmax().and_then(|p| gd.softmax_grad(&p))))
        };
        match dx {
            Some(dx) => accumulate_dev(&ad, dx),
            // entrada já não residente, ou erro de device → fallback CPU
            None => softmax_rows_grad_cpu(&ad, &download(gd), gd.rows, gd.cols),
        }
    }));
    Some(out)
}

/// Fallback CPU do backward do softmax por linha (recalcula `probs` a partir do input).
#[cfg(feature = "gpu-resident")]
fn softmax_rows_grad_cpu(a: &Var, g: &Tensor, r: usize, c: usize) {
    let av = a.value();
    let mut probs = vec![0.0f64; r * c];
    for i in 0..r {
        let row = &av.data[i * c..(i + 1) * c];
        let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exps: Vec<f64> = row.iter().map(|x| (x - max).exp()).collect();
        let sum: f64 = exps.iter().sum();
        for j in 0..c {
            probs[i * c + j] = exps[j] / sum;
        }
    }
    let mut grad = vec![0.0f64; r * c];
    for i in 0..r {
        let gp: f64 = (0..c).map(|j| g.data[i * c + j] * probs[i * c + j]).sum();
        for j in 0..c {
            grad[i * c + j] = probs[i * c + j] * (g.data[i * c + j] - gp);
        }
    }
    accumulate(a, Tensor { shape: vec![r, c], data: grad });
}

/// Derivada da aprox. tanh do GELU.
#[cfg(feature = "gpu-resident")]
fn gelu_deriv(x: f64) -> f64 {
    const C: f64 = 0.797_884_560_802_865_4; // sqrt(2/pi)
    const A: f64 = 0.044715;
    let inner = C * (x + A * x * x * x);
    let t = inner.tanh();
    let dinner = C * (1.0 + 3.0 * A * x * x);
    0.5 * (1.0 + t) + 0.5 * x * (1.0 - t * t) * dinner
}

/// `gelu` residente: só quando a entrada **já está na GPU**. Resultado lazy; o backward
/// corre no device (`dx = g · gelu'(x)`), com fallback CPU se a entrada já não estiver lá.
#[cfg(feature = "gpu-resident")]
fn gelu_resident(a: &Var) -> Option<Var> {
    let gdt = {
        let ab = a.0.borrow();
        let adt = ab.dev.borrow();
        dev_ok(adt.as_ref()?.gelu())?
    };
    let shape = vec![gdt.rows, gdt.cols];
    let ac = a.clone();
    let out = Var::from_resident(
        shape,
        gdt,
        vec![a.clone()],
        Box::new(move |g| {
            let xv = ac.value(); // fallback CPU: download sob procura
            let grad: Vec<f64> =
                xv.data.iter().zip(&g.data).map(|(&x, &gi)| gi * gelu_deriv(x)).collect();
            accumulate(&ac, Tensor { shape: xv.shape.clone(), data: grad });
        }),
    );
    set_ewise_backward_dev(&out, a, |gd, x| gd.gelu_grad(x), gelu_deriv);
    Some(out)
}

/// **LayerNorm** por linha de `[n, d]` com escala/desvio aprendíveis `gamma`/`beta`
/// (ambos `[d]`, broadcast por linha). Normaliza cada linha para média 0 e
/// variância 1 e depois aplica `y = gamma · x̂ + beta`. É o que estabiliza o
/// treino de transformers profundos (pre-norm). Op fundida com backward analítico
/// — o caminho diferenciável fica curto e o gradiente é exacto.
///
/// `x̂_j = (x_j − μ)·rstd`, com `μ = média`, `rstd = 1/√(var + eps)`.
/// `dβ_j = Σ_i g_ij`, `dγ_j = Σ_i g_ij·x̂_ij`, e por linha
/// `dx_j = rstd·(dx̂_j − mean(dx̂) − x̂_j·mean(dx̂·x̂))` onde `dx̂_j = g_j·γ_j`.
pub fn layernorm(x: &Var, gamma: &Var, beta: &Var, eps: f64) -> Var {
    // Se x já está na GPU, faz o layernorm afim lá (normalize + γ/β num shader) → lazy.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = layernorm_resident(x, gamma, beta, eps) {
        return out;
    }
    let xv = x.value();
    let gv = gamma.value();
    let bv = beta.value();
    let (n, d) = (xv.shape[0], xv.shape[1]);
    let mut value = vec![0.0f64; n * d];
    let mut xhat = vec![0.0f64; n * d];
    let mut rstd = vec![0.0f64; n];
    for i in 0..n {
        let row = &xv.data[i * d..(i + 1) * d];
        let mean = row.iter().sum::<f64>() / d as f64;
        let var = row.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / d as f64;
        let rs = 1.0 / (var + eps).sqrt();
        rstd[i] = rs;
        for j in 0..d {
            let h = (row[j] - mean) * rs;
            xhat[i * d + j] = h;
            value[i * d + j] = gv.data[j] * h + bv.data[j];
        }
    }
    let (xc, gc, bc) = (x.clone(), gamma.clone(), beta.clone());
    let gv_data = gv.data.clone();
    Var::from(
        Tensor { shape: vec![n, d], data: value },
        vec![x.clone(), gamma.clone(), beta.clone()],
        Box::new(move |g| {
            let mut dx = vec![0.0f64; n * d];
            let mut dgamma = vec![0.0f64; d];
            let mut dbeta = vec![0.0f64; d];
            for i in 0..n {
                let go = &g.data[i * d..(i + 1) * d];
                let h = &xhat[i * d..(i + 1) * d];
                // dxhat_j = g_j · gamma_j ; e as duas médias usadas no termo de dx.
                let mut sum_dxhat = 0.0f64;
                let mut sum_dxhat_h = 0.0f64;
                for j in 0..d {
                    let dxhat = go[j] * gv_data[j];
                    sum_dxhat += dxhat;
                    sum_dxhat_h += dxhat * h[j];
                    dgamma[j] += go[j] * h[j];
                    dbeta[j] += go[j];
                }
                let (m1, m2) = (sum_dxhat / d as f64, sum_dxhat_h / d as f64);
                for j in 0..d {
                    let dxhat = go[j] * gv_data[j];
                    dx[i * d + j] = rstd[i] * (dxhat - m1 - h[j] * m2);
                }
            }
            accumulate(&xc, Tensor { shape: vec![n, d], data: dx });
            accumulate(&gc, Tensor { shape: vec![d], data: dgamma });
            accumulate(&bc, Tensor { shape: vec![d], data: dbeta });
        }),
    )
}

/// **RMSNorm** (Zhang & Sennrich 2019): normaliza cada linha pela raiz-quadrática-média
/// e escala por `gamma`, **sem** subtrair a média — mais barato que o LayerNorm e usado
/// em Llama/Mistral. `y = gamma · x / sqrt(mean(x²) + eps)`. Diferenciável.
/// `x` é `[n, d]`, `gamma` é `[d]`.
pub fn rms_norm(x: &Var, gamma: &Var, eps: f64) -> Var {
    try_rms_norm(x, gamma, eps).expect("autograd rms_norm: caller must pre-validate shapes (use try_rms_norm for user input)")
}

/// Versão falível de [`rms_norm`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_rms_norm(x: &Var, gamma: &Var, eps: f64) -> Result<Var, String> {
    let xv = x.value();
    let gv = gamma.value();
    let (n, d) = dims_2d(&xv, "rms_norm: x")?;
    check_row(&gv, d, &xv, "rms_norm: gamma")?;
    let gshape = gv.shape.clone();
    let mut value = vec![0.0f64; n * d];
    let mut xhat = vec![0.0f64; n * d];
    let mut rinv = vec![0.0f64; n]; // 1/rms por linha
    for i in 0..n {
        let row = &xv.data[i * d..(i + 1) * d];
        let ms = row.iter().map(|v| v * v).sum::<f64>() / d as f64;
        let r = 1.0 / (ms + eps).sqrt();
        rinv[i] = r;
        for j in 0..d {
            let h = row[j] * r;
            xhat[i * d + j] = h;
            value[i * d + j] = gv.data[j] * h;
        }
    }
    let gv_data = gv.data.clone();
    let (xc, gc) = (x.clone(), gamma.clone());
    Ok(Var::from(
        Tensor { shape: vec![n, d], data: value },
        vec![x.clone(), gamma.clone()],
        Box::new(move |g| {
            let mut dx = vec![0.0f64; n * d];
            let mut dgamma = vec![0.0f64; d];
            for i in 0..n {
                let go = &g.data[i * d..(i + 1) * d];
                let h = &xhat[i * d..(i + 1) * d];
                // B = Σ_k (g_k·γ_k)·x̂_k ; dx_j = (1/r)·(g_j·γ_j − x̂_j·B/d)
                let mut b = 0.0f64;
                for j in 0..d {
                    b += go[j] * gv_data[j] * h[j];
                    dgamma[j] += go[j] * h[j];
                }
                for j in 0..d {
                    dx[i * d + j] = rinv[i] * (go[j] * gv_data[j] - h[j] * b / d as f64);
                }
            }
            accumulate(&xc, Tensor { shape: vec![n, d], data: dx });
            accumulate(&gc, Tensor { shape: gshape.clone(), data: dgamma });
        }),
    ))
}

/// **RoPE** (Su et al. 2021): codificação posicional rotativa. Roda cada par de
/// dimensões `(2i, 2i+1)` de um ângulo `θ = pos / base^(2i/d)`, com `pos` = índice da
/// linha (posição na sequência). Sem parâmetros; é uma rotação (preserva a norma).
/// Diferenciável (o backward é a rotação inversa). `base` típico = 10000.
pub fn rope(x: &Var, base: f64) -> Var {
    try_rope(x, base).expect("autograd rope: caller must pre-validate shapes (use try_rope for user input)")
}

/// Versão falível de [`rope`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_rope(x: &Var, base: f64) -> Result<Var, String> {
    let xv = x.value();
    let (n, d) = dims_2d(&xv, "rope: x")?;
    let half = d / 2;
    // pré-calcula (cos, sin) por (linha, par)
    let mut cs = vec![(1.0f64, 0.0f64); n * half];
    for p in 0..n {
        for i in 0..half {
            let theta = p as f64 / base.powf((2 * i) as f64 / d as f64);
            cs[p * half + i] = (theta.cos(), theta.sin());
        }
    }
    let mut value = xv.data.clone(); // tail ímpar (se d for ímpar) passa intacto
    for p in 0..n {
        for i in 0..half {
            let (c, s) = cs[p * half + i];
            let a = xv.data[p * d + 2 * i];
            let b = xv.data[p * d + 2 * i + 1];
            value[p * d + 2 * i] = a * c - b * s;
            value[p * d + 2 * i + 1] = a * s + b * c;
        }
    }
    let xc = x.clone();
    Ok(Var::from(
        Tensor { shape: vec![n, d], data: value },
        vec![x.clone()],
        Box::new(move |g| {
            let mut dx = g.data.clone(); // identidade no tail ímpar
            for p in 0..n {
                for i in 0..half {
                    let (c, s) = cs[p * half + i];
                    let ga = g.data[p * d + 2 * i];
                    let gb = g.data[p * d + 2 * i + 1];
                    // backward = rotação inversa R(−θ)
                    dx[p * d + 2 * i] = ga * c + gb * s;
                    dx[p * d + 2 * i + 1] = -ga * s + gb * c;
                }
            }
            accumulate(&xc, Tensor { shape: vec![n, d], data: dx });
        }),
    ))
}

/// `layernorm` residente: só quando `x` já está na GPU. O forward (normalize + γ/β) corre
/// num único shader → resultado lazy. O backward recalcula `x̂`/`rstd` a partir de `x`
/// (descarregado sob procura) e aplica o gradiente analítico — igual ao caminho CPU.
#[cfg(feature = "gpu-resident")]
fn layernorm_resident(x: &Var, gamma: &Var, beta: &Var, eps: f64) -> Option<Var> {
    let gv = gamma.value();
    let bv = beta.value();
    let ydt = {
        let xb = x.0.borrow();
        let xdt = xb.dev.borrow();
        dev_ok(xdt.as_ref()?.layernorm_affine(&host_to_f32(&gv.data), &host_to_f32(&bv.data), eps as f32))?
    };
    let (n, d) = (ydt.rows, ydt.cols);
    let (xc, gc, bc) = (x.clone(), gamma.clone(), beta.clone());
    let gv_cpu = gv.data.clone();
    let out = Var::from_resident(
        vec![n, d],
        ydt,
        vec![x.clone(), gamma.clone(), beta.clone()],
        Box::new(move |g| {
            // fallback CPU: download `x` sob procura e aplica o gradiente analítico.
            layernorm_grads_cpu(&xc, &gc, &bc, &gv_cpu, g, n, d, eps);
        }),
    );
    // backward no device: dx num shader por linha; dγ/dβ via `ones[1,n] @ (·)` (soma de
    // colunas). O gradiente que chega (`g`) e as saídas ficam residentes.
    let (xd, gd2, bd2) = (x.clone(), gamma.clone(), beta.clone());
    let gv_dev = gv.data.clone();
    out.0.borrow_mut().backward_dev = Some(Box::new(move |g| {
        // Tudo no device; se a entrada já não estiver residente, ou qualquer op de device falhar,
        // o backward inteiro corre no CPU (nada foi acumulado ainda — sem contagem dupla).
        let on_dev = || -> Option<(DevT, DevT, DevT)> {
            let xb = xd.0.borrow();
            let xres = xb.dev.borrow();
            let xt = xres.as_ref()?;
            let dev = linalg::gpu_device()?;
            let step = || -> Result<(DevT, DevT, DevT), ayize_hal::GpuError> {
                let dx = g.ln_grad_x(xt, &host_to_f32(&gv_dev), eps as f32)?;
                let prod = g.mul(&xt.ln_xhat(eps as f32)?)?;
                let ones = dev.tensor(&vec![1.0f32; n], 1, n)?;
                let dgamma = ones.matmul(&prod)?; // [1,n] @ [n,d] = [1,d]
                let dbeta = ones.matmul(g)?; // soma das linhas de g por coluna → [1,d]
                Ok((dx, dgamma, dbeta))
            };
            dev_ok(step())
        };
        match on_dev() {
            Some((dx, dgamma, dbeta)) => {
                accumulate_dev(&xd, dx);
                accumulate_dev(&gd2, dgamma);
                accumulate_dev(&bd2, dbeta);
            }
            None => layernorm_grads_cpu(&xd, &gd2, &bd2, &gv_dev, &download(g), n, d, eps),
        }
    }));
    Some(out)
}

/// Backward analítico do LayerNorm no CPU (fallback / caminho não-residente).
#[cfg(feature = "gpu-resident")]
#[allow(clippy::too_many_arguments)]
fn layernorm_grads_cpu(
    xc: &Var,
    gc: &Var,
    bc: &Var,
    gv_data: &[f64],
    g: &Tensor,
    n: usize,
    d: usize,
    eps: f64,
) {
    let xv = xc.value();
    let mut xhat = vec![0.0f64; n * d];
    let mut rstd = vec![0.0f64; n];
    for i in 0..n {
        let row = &xv.data[i * d..(i + 1) * d];
        let mean = row.iter().sum::<f64>() / d as f64;
        let var = row.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / d as f64;
        let rs = 1.0 / (var + eps).sqrt();
        rstd[i] = rs;
        for j in 0..d {
            xhat[i * d + j] = (row[j] - mean) * rs;
        }
    }
    let mut dx = vec![0.0f64; n * d];
    let mut dgamma = vec![0.0f64; d];
    let mut dbeta = vec![0.0f64; d];
    for i in 0..n {
        let go = &g.data[i * d..(i + 1) * d];
        let h = &xhat[i * d..(i + 1) * d];
        let mut sum_dxhat = 0.0f64;
        let mut sum_dxhat_h = 0.0f64;
        for j in 0..d {
            let dxhat = go[j] * gv_data[j];
            sum_dxhat += dxhat;
            sum_dxhat_h += dxhat * h[j];
            dgamma[j] += go[j] * h[j];
            dbeta[j] += go[j];
        }
        let (m1, m2) = (sum_dxhat / d as f64, sum_dxhat_h / d as f64);
        for j in 0..d {
            let dxhat = go[j] * gv_data[j];
            dx[i * d + j] = rstd[i] * (dxhat - m1 - h[j] * m2);
        }
    }
    accumulate(xc, Tensor { shape: vec![n, d], data: dx });
    accumulate(gc, Tensor { shape: vec![d], data: dgamma });
    accumulate(bc, Tensor { shape: vec![d], data: dbeta });
}

/// `x[picks]` (AEP-0047 §1): os elementos escolhidos, por ordem, numa forma nova. Com todos os
/// eixos em `At` a forma é `[1]`, como a de um `sum`. Backward: cada gradiente volta à posição de
/// onde o elemento veio (`+=`, que um mesmo elemento só aparece uma vez).
pub fn pick(x: &Var, picks: &[linalg::Pick]) -> Var {
    let xv = x.value();
    let (mut shape, offsets) = linalg::pick_plan(&xv.shape, picks);
    if shape.is_empty() {
        shape.push(1);
    }
    let data = offsets.iter().map(|&o| xv.data[o]).collect();
    let (xc, xshape, n) = (x.clone(), xv.shape.clone(), xv.data.len());
    Var::from(
        Tensor { shape, data },
        vec![x.clone()],
        Box::new(move |g| {
            let mut grad = vec![0.0f64; n];
            for (&o, gi) in offsets.iter().zip(&g.data) {
                grad[o] += gi;
            }
            accumulate(&xc, Tensor { shape: xshape.clone(), data: grad });
        }),
    )
}

/// Junta `parts` no eixo `axis` (as outras dimensões iguais: E0562). Backward: cada parte recebe
/// o seu pedaço do gradiente.
pub fn cat_axis(parts: &[Var], axis: usize) -> Result<Var, String> {
    let values: Vec<Tensor> = parts.iter().map(Var::value).collect();
    let out = linalg::cat(&values.iter().collect::<Vec<_>>(), axis)?;
    let pcs = parts.to_vec();
    let shapes: Vec<Vec<usize>> = values.iter().map(|v| v.shape.clone()).collect();
    Ok(Var::from(
        out,
        parts.to_vec(),
        Box::new(move |g| {
            let mut at = 0;
            for (p, shape) in pcs.iter().zip(&shapes) {
                let len = shape[axis];
                let mut picks: Vec<linalg::Pick> = shape.iter().map(|&d| linalg::Pick::Span(0, d)).collect();
                picks[axis] = linalg::Pick::Span(at, at + len);
                accumulate(p, linalg::pick(g, &picks));
                at += len;
            }
        }),
    ))
}

/// Empilha `parts`, da mesma forma, num eixo novo na posição `axis`.
pub fn stack_axis(parts: &[Var], axis: usize) -> Result<Var, String> {
    let first = parts.first().ok_or_else(|| err(Code::E0562, "stack: the list of Vars is empty"))?;
    let shape = first.shape();
    if axis > shape.len() {
        return Err(err(Code::E0562, format!("stack: axis {axis} is past the new rank {}", shape.len() + 1)));
    }
    if let Some((k, p)) = parts.iter().enumerate().find(|(_, p)| p.shape() != shape) {
        return Err(err(
            Code::E0562,
            format!("stack: Var {k} has shape {:?}, but stack needs equal shapes ({shape:?})", p.shape()),
        ));
    }
    let mut lifted = shape.clone();
    lifted.insert(axis, 1);
    let parts: Vec<Var> = parts.iter().map(|p| reshape(p, lifted.clone())).collect();
    cat_axis(&parts, axis)
}

/// `x.tril(k)` / `x.triu(k)` num `Var` 2-D: o produto pela máscara, que não é um parâmetro.
pub fn tri_keep(x: &Var, k: i64, lower: bool) -> Result<Var, String> {
    let xv = x.value();
    let what = if lower { "tril" } else { "triu" };
    let [r, c] = xv.shape[..] else {
        return Err(err(Code::E0562, format!("{what}: needs a 2-D Var, got shape {:?}", xv.shape)));
    };
    let ones = Tensor { shape: vec![r, c], data: vec![1.0; r * c] };
    Ok(mul(x, &Var::new(linalg::tri_keep(&ones, k, lower)?)))
}

/// Fatia as colunas `[start, start+len)` de `[r, c]` → `[r, len]`. Para separar
/// as cabeças da atenção multi-head. Backward: dispersa de volta na região.
pub fn slice_cols(x: &Var, start: usize, len: usize) -> Var {
    let xv = x.value();
    let (r, c) = (xv.shape[0], xv.shape[1]);
    let mut data = vec![0.0f64; r * len];
    for i in 0..r {
        data[i * len..(i + 1) * len].copy_from_slice(&xv.data[i * c + start..i * c + start + len]);
    }
    let xc = x.clone();
    Var::from(
        Tensor { shape: vec![r, len], data },
        vec![x.clone()],
        Box::new(move |g| {
            let mut grad = vec![0.0f64; r * c];
            for i in 0..r {
                for j in 0..len {
                    grad[i * c + start + j] += g.data[i * len + j];
                }
            }
            accumulate(&xc, Tensor { shape: vec![r, c], data: grad });
        }),
    )
}

/// Fatia as linhas `[start, start+len)` de `[r, c]` → `[len, c]` (`nn.slice(x, a, b, axis: 0)`,
/// AEP-0045). Backward: o gradiente volta só a essas linhas.
pub fn slice_rows(x: &Var, start: usize, len: usize) -> Var {
    let xv = x.value();
    let (r, c) = (xv.shape[0], xv.shape[1]);
    let data = xv.data[start * c..(start + len) * c].to_vec();
    let xc = x.clone();
    Var::from(
        Tensor { shape: vec![len, c], data },
        vec![x.clone()],
        Box::new(move |g| {
            let mut grad = vec![0.0f64; r * c];
            grad[start * c..(start + len) * c].copy_from_slice(&g.data);
            accumulate(&xc, Tensor { shape: vec![r, c], data: grad });
        }),
    )
}

/// Concatena `[r, c_k]` por colunas → `[r, Σ c_k]`. Junta as cabeças da atenção.
/// Backward: reparte as colunas do gradiente por cada parte.
pub fn concat_cols(parts: &[Var]) -> Var {
    let r = parts[0].value().shape[0];
    let widths: Vec<usize> = parts.iter().map(|p| p.value().shape[1]).collect();
    let total: usize = widths.iter().sum();
    let mut data = vec![0.0f64; r * total];
    let mut off = 0;
    for (p, &w) in parts.iter().zip(&widths) {
        let pv = p.value();
        for i in 0..r {
            data[i * total + off..i * total + off + w].copy_from_slice(&pv.data[i * w..(i + 1) * w]);
        }
        off += w;
    }
    let pcs = parts.to_vec();
    Var::from(
        Tensor { shape: vec![r, total], data },
        parts.to_vec(),
        Box::new(move |g| {
            let mut off = 0;
            for (p, &w) in pcs.iter().zip(&widths) {
                let mut grad = vec![0.0f64; r * w];
                for i in 0..r {
                    grad[i * w..(i + 1) * w].copy_from_slice(&g.data[i * total + off..i * total + off + w]);
                }
                accumulate(p, Tensor { shape: vec![r, w], data: grad });
                off += w;
            }
        }),
    )
}

/// **Dropout** (inverted): durante o treino, zera cada elemento com probabilidade
/// `p` e escala os sobreviventes por `1/(1−p)` — assim a média mantém-se e a
/// inferência não precisa de reescalar. Em `eval` (ou `p == 0`) é a identidade.
/// Regulariza (evita overfitting) forçando a rede a não depender de neurónios
/// individuais. Backward: o gradiente passa só pela máscara (mesma escala).
///
/// Nota de design: `dropout` é a primeira op com comportamento dependente do
/// **modo** (treino vs inferência) — daí o parâmetro `training` explícito, em vez
/// de estado global escondido (segue a filosofia da Ayize: sem efeitos ocultos).
pub fn dropout(x: &Var, p: f64, training: bool, rng: &mut Rng) -> Var {
    if !training || p <= 0.0 {
        return x.clone(); // identidade: o mesmo nó, o gradiente flui natural
    }
    assert!(p < 1.0, "E0410: dropout probability must be in [0, 1)");
    let xv = x.value();
    let keep = 1.0 - p;
    let scale = 1.0 / keep;
    let mask: Vec<f64> = (0..xv.data.len())
        .map(|_| if rng.next_f64() < p { 0.0 } else { scale })
        .collect();
    let value: Vec<f64> = xv.data.iter().zip(&mask).map(|(v, m)| v * m).collect();
    let shape = xv.shape.clone();
    let xc = x.clone();
    let mask_shape = shape.clone();
    Var::from(
        Tensor { shape, data: value },
        vec![x.clone()],
        Box::new(move |g| {
            let grad: Vec<f64> = g.data.iter().zip(&mask).map(|(gi, m)| gi * m).collect();
            accumulate(&xc, Tensor { shape: mask_shape.clone(), data: grad });
        }),
    )
}

/// Embedding lookup diferenciável: junta as linhas de `table` `[vocab, d]` para os
/// `indices` (comprimento `n`) → `[n, d]`. Backward: dispersa (scatter) os
/// gradientes de volta para as linhas usadas. É a camada de entrada de um LM.
pub fn embedding(table: &Var, indices: &[usize]) -> Var {
    let tv = table.value();
    let d = tv.shape[1];
    let vocab = tv.shape[0];
    let n = indices.len();
    let mut data = vec![0.0f64; n * d];
    for (i, &idx) in indices.iter().enumerate() {
        data[i * d..(i + 1) * d].copy_from_slice(&tv.data[idx * d..(idx + 1) * d]);
    }
    let idx = indices.to_vec();
    let tc = table.clone();
    Var::from(
        Tensor { shape: vec![n, d], data },
        vec![table.clone()],
        Box::new(move |g| {
            let mut grad = vec![0.0f64; vocab * d];
            for (i, &row) in idx.iter().enumerate() {
                for j in 0..d {
                    grad[row * d + j] += g.data[i * d + j];
                }
            }
            accumulate(&tc, Tensor { shape: vec![vocab, d], data: grad });
        }),
    )
}

/// Soma de todos os elementos → escalar `[1]`. `d/dx_i = 1`.
pub fn sum(a: &Var) -> Var {
    let av = a.value();
    let total: f64 = av.data.iter().sum();
    let shape = av.shape.clone();
    let ac = a.clone();
    Var::from(
        Tensor::vector(vec![total]),
        vec![a.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            accumulate(&ac, Tensor { shape: shape.clone(), data: vec![s; av.data.len()] });
        }),
    )
}

/// Erro quadrático médio entre `pred` e o alvo (constante). Escalar `[1]`.
/// `d/dpred_i = (2/n)(pred_i - target_i)`.
pub fn mse(pred: &Var, target: &Tensor) -> Var {
    try_mse(pred, target).expect("autograd mse: caller must pre-validate shapes (use try_mse for user input)")
}

/// Versão falível de [`mse`] — shapes do utilizador: incompatível é `Err` (E0562), nunca pânico.
pub fn try_mse(pred: &Var, target: &Tensor) -> Result<Var, String> {
    let pv = pred.value();
    // O `zip` abaixo cortava pelo mais curto: a loss saía errada, e o gradiente com menos dados do
    // que a forma.
    if pv.shape != target.shape {
        return Err(err(Code::E0562, format!(
            "mse: pred and target must have the same shape, got {:?} and {:?}", pv.shape, target.shape
        )));
    }
    if pv.data.is_empty() {
        return Err(err(Code::E0562, format!("mse: pred and target are empty (shape {:?})", pv.shape)));
    }
    let n = pv.data.len() as f64;
    let diff: Vec<f64> = pv.data.iter().zip(&target.data).map(|(p, t)| p - t).collect();
    let loss: f64 = diff.iter().map(|d| d * d).sum::<f64>() / n;
    let shape = pv.shape.clone();
    let pc = pred.clone();
    Ok(Var::from(
        Tensor::vector(vec![loss]),
        vec![pred.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            let grad = Tensor { shape: shape.clone(), data: diff.iter().map(|d| s * 2.0 / n * d).collect() };
            accumulate(&pc, grad);
        }),
    ))
}

/// Cross-entropy de classificação sobre `logits` `[n, c]` e índices de classe
/// `targets` (comprimento `n`). Funde o softmax: a loss é
/// `mean_i( -log softmax(logits_i)[target_i] )` e o gradiente é o famoso e estável
/// `(softmax(logits) - onehot(target)) / n`. É a loss de um modelo de linguagem.
pub fn cross_entropy(logits: &Var, targets: &[usize]) -> Var {
    // Caminho RESIDENTE (feature `gpu`): se os logits já vivem na GPU (saída do matmul da *head*),
    // a loss é calculada pelo kernel fundido softmax+CE SOBRE o buffer residente — os logits nunca
    // descem ao host e a softmax não é recomputada no CPU. Fecha a *head* do ciclo de treino no device.
    #[cfg(feature = "gpu-resident")]
    if let Some(out) = cross_entropy_resident(logits, targets) {
        return out;
    }
    let lv = logits.value();
    let (n, c) = (lv.shape[0], lv.shape[1]);
    let mut probs = vec![0.0f64; n * c];
    let mut loss = 0.0f64;
    for i in 0..n {
        let row = &lv.data[i * c..(i + 1) * c];
        let max_val = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exps: Vec<f64> = row.iter().map(|x| (x - max_val).exp()).collect();
        let sum_exp: f64 = exps.iter().sum();
        for j in 0..c {
            probs[i * c + j] = exps[j] / sum_exp;
        }
        // log-sum-exp trick: evita clip .max(1e-12) e é numericamente estável
        // log p(k) = logit_k - max - log(sum_j exp(logit_j - max))
        let log_sum_exp = max_val + sum_exp.ln();
        loss += -(row[targets[i]] - log_sum_exp);
    }
    loss /= n as f64;

    let targets = targets.to_vec();
    let pc = logits.clone();
    Var::from(
        Tensor::vector(vec![loss]),
        vec![logits.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            let mut grad = probs.clone();
            for i in 0..n {
                grad[i * c + targets[i]] -= 1.0; // softmax - onehot
            }
            for x in grad.iter_mut() {
                *x *= s / n as f64;
            }
            accumulate(&pc, Tensor { shape: vec![n, c], data: grad });
        }),
    )
}

/// `cross_entropy` RESIDENTE: corre quando os logits estão na GPU. Usa o kernel fundido
/// `softmax_cross_entropy` (uma passagem, sem materializar a softmax nem descarregar os logits) e
/// devolve a loss média. O gradiente já vem do kernel (`softmax − onehot`); o backward só o escala
/// por `g/n`. `None` se não houver device ou os logits não estiverem residentes (→ caminho CPU).
#[cfg(feature = "gpu-resident")]
fn cross_entropy_resident(logits: &Var, targets: &[usize]) -> Option<Var> {
    linalg::gpu_device()?;
    if logits.0.borrow().dev.borrow().is_none() {
        return None; // logits no host → o caminho CPU é igualmente bom
    }
    // calcula (loss por linha, grad residente) sobre o buffer dos logits, sem o descarregar.
    let (loss_rows, grad_host, n, c) = {
        let lb = logits.0.borrow();
        let ld = lb.dev.borrow();
        let lt = ld.as_ref()?;
        let (n, c) = (lt.rows, lt.cols);
        // erro de device (ou alvo inválido, que o caminho CPU reporta) → `None` → caminho CPU.
        let (loss_rows, grad_host) =
            dev_ok(lt.softmax_cross_entropy(targets).and_then(|(l, gr)| Ok((l, gr.to_vec()?))))?;
        (loss_rows, grad_host, n, c)
    };
    let mean = loss_rows.iter().map(|&x| x as f64).sum::<f64>() / n as f64;
    // grad do kernel = softmax − onehot (não escalado por 1/n nem pela seed).
    let grad64: Vec<f64> = grad_host.iter().map(|&x| x as f64).collect();
    let pc = logits.clone();
    Some(Var::from(
        Tensor::vector(vec![mean]),
        vec![logits.clone()],
        Box::new(move |g| {
            let s = g.data[0] / n as f64;
            let scaled: Vec<f64> = grad64.iter().map(|x| x * s).collect();
            accumulate(&pc, Tensor { shape: vec![n, c], data: scaled });
        }),
    ))
}

/// Log-probabilidade da SEQUÊNCIA: soma dos `log p(target_i)` = `-(n · cross_entropy)`.
/// Diferenciável — é o que o DPO/RLHF precisa do modelo de política (Parte 16, TRL).
pub fn seq_logprob(logits: &Var, targets: &[usize]) -> Var {
    scale(&cross_entropy(logits, targets), -(targets.len() as f64))
}

/// **DPO** (Direct Preference Optimization, TRL — Parte 16): dado o log-prob da resposta
/// preferida (`chosen`) e rejeitada (`rejected`) sob a **política** (Vars, treináveis) e
/// sob a **referência** (constantes, modelo congelado), devolve a loss
/// `-log σ(β·((πc-πr) - (refc-refr)))`. Minimizá-la empurra a política a preferir
/// `chosen` sobre `rejected` mais do que a referência. Primitiva autograd dedicada
/// (forward + backward), à imagem do `cross_entropy`.
pub fn dpo_loss(
    policy_chosen: &Var,
    policy_rejected: &Var,
    ref_chosen: f64,
    ref_rejected: f64,
    beta: f64,
) -> Var {
    let pc = policy_chosen.value().data[0];
    let pr = policy_rejected.value().data[0];
    let margin = beta * ((pc - ref_chosen) - (pr - ref_rejected));
    // loss = -log σ(margin) = softplus(-margin), em forma numericamente estável.
    let z = -margin;
    let loss = z.max(0.0) + (1.0 + (-z.abs()).exp()).ln();
    let sig = 1.0 / (1.0 + (-margin).exp()); // σ(margin)
    let (cv, rv) = (policy_chosen.clone(), policy_rejected.clone());
    Var::from(
        Tensor::vector(vec![loss]),
        vec![policy_chosen.clone(), policy_rejected.clone()],
        Box::new(move |g| {
            // dloss/dmargin = σ(margin) - 1 ; dmargin/dπc = β, dmargin/dπr = -β.
            let d = g.data[0] * (sig - 1.0);
            accumulate(&cv, Tensor::vector(vec![d * beta]));
            accumulate(&rv, Tensor::vector(vec![d * (-beta)]));
        }),
    )
}

/// Como `cross_entropy`, mas só as posições com `mask[i] == true` contribuem para a
/// loss e para o gradiente (as outras dão gradiente zero). A média é sobre o número
/// de posições mascaradas. É a base do *instruction-tuning*: mascara-se o prompt e
/// treina-se apenas a resposta.
pub fn cross_entropy_masked(logits: &Var, targets: &[usize], mask: &[bool]) -> Var {
    let lv = logits.value();
    let (n, c) = (lv.shape[0], lv.shape[1]);
    let count = mask.iter().filter(|&&m| m).count().max(1) as f64;
    let mut probs = vec![0.0f64; n * c];
    let mut loss = 0.0f64;
    for i in 0..n {
        let row = &lv.data[i * c..(i + 1) * c];
        let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exps: Vec<f64> = row.iter().map(|x| (x - max).exp()).collect();
        let sum: f64 = exps.iter().sum();
        for j in 0..c {
            probs[i * c + j] = exps[j] / sum;
        }
        let log_sum_exp_m = max + sum.ln();
        if mask[i] {
            loss += -(row[targets[i]] - log_sum_exp_m);
        }
    }
    loss /= count;

    let targets = targets.to_vec();
    let mask = mask.to_vec();
    let pc = logits.clone();
    Var::from(
        Tensor::vector(vec![loss]),
        vec![logits.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            let mut grad = vec![0.0f64; n * c];
            for i in 0..n {
                if !mask[i] {
                    continue; // posição mascarada: gradiente zero
                }
                for j in 0..c {
                    grad[i * c + j] = probs[i * c + j];
                }
                grad[i * c + targets[i]] -= 1.0; // softmax - onehot
            }
            for x in grad.iter_mut() {
                *x *= s / count;
            }
            accumulate(&pc, Tensor { shape: vec![n, c], data: grad });
        }),
    )
}

/// Retropropaga a partir de uma raiz **escalar** (a loss): ordena topologicamente
/// e propaga os gradientes em ordem inversa. Os gradientes acumulam-se (chama
/// `zero_grad` nos parâmetros entre passos).
pub fn backward(loss: &Var) {
    // 1) ordenação topológica (pós-ordem sobre os pais)
    let mut topo: Vec<Var> = Vec::new();
    let mut seen: HashSet<*const RefCell<Node>> = HashSet::new();
    build_topo(loss, &mut seen, &mut topo);

    // 2) semente: d(loss)/d(loss) = 1
    loss.0.borrow_mut().grad = Some(Grad::Cpu(Tensor::vector(vec![1.0])));

    // 3) propaga em ordem inversa. Se o gradiente do nó está residente na GPU e há um
    // `backward_dev`, usa-o → o gradiente flui no device sem voltar ao CPU. Senão,
    // materializa o gradiente no CPU e usa o backward normal.
    for v in topo.iter().rev() {
        let node = v.0.borrow();
        #[cfg(feature = "gpu-resident")]
        if let (Some(bw), Some(Grad::Dev(gd))) = (node.backward_dev.as_ref(), node.grad.as_ref()) {
            bw(gd);
            continue;
        }
        let g = match &node.grad {
            Some(gr) => gr.cpu(),
            None => Tensor::zeros(node.shape.clone()),
        };
        (node.backward)(&g);
    }
}

/// Nº total de elementos dos nós do grafo de `loss` (cada nó contado uma vez) — uma medida
/// barata do trabalho de [`backward`], usada pela ponte para decidir se o corre fora do
/// escalonador. Saturada: nunca dá a volta.
pub fn graph_numel(loss: &Var) -> usize {
    let mut topo: Vec<Var> = Vec::new();
    let mut seen: HashSet<*const RefCell<Node>> = HashSet::new();
    build_topo(loss, &mut seen, &mut topo);
    topo.iter().fold(0usize, |acc, v| {
        let n = v.0.borrow().shape.iter().fold(1usize, |p, &d| p.saturating_mul(d));
        acc.saturating_add(n)
    })
}

fn build_topo(v: &Var, seen: &mut HashSet<*const RefCell<Node>>, out: &mut Vec<Var>) {
    let ptr = Rc::as_ptr(&v.0);
    if seen.insert(ptr) {
        let parents = v.0.borrow().parents.clone();
        for p in &parents {
            build_topo(p, seen, out);
        }
        out.push(v.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gradiente numérico de `loss(w)` por diferenças centrais.
    fn numeric_grad(w0: &[f64], loss_of: &dyn Fn(&[f64]) -> f64) -> Vec<f64> {
        let eps = 1e-3;
        let mut g = vec![0.0f64; w0.len()];
        for i in 0..w0.len() {
            let mut wp = w0.to_vec();
            wp[i] += eps;
            let mut wm = w0.to_vec();
            wm[i] -= eps;
            g[i] = (loss_of(&wp) - loss_of(&wm)) / (2.0 * eps);
        }
        g
    }

    fn close(a: &[f64], b: &[f64], tol: f64) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < tol)
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn matmul_residente_forward_e_backward() {
        // Sub-passo 2 (lazy): o resultado de um `matmul` grande vive SÓ na GPU (value=None)
        // até alguém chamar `value()`. Em (A@B)@C com 64×64 (≥ threshold), o intermédio é
        // reutilizado residente, sem round-trip. Forward == CPU; backward correto.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let a = Var::new(mk(&|i| (i % 7) as f64 * 0.1 - 0.3));
        let b = Var::new(mk(&|i| (i % 5) as f64 * 0.2 - 0.4));
        let c = Var::new(mk(&|i| (i % 3) as f64 * 0.3 - 0.3));

        let ab = matmul(&a, &b);
        // LAZY: A@B não foi descarregado para o CPU — vive só na GPU.
        assert!(ab.0.borrow().value.borrow().is_none(), "A@B devia ficar lazy na GPU");
        assert!(ab.0.borrow().dev.borrow().is_some(), "A@B devia estar residente na GPU");

        let y = matmul(&ab, &c);
        assert!(y.0.borrow().value.borrow().is_none(), "(A@B)@C devia ficar lazy na GPU");

        let l = sum(&y); // sum() chama value() → força o download (uma vez)
        backward(&l);

        // o gradiente do intermédio A@B fluiu device→device: ficou RESIDENTE (Grad::Dev).
        assert!(
            matches!(ab.0.borrow().grad, Some(Grad::Dev(_))),
            "o gradiente de A@B devia ter ficado residente na GPU"
        );

        // referência: o mesmo produto, caminho CPU puro.
        let (av, bv, cv) = (a.value(), b.value(), c.value());
        let ab_cpu = linalg::matmul(&av, &bv).unwrap();
        let r = linalg::matmul(&ab_cpu, &cv).unwrap();
        for (x, want) in y.value().data.iter().zip(&r.data) {
            assert!((x - want).abs() < 1e-1, "fwd residente {x} vs cpu {want}");
        }
        // referência dos GRADIENTES (l = sum(Y), dY = 1): valida o backward residente.
        let n2 = r.shape[0] * r.shape[1];
        let dy = Tensor { shape: r.shape.clone(), data: vec![1.0; n2] };
        let dc = linalg::matmul(&linalg::transpose(&ab_cpu).unwrap(), &dy).unwrap();
        let dab = linalg::matmul(&dy, &linalg::transpose(&cv).unwrap()).unwrap();
        let da = linalg::matmul(&dab, &linalg::transpose(&bv).unwrap()).unwrap();
        let db = linalg::matmul(&linalg::transpose(&av).unwrap(), &dab).unwrap();
        let rel = |got: &Tensor, want: &Tensor, name: &str| {
            for (x, w) in got.data.iter().zip(&want.data) {
                assert!((x - w).abs() <= 1e-2 * w.abs().max(1.0), "{name} {x} vs {w}");
            }
        };
        rel(&a.grad(), &da, "dA");
        rel(&b.grad(), &db, "dB");
        rel(&c.grad(), &dc, "dC");
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn treino_residente_ponta_a_ponta() {
        // Ciclo de treino COMPLETO no device (AEP-20): forward (matmul→gelu→matmul) → loss
        // (kernel fundido softmax+CE sobre logits RESIDENTES, sem os descarregar) → backward →
        // passo de Adam, repetido. Verifica (1) que a *head* corre residente, (2) que a loss
        // desce de facto. Sem GPU, o caminho cai para o CPU e só verificamos que treina.
        use crate::optim::Adam;
        let n = 64usize; // 64×64×64 = 1<<18 = DEFAULT_GPU_MATMUL_THRESHOLD → matmul residente
        let mk = |seed: f64| {
            Tensor::matrix(n, n, (0..n * n).map(|i| ((i as f64 + seed) * 0.017).sin() * 0.1).collect())
                .unwrap()
        };
        let x = Var::new(mk(1.0)); // entrada fixa
        let w1 = Var::new(mk(2.0));
        let w2 = Var::new(mk(3.0));
        let targets: Vec<usize> = (0..n).map(|i| (i * 7 + 3) % n).collect();

        let forward = || ag_logits(&x, &w1, &w2);
        let has_gpu = linalg::gpu_device().is_some();
        if has_gpu {
            // a *head* (h@W2) excede o threshold → logits residentes → CE corre no device.
            let logits = forward();
            assert!(
                logits.0.borrow().dev.borrow().is_some(),
                "os logits da head deviam estar residentes na GPU"
            );
        }

        let opt = {
            let mut o = Adam::new(vec![w1.clone(), w2.clone()], 0.05);
            let mut first = f64::NAN;
            let mut last = f64::NAN;
            for k in 0..15 {
                w1.zero_grad();
                w2.zero_grad();
                let loss = cross_entropy(&forward(), &targets);
                let lv = loss.value().data[0];
                assert!(lv.is_finite(), "loss finita");
                if k == 0 {
                    first = lv;
                }
                last = lv;
                backward(&loss);
                o.step();
            }
            (first, last)
        };
        let (first, last) = opt;
        assert!(last < first, "a loss devia descer: inicial {first} → final {last}");
    }

    /// Helper do teste de treino residente: logits = (gelu(x@W1)) @ W2.
    #[cfg(feature = "gpu-resident")]
    fn ag_logits(x: &Var, w1: &Var, w2: &Var) -> Var {
        matmul(&gelu(&matmul(x, w1)), w2)
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn relu_e_add_residentes_encadeiam() {
        // matmul → relu → add tudo residente: relu/add só correm na GPU porque a entrada
        // já lá está, e devolvem resultados lazy (value=None). Resultado == referência CPU.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let x = Var::new(mk(&|i| (i % 7) as f64 * 0.1 - 0.3));
        let w = Var::new(mk(&|i| (i % 5) as f64 * 0.2 - 0.4));

        let h = matmul(&x, &w); // lazy resident
        let r = relu(&h); // entrada residente → relu na GPU → lazy
        assert!(r.0.borrow().value.borrow().is_none(), "relu devia ficar lazy");
        assert!(r.0.borrow().dev.borrow().is_some(), "relu devia ficar residente");
        let s = add(&r, &r); // ambos residentes → add na GPU → lazy
        assert!(s.0.borrow().value.borrow().is_none(), "add devia ficar lazy");

        let l = sum(&s);
        backward(&l);

        // referência CPU: s = 2 · relu(x@w)
        let hcpu = linalg::matmul(&x.value(), &w.value()).unwrap();
        let rcpu = linalg::relu(&hcpu);
        for (got, want) in s.value().data.iter().zip(&rcpu.data) {
            assert!((got - 2.0 * want).abs() < 1e-1, "fwd {got} vs {}", 2.0 * want);
        }
        for v in [&x, &w] {
            assert!(v.grad().data.iter().all(|g| g.is_finite()));
        }
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn layernorm_residente() {
        // layernorm(x@w) com γ/β não-triviais corre na GPU (entrada residente) num único
        // shader afim → lazy. Forward == referência CPU; backward com gradientes finitos.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let x = Var::new(mk(&|i| (i % 7) as f64 * 0.1 - 0.3));
        let w = Var::new(mk(&|i| (i % 5) as f64 * 0.2 - 0.4));
        let gamma = Var::new(Tensor::vector((0..n).map(|j| 1.0 + (j % 3) as f64 * 0.1).collect()));
        let beta = Var::new(Tensor::vector((0..n).map(|j| (j % 2) as f64 * 0.05).collect()));

        let h = matmul(&x, &w); // lazy resident
        let y = layernorm(&h, &gamma, &beta, 1e-5);
        assert!(y.0.borrow().value.borrow().is_none(), "layernorm devia ficar lazy");
        assert!(y.0.borrow().dev.borrow().is_some(), "layernorm devia ficar residente");

        let l = sum(&y);
        backward(&l);

        // referência CPU (mesmas entradas → o matmul 64³ também usa a GPU, isola o layernorm).
        let hcpu = linalg::matmul(&x.value(), &w.value()).unwrap();
        let ycpu =
            layernorm(&Var::new(hcpu), &Var::new(gamma.value()), &Var::new(beta.value()), 1e-5)
                .value();
        for (got, want) in y.value().data.iter().zip(&ycpu.data) {
            assert!((got - want).abs() < 5e-3, "ln {got} vs {want}");
        }
        for v in [&x, &w, &gamma, &beta] {
            assert!(v.grad().data.iter().all(|g| g.is_finite()));
            assert!(v.grad().data.iter().any(|g| g.abs() > 0.0));
        }
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn add_softmax_backward_residente() {
        // add e softmax com o gradiente a chegar RESIDENTE (consumidos por um matmul a
        // jusante). Os seus backward_dev correm no device; o grad de H fica Grad::Dev.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let x = Var::new(mk(&|i| (i % 7) as f64 * 0.05 - 0.15));
        let w = Var::new(mk(&|i| (i % 5) as f64 * 0.05 - 0.1));
        let w2 = Var::new(mk(&|i| (i % 3) as f64 * 0.2 - 0.2));

        let h = matmul(&x, &w);
        let a2 = add(&h, &h); // add residente (= 2H)
        let s = softmax_rows(&a2); // softmax residente
        let y = matmul(&s, &w2);
        let l = sum(&y);
        backward(&l);

        assert!(
            matches!(h.0.borrow().grad, Some(Grad::Dev(_))),
            "o gradiente de H devia ficar residente (add/softmax backward_dev)"
        );

        // referência CPU. H=X@W; A2=2H; S=softmax(A2); Y=S@W2; dS=1@W2ᵀ;
        // dA2=S·(dS−Σ dS·S) por linha; dH=2·dA2; dX=dH@Wᵀ; dW=Xᵀ@dH.
        let (xv, wv, w2v) = (x.value(), w.value(), w2.value());
        let hcpu = linalg::matmul(&xv, &wv).unwrap();
        let a2cpu = linalg::scale(&hcpu, 2.0);
        let mut s_cpu = vec![0.0f64; n * n];
        for i in 0..n {
            let row = &a2cpu.data[i * n..(i + 1) * n];
            let mx = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let ex: Vec<f64> = row.iter().map(|v| (v - mx).exp()).collect();
            let sm: f64 = ex.iter().sum();
            for j in 0..n {
                s_cpu[i * n + j] = ex[j] / sm;
            }
        }
        let scpu = Tensor { shape: vec![n, n], data: s_cpu };
        let dy = Tensor { shape: vec![n, n], data: vec![1.0; n * n] };
        let ds = linalg::matmul(&dy, &linalg::transpose(&w2v).unwrap()).unwrap();
        let mut da2 = vec![0.0f64; n * n];
        for i in 0..n {
            let dot: f64 = (0..n).map(|j| ds.data[i * n + j] * scpu.data[i * n + j]).sum();
            for j in 0..n {
                da2[i * n + j] = scpu.data[i * n + j] * (ds.data[i * n + j] - dot);
            }
        }
        let dh = Tensor { shape: vec![n, n], data: da2.iter().map(|v| 2.0 * v).collect() };
        let dx = linalg::matmul(&dh, &linalg::transpose(&wv).unwrap()).unwrap();
        let dw = linalg::matmul(&linalg::transpose(&xv).unwrap(), &dh).unwrap();
        let rel = |got: &Tensor, want: &Tensor, name: &str| {
            for (a, b) in got.data.iter().zip(&want.data) {
                assert!((a - b).abs() <= 2e-2 * b.abs().max(1.0), "{name} {a} vs {b}");
            }
        };
        rel(&x.grad(), &dx, "dX");
        rel(&w.grad(), &dw, "dW");
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn layernorm_backward_residente() {
        // layernorm consumido por um matmul → o gradiente chega RESIDENTE e o backward_dev
        // do layernorm corre no device (dx num shader; dγ/dβ via ones@·). Valida == CPU.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let x = Var::new(mk(&|i| (i % 7) as f64 * 0.1 - 0.3));
        let w = Var::new(mk(&|i| (i % 5) as f64 * 0.1 - 0.2));
        let w2 = Var::new(mk(&|i| (i % 3) as f64 * 0.2 - 0.2));
        let gamma = Var::new(Tensor::vector((0..n).map(|j| 1.0 + (j % 3) as f64 * 0.1).collect()));
        let beta = Var::new(Tensor::vector((0..n).map(|j| (j % 2) as f64 * 0.05).collect()));

        let h = matmul(&x, &w);
        let y = layernorm(&h, &gamma, &beta, 1e-5);
        let z = matmul(&y, &w2);
        let l = sum(&z);
        backward(&l);

        assert!(
            matches!(h.0.borrow().grad, Some(Grad::Dev(_))),
            "o gradiente de H devia ficar residente (layernorm backward_dev)"
        );

        // referência CPU.
        let (xv, wv, w2v, gvv) = (x.value(), w.value(), w2.value(), gamma.value());
        let hcpu = linalg::matmul(&xv, &wv).unwrap();
        let eps = 1e-5f64;
        let (mut xhat, mut rstd) = (vec![0.0f64; n * n], vec![0.0f64; n]);
        for i in 0..n {
            let row = &hcpu.data[i * n..(i + 1) * n];
            let mean = row.iter().sum::<f64>() / n as f64;
            let var = row.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / n as f64;
            rstd[i] = 1.0 / (var + eps).sqrt();
            for j in 0..n {
                xhat[i * n + j] = (row[j] - mean) * rstd[i];
            }
        }
        let dy = linalg::matmul(&Tensor { shape: vec![n, n], data: vec![1.0; n * n] }, &linalg::transpose(&w2v).unwrap()).unwrap();
        let (mut dgamma, mut dbeta, mut dh) = (vec![0.0f64; n], vec![0.0f64; n], vec![0.0f64; n * n]);
        for i in 0..n {
            let (go, h_) = (&dy.data[i * n..(i + 1) * n], &xhat[i * n..(i + 1) * n]);
            let (mut s1, mut s2) = (0.0f64, 0.0f64);
            for j in 0..n {
                let dxhat = go[j] * gvv.data[j];
                s1 += dxhat;
                s2 += dxhat * h_[j];
                dgamma[j] += go[j] * h_[j];
                dbeta[j] += go[j];
            }
            let (m1, m2) = (s1 / n as f64, s2 / n as f64);
            for j in 0..n {
                dh[i * n + j] = rstd[i] * (go[j] * gvv.data[j] - m1 - h_[j] * m2);
            }
        }
        let dh = Tensor { shape: vec![n, n], data: dh };
        let dx = linalg::matmul(&dh, &linalg::transpose(&wv).unwrap()).unwrap();
        let dw = linalg::matmul(&linalg::transpose(&xv).unwrap(), &dh).unwrap();
        let rel = |got: &Tensor, want: &[f64], name: &str| {
            for (a, b) in got.data.iter().zip(want) {
                assert!((a - b).abs() <= 2e-2 * b.abs().max(1.0), "{name} {a} vs {b}");
            }
        };
        rel(&x.grad(), &dx.data, "dX");
        rel(&w.grad(), &dw.data, "dW");
        rel(&gamma.grad(), &dgamma, "dgamma");
        rel(&beta.grad(), &dbeta, "dbeta");
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn gelu_backward_residente() {
        // gelu entre dois matmuls: o gradiente chega ao gelu RESIDENTE (do backward_dev do
        // 2º matmul) → o backward_dev do gelu corre no device e propaga residente. Valida
        // contra a referência CPU e confirma que o grad de H ficou Grad::Dev.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let x = Var::new(mk(&|i| (i % 7) as f64 * 0.1 - 0.3));
        let w = Var::new(mk(&|i| (i % 5) as f64 * 0.2 - 0.4));
        let w2 = Var::new(mk(&|i| (i % 3) as f64 * 0.2 - 0.2));

        let h = matmul(&x, &w);
        let g = gelu(&h);
        let y = matmul(&g, &w2);
        let l = sum(&y);
        backward(&l);

        // H recebeu o gradiente via o backward_dev do gelu → residente na GPU.
        assert!(
            matches!(h.0.borrow().grad, Some(Grad::Dev(_))),
            "o gradiente de H devia ficar residente (gelu backward_dev)"
        );

        // referência CPU dos gradientes. dY=1; dG=dY@W2ᵀ; dH=dG·gelu'(H); dX=dH@Wᵀ; dW=Xᵀ@dH.
        let (xv, wv, w2v) = (x.value(), w.value(), w2.value());
        let hcpu = linalg::matmul(&xv, &wv).unwrap();
        let dy = Tensor { shape: vec![n, n], data: vec![1.0; n * n] };
        let dg = linalg::matmul(&dy, &linalg::transpose(&w2v).unwrap()).unwrap();
        let dh = Tensor {
            shape: vec![n, n],
            data: hcpu.data.iter().zip(&dg.data).map(|(&hh, &gg)| gg * gelu_deriv(hh)).collect(),
        };
        let dx = linalg::matmul(&dh, &linalg::transpose(&wv).unwrap()).unwrap();
        let dw = linalg::matmul(&linalg::transpose(&xv).unwrap(), &dh).unwrap();
        let rel = |got: &Tensor, want: &Tensor, name: &str| {
            for (a, b) in got.data.iter().zip(&want.data) {
                assert!((a - b).abs() <= 1e-2 * b.abs().max(1.0), "{name} {a} vs {b}");
            }
        };
        rel(&x.grad(), &dx, "dX");
        rel(&w.grad(), &dw, "dW");
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn softmax_e_gelu_residentes() {
        // gelu(x@w) e softmax(x@w) correm na GPU porque a entrada (matmul) já lá está,
        // e ficam lazy. Forward == referência CPU; backward com gradientes finitos.
        let n = 64usize;
        let mk = |f: &dyn Fn(usize) -> f64| {
            Tensor::matrix(n, n, (0..n * n).map(f).collect()).unwrap()
        };
        let x = Var::new(mk(&|i| (i % 7) as f64 * 0.1 - 0.3));
        let w = Var::new(mk(&|i| (i % 5) as f64 * 0.2 - 0.4));

        let h = matmul(&x, &w); // lazy resident
        let gelu_out = gelu(&h);
        let sm_out = softmax_rows(&h);
        assert!(gelu_out.0.borrow().value.borrow().is_none(), "gelu devia ficar lazy");
        assert!(sm_out.0.borrow().value.borrow().is_none(), "softmax devia ficar lazy");

        let l = add(&sum(&gelu_out), &sum(&sm_out));
        backward(&l);

        // referência CPU
        let hcpu = linalg::matmul(&x.value(), &w.value()).unwrap();
        let gcpu = gelu(&Var::new(hcpu.clone())).value();
        let scpu = softmax_rows(&Var::new(hcpu)).value();
        for (got, want) in gelu_out.value().data.iter().zip(&gcpu.data) {
            assert!((got - want).abs() < 1e-2, "gelu {got} vs {want}");
        }
        for (got, want) in sm_out.value().data.iter().zip(&scpu.data) {
            assert!((got - want).abs() < 1e-3, "softmax {got} vs {want}");
        }
        for v in [&x, &w] {
            assert!(v.grad().data.iter().all(|g| g.is_finite()));
        }
    }

    /// O gradcheck de uma função de um `Var` de forma `shape`: `loss = Σ c_i · f(x)_i`, com pesos
    /// `c_i` diferentes, para que um gradiente no sítio errado não passe.
    fn gradcheck_of(shape: Vec<usize>, f: &dyn Fn(&Var) -> Var) {
        let n: usize = shape.iter().product();
        let x0: Vec<f64> = (0..n).map(|i| (i as f64 * 0.37).sin()).collect();
        let weighted = |y: &Var| -> Var {
            let yv = y.value();
            let c = Tensor { shape: yv.shape.clone(), data: (0..yv.data.len()).map(|i| 1.0 + i as f64 * 0.5).collect() };
            sum(&mul(y, &Var::new(c)))
        };
        let loss_of = |xd: &[f64]| -> f64 {
            let x = Var::new(Tensor { shape: shape.clone(), data: xd.to_vec() });
            weighted(&f(&x)).value().data[0]
        };
        let x = Var::new(Tensor { shape: shape.clone(), data: x0.clone() });
        backward(&weighted(&f(&x)));
        let analytic = x.grad().data;
        let numeric = numeric_grad(&x0, &loss_of);
        assert!(close(&analytic, &numeric, 1e-6), "analytic {analytic:?} vs numeric {numeric:?}");
    }

    #[test]
    fn gradcheck_pick() {
        use linalg::Pick::{At, Span};
        // x[1..3, 2] num [4, 3]; x[.., 0..2] num [2, 3, 2]; x[1] num [3, 2]; um elemento só.
        gradcheck_of(vec![4, 3], &|x| pick(x, &[Span(1, 3), At(2)]));
        gradcheck_of(vec![2, 3, 2], &|x| pick(x, &[Span(0, 2), Span(0, 2)]));
        gradcheck_of(vec![3, 2], &|x| pick(x, &[At(1)]));
        gradcheck_of(vec![3, 2], &|x| pick(x, &[At(2), At(1)]));
    }

    #[test]
    fn gradcheck_cat_e_stack() {
        for axis in 0..3 {
            gradcheck_of(vec![2, 3, 2], &|x| {
                let a = pick(x, &[linalg::Pick::At(0)]);
                let b = pick(x, &[linalg::Pick::At(1)]);
                let ab = cat_axis(&[a.clone(), b.clone(), a.clone()], axis.min(1)).unwrap();
                let st = stack_axis(&[a, b], axis).unwrap();
                add(&sum(&ab), &sum(&mul(&st, &st)))
            });
        }
    }

    #[test]
    fn gradcheck_tril() {
        gradcheck_of(vec![3, 3], &|x| tri_keep(x, 0, true).unwrap());
        gradcheck_of(vec![3, 4], &|x| tri_keep(x, 1, false).unwrap());
    }

    #[test]
    fn gradcheck_matmul_relu_sum() {
        // loss(W) = sum(relu(X @ W)),  X fixo [1,2], W [2,2]
        let x = Tensor::matrix(1, 2, vec![1.0, -2.0]).unwrap();
        let w0 = vec![0.5, -0.3, 0.8, 0.1];

        let loss_of = |wd: &[f64]| -> f64 {
            let xv = Var::new(x.clone());
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            let l = sum(&relu(&matmul(&xv, &w)));
            l.value().data[0]
        };

        // gradiente analítico (um backward)
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let l = sum(&relu(&matmul(&Var::new(x.clone()), &w)));
        backward(&l);
        let analytic = w.grad().data;
        let numeric = numeric_grad(&w0, &loss_of);
        assert!(close(&analytic, &numeric, 1e-2), "analytic {analytic:?} vs numeric {numeric:?}");
    }

    #[test]
    fn gradcheck_backward_acumula_ate_ao_zero_grad() {
        // AEP-0046 §3: o `backward` SOMA no gradiente das folhas até ao `zero_grad` seguinte.
        // Por isso k backwards de loss_i/k dão o gradiente de um backward da média do lote, e o
        // utilizador acumula lotes sem API nova. Com um zero_grad no meio, conta só o último.
        let xs = [
            Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap(),
            Tensor::matrix(2, 2, vec![-1.0, 0.5, 2.0, -3.0]).unwrap(),
            Tensor::matrix(2, 2, vec![0.25, -2.0, 1.5, 1.0]).unwrap(),
        ];
        let t = Tensor::matrix(2, 1, vec![1.0, -1.0]).unwrap();
        let w = Var::new(Tensor::matrix(2, 1, vec![0.3, -0.7]).unwrap());
        let loss_i = |x: &Tensor| mse(&matmul(&Var::new(x.clone()), &w), &t);
        let k = xs.len() as f64;

        let total = xs.iter().map(loss_i).reduce(|a, b| add(&a, &b)).unwrap();
        backward(&scale(&total, 1.0 / k));
        let inteiro = w.grad().data;

        w.zero_grad();
        for x in &xs {
            backward(&scale(&loss_i(x), 1.0 / k));
        }
        let acumulado = w.grad().data;
        assert!(close(&inteiro, &acumulado, 1e-12), "{inteiro:?} vs {acumulado:?}");

        w.zero_grad();
        backward(&scale(&loss_i(&xs[2]), 1.0 / k));
        let so_o_ultimo = w.grad().data;
        assert!(!close(&so_o_ultimo, &acumulado, 1e-6));
    }

    #[test]
    fn gradcheck_matmul_mse() {
        // loss(W) = mse(X @ W, T)
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let t = Tensor::matrix(2, 1, vec![1.0, 0.0]).unwrap();
        let w0 = vec![0.1, -0.2]; // [2,1]

        let loss_of = |wd: &[f64]| -> f64 {
            let xv = Var::new(x.clone());
            let w = Var::new(Tensor::matrix(2, 1, wd.to_vec()).unwrap());
            mse(&matmul(&xv, &w), &t).value().data[0]
        };

        let w = Var::new(Tensor::matrix(2, 1, w0.clone()).unwrap());
        let l = mse(&matmul(&Var::new(x.clone()), &w), &t);
        backward(&l);
        let numeric = numeric_grad(&w0, &loss_of);
        assert!(close(&w.grad().data, &numeric, 1e-2), "{:?} vs {:?}", w.grad().data, numeric);
    }

    #[test]
    fn gradcheck_cross_entropy() {
        // loss(W) = cross_entropy(X @ W, targets) — gradiente analítico vs numérico.
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, -1.0, 0.5]).unwrap();
        let targets = [0usize, 1usize];
        let w0 = vec![0.2, -0.1, 0.4, 0.3]; // [2,2] → 2 classes

        let loss_of = |wd: &[f64]| -> f64 {
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            cross_entropy(&matmul(&Var::new(x.clone()), &w), &targets).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let l = cross_entropy(&matmul(&Var::new(x.clone()), &w), &targets);
        backward(&l);
        let numeric = numeric_grad(&w0, &loss_of);
        assert!(close(&w.grad().data, &numeric, 1e-2), "{:?} vs {:?}", w.grad().data, numeric);
    }

    #[test]
    fn gradcheck_dpo_loss() {
        // loss = dpo_loss(πc, πr, refc, refr, β) — grad analítico vs numérico em πc/πr.
        let (rc, rr, beta) = (0.1f64, -0.05f64, 0.5f64);
        let p0 = vec![0.3f64, -0.2f64]; // [πc, πr]
        let loss_of = |p: &[f64]| -> f64 {
            let pc = Var::new(Tensor::vector(vec![p[0]]));
            let pr = Var::new(Tensor::vector(vec![p[1]]));
            dpo_loss(&pc, &pr, rc, rr, beta).value().data[0]
        };
        let pc = Var::new(Tensor::vector(vec![p0[0]]));
        let pr = Var::new(Tensor::vector(vec![p0[1]]));
        backward(&dpo_loss(&pc, &pr, rc, rr, beta));
        let analytic = vec![pc.grad().data[0], pr.grad().data[0]];
        let numeric = numeric_grad(&p0, &loss_of);
        assert!(close(&analytic, &numeric, 1e-3), "{analytic:?} vs {numeric:?}");
    }

    #[test]
    fn dpo_prefere_o_chosen() {
        // Subir o log-prob do `chosen` (πc) baixa a loss; subir o do `rejected` sobe-a.
        let l = |pc: f64, pr: f64| {
            dpo_loss(&Var::new(Tensor::vector(vec![pc])), &Var::new(Tensor::vector(vec![pr])), 0.0, 0.0, 1.0)
                .value()
                .data[0]
        };
        assert!(l(1.0, 0.0) < l(0.0, 0.0)); // mais πc → menos loss
        assert!(l(0.0, 1.0) > l(0.0, 0.0)); // mais πr → mais loss
    }

    #[test]
    fn dpo_end_to_end_aumenta_a_preferencia() {
        // Pipeline completo: a política (logits treináveis) pontua chosen e rejected via
        // seq_logprob → dpo_loss → backward → passo. A margem (πc-πr) tem de SUBIR e a loss
        // descer — prova que afinar por preferências move de facto os pesos.
        use crate::optim::Sgd;
        let logits = Var::new(Tensor::matrix(2, 4, vec![0.0; 8]).unwrap()); // [seq=2, vocab=4]
        let (chosen, rejected) = ([0usize, 1], [2usize, 3]);
        // referência congelada = a política no início (logprobs iniciais, constantes).
        let ref_c = seq_logprob(&logits, &chosen).value().data[0];
        let ref_r = seq_logprob(&logits, &rejected).value().data[0];
        let beta = 0.5f64;
        let margin = |w: &Var| {
            seq_logprob(w, &chosen).value().data[0] - seq_logprob(w, &rejected).value().data[0]
        };
        let margin0 = margin(&logits);
        let loss0 = dpo_loss(&seq_logprob(&logits, &chosen), &seq_logprob(&logits, &rejected), ref_c, ref_r, beta)
            .value()
            .data[0];

        let opt = Sgd::new(vec![logits.clone()], 0.5);
        let mut last = loss0;
        for _ in 0..60 {
            opt.zero_grad();
            let pc = seq_logprob(&logits, &chosen);
            let pr = seq_logprob(&logits, &rejected);
            let loss = dpo_loss(&pc, &pr, ref_c, ref_r, beta);
            last = loss.value().data[0];
            backward(&loss);
            opt.step();
        }
        assert!(margin(&logits) > margin0, "preferência não subiu: {margin0} -> {}", margin(&logits));
        assert!(last < loss0, "loss DPO não desceu: {loss0} -> {last}");
    }

    #[test]
    fn seq_logprob_e_soma_dos_logs() {
        // seq_logprob = -(n · cross_entropy) = soma dos log p(target).
        let logits = Var::new(Tensor::matrix(2, 3, vec![0.0; 6]).unwrap());
        let targets = [0usize, 1usize];
        let lp = seq_logprob(&logits, &targets).value().data[0];
        // logits zero → softmax uniforme (1/3) → log(1/3) por token, soma = 2·ln(1/3).
        assert!((lp - 2.0 * (1.0f64 / 3.0).ln()).abs() < 1e-5);
    }

    #[test]
    fn gradcheck_gelu() {
        let x = Tensor::matrix(1, 3, vec![0.3, -1.2, 2.0]).unwrap();
        let w0 = vec![0.5, -0.4, 0.2, 0.9, -0.1, 0.7, 0.3, -0.6, 0.8]; // [3,3]
        let loss_of = |wd: &[f64]| -> f64 {
            let w = Var::new(Tensor::matrix(3, 3, wd.to_vec()).unwrap());
            sum(&gelu(&matmul(&Var::new(x.clone()), &w))).value().data[0]
        };
        let w = Var::new(Tensor::matrix(3, 3, w0.clone()).unwrap());
        let l = sum(&gelu(&matmul(&Var::new(x.clone()), &w)));
        backward(&l);
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2));
    }

    #[test]
    fn gradcheck_silu_e_mul() {
        // SiLU: loss = sum(silu(X@W)).
        let x = Tensor::matrix(1, 3, vec![0.3, -1.2, 2.0]).unwrap();
        let w0 = vec![0.5, -0.4, 0.2, 0.9, -0.1, 0.7, 0.3, -0.6, 0.8];
        let loss_silu = |wd: &[f64]| -> f64 {
            let w = Var::new(Tensor::matrix(3, 3, wd.to_vec()).unwrap());
            sum(&silu(&matmul(&Var::new(x.clone()), &w))).value().data[0]
        };
        let w = Var::new(Tensor::matrix(3, 3, w0.clone()).unwrap());
        backward(&sum(&silu(&matmul(&Var::new(x.clone()), &w))));
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_silu), 1e-2), "silu");

        // mul (gating do SwiGLU): loss = sum( (X@A) ⊙ silu(X@B) ), grad em A.
        let a0 = vec![0.2, -0.5, 0.7, 0.1, 0.4, -0.3]; // [3,2]
        let b0 = vec![0.6, 0.3, -0.2, 0.5, 0.8, -0.1]; // [3,2]
        let x2 = Tensor::matrix(1, 3, vec![0.5, -1.0, 1.5]).unwrap();
        let loss_a = |ad: &[f64]| -> f64 {
            let a = Var::new(Tensor::matrix(3, 2, ad.to_vec()).unwrap());
            let b = Var::new(Tensor::matrix(3, 2, b0.clone()).unwrap());
            let xv = Var::new(x2.clone());
            sum(&mul(&matmul(&xv, &a), &silu(&matmul(&xv, &b)))).value().data[0]
        };
        let a = Var::new(Tensor::matrix(3, 2, a0.clone()).unwrap());
        let b = Var::new(Tensor::matrix(3, 2, b0.clone()).unwrap());
        let xv = Var::new(x2.clone());
        backward(&sum(&mul(&matmul(&xv, &a), &silu(&matmul(&xv, &b)))));
        assert!(close(&a.grad().data, &numeric_grad(&a0, &loss_a), 1e-2), "mul/swiglu");
    }

    #[test]
    fn gradcheck_layernorm() {
        // loss = sum(layernorm(X@W, gamma, beta)) — verifica o gradiente em X@W,
        // gamma e beta, todos por gradient-checking numérico.
        let x = Tensor::matrix(2, 3, vec![0.5, -1.0, 2.0, 1.5, 0.2, -0.7]).unwrap();
        let g0 = vec![1.0, 0.8, 1.2]; // gamma [3]
        let b0 = vec![0.1, -0.2, 0.3]; // beta [3]
        let eps = 1e-5;

        // grad em gamma
        let loss_gamma = |gd: &[f64]| -> f64 {
            let gm = Var::new(Tensor { shape: vec![3], data: gd.to_vec() });
            let bt = Var::new(Tensor { shape: vec![3], data: b0.clone() });
            sum(&layernorm(&Var::new(x.clone()), &gm, &bt, eps)).value().data[0]
        };
        // grad em beta
        let loss_beta = |bd: &[f64]| -> f64 {
            let gm = Var::new(Tensor { shape: vec![3], data: g0.clone() });
            let bt = Var::new(Tensor { shape: vec![3], data: bd.to_vec() });
            sum(&layernorm(&Var::new(x.clone()), &gm, &bt, eps)).value().data[0]
        };
        // grad em X (entrada)
        let loss_x = |xd: &[f64]| -> f64 {
            let gm = Var::new(Tensor { shape: vec![3], data: g0.clone() });
            let bt = Var::new(Tensor { shape: vec![3], data: b0.clone() });
            let xin = Var::new(Tensor::matrix(2, 3, xd.to_vec()).unwrap());
            sum(&layernorm(&xin, &gm, &bt, eps)).value().data[0]
        };

        let gm = Var::new(Tensor { shape: vec![3], data: g0.clone() });
        let bt = Var::new(Tensor { shape: vec![3], data: b0.clone() });
        let xin = Var::new(x.clone());
        let l = sum(&layernorm(&xin, &gm, &bt, eps));
        backward(&l);
        assert!(close(&gm.grad().data, &numeric_grad(&g0, &loss_gamma), 1e-2), "dgamma");
        assert!(close(&bt.grad().data, &numeric_grad(&b0, &loss_beta), 1e-2), "dbeta");
        assert!(close(&xin.grad().data, &numeric_grad(&x.data, &loss_x), 1e-2), "dx");
    }

    #[test]
    fn gradcheck_rms_norm() {
        let x = Tensor::matrix(2, 3, vec![0.5, -1.0, 2.0, 1.5, 0.2, -0.7]).unwrap();
        let g0 = vec![1.0, 0.8, 1.2];
        let eps = 1e-5;
        let loss_gamma = |gd: &[f64]| {
            let gm = Var::new(Tensor { shape: vec![3], data: gd.to_vec() });
            sum(&rms_norm(&Var::new(x.clone()), &gm, eps)).value().data[0]
        };
        let loss_x = |xd: &[f64]| {
            let gm = Var::new(Tensor { shape: vec![3], data: g0.clone() });
            sum(&rms_norm(&Var::new(Tensor::matrix(2, 3, xd.to_vec()).unwrap()), &gm, eps)).value().data[0]
        };
        let gm = Var::new(Tensor { shape: vec![3], data: g0.clone() });
        let xin = Var::new(x.clone());
        backward(&sum(&rms_norm(&xin, &gm, eps)));
        assert!(close(&gm.grad().data, &numeric_grad(&g0, &loss_gamma), 1e-2), "dgamma");
        assert!(close(&xin.grad().data, &numeric_grad(&x.data, &loss_x), 1e-2), "dx");
    }

    #[test]
    fn rope_preserva_norma_e_gradcheck() {
        // Rotação → cada linha mantém a norma L2.
        let x = Tensor::matrix(3, 4, (0..12).map(|k| (k as f64) * 0.3 - 1.0).collect()).unwrap();
        let y = rope(&Var::new(x.clone()), 10000.0).value();
        for (xr, yr) in x.data.chunks_exact(4).zip(y.data.chunks_exact(4)) {
            let nx: f64 = xr.iter().map(|v| v * v).sum();
            let ny: f64 = yr.iter().map(|v| v * v).sum();
            assert!((nx - ny).abs() < 1e-9, "norma não preservada");
        }
        // gradient-check da entrada.
        let loss_x = |xd: &[f64]| sum(&rope(&Var::new(Tensor::matrix(3, 4, xd.to_vec()).unwrap()), 10000.0)).value().data[0];
        let xin = Var::new(x.clone());
        backward(&sum(&rope(&xin, 10000.0)));
        assert!(close(&xin.grad().data, &numeric_grad(&x.data, &loss_x), 1e-2), "dx");
    }

    #[test]
    fn layernorm_normaliza_cada_linha() {
        // Com gamma=1, beta=0, cada linha de saída tem média ~0 e variância ~1.
        let x = Tensor::matrix(2, 4, vec![1.0, 2.0, 3.0, 4.0, -5.0, 0.0, 5.0, 10.0]).unwrap();
        let gm = Var::new(Tensor { shape: vec![4], data: vec![1.0; 4] });
        let bt = Var::new(Tensor { shape: vec![4], data: vec![0.0; 4] });
        let y = layernorm(&Var::new(x), &gm, &bt, 1e-5).value();
        for row in y.data.chunks_exact(4) {
            let mean = row.iter().sum::<f64>() / 4.0;
            let var = row.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / 4.0;
            assert!(mean.abs() < 1e-4, "média {mean}");
            assert!((var - 1.0).abs() < 1e-3, "variância {var}");
        }
    }

    #[test]
    fn dropout_eval_e_identidade() {
        // Em inferência, dropout não altera nada (mesmo com p alto).
        let x = Var::new(Tensor::matrix(1, 4, vec![1.0, 2.0, 3.0, 4.0]).unwrap());
        let mut rng = Rng::new(1);
        let y = dropout(&x, 0.5, false, &mut rng);
        assert_eq!(y.value().data, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn dropout_train_mascara_escala_e_backward() {
        // Em treino: cada saída é 0 ou x·(1/(1-p)); e o gradiente de sum passa
        // exactamente pela máscara (d sum/dx = máscara).
        let n = 2000;
        let data = vec![1.0f64; n];
        let x = Var::new(Tensor::matrix(1, n, data).unwrap());
        let p = 0.3f64;
        let scale = 1.0 / (1.0 - p);
        let mut rng = Rng::new(42);
        let y = dropout(&x, p, true, &mut rng);
        // valores: ou 0 ou `scale`
        for &v in &y.value().data {
            assert!(v == 0.0 || (v - scale).abs() < 1e-6);
        }
        // preservação da média: E[saída] ≈ E[entrada] = 1.0
        let mean = y.value().data.iter().sum::<f64>() / n as f64;
        assert!((mean - 1.0).abs() < 0.05, "média {mean}");
        // backward: grad de cada x é a própria máscara (0 ou scale)
        let l = sum(&y);
        backward(&l);
        for (g, v) in x.grad().data.iter().zip(&y.value().data) {
            // onde sobreviveu, grad = scale e valor = scale; onde caiu, ambos 0
            assert!((g - v).abs() < 1e-6);
        }
    }

    #[test]
    fn gradcheck_softmax_rows() {
        // loss = mse(softmax_rows(X@W), T)
        let x = Tensor::matrix(2, 2, vec![0.5, -1.0, 1.0, 2.0]).unwrap();
        let t = Tensor::matrix(2, 2, vec![1.0, 0.0, 0.0, 1.0]).unwrap();
        let w0 = vec![0.2, -0.3, 0.5, 0.1];
        let loss_of = |wd: &[f64]| -> f64 {
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            mse(&softmax_rows(&matmul(&Var::new(x.clone()), &w)), &t).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let l = mse(&softmax_rows(&matmul(&Var::new(x.clone()), &w)), &t);
        backward(&l);
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2));
    }

    #[test]
    fn gradcheck_transpose_scale() {
        // loss = sum(scale(transpose(X@W), 2.0))
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let w0 = vec![0.1, 0.2, 0.3, 0.4];
        let loss_of = |wd: &[f64]| -> f64 {
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            sum(&scale(&transpose(&matmul(&Var::new(x.clone()), &w)), 2.0)).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let l = sum(&scale(&transpose(&matmul(&Var::new(x.clone()), &w)), 2.0));
        backward(&l);
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2));
    }

    #[test]
    fn gradcheck_slice_concat() {
        // loss = sum(gelu(concat_cols([slice(z,0,1), slice(z,1,2)]))) — z = X@W [2,3]
        let x = Tensor::matrix(2, 2, vec![0.5, -1.0, 1.0, 0.3]).unwrap();
        let w0 = vec![0.2, -0.1, 0.4, 0.5, 0.3, -0.2]; // [2,3]
        let build = |wd: &[f64]| -> Var {
            let z = matmul(&Var::new(x.clone()), &Var::new(Tensor::matrix(2, 3, wd.to_vec()).unwrap()));
            sum(&gelu(&concat_cols(&[slice_cols(&z, 0, 1), slice_cols(&z, 1, 2)])))
        };
        let loss_of = |wd: &[f64]| -> f64 { build(wd).value().data[0] };
        let w = Var::new(Tensor::matrix(2, 3, w0.clone()).unwrap());
        let z = matmul(&Var::new(x.clone()), &w);
        backward(&sum(&gelu(&concat_cols(&[slice_cols(&z, 0, 1), slice_cols(&z, 1, 2)]))));
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2));
    }

    #[test]
    fn gradcheck_slice_rows() {
        // loss = sum(gelu(slice_rows(z, 1, 2))) — z = X@W [3,2]; a linha 0 não recebe gradiente
        let x = Tensor::matrix(3, 2, vec![0.5, -1.0, 1.0, 0.3, -0.4, 0.8]).unwrap();
        let w0 = vec![0.2, -0.1, 0.4, 0.5]; // [2,2]
        let loss_of = |wd: &[f64]| -> f64 {
            let z = matmul(&Var::new(x.clone()), &Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap()));
            sum(&gelu(&slice_rows(&z, 1, 2))).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let xv = Var::new(x.clone());
        let z = matmul(&xv, &w);
        backward(&sum(&gelu(&slice_rows(&z, 1, 2))));
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2));
        assert_eq!(&xv.grad().data[0..2], &[0.0, 0.0], "a linha fora da fatia não tem gradiente");
    }

    #[test]
    fn gradcheck_embedding() {
        // loss(table) = sum(gelu(embedding(table, [0,2,0])))
        let idx = [0usize, 2, 0];
        let t0: Vec<f64> = (0..3 * 2).map(|i| 0.1 * i as f64 - 0.3).collect(); // [3,2]
        let loss_of = |td: &[f64]| -> f64 {
            let table = Var::new(Tensor::matrix(3, 2, td.to_vec()).unwrap());
            sum(&gelu(&embedding(&table, &idx))).value().data[0]
        };
        let table = Var::new(Tensor::matrix(3, 2, t0.clone()).unwrap());
        let l = sum(&gelu(&embedding(&table, &idx)));
        backward(&l);
        assert!(close(&table.grad().data, &numeric_grad(&t0, &loss_of), 1e-2));
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn attention_backward_gpu_grande_igual_ao_cpu() {
        // A partir do gpu_threshold(), ag::attention faz o BACKWARD no device (flash backward).
        // Aqui s=64,d=64 (s·s·d=2^18 ≥ limiar) → dispara o caminho GPU; os gradientes têm de bater
        // com o backward analítico (referência CPU), dentro da tolerância f32. Salta sem GPU/adapter.
        if linalg::gpu_device().is_none() {
            eprintln!("sem device GPU — teste saltado");
            return;
        }
        let (s, d) = (64usize, 64usize);
        let scale = 1.0 / (d as f64).sqrt();
        let mk = |seed: f64| {
            Tensor::matrix(s, d, (0..s * d).map(|i| ((i as f64 + seed) * 0.013).sin() * 0.2).collect()).unwrap()
        };
        let (q, k, v) = (Var::new(mk(1.0)), Var::new(mk(2.0)), Var::new(mk(3.0)));
        let out = attention(&q, &k, &v, scale, false);
        let l = sum(&out);
        backward(&l); // dO = 1 em toda a parte
        // referência CPU analítica (dO = 1).
        let (qv, kv, vv) = (q.value(), k.value(), v.value());
        let (mut dq, mut dk, mut dv) = (vec![0.0f64; s * d], vec![0.0f64; s * d], vec![0.0f64; s * d]);
        for i in 0..s {
            let mut p = vec![0.0f64; s];
            for (j, pj) in p.iter_mut().enumerate() {
                let dot: f64 = (0..d).map(|t| qv.data[i * d + t] * kv.data[j * d + t]).sum();
                *pj = dot * scale;
            }
            let mx = p.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let mut sm = 0.0;
            for pj in &mut p {
                *pj = (*pj - mx).exp();
                sm += *pj;
            }
            for pj in &mut p {
                *pj /= sm;
            }
            // dO = 1 ⇒ dP_ij = Σ_t v[j][t] e D_i = Σ_j p_ij·(Σ_t v[j][t]).
            let vsum: Vec<f64> = (0..s).map(|j| (0..d).map(|t| vv.data[j * d + t]).sum::<f64>()).collect();
            let di: f64 = (0..s).map(|j| p[j] * vsum[j]).sum();
            for j in 0..s {
                let ds = p[j] * (vsum[j] - di);
                for t in 0..d {
                    dv[j * d + t] += p[j];
                    dq[i * d + t] += ds * kv.data[j * d + t] * scale;
                    dk[j * d + t] += ds * qv.data[i * d + t] * scale;
                }
            }
        }
        let (gq, gk, gv) = (q.grad(), k.grad(), v.grad());
        // Tolerância MISTA (atol + rtol·|want|): um bound absoluto puro é fraco em termos relativos
        // para gradientes de magnitude pequena (Raschka). atol cobre o ruído f32; rtol amarra os
        // componentes maiores.
        let chk = |got: &Tensor, want: &[f64], name: &str| {
            for (x, w) in got.data.iter().zip(want) {
                let tol = 2e-3 + 2e-2 * w.abs();
                assert!((x - w).abs() < tol, "{name}: {x} vs {w} (tol {tol})");
            }
        };
        chk(&gq, &dq, "dQ");
        chk(&gk, &dk, "dK");
        chk(&gv, &dv, "dV");
    }

    #[cfg(feature = "gpu-resident")]
    #[test]
    fn attention_backward_gpu_causal_do_nao_trivial_igual_ao_cpu() {
        // O gap do Raschka: a equivalência GPU↔CPU f64 do backward da atenção ao nível do autograd só
        // estava coberta no caso NÃO-causal com dO=1. Aqui fechamos o caso difícil: CAUSAL com um dO
        // NÃO-trivial (a interação da máscara causal com dK/dV é onde se escondem bugs de índice).
        // s=64,d=64 (s·s·d=2^18 ≥ limiar) dispara o caminho GPU (flash backward); compara com o
        // backward analítico CPU f64 com a MESMA máscara e o MESMO dO. Salta sem device GPU.
        if linalg::gpu_device().is_none() {
            eprintln!("sem device GPU — teste saltado");
            return;
        }
        let (s, d) = (64usize, 64usize);
        let scale = 1.0 / (d as f64).sqrt();
        let mk = |seed: f64| {
            Tensor::matrix(s, d, (0..s * d).map(|i| ((i as f64 + seed) * 0.013).sin() * 0.2).collect()).unwrap()
        };
        // dO não-trivial: pesos por-elemento não-uniformes ⇒ loss = Σ (out ⊙ w) ⇒ dout = w.
        let w0: Vec<f64> = (0..s * d).map(|i| (i as f64 * 0.09).cos() * 0.5).collect();
        let (q, k, v) = (Var::new(mk(1.0)), Var::new(mk(2.0)), Var::new(mk(3.0)));
        let out = attention(&q, &k, &v, scale, true); // CAUSAL
        let l = sum(&mul(&out, &Var::new(Tensor { shape: vec![s, d], data: w0.clone() })));
        backward(&l);
        // referência CPU analítica: forward O (causal) + backward com dO = w0.
        let (qv, kv, vv) = (q.value(), k.value(), v.value());
        let mut o = vec![0.0f64; s * d];
        let (mut dq, mut dk, mut dv) = (vec![0.0f64; s * d], vec![0.0f64; s * d], vec![0.0f64; s * d]);
        for i in 0..s {
            let last = i + 1; // causal
            let mut p = vec![0.0f64; last];
            for (j, pj) in p.iter_mut().enumerate() {
                let dot: f64 = (0..d).map(|t| qv.data[i * d + t] * kv.data[j * d + t]).sum();
                *pj = dot * scale;
            }
            let mx = p.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let mut sm = 0.0;
            for pj in &mut p {
                *pj = (*pj - mx).exp();
                sm += *pj;
            }
            for pj in &mut p {
                *pj /= sm;
            }
            for t in 0..d {
                for (j, &pj) in p.iter().enumerate() {
                    o[i * d + t] += pj * vv.data[j * d + t];
                }
            }
            // dO = w0; D_i = Σ_t dO_it·O_it; dP_ij = Σ_t dO_it·v_jt; ds = p_j·(dP_ij − D_i).
            let di: f64 = (0..d).map(|t| w0[i * d + t] * o[i * d + t]).sum();
            for (j, &pj) in p.iter().enumerate() {
                let dpij: f64 = (0..d).map(|t| w0[i * d + t] * vv.data[j * d + t]).sum();
                let ds = pj * (dpij - di);
                for t in 0..d {
                    dv[j * d + t] += pj * w0[i * d + t];
                    dq[i * d + t] += scale * ds * kv.data[j * d + t];
                    dk[j * d + t] += scale * ds * qv.data[i * d + t];
                }
            }
        }
        let (gq, gk, gv) = (q.grad(), k.grad(), v.grad());
        // Tolerância mista atol+rtol (ver nota no teste não-causal): bound relativo amarra melhor os
        // componentes maiores do que um 2e-2 absoluto puro (Raschka).
        let chk = |got: &Tensor, want: &[f64], name: &str| {
            for (x, ww) in got.data.iter().zip(want) {
                let tol = 2e-3 + 2e-2 * ww.abs();
                assert!((x - ww).abs() < tol, "{name} causal/dO≠1: {x} vs {ww} (tol {tol})");
            }
        };
        chk(&gq, &dq, "dQ");
        chk(&gk, &dk, "dK");
        chk(&gv, &dv, "dV");
    }

    #[test]
    fn attention_masked_gradcheck() {
        // Máscara de padding AO NÍVEL AUTOGRAD (Hugunin): o backward dq/dk/dv com chaves mascaradas
        // == diferenças finitas do MESMO forward mascarado; e as chaves mascaradas recebem gradiente
        // EXACTAMENTE zero. Prova que `ag::attention_masked` é alcançável e correto no grafo.
        let (s, d) = (3usize, 2usize);
        let sc = 1.0 / (d as f64).sqrt();
        let mask = vec![true, false, true]; // a chave 1 é padding
        let k0: Vec<f64> = (0..s * d).map(|i| (i as f64 * 0.21).cos()).collect();
        let v0: Vec<f64> = (0..s * d).map(|i| i as f64 * 0.1 - 0.2).collect();
        let q0: Vec<f64> = (0..s * d).map(|i| (i as f64 * 0.13).sin()).collect();
        let mk = |data: Vec<f64>| Var::new(Tensor { shape: vec![s, d], data });
        let loss_q = |qd: &[f64]| -> f64 {
            sum(&attention_masked(&mk(qd.to_vec()), &mk(k0.clone()), &mk(v0.clone()), sc, false, mask.clone())).value().data[0]
        };
        let loss_k = |kd: &[f64]| -> f64 {
            sum(&attention_masked(&mk(q0.clone()), &mk(kd.to_vec()), &mk(v0.clone()), sc, false, mask.clone())).value().data[0]
        };
        let loss_v = |vd: &[f64]| -> f64 {
            sum(&attention_masked(&mk(q0.clone()), &mk(k0.clone()), &mk(vd.to_vec()), sc, false, mask.clone())).value().data[0]
        };
        let (q, k, v) = (mk(q0.clone()), mk(k0.clone()), mk(v0.clone()));
        backward(&sum(&attention_masked(&q, &k, &v, sc, false, mask.clone())));
        assert!(close(&q.grad().data, &numeric_grad(&q0, &loss_q), 1e-2), "dq masked");
        assert!(close(&k.grad().data, &numeric_grad(&k0, &loss_k), 1e-2), "dk masked");
        assert!(close(&v.grad().data, &numeric_grad(&v0, &loss_v), 1e-2), "dv masked");
        // chave 1 mascarada → gradiente EXACTAMENTE zero em dk e dv (não só dentro da tolerância).
        for t in 0..d {
            assert_eq!(k.grad().data[d + t], 0.0, "dk da chave mascarada deve ser 0");
            assert_eq!(v.grad().data[d + t], 0.0, "dv da chave mascarada deve ser 0");
        }
    }

    #[test]
    fn attention_igual_a_composicao_primitiva() {
        // NÃO-causal: ag::attention == matmul(softmax_rows(scale·(q@kᵀ)), v) em VALOR e em todos os
        // gradientes (dq, dk, dv), exacto no CPU f64 — valida o forward+backward da atenção fundida.
        let (s, d) = (4usize, 3usize);
        let sc = 1.0 / (d as f64).sqrt();
        let mk = |seed: f64| {
            Tensor { shape: vec![s, d], data: (0..s * d).map(|i| ((i as f64 + seed) * 0.17).sin()).collect() }
        };
        let (q0, k0, v0) = (mk(0.0), mk(1.0), mk(2.0));
        // fundido
        let (q, k, v) = (Var::new(q0.clone()), Var::new(k0.clone()), Var::new(v0.clone()));
        let of = attention(&q, &k, &v, sc, false);
        let val_f = of.value().data.clone();
        backward(&sum(&of));
        let (dq_f, dk_f, dv_f) = (q.grad().data, k.grad().data, v.grad().data);
        // composição primitiva
        let (q2, k2, v2) = (Var::new(q0), Var::new(k0), Var::new(v0));
        let scores = scale(&matmul(&q2, &transpose(&k2)), sc);
        let ou = matmul(&softmax_rows(&scores), &v2);
        backward(&sum(&ou));
        assert!(close(&val_f, &ou.value().data, 1e-10), "attention value");
        assert!(close(&dq_f, &q2.grad().data, 1e-9), "dq");
        assert!(close(&dk_f, &k2.grad().data, 1e-9), "dk");
        assert!(close(&dv_f, &v2.grad().data, 1e-9), "dv");
    }

    #[test]
    fn attention_causal_gradcheck() {
        // CAUSAL: gradiente analítico de dq/dk/dv == diferenças finitas (a máscara causal torna a
        // composição primitiva chata de montar, por isso validamos por finite-diff).
        let (s, d) = (3usize, 2usize);
        let sc = 1.0 / (d as f64).sqrt();
        let k0: Vec<f64> = (0..s * d).map(|i| (i as f64 * 0.21).cos()).collect();
        let v0: Vec<f64> = (0..s * d).map(|i| i as f64 * 0.1 - 0.2).collect();
        let q0: Vec<f64> = (0..s * d).map(|i| (i as f64 * 0.13).sin()).collect();
        let loss_q = |qd: &[f64]| -> f64 {
            let q = Var::new(Tensor { shape: vec![s, d], data: qd.to_vec() });
            let k = Var::new(Tensor { shape: vec![s, d], data: k0.clone() });
            let v = Var::new(Tensor { shape: vec![s, d], data: v0.clone() });
            sum(&attention(&q, &k, &v, sc, true)).value().data[0]
        };
        let loss_k = |kd: &[f64]| -> f64 {
            let q = Var::new(Tensor { shape: vec![s, d], data: q0.clone() });
            let k = Var::new(Tensor { shape: vec![s, d], data: kd.to_vec() });
            let v = Var::new(Tensor { shape: vec![s, d], data: v0.clone() });
            sum(&attention(&q, &k, &v, sc, true)).value().data[0]
        };
        let loss_v = |vd: &[f64]| -> f64 {
            let q = Var::new(Tensor { shape: vec![s, d], data: q0.clone() });
            let k = Var::new(Tensor { shape: vec![s, d], data: k0.clone() });
            let v = Var::new(Tensor { shape: vec![s, d], data: vd.to_vec() });
            sum(&attention(&q, &k, &v, sc, true)).value().data[0]
        };
        let q = Var::new(Tensor { shape: vec![s, d], data: q0.clone() });
        let k = Var::new(Tensor { shape: vec![s, d], data: k0.clone() });
        let v = Var::new(Tensor { shape: vec![s, d], data: v0.clone() });
        backward(&sum(&attention(&q, &k, &v, sc, true)));
        // dq, dk E dv (a interação da máscara causal com dk/dv é onde se escondem bugs de índice).
        assert!(close(&q.grad().data, &numeric_grad(&q0, &loss_q), 1e-2), "dq causal");
        assert!(close(&k.grad().data, &numeric_grad(&k0, &loss_k), 1e-2), "dk causal");
        assert!(close(&v.grad().data, &numeric_grad(&v0, &loss_v), 1e-2), "dv causal");
    }

    #[test]
    fn linear_fundido_igual_ao_unfused() {
        // ag::linear (forward fundido matmul+bias) == add(matmul(x,w), bias) em VALOR e em todos os
        // GRADIENTES (dx, dw, dbias), exacto no CPU f64. Valida o wiring do kernel fundido (AEP-20).
        let x = Tensor::matrix(3, 2, vec![0.5, -1.0, 1.0, 0.3, -0.7, 2.0]).unwrap();
        let w0 = vec![0.2, -0.1, 0.4, 0.5];
        let b0 = vec![0.1, -0.3];
        // fundido
        let xv = Var::new(x.clone());
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let b = Var::new(Tensor { shape: vec![2], data: b0.clone() });
        let outf = linear(&xv, &w, &b);
        let val_f = outf.value().data.clone();
        backward(&sum(&outf));
        let (gx_f, gw_f, gb_f) = (xv.grad().data, w.grad().data, b.grad().data);
        // não-fundido
        let xv2 = Var::new(x.clone());
        let w2 = Var::new(Tensor::matrix(2, 2, w0).unwrap());
        let b2 = Var::new(Tensor { shape: vec![2], data: b0 });
        let outu = add(&matmul(&xv2, &w2), &b2);
        backward(&sum(&outu));
        assert!(close(&val_f, &outu.value().data, 1e-12), "value");
        assert!(close(&gx_f, &xv2.grad().data, 1e-12), "dx");
        assert!(close(&gw_f, &w2.grad().data, 1e-12), "dw");
        assert!(close(&gb_f, &b2.grad().data, 1e-12), "dbias");
    }

    #[test]
    fn gradcheck_broadcast_bias_add() {
        // O caso canónico: bias-add via broadcast [N,D] + [D]. loss = sum( (X@W) + b ).
        // Verifica o gradiente de b (forma [D]) — tem de ser a SOMA das linhas do grad
        // a montante (a redução sobre o eixo difundido N).
        let x = Tensor::matrix(3, 2, vec![0.5, -1.0, 1.0, 0.3, -0.7, 2.0]).unwrap();
        let w0 = vec![0.2, -0.1, 0.4, 0.5]; // [2,2]
        let b0 = vec![0.1, -0.3]; // bias [2] (broadcast por linha)
        // grad em b
        let loss_b = |bd: &[f64]| -> f64 {
            let xv = Var::new(x.clone());
            let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
            let b = Var::new(Tensor { shape: vec![2], data: bd.to_vec() });
            sum(&add(&matmul(&xv, &w), &b)).value().data[0]
        };
        // grad em W (caminho mais longo, com broadcast no meio)
        let loss_w = |wd: &[f64]| -> f64 {
            let xv = Var::new(x.clone());
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            let b = Var::new(Tensor { shape: vec![2], data: b0.clone() });
            sum(&relu(&add(&matmul(&xv, &w), &b))).value().data[0]
        };
        let xv = Var::new(x.clone());
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let b = Var::new(Tensor { shape: vec![2], data: b0.clone() });
        backward(&sum(&add(&matmul(&xv, &w), &b)));
        assert_eq!(b.grad().shape, vec![2], "grad de b deve ter a forma original [2]");
        assert!(close(&b.grad().data, &numeric_grad(&b0, &loss_b), 1e-2), "db broadcast");

        // grad em W com broadcast dentro de um grafo mais longo (add bias → relu → sum).
        let w2 = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let b2 = Var::new(Tensor { shape: vec![2], data: b0.clone() });
        backward(&sum(&relu(&add(&matmul(&Var::new(x.clone()), &w2), &b2))));
        assert!(close(&w2.grad().data, &numeric_grad(&w0, &loss_w), 1e-2), "dW long graph");
    }

    #[test]
    fn gradcheck_broadcast_outer_mul() {
        // Broadcast estilo produto externo: [N,1] * [1,M] → [N,M]. loss = sum(a * b).
        // O grad de a (forma [N,1]) soma sobre o eixo M; o de b (forma [1,M]) soma sobre N.
        let a0 = vec![0.5, -1.0, 2.0]; // [3,1]
        let b0 = vec![0.3, -0.7, 1.5, 0.9]; // [1,4]
        let loss_a = |ad: &[f64]| -> f64 {
            let a = Var::new(Tensor { shape: vec![3, 1], data: ad.to_vec() });
            let b = Var::new(Tensor { shape: vec![1, 4], data: b0.clone() });
            sum(&mul(&a, &b)).value().data[0]
        };
        let loss_b = |bd: &[f64]| -> f64 {
            let a = Var::new(Tensor { shape: vec![3, 1], data: a0.clone() });
            let b = Var::new(Tensor { shape: vec![1, 4], data: bd.to_vec() });
            sum(&mul(&a, &b)).value().data[0]
        };
        let a = Var::new(Tensor { shape: vec![3, 1], data: a0.clone() });
        let b = Var::new(Tensor { shape: vec![1, 4], data: b0.clone() });
        backward(&sum(&mul(&a, &b)));
        assert_eq!(a.grad().shape, vec![3, 1], "grad de a → [3,1]");
        assert_eq!(b.grad().shape, vec![1, 4], "grad de b → [1,4]");
        assert!(close(&a.grad().data, &numeric_grad(&a0, &loss_a), 1e-2), "da outer");
        assert!(close(&b.grad().data, &numeric_grad(&b0, &loss_b), 1e-2), "db outer");
    }

    #[test]
    fn gradcheck_matmul_batched_com_broadcast() {
        // matmul n-d (AEP-0024): A [2,2,3] (lote) @ B [3,2] (difundido no lote) → [2,2,2].
        // Antes deste backward, rank>2 entrava em pânico ("autograd dA"). loss = sum(A @ B).
        // dB tem de somar-reduzir sobre o eixo de lote difundido.
        let a0: Vec<f64> = vec![0.5, -1.0, 2.0, 0.3, 1.1, -0.7, 0.9, 0.2, -0.4, 1.5, -0.6, 0.8];
        let b0: Vec<f64> = vec![0.3, -0.2, 0.1, 0.4, -0.5, 0.7];
        let loss_a = |ad: &[f64]| -> f64 {
            let a = Var::new(Tensor { shape: vec![2, 2, 3], data: ad.to_vec() });
            let b = Var::new(Tensor { shape: vec![3, 2], data: b0.clone() });
            sum(&matmul(&a, &b)).value().data[0]
        };
        let loss_b = |bd: &[f64]| -> f64 {
            let a = Var::new(Tensor { shape: vec![2, 2, 3], data: a0.clone() });
            let b = Var::new(Tensor { shape: vec![3, 2], data: bd.to_vec() });
            sum(&matmul(&a, &b)).value().data[0]
        };
        let a = Var::new(Tensor { shape: vec![2, 2, 3], data: a0.clone() });
        let b = Var::new(Tensor { shape: vec![3, 2], data: b0.clone() });
        backward(&sum(&matmul(&a, &b)));
        assert_eq!(a.grad().shape, vec![2, 2, 3], "grad de A → [2,2,3]");
        assert_eq!(b.grad().shape, vec![3, 2], "grad de B → [3,2] (reduzido sobre o lote)");
        assert!(close(&a.grad().data, &numeric_grad(&a0, &loss_a), 1e-2), "dA batched");
        assert!(close(&b.grad().data, &numeric_grad(&b0, &loss_b), 1e-2), "dB batched");
    }

    #[test]
    fn try_matmul_shape_incompativel_e_erro_nao_panico() {
        // A porta de entrada dos shapes do utilizador (.az): incompatível → Err E0562.
        let a = Var::new(Tensor { shape: vec![2, 3], data: vec![0.0; 6] });
        let b = Var::new(Tensor { shape: vec![2, 3], data: vec![0.0; 6] });
        assert!(try_matmul(&a, &b).is_err(), "inner dims 3 vs 2 → Err");
        let c = Var::new(Tensor { shape: vec![2], data: vec![0.0; 2] });
        assert!(try_matmul(&c, &b).is_err(), "rank 1 → Err");
        assert!(try_add(&Var::new(Tensor { shape: vec![2], data: vec![0.0; 2] }),
                        &Var::new(Tensor { shape: vec![3], data: vec![0.0; 3] })).is_err(),
                "add não-difundível → Err");
    }

    #[test]
    fn gradcheck_broadcast_sub_div() {
        // sub e div com broadcast [N,D] (op) [D], dentro de um grafo. loss = sum((x - b)/s).
        let x = Tensor::matrix(2, 3, vec![1.0, 2.0, 3.0, 0.5, -1.0, 4.0]).unwrap();
        let b0 = vec![0.1, 0.2, -0.3]; // [3]
        let s0 = vec![2.0, 0.5, 1.5]; // [3] (divisor, longe de zero)
        let loss_b = |bd: &[f64]| -> f64 {
            let xv = Var::new(x.clone());
            let b = Var::new(Tensor { shape: vec![3], data: bd.to_vec() });
            let s = Var::new(Tensor { shape: vec![3], data: s0.clone() });
            sum(&div(&sub(&xv, &b), &s)).value().data[0]
        };
        let loss_s = |sd: &[f64]| -> f64 {
            let xv = Var::new(x.clone());
            let b = Var::new(Tensor { shape: vec![3], data: b0.clone() });
            let s = Var::new(Tensor { shape: vec![3], data: sd.to_vec() });
            sum(&div(&sub(&xv, &b), &s)).value().data[0]
        };
        let xv = Var::new(x.clone());
        let b = Var::new(Tensor { shape: vec![3], data: b0.clone() });
        let s = Var::new(Tensor { shape: vec![3], data: s0.clone() });
        backward(&sum(&div(&sub(&xv, &b), &s)));
        assert_eq!(b.grad().shape, vec![3]);
        assert_eq!(s.grad().shape, vec![3]);
        assert!(close(&b.grad().data, &numeric_grad(&b0, &loss_b), 1e-2), "db sub/div");
        assert!(close(&s.grad().data, &numeric_grad(&s0, &loss_s), 1e-2), "ds div");
    }

    #[test]
    fn gradcheck_reshape() {
        // loss = sum(gelu(reshape(X@W, [3,2]))) — Z=X@W é [2,3]; reshape para [3,2].
        let x = Tensor::matrix(2, 2, vec![0.5, -1.0, 1.0, 0.3]).unwrap();
        let w0 = vec![0.2, -0.1, 0.4, 0.5, 0.3, -0.2]; // [2,3]
        let loss_of = |wd: &[f64]| -> f64 {
            let z = matmul(&Var::new(x.clone()), &Var::new(Tensor::matrix(2, 3, wd.to_vec()).unwrap()));
            sum(&gelu(&reshape(&z, vec![3, 2]))).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 3, w0.clone()).unwrap());
        let z = matmul(&Var::new(x.clone()), &w);
        let r = reshape(&z, vec![3, 2]);
        assert_eq!(r.value().shape, vec![3, 2]);
        backward(&sum(&gelu(&r)));
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2), "reshape backward");
    }

    #[test]
    fn gradcheck_permute() {
        // loss = sum(gelu(permute(Z, [2,0,1]))) — Z reshaped p/ [2,3,4]; permute reordena
        // os eixos. O backward tem de aplicar a permutação inversa.
        let n = 24usize;
        let x0: Vec<f64> = (0..n).map(|i| (i as f64) * 0.1 - 1.0).collect();
        let loss_of = |xd: &[f64]| -> f64 {
            let z = reshape(&Var::new(Tensor::vector(xd.to_vec())), vec![2, 3, 4]);
            sum(&gelu(&permute(&z, &[2, 0, 1]))).value().data[0]
        };
        let xv = Var::new(Tensor::vector(x0.clone()));
        let z = reshape(&xv, vec![2, 3, 4]);
        let p = permute(&z, &[2, 0, 1]);
        assert_eq!(p.value().shape, vec![4, 2, 3]);
        backward(&sum(&gelu(&p)));
        assert!(close(&xv.grad().data, &numeric_grad(&x0, &loss_of), 1e-2), "permute backward");
    }

    #[test]
    fn gradcheck_transpose_view() {
        // transpose como view 2-D dentro de um grafo: loss = sum(gelu(transpose(X@W))).
        let x = Tensor::matrix(2, 3, vec![0.5, -1.0, 2.0, 1.0, 0.3, -0.7]).unwrap();
        let w0 = vec![0.2, -0.1, 0.4, 0.5, 0.3, -0.2]; // [3,2]
        let loss_of = |wd: &[f64]| -> f64 {
            let z = matmul(&Var::new(x.clone()), &Var::new(Tensor::matrix(3, 2, wd.to_vec()).unwrap()));
            sum(&gelu(&transpose(&z))).value().data[0]
        };
        let w = Var::new(Tensor::matrix(3, 2, w0.clone()).unwrap());
        let z = matmul(&Var::new(x.clone()), &w);
        backward(&sum(&gelu(&transpose(&z))));
        assert!(close(&w.grad().data, &numeric_grad(&w0, &loss_of), 1e-2), "transpose view backward");
    }

    #[test]
    fn um_passo_de_descida_reduz_a_loss() {
        // treino mínimo: aprender W tal que X @ W ≈ T (uma iteração baixa a loss).
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let t = Tensor::matrix(2, 1, vec![1.0, 0.0]).unwrap();
        let w = Var::new(Tensor::matrix(2, 1, vec![0.1, -0.2]).unwrap());

        let loss0 = mse(&matmul(&Var::new(x.clone()), &w), &t).value().data[0];
        // backward + SGD manual
        let l = mse(&matmul(&Var::new(x.clone()), &w), &t);
        backward(&l);
        let g = w.grad();
        let lr = 0.01;
        let updated = linalg::add(&w.value(), &linalg::scale(&g, -lr)).unwrap();
        let loss1 = mse(&matmul(&Var::new(x.clone()), &Var::new(updated)), &t).value().data[0];
        assert!(loss1 < loss0, "loss não baixou: {loss0} -> {loss1}");
    }
}
