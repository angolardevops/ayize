//! Optimizers — dão o passo de atualização dos parâmetros a partir dos gradientes
//! calculados pelo `autograd`: `Sgd` (com momento e *weight decay* acoplado), `Adam` e AdamW
//! (o mesmo `Adam` com o *weight decay* desacoplado, o padrão para treinar Transformers).
//!
//! Padrão de uso por iteração:
//! `opt.zero_grad(); let loss = forward(...); autograd::backward(&loss); opt.step();`
//!
//! PORQUÊ o estado é exportável ([`Sgd::state`], [`Adam::state`]): um treino interrompido e
//! retomado tem de dar EXACTAMENTE os mesmos pesos que o treino sem interrupção (AEP-0045 §3).
//! Isso exige gravar tudo o que o passo seguinte lê: o contador de passos `t` e os momentos.
//! As chaves são estáveis (`t`, `m.<i>`, `v.<i>`, `buf.<i>`, com `i` pela ordem dos parâmetros),
//! e `load_state` valida tudo antes de escrever: ou repõe o estado inteiro, ou nada.

use std::cell::{Cell, RefCell};

use crate::autograd::Var;
use crate::linalg::Tensor;

fn ewise(a: &Tensor, b: &Tensor, f: impl Fn(f64, f64) -> f64) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().zip(&b.data).map(|(x, y)| f(*x, *y)).collect() }
}
fn map(a: &Tensor, f: impl Fn(f64) -> f64) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().map(|x| f(*x)).collect() }
}

fn numel_of(params: &[Var]) -> usize {
    params.iter().fold(0usize, |acc, p| acc.saturating_add(p.shape().iter().fold(1usize, |n, &d| n.saturating_mul(d))))
}

/// O estado de um optimizador: pares (chave, tensor) pela ordem estável das chaves.
pub type State = Vec<(String, Tensor)>;

fn step_tensor(t: u64) -> Tensor {
    Tensor { shape: vec![1], data: vec![t as f64] }
}

/// Lê o estado `got` contra o que se espera (`want`: chave e forma). Devolve os tensores pela
/// ordem de `want`, ou a lista de problemas (chave em falta, forma diferente, chave a mais,
/// `t` que não é um inteiro ≥ 0). Não escreve nada: quem chama só escreve se vier `Ok`.
fn read_state(got: &[(String, Tensor)], want: &[(String, Vec<usize>)]) -> Result<(u64, Vec<Tensor>), String> {
    let mut problems = Vec::new();
    let find = |k: &str| got.iter().find(|(n, _)| n == k).map(|(_, t)| t);
    let t = match find("t") {
        None => {
            problems.push("`t` is missing".to_string());
            0
        }
        Some(t) if t.data.len() == 1 && t.data[0].is_finite() && t.data[0] >= 0.0 && t.data[0].fract() == 0.0 => {
            t.data[0] as u64
        }
        Some(t) => {
            problems.push(format!("`t` is the step count, a tensor [1] with an integer >= 0, got {:?} {:?}", t.shape, t.data));
            0
        }
    };
    let mut out = Vec::new();
    for (k, shape) in want {
        match find(k) {
            None => problems.push(format!("`{k}` is missing")),
            Some(x) if &x.shape != shape => {
                problems.push(format!("`{k}` has shape {:?}, but the parameter has {:?}", x.shape, shape))
            }
            Some(x) => out.push(x.clone()),
        }
    }
    for (k, _) in got {
        if k != "t" && !want.iter().any(|(w, _)| w == k) {
            problems.push(format!("`{k}` is not part of this optimizer's state"));
        }
    }
    if problems.is_empty() {
        Ok((t, out))
    } else {
        let more = problems.len().saturating_sub(5);
        let mut msg = format!("nothing was changed: {}", problems[..problems.len().min(5)].join("; "));
        if more > 0 {
            msg.push_str(&format!("; and {more} more"));
        }
        Err(msg)
    }
}

/// Descida do gradiente estocástica, como o `torch.optim.SGD` sem *dampening* nem Nesterov:
/// `g ← ∇θ + λ·θ` (*weight decay* acoplado), `buf ← μ·buf + g`, `θ ← θ − lr·buf`. Sem momento
/// (`μ = 0`) é `θ ← θ − lr·g`.
///
/// O estado vive em `Cell`/`RefCell` para o `step` continuar a ser `&self`, como sempre foi.
pub struct Sgd {
    params: Vec<Var>,
    lr: Cell<f64>,
    momentum: f64,
    weight_decay: f64,
    buf: RefCell<Vec<Tensor>>,
    t: Cell<u64>,
}

