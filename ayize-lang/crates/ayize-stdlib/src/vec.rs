//! Operações de **vetores/embeddings** — a espinha do *retrieval* (RAG): produto
//! interno, norma, normalização, similaridade do cosseno e busca dos `k` vizinhos mais
//! próximos. Sobre `f64`, sem dependências.
//!
//! Tipicamente os embeddings vêm de um modelo (`gpt`/`llama` ou uma API); este módulo
//! dá os blocos para indexar e procurar por similaridade dentro da própria linguagem.

/// Produto interno `a · b`. `Err` se as dimensões diferirem.
pub fn dot(a: &[f64], b: &[f64]) -> Result<f64, String> {
    if a.len() != b.len() {
        return Err(format!("vec: the vectors have different lengths ({} vs {})", a.len(), b.len()));
    }
    Ok(a.iter().zip(b).map(|(x, y)| x * y).sum())
}

/// Norma L2 `‖a‖`.
pub fn norm(a: &[f64]) -> f64 {
    a.iter().map(|x| x * x).sum::<f64>().sqrt()
}

/// `a` normalizado para norma 1 (vetor unitário). Um vetor nulo fica nulo (sem divisão
/// por zero).
pub fn normalize(a: &[f64]) -> Vec<f64> {
    let n = norm(a);
    if n == 0.0 {
        return a.to_vec();
    }
    a.iter().map(|x| x / n).collect()
}

/// Similaridade do cosseno `a·b / (‖a‖‖b‖)` em `[-1, 1]`. Se um dos vetores for nulo,
/// devolve `0.0` (não há direção). `Err` se as dimensões diferirem.
pub fn cosine(a: &[f64], b: &[f64]) -> Result<f64, String> {
    let d = dot(a, b)?;
    let na = norm(a);
    let nb = norm(b);
    if na == 0.0 || nb == 0.0 {
        return Ok(0.0);
    }
    Ok(d / (na * nb))
}

/// Os `k` vizinhos mais próximos de `query` em `rows` (cada linha um embedding), por
/// similaridade do cosseno **decrescente**. Devolve `(índice, score)`. Empates → menor
/// índice primeiro (determinístico). `Err` se alguma linha tiver dimensão diferente.
pub fn top_k(query: &[f64], rows: &[Vec<f64>], k: usize) -> Result<Vec<(usize, f64)>, String> {
    let mut scored: Vec<(usize, f64)> = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        scored.push((i, cosine(query, row)?));
    }
    // ordena por score desc; empate → índice asc (estável: sort_by com índice como desempate).
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    scored.truncate(k.min(scored.len()));
    Ok(scored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-9 * (1.0 + b.abs())
    }

    #[test]
    fn dot_norm_normalize() {
        assert!(approx(dot(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]).unwrap(), 32.0));
        assert!(approx(norm(&[3.0, 4.0]), 5.0));
        let u = normalize(&[3.0, 4.0]);
        assert!(approx(norm(&u), 1.0));
        assert_eq!(normalize(&[0.0, 0.0]), vec![0.0, 0.0]); // nulo fica nulo
        assert!(dot(&[1.0], &[1.0, 2.0]).is_err());
    }

    #[test]
    fn cosine_casos_conhecidos() {
        assert!(approx(cosine(&[1.0, 0.0], &[1.0, 0.0]).unwrap(), 1.0)); // iguais
        assert!(approx(cosine(&[1.0, 0.0], &[0.0, 1.0]).unwrap(), 0.0)); // ortogonais
        assert!(approx(cosine(&[1.0, 0.0], &[-1.0, 0.0]).unwrap(), -1.0)); // opostos
        assert!(approx(cosine(&[0.0, 0.0], &[1.0, 1.0]).unwrap(), 0.0)); // nulo → 0
    }

    #[test]
    fn cosine_e_topk_iguais_ao_numpy() {
        // valida cosine BIT-A-BIT (tol) contra o numpy + a ordenação do top_k.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/vec");
        let txt = std::fs::read_to_string(format!("{dir}/ref.txt")).expect("ref.txt");
        let mut it = txt.lines();
        let _d: usize = it.next().unwrap().trim().parse().unwrap();
        let q: Vec<f64> = it.next().unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();
        let n: usize = it.next().unwrap().trim().parse().unwrap();
        let rows: Vec<Vec<f64>> = (0..n)
            .map(|_| it.next().unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect())
            .collect();
        let ref_cos: Vec<f64> = it.next().unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();

        for (i, row) in rows.iter().enumerate() {
            let c = cosine(&q, row).unwrap();
            assert!((c - ref_cos[i]).abs() < 1e-6, "cosine[{i}] = {c} != {} (numpy)", ref_cos[i]);
        }
        // top_k deve dar os índices por cosine decrescente (igual ao argsort do numpy).
        let tk = top_k(&q, &rows, 3).unwrap();
        let mut expected: Vec<usize> = (0..n).collect();
        expected.sort_by(|&a, &b| ref_cos[b].partial_cmp(&ref_cos[a]).unwrap());
        let got: Vec<usize> = tk.iter().map(|(i, _)| *i).collect();
        assert_eq!(got, expected[..3], "top_k difere do argsort do numpy");
        // scores em ordem decrescente
        assert!(tk.windows(2).all(|w| w[0].1 >= w[1].1));
    }
}
