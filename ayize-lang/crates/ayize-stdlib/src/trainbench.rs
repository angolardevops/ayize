//! Benchmark de **treino** de referência (ADR-0010, portão G0): mede um passo de treino de um
//! GPT com configuração fixa e produz um JSON versionado — tokens/s, MFU, pico de memória,
//! latência por passo e joules por token.
//!
//! Porquê: sem uma linha de base medida, nenhuma das mudanças de núcleo (dtype, autograd, HAL)
//! consegue provar que melhorou alguma coisa, e nenhuma frase sobre eficiência pode ir para a
//! documentação. Regras deste módulo:
//! - o que não se mede sai `null` com a razão ao lado (nunca uma estimativa disfarçada);
//! - dados e pesos com seed fixa: duas corridas fazem exactamente as mesmas contas;
//! - os passos de aquecimento não entram em nenhuma métrica.

use crate::autograd::{self as ag, Var};
use crate::energy::{self, Meter};
use crate::gpt::Gpt;
use crate::optim::Adam;
use crate::random::Rng;
use std::time::Instant;

/// Versão do formato do JSON. Muda quando um campo muda de significado.
pub const SCHEMA: &str = "ayize.bench.train/1";

/// Configuração de um benchmark (um GPT, um tamanho de lote, um número de passos).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub preset: String,
    pub vocab: usize,
    pub d: usize,
    pub hidden: usize,
    pub heads: usize,
    pub layers: usize,
    /// Tokens de entrada por sequência (contexto).
    pub seq: usize,
    pub batch: usize,
    pub warmup: usize,
    pub steps: usize,
    pub lr: f64,
    pub seed: u64,
    /// Cabeça de saída partilhada com o embedding de tokens (como o GPT-2).
    pub tied: bool,
    /// Inicialização do GPT-2 (N(0; 0,02), residuais escalados) em vez da uniforme por omissão.
    pub gpt2_init: bool,
}

/// Os presets versionados. `tiny` é para a CI (segundos); `small` (~12 M parâmetros) é a linha
/// de base de desenvolvimento.
pub fn preset(name: &str) -> Option<Config> {
    let base = |preset: &str, vocab, d, hidden, heads, layers, seq, batch, steps| Config {
        preset: preset.to_string(),
        vocab,
        d,
        hidden,
        heads,
        layers,
        seq,
        batch,
        warmup: 1,
        steps,
        lr: 1e-3,
        seed: 1234,
        tied: false,
        gpt2_init: false,
    };
    match name {
        "tiny" => Some(base("tiny", 256, 64, 256, 4, 2, 64, 4, 10)),
        "small" => Some(base("small", 2048, 384, 1536, 6, 6, 128, 4, 5)),
        // A forma do GPT-2 small (Radford et al. 2019): 124 439 808 parâmetros com a cabeça
        // partilhada. Batch 1 e poucos passos: com tensores f64 e o autograd actual, um passo
        // a contexto 1024 já ocupa vários GiB e dura minutos no CPU — é uma medição, não treino.
        "gpt2-124m" => Some(Config {
            warmup: 1,
            tied: true,
            gpt2_init: true,
            ..base("gpt2-124m", 50_257, 768, 3072, 12, 12, 1024, 1, 2)
        }),
        _ => None,
    }
}

/// Nomes dos presets, para mensagens de erro.
pub const PRESETS: &[&str] = &["tiny", "small", "gpt2-124m"];

/// Metadados do binário que corre o benchmark (preenchidos pelo CLI).
#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub version: String,
    pub commit: String,
    /// Backend de computação efectivo (ex.: `"cpu"`, ou as features GPU compiladas).
    pub backend: String,
}

/// Energia medida durante os passos cronometrados.
#[derive(Debug, Clone)]
pub struct Energy {
    pub source: String,
    pub scope: String,
    pub domains: Vec<energy::Domain>,
    /// Fontes/dispositivos presentes mas não medidos, com a razão (não entram na soma).
    pub unavailable: Vec<String>,
}

/// O resultado de uma corrida. Os `Option` são `null` no JSON, com a razão em `*_note`.
#[derive(Debug, Clone)]
pub struct Report {
    pub config: Config,
    pub meta: Meta,
    pub params: usize,
    pub params_non_embedding: usize,
    pub tokens_per_step: usize,
    pub step_ms: Vec<f64>,
    pub flops_per_token: f64,
    pub peak_flops: Option<f64>,
    pub peak_rss_bytes: Option<u64>,
    pub energy: Result<Energy, String>,
    pub loss_first: f64,
    pub loss_last: f64,
}