impl Sgd {
    /// Nº total de elementos dos parâmetros — o trabalho de um `step` (a ponte usa-o para correr
    /// um `step` grande fora do escalonador). Saturado.
    pub fn numel(&self) -> usize {
        numel_of(&self.params)
    }

    pub fn new(params: Vec<Var>, lr: f64) -> Self {
        Self::with(params, lr, 0.0, 0.0)
    }

    /// Com momento `μ` e *weight decay* acoplado `λ`. A validação dos valores é de quem chama.
    pub fn with(params: Vec<Var>, lr: f64, momentum: f64, weight_decay: f64) -> Self {
        let buf = if momentum > 0.0 { params.iter().map(|p| Tensor::zeros(p.shape())).collect() } else { Vec::new() };
        Sgd { params, lr: Cell::new(lr), momentum, weight_decay, buf: RefCell::new(buf), t: Cell::new(0) }
    }

    pub fn zero_grad(&self) {
        for p in &self.params {
            p.zero_grad();
        }
    }

    pub fn lr(&self) -> f64 {
        self.lr.get()
    }
    pub fn set_lr(&self, lr: f64) {
        self.lr.set(lr)
    }
    pub fn steps(&self) -> u64 {
        self.t.get()
    }

    pub fn step(&self) {
        self.t.set(self.t.get() + 1);
        let (lr, mu, wd) = (self.lr.get(), self.momentum, self.weight_decay);
        let mut buf = self.buf.borrow_mut();
        for (i, p) in self.params.iter().enumerate() {
            let w = p.value();
            let mut g = p.grad();
            if wd != 0.0 {
                g = ewise(&g, &w, |g, w| g + wd * w);
            }
            if mu > 0.0 {
                buf[i] = ewise(&buf[i], &g, |b, g| mu * b + g);
                g = buf[i].clone();
            }
            p.set_value(ewise(&w, &g, |w, g| w - lr * g));
        }
    }

    fn want(&self) -> Vec<(String, Vec<usize>)> {
        if self.momentum > 0.0 {
            self.params.iter().enumerate().map(|(i, p)| (format!("buf.{i}"), p.shape())).collect()
        } else {
            Vec::new()
        }
    }

    /// `t` e, com momento, `buf.<i>`.
    pub fn state(&self) -> State {
        let mut s = vec![("t".to_string(), step_tensor(self.t.get()))];
        for (i, b) in self.buf.borrow().iter().enumerate() {
            s.push((format!("buf.{i}"), b.clone()));
        }
        s
    }

    /// Repõe um estado de [`Sgd::state`]. Valida tudo antes de escrever.
    pub fn load_state(&self, s: &[(String, Tensor)]) -> Result<(), String> {
        let (t, bufs) = read_state(s, &self.want())?;
        self.t.set(t);
        *self.buf.borrow_mut() = bufs;
        Ok(())
    }
}

/// Adam (Kingma e Ba, 2015): momentos de 1ª e 2ª ordem com correção de viés. Com
/// `decoupled = true` é o AdamW (Loshchilov e Hutter, 2019): `θ ← θ − lr·(m̂/(√v̂+ε) + λ·θ)`,
/// o *weight decay* fora dos momentos. Com `λ = 0` os dois dão os mesmos números.
pub struct Adam {
    params: Vec<Var>,
    lr: f64,
    beta1: f64,
    beta2: f64,
    eps: f64,
    weight_decay: f64,
    m: Vec<Tensor>,
    v: Vec<Tensor>,
    t: u64,
}

impl Adam {
    /// Nº total de elementos dos parâmetros — o trabalho de um `step` (a ponte usa-o para correr
    /// um `step` grande fora do escalonador). Saturado.
    pub fn numel(&self) -> usize {
        numel_of(&self.params)
    }

    pub fn new(params: Vec<Var>, lr: f64) -> Self {
        Self::with(params, lr, (0.9, 0.999), 1e-8, 0.0)
    }

    /// O AdamW: `weight_decay` é o `λ` desacoplado (0 dá o Adam). A validação é de quem chama.
    pub fn with(params: Vec<Var>, lr: f64, betas: (f64, f64), eps: f64, weight_decay: f64) -> Self {
        let m = params.iter().map(|p| Tensor::zeros(p.shape())).collect();
        let v = params.iter().map(|p| Tensor::zeros(p.shape())).collect();
        Adam { params, lr, beta1: betas.0, beta2: betas.1, eps, weight_decay, m, v, t: 0 }
    }

    pub fn zero_grad(&self) {
        for p in &self.params {
            p.zero_grad();
        }
    }

