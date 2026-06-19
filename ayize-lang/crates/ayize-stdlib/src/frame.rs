//! `Frame` colunar (R7) — um mini-DataFrame para *wrangling* de dados tabulares.
//!
//! Representação **colunar**: colunas nomeadas, do mesmo comprimento, com tipo
//! inferido e suporte a valores em falta (`Null`). É a abstração que faltava
//! (McKinney): em cima dela vivem `select`/`filter`, `group_by`+agregação, `join`
//! e operações vetorizadas por coluna.

use std::collections::HashMap;

/// Uma célula tipada (com `Null` para valor em falta).
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
}

impl Cell {
    /// Valor numérico (Int/Float) para agregações; `None` se não for numérico/nulo.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Cell::Int(i) => Some(*i as f64),
            Cell::Float(f) => Some(*f),
            _ => None,
        }
    }
    /// Chave estável (string) para agrupar/juntar.
    pub fn key(&self) -> String {
        match self {
            Cell::Null => "\0null".into(),
            Cell::Int(i) => format!("i{i}"),
            Cell::Float(f) => format!("f{f}"),
            Cell::Str(s) => format!("s{s}"),
            Cell::Bool(b) => format!("b{b}"),
        }
    }
}

/// Nome do tipo de uma coluna (o tipo da 1ª célula não-nula; `null` se vazia).
pub fn dtype(col: &[Cell]) -> &'static str {
    for c in col {
        match c {
            Cell::Int(_) => return "int",
            Cell::Float(_) => return "float",
            Cell::Str(_) => return "string",
            Cell::Bool(_) => return "bool",
            Cell::Null => {}
        }
    }
    "null"
}

/// Um `Frame`: colunas ordenadas (nome → células), todas do mesmo comprimento.
#[derive(Clone, Debug)]
pub struct Frame {
    pub names: Vec<String>,
    pub cols: Vec<Vec<Cell>>,
}

fn is_null_token(s: &str) -> bool {
    let t = s.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("na")
        || t.eq_ignore_ascii_case("nan")
        || t.eq_ignore_ascii_case("null")
}

/// Infere o tipo de uma coluna de strings (do CSV): tudo-int → int; senão tudo-float
/// → float; senão string. `""`/`NA`/`NaN`/`null` → `Null`. Falhas de parse não
/// derrubam a linha — caem em string (tipagem por coluna, robusta a dados sujos).
pub fn infer_column(raw: &[String]) -> Vec<Cell> {
    let non_null: Vec<&String> = raw.iter().filter(|s| !is_null_token(s)).collect();
    let all_int = !non_null.is_empty() && non_null.iter().all(|s| s.trim().parse::<i64>().is_ok());
    let all_float =
        !non_null.is_empty() && non_null.iter().all(|s| s.trim().parse::<f64>().is_ok());
    raw.iter()
        .map(|s| {
            if is_null_token(s) {
                Cell::Null
            } else if all_int {
                Cell::Int(s.trim().parse().unwrap())
            } else if all_float {
                Cell::Float(s.trim().parse().unwrap())
            } else {
                Cell::Str(s.clone())
            }
        })
        .collect()
}

