//! nanoGPT — a montagem final do track de IA: junta tudo (tokenizer + embedding
//! de token e posicional + atenção causal + MLP + head) num modelo que **treina**
//! sobre texto e **gera** autoregressivamente. É o objetivo Raschka/Karpathy.
//!
//! Arquitectura multi-camada pre-norm (como o GPT-2 real) — N blocos transformer
//! com Q/K/V separados + projeção de saída, LayerNorm treinável antes de cada
//! sub-camada, o que estabiliza o treino em profundidade (Karpathy/Raschka):
//!   x   = tok_emb(ids) + pos_emb(0..seq)
//!   for block in blocks:
//!     q,k,v = wq(ln1(x)), wk(ln1(x)), wv(ln1(x))
//!     x   = x + wo(multi_head_attention(q, k, v))   // residual, pre-norm
//!     x   = x + fc2(gelu(fc1(ln2(x))))              // MLP residual, pre-norm
//!   logits = head(lnf(x))                           // norm final + [seq, vocab]
//!
//! A cabeça de saída pode ser uma `Linear` própria ([`Gpt::new`]) ou **partilhar os pesos**
//! com o embedding de tokens, como o GPT-2 ([`Gpt::new_tied`]): `logits = lnf(x) · Eᵀ`, sem
//! bias. Com a forma do GPT-2 small, só a versão partilhada dá os 124 439 808 parâmetros do
//! modelo publicado; a outra soma mais `d·vocab + vocab` (~38,6 M).

use crate::autograd::{self as ag, Var};
use crate::model::{multi_head_attention, Embedding, LayerNorm, Linear, LoraAdapter};
use std::cell::RefCell;
use crate::random::Rng;

// ─────────────────────────────────────────────────────────────────────────────
// GptBlock — um bloco transformer completo com Q/K/V separados
// ─────────────────────────────────────────────────────────────────────────────

struct GptBlock {
    ln1: LayerNorm,
    ln2: LayerNorm,
    wq: Linear,  // d → d  (Q projection)
    wk: Linear,  // d → d  (K projection)
    wv: Linear,  // d → d  (V projection)
    wo: Linear,  // d → d  (output projection)
    fc1: Linear, // d → hidden
    fc2: Linear, // hidden → d
}

impl GptBlock {
    fn new(d: usize, hidden: usize, rng: &mut Rng) -> Self {
        GptBlock {
            ln1: LayerNorm::new(d),
            ln2: LayerNorm::new(d),
            wq: Linear::new(d, d, rng),
            wk: Linear::new(d, d, rng),
            wv: Linear::new(d, d, rng),
            wo: Linear::new(d, d, rng),
            fc1: Linear::new(d, hidden, rng),
            fc2: Linear::new(hidden, d, rng),
        }
    }

    fn params(&self) -> Vec<Var> {
        let mut p = self.ln1.params();
        p.extend(self.ln2.params());
        p.extend(self.wq.params());
        p.extend(self.wk.params());
        p.extend(self.wv.params());
        p.extend(self.wo.params());
        p.extend(self.fc1.params());
        p.extend(self.fc2.params());
        p
    }

    fn state(&self, prefix: &str) -> Vec<(String, crate::linalg::Tensor)> {
        let mut s = self.ln1.state(&format!("{prefix}.ln1"));
        s.extend(self.ln2.state(&format!("{prefix}.ln2")));
        s.extend(self.wq.state(&format!("{prefix}.wq")));
        s.extend(self.wk.state(&format!("{prefix}.wk")));
        s.extend(self.wv.state(&format!("{prefix}.wv")));
        s.extend(self.wo.state(&format!("{prefix}.wo")));
        s.extend(self.fc1.state(&format!("{prefix}.fc1")));
        s.extend(self.fc2.state(&format!("{prefix}.fc2")));
        s
    }

    fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>, prefix: &str) {
        self.ln1.load_state(map, &format!("{prefix}.ln1"));
        self.ln2.load_state(map, &format!("{prefix}.ln2"));
        self.wq.load_state(map, &format!("{prefix}.wq"));
        self.wk.load_state(map, &format!("{prefix}.wk"));
        self.wv.load_state(map, &format!("{prefix}.wv"));
        self.wo.load_state(map, &format!("{prefix}.wo"));
        self.fc1.load_state(map, &format!("{prefix}.fc1"));
        self.fc2.load_state(map, &format!("{prefix}.fc2"));
    }

    /// Forward pre-norm com Q/K/V separados + projeção de saída + MLP.
    fn forward(&self, x: &Var, heads: usize, dropout: f64, training: bool, rng: &mut Rng) -> Var {
        // Pre-norm atenção com projeções QKV separadas (sem gradiente triplicado)
        let normed = self.ln1.forward(x);
        let q = self.wq.forward(&normed);
        let k = self.wk.forward(&normed);
        let v = self.wv.forward(&normed);
        let attn = multi_head_attention(&q, &k, &v, heads);
        let attn_out = self.wo.forward(&attn);
        let x = ag::add(x, &ag::dropout(&attn_out, dropout, training, rng));
        // Pre-norm MLP residual
        let h = self.fc1.forward(&self.ln2.forward(&x));
        let mlp = self.fc2.forward(&ag::gelu(&h));
        ag::add(&x, &ag::dropout(&mlp, dropout, training, rng))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// LoRA multi-camada
// ─────────────────────────────────────────────────────────────────────────────

/// Adaptadores LoRA para um único bloco transformer (fc1/fc2/wq/wk/wv).
struct GptBlockLora {
    fc1: LoraAdapter,
    fc2: LoraAdapter,
    wq: LoraAdapter,
    wk: LoraAdapter,
    wv: LoraAdapter,
}

/// Adaptadores LoRA para todo o modelo (um por bloco + head).
struct GptLoraAll {
    blocks: Vec<GptBlockLora>,
    head: LoraAdapter,
}

/// A cabeça de vocabulário: própria, ou a transposta da tabela de embedding de tokens.
enum Head {
    Own(Linear),
    /// Partilha de pesos (GPT-2, Press & Wolf 2017): `logits = h · Eᵀ`, sem bias. O gradiente
    /// da tabela soma o que vem do lookup e o que vem da cabeça.
    Tied,
}

// ─────────────────────────────────────────────────────────────────────────────
// Gpt — modelo multi-camada
// ─────────────────────────────────────────────────────────────────────────────

pub struct Gpt {
    tok: Embedding,
    pos: Embedding,
    blocks: Vec<GptBlock>, // N blocos transformer
    lnf: LayerNorm,        // norm final
    head: Head,
    pub block_size: usize,
    pub vocab: usize,
    pub d: usize,
    pub heads: usize,
    pub n_layers: usize,
    /// Probabilidade de dropout residual (só aplicada em treino). 0 = desligado.
    pub dropout: f64,
    /// Adaptadores LoRA (opt-in via `enable_lora`). `None` = modelo normal.
    /// `Some` = a base congela e só os adaptadores treinam.
    lora: RefCell<Option<GptLoraAll>>,
}

impl Gpt {
    pub fn new(vocab: usize, d: usize, block_size: usize, hidden: usize, heads: usize, n_layers: usize, rng: &mut Rng) -> Self {
        Self::build(vocab, d, block_size, hidden, heads, n_layers, false, rng)
    }

    /// Como [`Gpt::new`], mas a cabeça de saída **partilha os pesos** com o embedding de
    /// tokens (GPT-2): menos `d·vocab + vocab` parâmetros, a mesma forma de logits.
    pub fn new_tied(vocab: usize, d: usize, block_size: usize, hidden: usize, heads: usize, n_layers: usize, rng: &mut Rng) -> Self {
        Self::build(vocab, d, block_size, hidden, heads, n_layers, true, rng)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(vocab: usize, d: usize, block_size: usize, hidden: usize, heads: usize, n_layers: usize, tied: bool, rng: &mut Rng) -> Self {
        let n = n_layers.max(1);
        let blocks = (0..n).map(|_| GptBlock::new(d, hidden, rng)).collect();
        let tok = Embedding::new(vocab, d, rng);
        let pos = Embedding::new(block_size, d, rng);
        // A ordem de consumo do `rng` é a de sempre para o caso não partilhado: os pesos de um
        // `Gpt::new` com a mesma seed não mudam.
        let head = if tied { Head::Tied } else { Head::Own(Linear::new(d, vocab, rng)) };
        Gpt {
            tok,
            pos,
            blocks,
            lnf: LayerNorm::new(d),
            head,
            block_size,
            vocab,
            d,
            heads,
            n_layers: n,
            dropout: 0.0,
            lora: RefCell::new(None),
        }
    }

    /// Ativa LoRA (PEFT): cria adaptadores de rank `rank` (escala `alpha`) sobre
    /// fc1/fc2/wq/wk/wv de cada bloco + head e **congela a base** — a partir daqui,
    /// `params()` devolve só os adaptadores, por isso o `train` afina só uma fração
    /// ínfima dos pesos.
    pub fn enable_lora(&self, rank: usize, alpha: f64, rng: &mut Rng) {
        let hidden = self.hidden();
        let block_loras: Vec<GptBlockLora> = self.blocks.iter().map(|_| GptBlockLora {
            fc1: LoraAdapter::new(self.d, hidden, rank, alpha, rng),
            fc2: LoraAdapter::new(hidden, self.d, rank, alpha, rng),
            wq:  LoraAdapter::new(self.d, self.d, rank, alpha, rng),
            wk:  LoraAdapter::new(self.d, self.d, rank, alpha, rng),
            wv:  LoraAdapter::new(self.d, self.d, rank, alpha, rng),
        }).collect();
        let lora = GptLoraAll {
            blocks: block_loras,
            head: LoraAdapter::new(self.d, self.vocab, rank, alpha, rng),
        };
        *self.lora.borrow_mut() = Some(lora);
    }

    /// `true` se LoRA está ativo.
    pub fn lora_active(&self) -> bool {
        self.lora.borrow().is_some()
    }

    /// O *state dict* dos ADAPTADORES LoRA — vazio se LoRA não está ativo. Nomes
    /// `lora.blocks.{i}.{fc1|fc2|wq|wk|wv}.{a|b}`, `lora.head.{a|b}` e o escalar
    /// `lora.scaling` (tensor `[1]`). Complementa [`Gpt::state`] (que, por contrato,
    /// só tem a base congelada): gravar um finetune = base + adaptadores — descartar
    /// os adaptadores em save/copy era uma perda silenciosa do finetune inteiro.
    pub fn lora_state(&self) -> Vec<(String, crate::linalg::Tensor)> {
        let mut s = Vec::new();
        if let Some(l) = &*self.lora.borrow() {
            fn push(s: &mut Vec<(String, crate::linalg::Tensor)>, name: &str, ad: &LoraAdapter) {
                s.push((format!("{name}.a"), ad.a.value()));
                s.push((format!("{name}.b"), ad.b.value()));
            }
            for (i, b) in l.blocks.iter().enumerate() {
                push(&mut s, &format!("lora.blocks.{i}.fc1"), &b.fc1);
                push(&mut s, &format!("lora.blocks.{i}.fc2"), &b.fc2);
                push(&mut s, &format!("lora.blocks.{i}.wq"), &b.wq);
                push(&mut s, &format!("lora.blocks.{i}.wk"), &b.wk);
                push(&mut s, &format!("lora.blocks.{i}.wv"), &b.wv);
            }
            push(&mut s, "lora.head", &l.head);
            s.push(("lora.scaling".to_string(),
                crate::linalg::Tensor { shape: vec![1], data: vec![l.head.scaling] }));
        }
        s
    }

    /// Carrega adaptadores LoRA de um *state dict* (par de [`Gpt::lora_state`]).
    /// Exige LoRA ativo com o MESMO rank (shapes validados; mismatch → erro, nunca
    /// corrupção silenciosa).
    pub fn load_lora_state(
        &self,
        map: &std::collections::HashMap<String, crate::linalg::Tensor>,
    ) -> Result<(), String> {
        let guard = self.lora.borrow();
        let Some(l) = &*guard else {
            return Err("load_lora_state: LoRA is not active on this model (call .lora(rank) first)".to_string());
        };
        // Carga em DUAS FASES: primeiro resolve e valida TODOS os tensores para um
        // staging; só depois escreve. Um erro a meio (tensor em falta, shape errado,
        // scaling vazio) deixava o modelo MEIO-carregado — pesos rasgados em silêncio
        // para quem apanhasse o Err e continuasse.
        fn stage<'m>(
            map: &'m std::collections::HashMap<String, crate::linalg::Tensor>,
            name: &str,
            ad: &LoraAdapter,
            out: &mut Vec<(Var, &'m crate::linalg::Tensor)>,
        ) -> Result<(), String> {
            for (suffix, var) in [("a", &ad.a), ("b", &ad.b)] {
                let key = format!("{name}.{suffix}");
                let t = map.get(&key)
                    .ok_or_else(|| format!("load_lora_state: missing LoRA tensor `{key}`"))?;
                let expected = var.value().shape.clone();
                if t.shape != expected {
                    return Err(format!(
                        "load_lora_state: shape mismatch for `{key}`: file has {:?}, model expects {expected:?} (same rank?)",
                        t.shape
                    ));
                }
                out.push((var.clone(), t));
            }
            Ok(())
        }
        let mut staged: Vec<(Var, &crate::linalg::Tensor)> = Vec::new();
        for (i, b) in l.blocks.iter().enumerate() {
            stage(map, &format!("lora.blocks.{i}.fc1"), &b.fc1, &mut staged)?;
            stage(map, &format!("lora.blocks.{i}.fc2"), &b.fc2, &mut staged)?;
            stage(map, &format!("lora.blocks.{i}.wq"), &b.wq, &mut staged)?;
            stage(map, &format!("lora.blocks.{i}.wk"), &b.wk, &mut staged)?;
            stage(map, &format!("lora.blocks.{i}.wv"), &b.wv, &mut staged)?;
        }
        stage(map, "lora.head", &l.head, &mut staged)?;
        // Validar o scaling ANTES de qualquer escrita (fase 1 completa).
        let staged_scaling = match map.get("lora.scaling") {
            Some(sc) => Some(*sc.data.first().ok_or_else(|| {
                "load_lora_state: `lora.scaling` tensor is empty".to_string()
            })?),
            None => None,
        };
        // Fase 2: commit — a partir daqui nada pode falhar.
        for (var, t) in staged {
            var.set_value(t.clone());
        }
        drop(guard);
        // Restaurar o SCALING (alpha/rank) do ficheiro — já validado na fase 1.
        if let Some(s) = staged_scaling {
            let mut g = self.lora.borrow_mut();
            if let Some(l) = g.as_mut() {
                for b in &mut l.blocks {
                    b.fc1.scaling = s;
                    b.fc2.scaling = s;
                    b.wq.scaling = s;
                    b.wk.scaling = s;
                    b.wv.scaling = s;
                }
                l.head.scaling = s;
            }
        }
        Ok(())
    }

    /// O rank e o alpha do LoRA ativo (`None` se inativo) — para reconstruir os
    /// adaptadores numa cópia do modelo (`scaling = alpha / rank`).
    pub fn lora_config(&self) -> Option<(usize, f64)> {
        self.lora.borrow().as_ref().map(|l| {
            let rank = l.head.a.value().shape[1];
            (rank, l.head.scaling * rank as f64)
        })
    }

    /// Forward de inferência: ids `[seq]` → logits `[seq, vocab]`. Sem dropout
    /// (determinístico) — é o caminho usado por `generate`.
    pub fn forward(&self, ids: &[usize]) -> Var {
        let mut rng = Rng::new(0); // não usado em eval (dropout é identidade)
        self.forward_impl(ids, false, &mut rng)
    }

    /// Forward de treino: aplica dropout residual com o `rng` fornecido. Usa-o no
    /// ciclo de treino para regularizar; `generate`/`forward` ficam determinísticos.
    pub fn forward_train(&self, ids: &[usize], rng: &mut Rng) -> Var {
        self.forward_impl(ids, true, rng)
    }

    fn forward_impl(&self, ids: &[usize], training: bool, rng: &mut Rng) -> Var {
        let features = self.features_impl(ids, training, rng);
        let base_out = self.head_forward(&features);
        match &*self.lora.borrow() {
            Some(l) => ag::add(&base_out, &l.head.delta(&features)),
            None => base_out,
        }
    }

    /// A representação interna `[seq, d]` (saída da norm final, ANTES do head de
    /// vocabulário). É o que uma cabeça de finetuning (ex.: classificação) usa por
    /// cima do modelo-base — ver `Classifier`.
    fn features_impl(&self, ids: &[usize], training: bool, rng: &mut Rng) -> Var {
        let positions: Vec<usize> = (0..ids.len()).collect();
        let mut x = ag::add(&self.tok.forward(ids), &self.pos.forward(&positions));
        // Passa por cada bloco transformer com Q/K/V separados
        let lora_ref = self.lora.borrow();
        for (i, block) in self.blocks.iter().enumerate() {
            match &*lora_ref {
                Some(l) if i < l.blocks.len() => {
                    // Com LoRA: aplica os adaptadores sobre as projeções do bloco
                    let bl = &l.blocks[i];
                    let normed = block.ln1.forward(&x);
                    let q = ag::add(&block.wq.forward(&normed), &bl.wq.delta(&normed));
                    let k = ag::add(&block.wk.forward(&normed), &bl.wk.delta(&normed));
                    let v = ag::add(&block.wv.forward(&normed), &bl.wv.delta(&normed));
                    let attn = multi_head_attention(&q, &k, &v, self.heads);
                    let attn_out = block.wo.forward(&attn);
                    let xr = ag::add(&x, &ag::dropout(&attn_out, self.dropout, training, rng));
                    let normed2 = block.ln2.forward(&xr);
                    let h_base = block.fc1.forward(&normed2);
                    let h = ag::add(&h_base, &bl.fc1.delta(&normed2));
                    let gelu_h = ag::gelu(&h);
                    let mlp_base = block.fc2.forward(&gelu_h);
                    let mlp = ag::add(&mlp_base, &bl.fc2.delta(&gelu_h));
                    x = ag::add(&xr, &ag::dropout(&mlp, self.dropout, training, rng));
                }
                _ => {
                    x = block.forward(&x, self.heads, self.dropout, training, rng);
                }
            }
        }
        // Norm final
        self.lnf.forward(&x)
    }

    pub fn params(&self) -> Vec<Var> {
        // Com LoRA ativo, treinam-se SÓ os adaptadores (a base fica congelada).
        if let Some(l) = &*self.lora.borrow() {
            let mut p: Vec<Var> = l.blocks.iter().flat_map(|b| {
                let mut bp = b.fc1.params();
                bp.extend(b.fc2.params());
                bp.extend(b.wq.params());
                bp.extend(b.wk.params());
                bp.extend(b.wv.params());
                bp
            }).collect();
            p.extend(l.head.params());
            return p;
        }
        let mut p = self.tok.params();
        p.extend(self.pos.params());
        for block in &self.blocks {
            p.extend(block.params());
        }
        p.extend(self.lnf.params());
        if let Head::Own(h) = &self.head {
            p.extend(h.params());
        }
        p
    }

    /// Constrói um GPT-2 a partir de um checkpoint **HuggingFace GPT-2** (safetensors). A forma
    /// (vocab, `d`, contexto, camadas, `hidden`) vem dos próprios tensores; o número de cabeças
    /// não está nos pesos e é dado (`config.json` → `n_head`; 12 no 124M). Todos os tensores do
    /// modelo têm de existir no ficheiro com a forma certa — nada fica com a inicialização.
    pub fn from_gpt2_hf(bytes: &[u8], heads: usize) -> Result<Gpt, String> {
        let map = crate::checkpoint::load_gpt2_hf(bytes)?;
        let shape = |k: &str| map.get(k).map(|t| t.shape.clone()).unwrap_or_default();
        let (tok, pos, fc1) = (shape("tok.table"), shape("pos.table"), shape("blocks.0.fc1.w"));
        if tok.len() != 2 || pos.len() != 2 || fc1.len() != 2 {
            return Err("hf-gpt2: wte/wpe/c_fc must be matrices".into());
        }
        let (vocab, d, ctx, hidden) = (tok[0], tok[1], pos[0], fc1[1]);
        if heads == 0 || !d.is_multiple_of(heads) {
            return Err(format!("hf-gpt2: d_model ({d}) must be divisible by heads ({heads})"));
        }
        let layers = (0..).take_while(|i| map.contains_key(&format!("blocks.{i}.ln1.gamma"))).count();
        let g = Gpt::new_tied(vocab, d, ctx, hidden, heads, layers, &mut Rng::new(0));
        for (name, expected) in g.state() {
            match map.get(&name) {
                Some(t) if t.shape != expected.shape => {
                    return Err(format!("hf-gpt2: shape mismatch for `{name}`: file→{:?}, model→{:?}", t.shape, expected.shape));
                }
                Some(_) => {}
                None => return Err(format!("hf-gpt2: missing tensor for `{name}`")),
            }
        }
        g.load_state(&map);
        Ok(g)
    }

    /// Re-inicializa todos os pesos com o esquema do **GPT-2** (Radford et al. 2019; o
    /// `_init_weights` do HuggingFace e do nanoGPT):
    /// - embeddings de tokens e de posições, e as projecções Q/K/V e `fc1`: N(0; 0,02);
    /// - as projecções que voltam ao caminho residual (`wo` e `fc2`): N(0; 0,02/√(2·camadas)),
    ///   para a variância do residual não crescer com a profundidade;
    /// - todos os bias a 0; LayerNorm com γ = 1, β = 0.
    ///
    /// Com a cabeça partilhada, a loss inicial fica perto de ln(vocab), como no GPT-2. A
    /// inicialização por omissão do [`Gpt::new`] (uniforme) não muda. O Q, K e V são amostrados
    /// à parte; no GPT-2 são colunas de uma só matriz `c_attn`, com a mesma distribuição.
    pub fn init_gpt2(&self, rng: &mut Rng) {
        use crate::linalg::Tensor;
        let normal = |shape: Vec<usize>, std: f64, rng: &mut Rng| {
            let n = shape.iter().product();
            Tensor { shape, data: (0..n).map(|_| rng.normal(0.0, std)).collect() }
        };
        let linear = |l: &Linear, std: f64, rng: &mut Rng| {
            l.w.set_value(normal(l.w.shape(), std, rng));
            l.b.set_value(Tensor::zeros(l.b.shape()));
        };
        let norm = |ln: &LayerNorm| {
            let d = ln.gamma.shape();
            ln.gamma.set_value(Tensor { data: vec![1.0; d.iter().product()], shape: d });
            ln.beta.set_value(Tensor::zeros(ln.beta.shape()));
        };
        const STD: f64 = 0.02;
        let residual = STD / ((2 * self.n_layers) as f64).sqrt();
        self.tok.table.set_value(normal(self.tok.table.shape(), STD, rng));
        self.pos.table.set_value(normal(self.pos.table.shape(), STD, rng));
        for b in &self.blocks {
            norm(&b.ln1);
            norm(&b.ln2);
            for l in [&b.wq, &b.wk, &b.wv, &b.fc1] {
                linear(l, STD, rng);
            }
            linear(&b.wo, residual, rng);
            linear(&b.fc2, residual, rng);
        }
        norm(&self.lnf);
        if let Head::Own(h) = &self.head {
            linear(h, STD, rng);
        }
    }

    /// `true` se a cabeça de saída partilha os pesos com o embedding de tokens.
    pub fn is_tied(&self) -> bool {
        matches!(self.head, Head::Tied)
    }

    fn head_forward(&self, features: &Var) -> Var {
        match &self.head {
            Head::Own(h) => h.forward(features),
            Head::Tied => ag::matmul(features, &ag::transpose(&self.tok.table)),
        }
    }

    /// O *state dict* completo (pesos nomeados) — para `checkpoint::save_state`.
    pub fn state(&self) -> Vec<(String, crate::linalg::Tensor)> {
        let mut s = self.tok.state("tok");
        s.extend(self.pos.state("pos"));
        for (i, block) in self.blocks.iter().enumerate() {
            s.extend(block.state(&format!("blocks.{i}")));
        }
        s.extend(self.lnf.state("lnf"));
        // Partilhada, a cabeça não tem tensor próprio: `tok.table` já a guarda.
        if let Head::Own(h) = &self.head {
            s.extend(h.state("head"));
        }
        s
    }

    /// Carrega os pesos de um *state dict* (de `checkpoint::load_state`).
    pub fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>) {
        self.tok.load_state(map, "tok");
        self.pos.load_state(map, "pos");
        for (i, block) in self.blocks.iter().enumerate() {
            block.load_state(map, &format!("blocks.{i}"));
        }
        self.lnf.load_state(map, "lnf");
        if let Head::Own(h) = &self.head {
            h.load_state(map, "head");
        }
    }

    /// Dimensão oculta do MLP (fc1: `d → hidden`).
    pub fn hidden(&self) -> usize {
        self.blocks[0].fc1.w.value().shape[1]
    }

    /// Extrai o vector de features do ÚLTIMO token para uma sequência de ids.
    /// `[seq, d]` — a representação do espaço latente antes da cabeça de vocabulário.
    /// Usado por `embed model on text` e pelo embedder.
    pub fn features(&self, ids: &[usize]) -> Vec<f64> {
        // Janela de contexto: como no `generate`, só os últimos `block_size` ids são
        // visíveis — sem isto, uma sequência mais longa indexava o embedding
        // posicional fora dos limites (pânico), em vez de degradar honestamente.
        let start = ids.len().saturating_sub(self.block_size);
        let ids = &ids[start..];
        let mut rng = Rng::new(0);
        let feat = self.features_impl(ids, false, &mut rng);
        let v = feat.value();
        let d = self.d;
        let last = ids.len().saturating_sub(1);
        v.data[last * d..(last + 1) * d].to_vec()
    }

    /// Gera `n_new` tokens a partir de `prompt`, autoregressivamente. `temperature`
    /// 0 = guloso (argmax); > 0 = amostragem (mais alto = mais aleatório).
    pub fn generate(&self, prompt: &[usize], n_new: usize, temperature: f64, rng: &mut Rng) -> Vec<usize> {
        let mut ids = prompt.to_vec();
        for _ in 0..n_new {
            let start = ids.len().saturating_sub(self.block_size);
            let ctx = &ids[start..];
            let logits = self.forward(ctx).value(); // [ctx, vocab]
            let last = &logits.data[(ctx.len() - 1) * self.vocab..ctx.len() * self.vocab];
            ids.push(sample(last, temperature, rng));
        }
        ids
    }
}

/// Amostra um índice a partir de logits. `temperature <= 0` → guloso (argmax).
fn sample(logits: &[f64], temperature: f64, rng: &mut Rng) -> usize {
    if temperature <= 0.0 {
        let mut best = 0;
        for i in 1..logits.len() {
            if logits[i] > logits[best] {
                best = i;
            }
        }
        return best;
    }
    let max = logits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = logits.iter().map(|x| ((x - max) / temperature).exp()).collect();
    let sum: f64 = exps.iter().sum();
    let r = rng.next_f64() * sum;
    let mut acc = 0.0;
    for (i, e) in exps.iter().enumerate() {
        acc += e;
        if r < acc {
            return i;
        }
    }
    logits.len() - 1
}

/// Parte um corpus em janelas de `block + 1` tokens (`block` entradas + o alvo seguinte) que,
/// juntas, cobrem TODOS os tokens como alvo. As janelas começam em `0, block, 2·block, …`
/// (cada uma partilha um token com a seguinte: o último alvo de uma é a primeira entrada da
/// outra); se o fim do corpus ficar de fora, uma última janela alinhada ao fim apanha-o.
/// Um corpus que já cabe (`<= block + 1` tokens) é uma janela só, ele próprio.
///
/// Porquê: antes, um corpus maior do que o `block_size` era cortado aos últimos `block + 1`
/// tokens, em silêncio — `g.train` sobre 4009 tokens aprendia só os 9 do fim (AEP-0044, B1).
pub fn windows(ids: &[usize], block: usize) -> Vec<&[usize]> {
    let w = block + 1;
    if ids.len() <= w || block == 0 {
        return vec![ids];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start + w <= ids.len() {
        out.push(&ids[start..start + w]);
        start += block;
    }
    // `start` é o início da próxima janela; o último alvo coberto é `start` (= fim da
    // anterior). Se ainda há tokens depois dele, uma janela alinhada ao fim cobre-os.
    if start < ids.len() - 1 {
        out.push(&ids[ids.len() - w..]);
    }
    out
}

/// Treina o GPT a prever o próximo token de `ids` (uma sequência) por `steps`
/// passos de Adam. Devolve (loss_inicial, loss_final). Conveniência para demos/testes.
///
/// Um corpus maior do que `block_size + 1` tokens é partido em janelas ([`windows`]) e cada
/// passo treina na janela seguinte, em ciclo e por ordem — todos os tokens contam. A loss
/// inicial é a do primeiro passo; a final é a MÉDIA dos últimos `min(steps, nº de janelas)`
/// passos, isto é, da última volta ao corpus (com uma janela só, é a do último passo).
pub fn train_next_token(gpt: &Gpt, ids: &[usize], steps: usize, lr: f64) -> (f64, f64) {
    use crate::optim::Adam;
    if ids.len() < 2 { return (0.0, 0.0); }
    let wins = windows(ids, gpt.block_size);
    let mut opt = Adam::new(gpt.params(), lr);
    let mut rng = Rng::new(1234); // dropout do treino (se gpt.dropout > 0)
    train_windows(&wins, steps, &mut opt, |w| {
        let targets: Vec<usize> = w[1..].to_vec();
        ag::cross_entropy(&gpt.forward_train(&w[..w.len() - 1], &mut rng), &targets)
    })
}

/// O ciclo comum a [`train_next_token`] e [`train_next_token_llama`]: o passo `k` treina na
/// janela `k mod n`. Devolve (loss do 1.º passo, média da última volta ao corpus).
fn train_windows(
    wins: &[&[usize]],
    steps: usize,
    opt: &mut crate::optim::Adam,
    mut loss_of: impl FnMut(&[usize]) -> Var,
) -> (f64, f64) {
    let n = wins.len().max(1);
    let tail = steps.min(n);
    let (mut first, mut tail_sum) = (0.0, 0.0);
    for k in 0..steps {
        opt.zero_grad();
        let loss = loss_of(wins[k % n]);
        let v = loss.value().data[0];
        if k == 0 {
            first = v;
        }
        if k + tail >= steps {
            tail_sum += v;
        }
        ag::backward(&loss);
        opt.step();
    }
    if steps == 0 { (0.0, 0.0) } else { (first, tail_sum / tail as f64) }
}

/// Treina sobre um **lote** de sequências (mini-batch SGD). Por passo: soma as
/// loss de cada sequência que CONTRIBUI (>= 2 tokens) num único grafo, faz a média
/// sobre essas sequências e propaga uma só vez — o gradiente é a média dos
/// gradientes das sequências contribuintes, o que estabiliza o treino vs. uma
/// sequência de cada vez. Sequências com < 2 tokens são saltadas E excluídas do
/// divisor (senão a loss e o gradiente ficariam sub-escalados). Devolve
/// (loss_média_inicial, final).
///
/// Decisão de design: em vez de tensores 3D `[B, T, C]` com broadcasting (que
/// exigiriam reescrever todo o autograd), acumulamos sobre o grafo do lote. O
/// resultado é idêntico à média-sobre-lote e mantém o autograd 2D e simples — as
/// sequências podem até ter comprimentos diferentes (sem padding).
pub fn train_batch(gpt: &Gpt, batch: &[Vec<usize>], steps: usize, lr: f64) -> (f64, f64) {
    use crate::optim::Adam;
    if batch.is_empty() { return (0.0, 0.0); }
    let mut opt = Adam::new(gpt.params(), lr);
    let mut rng = Rng::new(1234);
    let (mut first, mut last) = (0.0, 0.0);
    for k in 0..steps {
        opt.zero_grad();
        // soma as loss das sequências do lote num único grafo
        let mut total: Option<Var> = None;
        let mut contrib = 0usize; // sequências que REALMENTE contribuíram (>= 2 tokens)
        // Uma sequência maior do que o `block_size` entra no lote como as suas janelas
        // (todas contam), em vez de ser cortada ao fim (AEP-0044, B1).
        for ids in batch.iter().flat_map(|s| windows(s, gpt.block_size)) {
            if ids.len() < 2 { continue; }
            let inputs = &ids[..ids.len() - 1];
            let targets: Vec<usize> = ids[1..].to_vec();
            let ce = ag::cross_entropy(&gpt.forward_train(inputs, &mut rng), &targets);
            contrib += 1;
            total = Some(match total {
                None => ce,
                Some(acc) => ag::add(&acc, &ce),
            });
        }
        // Média SOBRE AS SEQUÊNCIAS CONTRIBUINTES — não sobre batch.len(): dividir pelo
        // total (incluindo as saltadas) sub-escalaria a loss e o gradiente. Se nenhuma
        // contribuiu, `total` é None e saímos cedo (contrib > 0 garantido no scale).
        let loss = ag::scale(&match total { Some(t) => t, None => { return (0.0, 0.0); } }, 1.0 / contrib as f64);
        last = loss.value().data[0];
        if k == 0 {
            first = last;
        }
        ag::backward(&loss);
        opt.step();
    }
    (first, last)
}

/// Treino DATA-PARALLEL **distribuído** (AEP-21): cada rank treina sobre o SEU sub-lote e, antes do
/// passo do optimizador, faz **all-reduce (média) dos gradientes** entre todos os ranks via o
/// `Transport`. Como cada rank parte dos MESMOS pesos (mesma inicialização) e aplica o MESMO
/// gradiente médio, os pesos mantêm-se em sincronia entre ranks; e se os sub-lotes tiverem tamanhos
/// iguais, a média dos gradientes-médios-por-rank é EXACTAMENTE o gradiente do lote completo (a
/// propriedade load-bearing) — o resultado iguala `train_batch` sobre a união dos sub-lotes.
///
/// `t` é o transporte deste rank; `local_batch` é a fatia de dados deste rank. Devolve a loss
/// (inicial, final) LOCAL deste rank.
pub fn train_batch_distributed<T: crate::transport::Transport>(
    gpt: &Gpt,
    local_batch: &[Vec<usize>],
    steps: usize,
    lr: f64,
    t: &mut T,
) -> Result<(f64, f64), String> {
    use crate::optim::Adam;
    if local_batch.is_empty() {
        return Err("E0411: local training batch must not be empty".to_string());
    }
    // O divisor conta as JANELAS (uma sequência que cabe é uma janela): com sub-lotes do mesmo
    // número de janelas, a média entre ranks continua a ser o gradiente do lote completo.
    let b = local_batch.iter().map(|s| windows(s, gpt.block_size).len()).sum::<usize>() as f64;
    let params = gpt.params();
    let mut opt = Adam::new(params.clone(), lr);
    let mut rng = Rng::new(1234);
    let (mut first, mut last) = (0.0, 0.0);
    for k in 0..steps {
        opt.zero_grad();
        let mut total: Option<Var> = None;
        for ids_slice in local_batch.iter().flat_map(|s| windows(s, gpt.block_size)) {
            if ids_slice.len() < 2 { continue; }
            let inputs = &ids_slice[..ids_slice.len() - 1];
            let targets: Vec<usize> = ids_slice[1..].to_vec();
            let ce = ag::cross_entropy(&gpt.forward_train(inputs, &mut rng), &targets);
            total = Some(match total {
                None => ce,
                Some(acc) => ag::add(&acc, &ce),
            });
        }
        let loss = ag::scale(&match total { Some(t) => t, None => { return Ok((0.0, 0.0)); } }, 1.0 / b);
        last = loss.value().data[0];
        if k == 0 {
            first = last;
        }
        ag::backward(&loss);
        // Achata os gradientes locais → all-reduce (média entre ranks) → re-escreve em cada Var.
        let mut flat: Vec<f64> = Vec::new();
        let mut lens: Vec<usize> = Vec::with_capacity(params.len());
        for p in &params {
            let g = p.grad();
            lens.push(g.data.len());
            flat.extend_from_slice(&g.data);
        }
        t.all_reduce(&mut flat, crate::dist::Op::Mean)?;
        let mut off = 0;
        for (p, &len) in params.iter().zip(&lens) {
            let slice = flat[off..off + len].to_vec();
            p.set_grad(crate::linalg::Tensor { shape: p.shape(), data: slice });
            off += len;
        }
        opt.step();
    }
    Ok((first, last))
}

/// Finetune por INSTRUÇÃO (passo 9 da pipeline). Cada exemplo é `(prompt, resposta)`
/// em ids; o modelo treina a prever o próximo token, mas a loss é **mascarada** para
/// contar só as posições da resposta — aprende a *responder* à instrução em vez de
/// apenas modelar o prompt. Devolve (loss_inicial, loss_final).
///
/// Cada exemplo tem de caber no contexto do modelo: `prompt + resposta <= block_size + 1`
/// tokens (`block_size` entradas e o alvo seguinte), e todos os ids no vocabulário. Antes, um
/// exemplo maior rebentava no `forward` e chegava ao `.az` como E0500, «erro interno». Não se
/// corta nem se parte o exemplo em janelas: uma resposta separada da sua instrução ensinaria
/// outra coisa, por isso um exemplo que não cabe é `Err` (E0534) a dizer qual e quanto mede.
pub fn finetune_instruction(
    gpt: &Gpt,
    examples: &[(Vec<usize>, Vec<usize>)],
    steps: usize,
    lr: f64,
) -> Result<(f64, f64), String> {
    use crate::optim::Adam;
    if examples.is_empty() { return Ok((0.0, 0.0)); }
    let max = gpt.block_size + 1;
    for (i, (prompt, response)) in examples.iter().enumerate() {
        if prompt.is_empty() || response.is_empty() {
            return Err(format!("E0534: finetune_instructions: example {i}: prompt and response must not be empty"));
        }
        let n = prompt.len() + response.len();
        if n > max {
            return Err(format!(
                "E0534: finetune_instructions: example {i} has {n} tokens (prompt {} + response {}), \
                 but the model sees at most block_size + 1 = {max}: shorten it, or build the model \
                 with a larger block_size",
                prompt.len(),
                response.len()
            ));
        }
        if let Some(&bad) = prompt.iter().chain(response).find(|&&t| t >= gpt.vocab) {
            return Err(format!(
                "E0534: finetune_instructions: example {i}: token id {bad} is out of vocabulary (vocab_size = {})",
                gpt.vocab
            ));
        }
    }
    let b = examples.len() as f64;
    let mut opt = Adam::new(gpt.params(), lr);
    let mut rng = Rng::new(1234);
    let (mut first, mut last) = (0.0, 0.0);
    for k in 0..steps {
        opt.zero_grad();
        let mut total: Option<Var> = None;
        for (prompt, response) in examples {
            let mut full = prompt.clone();
            full.extend_from_slice(response);
            let inputs = &full[..full.len() - 1];
            let targets: Vec<usize> = full[1..].to_vec();
            // a posição i prevê full[i+1]; conta só quando esse alvo é da resposta.
            let mask: Vec<bool> = (0..targets.len()).map(|i| i + 1 >= prompt.len()).collect();
            let ce = ag::cross_entropy_masked(&gpt.forward_train(inputs, &mut rng), &targets, &mask);
            total = Some(match total {
                None => ce,
                Some(acc) => ag::add(&acc, &ce),
            });
        }
        let loss = ag::scale(&match total { Some(t) => t, None => { return Ok((0.0, 0.0)); } }, 1.0 / b);
        last = loss.value().data[0];
        if k == 0 {
            first = last;
        }
        ag::backward(&loss);
        opt.step();
    }
    Ok((first, last))
}

// ─────────────────────────────────────────────────────────────────────────────
// Llama — variante de arquitetura MODERNA (AEP-9 montado): RMSNorm + RoPE + SwiGLU,
// sem embeddings posicionais aprendidos e sem viés nas projeções de atenção. É a
// forma das famílias Llama/Mistral. Um bloco transformer (como o `Gpt` deste módulo).
//   x   = tok_emb(ids)                                  // posição vem do RoPE
//   x   = x + wo( attn_rope(wq(rms1 x), wk(rms1 x), wv(rms1 x)) )   // residual, pre-norm
//   x   = x + down( silu(gate(rms2 x)) ⊙ up(rms2 x) )   // SwiGLU residual, pre-norm
//   out = head(rmsf x)                                   // norm final + [seq, vocab]
// ─────────────────────────────────────────────────────────────────────────────
use crate::model::RmsNorm;
use crate::model::grouped_query_attention_rope;

/// Uma camada transformer Llama (pre-norm: atenção GQA+RoPE, depois SwiGLU).
struct LlamaBlock {
    rms1: RmsNorm,
    wq: Linear, // [d, n_heads·hd]
    wk: Linear, // [d, n_kv_heads·hd]
    wv: Linear, // [d, n_kv_heads·hd]
    wo: Linear, // [n_heads·hd, d]
    rms2: RmsNorm,
    gate: Linear,
    up: Linear,
    down: Linear,
}

impl LlamaBlock {
    fn new(d: usize, hidden: usize, n_heads: usize, n_kv_heads: usize, head_dim: usize, rng: &mut Rng) -> Self {
        let q_dim = n_heads * head_dim;
        let kv_dim = n_kv_heads * head_dim;
        LlamaBlock {
            rms1: RmsNorm::new(d),
            wq: Linear::new(d, q_dim, rng),
            wk: Linear::new(d, kv_dim, rng),
            wv: Linear::new(d, kv_dim, rng),
            wo: Linear::new(q_dim, d, rng),
            rms2: RmsNorm::new(d),
            gate: Linear::new(d, hidden, rng),
            up: Linear::new(d, hidden, rng),
            down: Linear::new(hidden, d, rng),
        }
    }

    fn forward(&self, x: &Var, n_heads: usize, n_kv_heads: usize, head_dim: usize, base: f64) -> Var {
        let h = self.rms1.forward(x);
        let attn = grouped_query_attention_rope(
            &self.wq.forward(&h), &self.wk.forward(&h), &self.wv.forward(&h),
            n_heads, n_kv_heads, head_dim, base,
        );
        let x = ag::add(x, &self.wo.forward(&attn));
        let h = self.rms2.forward(&x);
        let mlp = self.down.forward(&ag::mul(&ag::silu(&self.gate.forward(&h)), &self.up.forward(&h)));
        ag::add(&x, &mlp)
    }

    fn params(&self) -> Vec<Var> {
        let mut p = Vec::new();
        for src in [
            self.rms1.params(), self.wq.params(), self.wk.params(), self.wv.params(), self.wo.params(),
            self.rms2.params(), self.gate.params(), self.up.params(), self.down.params(),
        ] {
            p.extend(src);
        }
        p
    }

    fn state(&self, prefix: &str) -> Vec<(String, crate::linalg::Tensor)> {
        let mut s = self.rms1.state(&format!("{prefix}.rms1"));
        s.extend(self.wq.state(&format!("{prefix}.wq")));
        s.extend(self.wk.state(&format!("{prefix}.wk")));
        s.extend(self.wv.state(&format!("{prefix}.wv")));
        s.extend(self.wo.state(&format!("{prefix}.wo")));
        s.extend(self.rms2.state(&format!("{prefix}.rms2")));
        s.extend(self.gate.state(&format!("{prefix}.gate")));
        s.extend(self.up.state(&format!("{prefix}.up")));
        s.extend(self.down.state(&format!("{prefix}.down")));
        s
    }

    fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>, prefix: &str) {
        self.rms1.load_state(map, &format!("{prefix}.rms1"));
        self.wq.load_state(map, &format!("{prefix}.wq"));
        self.wk.load_state(map, &format!("{prefix}.wk"));
        self.wv.load_state(map, &format!("{prefix}.wv"));
        self.wo.load_state(map, &format!("{prefix}.wo"));
        self.rms2.load_state(map, &format!("{prefix}.rms2"));
        self.gate.load_state(map, &format!("{prefix}.gate"));
        self.up.load_state(map, &format!("{prefix}.up"));
        self.down.load_state(map, &format!("{prefix}.down"));
    }
}

pub struct Llama {
    tok: Embedding,
    layers: Vec<LlamaBlock>,
    rmsf: RmsNorm,
    head: Linear,
    pub block_size: usize,
    pub vocab: usize,
    pub d: usize,
    pub n_heads: usize,
    pub n_kv_heads: usize,
    pub head_dim: usize,
    rope_base: f64,
}

impl Llama {
    /// Constrói um Llama de `n_layers` camadas com `n_heads` cabeças de query e
    /// `n_kv_heads` cabeças KV (GQA; use `n_kv_heads == n_heads` para atenção normal).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        vocab: usize, d: usize, block_size: usize, hidden: usize,
        n_heads: usize, n_kv_heads: usize, n_layers: usize, rng: &mut Rng,
    ) -> Self {
        assert!(d.is_multiple_of(n_heads), "E0562: d ({d}) tem de ser divisível por n_heads ({n_heads})");
        assert!(n_heads.is_multiple_of(n_kv_heads), "E0562: n_heads ({n_heads}) tem de ser múltiplo de n_kv_heads ({n_kv_heads})");
        let head_dim = d / n_heads;
        let layers = (0..n_layers).map(|_| LlamaBlock::new(d, hidden, n_heads, n_kv_heads, head_dim, rng)).collect();
        Llama {
            tok: Embedding::new(vocab, d, rng),
            layers,
            rmsf: RmsNorm::new(d),
            head: Linear::new(d, vocab, rng),
            block_size,
            vocab,
            d,
            n_heads,
            n_kv_heads,
            head_dim,
            rope_base: 10000.0,
        }
    }

    pub fn forward(&self, ids: &[usize]) -> Var {
        let mut x = self.tok.forward(ids);
        for layer in &self.layers {
            x = layer.forward(&x, self.n_heads, self.n_kv_heads, self.head_dim, self.rope_base);
        }
        self.head.forward(&self.rmsf.forward(&x))
    }

    pub fn params(&self) -> Vec<Var> {
        let mut p = self.tok.params();
        for l in &self.layers {
            p.extend(l.params());
        }
        p.extend(self.rmsf.params());
        p.extend(self.head.params());
        p
    }

    pub fn state(&self) -> Vec<(String, crate::linalg::Tensor)> {
        let mut s = self.tok.state("tok");
        for (i, l) in self.layers.iter().enumerate() {
            s.extend(l.state(&format!("layers.{i}")));
        }
        s.extend(self.rmsf.state("rmsf"));
        s.extend(self.head.state("head"));
        s
    }

    pub fn load_state(&self, map: &std::collections::HashMap<String, crate::linalg::Tensor>) {
        self.tok.load_state(map, "tok");
        for (i, l) in self.layers.iter().enumerate() {
            l.load_state(map, &format!("layers.{i}"));
        }
        self.rmsf.load_state(map, "rmsf");
        self.head.load_state(map, "head");
    }

    pub fn generate(&self, prompt: &[usize], n_new: usize, temperature: f64, rng: &mut Rng) -> Vec<usize> {
        let mut ids = prompt.to_vec();
        for _ in 0..n_new {
            let start = ids.len().saturating_sub(self.block_size);
            let ctx = &ids[start..];
            let logits = self.forward(ctx).value();
            let last = &logits.data[(ctx.len() - 1) * self.vocab..ctx.len() * self.vocab];
            ids.push(sample(last, temperature, rng));
        }
        ids
    }

    /// Carrega um checkpoint **HuggingFace Llama** (safetensors) para este modelo,
    /// usando a sua config (`n_heads`/`n_kv_heads`/`head_dim`) para o mapeamento de
    /// nomes, transpose e permutação do RoPE. A arquitetura tem de bater (valida formas).
    pub fn load_hf(&self, bytes: &[u8]) -> Result<(), String> {
        let map = crate::checkpoint::load_llama_hf(bytes, self.n_heads, self.n_kv_heads, self.head_dim)?;
        for (name, expected) in self.state() {
            // os `.b` (viés) ficam a zero — o HF não os traz; tudo o resto tem de existir e bater.
            if name.ends_with(".b") {
                continue;
            }
            match map.get(&name) {
                Some(t) if t.shape != expected.shape => {
                    return Err(format!("hf-llama: shape mismatch for `{name}`: file→{:?}, model→{:?}", t.shape, expected.shape));
                }
                Some(_) => {}
                None => return Err(format!("hf-llama: missing tensor for `{name}`")),
            }
        }
        self.load_state(&map);
        Ok(())
    }
}

