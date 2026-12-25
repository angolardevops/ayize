//! Camadas neuronais **treináveis** sobre o `autograd` — a ponte entre os
//! gradientes e um modelo real. Uma `Linear` tem parâmetros `Var` (autograd); um
//! `Mlp` empilha-as com ReLU. `params()` dá a lista de `Var` ao `optim`.
//!
//! É o passo direto para o nanoGPT: empilhar blocos treináveis e otimizá-los.

use crate::autograd::{self as ag, Var};
use crate::linalg::Tensor;
use crate::random::Rng;

/// Camada densa treinável: `forward(x) = x @ w + b`. `w`: `[in, out]`, `b`: `[out]`.
pub struct Linear {
    pub w: Var,
    pub b: Var,
}

impl Linear {
    /// Inicialização tipo Xavier/uniforme em `±1/sqrt(in)` (seed reprodutível).
    pub fn new(in_dim: usize, out_dim: usize, rng: &mut Rng) -> Self {
        let k = 1.0 / (in_dim as f64).sqrt();
        let w: Vec<f64> = (0..in_dim * out_dim).map(|_| rng.uniform(-k, k)).collect();
        Linear {
            w: Var::new(Tensor::matrix(in_dim, out_dim, w).expect("linear w")),
            b: Var::new(Tensor::zeros(vec![out_dim])),
        }
    }

    pub fn forward(&self, x: &Var) -> Var {
        // Camada densa FUNDIDA (AEP-20): `x@w + b` num só passo — na GPU usa o kernel
        // `matmul_bias_act` (act=none) num único launch; no CPU é a mesma matemática que
        // `add_bias(matmul(x, w), b)` (validado idêntico em valor e gradientes). Fc1/fc2/head do GPT
        // passam a fundir matmul+bias.
        ag::linear(x, &self.w, &self.b)
    }

    pub fn params(&self) -> Vec<Var> {
        vec![self.w.clone(), self.b.clone()]
    }

    /// Pesos nomeados (`prefix.w`, `prefix.b`) — para gravar em safetensors.
    pub fn state(&self, prefix: &str) -> Vec<(String, crate::linalg::Tensor)> {
        vec![(format!("{prefix}.w"), self.w.value()), (format!("{prefix}.b"), self.b.value())]
    }

    /// Carrega os pesos a partir de um *state dict* (do `checkpoint::load_state`).
    pub fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>, prefix: &str) {
        if let Some(w) = map.get(&format!("{prefix}.w")) {
            self.w.set_value(w.clone());
        }
        if let Some(b) = map.get(&format!("{prefix}.b")) {
            self.b.set_value(b.clone());
        }
    }
}

/// **LoRA** (Low-Rank Adaptation, PEFT — Parte 16): adapta uma `Linear` **congelada**
/// com `ΔW = scaling · (A · B)`, onde `A` é `[in, r]` e `B` é `[r, out]` com `r` pequeno.
/// Só `A`/`B` são treináveis (a base não entra em `params()` → fica congelada), por isso
/// afina-se um modelo grande com uma fração ínfima dos parâmetros. `B` arranca a zero →
/// `ΔW` inicial nulo (init padrão do LoRA: o modelo começa idêntico à base).
pub struct LoraLinear {
    pub base: Linear,
    pub a: Var, // [in, r]
    pub b: Var, // [r, out]
    pub scaling: f64,
}

impl LoraLinear {
    pub fn new(base: Linear, in_dim: usize, out_dim: usize, rank: usize, alpha: f64, rng: &mut Rng) -> Self {
        let k = 1.0 / (in_dim as f64).sqrt();
        let a: Vec<f64> = (0..in_dim * rank).map(|_| rng.uniform(-k, k)).collect();
        LoraLinear {
            base,
            a: Var::new(Tensor::matrix(in_dim, rank, a).expect("lora a")),
            b: Var::new(Tensor::zeros(vec![rank, out_dim])),
            scaling: alpha / rank as f64,
        }
    }

    pub fn forward(&self, x: &Var) -> Var {
        let base = self.base.forward(x);
        // ΔY = scaling · ((x · A) · B) — o "atalho" de baixa dimensão.
        let lora = ag::matmul(&ag::matmul(x, &self.a), &self.b);
        ag::add(&base, &ag::scale(&lora, self.scaling))
    }

