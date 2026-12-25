//! O treino dos modelos deste módulo: um só ciclo para o [`Gpt`], o [`Llama`] e o [`Classifier`]
//! (AEP-0053).
//!
//! Havia um ciclo por modelo e por formato de dados, cada um com a sua validação, e o que um
//! recusava com uma causa o outro deixava rebentar a meio. Aqui valida-se tudo antes de tocar no
//! modelo ([`train`]): um `Err` deixa os pesos exactamente como estavam.

use super::{Classifier, Gpt, Llama, LoraSpec};
use crate::autograd::{self as ag, Var};
use crate::optim::Adam;
use crate::random::Rng;

/// A semente do acaso do treino quando ninguém dá outra.
pub const DEFAULT_SEED: u64 = 1234;

/// Os dados de um treino. A forma decide a loss.
#[derive(Clone, Debug)]
pub enum Examples {
    /// Um corpus de ids: prever o próximo token.
    Tokens(Vec<usize>),
    /// Pares (prompt, resposta): só os tokens da resposta contam na loss.
    Pairs(Vec<(Vec<usize>, Vec<usize>)>),
    /// Pares (ids, rótulo): classificar pelo último token.
    Labels(Vec<(Vec<usize>, usize)>),
}

/// Quanto treinar.
#[derive(Clone, Copy, Debug)]
pub enum Budget {
    /// Passos do optimizador.
    Steps(usize),
    /// Voltas completas aos dados.
    Epochs(usize),
}

/// Que pesos treinar.
#[derive(Clone, Copy, Debug)]
pub enum Method {
    Full,
    Lora(LoraSpec),
}

/// O que um [`train`] faz, por esta ordem: valida, copia `from`, aplica `method`, treina, mede `val`.
pub struct Config<'a> {
    pub from: Option<Learner<'a>>,
    /// `None` treina o que o modelo tem activo.
    pub method: Option<Method>,
    pub data: &'a Examples,
    pub val: Option<&'a Examples>,
    pub budget: Budget,
    pub lr: f64,
    pub seed: u64,
}

/// O resultado de um [`train`].
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub first_loss: f64,
    /// A média da última volta aos dados.
    pub final_loss: f64,
    pub steps: usize,
    /// Voltas completas.
    pub epochs: usize,
    /// Exactidão nos dados de TREINO (só o [`Classifier`]).
    pub accuracy: Option<f64>,
    pub val_loss: Option<f64>,
    pub val_accuracy: Option<f64>,
}

