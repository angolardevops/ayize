//! Janelas móveis: `s.rolling(7).mean()`.
//!
//! PORQUÊ sem subtrair: a forma habitual soma o valor que entra e subtrai o que sai. Depois de um valor
//! muito grande passar pela janela, os seguintes ficam com o erro dele, e um infinito estraga o resto da
//! coluna. Aqui a coluna parte-se em blocos do tamanho da janela, e cada janela junta o fim de um bloco
//! com o princípio do seguinte. O custo não depende do tamanho da janela, menos na mediana.

use crate::codes::{err, Code};
use crate::frame::{num, Cell, ColDtype};

/// Uma janela de `size` linhas, que acaba na linha actual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    size: usize,
    /// Quantos valores tem de ter para dar um resultado.
    min: usize,
}

impl Window {
    /// `min` por omissão é `size`: uma janela incompleta, ou com um nulo, dá nulo.
    pub fn new(size: i64, min: Option<i64>) -> Result<Window, String> {
        let positive = |n: i64| usize::try_from(n).ok().filter(|n| *n > 0);
        let w = positive(size).ok_or_else(|| err(Code::E0534, format!("rolling: the window needs at least 1 row, got {size}")))?;
        let m = match min {
            None => w,
            Some(m) => positive(m)
                .filter(|m| *m <= w)
                .ok_or_else(|| err(Code::E0534, format!("rolling: `min` must be between 1 and the window ({w}), got {m}")))?,
        };
        Ok(Window { size: w, min: m })
    }

    pub fn size(self) -> usize {
        self.size
    }
}

/// O que se calcula em cada janela: as agregações do `group_by`, com os mesmos nomes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Agg {
    Sum,
    Mean,
    Min,
    Max,
    Count,
    Median,
    Std,
    Var,
}