    /// **Só os adaptadores** são treináveis (a base fica congelada).
    pub fn params(&self) -> Vec<Var> {
        vec![self.a.clone(), self.b.clone()]
    }

    /// Nº de parâmetros treináveis (A + B) — tipicamente << base.
    pub fn trainable(&self) -> usize {
        self.a.value().data.len() + self.b.value().data.len()
    }
}

/// Adaptador LoRA **sem dono da base** (só `A`/`B`): para envolver `Linear` já
/// existentes (ex.: as do `Gpt`) sem as mover. `delta(x) = scaling · ((x·A)·B)` soma-se
/// à saída da base; `params()` dá só `A`/`B` (a base fica congelada por fora).
pub struct LoraAdapter {
    pub a: Var, // [in, r]
    pub b: Var, // [r, out]
    pub scaling: f64,
}

impl LoraAdapter {
    pub fn new(in_dim: usize, out_dim: usize, rank: usize, alpha: f64, rng: &mut Rng) -> Self {
        let k = 1.0 / (in_dim as f64).sqrt();
        let a: Vec<f64> = (0..in_dim * rank).map(|_| rng.uniform(-k, k)).collect();
        LoraAdapter {
            a: Var::new(Tensor::matrix(in_dim, rank, a).expect("lora a")),
            b: Var::new(Tensor::zeros(vec![rank, out_dim])), // B=0 → ΔW inicial = 0
            scaling: alpha / rank as f64,
        }
    }
    pub fn delta(&self, x: &Var) -> Var {
        ag::scale(&ag::matmul(&ag::matmul(x, &self.a), &self.b), self.scaling)
    }
    /// [`LoraAdapter::delta`] com *dropout* `p` na entrada, só em treino (Hu et al. 2021): a base
    /// vê o `x` inteiro, o adaptador vê-o com elementos a zero e os outros escalados por `1/(1-p)`.
    pub fn delta_train(&self, x: &Var, p: f64, training: bool, rng: &mut Rng) -> Var {
        self.delta(&ag::dropout(x, p, training, rng))
    }
    pub fn params(&self) -> Vec<Var> {
        vec![self.a.clone(), self.b.clone()]
    }
}

/// **LayerNorm** treinável sobre `d` features: `gamma` (escala, init 1) e `beta`
/// (desvio, init 0), ambos `[d]`. Normaliza cada linha e aplica `gamma·x̂ + beta`.
/// É o que estabiliza transformers profundos (pre-norm: normalizar antes de cada
/// sub-camada). Sem isto, gradientes explodem/desvanecem com a profundidade.
pub struct LayerNorm {
    pub gamma: Var,
    pub beta: Var,
    pub eps: f64,
}

impl LayerNorm {
    pub fn new(d: usize) -> Self {
        LayerNorm {
            gamma: Var::new(Tensor { shape: vec![d], data: vec![1.0; d] }),
            beta: Var::new(Tensor::zeros(vec![d])),
            eps: 1e-5,
        }
    }

    pub fn forward(&self, x: &Var) -> Var {
        ag::layernorm(x, &self.gamma, &self.beta, self.eps)
    }

    pub fn params(&self) -> Vec<Var> {
        vec![self.gamma.clone(), self.beta.clone()]
    }

    pub fn state(&self, prefix: &str) -> Vec<(String, crate::linalg::Tensor)> {
        vec![
            (format!("{prefix}.gamma"), self.gamma.value()),
            (format!("{prefix}.beta"), self.beta.value()),
        ]
    }

    pub fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>, prefix: &str) {
        if let Some(g) = map.get(&format!("{prefix}.gamma")) {
            self.gamma.set_value(g.clone());
        }
        if let Some(b) = map.get(&format!("{prefix}.beta")) {
            self.beta.set_value(b.clone());
        }
    }
}

/// **RMSNorm** treinável (Llama/Mistral): normaliza cada linha pela raiz-quadrática-
/// média (sem subtrair a média, ao contrário do LayerNorm) e escala por `gamma` `[d]`
/// (init 1). Mais barato que o LayerNorm e o standard das arquiteturas modernas.
pub struct RmsNorm {
    pub gamma: Var,
    pub eps: f64,
}