/// Um modelo que se treina.
#[derive(Clone, Copy)]
pub enum Learner<'a> {
    Gpt(&'a Gpt),
    Llama(&'a Llama),
    Classifier(&'a Classifier),
}

/// Um termo da loss: uma janela do corpus, ou um exemplo.
#[derive(Clone, Copy)]
enum Sample<'a> {
    Window(&'a [usize]),
    Pair(&'a [usize], &'a [usize]),
    Label(&'a [usize], usize),
}

impl Learner<'_> {
    fn name(&self) -> &'static str {
        match self {
            Learner::Gpt(_) => "Gpt",
            Learner::Llama(_) => "Llama",
            Learner::Classifier(_) => "Classifier",
        }
    }

    fn vocab(&self) -> usize {
        match self {
            Learner::Gpt(g) => g.vocab,
            Learner::Llama(m) => m.vocab,
            Learner::Classifier(c) => c.body.vocab,
        }
    }

    fn block_size(&self) -> usize {
        match self {
            Learner::Gpt(g) => g.block_size,
            Learner::Llama(m) => m.block_size,
            Learner::Classifier(c) => c.body.block_size,
        }
    }

    fn params(&self) -> Vec<Var> {
        match self {
            Learner::Gpt(g) => g.params(),
            Learner::Llama(m) => m.params(),
            Learner::Classifier(c) => c.params(),
        }
    }

    /// O `Gpt` onde o LoRA se aplica. O `Llama` não o tem.
    fn lora_body(&self) -> Option<&Gpt> {
        match self {
            Learner::Gpt(g) => Some(g),
            Learner::Classifier(c) => Some(&c.body),
            Learner::Llama(_) => None,
        }
    }

    /// Os números que definem a arquitectura, com o nome para a mensagem de erro.
    fn shape(&self) -> Vec<(&'static str, usize)> {
        fn body(g: &Gpt) -> Vec<(&'static str, usize)> {
            vec![
                ("vocab_size", g.vocab),
                ("embedding_dim", g.d),
                ("block_size", g.block_size),
                ("hidden_dim", g.hidden()),
                ("heads", g.heads),
                ("layers", g.n_layers),
                ("tied head", usize::from(g.is_tied())),
            ]
        }
        match self {
            Learner::Gpt(g) => body(g),
            Learner::Classifier(c) => {
                let mut s = body(&c.body);
                s.push(("num_classes", c.num_classes));
                s
            }
            Learner::Llama(m) => vec![
                ("vocab_size", m.vocab),
                ("d", m.d),
                ("block_size", m.block_size),
                ("hidden", m.hidden()),
                ("n_heads", m.n_heads),
                ("n_kv_heads", m.n_kv_heads),
                ("n_layers", m.n_layers()),
            ],
        }
    }

    /// `true` se os dois são o MESMO modelo, e não dois iguais.
    fn same(&self, other: &Learner) -> bool {
        match (self, other) {
            (Learner::Gpt(a), Learner::Gpt(b)) => std::ptr::eq(*a, *b),
            (Learner::Llama(a), Learner::Llama(b)) => std::ptr::eq(*a, *b),
            (Learner::Classifier(a), Learner::Classifier(b)) => std::ptr::eq(*a, *b),
            _ => false,
        }
    }

    /// `src` tem de ser do mesmo tipo (E0531) e arquitectura (E0562).
    fn check_from(&self, src: &Learner, ctx: &str) -> Result<(), String> {
        if self.name() != src.name() {
            return Err(format!(
                "E0531: {ctx}: `from` must be a {}, like the model being trained, got a {}",
                self.name(),
                src.name()
            ));
        }
        match self.shape().into_iter().zip(src.shape()).find(|(a, b)| a != b) {
            Some(((what, mine), (_, theirs))) => Err(format!(
                "E0562: {ctx}: `from` has another architecture: {what} is {theirs}, but the model being \
                 trained has {mine}: build both with the same dimensions"
            )),
            None => Ok(()),
        }
    }

    /// Copia o estado de `src`, já verificado por [`Learner::check_from`]. `src` não muda.
    fn copy_from(&self, src: &Learner) -> Result<(), String> {
        match (self, src) {
            (Learner::Gpt(a), Learner::Gpt(b)) => a.copy_weights(b),
            (Learner::Llama(a), Learner::Llama(b)) => {
                a.load_state(&b.state().into_iter().collect());
                Ok(())
            }
            (Learner::Classifier(a), Learner::Classifier(b)) => {
                a.body.copy_weights(&b.body)?;
                a.head.load_state(&b.head.state("head").into_iter().collect(), "head");
                Ok(())
            }
            _ => Err("E0531: `from` must be a model of the same kind".to_string()),
        }
    }

    /// Valida os dados contra o modelo (E0531 a forma, E0534 o domínio). `what` diz de quem se
    /// queixa a mensagem.
    pub fn check_data(&self, data: &Examples, what: &str) -> Result<(), String> {
        let (vocab, block) = (self.vocab(), self.block_size());
        let in_vocab = |ids: &[usize], at: &str| match ids.iter().find(|&&t| t >= vocab) {
            Some(bad) => Err(format!("E0534: {what}: {at}token id {bad} is out of vocabulary (vocab_size = {vocab})")),
            None => Ok(()),
        };
        let too_long = |i: usize, n: String, max: String| {
            Err(format!(
                "E0534: {what}: example {i} has {n}, but the model sees at most {max}: shorten it, or \
                 build the model with a larger block_size"
            ))
        };
        match (self, data) {
            (Learner::Gpt(_) | Learner::Llama(_), Examples::Tokens(ids)) => {
                if ids.len() < 2 {
                    return Err(format!(
                        "E0534: {what} needs at least 2 token ids (a token and the next one to predict), \
                         got {}: pass a longer sequence",
                        ids.len()
                    ));
                }
                in_vocab(ids, "")
            }
            (Learner::Gpt(_) | Learner::Llama(_), Examples::Pairs(pairs)) => {
                if pairs.is_empty() {
                    return Err(format!("E0534: {what}: the list of examples must not be empty"));
                }
                for (i, (prompt, response)) in pairs.iter().enumerate() {
                    if prompt.is_empty() || response.is_empty() {
                        return Err(format!("E0534: {what}: example {i}: prompt and response must not be empty"));
                    }
                    let n = prompt.len() + response.len();
                    if n > block + 1 {
                        return too_long(
                            i,
                            format!("{n} tokens (prompt {} + response {})", prompt.len(), response.len()),
                            format!("block_size + 1 = {}", block + 1),
                        );
                    }
                    in_vocab(prompt, &format!("example {i}: "))?;
                    in_vocab(response, &format!("example {i}: "))?;
                }
                Ok(())
            }
            (Learner::Classifier(c), Examples::Labels(examples)) => {
                if examples.is_empty() {
                    return Err(format!("E0534: {what}: the list of examples must not be empty"));
                }
                let classes = c.num_classes;
                for (i, (ids, label)) in examples.iter().enumerate() {
                    if ids.is_empty() {
                        return Err(format!("E0534: {what}: example {i}: ids must not be empty"));
                    }
                    if *label >= classes {
                        return Err(format!(
                            "E0534: {what}: example {i}: label {label} is out of range: the model has \
                             num_classes = {classes} (labels 0 to {}): fix the label, or build the \
                             classifier with more classes",
                            classes - 1
                        ));
                    }
                    if ids.len() > block {
                        return too_long(i, format!("{} tokens", ids.len()), format!("block_size = {block}"));
                    }
                    in_vocab(ids, &format!("example {i}: "))?;
                }
                Ok(())
            }
            _ => Err(format!("E0531: {what}: these examples are not for a {}", self.name())),
        }
    }

    /// Os dados em lotes: um por passo, e uma volta a todos é uma época. No próximo token cada lote
    /// é uma janela; nos exemplos há um lote só, com todos.
    fn batches<'d>(&self, data: &'d Examples) -> Vec<Vec<Sample<'d>>> {
        match data {
            Examples::Tokens(ids) => {
                super::windows(ids, self.block_size()).into_iter().map(|w| vec![Sample::Window(w)]).collect()
            }
            Examples::Pairs(p) => vec![p.iter().map(|(a, b)| Sample::Pair(a, b)).collect()],
            Examples::Labels(l) => vec![l.iter().map(|(ids, y)| Sample::Label(ids, *y)).collect()],
        }
    }

    fn logits(&self, ids: &[usize], training: bool, rng: &mut Rng) -> Var {
        match self {
            Learner::Gpt(g) => g.forward_impl(ids, training, rng),
            Learner::Llama(m) => m.forward(ids), // não tem dropout
            Learner::Classifier(c) => c.class_logits(ids, training, rng),
        }
    }

    fn loss(&self, s: &Sample, training: bool, rng: &mut Rng) -> Var {
        match *s {
            Sample::Window(w) => {
                ag::cross_entropy(&self.logits(&w[..w.len() - 1], training, rng), &w[1..])
            }
            Sample::Pair(prompt, response) => {
                let full = [prompt, response].concat();
                let targets = &full[1..];
                // A posição i prevê full[i+1]: conta só quando esse alvo é da resposta.
                let mask: Vec<bool> = (0..targets.len()).map(|i| i + 1 >= prompt.len()).collect();
                ag::cross_entropy_masked(&self.logits(&full[..full.len() - 1], training, rng), targets, &mask)
            }
            Sample::Label(ids, label) => {
                // Só o último token classifica: a sua representação vê a sequência toda.
                let mask: Vec<bool> = (1..=ids.len()).map(|i| i == ids.len()).collect();
                ag::cross_entropy_masked(&self.logits(ids, training, rng), &vec![label; ids.len()], &mask)
            }
        }
    }

    /// A média da loss sobre os dados, sem *dropout*.
    fn mean_loss(&self, data: &Examples) -> f64 {
        let samples: Vec<Sample> = self.batches(data).concat();
        let mut rng = Rng::new(0); // sem dropout não é usado
        let sum: f64 = samples.iter().map(|s| self.loss(s, false, &mut rng).value().data[0]).sum();
        sum / samples.len() as f64
    }

    fn accuracy(&self, data: &Examples) -> Option<f64> {
        let (Learner::Classifier(c), Examples::Labels(l)) = (self, data) else { return None };
        let right = l.iter().filter(|(ids, label)| c.predict(ids) == *label).count();
        Some(right as f64 / l.len() as f64)
    }

    /// O ciclo. O passo `k` treina no lote `k mod n`, por ordem. Devolve a loss do primeiro passo e
    /// a média da última volta (com um lote só, a do último passo).
    pub(super) fn run(&self, data: &Examples, steps: usize, lr: f64, seed: u64) -> (f64, f64) {
        let batches = self.batches(data);
        let n = batches.len();
        let tail = steps.min(n);
        let mut opt = Adam::new(self.params(), lr);
        let mut rng = Rng::new(seed);
        let (mut first, mut tail_sum) = (0.0, 0.0);
        for k in 0..steps {
            opt.zero_grad();
            let batch = &batches[k % n];
            let terms = batch.iter().map(|s| self.loss(s, true, &mut rng)).collect::<Vec<_>>();
            let Some(sum) = terms.into_iter().reduce(|a, b| ag::add(&a, &b)) else { break };
            let loss = ag::scale(&sum, 1.0 / batch.len() as f64);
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
        (first, if tail == 0 { 0.0 } else { tail_sum / tail as f64 })
    }
}

