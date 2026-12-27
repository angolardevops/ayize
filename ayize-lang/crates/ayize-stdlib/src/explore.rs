//! Conhecer uma tabela: `describe`, `corr`, `value_counts`, `unique` e `sample`.
//!
//! Seguem a regra dos valores em falta do `Frame`: a estatística salta-os, e quem conta valores conta o
//! nulo como mais um. Nada desaparece sem se ver: o `describe` mostra todas as colunas e os nulos delas.

use crate::codes::{err, Code};
use crate::frame::{col_numeric, Cell, ColDtype, Frame};
use std::collections::HashMap;

/// As linhas onde cada valor aparece pela primeira vez, e quantas vezes aparece. `1` e `1.0` são o
/// mesmo valor, como no `group_by`.
fn distinct(col: &[Cell]) -> Vec<(usize, i64)> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(usize, i64)> = Vec::new();
    for (r, c) in col.iter().enumerate() {
        let i = *at.entry(c.key()).or_insert(out.len());
        match out.get_mut(i) {
            Some(seen) => seen.1 += 1,
            None => out.push((r, 1)),
        }
    }
    out
}

/// Os valores distintos, pela ordem em que aparecem, com o nulo se o houver.
pub fn unique(col: &[Cell]) -> Vec<Cell> {
    distinct(col).into_iter().map(|(r, _)| col[r].clone()).collect()
}

/// `value, count`, do mais frequente para o menos; os empates ficam pela ordem em que aparecem.
pub fn value_counts(col: &[Cell], dtype: ColDtype) -> Frame {
    let mut seen = distinct(col);
    seen.sort_by_key(|&(_, n)| std::cmp::Reverse(n)); // estável
    let (values, counts) = seen.into_iter().map(|(r, n)| (col[r].clone(), Cell::Int(n))).unzip();
    Frame::with_dtypes(vec!["value".into(), "count".into()], vec![values, counts], vec![dtype, ColDtype::Int])
}

fn is_numeric(d: ColDtype) -> bool {
    matches!(d, ColDtype::Int | ColDtype::Float)
}

/// Um resultado sem valor definido (poucos dados, infinitos) é um nulo.
fn cell(x: Option<f64>) -> Cell {
    x.filter(|x| !x.is_nan()).map_or(Cell::Null, Cell::Float)
}

const STATS: [&str; 7] = ["mean", "std", "min", "q25", "median", "q75", "max"];

impl Frame {
    /// Uma linha por coluna: tipo, quantos valores e nulos tem e, se for numérica, a sua estatística.
    pub fn describe(&self) -> Frame {
        let names = ["column", "type", "count", "nulls"].iter().chain(&STATS).map(|s| s.to_string()).collect();
        let mut out: Vec<Vec<Cell>> = vec![Vec::with_capacity(self.ncols()); 4 + STATS.len()];
        for ((name, col), &dtype) in self.names.iter().zip(&self.cols).zip(&self.dtypes) {
            let nulls = col.iter().filter(|c| **c == Cell::Null).count();
            let mut row = vec![
                Cell::Str(name.clone()),
                Cell::Str(dtype.as_str().into()),
                Cell::Int((col.len() - nulls) as i64),
                Cell::Int(nulls as i64),
            ];
            let mut xs = if is_numeric(dtype) { col_numeric(col) } else { Vec::new() };
            let (mean, std) = (crate::stats::mean(&xs), crate::stats::std(&xs, true));
            xs.sort_by(f64::total_cmp); // os quantis ordenam outra vez, já de graça
            let q = |q| crate::stats::quantile(&xs, q);
            row.extend([mean, std, q(0.0), q(0.25), q(0.5), q(0.75), q(1.0)].map(cell));
            for (c, v) in out.iter_mut().zip(row) {
                c.push(v);
            }
        }
        let mut dtypes = vec![ColDtype::Str, ColDtype::Str, ColDtype::Int, ColDtype::Int];
        dtypes.extend([ColDtype::Float; STATS.len()]);
        Frame::with_dtypes(names, out, dtypes)
    }

    /// Correlação de Pearson entre as colunas numéricas, duas a duas, sobre as linhas onde ambas têm
    /// valor. Nulo onde não está definida: menos de 2 linhas, ou uma coluna constante.
    pub fn corr(&self) -> Result<Frame, String> {
        let idx: Vec<usize> = (0..self.ncols()).filter(|&i| is_numeric(self.dtypes[i])).collect();
        if idx.is_empty() {
            return Err(err(Code::E0531, "corr needs at least one numeric column\n  hint: convert text with .cast(\"float\")"));
        }
        if idx.iter().any(|&i| self.names[i] == "column") {
            return Err(err(
                Code::E0534,
                "corr: the result has its own column `column`, with the names\n  hint: rename yours first, with .rename(\"column\", …)",
            ));
        }
        let xs: Vec<Vec<f64>> =
            idx.iter().map(|&i| self.cols[i].iter().map(|c| c.as_f64().unwrap_or(f64::NAN)).collect()).collect();
        let mut out = vec![vec![Cell::Null; idx.len()]; idx.len()];
        for a in 0..idx.len() {
            for b in a..idx.len() {
                let (x, y): (Vec<f64>, Vec<f64>) =
                    xs[a].iter().zip(&xs[b]).filter(|(x, y)| !x.is_nan() && !y.is_nan()).unzip();
                // O arredondamento pode passar um nada de 1, e a diagonal é 1 por definição.
                // Uma coluna constante como 0.1 tem uma média arredondada, e a variância não daria 0.
                let varies = |v: &[f64]| v.iter().any(|x| *x != v[0]);
                let r = crate::stats::correlation(&x, &y).filter(|r| !r.is_nan() && varies(&x) && varies(&y));
                let r = r.map(|r| if a == b { 1.0 } else { r.clamp(-1.0, 1.0) });
                out[a][b] = cell(r);
                out[b][a] = out[a][b].clone();
            }
        }
        let labels: Vec<String> = idx.iter().map(|&i| self.names[i].clone()).collect();
        let mut names = vec!["column".to_string()];
        names.extend(labels.iter().cloned());
        out.insert(0, labels.into_iter().map(Cell::Str).collect());
        let mut dtypes = vec![ColDtype::Str];
        dtypes.resize(names.len(), ColDtype::Float);
        Ok(Frame::with_dtypes(names, out, dtypes))
    }