impl Frame {
    pub fn nrows(&self) -> usize {
        self.cols.first().map(|c| c.len()).unwrap_or(0)
    }
    pub fn ncols(&self) -> usize {
        self.names.len()
    }
    pub fn col_idx(&self, name: &str) -> Result<usize, String> {
        self.names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| format!("E0553: no column `{name}` in frame"))
    }
    pub fn column(&self, name: &str) -> Result<&Vec<Cell>, String> {
        Ok(&self.cols[self.col_idx(name)?])
    }

    /// Constrói a partir das linhas de um CSV (1ª linha = cabeçalho), inferindo tipos.
    pub fn from_csv_rows(rows: Vec<Vec<String>>) -> Result<Frame, String> {
        let mut it = rows.into_iter();
        let header = it.next().ok_or("E0563: empty CSV (no header row)")?;
        let body: Vec<Vec<String>> = it.collect();
        let ncols = header.len();
        let mut raw: Vec<Vec<String>> = vec![Vec::with_capacity(body.len()); ncols];
        for row in &body {
            for (c, slot) in raw.iter_mut().enumerate() {
                slot.push(row.get(c).cloned().unwrap_or_default());
            }
        }
        let cols = raw.iter().map(|c| infer_column(c)).collect();
        Ok(Frame { names: header, cols })
    }

    /// Esquema: pares `(nome, tipo)`.
    pub fn schema(&self) -> Vec<(String, String)> {
        self.names
            .iter()
            .zip(&self.cols)
            .map(|(n, c)| (n.clone(), dtype(c).to_string()))
            .collect()
    }

    /// Sub-frame só com as colunas pedidas (na ordem dada).
    pub fn select(&self, names: &[String]) -> Result<Frame, String> {
        let mut cols = Vec::with_capacity(names.len());
        for n in names {
            cols.push(self.cols[self.col_idx(n)?].clone());
        }
        Ok(Frame { names: names.to_vec(), cols })
    }

    /// Mantém as linhas onde `mask[r]` é verdadeiro.
    pub fn filter(&self, mask: &[bool]) -> Result<Frame, String> {
        if mask.len() != self.nrows() {
            return Err(format!(
                "E0562: mask length {} != row count {}",
                mask.len(),
                self.nrows()
            ));
        }
        let cols = self
            .cols
            .iter()
            .map(|c| c.iter().zip(mask).filter(|(_, &m)| m).map(|(v, _)| v.clone()).collect())
            .collect();
        Ok(Frame { names: self.names.clone(), cols })
    }

    /// Primeiras `n` linhas.
    pub fn head(&self, n: usize) -> Frame {
        let cols = self.cols.iter().map(|c| c.iter().take(n).cloned().collect()).collect();
        Frame { names: self.names.clone(), cols }
    }

    /// `group_by(key).agg([(coluna, op)])` — split-apply-combine. `op` ∈
    /// {sum, mean, min, max, count}. Resultado: uma linha por grupo (ordem de 1ª
    /// aparição), com a coluna-chave + uma coluna por agregação (`op_coluna`).
    pub fn group_by(&self, key: &str, aggs: &[(String, String)]) -> Result<Frame, String> {
        let kcol = self.column(key)?;
        // grupos por ordem de 1ª aparição
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
        for (r, cell) in kcol.iter().enumerate() {
            let k = cell.key();
            groups.entry(k.clone()).or_insert_with(|| {
                order.push(k.clone());
                Vec::new()
            });
            groups.get_mut(&k).unwrap().push(r);
        }
        // valida as agregações
        for (col, op) in aggs {
            self.col_idx(col)?;
            if !matches!(op.as_str(), "sum" | "mean" | "min" | "max" | "count") {
                return Err(format!("E0533: unknown aggregation `{op}` (use sum/mean/min/max/count)"));
            }
        }
        // coluna-chave de saída + uma por agregação
        let mut out_names = vec![key.to_string()];
        let mut out_cols: Vec<Vec<Cell>> = vec![Vec::new()];
        for (col, op) in aggs {
            out_names.push(format!("{op}_{col}"));
            out_cols.push(Vec::new());
        }
        for gk in &order {
            let rows = &groups[gk];
            out_cols[0].push(kcol[rows[0]].clone());
            for (i, (col, op)) in aggs.iter().enumerate() {
                let c = self.column(col)?;
                out_cols[i + 1].push(aggregate(c, rows, op));
            }
        }
        Ok(Frame { names: out_names, cols: out_cols })
    }

    /// Inner join em `on` (igualdade da chave). As colunas da direita (exceto `on`)
    /// são acrescentadas; nomes em conflito ganham o sufixo `_r`.
    pub fn join(&self, other: &Frame, on: &str) -> Result<Frame, String> {
        let lk = self.column(on)?;
        let rk = other.column(on)?;
        let r_on = other.col_idx(on)?;
        // índice da direita: chave → linhas
        let mut ridx: HashMap<String, Vec<usize>> = HashMap::new();
        for (r, cell) in rk.iter().enumerate() {
            ridx.entry(cell.key()).or_default().push(r);
        }
        // colunas da direita a trazer (todas menos `on`)
        let r_extra: Vec<usize> = (0..other.ncols()).filter(|&c| c != r_on).collect();
        let mut names = self.names.clone();
        for &c in &r_extra {
            let nm = &other.names[c];
            names.push(if self.names.iter().any(|n| n == nm) { format!("{nm}_r") } else { nm.clone() });
        }
        let mut cols: Vec<Vec<Cell>> = vec![Vec::new(); names.len()];
        for (lr, cell) in lk.iter().enumerate() {
            if let Some(matches) = ridx.get(&cell.key()) {
                for &rr in matches {
                    for (c, src) in self.cols.iter().enumerate() {
                        cols[c].push(src[lr].clone());
                    }
                    for (j, &c) in r_extra.iter().enumerate() {
                        cols[self.ncols() + j].push(other.cols[c][rr].clone());
                    }
                }
            }
        }
        Ok(Frame { names, cols })
    }
}

