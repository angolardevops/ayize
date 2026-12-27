//! Uma ronda de `ayize bench`: mede cada `fn bench_*` de um ficheiro, uma vez, neste processo.
//!
//! PORQUÊ só uma medição por processo: a disposição da memória, a seed do ASLR e o núcleo onde a
//! thread calhou são os mesmos durante a vida de um processo. Repetir cá dentro dá amostras muito
//! parecidas entre si e um intervalo estreito de mais, que acusa diferenças onde não há. Quem junta
//! rondas de vários processos, e faz a estatística, é o CLI (`bench_run.rs`).
//!
//! O valor que o benchmark devolve passa por `black_box`, e o interpretador não elimina chamadas nem
//! expressões cujo resultado ninguém usa (`tests/bench.rs` guarda-o): o corpo é sempre executado.

use crate::value::{self, Value};
use crate::{call_test, check_imports, gc, lookup, mem, parse_src, try_load, try_load_base};
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

/// Os tamanhos de um `fn bench_x(n)`, quando não se passa `--sizes`.
pub const DEFAULT_SIZES: [i64; 3] = [100, 1000, 10_000];

/// Em quantos lotes se reparte a parte medida. Conta o mais rápido.
///
/// PORQUÊ o mais rápido: o resto da máquina só acrescenta tempo (interrupções, outro núcleo, cache
/// despejada), nunca o tira. Com um só lote, um pico de carga entrava inteiro no resultado: numa máquina
/// ocupada, um atraso de 10 % via-se em 28 de 42 comparações, e com isto em 37. A contrapartida é não
/// contar o trabalho que só acontece de vez em quando, como uma recolha de ciclos mais rara do que um lote.
const BATCHES: u64 = 20;

/// Chamadas da passagem que conta alocações (nunca mais do que as medidas).
const ALLOC_ITERS: u64 = 16;

/// O que medir numa ronda.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Quanto deve durar a parte medida de cada benchmark.
    pub target: Duration,
    /// Só os benchmarks cujo nome contém este texto.
    pub filter: Option<String>,
    /// Vazio: [`DEFAULT_SIZES`].
    pub sizes: Vec<i64>,
    /// O número da ronda: roda a ordem, para que nenhum benchmark corra sempre depois do mesmo.
    pub round: usize,
}

/// A medição de um benchmark.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub ns: f64,
    pub iters: u64,
    /// `(alocações, bytes pedidos)` por iteração; `None` sem o alocador que conta.
    pub allocs: Option<(f64, f64)>,
}

/// Um benchmark, com o tamanho se receber um.
#[derive(Clone, Debug)]
pub struct Case {
    pub name: String,
    pub size: Option<i64>,
    pub outcome: Result<Sample, String>,
}

#[derive(Clone, Debug)]
pub struct Round {
    /// Quantos `fn bench_*` tem o ficheiro, antes do filtro.
    pub found: usize,
    /// Quanto custa chamar uma função vazia, em nanossegundos.
    pub call_ns: f64,
    /// Pela ordem do ficheiro, seja qual for a ordem em que correram.
    pub cases: Vec<Case>,
}

/// De onde vem o argumento do benchmark.
#[derive(Clone, Copy)]
enum Input {
    None,
    Size(i64),
    Setup(Option<i64>),
}

/// Mede uma vez cada benchmark de `path`. `Err` é o ficheiro que não carrega; a falha de um benchmark
/// fica no `outcome` dele, e os outros correm na mesma.
pub fn run_round(path: &Path, plan: &Plan) -> Result<Round, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("could not read '{}': {e}", path.display()))?;
    let prog = parse_src(&src)?;
    check_imports(&src, path)?;
    let arity = |name: &str| prog.functions.iter().find(|f| f.name == name).map(|f| f.params.len());

    let mut found = 0;
    let mut todo: Vec<(String, Result<Input, String>)> = Vec::new();
    for f in prog.functions.iter().filter(|f| f.name.starts_with("bench_")) {
        found += 1;
        if plan.filter.as_ref().is_some_and(|w| !f.name.contains(w.as_str())) {
            continue;
        }
        let setup = setup_name(&f.name);
        match inputs(&f.name, f.params.len(), &setup, arity(&setup), plan) {
            Ok(all) => todo.extend(all.into_iter().map(|i| (f.name.clone(), Ok(i)))),
            Err(e) => todo.push((f.name.clone(), Err(e))),
        }
    }

    let empty = try_load("fn empty() { }")?;
    let empty = lookup(&empty, "empty").ok_or("the empty function vanished")?;
    let call_ns = time(&empty, None, plan.target.min(Duration::from_millis(20)))?.0;

    let g = try_load_base(&src, path.parent())?;
    let mut cases: Vec<Option<Case>> = todo.iter().map(|_| None).collect();
    for k in 0..todo.len() {
        let i = (k + plan.round) % todo.len();
        let (name, input) = &todo[i];
        let size = match input {
            Ok(Input::Size(n) | Input::Setup(Some(n))) => Some(*n),
            _ => None,
        };
        let outcome = input.clone().and_then(|input| {
            let find = |n: &str| lookup(&g, n).ok_or_else(|| format!("`{n}` vanished"));
            let setup = match input {
                Input::Setup(_) => Some(find(&setup_name(name))?),
                _ => None,
            };
            measure(name, &find(name)?, setup, input, plan.target)
        });
        cases[i] = Some(Case { name: name.clone(), size, outcome });
    }
    Ok(Round { found, call_ns, cases: cases.into_iter().flatten().collect() })
}