    pub fn lr(&self) -> f64 {
        self.lr
    }
    pub fn set_lr(&mut self, lr: f64) {
        self.lr = lr
    }
    pub fn steps(&self) -> u64 {
        self.t
    }

    pub fn step(&mut self) {
        self.t += 1;
        let (b1, b2, lr, eps, wd) = (self.beta1, self.beta2, self.lr, self.eps, self.weight_decay);
        let t = i32::try_from(self.t).unwrap_or(i32::MAX);
        let bc1 = 1.0 - b1.powi(t); // correção de viés
        let bc2 = 1.0 - b2.powi(t);
        for i in 0..self.params.len() {
            let g = self.params[i].grad();
            // m = b1·m + (1−b1)·g ;  v = b2·v + (1−b2)·g²
            self.m[i] = ewise(&self.m[i], &g, |m, g| b1 * m + (1.0 - b1) * g);
            self.v[i] = ewise(&self.v[i], &g, |v, g| b2 * v + (1.0 - b2) * g * g);
            let mhat = map(&self.m[i], |m| m / bc1);
            let vhat = map(&self.v[i], |v| v / bc2);
            let step = ewise(&mhat, &vhat, |m, v| lr * m / (v.sqrt() + eps));
            let mut w = self.params[i].value();
            if wd != 0.0 {
                // desacoplado: encolhe o peso ANTES do passo de Adam, como o torch.optim.AdamW
                w = map(&w, |w| w * (1.0 - lr * wd));
            }
            self.params[i].set_value(ewise(&w, &step, |w, s| w - s));
        }
    }

    fn want(&self) -> Vec<(String, Vec<usize>)> {
        let mut w = Vec::new();
        for (i, p) in self.params.iter().enumerate() {
            w.push((format!("m.{i}"), p.shape()));
        }
        for (i, p) in self.params.iter().enumerate() {
            w.push((format!("v.{i}"), p.shape()));
        }
        w
    }

    /// `t`, depois `m.<i>` e `v.<i>`.
    pub fn state(&self) -> State {
        let mut s = vec![("t".to_string(), step_tensor(self.t))];
        for (i, m) in self.m.iter().enumerate() {
            s.push((format!("m.{i}"), m.clone()));
        }
        for (i, v) in self.v.iter().enumerate() {
            s.push((format!("v.{i}"), v.clone()));
        }
        s
    }

    /// Repõe um estado de [`Adam::state`]. Valida tudo antes de escrever.
    pub fn load_state(&mut self, s: &[(String, Tensor)]) -> Result<(), String> {
        let (t, mut xs) = read_state(s, &self.want())?;
        let n = self.params.len();
        self.v = xs.split_off(n);
        self.m = xs;
        self.t = t;
        Ok(())
    }
}

/// O que correu mal num `clip_grad_norm`.
#[derive(Debug, PartialEq)]
pub enum ClipError {
    /// A norma não é finita (um NaN ou um infinito num gradiente): nada foi alterado.
    NotFinite(f64),
}