/// Agrega as linhas `rows` de uma coluna segundo `op`.
fn aggregate(col: &[Cell], rows: &[usize], op: &str) -> Cell {
    if op == "count" {
        return Cell::Int(rows.iter().filter(|&&r| col[r] != Cell::Null).count() as i64);
    }
    let nums: Vec<f64> = rows.iter().filter_map(|&r| col[r].as_f64()).collect();
    if nums.is_empty() {
        return Cell::Null;
    }
    let v = match op {
        "sum" => nums.iter().sum(),
        "mean" => nums.iter().sum::<f64>() / nums.len() as f64,
        "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
        "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        _ => return Cell::Null,
    };
    Cell::Float(v)
}

/// Agrega uma coluna inteira (para `frame.sum("col")` etc.).
pub fn agg_column(col: &[Cell], op: &str) -> Result<Cell, String> {
    let all: Vec<usize> = (0..col.len()).collect();
    match op {
        "sum" | "mean" | "min" | "max" | "count" => Ok(aggregate(col, &all, op)),
        _ => Err(format!("E0533: unknown aggregation `{op}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        // categoria,preco
        let rows = vec![
            vec!["cat".to_string(), "preco".to_string()],
            vec!["a".to_string(), "10".to_string()],
            vec!["b".to_string(), "20".to_string()],
            vec!["a".to_string(), "30".to_string()],
            vec!["b".to_string(), "".to_string()], // nulo
        ];
        Frame::from_csv_rows(rows).unwrap()
    }

    #[test]
    fn inferencia_e_nulos() {
        let f = frame();
        assert_eq!(f.nrows(), 4);
        assert_eq!(f.schema(), vec![("cat".into(), "string".into()), ("preco".into(), "int".into())]);
        assert_eq!(f.column("preco").unwrap()[3], Cell::Null);
    }

    #[test]
    fn group_by_mean() {
        let f = frame();
        let g = f.group_by("cat", &[("preco".into(), "mean".into())]).unwrap();
        // a: (10+30)/2 = 20 ; b: 20 (o nulo é ignorado)
        assert_eq!(g.names, vec!["cat".to_string(), "mean_preco".to_string()]);
        assert_eq!(g.column("cat").unwrap()[0], Cell::Str("a".into()));
        assert_eq!(g.column("mean_preco").unwrap()[0], Cell::Float(20.0));
        assert_eq!(g.column("mean_preco").unwrap()[1], Cell::Float(20.0));
    }

    #[test]
    fn filter_e_select() {
        let f = frame();
        let mask: Vec<bool> = f.column("cat").unwrap().iter().map(|c| *c == Cell::Str("a".into())).collect();
        let only_a = f.filter(&mask).unwrap();
        assert_eq!(only_a.nrows(), 2);
        let sel = f.select(&["preco".to_string()]).unwrap();
        assert_eq!(sel.ncols(), 1);
    }

    #[test]
    fn join_inner() {
        let left = frame();
        let right = Frame::from_csv_rows(vec![
            vec!["cat".to_string(), "regiao".to_string()],
            vec!["a".to_string(), "norte".to_string()],
            vec!["b".to_string(), "sul".to_string()],
        ])
        .unwrap();
        let j = left.join(&right, "cat").unwrap();
        assert_eq!(j.nrows(), 4); // cada linha esquerda casa 1 direita
        assert!(j.names.contains(&"regiao".to_string()));
    }

    #[test]
    fn agg_count_ignora_nulos() {
        let f = frame();
        assert_eq!(agg_column(f.column("preco").unwrap(), "count").unwrap(), Cell::Int(3));
    }
}