/// Treina o `Llama` a prever o próximo token (Adam). Devolve (loss_inicial, final), com as
/// janelas e a loss final de [`train_next_token`].
pub fn train_next_token_llama(m: &Llama, ids: &[usize], steps: usize, lr: f64) -> (f64, f64) {
    use crate::optim::Adam;
    if ids.len() < 2 { return (0.0, 0.0); }
    let wins = windows(ids, m.block_size);
    let mut opt = Adam::new(m.params(), lr);
    train_windows(&wins, steps, &mut opt, |w| {
        let targets: Vec<usize> = w[1..].to_vec();
        ag::cross_entropy(&m.forward(&w[..w.len() - 1]), &targets)
    })
}

/// Um classificador de sequências (passo 8 da pipeline): o modelo-base como extrator
/// de features + uma cabeça linear `[d -> num_classes]`. O finetune supervisionado
/// treina a representação do ÚLTIMO token a prever o rótulo (estilo Raschka, cap. 6).
pub struct Classifier {
    body: Gpt,
    head: Linear,
    pub num_classes: usize,
}

impl Classifier {
    /// Cria um classificador do zero. `n_layers=1` por defeito (API posicional legada).
    /// Para modelos multi-layer, usar `Classifier::new_multi` ou `Classifier::from_gpt`.
    pub fn new(
        vocab: usize,
        d: usize,
        block_size: usize,
        hidden: usize,
        heads: usize,
        num_classes: usize,
        rng: &mut Rng,
    ) -> Self {
        Self::new_multi(vocab, d, block_size, hidden, heads, 1, num_classes, rng)
    }

