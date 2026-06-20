//! Estratégias de **descodificação** de LLMs — as operações que transformam os
//! *logits* da última posição num token. São o coração da geração de texto e, até aqui,
//! estavam presas dentro do `gpt`/`llama`; expô-las torna-as compostáveis em `.az`.
//!
//! Tudo determinístico dado o `seed` (pilar de reprodutibilidade): a mesma `seed` +
//! mesmos logits → mesmo token.

use crate::random::Rng;

/// Índice do maior logit (descodificação **gulosa**/argmax).
pub fn argmax(logits: &[f64]) -> usize {
    let mut best = 0;
    for i in 1..logits.len() {
        if logits[i] > logits[best] {
            best = i;
        }
    }
    best
}

/// `softmax(logits / temperature)` — probabilidades. `temperature <= 0` é tratado como
/// muito baixo (≈ argmax) por convenção; usa-se `1.0` para a distribuição original.
pub fn softmax(logits: &[f64], temperature: f64) -> Vec<f64> {
    let t = if temperature <= 0.0 { 1e-6 } else { temperature };
    let max = logits.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = logits.iter().map(|&x| ((x - max) / t).exp()).collect();
    let sum: f64 = exps.iter().sum();
    if sum == 0.0 {
        return vec![1.0 / logits.len() as f64; logits.len()];
    }
    exps.iter().map(|&e| e / sum).collect()
}

/// Aplica **penalização de repetição** (estilo CTRL): para cada token já gerado, divide o
/// seu logit por `penalty` se for positivo, multiplica se negativo (`penalty > 1` desencoraja
/// repetir). Devolve novos logits.
pub fn repetition_penalty(logits: &[f64], prev: &[usize], penalty: f64) -> Vec<f64> {
    let mut out = logits.to_vec();
    for &id in prev {
        if let Some(l) = out.get_mut(id) {
            *l = if *l > 0.0 { *l / penalty } else { *l * penalty };
        }
    }
    out
}

/// Amostra um índice de uma distribuição de probabilidades, com `Rng` reprodutível.
pub fn multinomial(probs: &[f64], rng: &mut Rng) -> usize {
    let sum: f64 = probs.iter().sum();
    let r = rng.next_f64() * sum;
    let mut acc = 0.0;
    for (i, &p) in probs.iter().enumerate() {
        acc += p;
        if r < acc {
            return i;
        }
    }
    probs.len().saturating_sub(1)
}

/// **Top-k**: restringe aos `k` logits maiores, faz softmax (com `temperature`) só sobre
/// eles e amostra. `k <= 0` ou `k >= n` = sem restrição. `temperature <= 0` = argmax.
pub fn top_k(logits: &[f64], k: usize, temperature: f64, rng: &mut Rng) -> usize {
    if temperature <= 0.0 {
        return argmax(logits);
    }
    let n = logits.len();
    let k = if k == 0 { n } else { k.min(n) };
    // índices ordenados por logit decrescente; fica com os k primeiros.
    let mut idx: Vec<usize> = (0..n).collect();
    idx.sort_by(|&a, &b| logits[b].partial_cmp(&logits[a]).unwrap_or(std::cmp::Ordering::Equal));
    idx.truncate(k);
    let sub: Vec<f64> = idx.iter().map(|&i| logits[i]).collect();
    let probs = softmax(&sub, temperature);
    idx[multinomial(&probs, rng)]
}

/// **Top-p** (nucleus): o menor conjunto de tokens cuja probabilidade acumulada ≥ `p`,
/// e amostra dentro dele (com `temperature`). `p >= 1` = sem restrição; `temperature <= 0`
/// = argmax.
pub fn top_p(logits: &[f64], p: f64, temperature: f64, rng: &mut Rng) -> usize {
    if temperature <= 0.0 {
        return argmax(logits);
    }
    let n = logits.len();
    let probs = softmax(logits, temperature);
    let mut idx: Vec<usize> = (0..n).collect();
    idx.sort_by(|&a, &b| probs[b].partial_cmp(&probs[a]).unwrap_or(std::cmp::Ordering::Equal));
    // mantém os primeiros até a massa acumulada atingir p (pelo menos 1 token).
    let mut cum = 0.0;
    let mut keep = 0;
    for (rank, &i) in idx.iter().enumerate() {
        cum += probs[i];
        if cum >= p {
            keep = rank + 1;
            break;
        }
        keep = rank + 1;
    }
    idx.truncate(keep.max(1));
    let sub: Vec<f64> = idx.iter().map(|&i| probs[i]).collect();
    idx[multinomial(&sub, rng)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argmax_e_softmax() {
        assert_eq!(argmax(&[0.1, 9.0, 2.0, -1.0]), 1);
        let p = softmax(&[1.0, 2.0, 3.0], 1.0);
        assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        assert!(p[2] > p[1] && p[1] > p[0]); // monótona com o logit
        // temperatura alta achata; baixa aguça.
        let hot = softmax(&[1.0, 2.0, 3.0], 100.0);
        let cold = softmax(&[1.0, 2.0, 3.0], 0.1);
        assert!(cold[2] > hot[2]);
    }

    #[test]
    fn top_k_so_escolhe_do_top_k() {
        // logits com 2 claros vencedores; top_k=2 nunca deve devolver os outros.
        let logits = vec![10.0, 9.5, -5.0, -6.0, -7.0];
        for seed in 0..200u64 {
            let mut rng = Rng::new(seed);
            let t = top_k(&logits, 2, 1.0, &mut rng);
            assert!(t == 0 || t == 1, "top_k devolveu fora do top-2: {t}");
        }
    }

    #[test]
    fn top_p_respeita_o_nucleo() {
        // um token domina (p≈1); top_p pequeno deve quase sempre escolhê-lo.
        let logits = vec![20.0, 0.0, 0.0, 0.0];
        let mut rng = Rng::new(1);
        let mut hits = 0;
        for _ in 0..100 {
            if top_p(&logits, 0.9, 1.0, &mut rng) == 0 {
                hits += 1;
            }
        }
        assert!(hits >= 95, "top_p(0.9) devia escolher o token dominante quase sempre: {hits}/100");
    }

    #[test]
    fn repetition_penalty_desencoraja_repeticao() {
        let logits = vec![2.0, 2.0, 2.0];
        let pen = repetition_penalty(&logits, &[1], 2.0);
        assert!(pen[1] < logits[1], "o token repetido devia descer: {pen:?}");
        assert_eq!(pen[0], logits[0]);
        // logit negativo fica mais negativo.
        let neg = repetition_penalty(&[-2.0], &[0], 2.0);
        assert_eq!(neg[0], -4.0);
    }

    #[test]
    fn determinismo_por_seed() {
        let logits: Vec<f64> = (0..50).map(|i| (i as f64 * 0.13).sin()).collect();
        let a = top_p(&logits, 0.9, 0.8, &mut Rng::new(42));
        let b = top_p(&logits, 0.9, 0.8, &mut Rng::new(42));
        assert_eq!(a, b, "mesma seed → mesmo token");
    }
}
