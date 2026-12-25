//! Nomes parecidos, para os «did you mean».

/// Distância de Damerau-Levenshtein (variante OSA — *optimal string alignment*):
/// inserções, remoções, substituições e transposições de caracteres adjacentes,
/// cada uma com custo 1. Implementação própria em O(|a|·|b|) — sem dependências
/// (invariante 7: binário self-contained).
pub fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    // três linhas rolantes: i-2, i-1 e i (a transposição olha duas linhas atrás).
    let mut prev2: Vec<usize> = vec![0; m + 1];
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut cur: Vec<usize> = vec![0; m + 1];
    for i in 1..=n {
        cur[0] = i;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (prev[j] + 1) // remoção
                .min(cur[j - 1] + 1) // inserção
                .min(prev[j - 1] + cost); // substituição
            // transposição de adjacentes: "ab" ↔ "ba"
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(prev2[j - 2] + 1);
            }
            cur[j] = best;
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[m]
}

/// O candidato mais parecido com `name`, se for parecido que chegue (um erro por cada três letras).
pub fn closest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let max = (name.chars().count() / 3).max(1);
    candidates
        .into_iter()
        .map(|c| (damerau_levenshtein(name, c), c))
        .filter(|(d, _)| (1..=max).contains(d))
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}