    /// Cria um classificador com N camadas transformer.
    #[allow(clippy::too_many_arguments)] // hiperparâmetros do modelo (vocab, d, block, hidden, heads, layers, classes)
    pub fn new_multi(
        vocab: usize, d: usize, block_size: usize, hidden: usize,
        heads: usize, n_layers: usize, num_classes: usize, rng: &mut Rng,
    ) -> Self {
        let body = Gpt::new(vocab, d, block_size, hidden, heads, n_layers.max(1), rng);
        let head = Linear::new(d, num_classes, rng);
        Classifier { body, head, num_classes }
    }

    /// Cria um classificador a partir de um modelo-base existente e **transfere os pesos**
    /// do backbone pré-treinado (estilo Raschka cap. 6: LM → classificador com transferência).
    /// A cabeça linear é inicializada aleatoriamente; o backbone começa com os pesos de `base`.
    pub fn from_gpt(base: &Gpt, num_classes: usize, rng: &mut Rng) -> Result<Self, String> {
        let body = Gpt::new(base.vocab, base.d, base.block_size, base.hidden(), base.heads, base.n_layers, rng);
        // Transferir pesos do backbone pré-treinado (não re-inicializar aleatoriamente)
        body.load_state(&base.state().into_iter().collect());
        // Um finetune LoRA ACTIVO transfere-se também — `state()` é só a base
        // congelada, e sem isto o classificador nascia da representação
        // pré-finetune em silêncio (a última instância da família "LoRA drop").
        if let Some((rank, alpha)) = base.lora_config() {
            let mut lrng = Rng::new(0);
            body.enable_lora(rank, alpha, &mut lrng);
            body.load_lora_state(&base.lora_state().into_iter().collect())
                .map_err(|e| format!("from_gpt: transferring LoRA adapters failed: {e}"))?;
        }
        let head = Linear::new(base.d, num_classes, rng);
        Ok(Classifier { body, head, num_classes })
    }