impl Report {
    pub fn total_s(&self) -> f64 {
        self.step_ms.iter().sum::<f64>() / 1e3
    }
    pub fn tokens(&self) -> usize {
        self.tokens_per_step * self.step_ms.len()
    }
    pub fn tokens_s(&self) -> f64 {
        self.tokens() as f64 / self.total_s()
    }
    pub fn achieved_flops(&self) -> f64 {
        self.flops_per_token * self.tokens_s()
    }
    /// MFU só existe se o pico do device for conhecido (passado pelo utilizador).
    pub fn mfu(&self) -> Option<f64> {
        self.peak_flops.map(|p| self.achieved_flops() / p)
    }
    pub fn joules(&self) -> Option<f64> {
        self.energy
            .as_ref()
            .ok()
            .map(|e| energy::total_joules(&e.domains))
    }
    pub fn joules_per_token(&self) -> Option<f64> {
        self.joules().map(|j| j / self.tokens() as f64)
    }
    /// Percentil (0–100) das latências por passo, por posição ordenada (sem interpolação).
    pub fn step_ms_percentile(&self, p: f64) -> f64 {
        let mut v = self.step_ms.clone();
        v.sort_by(f64::total_cmp);
        let i = ((p / 100.0) * (v.len() - 1) as f64).round() as usize;
        v[i.min(v.len() - 1)]
    }

    /// O JSON do relatório (formato [`SCHEMA`]).
    pub fn to_json(&self) -> String {
        let c = &self.config;
        let mut o = Obj::default();
        o.str("schema", SCHEMA);
        o.str("ayize_version", &self.meta.version);
        o.str("commit", &self.meta.commit);
        o.str("os", std::env::consts::OS);
        o.str("arch", std::env::consts::ARCH);
        o.num(
            "threads",
            std::thread::available_parallelism().map_or(1, |n| n.get()) as f64,
        );
        o.str("backend", &self.meta.backend);
        o.str("dtype", "f64");
        let mut cfg = Obj::default();
        cfg.str("preset", &c.preset);
        for (k, v) in [
            ("vocab", c.vocab),
            ("d_model", c.d),
            ("hidden", c.hidden),
            ("heads", c.heads),
            ("layers", c.layers),
            ("seq", c.seq),
            ("batch", c.batch),
            ("warmup_steps", c.warmup),
            ("steps", c.steps),
        ] {
            cfg.num(k, v as f64);
        }
        cfg.num("lr", c.lr);
        cfg.num("seed", c.seed as f64);
        cfg.raw("tied_head", if c.tied { "true" } else { "false" });
        cfg.str("init", if c.gpt2_init { "gpt2" } else { "uniform" });
        o.raw("config", &cfg.finish());
        o.num("params", self.params as f64);
        o.num("params_non_embedding", self.params_non_embedding as f64);
        o.num("tokens_per_step", self.tokens_per_step as f64);
        o.num("tokens_s", self.tokens_s());
        o.num("step_ms_p50", self.step_ms_percentile(50.0));
        o.num("step_ms_p95", self.step_ms_percentile(95.0));
        o.num(
            "step_ms_mean",
            self.total_s() * 1e3 / self.step_ms.len() as f64,
        );
        o.num("flops_per_token", self.flops_per_token);
        o.str(
            "flops_formula",
            if self.config.tied {
                "6*(N_non_embedding + vocab*d_model) + 12*layers*d_model*seq (Kaplan et al. 2020, training; tied head counted as a matmul)"
            } else {
                "6*N_non_embedding + 12*layers*d_model*seq (Kaplan et al. 2020, training)"
            },
        );
        o.num("achieved_flops_s", self.achieved_flops());
        o.opt("peak_flops_s", self.peak_flops);
        o.opt("mfu", self.mfu());
        if self.peak_flops.is_none() {
            o.str(
                "mfu_note",
                "device peak unknown: pass --peak-tflops to compute MFU",
            );
        }
        o.opt("peak_rss_bytes", self.peak_rss_bytes.map(|b| b as f64));
        o.str(
            "peak_rss_note",
            "process-lifetime peak resident memory (host), not device memory",
        );
        o.opt("joules", self.joules());
        o.opt("joules_per_token", self.joules_per_token());
        match &self.energy {
            Ok(e) => {
                let mut en = Obj::default();
                en.str("source", &e.source);
                en.str("scope", &e.scope);
                let mut dom = Obj::default();
                for d in &e.domains {
                    dom.num(&d.name, d.joules);
                }
                en.raw("domains_joules", &dom.finish());
                let list: Vec<String> = e.unavailable.iter().map(|u| quote(u)).collect();
                en.raw("unavailable", &format!("[{}]", list.join(", ")));
                o.raw("energy", &en.finish());
            }
            Err(why) => {
                o.raw("energy", "null");
                o.str("energy_note", why);
            }
        }
        o.num("loss_first", self.loss_first);
        o.num("loss_last", self.loss_last);
        o.finish()
    }
}