/// Treina `m`. `ctx` é o nome de quem chamou, para as mensagens.
pub fn train(m: Learner, cfg: &Config, ctx: &str) -> Result<Report, String> {
    // 1. Validar tudo. Daqui até ao passo 2 nada muda no modelo.
    m.check_data(cfg.data, &format!("{ctx}: `data`"))?;
    if let Some(val) = cfg.val {
        if std::mem::discriminant(val) != std::mem::discriminant(cfg.data) {
            return Err(format!("E0531: {ctx}: `val` must have the same shape as `data`"));
        }
        m.check_data(val, &format!("{ctx}: `val`"))?;
    }
    let per_epoch = m.batches(cfg.data).len();
    let steps = match cfg.budget {
        Budget::Steps(n) => n,
        Budget::Epochs(n) => n
            .checked_mul(per_epoch)
            .ok_or_else(|| format!("E0534: {ctx}: `epochs` is too large: {n} epochs of {per_epoch} steps"))?,
    };
    let from = cfg.from.filter(|src| !m.same(src));
    if let Some(src) = &from {
        m.check_from(src, ctx)?;
    }
    if let Some(method) = &cfg.method {
        // O LoRA que conta é o que o modelo vai ter depois do `from`.
        let start = from.as_ref().unwrap_or(&m);
        match (start.lora_body(), method) {
            (Some(body), Method::Lora(spec)) => body.check_lora(spec, ctx)?,
            (Some(body), Method::Full) => {
                if let Some((rank, alpha)) = body.lora_config() {
                    return Err(format!(
                        "E0534: {ctx}: `method: gpt.full()` cannot train a model with LoRA active \
                         (rank {rank}, alpha {alpha}): its base weights are frozen, and merging the \
                         adapters is not supported: use a model without LoRA, or leave `method` out to \
                         keep training the adapters"
                    ));
                }
            }
            (None, Method::Lora(_)) => return Err(format!("E0534: {ctx}: {}", NO_LORA_IN_LLAMA)),
            (None, Method::Full) => {}
        }
    }

    // 2. Pesos de partida, 3. método.
    if let Some(src) = &from {
        m.copy_from(src)?;
    }
    if let (Some(Method::Lora(spec)), Some(body)) = (&cfg.method, m.lora_body()) {
        body.apply_lora(spec, ctx)?;
    }

    // 4. Treinar, 5. medir.
    let (first_loss, final_loss) = m.run(cfg.data, steps, cfg.lr, cfg.seed);
    Ok(Report {
        first_loss,
        final_loss,
        steps,
        epochs: steps / per_epoch,
        accuracy: m.accuracy(cfg.data),
        val_loss: cfg.val.map(|v| m.mean_loss(v)),
        val_accuracy: cfg.val.and_then(|v| m.accuracy(v)),
    })
}

