//! Treino **distribuído** — as operações colectivas (Parte 16). `all_reduce`,
//! `all_gather` e `broadcast` são a espinha do data-parallel: cada worker calcula o
//! gradiente no seu *shard* e o `all_reduce` (média) combina-os antes do passo. Aqui o
//! "transporte" é em processo (vetores); num cluster seria MPI/NCCL/sockets, mas o
//! **algoritmo** colectivo e a sua correção (data-parallel ≡ full-batch) são reais e
//! testados, incluindo com threads. Sem dependências.

use crate::codes::Code;

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", Code::E0531.as_str())
}

/// A operação de redução.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Sum,
    Mean,
    Max,
    Min,
}

impl Op {
    pub fn parse(s: &str) -> Result<Op, String> {
        match s {
            "sum" => Ok(Op::Sum),
            "mean" => Ok(Op::Mean),
            "max" => Ok(Op::Max),
            "min" => Ok(Op::Min),
            other => Err(e(format!("unknown reduce op `{other}` (use sum/mean/max/min)"))),
        }
    }
}

/// **all-reduce**: reduz elemento-a-elemento os buffers de todos os workers e devolve o
/// resultado (que, num cluster, cada rank receberia). Todos os shards têm de ter o mesmo
/// comprimento.
pub fn all_reduce(shards: &[Vec<f64>], op: Op) -> Result<Vec<f64>, String> {
    let first = shards.first().ok_or_else(|| e("all_reduce needs at least one shard"))?;
    let n = first.len();
    if shards.iter().any(|s| s.len() != n) {
        return Err(e("all_reduce: all shards must have the same length"));
    }
    let mut out = match op {
        Op::Sum | Op::Mean => vec![0.0f64; n],
        Op::Max => vec![f64::NEG_INFINITY; n],
        Op::Min => vec![f64::INFINITY; n],
    };
    for s in shards {
        for (o, &v) in out.iter_mut().zip(s) {
            match op {
                Op::Sum | Op::Mean => *o += v,
                Op::Max => *o = o.max(v),
                Op::Min => *o = o.min(v),
            }
        }
    }
    if op == Op::Mean {
        let k = shards.len() as f64;
        for o in &mut out {
            *o /= k;
        }
    }
    Ok(out)
}

/// **all-gather**: concatena os buffers de todos os workers (cada rank fica com tudo).
pub fn all_gather(shards: &[Vec<f64>]) -> Vec<f64> {
    shards.iter().flatten().copied().collect()
}