    /// Logits de classe por posição: `[seq, num_classes]`.
    fn class_logits(&self, ids: &[usize], training: bool, rng: &mut Rng) -> Var {
        self.head.forward(&self.body.features_impl(ids, training, rng))
    }

    /// O tamanho do vocabulário do backbone — para validação de ids na ponte.
    pub fn vocab(&self) -> usize {
        self.body.vocab
    }

    /// Features do backbone — só para os testes de transferência LoRA.
    #[cfg(test)]
    pub(crate) fn body_features_for_test(&self, ids: &[usize]) -> Vec<f64> {
        self.body.features(ids)
    }

    /// A classe prevista: argmax dos logits do ÚLTIMO token.
    pub fn predict(&self, ids: &[usize]) -> usize {
        // Janela de contexto (como `Gpt::features`/`generate`): só os últimos
        // `block_size` ids são visíveis — sem isto, sequência longa = pânico no
        // embedding posicional.
        let start = ids.len().saturating_sub(self.body.block_size);
        let ids = &ids[start..];
        let mut rng = Rng::new(0);
        let logits = self.class_logits(ids, false, &mut rng).value();
        let c = self.num_classes;
        let last = &logits.data[(ids.len() - 1) * c..ids.len() * c];
        let mut best = 0;
        for i in 1..c {
            if last[i] > last[best] {
                best = i;
            }
        }
        best
    }

    fn params(&self) -> Vec<Var> {
        let mut p = self.body.params();
        p.extend(self.head.params());
        p
    }
}

/// Finetune supervisionado de classificação. Cada exemplo é `(ids, rótulo)`.
/// Devolve (loss_inicial, loss_final, exatidão no conjunto de treino).
///
/// Cada exemplo tem de caber no contexto do modelo (`1..=block_size` ids), com os ids no
/// vocabulário e o rótulo em `0..num_classes`. Antes, um exemplo fora disto rebentava no
/// `forward` ou na perda e chegava ao `.az` como E0500, «erro interno». O `predict` vê os
/// últimos `block_size` ids de uma sequência longa, mas o treino não corta: um exemplo
/// recortado em silêncio treinaria com dados que o utilizador não escolheu, por isso é `Err`
/// (E0534) a dizer qual exemplo e porquê, antes do primeiro passo.
pub fn finetune_classifier(
    clf: &Classifier,
    examples: &[(Vec<usize>, usize)],
    steps: usize,
    lr: f64,
) -> Result<(f64, f64, f64), String> {
    use crate::optim::Adam;
    if examples.is_empty() { return Ok((0.0, 0.0, 0.0)); }
    let (block, vocab, nc) = (clf.body.block_size, clf.body.vocab, clf.num_classes);
    for (i, (ids, label)) in examples.iter().enumerate() {
        if ids.is_empty() {
            return Err(format!("E0534: classifier finetune: example {i}: ids must not be empty"));
        }
        if ids.len() > block {
            return Err(format!(
                "E0534: classifier finetune: example {i} has {} tokens, but the model sees at most \
                 block_size = {block}: shorten it, or build the model with a larger block_size",
                ids.len()
            ));
        }
        if let Some(&bad) = ids.iter().find(|&&t| t >= vocab) {
            return Err(format!(
                "E0534: classifier finetune: example {i}: token id {bad} is out of vocabulary (vocab_size = {vocab})"
            ));
        }
        if *label >= nc {
            return Err(format!(
                "E0534: classifier finetune: example {i}: label {label} is out of range (num_classes = {nc})"
            ));
        }
    }
    let b = examples.len() as f64;
    let mut opt = Adam::new(clf.params(), lr);
    let mut rng = Rng::new(1234);
    let (mut first, mut last) = (0.0, 0.0);
    for k in 0..steps {
        opt.zero_grad();
        let mut total: Option<Var> = None;
        for (ids, label) in examples {
            let logits = clf.class_logits(ids, true, &mut rng); // [seq, num_classes]
            let targets = vec![*label; ids.len()];
            // só o último token classifica (a sua representação vê toda a sequência).
            let mut mask = vec![false; ids.len()];
            if let Some(last_mask) = mask.last_mut() { *last_mask = true; }
            let ce = ag::cross_entropy_masked(&logits, &targets, &mask);
            total = Some(match total {
                None => ce,
                Some(acc) => ag::add(&acc, &ce),
            });
        }
        let loss = ag::scale(&match total { Some(t) => t, None => return Ok((0.0, 0.0, 0.0)) }, 1.0 / b);
        last = loss.value().data[0];
        if k == 0 {
            first = last;
        }
        ag::backward(&loss);
        opt.step();
    }
    let correct = examples.iter().filter(|(ids, label)| clf.predict(ids) == *label).count();
    Ok((first, last, correct as f64 / b))
}