impl RmsNorm {
    pub fn new(d: usize) -> Self {
        RmsNorm { gamma: Var::new(Tensor { shape: vec![d], data: vec![1.0; d] }), eps: 1e-5 }
    }
    pub fn forward(&self, x: &Var) -> Var {
        ag::rms_norm(x, &self.gamma, self.eps)
    }
    pub fn params(&self) -> Vec<Var> {
        vec![self.gamma.clone()]
    }
    pub fn state(&self, prefix: &str) -> Vec<(String, crate::linalg::Tensor)> {
        vec![(format!("{prefix}.gamma"), self.gamma.value())]
    }
    pub fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>, prefix: &str) {
        if let Some(g) = map.get(&format!("{prefix}.gamma")) {
            self.gamma.set_value(g.clone());
        }
    }
}

/// Tabela de embeddings treinável `[vocab, d]`: `forward(indices) -> [n, d]`.
pub struct Embedding {
    pub table: Var,
}

impl Embedding {
    pub fn new(vocab: usize, d: usize, rng: &mut Rng) -> Self {
        let data: Vec<f64> = (0..vocab * d).map(|_| rng.uniform(-0.1, 0.1)).collect();
        Embedding { table: Var::new(Tensor::matrix(vocab, d, data).expect("embedding table")) }
    }
    pub fn forward(&self, indices: &[usize]) -> Var {
        ag::embedding(&self.table, indices)
    }
    pub fn params(&self) -> Vec<Var> {
        vec![self.table.clone()]
    }

    pub fn state(&self, prefix: &str) -> Vec<(String, crate::linalg::Tensor)> {
        vec![(format!("{prefix}.table"), self.table.value())]
    }

    pub fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>, prefix: &str) {
        if let Some(t) = map.get(&format!("{prefix}.table")) {
            self.table.set_value(t.clone());
        }
    }
}

/// Auto-atenção **causal** (single-head): `softmax(mask(q @ kᵀ / √d)) @ v`.
/// A máscara causal põe `-∞` acima da diagonal — cada posição só "vê" o passado
/// (o que torna um modelo autoregressivo, à GPT). `q,k,v`: `[s, d]` → `[s, d]`.
///
/// Usa a op de atenção FUNDIDA (`ag::attention`, AEP-20): na GPU corre o kernel **flash**
/// (sem materializar a matriz S×S de scores) e o backward é o gradiente analítico; no CPU é a
/// mesma matemática que a composição `softmax(mask(q@kᵀ·scale))@v`. Substitui o antigo trio
/// matmul→softmax→matmul + máscara explícita — menos memória e menos operações no grafo.
pub fn causal_attention(q: &Var, k: &Var, v: &Var) -> Var {
    let d = q.value().shape[1];
    ag::attention(q, k, v, 1.0 / (d as f64).sqrt(), true)
}

/// Atenção causal **multi-head**: divide a dimensão `d` em `heads` cabeças de
/// tamanho `d/heads`, aplica atenção causal a cada uma, e concatena. Cada cabeça
/// aprende um padrão de atenção diferente (a chave da capacidade de um Transformer).
/// `q,k,v`: `[s, d]` (com `d` divisível por `heads`) → `[s, d]`.
pub fn multi_head_attention(q: &Var, k: &Var, v: &Var, heads: usize) -> Var {
    let d = q.value().shape[1];
    assert!(d.is_multiple_of(heads), "d ({d}) tem de ser divisível por heads ({heads})");
    let dh = d / heads;
    let outs: Vec<Var> = (0..heads)
        .map(|h| {
            let qh = ag::slice_cols(q, h * dh, dh);
            let kh = ag::slice_cols(k, h * dh, dh);
            let vh = ag::slice_cols(v, h * dh, dh);
            causal_attention(&qh, &kh, &vh)
        })
        .collect();
    ag::concat_cols(&outs)
}