    /// `n` linhas diferentes, à sorte. A mesma `seed` dá sempre as mesmas, pela mesma ordem.
    pub fn sample(&self, n: usize, seed: u64) -> Result<Frame, String> {
        if n > self.nrows() {
            return Err(err(
                Code::E0534,
                format!("sample: cannot take {n} different rows from a table with {}", self.nrows()),
            ));
        }
        let mut rows: Vec<usize> = (0..self.nrows()).collect();
        crate::random::Rng::new(seed).shuffle(&mut rows);
        rows.truncate(n);
        let cols = self.cols.iter().map(|c| rows.iter().map(|&r| c[r].clone()).collect()).collect();
        Ok(Frame::with_dtypes(self.names.clone(), cols, self.dtypes.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(x: f64) -> Cell {
        Cell::Float(x)
    }

    fn table(cols: Vec<(&str, Vec<Cell>)>) -> Frame {
        Frame::from_cols(cols.into_iter().map(|(n, c)| (n.to_string(), c)).collect()).unwrap()
    }

    #[test]
    fn describe_tem_todas_as_colunas_e_os_nulos() {
        let t = table(vec![
            ("x", vec![Cell::Int(1), Cell::Int(2), Cell::Null, Cell::Int(4)]),
            ("s", vec![Cell::Str("a".into()), Cell::Null, Cell::Null, Cell::Str("b".into())]),
        ]);
        let d = t.describe();
        let row = |r: usize| d.cols.iter().map(|c| c[r].clone()).collect::<Vec<_>>();
        // pandas: count 3, mean 2.333333, std 1.527525, 25% 1.5, 50% 2, 75% 3
        assert_eq!(row(0)[2..5], [Cell::Int(3), Cell::Int(1), f(7.0 / 3.0)]);
        assert!(matches!(row(0)[5], Cell::Float(s) if (s - 1.527_525_231_651_946_8).abs() < 1e-12));
        assert_eq!(row(0)[6..], [f(1.0), f(1.5), f(2.0), f(3.0), f(4.0)]);
        assert_eq!(row(1)[2..4], [Cell::Int(2), Cell::Int(2)]);
        assert!(row(1)[4..].iter().all(|c| *c == Cell::Null));
        // sem linhas, o esquema mantém-se
        assert_eq!(t.head(0).describe().schema(), d.schema());
    }

    #[test]
    fn corr_usa_pares_completos() {
        let t = table(vec![
            ("a", vec![Cell::Int(1), Cell::Int(2), Cell::Int(3), Cell::Int(4)]),
            ("b", vec![f(2.0), f(4.0), Cell::Null, f(9.0)]),
            ("k", vec![f(0.1), f(0.1), f(0.1), Cell::Null]),
            ("s", vec![Cell::Str("x".into()); 4]),
        ]);
        let c = t.corr().unwrap();
        assert_eq!(c.names, ["column", "a", "b", "k"]);
        assert_eq!(c.cols[1][0], f(1.0));
        // Pearson de (1,2), (2,4), (4,9), à mão.
        let want = 11.0 / (14.0f64 / 3.0 * 26.0).sqrt();
        assert!(matches!(c.cols[2][0], Cell::Float(r) if (r - want).abs() < 1e-12), "{:?} {want}", c.cols[2][0]);
        assert_eq!(c.cols[2][0], c.cols[1][1]);
        assert_eq!(c.cols[3], vec![Cell::Null; 3], "uma coluna constante não tem correlação");
        assert!(t.select(&["s".into()]).unwrap().corr().unwrap_err().contains("E0531"));
        assert!(t.rename("a", "column").unwrap().corr().unwrap_err().contains("E0534"));
    }

    #[test]
    fn contar_valores_conta_o_nulo() {
        let col = [Cell::Int(2), Cell::Null, f(2.0), Cell::Int(1), Cell::Null, Cell::Int(3)];
        assert_eq!(unique(&col), [Cell::Int(2), Cell::Null, Cell::Int(1), Cell::Int(3)]);
        let v = value_counts(&col, ColDtype::Int);
        assert_eq!(v.cols[0], [Cell::Int(2), Cell::Null, Cell::Int(1), Cell::Int(3)]);
        assert_eq!(v.cols[1], [2, 2, 1, 1].map(Cell::Int));
    }

    #[test]
    fn sample_e_reprodutivel_e_sem_repeticoes() {
        let t = table(vec![("x", (0..100).map(Cell::Int).collect())]);
        let a = t.sample(30, 42).unwrap();
        assert_eq!(a.cols, t.sample(30, 42).unwrap().cols);
        assert_ne!(a.cols, t.sample(30, 43).unwrap().cols);
        assert_eq!(unique(&a.cols[0]).len(), 30);
        assert_eq!(t.sample(0, 1).unwrap().nrows(), 0);
        assert!(t.sample(101, 1).unwrap_err().contains("E0534"));
    }
}