/// O `Llama` não tem adaptadores.
pub const NO_LORA_IN_LLAMA: &str =
    "LoRA is not available for a Llama: use `method: gpt.full()`, or leave `method` out";

#[cfg(test)]
mod tests {
    use super::*;

    fn gpt(seed: u64) -> Gpt {
        Gpt::new(8, 8, 4, 16, 2, 2, &mut Rng::new(seed))
    }
    fn weights(m: &Gpt) -> Vec<Vec<f64>> {
        m.state().into_iter().chain(m.lora_state()).map(|(_, t)| t.data).collect()
    }
    fn base(m: &Gpt) -> Vec<Vec<f64>> {
        m.state().into_iter().map(|(_, t)| t.data).collect()
    }
    fn lora(rank: usize, dropout: f64) -> Method {
        Method::Lora(LoraSpec { rank, alpha: 4.0, dropout, seed: 0 })
    }
    fn cfg(data: &Examples) -> Config<'_> {
        Config { from: None, method: None, data, val: None, budget: Budget::Steps(3), lr: 0.05, seed: DEFAULT_SEED }
    }
    fn tokens() -> Examples {
        Examples::Tokens(vec![0, 1, 2, 3, 4, 5, 6, 7, 0, 1])
    }

    #[test]
    fn com_lora_a_base_fica_igual_bit_a_bit() {
        // Nos três formatos e com dropout: só os adaptadores (e a cabeça do classificador) mudam.
        let pares = Examples::Pairs(vec![(vec![1, 2], vec![3]), (vec![4], vec![5, 6])]);
        for data in [tokens(), pares] {
            let g = gpt(1);
            let antes = base(&g);
            let r = train(Learner::Gpt(&g), &Config { method: Some(lora(2, 0.2)), ..cfg(&data) }, "t").unwrap();
            assert_eq!(antes, base(&g));
            assert_eq!(r.steps, 3);
            assert!(g.lora_state().iter().any(|(n, t)| n.ends_with(".b") && t.data.iter().any(|x| *x != 0.0)));
        }
        let c = Classifier::from_gpt(&gpt(1), 2, &mut Rng::new(3)).unwrap();
        let (antes, cabeca) = (base(&c.body), c.head.w.value().data);
        let data = Examples::Labels(vec![(vec![1, 2], 0), (vec![3], 1)]);
        train(Learner::Classifier(&c), &Config { method: Some(lora(2, 0.0)), ..cfg(&data) }, "t").unwrap();
        assert_eq!(antes, base(&c.body));
        assert_ne!(cabeca, c.head.w.value().data);
    }

    #[test]
    fn epochs_sao_voltas_e_steps_sao_passos() {
        let data = tokens(); // 10 ids com block 4: janelas em 0, 4 e a do fim
        let (a, b) = (gpt(1), gpt(1));
        let ra = train(Learner::Gpt(&a), &Config { budget: Budget::Epochs(2), ..cfg(&data) }, "t").unwrap();
        let rb = train(Learner::Gpt(&b), &Config { budget: Budget::Steps(6), ..cfg(&data) }, "t").unwrap();
        assert_eq!((ra.steps, ra.epochs), (6, 2));
        assert_eq!(ra, rb);
        assert_eq!(weights(&a), weights(&b));
        let r = train(Learner::Gpt(&a), &Config { budget: Budget::Steps(5), ..cfg(&data) }, "t").unwrap();
        assert_eq!((r.steps, r.epochs), (5, 1));
        let e = train(Learner::Gpt(&a), &Config { budget: Budget::Epochs(usize::MAX), ..cfg(&data) }, "t");
        assert!(e.unwrap_err().starts_with("E0534"));
    }

    #[test]
    fn from_copia_pesos_e_adaptadores_sem_mudar_a_origem() {
        let data = tokens();
        let origem = gpt(1);
        train(Learner::Gpt(&origem), &Config { method: Some(lora(2, 0.0)), ..cfg(&data) }, "t").unwrap();
        let antes = weights(&origem);
        // continuar numa cópia = continuar no original
        let copia = gpt(9);
        let c = Config { from: Some(Learner::Gpt(&origem)), ..cfg(&data) };
        train(Learner::Gpt(&copia), &c, "t").unwrap();
        assert_eq!(antes, weights(&origem));
        train(Learner::Gpt(&origem), &Config { from: Some(Learner::Gpt(&origem)), ..cfg(&data) }, "t").unwrap();
        assert_eq!(weights(&origem), weights(&copia));
        // uma origem sem LoRA tira o do destino
        train(Learner::Gpt(&copia), &Config { from: Some(Learner::Gpt(&gpt(1))), ..cfg(&data) }, "t").unwrap();
        assert!(!copia.lora_active());
    }

    #[test]
    fn um_erro_deixa_o_modelo_como_estava() {
        let data = tokens();
        let g = gpt(1);
        train(Learner::Gpt(&g), &Config { method: Some(lora(2, 0.0)), ..cfg(&data) }, "t").unwrap();
        let antes = weights(&g);
        let (outra, igual) = (Gpt::new(8, 8, 5, 16, 2, 2, &mut Rng::new(1)), gpt(5));
        let ll = Llama::new(8, 8, 4, 16, 2, 1, 1, &mut Rng::new(1));
        let fora = Examples::Tokens(vec![1, 99]);
        let pares = Examples::Pairs(vec![(vec![1], vec![2])]);
        let casos: Vec<(Config, &str)> = vec![
            (Config { from: Some(Learner::Gpt(&outra)), ..cfg(&data) }, "E0562: t: `from` has another architecture: block_size is 5"),
            (Config { from: Some(Learner::Llama(&ll)), ..cfg(&data) }, "E0531: t: `from` must be a Gpt"),
            (Config { method: Some(lora(3, 0.0)), ..cfg(&data) }, "E0534: t: LoRA is already active with rank 2"),
            (Config { method: Some(Method::Full), ..cfg(&data) }, "E0534: t: `method: gpt.full()` cannot"),
            // um `from` válido não se copia quando outra coisa falha
            (Config { from: Some(Learner::Gpt(&igual)), val: Some(&fora), ..cfg(&data) }, "E0534: t: `val`: token id 99"),
            (Config { val: Some(&pares), ..cfg(&data) }, "E0531: t: `val` must have the same shape"),
        ];
        for (c, frag) in casos {
            let e = train(Learner::Gpt(&g), &c, "t").unwrap_err();
            assert!(e.starts_with(frag), "{e}");
            assert_eq!(antes, weights(&g), "{frag}");
        }
        let e = train(Learner::Llama(&ll), &Config { method: Some(lora(2, 0.0)), ..cfg(&data) }, "t").unwrap_err();
        assert!(e.contains("not available for a Llama"), "{e}");
    }

    #[test]
    fn a_seed_cobre_o_dropout_e_val_nao_o_tem() {
        let data = tokens();
        let corre = |seed: u64| {
            let g = gpt(1);
            let c = Config { method: Some(lora(2, 0.5)), val: Some(&data), budget: Budget::Steps(8), seed, ..cfg(&data) };
            let r = train(Learner::Gpt(&g), &c, "t").unwrap();
            // medir outra vez dá o mesmo: sem dropout
            assert_eq!(r.val_loss, Some(Learner::Gpt(&g).mean_loss(&data)));
            (weights(&g), r)
        };
        assert_eq!(corre(1), corre(1));
        assert_ne!(corre(1).0, corre(2).0);
    }

    #[test]
    fn instrucoes_e_metricas_no_llama_e_no_classificador() {
        let m = Llama::new(8, 8, 6, 16, 2, 1, 1, &mut Rng::new(1));
        let pares = Examples::Pairs(vec![(vec![1, 2], vec![3, 4]), (vec![1, 5], vec![6, 7])]);
        let c = Config { val: Some(&pares), budget: Budget::Epochs(60), ..cfg(&pares) };
        let r = train(Learner::Llama(&m), &c, "t").unwrap();
        assert!(r.final_loss < r.first_loss * 0.5, "{r:?}");
        assert!(r.val_loss.unwrap() < r.first_loss && r.accuracy.is_none() && r.val_accuracy.is_none());

        let clf = Classifier::new(8, 8, 4, 16, 2, 2, &mut Rng::new(1));
        let dados = Examples::Labels(vec![(vec![1, 2], 0), (vec![3, 2], 1)]);
        let c = Config { val: Some(&dados), budget: Budget::Epochs(100), ..cfg(&dados) };
        let r = train(Learner::Classifier(&clf), &c, "t").unwrap();
        assert_eq!((r.accuracy, r.val_accuracy), (Some(1.0), Some(1.0)));
    }
}