/// Corta os gradientes pela norma L2 de todos juntos (AEP-0045 §4). Se a norma passar de
/// `max_norm`, escala cada gradiente por `max_norm / norma`. Devolve a norma ANTES do corte.
///
/// PORQUÊ um erro e não NaN: com um gradiente não finito, escalar espalhava o NaN pelos pesos no
/// passo seguinte, e o treino divergia em silêncio. Aqui os gradientes ficam intactos e quem chama
/// decide (saltar o passo). Um `Var` repetido na lista conta e é escalado uma vez só; um
/// parâmetro sem gradiente conta como zero.
pub fn clip_grad_norm(params: &[Var], max_norm: f64) -> Result<f64, ClipError> {
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<&Var> = params.iter().filter(|p| seen.insert(p.id())).collect();
    let grads: Vec<Tensor> = unique.iter().map(|p| p.grad()).collect();
    let sq: f64 = grads.iter().flat_map(|g| g.data.iter()).map(|x| x * x).sum();
    let norm = sq.sqrt();
    if !norm.is_finite() {
        return Err(ClipError::NotFinite(norm));
    }
    if norm > max_norm {
        let scale = max_norm / norm;
        for (p, g) in unique.iter().zip(grads) {
            p.set_grad(map(&g, |x| x * scale));
        }
    }
    Ok(norm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autograd::{self as ag};

    // Treina W para X @ W ≈ T e devolve (loss_inicial, loss_final).
    fn treina<O: FnMut(&Var)>(mut step_fn: O, iters: usize) -> (f64, f64) {
        let x = Tensor::matrix(4, 2, vec![1.0, 1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 4.0]).unwrap();
        let t = Tensor::matrix(4, 1, vec![3.0, 5.0, 7.0, 9.0]).unwrap(); // y = 2x+1
        let w = Var::new(Tensor::matrix(2, 1, vec![0.0, 0.0]).unwrap());
        let mut first = 0.0;
        let mut last = 0.0;
        for k in 0..iters {
            w.zero_grad();
            let loss = ag::mse(&ag::matmul(&Var::new(x.clone()), &w), &t);
            last = loss.value().data[0];
            if k == 0 {
                first = last;
            }
            ag::backward(&loss);
            step_fn(&w);
        }
        (first, last)
    }

    #[test]
    fn sgd_baixa_a_loss() {
        let (first, last) = treina(|w| Sgd::new(vec![w.clone()], 0.02).step(), 100);
        assert!(last < first * 0.01, "SGD: {first} -> {last}");
    }

    #[test]
    fn adam_converge() {
        // um Adam persistente (mantém os momentos) ao longo das iterações.
        let x = Tensor::matrix(4, 2, vec![1.0, 1.0, 1.0, 2.0, 1.0, 3.0, 1.0, 4.0]).unwrap();
        let t = Tensor::matrix(4, 1, vec![3.0, 5.0, 7.0, 9.0]).unwrap();
        let w = Var::new(Tensor::matrix(2, 1, vec![0.0, 0.0]).unwrap());
        let mut opt = Adam::new(vec![w.clone()], 0.1);
        let mut first = 0.0;
        let mut last = 0.0;
        for k in 0..300 {
            opt.zero_grad();
            let loss = ag::mse(&ag::matmul(&Var::new(x.clone()), &w), &t);
            last = loss.value().data[0];
            if k == 0 {
                first = last;
            }
            ag::backward(&loss);
            opt.step();
        }
        assert!(last < 0.01 && last < first, "Adam: {first} -> {last}");
        // W aprendido ≈ [1, 2]
        let wf = w.value().data;
        assert!((wf[0] - 1.0).abs() < 0.2 && (wf[1] - 2.0).abs() < 0.2, "W = {wf:?}");
    }

    // ── AEP-0045 F2 ─────────────────────────────────────────────────────────────────────────

    const W0: [f64; 4] = [0.5, -1.0, 2.0, 0.25];
    const C: [f64; 4] = [1.0, 0.5, -0.5, 0.0];

    fn param() -> Var {
        Var::new(Tensor::matrix(2, 2, W0.to_vec()).unwrap())
    }
    /// O gradiente de ‖w − c‖²: fixo pela fórmula, para comparar só o optimizador.
    fn set_grad(w: &Var) {
        let g = w.value().data.iter().zip(C).map(|(x, c)| 2.0 * (x - c)).collect();
        w.set_grad(Tensor::matrix(2, 2, g).unwrap());
    }
    fn perto(got: &[f64], want: &[f64]) {
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-12, "{got:?} != {want:?}");
        }
    }

    // As referências vêm de tools/ref/optim_ref.py: o algoritmo do torch.optim.AdamW e do
    // torch.optim.SGD (o caminho de um tensor, com a mesma ordem das operações), transcrito em
    // Python. Não é o PyTorch a correr: é o algoritmo dele, linha por linha.
    #[test]
    fn adamw_bate_com_a_referencia_do_pytorch_em_3_passos() {
        let w = param();
        let mut opt = Adam::with(vec![w.clone()], 0.1, (0.9, 0.999), 1e-8, 0.01);
        for _ in 0..3 {
            set_grad(&w);
            opt.step();
        }
        perto(&w.value().data, &[0.7933786616355298, -0.6982170927380783, 1.694790963604646, -0.03056596125894135]);
        assert_eq!(opt.steps(), 3);
    }

    #[test]
    fn adam_bate_com_a_referencia_e_e_o_adamw_sem_decay() {
        let (a, b) = (param(), param());
        let mut adam = Adam::new(vec![a.clone()], 0.1);
        let mut adamw0 = Adam::with(vec![b.clone()], 0.1, (0.9, 0.999), 1e-8, 0.0);
        for _ in 0..3 {
            set_grad(&a);
            adam.step();
            set_grad(&b);
            adamw0.step();
        }
        perto(&a.value().data, &[0.7951287474397004, -0.7009028705180997, 1.700473933862959, -0.030208325105797768]);
        assert_eq!(a.value().data, b.value().data);
    }

    #[test]
    fn sgd_com_momento_bate_com_a_referencia_do_pytorch() {
        let w = param();
        let opt = Sgd::with(vec![w.clone()], 0.1, 0.9, 0.01);
        for _ in 0..3 {
            set_grad(&w);
            opt.step();
        }
        perto(&w.value().data, &[0.9662172995, 0.41036590100000003, -0.35217170200000025, 0.01454854975]);
    }

    /// Treina 6 passos de seguida, e 3 + gravar + carregar noutro optimizador + 3: os pesos
    /// têm de ser os mesmos bit a bit.
    fn retoma<O>(make: impl Fn(&Var) -> O, step: impl Fn(&mut O), save: impl Fn(&O) -> State, load: impl Fn(&mut O, &State)) {
        let w = param();
        let mut o = make(&w);
        for _ in 0..6 {
            set_grad(&w);
            step(&mut o);
        }
        let w2 = param();
        let mut o2 = make(&w2);
        for _ in 0..3 {
            set_grad(&w2);
            step(&mut o2);
        }
        let (valor, estado) = (w2.value(), save(&o2));
        let w3 = Var::new(valor);
        let mut o3 = make(&w3);
        load(&mut o3, &estado);
        for _ in 0..3 {
            set_grad(&w3);
            step(&mut o3);
        }
        assert_eq!(w.value().data, w3.value().data, "a retoma mudou os pesos");
    }

    #[test]
    fn retoma_a_meio_e_bit_identica() {
        retoma(
            |w| Adam::with(vec![w.clone()], 0.1, (0.9, 0.999), 1e-8, 0.01),
            |o| o.step(),
            |o| o.state(),
            |o, s| o.load_state(s).unwrap(),
        );
        retoma(|w| Sgd::with(vec![w.clone()], 0.1, 0.9, 0.01), |o| o.step(), |o| o.state(), |o, s| o.load_state(s).unwrap());
    }

    #[test]
    fn estado_com_chaves_estaveis_e_load_valida_antes_de_escrever() {
        let (a, b) = (param(), Var::new(Tensor::matrix(1, 3, vec![0.0; 3]).unwrap()));
        let mut opt = Adam::new(vec![a.clone(), b.clone()], 0.1);
        let keys: Vec<String> = opt.state().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["t", "m.0", "m.1", "v.0", "v.1"]);
        set_grad(&a);
        opt.step();
        let antes = opt.state();
        // uma forma errada em `v.1` e uma chave a mais: nada muda
        let mut mau = antes.clone();
        mau[4].1 = Tensor::matrix(1, 2, vec![0.0; 2]).unwrap();
        mau.push(("buf.0".into(), Tensor::zeros(vec![2, 2])));
        let e = opt.load_state(&mau).unwrap_err();
        assert!(e.contains("`v.1` has shape [1, 2]") && e.contains("`buf.0` is not part"), "{e}");
        assert_eq!(opt.state(), antes);
        let sem_t: State = antes[1..].to_vec();
        assert!(opt.load_state(&sem_t).unwrap_err().contains("`t` is missing"));
        // SGD sem momento: só `t`
        let s = Sgd::new(vec![a], 0.1);
        assert_eq!(s.state().len(), 1);
    }

    #[test]
    fn clip_grad_norm_escala_e_devolve_a_norma_de_antes() {
        let a = Var::new(Tensor::matrix(1, 2, vec![0.0, 0.0]).unwrap());
        let b = Var::new(Tensor::matrix(1, 1, vec![0.0]).unwrap());
        let sem_grad = Var::new(Tensor::matrix(1, 1, vec![0.0]).unwrap());
        a.set_grad(Tensor::matrix(1, 2, vec![3.0, 0.0]).unwrap());
        b.set_grad(Tensor::matrix(1, 1, vec![4.0]).unwrap());
        // `a` repetido conta uma vez; `sem_grad` conta como zero
        let n = clip_grad_norm(&[a.clone(), b.clone(), a.clone(), sem_grad], 1.0).unwrap();
        assert_eq!(n, 5.0);
        perto(&a.grad().data, &[0.6, 0.0]);
        perto(&b.grad().data, &[0.8]);
        // abaixo do limite não mexe
        assert_eq!(clip_grad_norm(&[a.clone(), b.clone()], 10.0).unwrap(), 1.0);
        perto(&a.grad().data, &[0.6, 0.0]);
    }

    #[test]
    fn clip_grad_norm_nao_finito_e_erro_e_nao_mexe() {
        let a = Var::new(Tensor::matrix(1, 2, vec![0.0, 0.0]).unwrap());
        a.set_grad(Tensor::matrix(1, 2, vec![f64::NAN, 1.0]).unwrap());
        assert!(matches!(clip_grad_norm(std::slice::from_ref(&a), 1.0), Err(ClipError::NotFinite(_))));
        let g = a.grad().data;
        assert!(g[0].is_nan() && g[1] == 1.0);
    }
}