/// Gera uma resposta de texto: tokeniza o `prompt` (char-level), gera `max_new`
/// tokens (guloso) e descodifica APENAS o texto novo. É a ponte para o `serve`:
/// `chat_completion_with(body, |p| chat_reply(&gpt, &tok, p, 32))`.
pub fn chat_reply(gpt: &Gpt, tok: &crate::tokenizer::CharTokenizer, prompt: &str, max_new: usize) -> String {
    let mut rng = Rng::new(0); // guloso (temp 0) → determinístico; rng não é usado
    let ids = tok.encode(prompt);
    let out = gpt.generate(&ids, max_new, 0.0, &mut rng);
    tok.decode(&out[ids.len()..]) // só os tokens gerados
}

/// Sessão de chat com histórico. Armazena o contexto acumulado e gera respostas
/// usando um tokenizer char-level associado ao treino.
pub struct ChatSession {
    /// Prompt de sistema (instrução de papel).
    pub system: String,
    /// Contexto acumulado (prompt de sistema + turnos anteriores).
    context: std::cell::RefCell<String>,
    /// Referência opaca ao modelo Gpt (como `Rc<dyn Any>` para evitar clone dos pesos).
    gpt_any: std::rc::Rc<dyn std::any::Any>,
    /// Tokenizer char-level associado ao modelo.
    tok: crate::tokenizer::CharTokenizer,
    /// Máximo de novos tokens por resposta.
    pub max_reply: usize,
}

impl ChatSession {
    pub fn new(
        gpt_any: std::rc::Rc<dyn std::any::Any>,
        tok: crate::tokenizer::CharTokenizer,
        system: String,
        max_reply: usize,
    ) -> Self {
        let ctx = system.clone();
        ChatSession { system, context: std::cell::RefCell::new(ctx), gpt_any, tok, max_reply }
    }