/// Corre o benchmark. `peak_flops` é o pico declarado do device (FLOP/s), se conhecido; `meter`
/// é o medidor de energia (ou a razão por que não há).
pub fn run(
    cfg: &Config,
    meta: Meta,
    peak_flops: Option<f64>,
    meter: Result<Meter, String>,
) -> Result<Report, String> {
    if cfg.steps == 0 {
        return Err("steps must be at least 1".into());
    }
    if cfg.heads == 0 || !cfg.d.is_multiple_of(cfg.heads) {
        return Err(format!(
            "d_model {} is not divisible by heads {}",
            cfg.d, cfg.heads
        ));
    }
    if cfg.vocab < 2 || cfg.seq == 0 || cfg.batch == 0 {
        return Err("vocab must be ≥ 2 and seq, batch ≥ 1".into());
    }
    if let Some(p) = peak_flops {
        if !(p.is_finite() && p > 0.0) {
            return Err(format!("peak FLOP/s must be a positive number, got {p}"));
        }
    }
    let mut rng = Rng::new(cfg.seed);
    let gpt = if cfg.tied {
        Gpt::new_tied(
            cfg.vocab, cfg.d, cfg.seq, cfg.hidden, cfg.heads, cfg.layers, &mut rng,
        )
    } else {
        Gpt::new(
            cfg.vocab, cfg.d, cfg.seq, cfg.hidden, cfg.heads, cfg.layers, &mut rng,
        )
    };
    if cfg.gpt2_init {
        gpt.init_gpt2(&mut rng);
    }
    let params_vec = gpt.params();
    let params: usize = params_vec
        .iter()
        .map(|p| p.shape().iter().product::<usize>())
        .sum();
    let embedding = (cfg.vocab + cfg.seq) * cfg.d; // tabelas de lookup: ~0 FLOPs
    let params_non_embedding = params.saturating_sub(embedding);
    // Partilhada, a tabela de tokens também é a cabeça de saída: o matmul `d × vocab` custa o
    // mesmo que uma cabeça própria e conta como tal (como o `estimate_mfu` do nanoGPT).
    let head_matmul = if cfg.tied { cfg.vocab * cfg.d } else { 0 };
    let flops_per_token = 6.0 * (params_non_embedding + head_matmul) as f64
        + 12.0 * (cfg.layers * cfg.d * cfg.seq) as f64;

    let mut opt = Adam::new(params_vec, cfg.lr);
    let mut data = Rng::new(cfg.seed ^ 0x5eed);
    let mut drop_rng = Rng::new(cfg.seed ^ 0xd209);
    let mut step = |opt: &mut Adam| -> f64 {
        opt.zero_grad();
        let mut total: Option<Var> = None;
        for _ in 0..cfg.batch {
            let ids: Vec<usize> = (0..=cfg.seq)
                .map(|_| data.range(0, cfg.vocab as i64) as usize)
                .collect();
            let ce = ag::cross_entropy(
                &gpt.forward_train(&ids[..cfg.seq], &mut drop_rng),
                &ids[1..],
            );
            total = Some(match total {
                None => ce,
                Some(acc) => ag::add(&acc, &ce),
            });
        }
        let loss = match total {
            Some(t) => ag::scale(&t, 1.0 / cfg.batch as f64),
            None => unreachable!("batch ≥ 1 verificado acima"),
        };
        let v = loss.value().data[0];
        ag::backward(&loss);
        opt.step();
        v
    };

    for _ in 0..cfg.warmup {
        step(&mut opt);
    }
    let meter = meter.and_then(|m| m.sample().map(|s| (m, s)));
    let mut step_ms = Vec::with_capacity(cfg.steps);
    let (mut loss_first, mut loss_last) = (0.0, 0.0);
    for k in 0..cfg.steps {
        let t = Instant::now();
        let l = step(&mut opt);
        step_ms.push(t.elapsed().as_secs_f64() * 1e3);
        if k == 0 {
            loss_first = l;
        }
        loss_last = l;
    }
    let energy = meter.and_then(|(m, a)| {
        let b = m.sample()?;
        let domains = m.delta(&a, &b)?;
        Ok(Energy {
            source: m.source(),
            scope: m.scope(),
            unavailable: m.unavailable().to_vec(),
            domains,
        })
    });
    if !loss_last.is_finite() {
        return Err(format!("training diverged (loss = {loss_last})"));
    }

    Ok(Report {
        config: cfg.clone(),
        meta,
        params,
        params_non_embedding,
        tokens_per_step: cfg.batch * cfg.seq,
        step_ms,
        flops_per_token,
        peak_flops,
        peak_rss_bytes: peak_rss_bytes(),
        energy,
        loss_first,
        loss_last,
    })
}