impl Agg {
    pub fn from_name(s: &str) -> Option<Agg> {
        Some(match s {
            "sum" => Agg::Sum,
            "mean" => Agg::Mean,
            "min" => Agg::Min,
            "max" => Agg::Max,
            "count" => Agg::Count,
            "median" => Agg::Median,
            "std" => Agg::Std,
            "var" => Agg::Var,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Agg::Sum => "sum",
            Agg::Mean => "mean",
            Agg::Min => "min",
            Agg::Max => "max",
            Agg::Count => "count",
            Agg::Median => "median",
            Agg::Std => "std",
            Agg::Var => "var",
        }
    }
}

/// O resumo de um troço da coluna: `n` valores, com `a` e `b` conforme a agregação (a soma; o extremo; a
/// média e a soma dos quadrados dos desvios).
#[derive(Clone, Copy)]
struct Part {
    n: usize,
    a: f64,
    b: f64,
}

const EMPTY: Part = Part { n: 0, a: 0.0, b: 0.0 };

/// Junta dois troços seguidos.
fn join(agg: Agg, x: Part, y: Part) -> Part {
    if x.n == 0 || y.n == 0 {
        return if x.n == 0 { y } else { x };
    }
    let n = x.n + y.n;
    let (a, b) = match agg {
        Agg::Min => (x.a.min(y.a), 0.0),
        Agg::Max => (x.a.max(y.a), 0.0),
        Agg::Std | Agg::Var => {
            // Chan, Golub e LeVeque: a variância de dois grupos a partir da de cada um.
            let (d, part) = (y.a - x.a, y.n as f64 / n as f64);
            (x.a + d * part, x.b + y.b + d * d * x.n as f64 * part)
        }
        _ => (x.a + y.a, 0.0),
    };
    Part { n, a, b }
}

/// Aplica `agg` a cada janela. O nulo (e o NaN, como nas outras agregações) não conta como valor.
pub fn rolling(col: &[Cell], w: Window, agg: Agg) -> Result<(Vec<Cell>, ColDtype), String> {
    if agg == Agg::Count {
        let has = |c: &Cell| !matches!(c, Cell::Null);
        let xs: Vec<Option<f64>> = col.iter().map(|c| has(c).then_some(0.0)).collect();
        return Ok((windows(&xs, w, agg, |p| Cell::Int(p.n as i64)), ColDtype::Int));
    }
    let what = format!("rolling({}).{}", w.size, agg.name());
    let xs = col.iter().enumerate().map(|(r, c)| Ok(num(&what, r, c)?.filter(|x| !x.is_nan()))).collect::<Result<Vec<_>, String>>()?;
    let out = match agg {
        Agg::Median => medians(&xs, w),
        Agg::Mean => windows(&xs, w, agg, |p| Cell::Float(p.a / p.n as f64)),
        // Amostral (÷N-1), como no `group_by`: com um só valor não há desvio.
        Agg::Std | Agg::Var if w.size == 1 => vec![Cell::Null; xs.len()],
        Agg::Std | Agg::Var => windows(&xs, w, agg, |p| match p.n {
            1 => Cell::Null,
            n => {
                let v = p.b / (n - 1) as f64;
                Cell::Float(if agg == Agg::Std { v.sqrt() } else { v })
            }
        }),
        _ => windows(&xs, w, agg, |p| Cell::Float(p.a)),
    };
    Ok((out, ColDtype::Float))
}

fn windows(xs: &[Option<f64>], w: Window, agg: Agg, value: impl Fn(Part) -> Cell) -> Vec<Cell> {
    let one = |x: &Option<f64>| x.map_or(EMPTY, |a| Part { n: 1, a, b: 0.0 });
    let mut out = Vec::with_capacity(xs.len());
    // `tail[i]`: o bloco anterior, da posição `i` até ao fim.
    let mut tail: Vec<Part> = Vec::new();
    for block in xs.chunks(w.size) {
        let mut head = EMPTY;
        for (i, x) in block.iter().enumerate() {
            head = join(agg, head, one(x));
            let p = tail.get(i + 1).map_or(head, |t| join(agg, *t, head));
            out.push(if p.n >= w.min { value(p) } else { Cell::Null });
        }
        let mut acc = EMPTY;
        tail = block.iter().rev().map(|x| {
            acc = join(agg, one(x), acc);
            acc
        }).collect();
        tail.reverse();
    }
    out
}

/// A mediana não se junta por troços: guarda-se a janela ordenada.
fn medians(xs: &[Option<f64>], w: Window) -> Vec<Cell> {
    let mut sorted: Vec<f64> = Vec::new();
    let place = |s: &[f64], x: f64| s.partition_point(|y| y.total_cmp(&x).is_lt());
    xs.iter()
        .enumerate()
        .map(|(i, x)| {
            if let Some(old) = i.checked_sub(w.size).and_then(|j| xs[j]) {
                sorted.remove(place(&sorted, old));
            }
            if let Some(x) = *x {
                sorted.insert(place(&sorted, x), x);
            }
            let n = sorted.len();
            if n < w.min {
                return Cell::Null;
            }
            Cell::Float(if n % 2 == 1 { sorted[n / 2] } else { sorted[n / 2 - 1] + (sorted[n / 2] - sorted[n / 2 - 1]) * 0.5 })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::agg_column;

    fn run(col: &[Cell], size: i64, min: Option<i64>, agg: Agg) -> Vec<Cell> {
        rolling(col, Window::new(size, min).unwrap(), agg).unwrap().0
    }

    /// Cada janela dá o mesmo que a agregação da coluna sobre essas linhas.
    #[test]
    fn igual_a_agregar_cada_janela() {
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        };
        let col: Vec<Cell> = (0..200)
            .map(|_| match next() % 8 {
                0 => Cell::Null,
                1 => Cell::Float(f64::NAN),
                2 => Cell::Int((next() % 50) as i64),
                _ => Cell::Float(next() as f64 / 1e7 - 100.0),
            })
            .collect();
        for name in ["sum", "mean", "min", "max", "count", "median", "std", "var"] {
            let agg = Agg::from_name(name).unwrap();
            for (size, min) in [(1, 1), (2, 1), (3, 3), (7, 2), (64, 5), (200, 1), (500, 1)] {
                let got = run(&col, size, Some(min), agg);
                for (i, g) in got.iter().enumerate() {
                    let rows = &col[(i + 1).saturating_sub(size as usize)..=i];
                    let values = rows.iter().filter(|c| match agg {
                        Agg::Count => **c != Cell::Null,
                        _ => c.as_f64().is_some_and(|x| !x.is_nan()),
                    });
                    let want = if values.count() < min as usize { Cell::Null } else { agg_column(rows, name).unwrap() };
                    let close = match (g, &want) {
                        (Cell::Float(a), Cell::Float(b)) => (a - b).abs() <= 1e-9 * b.abs().max(1.0),
                        (a, b) => a == b,
                    };
                    assert!(close, "{name} size={size} min={min} row {i}: {g:?} != {want:?}");
                }
            }
        }
    }

    #[test]
    fn um_valor_enorme_ou_infinito_nao_estraga_as_janelas_seguintes() {
        let col: Vec<Cell> = [1e16, f64::INFINITY, 1.0, 2.0, 3.0, 4.0].map(Cell::Float).into();
        let got = run(&col, 2, None, Agg::Sum);
        assert_eq!(got[3..], [Cell::Float(3.0), Cell::Float(5.0), Cell::Float(7.0)]);
        assert_eq!(run(&[Cell::Float(0.1), Cell::Float(0.1), Cell::Float(0.1)], 3, None, Agg::Var)[2], Cell::Float(0.0));
    }

    #[test]
    fn janela_incompleta_ou_com_nulo_da_nulo() {
        let col = [Cell::Int(1), Cell::Int(2), Cell::Null, Cell::Int(4), Cell::Int(5)];
        let f = Cell::Float;
        assert_eq!(run(&col, 2, None, Agg::Sum), [Cell::Null, f(3.0), Cell::Null, Cell::Null, f(9.0)]);
        assert_eq!(run(&col, 2, Some(1), Agg::Sum), [f(1.0), f(3.0), f(2.0), f(4.0), f(9.0)]);
        assert_eq!(run(&col, 1 << 40, Some(1), Agg::Count).last(), Some(&Cell::Int(4)));
        assert!(run(&[], 3, None, Agg::Mean).is_empty());
        for (size, min) in [(0, None), (-1, None), (3, Some(0)), (3, Some(4))] {
            assert!(Window::new(size, min).unwrap_err().contains("E0534"), "{size} {min:?}");
        }
        let e = rolling(&[Cell::Str("a".into())], Window::new(2, None).unwrap(), Agg::Mean).unwrap_err();
        assert!(e.contains("E0531") && e.contains("rolling(2).mean") && e.contains("row 0"), "{e}");
    }
}