/// **broadcast**: o buffer do `root` passa a ser o de todos (devolve uma cópia).
pub fn broadcast(shards: &[Vec<f64>], root: usize) -> Result<Vec<f64>, String> {
    shards.get(root).cloned().ok_or_else(|| e(format!("broadcast root {root} out of range")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colectivas_basicas() {
        let shards = vec![vec![1.0, 2.0, 3.0], vec![3.0, 2.0, 1.0]];
        assert_eq!(all_reduce(&shards, Op::Sum).unwrap(), vec![4.0, 4.0, 4.0]);
        assert_eq!(all_reduce(&shards, Op::Mean).unwrap(), vec![2.0, 2.0, 2.0]);
        assert_eq!(all_reduce(&shards, Op::Max).unwrap(), vec![3.0, 2.0, 3.0]);
        assert_eq!(all_reduce(&shards, Op::Min).unwrap(), vec![1.0, 2.0, 1.0]);
        assert_eq!(all_gather(&shards), vec![1.0, 2.0, 3.0, 3.0, 2.0, 1.0]);
        assert_eq!(broadcast(&shards, 1).unwrap(), vec![3.0, 2.0, 1.0]);
        assert!(all_reduce(&[vec![1.0], vec![1.0, 2.0]], Op::Sum).is_err()); // formas diferentes
    }

    // Gradiente da regressão linear (escalar w, sem viés): loss = média((w·x - y)^2).
    // dL/dw = média( 2·x·(w·x - y) ). Devolve (soma_grad, n) para combinar entre shards.
    fn grad_sum(w: f64, xs: &[f64], ys: &[f64]) -> (f64, usize) {
        let g: f64 = xs.iter().zip(ys).map(|(&x, &y)| 2.0 * x * (w * x - y)).sum();
        (g, xs.len())
    }

    #[test]
    fn data_parallel_equivale_a_full_batch() {
        // Dados ordenados (shards com distribuições diferentes — o caso que apanha bugs).
        let xs: Vec<f64> = (0..12).map(|i| i as f64 * 0.1).collect();
        let ys: Vec<f64> = xs.iter().map(|&x| 3.0 * x + 0.5).collect();
        let lr = 0.05;

        // (a) full-batch: um só processo sobre todos os dados.
        let mut w_full = 0.0f64;
        for _ in 0..200 {
            let (g, n) = grad_sum(w_full, &xs, &ys);
            w_full -= lr * (g / n as f64);
        }

        // (b) data-parallel: 3 workers, cada um com 1/3 dos dados; all-reduce do gradiente.
        let mut w_dp = 0.0f64;
        let shards: Vec<(Vec<f64>, Vec<f64>)> =
            (0..3).map(|k| (xs[k * 4..k * 4 + 4].to_vec(), ys[k * 4..k * 4 + 4].to_vec())).collect();
        for _ in 0..200 {
            // cada worker: gradiente local; depois all-reduce (soma de grad e de n).
            let locals: Vec<Vec<f64>> = shards
                .iter()
                .map(|(sx, sy)| {
                    let (g, n) = grad_sum(w_dp, sx, sy);
                    vec![g, n as f64]
                })
                .collect();
            let red = all_reduce(&locals, Op::Sum).unwrap();
            w_dp -= lr * (red[0] / red[1]); // grad médio global == grad full-batch
        }
        assert!((w_full - w_dp).abs() < 1e-5, "data-parallel divergiu: {w_full} vs {w_dp}");
    }

    #[test]
    fn data_parallel_com_shards_desiguais() {
        // Shards de tamanhos DIFERENTES (5/4/3): a soma-e-divide tem de dar o full-batch.
        // Uma implementação ingénua (média-das-médias) FALHARIA aqui — é o que torna a
        // propriedade load-bearing.
        let xs: Vec<f64> = (0..12).map(|i| i as f64 * 0.1).collect();
        let ys: Vec<f64> = xs.iter().map(|&x| 3.0 * x + 0.5).collect();
        let lr = 0.05;
        let bounds = [(0usize, 5usize), (5, 9), (9, 12)]; // 5 + 4 + 3 = 12

        let mut w_full = 0.0f64;
        let mut w_dp = 0.0f64;
        for _ in 0..200 {
            let (gf, nf) = grad_sum(w_full, &xs, &ys);
            w_full -= lr * (gf / nf as f64);

            let locals: Vec<Vec<f64>> = bounds
                .iter()
                .map(|&(a, b)| {
                    let (g, n) = grad_sum(w_dp, &xs[a..b], &ys[a..b]);
                    vec![g, n as f64]
                })
                .collect();
            let red = all_reduce(&locals, Op::Sum).unwrap();
            w_dp -= lr * (red[0] / red[1]);
        }
        assert!((w_full - w_dp).abs() < 1e-5, "shards desiguais divergiram: {w_full} vs {w_dp}");
    }

    #[test]
    fn all_reduce_com_threads_reais() {
        // Cada shard é produzido por um thread separado; o all-reduce combina-os.
        let parts: Vec<Vec<f64>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|k| s.spawn(move || vec![k as f64, (k * k) as f64, 1.0]))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // soma: [0+1+2+3, 0+1+4+9, 4] = [6, 14, 4]
        assert_eq!(all_reduce(&parts, Op::Sum).unwrap(), vec![6.0, 14.0, 4.0]);
    }
}
