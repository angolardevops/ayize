//! Mudar a forma de uma tabela: `concat`, `melt`, `drop` e `drop_duplicates`.
//!
//! Nada muda de tipo sem se ver. Juntar valores numa coluna só promove `int` a `float`; dois tipos sem
//! nada em comum são um erro, porque passá-los a texto estragava as contas de quem vem a seguir.

use crate::codes::{err, Code};
use crate::frame::{Cell, ColDtype, Frame};
use std::collections::HashSet;

/// Põe várias colunas umas a seguir às outras. O erro diz quais as duas que não têm um tipo comum.
fn stack(parts: &[(&[Cell], ColDtype)]) -> Result<(Vec<Cell>, ColDtype), (usize, usize)> {
    let (mut first, mut dtype) = (0, ColDtype::Null);
    for (i, &(_, d)) in parts.iter().enumerate() {
        dtype = match (dtype, d) {
            // Uma coluna só com nulos não contradiz nenhuma outra.
            (_, ColDtype::Null) => dtype,
            (ColDtype::Null, _) => {
                first = i;
                d
            }
            _ if dtype == d => d,
            (ColDtype::Int | ColDtype::Float, ColDtype::Int | ColDtype::Float) => ColDtype::Float,
            _ => return Err((first, i)),
        };
    }
    let promote = |c: &Cell| match c {
        Cell::Int(i) if dtype == ColDtype::Float => Cell::Float(*i as f64),
        _ => c.clone(),
    };
    Ok((parts.iter().flat_map(|(c, _)| c.iter().map(promote)).collect(), dtype))
}

fn quoted<'a>(names: impl Iterator<Item = &'a String>) -> String {
    names.map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")
}

impl Frame {
    /// As linhas de todas as tabelas, por ordem: o inverso de `shard`. As colunas casam pelo nome e
    /// ficam pela ordem da primeira; têm de ser as mesmas em todas.
    pub fn concat(frames: &[&Frame]) -> Result<Frame, String> {
        let Some((&first, rest)) = frames.split_first() else {
            return Err(err(Code::E0534, "concat needs at least one table"));
        };
        // Para cada coluna da primeira, onde está em cada tabela.
        let mut at: Vec<Vec<usize>> = (0..first.ncols()).map(|i| vec![i]).collect();
        for (t, f) in rest.iter().enumerate() {
            // O que sobra depois de casar: com nomes repetidos, cada um casa uma vez.
            let mut left: Vec<usize> = (0..f.ncols()).collect();
            let mut missing = Vec::new();
            for (name, at) in first.names.iter().zip(&mut at) {
                match left.iter().position(|&j| f.names[j] == *name) {
                    Some(p) => at.push(left.remove(p)),
                    None => missing.push(name),
                }
            }
            if !missing.is_empty() || !left.is_empty() {
                let mut diff = Vec::new();
                if !missing.is_empty() {
                    diff.push(format!("it does not have {}", quoted(missing.into_iter())));
                }
                if !left.is_empty() {
                    diff.push(format!("only it has {}", quoted(left.iter().map(|&j| &f.names[j]))));
                }
                return Err(err(
                    Code::E0562,
                    format!(
                        "concat: table {} and table 1 have different columns: {}\n  hint: give them the same columns first, with .select([…]), .rename(…) or .with_column(…)",
                        t + 2,
                        diff.join(", and ")
                    ),
                ));
            }
        }
        let (mut cols, mut dtypes) = (Vec::with_capacity(at.len()), Vec::with_capacity(at.len()));
        for (name, at) in first.names.iter().zip(at) {
            let parts: Vec<(&[Cell], ColDtype)> =
                frames.iter().zip(&at).map(|(f, &i)| (f.cols[i].as_slice(), f.dtypes[i])).collect();
            let (col, dtype) = stack(&parts).map_err(|(a, b)| {
                err(
                    Code::E0531,
                    format!(
                        "concat: column `{name}` is {} in table {} and {} in table {}\n  hint: convert one of them first, with .cast(…)",
                        parts[a].1.as_str(),
                        a + 1,
                        parts[b].1.as_str(),
                        b + 1
                    ),
                )
            })?;
            cols.push(col);
            dtypes.push(dtype);
        }
        Ok(Frame::with_dtypes(first.names.clone(), cols, dtypes))
    }