    /// Envia um turno de utilizador e devolve a resposta do assistente.
    /// Actualiza o contexto interno com o par (utilizador, assistente).
    ///
    /// `Err` (E0534) se não houver prompt para dar ao modelo. Antes, a causa vinha no lugar da
    /// resposta, como texto, e quem chama tomava-a pelo que o modelo disse.
    pub fn ask(&self, text: &str) -> Result<String, String> {
        let gpt = self.gpt_any.downcast_ref::<Gpt>().ok_or("E0531: chat.ask: the session has no Gpt model")?;
        if self.max_reply >= gpt.block_size {
            return Err(format!(
                "E0534: chat.ask: max_reply ({}) leaves no room for the prompt in the model's context \
                 (block_size = {}): pass a smaller `max_reply` to `.chat(...)`",
                self.max_reply, gpt.block_size
            ));
        }
        let mut rng = Rng::new(0);
        let user_turn = format!("\nUser: {text}\nAssistant:");
        let prompt = {
            let ctx = self.context.borrow();
            format!("{ctx}{user_turn}")
        };
        // Filtrar ids fora do vocabulário (como o generate_text): o tokenizer desta
        // sessão nasce do system prompt e pode conter chars que o modelo não tem —
        // sem o filtro, o embedding indexava fora dos limites (pânico E0500).
        let ids: Vec<usize> =
            self.tok.encode(&prompt).into_iter().filter(|&i| i < gpt.vocab).collect();
        let n = ids.len().min(gpt.block_size - self.max_reply);
        let truncated = &ids[ids.len() - n..];
        if truncated.is_empty() {
            return Err("E0534: chat.ask: the prompt has no token in the model's vocabulary (the session's \
                        tokenizer only knows the characters of `system`)"
                .to_string());
        }
        let out = gpt.generate(truncated, self.max_reply, 0.0, &mut rng);
        let reply = self.tok.decode(&out[truncated.len()..]);
        // Actualizar contexto com o turno completo
        let mut ctx = self.context.borrow_mut();
        ctx.push_str(&user_turn);
        ctx.push_str(&reply);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cobrem_todos_os_alvos() {
        // AEP-0044, B1: cada token (menos o 1.º) é alvo de alguma janela, e nenhuma passa do bloco.
        for n in 0..40usize {
            for block in 1..9usize {
                let ids: Vec<usize> = (0..n).collect();
                let ws = windows(&ids, block);
                assert!(ws.iter().all(|w| w.len() <= block + 1), "n={n} block={block}");
                let mut alvo = vec![false; n];
                for w in ws.iter().filter(|w| !w.is_empty()) {
                    let start = w[0];
                    for k in 1..w.len() {
                        alvo[start + k] = true;
                    }
                }
                assert!(alvo.iter().skip(1).all(|&a| a), "n={n} block={block}: {ws:?}");
            }
        }
        let ids: Vec<usize> = (0..10).collect();
        assert_eq!(windows(&ids, 4), vec![&ids[0..5], &ids[4..9], &ids[5..10]]);
        assert_eq!(windows(&ids[..5], 4), vec![&ids[0..5]]);
    }

    #[test]
    fn train_aprende_o_corpus_todo_e_nao_so_o_fim() {
        // AEP-0044, B1: antes, só os últimos `block_size + 1` tokens entravam no treino; com um
        // fim de `3 3 3…`, o modelo previa sempre 3. Agora o ciclo 0..6 é aprendido.
        let mut ids: Vec<usize> = (0..400).map(|i| i % 7).collect();
        ids.extend([3usize; 9]);
        let mut rng = Rng::new(1);
        let g = Gpt::new(8, 16, 8, 32, 2, 1, &mut rng);
        let (first, last) = train_next_token(&g, &ids, 400, 0.02);
        assert!(last < first, "{first} -> {last}");
        let mut grng = Rng::new(1);
        let out = g.generate(&[0, 1, 2], 4, 0.0, &mut grng);
        assert_eq!(&out[3..], &[3, 4, 5, 6], "{out:?}");
    }

    #[test]
    fn lora_scaling_sobrevive_ao_round_trip_com_alpha_diferente_do_rank() {
        // alpha != rank → scaling != 1. O checkpoint auto-descreve o scaling; o
        // load tem de o restaurar — antes, era gravado e IGNORADO (outputs
        // silenciosamente diferentes após reload).
        let mut rng = Rng::new(7);
        let g = Gpt::new(8, 8, 8, 16, 2, 1, &mut rng);
        let mut lrng = Rng::new(1);
        g.enable_lora(2, 8.0, &mut lrng); // scaling = 8/2 = 4.0
        train_next_token(&g, &[1, 2, 3, 4, 1, 2, 3, 4], 30, 0.1);
        let before = g.features(&[1, 2, 3]);

        // reload num modelo com .lora(rank) mas alpha DEFAULT (= rank → scaling 1)
        let mut rng2 = Rng::new(7);
        let g2 = Gpt::new(8, 8, 8, 16, 2, 1, &mut rng2);
        let mut lrng2 = Rng::new(0);
        g2.enable_lora(2, 2.0, &mut lrng2); // alpha errado de propósito
        let mut state: std::collections::HashMap<String, crate::linalg::Tensor> =
            g.state().into_iter().collect();
        state.extend(g.lora_state());
        g2.load_state(&state);
        g2.load_lora_state(&state).unwrap();
        let after = g2.features(&[1, 2, 3]);
        assert_eq!(before, after, "o scaling do ficheiro tem de vencer o default");
    }

    #[test]
    fn classifier_from_gpt_preserva_o_finetune_lora() {
        // O backbone do classificador tem de ver a MESMA representação que o
        // modelo finetunado — antes, from_gpt copiava só a base congelada.
        let mut rng = Rng::new(7);
        let g = Gpt::new(8, 8, 8, 16, 2, 1, &mut rng);
        let mut lrng = Rng::new(1);
        g.enable_lora(2, 4.0, &mut lrng);
        train_next_token(&g, &[1, 2, 3, 4, 1, 2, 3, 4], 30, 0.1);

        let mut crng = Rng::new(0);
        let clf = Classifier::from_gpt(&g, 3, &mut crng).unwrap();
        assert_eq!(
            g.features(&[1, 2, 3]),
            clf.body_features_for_test(&[1, 2, 3]),
            "features do classificador têm de igualar as do modelo finetunado"
        );
    }

    #[test]
    fn chat_com_vocab_pequeno_nao_entra_em_panico() {
        // System prompt com mais chars distintos do que o vocab do modelo: os ids
        // fora do vocabulário são filtrados (antes: pânico E0500 no embedding).
        let mut rng = Rng::new(7);
        let g = Gpt::new(3, 8, 8, 16, 2, 1, &mut rng);
        let tok = crate::tokenizer::CharTokenizer::from_text("abcdefghijklmnop");
        let session = ChatSession::new(
            std::rc::Rc::new(g),
            tok,
            "abcdefghijklmnop".to_string(),
            4,
        );
        assert!(session.ask("xyz").is_ok());
        // Sem prompt para dar ao modelo é um erro, não uma resposta.
        let nova = |system: &str, max_reply| {
            let g = Gpt::new(3, 8, 8, 16, 2, 1, &mut Rng::new(7));
            let tok = crate::tokenizer::CharTokenizer::from_text(system);
            ChatSession::new(std::rc::Rc::new(g), tok, system.to_string(), max_reply)
        };
        let e = nova("abc", 8).ask("a").unwrap_err();
        assert!(e.starts_with("E0534") && e.contains("max_reply (8)") && e.contains("block_size = 8"), "{e}");
        let e = nova("", 4).ask("xyz").unwrap_err();
        assert!(e.starts_with("E0534") && e.contains("no token in the model's vocabulary"), "{e}");
    }

    #[test]
    fn nanogpt_treina_e_gera_a_sequencia() {
        // memoriza "abcabcabcabc" (ids 0,1,2 repetidos) e gera a continuação.
        let seq: Vec<usize> = (0..12).map(|i| i % 3).collect(); // [0,1,2,0,1,2,...]
        let mut rng = Rng::new(3);
        let gpt = Gpt::new(3, 16, seq.len(), 32, 2, 1, &mut rng); // 2 cabeças (d=16 → dh=8)

        let (first, last) = train_next_token(&gpt, &seq, 600, 0.02);
        assert!(last < first * 0.1, "GPT não treinou: {first} -> {last}");

        // geração GULOSA a partir de "ab" deve continuar o padrão: c,a,b,c,a,...
        let mut gen_rng = Rng::new(0);
        let out = gpt.generate(&[0, 1], 6, 0.0, &mut gen_rng);
        assert_eq!(out, vec![0, 1, 2, 0, 1, 2, 0, 1], "geração errada: {out:?}");
    }

    #[test]
    fn nanogpt_treina_em_lote() {
        // Mini-batch: aprende DUAS sequências distintas em simultâneo e gera cada
        // uma corretamente. Prova que a média-sobre-lote funciona.
        let s1 = vec![0, 1, 2, 0, 1, 2, 0, 1, 2];
        let s2 = vec![2, 1, 0, 2, 1, 0, 2, 1, 0];
        let mut rng = Rng::new(11);
        let gpt = Gpt::new(3, 16, 9, 32, 2, 1, &mut rng);

        let (first, last) = train_batch(&gpt, &[s1, s2], 800, 0.02);
        assert!(last < first * 0.2, "lote não treinou: {first} -> {last}");

        let mut g = Rng::new(0);
        assert_eq!(gpt.generate(&[0, 1], 4, 0.0, &mut g), vec![0, 1, 2, 0, 1, 2]);
        assert_eq!(gpt.generate(&[2, 1], 4, 0.0, &mut g), vec![2, 1, 0, 2, 1, 0]);
    }

    #[test]
    fn nanogpt_treina_com_dropout() {
        // Com dropout > 0, o treino continua a convergir, e a geração (eval, sem
        // dropout) recupera o padrão. Prova que train/eval estão bem separados.
        let seq: Vec<usize> = (0..12).map(|i| i % 3).collect();
        let mut rng = Rng::new(3);
        let mut gpt = Gpt::new(3, 16, seq.len(), 32, 2, 1, &mut rng);
        gpt.dropout = 0.1;

        let (first, last) = train_next_token(&gpt, &seq, 700, 0.02);
        assert!(last < first * 0.2, "GPT com dropout não treinou: {first} -> {last}");

        // forward de inferência é determinístico (dropout off): duas chamadas iguais.
        let a = gpt.forward(&[0, 1, 2]).value().data;
        let b = gpt.forward(&[0, 1, 2]).value().data;
        assert_eq!(a, b, "forward de inferência deve ser determinístico");
    }

    #[test]
    fn nanogpt_responde_via_serve_openai() {
        // ponte construir→treinar→SERVIR: o nanoGPT gera dentro de uma resposta
        // OpenAI-compatível (chat_completion_with).
        use crate::tokenizer::CharTokenizer;
        let corpus = "ayize treina llms. ayize treina llms. ayize treina llms.";
        let tok = CharTokenizer::from_text(corpus);
        let ids = tok.encode(corpus);
        let mut rng = Rng::new(7);
        let gpt = Gpt::new(tok.vocab_size(), 32, ids.len(), 64, 4, 1, &mut rng);
        train_next_token(&gpt, &ids, 700, 0.02);

        let body = r#"{"messages":[{"role":"user","content":"ayize "}]}"#;
        let resp = crate::serve::chat_completion_with(body, |p| chat_reply(&gpt, &tok, p, 18));
        // a resposta tem a forma OpenAI e o content é texto gerado pelo modelo.
        let content = resp
            .get("choices").and_then(|c| if let crate::json::Json::Array(a) = c { a.first() } else { None })
            .and_then(|c0| c0.get("message")).and_then(|m| m.get("content"));
        if let Some(crate::json::Json::Str(s)) = content {
            assert!(s.contains("treina"), "esperava texto gerado, veio {s:?}");
        } else {
            panic!("sem content na resposta");
        }
    }

    #[test]
    fn safetensors_round_trip_preserva_a_inferencia() {
        // treinar → gravar pesos em safetensors → carregar num modelo fresco →
        // a inferência tem de ser IDÊNTICA. Fecha o eixo de interop.
        use crate::checkpoint;
        let seq: Vec<usize> = (0..9).map(|i| i % 3).collect();
        let mut rng = Rng::new(5);
        let trained = Gpt::new(3, 16, seq.len(), 32, 2, 1, &mut rng);
        train_next_token(&trained, &seq, 300, 0.02);

        // grava o state dict no formato safetensors (HF)
        let bytes = checkpoint::save_state(&trained.state());

        // modelo NOVO (pesos aleatórios diferentes) → carrega os pesos treinados
        let mut rng2 = Rng::new(999);
        let fresh = Gpt::new(3, 16, seq.len(), 32, 2, 1, &mut rng2);
        let map = checkpoint::load_state(&bytes).unwrap();
        fresh.load_state(&map);

        // a inferência do modelo recarregado == a do treinado
        let inputs = &seq[..seq.len() - 1];
        assert_eq!(fresh.forward(inputs).value(), trained.forward(inputs).value());
    }

    #[test]
    fn finetune_classifier_recusa_um_exemplo_invalido() {
        // Antes: pânico no forward ou na perda (E0500 no `.az`). Agora: Err E0534 a dizer qual
        // exemplo e porquê, antes do primeiro passo — os pesos ficam intactos.
        let mut rng = Rng::new(3);
        let clf = Classifier::new(16, 16, 4, 32, 2, 2, &mut rng);
        let antes = clf.body_features_for_test(&[1, 2]);
        let ok = (vec![1, 2], 0usize);
        let erro = |ex: (Vec<usize>, usize)| finetune_classifier(&clf, &[ok.clone(), ex], 2, 0.01).unwrap_err();
        let e = erro((vec![1, 2, 3, 4, 5], 1));
        assert!(e.starts_with("E0534") && e.contains("example 1 has 5 tokens") && e.contains("block_size = 4"), "{e}");
        assert!(erro((vec![1, 16], 1)).contains("token id 16 is out of vocabulary"));
        assert!(erro((vec![1, 2], 2)).contains("label 2 is out of range (num_classes = 2)"));
        assert!(erro((vec![], 1)).contains("must not be empty"));
        assert_eq!(antes, clf.body_features_for_test(&[1, 2]), "um Err não pode ter treinado");
        // no limite (block_size ids) treina
        assert!(finetune_classifier(&clf, &[(vec![1, 2, 3, 4], 1)], 2, 0.01).is_ok());
    }

    #[test]
    fn finetune_classifier_aprende_a_separar_classes() {
        // Passo 8: duas classes distinguidas pelo 1º token. O classificador finetuna
        // a representação do último token e atinge 100% de exatidão.
        let exemplos: Vec<(Vec<usize>, usize)> = vec![
            (vec![0, 2, 2], 0),
            (vec![0, 3, 2], 0),
            (vec![1, 2, 2], 1),
            (vec![1, 3, 2], 1),
        ];
        let mut rng = Rng::new(7);
        let clf = Classifier::new(4, 16, 3, 32, 2, 2, &mut rng);
        let (first, last, acc) = finetune_classifier(&clf, &exemplos, 400, 0.02).unwrap();
        assert!(last < first, "classificador não treinou: {first} -> {last}");
        assert_eq!(acc, 1.0, "exatidão {acc} (esperava 1.0)");
        assert_eq!(clf.predict(&[1, 2, 2]), 1);
        assert_eq!(clf.predict(&[0, 3, 2]), 0);
    }

    #[test]
    fn finetune_instruction_recusa_um_exemplo_que_nao_cabe() {
        // Antes: pânico no forward (E0500 no `.az`). Agora: Err E0534 com o exemplo e o tamanho,
        // e os pesos ficam intactos (a validação vem antes do primeiro passo).
        let mut rng = Rng::new(5);
        let gpt = Gpt::new(16, 16, 8, 32, 2, 1, &mut rng);
        let antes = gpt.features(&[1, 2]);
        let ok = (vec![1, 2], vec![3, 4]);
        let grande = (vec![1, 2, 3, 4, 5], vec![6, 7, 8, 9, 10]);
        let e = finetune_instruction(&gpt, &[ok.clone(), grande], 3, 0.01).unwrap_err();
        assert!(e.starts_with("E0534") && e.contains("example 1 has 10 tokens") && e.contains("= 9"), "{e}");
        let fora = finetune_instruction(&gpt, &[(vec![1], vec![16])], 3, 0.01).unwrap_err();
        assert!(fora.contains("token id 16 is out of vocabulary"), "{fora}");
        let vazio = finetune_instruction(&gpt, &[(vec![], vec![1])], 3, 0.01).unwrap_err();
        assert!(vazio.contains("must not be empty"), "{vazio}");
        assert_eq!(antes, gpt.features(&[1, 2]), "um Err não pode ter treinado");
        // no limite (9 = block_size + 1) treina
        assert!(finetune_instruction(&gpt, &[(vec![1, 2, 3, 4], vec![5, 6, 7, 8, 9])], 2, 0.01).is_ok());
    }

    #[test]
    fn finetune_instruction_aprende_a_responder() {
        // Passo 9: dado o prompt [0,1], aprende a responder [2,3] (loss mascarada só
        // na resposta). Depois de treinar, a geração gulosa produz a resposta.
        let exemplos: Vec<(Vec<usize>, Vec<usize>)> = vec![(vec![0, 1], vec![2, 3])];
        let mut rng = Rng::new(5);
        let gpt = Gpt::new(4, 16, 8, 32, 2, 1, &mut rng);
        let (first, last) = finetune_instruction(&gpt, &exemplos, 500, 0.02).unwrap();
        assert!(last < first * 0.2, "instruction-tuning não treinou: {first} -> {last}");

        let mut g = Rng::new(0);
        let out = gpt.generate(&[0, 1], 2, 0.0, &mut g);
        assert_eq!(out, vec![0, 1, 2, 3], "não aprendeu a responder: {out:?}");
    }

    #[test]
    fn forward_tem_a_forma_certa() {
        let mut rng = Rng::new(1);
        let gpt = Gpt::new(5, 8, 4, 16, 2, 1, &mut rng);
        let logits = gpt.forward(&[1, 2, 3]).value();
        assert_eq!(logits.shape, vec![3, 5]); // [seq, vocab]
    }

    #[test]
    fn llama_forward_treina_e_round_trip() {
        // Arquitetura Llama-style (RMSNorm + RoPE + SwiGLU): forma certa, treina
        // ponta-a-ponta (autograd flui pelos primitivos modernos) e o state dict
        // sobrevive a um save→load.
        let mut rng = Rng::new(3);
        // 2 camadas, 4 cabeças de query, 2 cabeças KV (GQA: grupo de 2).
        let m = Llama::new(7, 8, 6, 16, 4, 2, 2, &mut rng);
        let logits = m.forward(&[1, 2, 3, 4]).value();
        assert_eq!(logits.shape, vec![4, 7]); // [seq, vocab]

        let ids = vec![0, 1, 2, 3, 4, 5];
        let (first, last) = train_next_token_llama(&m, &ids, 40, 0.05);
        assert!(last < first * 0.6, "Llama não treinou: {first} -> {last}");

        // round-trip de pesos (safetensors): load num modelo novo reproduz os logits.
        let bytes = crate::checkpoint::save_state(&m.state());
        let map = crate::checkpoint::load_state(&bytes).unwrap();
        let mut rng2 = Rng::new(99); // pesos diferentes à partida
        let m2 = Llama::new(7, 8, 6, 16, 4, 2, 2, &mut rng2);
        m2.load_state(&map);
        let a = m.forward(&[2, 3, 1]).value();
        let b = m2.forward(&[2, 3, 1]).value();
        assert!(a.data.iter().zip(&b.data).all(|(x, y)| (x - y).abs() < 1e-9), "round-trip difere");
    }

    #[test]
    fn llama_carrega_checkpoint_hf_real_e_iguala_transformers() {
        // Carrega um checkpoint Llama do HuggingFace (gerado pelo `transformers`) e
        // confirma que os logits BATEM CERTO com a referência do PyTorch/transformers.
        // É a prova de ponta-a-ponta: nomes HF + transpose + permute do RoPE
        // (rotate_half→interleaved) + GQA + N camadas, tudo correto.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/hf_llama");
        let txt = std::fs::read_to_string(format!("{dir}/ref.txt")).expect("ref.txt");
        let mut lines = txt.lines();
        let cfg: Vec<usize> = lines.next().unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();
        let (vocab, d, hidden, n_layers, n_heads, n_kv_heads) = (cfg[0], cfg[1], cfg[2], cfg[3], cfg[4], cfg[5]);
        let ids: Vec<usize> = lines.next().unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();
        let expected: Vec<f64> = lines.next().unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();

        let bytes = std::fs::read(format!("{dir}/model.safetensors")).expect("model.safetensors");
        let map = crate::checkpoint::load_llama_hf(&bytes, n_heads, n_kv_heads, d / n_heads).unwrap();
        let mut rng = Rng::new(0);
        let m = Llama::new(vocab, d, 64, hidden, n_heads, n_kv_heads, n_layers, &mut rng);
        m.load_state(&map);

        let got = m.forward(&ids).value();
        assert_eq!(got.shape, vec![ids.len(), vocab]);
        let max_err = got.data.iter().zip(&expected).map(|(g, e)| (g - e).abs()).fold(0.0f64, f64::max);
        assert!(max_err < 1e-3, "logits diferem do transformers: max|Δ| = {max_err}");
    }

    #[test]
    fn lora_no_gpt_congela_base_e_treina_adaptadores() {
        let mut rng = Rng::new(7);
        let gpt = Gpt::new(8, 16, 6, 32, 2, 1, &mut rng);
        let full = gpt.params().len();
        let before = gpt.state(); // pesos da base (sem adaptadores)

        gpt.enable_lora(4, 4.0, &mut rng);
        assert!(gpt.lora_active());
        // Com LoRA e 1 bloco: 5 adaptadores por bloco (fc1,fc2,wq,wk,wv) + head = 6*2 = 12 Vars.
        // params() retorna 2 Var (a,b) por adaptador → 6 adaptadores × 2 = 12.
        let lora_param_count = gpt.params().len();
        assert!(lora_param_count < full, "LoRA deve ter menos params que o modelo completo");
        assert!(lora_param_count > 0, "LoRA deve ter pelo menos alguns params");

        // Afina só os adaptadores — a loss desce.
        let ids = vec![0, 1, 2, 3, 4, 5];
        let (f, l) = train_next_token(&gpt, &ids, 30, 0.05);
        assert!(l < f, "loss não desceu no finetune LoRA: {f} -> {l}");

        // A base ficou CONGELADA: o state dict é idêntico antes/depois.
        let after = gpt.state();
        for ((n1, t1), (_n2, t2)) in before.iter().zip(&after) {
            assert_eq!(t1.data, t2.data, "a base `{n1}` mudou — devia estar congelada");
        }
    }

    #[test]
    fn nanogpt_data_parallel_distribuido_igual_lote_completo() {
        // Treino DATA-PARALLEL distribuído REAL sobre TCP: 2 ranks, cada um com 2 das 4 sequências;
        // all-reduce(média) dos gradientes por passo. Os pesos finais de CADA rank == os de um
        // treino de 1 processo sobre o LOTE COMPLETO (a propriedade load-bearing, agora sobre a
        // rede). dropout=0.0 (default) → forward determinista; shards iguais → média-dos-grads ==
        // gradiente do lote completo.
        use crate::transport::{TcpTransport, NET_TEST_LOCK};
        let _net = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let full: Vec<Vec<usize>> = vec![
            vec![0, 1, 2, 0, 1, 2, 0, 1, 2],
            vec![2, 1, 0, 2, 1, 0, 2, 1, 0],
            vec![1, 2, 0, 1, 2, 0, 1, 2, 0],
            vec![0, 2, 1, 0, 2, 1, 0, 2, 1],
        ];
        let (steps, lr, seed) = (5usize, 0.01, 7u64);

        // referência: 1 processo, lote completo.
        let gpt_ref = {
            let mut r = Rng::new(seed);
            Gpt::new(3, 16, 9, 32, 2, 1, &mut r)
        };
        train_batch(&gpt_ref, &full, steps, lr);
        let w_ref: Vec<Vec<f64>> = gpt_ref.params().iter().map(|p| p.value().data).collect();

        // distribuído: 2 ranks (cada um com o SEU Gpt — mesma seed → init idêntico), 2 seqs cada.
        let world = 2;
        let addr = "127.0.0.1:17870";
        let full_arc = std::sync::Arc::new(full);
        let outs: Vec<Vec<Vec<f64>>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..world)
                .map(|rank| {
                    let full = full_arc.clone();
                    s.spawn(move || {
                        let gpt = {
                            let mut r = Rng::new(seed);
                            Gpt::new(3, 16, 9, 32, 2, 1, &mut r)
                        };
                        let mut t = TcpTransport::connect(rank, world, addr).unwrap();
                        let shard: Vec<Vec<usize>> = full[rank * 2..rank * 2 + 2].to_vec();
                        train_batch_distributed(&gpt, &shard, steps, lr, &mut t).unwrap();
                        gpt.params().iter().map(|p| p.value().data).collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        for (rank, w) in outs.iter().enumerate() {
            assert_eq!(w.len(), w_ref.len(), "rank {rank}: nº de params");
            for (pi, (a, b)) in w.iter().zip(&w_ref).enumerate() {
                for (j, (&x, &y)) in a.iter().zip(b).enumerate() {
                    assert!(
                        (x - y).abs() < 1e-6,
                        "rank {rank} param {pi}[{j}]: distribuído {x} vs lote-completo {y}"
                    );
                }
            }
        }
    }

    fn n_params(g: &Gpt) -> usize {
        g.params().iter().map(|p| p.shape().iter().product::<usize>()).sum()
    }

    #[test]
    fn tied_tem_menos_d_vocab_mais_vocab_parametros_e_sem_head_no_state() {
        let (v, d) = (11, 8);
        let untied = Gpt::new(v, d, 6, 16, 2, 2, &mut Rng::new(3));
        let tied = Gpt::new_tied(v, d, 6, 16, 2, 2, &mut Rng::new(3));
        assert!(tied.is_tied() && !untied.is_tied());
        assert_eq!(n_params(&untied) - n_params(&tied), d * v + v);
        assert!(tied.state().iter().all(|(k, _)| !k.starts_with("head.")));
        assert_eq!(tied.forward(&[1, 2, 3]).shape(), vec![3, v]);
        // O caminho não partilhado mantém os pesos de sempre para a mesma seed.
        assert_eq!(untied.state(), Gpt::new(v, d, 6, 16, 2, 2, &mut Rng::new(3)).state());
    }

    /// Com forma GPT-2 small, a contagem é a do modelo publicado: 124 439 808.
    #[test]
    fn gpt2_small_tied_tem_124_439_808_parametros() {
        let (v, d, ctx, hidden, layers) = (50_257usize, 768usize, 1024usize, 3072usize, 12usize);
        // Contagem analítica (construir o modelo real custaria ~1 GB de f64 num teste).
        let block = 4 * (d * d + d) + (d * hidden + hidden) + (hidden * d + d) + 2 * (2 * d);
        let total = v * d + ctx * d + layers * block + 2 * d;
        assert_eq!(total, 124_439_808);
        // E a contagem analítica casa com a do modelo construído, numa forma pequena.
        let (v, d, ctx, hidden, layers) = (13, 8, 5, 32, 3);
        let block = 4 * (d * d + d) + (d * hidden + hidden) + (hidden * d + d) + 2 * (2 * d);
        let g = Gpt::new_tied(v, d, ctx, hidden, 2, layers, &mut Rng::new(0));
        assert_eq!(n_params(&g), v * d + ctx * d + layers * block + 2 * d);
    }

    /// O gradiente da tabela partilhada soma o lookup e a cabeça: verificado por diferenças
    /// finitas centrais sobre TODAS as entradas de `tok.table`. A tolerância (1e-4, 100× mais
    /// apertada que a da suite) cobre o ruído do resto do bloco — o modelo não partilhado dá o
    /// mesmo ~1e-5 —, mas faltar o caminho da cabeça daria um erro da ordem do próprio gradiente.
    #[test]
    fn gradcheck_gpt_tied_head() {
        let worst = max_table_grad_error(&Gpt::new_tied(5, 4, 4, 8, 2, 1, &mut Rng::new(11)));
        assert!(worst < 1e-4, "tied tok.table: worst relative error {worst:e}");
    }

    /// Maior erro relativo `|analítico − numérico| / (1 + |numérico|)` sobre `tok.table`.
    fn max_table_grad_error(g: &Gpt) -> f64 {
        let mut worst = 0.0f64;
        let (ids, targets) = ([0usize, 3, 1, 4], [3usize, 1, 4, 2]);
        let loss = |g: &Gpt| ag::cross_entropy(&g.forward(&ids), &targets);
        for p in g.params() {
            p.zero_grad();
        }
        let l = loss(g);
        ag::backward(&l);
        let table = g.tok.table.clone();
        let analytic = table.grad();
        let w0 = table.value();
        let h = 1e-5;
        for k in 0..w0.data.len() {
            let mut wp = w0.clone();
            wp.data[k] += h;
            table.set_value(wp);
            let lp = loss(g).value().data[0];
            let mut wm = w0.clone();
            wm.data[k] -= h;
            table.set_value(wm);
            let lm = loss(g).value().data[0];
            let num = (lp - lm) / (2.0 * h);
            let a = analytic.data[k];
            worst = worst.max((a - num).abs() / (1.0 + num.abs()));
        }
        table.set_value(w0);
        worst
    }


    fn mean_std(t: &crate::linalg::Tensor) -> (f64, f64) {
        let n = t.data.len() as f64;
        let m = t.data.iter().sum::<f64>() / n;
        (m, (t.data.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / n).sqrt())
    }

    #[test]
    fn init_gpt2_tem_as_desvios_padrao_do_gpt2() {
        let layers = 4;
        let g = Gpt::new_tied(500, 64, 32, 256, 4, layers, &mut Rng::new(1));
        g.init_gpt2(&mut Rng::new(2));
        let st: std::collections::HashMap<_, _> = g.state().into_iter().collect();
        let residual = 0.02 / ((2 * layers) as f64).sqrt();
        for (k, want) in [
            ("tok.table", 0.02),
            ("pos.table", 0.02),
            ("blocks.0.wq.w", 0.02),
            ("blocks.3.fc1.w", 0.02),
            ("blocks.0.wo.w", residual),
            ("blocks.3.fc2.w", residual),
        ] {
            let (m, s) = mean_std(&st[k]);
            assert!(m.abs() < 0.1 * want && (s / want - 1.0).abs() < 0.05, "{k}: mean {m}, std {s}, want {want}");
        }
        assert!(st["blocks.2.fc1.b"].data.iter().all(|&x| x == 0.0));
        assert!(st["blocks.1.ln2.gamma"].data.iter().all(|&x| x == 1.0));
        assert!(st["lnf.beta"].data.iter().all(|&x| x == 0.0));
    }

    /// A razão de ser: com a inicialização do GPT-2 e a cabeça partilhada, a loss inicial fica
    /// perto de ln(vocab) (a previsão uniforme); com a uniforme ±0,1, fica bem acima.
    #[test]
    fn init_gpt2_da_loss_inicial_perto_de_ln_vocab() {
        let v = 1000;
        let ids: Vec<usize> = (0..33).map(|i| (i * 37) % v).collect();
        let loss = |g: &Gpt| ag::cross_entropy(&g.forward(&ids[..32]), &ids[1..]).value().data[0];
        let g = Gpt::new_tied(v, 64, 32, 256, 4, 2, &mut Rng::new(3));
        let before = loss(&g);
        g.init_gpt2(&mut Rng::new(4));
        let after = loss(&g);
        let ln_v = (v as f64).ln();
        assert!((after - ln_v).abs() < 0.1, "gpt2 init: loss {after}, ln V {ln_v}");
        assert!(before > after, "uniform init {before} should start above gpt2 init {after}");
    }

}