/// Pico de memória residente do processo, em bytes (`getrusage`). `None` fora de unix 64-bit.
#[cfg(all(unix, target_pointer_width = "64"))]
pub fn peak_rss_bytes() -> Option<u64> {
    // `struct rusage` em Linux e macOS 64-bit: dois `struct timeval` (16 B cada) seguidos de
    // 14 `long`; `ru_maxrss` é o primeiro. Só esse campo é lido.
    #[repr(C)]
    struct Rusage {
        utime: [i64; 2],
        stime: [i64; 2],
        maxrss: i64,
        rest: [i64; 13],
    }
    extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut u = Rusage {
        utime: [0; 2],
        stime: [0; 2],
        maxrss: 0,
        rest: [0; 13],
    };
    // SAFETY: `u` tem o tamanho e o alinhamento de `struct rusage` nestas plataformas
    // (verificado acima) e vive durante a chamada; RUSAGE_SELF = 0.
    if unsafe { getrusage(0, &mut u) } != 0 || u.maxrss < 0 {
        return None;
    }
    // macOS reporta bytes; Linux reporta kilobytes.
    let factor = if cfg!(target_os = "macos") { 1 } else { 1024 };
    Some(u.maxrss as u64 * factor)
}

#[cfg(not(all(unix, target_pointer_width = "64")))]
pub fn peak_rss_bytes() -> Option<u64> {
    None
}

/// Construtor mínimo de objectos JSON (ordem de inserção preservada).
#[derive(Default)]
struct Obj {
    parts: Vec<String>,
}

impl Obj {
    fn raw(&mut self, k: &str, v: &str) {
        self.parts.push(format!("{}: {v}", quote(k)));
    }
    fn str(&mut self, k: &str, v: &str) {
        self.raw(k, &quote(v));
    }
    fn num(&mut self, k: &str, v: f64) {
        self.raw(k, &num(v));
    }
    fn opt(&mut self, k: &str, v: Option<f64>) {
        self.raw(k, &v.map_or_else(|| "null".to_string(), num));
    }
    fn finish(self) -> String {
        format!("{{{}}}", self.parts.join(", "))
    }
}