    /// Larga → longa, o inverso do `pivot`: as colunas de `keep` repetem-se, e cada uma das outras dá uma
    /// linha por valor, com o nome dela em `names` e o valor em `values`. Os nulos ficam.
    pub fn melt(&self, keep: &[String], names: &str, values: &str) -> Result<Frame, String> {
        let kept: Vec<usize> = keep.iter().map(|n| self.col_idx(n)).collect::<Result<_, _>>()?;
        let melted: Vec<usize> = (0..self.ncols()).filter(|&i| !keep.contains(&self.names[i])).collect();
        if melted.is_empty() {
            return Err(err(Code::E0534, "melt: every column is kept, so there is nothing to turn into rows"));
        }
        let mut out: Vec<String> = keep.to_vec();
        for n in [names, values] {
            if out.iter().any(|o| o == n) {
                return Err(err(Code::E0534, format!("melt: the result would have two columns called `{n}`")));
            }
            out.push(n.to_string());
        }
        let parts: Vec<(&[Cell], ColDtype)> =
            melted.iter().map(|&i| (self.cols[i].as_slice(), self.dtypes[i])).collect();
        let (vals, dtype) = stack(&parts).map_err(|(a, b)| {
            let (x, y) = (&self.names[melted[a]], &self.names[melted[b]]);
            err(
                Code::E0531,
                format!(
                    "melt: `{x}` is {} and `{y}` is {}, and they cannot share the column `{values}`\n  hint: keep one of them, .drop it, or convert it with .cast(…)",
                    parts[a].1.as_str(),
                    parts[b].1.as_str()
                ),
            )
        })?;
        let repeated = |&i: &usize| std::iter::repeat_n(&self.cols[i], melted.len()).flatten().cloned().collect();
        let mut cols: Vec<Vec<Cell>> = kept.iter().map(repeated).collect();
        let label = |&i: &usize| std::iter::repeat_n(Cell::Str(self.names[i].clone()), self.nrows());
        cols.push(melted.iter().flat_map(label).collect());
        cols.push(vals);
        let mut dtypes: Vec<ColDtype> = kept.iter().map(|&i| self.dtypes[i]).collect();
        dtypes.extend([ColDtype::Str, dtype]);
        Ok(Frame::with_dtypes(out, cols, dtypes))
    }

    /// Todas as colunas menos estas. Um nome que não existe é um erro.
    pub fn drop(&self, names: &[String]) -> Result<Frame, String> {
        for n in names {
            self.col_idx(n)?;
        }
        let left: Vec<usize> = (0..self.ncols()).filter(|&i| !names.contains(&self.names[i])).collect();
        Ok(Frame::with_dtypes(
            left.iter().map(|&i| self.names[i].clone()).collect(),
            left.iter().map(|&i| self.cols[i].clone()).collect(),
            left.iter().map(|&i| self.dtypes[i]).collect(),
        ))
    }

