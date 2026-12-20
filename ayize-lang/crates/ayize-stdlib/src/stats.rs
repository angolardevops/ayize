//! Estatística descritiva (Parte 15 — científico base). Funções puras sobre `&[f64]`;
//! os wrappers do módulo `stats` na linguagem recebem listas de números. Sem
//! dependências — só aritmética.

/// Soma.
pub fn sum(xs: &[f64]) -> f64 {
    xs.iter().sum()
}

/// Média. `None` se vazio.
pub fn mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(sum(xs) / xs.len() as f64)
    }
}

/// Mínimo / máximo. `None` se vazio. Um NaN **propaga** (como `numpy.min`/`max`):
/// antes `f64::min`/`max` ignoravam-no e `max([NaN, 1, 2])` dava 2 — um dado inválido
/// desaparecia em silêncio.
pub fn min(xs: &[f64]) -> Option<f64> {
    xs.iter().copied().reduce(|a, b| if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) })
}
pub fn max(xs: &[f64]) -> Option<f64> {
    xs.iter().copied().reduce(|a, b| if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) })
}

/// Variância populacional (`sample = false`, ÷N) ou amostral (`sample = true`, ÷N-1).
pub fn variance(xs: &[f64], sample: bool) -> Option<f64> {
    let n = xs.len();
    if n == 0 || (sample && n < 2) {
        return None;
    }
    let m = mean(xs)?;
    let ss: f64 = xs.iter().map(|x| (x - m) * (x - m)).sum();
    let denom = if sample { (n - 1) as f64 } else { n as f64 };
    Some(ss / denom)
}

/// Desvio-padrão (raiz da variância).
pub fn std(xs: &[f64], sample: bool) -> Option<f64> {
    variance(xs, sample).map(f64::sqrt)
}

/// Quantil `q ∈ [0,1]` por interpolação linear (método "linear"/R-7). `None` se vazio
/// ou `q` fora de [0,1]. Com algum NaN o resultado é NaN (como `numpy.quantile`);
/// antes o `sort_by(partial_cmp…unwrap_or(Equal))` deixava a ordem indefinida e a
/// mediana de `[5, NaN, 1, 3, 2, NaN, 4]` saía 2.0.
pub fn quantile(xs: &[f64], q: f64) -> Option<f64> {
    if xs.is_empty() || !(0.0..=1.0).contains(&q) {
        return None;
    }
    if xs.iter().any(|x| x.is_nan()) {
        return Some(f64::NAN);
    }
    let mut s: Vec<f64> = xs.to_vec();
    s.sort_by(f64::total_cmp);
    if s.len() == 1 {
        return Some(s[0]);
    }
    let pos = q * (s.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let frac = pos - lo as f64;
    if lo + 1 < s.len() && frac > 0.0 {
        Some(s[lo] + frac * (s[lo + 1] - s[lo]))
    } else {
        Some(s[lo])
    }
}

/// Mediana (= quantil 0.5).
pub fn median(xs: &[f64]) -> Option<f64> {
    quantile(xs, 0.5)
}

/// Correlação de Pearson entre `xs` e `ys` (mesmo comprimento, >= 2 pontos). `None` se
/// comprimentos diferentes, < 2 pontos, ou variância nula num dos lados.
pub fn correlation(xs: &[f64], ys: &[f64]) -> Option<f64> {
    if xs.len() != ys.len() || xs.len() < 2 {
        return None;
    }
    let (mx, my) = (mean(xs)?, mean(ys)?);
    let mut cov = 0.0;
    let mut vx = 0.0;
    let mut vy = 0.0;
    for (x, y) in xs.iter().zip(ys) {
        let (dx, dy) = (x - mx, y - my);
        cov += dx * dy;
        vx += dx * dx;
        vy += dy * dy;
    }
    if vx == 0.0 || vy == 0.0 {
        None
    } else {
        Some(cov / (vx.sqrt() * vy.sqrt()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_nan_propaga() {
        let n = f64::NAN;
        assert!(max(&[n, 1.0, 2.0]).unwrap().is_nan());
        assert!(max(&[1.0, n, 2.0]).unwrap().is_nan());
        assert!(min(&[1.0, 2.0, n]).unwrap().is_nan());
        assert!(median(&[5.0, n, 1.0, 3.0, 2.0, n, 4.0]).unwrap().is_nan());
        assert!(quantile(&[3.0, n, 1.0], 0.0).unwrap().is_nan());
        assert_eq!(max(&[1.0, 3.0, 2.0]), Some(3.0));
        assert_eq!(median(&[3.0, -0.0, 1.0]), Some(1.0));
        assert_eq!(quantile(&[f64::INFINITY, 1.0, f64::NEG_INFINITY], 0.0), Some(f64::NEG_INFINITY));
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn descritivas() {
        let xs = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert!(approx(sum(&xs), 15.0));
        assert!(approx(mean(&xs).unwrap(), 3.0));
        assert!(approx(median(&xs).unwrap(), 3.0));
        assert!(approx(variance(&xs, false).unwrap(), 2.0)); // populacional
        assert!(approx(variance(&xs, true).unwrap(), 2.5)); // amostral
        assert!(approx(min(&xs).unwrap(), 1.0));
        assert!(approx(max(&xs).unwrap(), 5.0));
    }

    #[test]
    fn quantis_e_mediana_par() {
        let xs = [1.0, 2.0, 3.0, 4.0];
        assert!(approx(median(&xs).unwrap(), 2.5)); // interpolado
        assert!(approx(quantile(&xs, 0.0).unwrap(), 1.0));
        assert!(approx(quantile(&xs, 1.0).unwrap(), 4.0));
        assert!(approx(quantile(&xs, 0.25).unwrap(), 1.75));
    }

    #[test]
    fn correlacao() {
        let x = [1.0, 2.0, 3.0, 4.0];
        let y = [2.0, 4.0, 6.0, 8.0]; // perfeitamente correlacionado
        assert!(approx(correlation(&x, &y).unwrap(), 1.0));
        let z = [8.0, 6.0, 4.0, 2.0]; // anti-correlacionado
        assert!(approx(correlation(&x, &z).unwrap(), -1.0));
    }

    #[test]
    fn vazios_dao_none() {
        assert_eq!(mean(&[]), None);
        assert_eq!(median(&[]), None);
        assert_eq!(variance(&[1.0], true), None); // amostral precisa de >= 2
    }
}