/// Um número JSON. Não-finitos não existem em JSON: saem `null` em vez de texto inválido.
fn num(v: f64) -> String {
    if !v.is_finite() {
        return "null".into();
    }
    if v.fract() == 0.0 && v.abs() < 9e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{self, Json};

    fn quick() -> Config {
        let mut c = preset("tiny").unwrap();
        c.steps = 3;
        c.seq = 16;
        c.batch = 2;
        c
    }

    fn field<'a>(j: &'a Json, k: &str) -> &'a Json {
        match j {
            Json::Object(m) => m
                .iter()
                .find(|(kk, _)| kk == k)
                .map(|(_, v)| v)
                .unwrap_or_else(|| panic!("falta `{k}`")),
            _ => panic!("não é objecto"),
        }
    }

    #[test]
    fn relatorio_e_json_valido_com_campos_do_schema() {
        let r = run(
            &quick(),
            Meta::default(),
            Some(1e12),
            Err("sem sensor (teste)".into()),
        )
        .unwrap();
        assert_eq!(r.step_ms.len(), 3);
        assert!(r.tokens_s() > 0.0);
        let j = json::parse(&r.to_json()).expect("JSON inválido");
        for k in [
            "schema",
            "tokens_s",
            "mfu",
            "peak_rss_bytes",
            "step_ms_p50",
            "step_ms_p95",
            "joules_per_token",
            "commit",
            "dtype",
        ] {
            field(&j, k);
        }
        assert!(matches!(field(&j, "schema"), Json::Str(s) if s == SCHEMA));
        // sem sensor: energia é null COM a razão — nunca um zero.
        assert!(matches!(field(&j, "joules_per_token"), Json::Null));
        assert!(matches!(field(&j, "energy_note"), Json::Str(s) if s.contains("sem sensor")));
        assert!(matches!(field(&j, "mfu"), Json::Num(x) if *x > 0.0));
    }

    #[test]
    fn sem_pico_declarado_mfu_e_null_com_nota() {
        let r = run(&quick(), Meta::default(), None, Err("x".into())).unwrap();
        assert!(r.mfu().is_none());
        let j = json::parse(&r.to_json()).unwrap();
        assert!(matches!(field(&j, "mfu"), Json::Null));
        field(&j, "mfu_note");
    }

    #[test]
    fn deterministico_mesma_seed_mesma_loss() {
        let a = run(&quick(), Meta::default(), None, Err("x".into())).unwrap();
        let b = run(&quick(), Meta::default(), None, Err("x".into())).unwrap();
        assert_eq!(a.loss_first.to_bits(), b.loss_first.to_bits());
        assert_eq!(a.loss_last.to_bits(), b.loss_last.to_bits());
        assert_eq!(a.params, b.params);
    }

    #[test]
    fn flops_por_token_seguem_a_formula() {
        let c = quick();
        let r = run(&c, Meta::default(), None, Err("x".into())).unwrap();
        assert_eq!(r.params_non_embedding, r.params - (c.vocab + c.seq) * c.d);
        let esperado = 6.0 * r.params_non_embedding as f64 + 12.0 * (c.layers * c.d * c.seq) as f64;
        assert_eq!(r.flops_per_token, esperado);
    }

    #[test]
    fn configuracoes_invalidas_sao_erro() {
        let mut c = quick();
        c.steps = 0;
        assert!(run(&c, Meta::default(), None, Err("x".into())).is_err());
        let mut c = quick();
        c.heads = 3; // 64 % 3 != 0
        assert!(run(&c, Meta::default(), None, Err("x".into()))
            .unwrap_err()
            .contains("divisible"));
        assert!(run(&quick(), Meta::default(), Some(-1.0), Err("x".into())).is_err());
        assert!(preset("enorme").is_none());
    }

    #[test]
    fn percentis_e_numeros_json() {
        let mut r = run(&quick(), Meta::default(), None, Err("x".into())).unwrap();
        r.step_ms = vec![5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(r.step_ms_percentile(50.0), 3.0);
        assert_eq!(r.step_ms_percentile(95.0), 5.0);
        assert_eq!(num(f64::NAN), "null");
        assert_eq!(num(3.0), "3");
        assert_eq!(quote("a\"b\n"), "\"a\\\"b\\n\"");
    }

    #[cfg(all(unix, target_pointer_width = "64"))]
    #[test]
    fn pico_de_memoria_e_plausivel() {
        let b = peak_rss_bytes().unwrap();
        assert!(b > 1 << 20 && b < 1 << 40, "{b}");
    }

    #[test]
    fn preset_gpt2_124m_tem_a_forma_do_gpt2_small() {
        let c = preset("gpt2-124m").unwrap();
        assert_eq!(
            (
                c.vocab,
                c.d,
                c.hidden,
                c.heads,
                c.layers,
                c.seq,
                c.tied,
                c.gpt2_init
            ),
            (50_257, 768, 3072, 12, 12, 1024, true, true)
        );
        assert!(PRESETS.contains(&"gpt2-124m"));
    }

    #[test]
    fn cabeca_partilhada_conta_menos_parametros_mas_o_mesmo_matmul() {
        let untied = run(&quick(), Meta::default(), None, Err("x".into())).unwrap();
        let mut c = quick();
        c.tied = true;
        let tied = run(&c, Meta::default(), None, Err("x".into())).unwrap();
        assert_eq!(untied.params - tied.params, c.d * c.vocab + c.vocab);
        // A única diferença de FLOPs é o bias da cabeça própria (6·vocab).
        assert_eq!(
            untied.flops_per_token - tied.flops_per_token,
            6.0 * c.vocab as f64
        );
        assert!(
            tied.to_json().contains("\"tied_head\": true"),
            "{}",
            tied.to_json()
        );
    }
}