    /// Fica a primeira linha de cada combinação de valores destas colunas, ou de todas sem `by`. Os
    /// valores comparam-se como no `group_by`: dois nulos são iguais, e `1` é `1.0`.
    pub fn drop_duplicates(&self, by: Option<&[String]>) -> Result<Frame, String> {
        let idx: Vec<usize> = match by {
            None => (0..self.ncols()).collect(),
            // Sem colunas para comparar, as linhas seriam todas iguais, e ficava uma.
            Some([]) => {
                return Err(err(
                    Code::E0534,
                    "drop_duplicates: the list of columns is empty\n  hint: leave it out to compare whole rows",
                ))
            }
            Some(by) => by.iter().map(|n| self.col_idx(n)).collect::<Result<_, _>>()?,
        };
        let mut seen = HashSet::new();
        let first: Vec<bool> = (0..self.nrows()).map(|r| seen.insert(self.row_key(&idx, r))).collect();
        self.filter(&first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Cell {
        Cell::Str(x.into())
    }

    fn ints(xs: &[i64]) -> Vec<Cell> {
        xs.iter().map(|&x| Cell::Int(x)).collect()
    }

    fn table(cols: Vec<(&str, Vec<Cell>)>) -> Frame {
        Frame::from_cols(cols.into_iter().map(|(n, c)| (n.to_string(), c)).collect()).unwrap()
    }

    fn list(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn concat_e_o_inverso_de_shard() {
        let t = table(vec![("a", ints(&[1, 2, 3, 4, 5])), ("b", vec![s("x"), Cell::Null, s("y"), s("z"), s("w")])]);
        for world in 1..=7 {
            let parts: Vec<Frame> = (0..world).map(|r| t.shard(r, world).unwrap()).collect();
            let all = Frame::concat(&parts.iter().collect::<Vec<_>>()).unwrap();
            assert_eq!((all.schema(), all.cols), (t.schema(), t.cols.clone()));
        }
        assert!(Frame::concat(&[]).unwrap_err().contains("E0534"));
    }

    #[test]
    fn concat_casa_pelo_nome_e_junta_os_tipos() {
        let a = table(vec![("x", ints(&[1])), ("k", vec![s("a")]), ("n", vec![Cell::Null])]);
        let b = table(vec![("n", ints(&[7])), ("k", vec![s("b")]), ("x", vec![Cell::Float(2.5)])]);
        let t = Frame::concat(&[&a, &b]).unwrap();
        assert_eq!(t.names, ["x", "k", "n"]);
        assert_eq!(t.cols[0], [Cell::Float(1.0), Cell::Float(2.5)]);
        assert_eq!(t.cols[2], [Cell::Null, Cell::Int(7)]);
        assert_eq!(t.dtypes, [ColDtype::Float, ColDtype::Str, ColDtype::Int]);
        // Uma tabela sem linhas ainda diz o tipo dela.
        assert_eq!(Frame::concat(&[&a.head(0), &b.head(0)]).unwrap().dtypes, t.dtypes);
    }

    #[test]
    fn concat_recusa_colunas_e_tipos_diferentes() {
        let a = table(vec![("x", ints(&[1])), ("k", vec![s("a")])]);
        let e = Frame::concat(&[&a, &a, &a.rename("k", "j").unwrap()]).unwrap_err();
        assert!(e.contains("E0562") && e.contains("table 3") && e.contains("not have `k`, and only it has `j`"), "{e}");
        let e = Frame::concat(&[&a, &a.drop(&list(&["x"])).unwrap()]).unwrap_err();
        assert!(e.contains("different columns: it does not have `x`\n"), "{e}");
        let e = Frame::concat(&[&a.drop(&list(&["x"])).unwrap(), &a]).unwrap_err();
        assert!(e.contains("different columns: only it has `x`\n"), "{e}");
        let e = Frame::concat(&[&a, &a.with_column("x", vec![s("1")]).unwrap()]).unwrap_err();
        assert!(e.contains("E0531") && e.contains("`x` is int in table 1 and string in table 2"), "{e}");
        // Nomes repetidos: cada coluna casa uma vez, pela ordem.
        let two = table(vec![("x", ints(&[1])), ("x", ints(&[2]))]);
        assert_eq!(Frame::concat(&[&two, &two]).unwrap().cols, [ints(&[1, 1]), ints(&[2, 2])]);
        assert!(Frame::concat(&[&two, &a.rename("k", "y").unwrap()]).unwrap_err().contains("E0562"));
    }

    #[test]
    fn melt_desfaz_o_pivot() {
        let t = table(vec![
            ("loja", vec![s("A"), s("B")]),
            ("jan", ints(&[1, 2])),
            ("fev", vec![Cell::Float(0.5), Cell::Null]),
        ]);
        let m = t.melt(&list(&["loja"]), "mes", "v").unwrap();
        // pandas: t.melt(["loja"], var_name="mes", value_name="v")
        assert_eq!(m.names, ["loja", "mes", "v"]);
        assert_eq!(m.cols[0], [s("A"), s("B"), s("A"), s("B")]);
        assert_eq!(m.cols[1], [s("jan"), s("jan"), s("fev"), s("fev")]);
        assert_eq!(m.cols[2], [Cell::Float(1.0), Cell::Float(2.0), Cell::Float(0.5), Cell::Null]);
        assert_eq!(m.dtypes, [ColDtype::Str, ColDtype::Str, ColDtype::Float]);
        assert_eq!(m.pivot("loja", "mes", "v", "sum").unwrap().names, t.names);
        // sem linhas, o esquema mantém-se
        assert_eq!(t.head(0).melt(&list(&["loja"]), "mes", "v").unwrap().schema(), m.schema());
        assert_eq!(t.drop(&list(&["loja"])).unwrap().melt(&[], "mes", "v").unwrap().ncols(), 2);
    }

    #[test]
    fn melt_recusa_o_que_nao_cabe() {
        let t = table(vec![("a", ints(&[1])), ("b", ints(&[2])), ("c", vec![s("x")])]);
        let bad = |keep: &[&str], n: &str, v: &str| t.melt(&list(keep), n, v).unwrap_err();
        assert!(bad(&["a"], "n", "v").contains("`b` is int and `c` is string"));
        assert!(bad(&["a", "b", "c"], "n", "v").contains("E0534"));
        for (n, v) in [("a", "v"), ("n", "a"), ("n", "n")] {
            assert!(bad(&["a", "c"], n, v).contains("two columns called"));
        }
        assert!(bad(&["z"], "n", "v").contains("E0553"));
    }

    #[test]
    fn drop_e_drop_duplicates() {
        let t = table(vec![
            ("id", vec![Cell::Int(1), Cell::Null, Cell::Float(1.0), Cell::Null]),
            ("x", vec![s("a"), s("b"), s("c"), s("b")]),
        ]);
        assert_eq!(t.drop(&list(&["id"])).unwrap().names, ["x"]);
        assert!(t.drop(&list(&["x", "y"])).unwrap_err().contains("E0553"));
        assert_eq!(t.drop_duplicates(Some(&list(&["id"]))).unwrap().cols[1], [s("a"), s("b")]);
        assert_eq!(t.drop_duplicates(None).unwrap().cols[1], [s("a"), s("b"), s("c")]);
        assert!(t.drop_duplicates(Some(&[])).unwrap_err().contains("E0534"));
        assert_eq!(t.head(0).drop_duplicates(None).unwrap().schema(), t.schema());
    }
}