/// Auto-atenção causal single-head **com máscara de padding de chaves** (`key_mask[j] == false`
/// ignora a chave `j`, p.ex. posições de *padding* em lotes de comprimento variável). Combina a
/// máscara causal (triangular) com a de padding; uma query sem chaves visíveis → linha de zeros (sem
/// NaN). `q,k,v`: `[s, d]` → `[s, d]`; `key_mask`: `[s]`.
pub fn causal_attention_masked(q: &Var, k: &Var, v: &Var, key_mask: Vec<bool>) -> Var {
    let d = q.value().shape[1];
    ag::attention_masked(q, k, v, 1.0 / (d as f64).sqrt(), true, key_mask)
}

/// Atenção causal **multi-head com máscara de padding**: a mesma `key_mask` (uma máscara de posições
/// de sequência, independente da cabeça) aplica-se a todas as cabeças. `q,k,v`: `[s, d]` → `[s, d]`.
pub fn multi_head_attention_masked(q: &Var, k: &Var, v: &Var, heads: usize, key_mask: Vec<bool>) -> Var {
    let d = q.value().shape[1];
    assert!(d.is_multiple_of(heads), "d ({d}) tem de ser divisível por heads ({heads})");
    let dh = d / heads;
    let outs: Vec<Var> = (0..heads)
        .map(|h| {
            let qh = ag::slice_cols(q, h * dh, dh);
            let kh = ag::slice_cols(k, h * dh, dh);
            let vh = ag::slice_cols(v, h * dh, dh);
            causal_attention_masked(&qh, &kh, &vh, key_mask.clone())
        })
        .collect();
    ag::concat_cols(&outs)
}

/// Atenção causal multi-head **com RoPE** (Llama/Mistral): aplica *rotary position
/// embedding* a `q` e `k` de **cada cabeça** (dimensão `d/heads`) antes da atenção —
/// a posição entra por rotação, sem embeddings posicionais aprendidos. `base` é a
/// base das frequências (10000 no Llama). `q,k,v`: `[s, d]` → `[s, d]`.
pub fn multi_head_attention_rope(q: &Var, k: &Var, v: &Var, heads: usize, base: f64) -> Var {
    let d = q.value().shape[1];
    assert!(d.is_multiple_of(heads), "d ({d}) tem de ser divisível por heads ({heads})");
    let dh = d / heads;
    let outs: Vec<Var> = (0..heads)
        .map(|h| {
            let qh = ag::rope(&ag::slice_cols(q, h * dh, dh), base);
            let kh = ag::rope(&ag::slice_cols(k, h * dh, dh), base);
            let vh = ag::slice_cols(v, h * dh, dh);
            causal_attention(&qh, &kh, &vh)
        })
        .collect();
    ag::concat_cols(&outs)
}

/// Atenção causal **com GQA + RoPE** (Llama/Mistral). `q` tem `n_heads` cabeças e
/// `k`/`v` têm `n_kv_heads` (≤ `n_heads`); cada cabeça KV é **partilhada** por um grupo
/// de `n_heads / n_kv_heads` cabeças de query (Grouped-Query Attention — poupa memória
/// de KV-cache). RoPE é aplicado a cada cabeça de `q` e `k`. Com `n_kv_heads == n_heads`
/// é atenção multi-head normal; com `n_kv_heads == 1` é Multi-Query Attention.
/// `q`: `[s, n_heads·hd]`, `k`/`v`: `[s, n_kv_heads·hd]` → `[s, n_heads·hd]`.
pub fn grouped_query_attention_rope(
    q: &Var, k: &Var, v: &Var, n_heads: usize, n_kv_heads: usize, head_dim: usize, base: f64,
) -> Var {
    assert!(n_heads.is_multiple_of(n_kv_heads), "n_heads ({n_heads}) tem de ser múltiplo de n_kv_heads ({n_kv_heads})");
    let group = n_heads / n_kv_heads;
    let outs: Vec<Var> = (0..n_heads)
        .map(|h| {
            let kv = h / group; // qual cabeça KV serve esta cabeça de query
            let qh = ag::rope(&ag::slice_cols(q, h * head_dim, head_dim), base);
            let kh = ag::rope(&ag::slice_cols(k, kv * head_dim, head_dim), base);
            let vh = ag::slice_cols(v, kv * head_dim, head_dim);
            causal_attention(&qh, &kh, &vh)
        })
        .collect();
    ag::concat_cols(&outs)
}