/// `bench_sort` prepara-se em `setup_sort`.
fn setup_name(bench: &str) -> String {
    format!("setup_{}", bench.strip_prefix("bench_").unwrap_or(bench))
}

/// Os argumentos com que um benchmark corre, pelas assinaturas dele e do `setup_*`.
fn inputs(name: &str, params: usize, setup: &str, setup_params: Option<usize>, plan: &Plan) -> Result<Vec<Input>, String> {
    let sizes = || if plan.sizes.is_empty() { DEFAULT_SIZES.to_vec() } else { plan.sizes.clone() };
    match (params, setup_params) {
        (0, None) => Ok(vec![Input::None]),
        (1, None) => Ok(sizes().into_iter().map(Input::Size).collect()),
        (1, Some(0)) => Ok(vec![Input::Setup(None)]),
        (1, Some(1)) => Ok(sizes().into_iter().map(|n| Input::Setup(Some(n))).collect()),
        (0, Some(_)) => Err(format!("`{name}` takes no parameter, so the value of `{setup}` would be ignored")),
        (1, Some(n)) => Err(format!("`{setup}` must take the size or nothing, but it has {n} parameters")),
        (n, _) => Err(format!("a benchmark takes at most one parameter (a size, or the value of `{setup}`), but `{name}` has {n}")),
    }
}

fn measure(name: &str, f: &Value, setup: Option<Value>, input: Input, target: Duration) -> Result<Sample, String> {
    let arg = match (input, setup) {
        (Input::Setup(n), Some(s)) => Some(call_test(s, n.map(Value::Int).into_iter().collect())?),
        (Input::Size(n), _) => Some(Value::Int(n)),
        _ => None,
    };
    let prepared = matches!(input, Input::Setup(_));
    let before = arg.as_ref().filter(|_| prepared).map(value::display);
    // Os ciclos que outro benchmark deixou não são recolhidos na conta deste.
    gc::collect();

    let (ns, iters) = time(f, arg.as_ref(), target)?;
    let k = iters.min(ALLOC_ITERS);
    let (r, n) = mem::count_allocs(|| batch(f, arg.as_ref(), k));
    r?;

    // O valor é o mesmo em todas as iterações: se o corpo o muda, cada uma mede outra coisa.
    if before.is_some() && before != arg.as_ref().map(value::display) {
        return Err(format!(
            "`{name}` changes the value prepared by `{}`, so each iteration would measure something else; work on a copy",
            setup_name(name)
        ));
    }
    let per = |x: u64| x as f64 / k as f64;
    Ok(Sample { ns, iters, allocs: n.map(|(a, b)| (per(a), per(b))) })
}

/// Aquece durante um quinto de `target`, a descobrir quantas iterações cabem nele, e mede-as em lotes.
/// Devolve os nanossegundos por iteração do lote mais rápido, e quantas iterações se mediram ao todo.
fn time(f: &Value, arg: Option<&Value>, target: Duration) -> Result<(f64, u64), String> {
    let warmup = target / 5;
    let start = Instant::now();
    let mut n = 1u64;
    // O lote mais rápido, e não o último: uma interrupção do sistema num só lote fazia o corpo parecer
    // lentíssimo, e media-se uma única iteração.
    let mut per_iter = f64::MAX;
    loop {
        per_iter = per_iter.min(batch(f, arg, n)?.as_nanos().max(1) as f64 / n as f64);
        if start.elapsed() >= warmup {
            break;
        }
        n = n.saturating_mul(2);
    }
    if n == 1 {
        // Só houve um lote, de uma iteração: ou o corpo é lento, ou foi interrompido. O segundo diz qual.
        per_iter = per_iter.min(batch(f, arg, n)?.as_nanos().max(1) as f64);
    }
    let iters = ((target.as_nanos() as f64 / per_iter) as u64).max(1);
    let batches = iters.min(BATCHES);
    let n = iters / batches;
    let mut best = Duration::MAX;
    for _ in 0..batches {
        best = best.min(batch(f, arg, n)?);
    }
    Ok((best.as_nanos() as f64 / n as f64, n * batches))
}

/// `n` chamadas seguidas. Largar o resultado conta: quem o cria também o paga.
fn batch(f: &Value, arg: Option<&Value>, n: u64) -> Result<Duration, String> {
    let start = Instant::now();
    for _ in 0..n {
        black_box(call_test(f.clone(), arg.cloned().into_iter().collect())?);
    }
    Ok(start.elapsed())
}