/// Perceptrão multicamada: `Linear → ReLU → … → Linear` (sem ReLU na última).
pub struct Mlp {
    pub layers: Vec<Linear>,
}

impl Mlp {
    /// Constrói um MLP com as dimensões dadas (ex.: `[2, 8, 2]` → 2 camadas).
    pub fn new(dims: &[usize], rng: &mut Rng) -> Self {
        let layers = dims.windows(2).map(|w| Linear::new(w[0], w[1], rng)).collect();
        Mlp { layers }
    }

    pub fn forward(&self, x: &Var) -> Var {
        let mut h = self.layers[0].forward(x);
        for layer in &self.layers[1..] {
            h = layer.forward(&ag::relu(&h)); // ReLU antes de cada camada seguinte
        }
        h
    }

    pub fn params(&self) -> Vec<Var> {
        self.layers.iter().flat_map(|l| l.params()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linalg;
    use crate::optim::Adam;

    #[test]
    fn linear_treinavel_tem_params() {
        let mut rng = Rng::new(1);
        let lin = Linear::new(3, 2, &mut rng);
        assert_eq!(lin.params().len(), 2); // w, b
        let x = Var::new(Tensor::matrix(1, 3, vec![1.0, 2.0, 3.0]).unwrap());
        assert_eq!(lin.forward(&x).value().shape, vec![1, 2]);
    }

    #[test]
    fn lora_so_treina_adaptadores_e_base_fica_congelada() {
        use crate::autograd as ag;
        use crate::optim::Sgd;
        let mut rng = Rng::new(7);
        let base = Linear::new(4, 3, &mut rng);
        let lora = LoraLinear::new(base, 4, 3, 2, 4.0, &mut rng);

        // Só A e B são treináveis; A+B << base (4*3+3=15 base vs 4*2+2*3=14 — aqui
        // o exemplo é pequeno, mas params() exclui mesmo a base).
        assert_eq!(lora.params().len(), 2); // só A, B
        let x = Var::new(Tensor::matrix(1, 4, vec![1.0, 0.5, -0.5, 2.0]).unwrap());

        // B começa a zero → ΔW = 0 → a saída inicial é IGUAL à da base.
        let base_out = lora.base.forward(&x).value();
        let lora_out0 = lora.forward(&x).value();
        assert!(base_out.data.iter().zip(&lora_out0.data).all(|(a, b)| (a - b).abs() < 1e-6));

        // A base congelada: guarda os seus pesos antes de treinar.
        let w_before = lora.base.w.value().data.clone();

        // Treina os adaptadores para fitar um alvo (mse) — a loss tem de descer.
        let target = Tensor::matrix(1, 3, vec![1.0, -1.0, 0.5]).unwrap();
        let opt = Sgd::new(lora.params(), 0.1);
        let loss0 = ag::mse(&lora.forward(&x), &target).value().data[0];
        for _ in 0..50 {
            opt.zero_grad();
            let loss = ag::mse(&lora.forward(&x), &target);
            ag::backward(&loss);
            opt.step();
        }
        let loss1 = ag::mse(&lora.forward(&x), &target).value().data[0];
        assert!(loss1 < loss0 * 0.5, "loss não desceu: {loss0} -> {loss1}");

        // A base NÃO mudou (congelada) — o treino só mexeu em A/B.
        let w_after = lora.base.w.value().data.clone();
        assert_eq!(w_before, w_after, "a base do LoRA devia ficar congelada");
    }

    #[test]
    fn gradcheck_lora_dropout() {
        // Com a mesma seed a máscara é a mesma, e as diferenças finitas valem: ∂/∂A, ∂/∂B e ∂/∂x.
        use crate::autograd as ag;
        let x0 = vec![0.5, -1.0, 1.0, 0.2, -0.3, 0.8];
        let a0 = vec![0.3, -0.2, 0.1, 0.4, -0.5, 0.2]; // [in=3, r=2]
        let b0 = vec![0.7, -0.1, 0.2, 0.5]; // [r=2, out=2]
        let run = |p: &[Vec<f64>; 3]| {
            let mut l = LoraAdapter::new(3, 2, 2, 4.0, &mut Rng::new(0));
            l.a = Var::new(Tensor::matrix(3, 2, p[0].clone()).unwrap());
            l.b = Var::new(Tensor::matrix(2, 2, p[1].clone()).unwrap());
            let x = Var::new(Tensor::matrix(2, 3, p[2].clone()).unwrap());
            let out = ag::sum(&l.delta_train(&x, 0.5, true, &mut Rng::new(3)));
            (out, [l.a, l.b, x])
        };
        let p0 = [a0, b0, x0];
        let (loss, vars) = run(&p0);
        ag::backward(&loss);
        let dx = vars[2].grad().data;
        assert!(dx.contains(&0.0) && dx.iter().any(|g| *g != 0.0), "a máscara tem de cortar uma parte: {dx:?}");
        let eps = 1e-4;
        for (which, var) in vars.iter().enumerate() {
            for (i, g) in var.grad().data.iter().enumerate() {
                let at = |d: f64| {
                    let mut p = p0.clone();
                    p[which][i] += d;
                    run(&p).0.value().data[0]
                };
                let num = (at(eps) - at(-eps)) / (2.0 * eps);
                assert!((g - num).abs() < 1e-7, "param {which}[{i}]: {g} vs {num}");
            }
        }
    }

    #[test]
    fn gradcheck_lora_adapter() {
        use crate::autograd as ag;
        // loss = sum(delta(x)), delta = scaling·(x·A·B). Confirma ∂loss/∂A e ∂loss/∂B
        // por diferenças finitas centrais — fecha a malha do gradient-checking no LoRA.
        let x = Tensor::matrix(2, 3, vec![0.5, -1.0, 1.0, 0.2, -0.3, 0.8]).unwrap();
        let a0 = vec![0.3, -0.2, 0.1, 0.4, -0.5, 0.2]; // [in=3, r=2]
        let b0 = vec![0.7, -0.1, 0.2, 0.5]; // [r=2, out=2]

        // Constrói um adaptador com A/B conhecidos (scaling = alpha/rank = 4/2 = 2).
        fn mk(ad: &[f64], bd: &[f64]) -> LoraAdapter {
            let mut l = LoraAdapter::new(3, 2, 2, 4.0, &mut Rng::new(0));
            l.a = Var::new(Tensor::matrix(3, 2, ad.to_vec()).unwrap());
            l.b = Var::new(Tensor::matrix(2, 2, bd.to_vec()).unwrap());
            l
        }
        let x_t = x.clone();
        let loss_of = |ad: &[f64], bd: &[f64]| -> f64 {
            ag::sum(&mk(ad, bd).delta(&Var::new(x_t.clone()))).value().data[0]
        };

        let l = mk(&a0, &b0);
        ag::backward(&ag::sum(&l.delta(&Var::new(x.clone()))));
        let (ga, gb) = (l.a.grad().data, l.b.grad().data);

        let eps = 1e-3;
        let num = |params: &[f64], which_a: bool| -> Vec<f64> {
            (0..params.len())
                .map(|i| {
                    let (mut up, mut dn) = (params.to_vec(), params.to_vec());
                    up[i] += eps;
                    dn[i] -= eps;
                    let (lu, ld) = if which_a {
                        (loss_of(&up, &b0), loss_of(&dn, &b0))
                    } else {
                        (loss_of(&a0, &up), loss_of(&a0, &dn))
                    };
                    (lu - ld) / (2.0 * eps)
                })
                .collect()
        };
        let na = num(&a0, true);
        let nb = num(&b0, false);
        assert!(ga.iter().zip(&na).all(|(a, b)| (a - b).abs() < 1e-2), "dA {ga:?} vs {na:?}");
        assert!(gb.iter().zip(&nb).all(|(a, b)| (a - b).abs() < 1e-2), "dB {gb:?} vs {nb:?}");
    }

    #[test]
    fn causal_attention_so_ve_o_passado() {
        // Com q=k=0, os scores são 0; após a máscara causal + softmax por linha,
        // a posição i atribui peso uniforme a 0..=i (e 0 ao futuro). Logo a saída
        // da linha 0 = v[0]; a da linha 1 = média(v[0], v[1]).
        let z = Tensor::matrix(2, 2, vec![0.0, 0.0, 0.0, 0.0]).unwrap();
        let v = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let out = causal_attention(&Var::new(z.clone()), &Var::new(z), &Var::new(v)).value();
        assert!((out.data[0] - 1.0).abs() < 1e-5 && (out.data[1] - 2.0).abs() < 1e-5); // = v[0]
        assert!((out.data[2] - 2.0).abs() < 1e-5 && (out.data[3] - 3.0).abs() < 1e-5); // = média
    }

    #[test]
    fn causal_attention_masked_ignora_padding() {
        // q=k=0 ⇒ scores 0; sem máscara de padding a linha 1 = média(v[0],v[1]). Mascarando a chave 0
        // (padding), a linha 1 só vê a chave 1 ⇒ saída = v[1]. A linha 0, cuja única chave causal (0)
        // está mascarada, fica sem chaves visíveis ⇒ ZEROS (guarda de linha-zero, sem NaN).
        let z = Tensor::matrix(2, 2, vec![0.0, 0.0, 0.0, 0.0]).unwrap();
        let v = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let out = causal_attention_masked(
            &Var::new(z.clone()),
            &Var::new(z),
            &Var::new(v),
            vec![false, true], // chave 0 é padding
        )
        .value();
        assert!(out.data.iter().all(|x| x.is_finite()), "sem NaN");
        assert_eq!(&out.data[0..2], &[0.0, 0.0], "linha 0 sem chaves visíveis → zeros");
        assert!((out.data[2] - 3.0).abs() < 1e-5 && (out.data[3] - 4.0).abs() < 1e-5); // = v[1]
    }

    #[test]
    fn gradcheck_causal_attention() {
        // loss(W) = sum(causal_attention(X@W, X@W, X@W)) — exercita transpose,
        // scale, máscara, softmax_rows e matmul juntos.
        let x = Tensor::matrix(3, 2, vec![0.5, -1.0, 1.0, 0.2, -0.3, 0.8]).unwrap();
        let w0 = vec![0.3, -0.2, 0.1, 0.4];
        let loss_of = |wd: &[f64]| -> f64 {
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            let p = ag::matmul(&Var::new(x.clone()), &w);
            ag::sum(&causal_attention(&p, &p, &p)).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let p = ag::matmul(&Var::new(x.clone()), &w);
        ag::backward(&ag::sum(&causal_attention(&p, &p, &p)));
        let eps = 1e-3;
        let mut numeric = vec![0.0f64; w0.len()];
        for i in 0..w0.len() {
            let mut wp = w0.clone();
            wp[i] += eps;
            let mut wm = w0.clone();
            wm[i] -= eps;
            numeric[i] = (loss_of(&wp) - loss_of(&wm)) / (2.0 * eps);
        }
        let analytic = w.grad().data;
        assert!(
            analytic.iter().zip(&numeric).all(|(a, b)| (a - b).abs() < 1e-2),
            "{analytic:?} vs {numeric:?}"
        );
    }

    #[test]
    fn mlp_aprende_xor() {
        // XOR é IMPOSSÍVEL para um modelo linear → prova que as camadas escondidas
        // + o autograd treinam de ponta a ponta.
        let x = Tensor::matrix(4, 2, vec![0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0]).unwrap();
        let targets = [0usize, 1, 1, 0];

        let mut rng = Rng::new(7);
        let net = Mlp::new(&[2, 8, 2], &mut rng); // 2 → 8 (relu) → 2 classes
        let mut opt = Adam::new(net.params(), 0.05);

        let mut first = 0.0;
        let mut last = 0.0;
        for step in 0..1500 {
            opt.zero_grad();
            let logits = net.forward(&Var::new(x.clone()));
            let loss = ag::cross_entropy(&logits, &targets);
            last = loss.value().data[0];
            if step == 0 {
                first = last;
            }
            ag::backward(&loss);
            opt.step();
        }
        assert!(last < first * 0.1, "XOR não treinou: {first} -> {last}");

        // predições corretas em todos os 4 pontos
        let logits = net.forward(&Var::new(x.clone())).value();
        let preds: Vec<usize> = (0..4)
            .map(|i| linalg::argmax(&Tensor::vector(logits.data[i * 2..i * 2 + 2].to_vec())))
            .collect();
        assert_eq!(preds, targets, "XOR mal aprendido: {preds:?}");
    }
}
