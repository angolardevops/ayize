//! Operadores e funções de uma coluna, e as expressões adiadas do `Lazy` (AEP-0072).
//!
//! PORQUÊ num só sítio: `df["qtd"] > 5` e `lz["qtd"] > 5` têm de dar o mesmo. A `Column` aplica estes
//! kernels já; a `LazyColumn` guarda a mesma operação numa [`Expr`] e aplica-os no `collect()`.

use crate::codes::{err, Code};
use crate::datetime::{Field, Layout, Unit};
use crate::frame::{
    bad_cell, cell_bool, col_cast, col_contains, col_fill_null, col_is_null, col_lower, col_replace,
    col_split_get, map_str, col_to_time, col_trim, col_upper, kind, map_time, len_check, num, Cell, ColDtype, Frame,
};
use crate::rolling::{rolling, Agg, Window};
use crate::strings;
use std::rc::Rc;

/// Um operador entre colunas, ou entre uma coluna e um escalar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Gt,
    Lt,
    Ge,
    Le,
    Eq,
    Ne,
    And,
    Or,
}

impl Op {
    pub fn sym(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::Gt => ">",
            Op::Lt => "<",
            Op::Ge => ">=",
            Op::Le => "<=",
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::And => "&",
            Op::Or => "|",
        }
    }
}

/// As células de uma coluna e o tipo que ela traz (`None`: a inferir do conteúdo).
pub type Cells = (Vec<Cell>, Option<ColDtype>);

/// Um operando. Pelo menos um dos dois é uma coluna; dois escalares não chegam aqui.
#[derive(Clone, Copy)]
pub enum Side<'a> {
    Col(&'a [Cell], Option<ColDtype>),
    Scalar(&'a Cell),
}

impl Side<'_> {
    fn dtype(self) -> ColDtype {
        match self {
            Side::Col(c, dt) => dt.unwrap_or_else(|| ColDtype::from_cells(c)),
            Side::Scalar(c) => ColDtype::from_cells(std::slice::from_ref(c)),
        }
    }
}

/// Aplica `f(linha, a, b)` a cada par de células. Comprimentos diferentes → E0562.
fn zip_with(a: Side, b: Side, f: impl Fn(usize, &Cell, &Cell) -> Result<Cell, String>) -> Result<Vec<Cell>, String> {
    match (a, b) {
        (Side::Col(a, _), Side::Col(b, _)) => {
            len_check(a, b)?;
            a.iter().zip(b).enumerate().map(|(r, (x, y))| f(r, x, y)).collect()
        }
        (Side::Col(a, _), Side::Scalar(y)) => a.iter().enumerate().map(|(r, x)| f(r, x, y)).collect(),
        (Side::Scalar(x), Side::Col(b, _)) => b.iter().enumerate().map(|(r, y)| f(r, x, y)).collect(),
        (Side::Scalar(x), Side::Scalar(y)) => Ok(vec![f(0, x, y)?]),
    }
}

/// `a op b`, linha a linha. As regras estão no AEP-0072.
pub fn binop(op: Op, a: Side, b: Side) -> Result<Cells, String> {
    match op {
        Op::Add | Op::Sub | Op::Mul | Op::Div => arith(op, a, b),
        Op::And | Op::Or => logic(op, a, b).map(|c| (c, Some(ColDtype::Bool))),
        _ => compare(op, a, b).map(|c| (c, Some(ColDtype::Bool))),
    }
}

/// Contas. `Null` propaga; texto ou bool → E0531. Dois `int` dão `int`, menos em `/`, que é sempre
/// `float`: uma razão entre colunas truncada seria um resultado errado sem aviso.
fn arith(op: Op, a: Side, b: Side) -> Result<Cells, String> {
    use ColDtype::{Int, Null};
    let ints = op != Op::Div && matches!((a.dtype(), b.dtype()), (Int, Int | Null) | (Null, Int));
    let what = format!("`{}`", op.sym());
    let out = zip_with(a, b, |r, x, y| {
        if let (true, Cell::Int(p), Cell::Int(q)) = (ints, x, y) {
            let v = match op {
                Op::Add => p.checked_add(*q),
                Op::Sub => p.checked_sub(*q),
                _ => p.checked_mul(*q),
            };
            return v.map(Cell::Int).ok_or_else(|| {
                err(Code::E0521, format!("integer overflow in row {r}: {p} {} {q}\n  hint: convert a column first with .cast(\"float\")", op.sym()))
            });
        }
        Ok(match (num(&what, r, x)?, num(&what, r, y)?) {
            (Some(p), Some(q)) => Cell::Float(match op {
                Op::Add => p + q,
                Op::Sub => p - q,
                Op::Mul => p * q,
                _ => p / q,
            }),
            _ => Cell::Null,
        })
    })?;
    Ok((out, Some(if ints { Int } else { ColDtype::Float })))
}

/// Comparações. Números comparam-se entre si (`20 == 20.0`) e o resto só com o mesmo tipo. `Null`
/// propaga: não se sabe se um valor em falta é maior do que 5. Por isso o negado de um filtro também não
/// o traz. Comparar com o próprio `nil` daria tudo nulo, e é um erro que aponta para `is_null()`.
fn compare(op: Op, a: Side, b: Side) -> Result<Vec<Cell>, String> {
    use std::cmp::Ordering::{self, *};
    let test: fn(Option<Ordering>) -> bool = match op {
        Op::Eq => |o| o == Some(Equal),
        Op::Ne => |o| o != Some(Equal),
        Op::Gt => |o| o == Some(Greater),
        Op::Lt => |o| o == Some(Less),
        Op::Ge => |o| matches!(o, Some(Greater | Equal)),
        _ => |o| matches!(o, Some(Less | Equal)),
    };
    let sym = op.sym();
    if matches!(a, Side::Scalar(Cell::Null)) || matches!(b, Side::Scalar(Cell::Null)) {
        return Err(err(
            Code::E0531,
            format!("`{sym}`: comparing a column with nil is never true\n  hint: use .is_null(), or !….is_null() for the rows that have a value"),
        ));
    }
    zip_with(a, b, |r, x, y| {
        let ord = match (x, y) {
            (Cell::Null, _) | (_, Cell::Null) => return Ok(Cell::Null),
            (Cell::Int(p), Cell::Int(q)) => Some(p.cmp(q)), // em f64 perdia dígitos acima de 2^53
            (Cell::Str(p), Cell::Str(q)) => Some(p.cmp(q)),
            (Cell::Time(p), Cell::Time(q)) => Some(p.cmp(q)),
            (Cell::Bool(p), Cell::Bool(q)) if matches!(op, Op::Eq | Op::Ne) => Some(p.cmp(q)),
            _ => match (x.as_f64(), y.as_f64()) {
                (Some(p), Some(q)) => p.partial_cmp(&q), // NaN: `None`, como no IEEE-754
                _ => {
                    let time = matches!(x, Cell::Time(_)) || matches!(y, Cell::Time(_));
                    let hint = if time { "compare with time.parse(\"2024-01-31\")?, or .cast(\"datetime\") the other column" } else { "convert the column first with .cast(…)" };
                    return Err(err(
                        Code::E0531,
                        format!("`{sym}`: row {r} compares {} `{}` with {} `{}`\n  hint: {hint}", kind(x), x.display(), kind(y), y.display()),
                    ))
                }
            },
        };
        Ok(Cell::Bool(test(ord)))
    })
}

/// `&` e `|` com a lógica de três valores de Kleene: o nulo é «desconhecido», e só aparece no resultado
/// quando este depende dele (`null & false` é `false`; `null & true` é nulo).
fn logic(op: Op, a: Side, b: Side) -> Result<Vec<Cell>, String> {
    for s in [a, b] {
        if let Side::Scalar(c) = s {
            if !matches!(c, Cell::Bool(_)) {
                return Err(err(
                    Code::E0531,
                    format!(
                        "`{}` combines columns of booleans, but one side is {} `{}`\n  hint: put each comparison in parentheses: (a > 1) {} (b == 2)",
                        op.sym(), kind(c), c.display(), op.sym()
                    ),
                ));
            }
        }
    }
    let what = format!("`{}`", op.sym());
    // O valor que decide sozinho: `false` no `&`, `true` no `|`.
    let decides = op == Op::Or;
    zip_with(a, b, |r, x, y| {
        Ok(match (cell_bool(&what, r, x)?, cell_bool(&what, r, y)?) {
            (Some(p), _) | (_, Some(p)) if p == decides => Cell::Bool(decides),
            (Some(_), Some(q)) => Cell::Bool(q),
            _ => Cell::Null,
        })
    })
}

/// `!coluna`: o nulo continua nulo; o que não é bool → E0531.
pub fn not(a: &[Cell]) -> Result<Cells, String> {
    let out = a.iter().enumerate().map(|(r, x)| Ok(cell_bool("`!`", r, x)?.map_or(Cell::Null, |b| Cell::Bool(!b))));
    Ok((out.collect::<Result<_, String>>()?, Some(ColDtype::Bool)))
}

/// `-coluna`.
pub fn neg(a: &[Cell], dt: Option<ColDtype>) -> Result<Cells, String> {
    let out = a.iter().enumerate().map(|(r, x)| match x {
        Cell::Null => Ok(Cell::Null),
        Cell::Int(n) => n.checked_neg().map(Cell::Int).ok_or_else(|| err(Code::E0521, format!("integer overflow in row {r}: -({n})"))),
        Cell::Float(f) => Ok(Cell::Float(-f)),
        _ => Err(bad_cell("`-`", "numbers", r, x, "")),
    });
    Ok((out.collect::<Result<_, String>>()?, dt))
}

/// Uma função que dá uma coluna do mesmo tamanho: as que `Column` e `LazyColumn` têm em comum.
#[derive(Clone, Debug)]
pub enum Func {
    IsNull,
    FillNull(Cell),
    /// `format` só no `datetime`.
    Cast { dtype: String, strict: bool, format: Option<String> },
    Contains(String),
    Lower,
    Upper,
    Trim,
    Replace(String, String),
    SplitGet(String, usize),
    Capitalize,
    TrimStart,
    TrimEnd,
    StartsWith(String),
    EndsWith(String),
    /// Os caracteres `[início, fim)`.
    Slice(usize, usize),
    Pad { width: usize, fill: char, at_start: bool },
    Rolling(Window, Agg),
    TimeField(Field),
    Trunc(Unit),
    Format(Layout),
    UnixNanos,
}

impl Func {
    pub fn apply(&self, c: &[Cell], dt: Option<ColDtype>) -> Result<Cells, String> {
        let text = |r: Result<Vec<Cell>, String>| r.map(|c| (c, Some(ColDtype::Str)));
        match self {
            // Total: cada célula dá um bool, nunca nulo.
            Func::IsNull => Ok((col_is_null(c), Some(ColDtype::Bool))),
            Func::FillNull(v) => {
                let dt = dt.unwrap_or_else(|| ColDtype::from_cells(c));
                let (out, dt) = col_fill_null(c, dt, v).map_err(|e| err(Code::E0531, format!("fill_null: the column {e}")))?;
                Ok((out, Some(dt)))
            }
            // O tipo pedido fica, mesmo numa coluna toda nula: `to_tensor` conta com ela.
            Func::Cast { dtype, strict, format } => {
                let out = match (dtype.as_str(), format) {
                    ("datetime", Some(f)) => col_to_time(c, Some(f), *strict)?,
                    (_, Some(_)) => {
                        return Err(err(
                            Code::E0534,
                            format!("cast(\"{dtype}\"): `format` is only for \"datetime\"\n  hint: to write a date as text, use .format(\"%d/%m/%Y\")"),
                        ))
                    }
                    _ => col_cast(c, dtype, *strict)?,
                };
                Ok((out, ColDtype::from_name(dtype)))
            }
            Func::Contains(s) => Ok((col_contains(c, s)?, Some(ColDtype::Bool))),
            Func::Lower => text(col_lower(c)),
            Func::Upper => text(col_upper(c)),
            Func::Trim => text(col_trim(c)),
            Func::Replace(from, to) => text(col_replace(c, from, to)),
            Func::SplitGet(sep, i) => text(col_split_get(c, sep, *i)),
            Func::Capitalize => text(map_str(c, "capitalize", |s| Cell::Str(strings::capitalize(s)))),
            Func::TrimStart => text(map_str(c, "trim_start", |s| Cell::Str(s.trim_start().to_string()))),
            Func::TrimEnd => text(map_str(c, "trim_end", |s| Cell::Str(s.trim_end().to_string()))),
            Func::StartsWith(p) => Ok((map_str(c, "starts_with", |s| Cell::Bool(s.starts_with(p.as_str())))?, Some(ColDtype::Bool))),
            Func::EndsWith(p) => Ok((map_str(c, "ends_with", |s| Cell::Bool(s.ends_with(p.as_str())))?, Some(ColDtype::Bool))),
            Func::Slice(a, b) => text(map_str(c, "slice", |s| Cell::Str(strings::slice(s, *a, *b)))),
            Func::Pad { width, fill, at_start } => {
                let what = if *at_start { "pad_start" } else { "pad_end" };
                // O limite é o da coluna toda: mil linhas de 1 GB também não cabem na memória.
                if width.saturating_mul(fill.len_utf8()).saturating_mul(c.len()) > strings::MAX_BYTES {
                    return Err(err(Code::E0559, format!("{what}: {} rows padded to {width} characters exceed the size limit ({} bytes)", c.len(), strings::MAX_BYTES)));
                }
                text(map_str(c, what, |s| Cell::Str(strings::pad_within(s, *width, *fill, *at_start))))
            }
            Func::Rolling(w, agg) => rolling(c, *w, *agg).map(|(c, dt)| (c, Some(dt))),
            Func::TimeField(f) => Ok((map_time(c, f.name(), |t| Some(Cell::Int(f.of(t))))?, Some(ColDtype::Int))),
            Func::Trunc(u) => Ok((map_time(c, "trunc", |t| u.trunc(t).map(Cell::Time))?, Some(ColDtype::Time))),
            Func::Format(l) => text(map_time(c, "format", |t| Some(Cell::Str(l.format(t))))),
            Func::UnixNanos => Ok((map_time(c, "unix_nanos", |t| Some(Cell::Int(t)))?, Some(ColDtype::Int))),
        }
    }
}

/// Uma expressão com mais níveis do que isto é um erro: avaliá-la e largá-la é recursivo.
const MAX_DEPTH: usize = 500;

/// Um operando de uma expressão adiada.
#[derive(Clone, Debug)]
pub enum Arg {
    Expr(Expr),
    Scalar(Cell),
}

#[derive(Debug)]
enum Node {
    Col(String),
    Bin(Op, Arg, Arg),
    Not(Expr),
    Neg(Expr),
    Func(Func, Expr),
}

/// Uma `LazyColumn`: guarda nomes de colunas, e não dados. É avaliada no `collect()` contra a tabela tal
/// como está nesse passo, por isso serve depois de um `sort`, `head` ou `group_by`.
#[derive(Clone, Debug)]
pub struct Expr {
    node: Rc<Node>,
    depth: usize,
}

impl Expr {
    pub fn col(name: &str) -> Expr {
        Expr { node: Rc::new(Node::Col(name.to_string())), depth: 1 }
    }

    fn over(node: Node, depth: usize) -> Result<Expr, String> {
        if depth >= MAX_DEPTH {
            return Err(err(
                Code::E0534,
                format!("the lazy expression has more than {MAX_DEPTH} levels\n  hint: split it with .with_column(…), or call .collect() first"),
            ));
        }
        Ok(Expr { node: Rc::new(node), depth: depth + 1 })
    }

    pub fn bin(op: Op, a: Arg, b: Arg) -> Result<Expr, String> {
        let depth = |x: &Arg| if let Arg::Expr(e) = x { e.depth } else { 0 };
        let d = depth(&a).max(depth(&b));
        Expr::over(Node::Bin(op, a, b), d)
    }

    pub fn negated(&self) -> Result<Expr, String> {
        Expr::over(Node::Not(self.clone()), self.depth)
    }

    pub fn minus(&self) -> Result<Expr, String> {
        Expr::over(Node::Neg(self.clone()), self.depth)
    }

    pub fn with(&self, f: Func) -> Result<Expr, String> {
        Expr::over(Node::Func(f, self.clone()), self.depth)
    }

    pub fn eval(&self, f: &Frame) -> Result<Cells, String> {
        fn arg(a: &Arg, f: &Frame) -> Result<Option<Cells>, String> {
            match a {
                Arg::Expr(e) => e.eval(f).map(Some),
                Arg::Scalar(_) => Ok(None),
            }
        }
        fn side<'a>(a: &'a Arg, cells: &'a Option<Cells>) -> Side<'a> {
            match (a, cells) {
                (Arg::Scalar(c), _) => Side::Scalar(c),
                (_, Some((c, dt))) => Side::Col(c, *dt),
                (_, None) => Side::Scalar(&Cell::Null), // `arg` avalia sempre um `Arg::Expr`
            }
        }
        match &*self.node {
            Node::Col(name) => Ok((f.column(name)?.clone(), f.dtype_of(name))),
            Node::Bin(op, a, b) => {
                let (x, y) = (arg(a, f)?, arg(b, f)?);
                binop(*op, side(a, &x), side(b, &y))
            }
            Node::Not(e) => not(&e.eval(f)?.0),
            Node::Neg(e) => {
                let (c, dt) = e.eval(f)?;
                neg(&c, dt)
            }
            Node::Func(g, e) => {
                let (c, dt) = e.eval(f)?;
                g.apply(&c, dt)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: bool) -> Cell {
        Cell::Bool(x)
    }
    fn col(c: &[Cell]) -> Side<'_> {
        Side::Col(c, None)
    }

    #[test]
    fn kleene_tabela_completa() {
        let v = [b(true), b(false), Cell::Null];
        let and = [[b(true), b(false), Cell::Null], [b(false), b(false), b(false)], [Cell::Null, b(false), Cell::Null]];
        let or = [[b(true), b(true), b(true)], [b(true), b(false), Cell::Null], [b(true), Cell::Null, Cell::Null]];
        for (i, x) in v.iter().enumerate() {
            let x = vec![x.clone(); 3];
            assert_eq!(binop(Op::And, col(&x), col(&v)).unwrap().0, and[i]);
            assert_eq!(binop(Op::Or, col(&x), col(&v)).unwrap().0, or[i]);
        }
        assert_eq!(not(&v).unwrap().0, [b(false), b(true), Cell::Null]);
        // Um lado que decide não esconde o tipo errado do outro.
        for e in [
            binop(Op::And, col(&[Cell::Int(1)]), col(&[b(false)])).unwrap_err(),
            binop(Op::Or, col(&[b(true)]), col(&[Cell::Int(1)])).unwrap_err(),
            not(&[Cell::Int(1)]).unwrap_err(),
        ] {
            assert!(e.contains("E0531") && e.contains("booleans"), "{e}");
        }
        assert!(binop(Op::And, col(&[b(true)]), col(&[])).unwrap_err().contains("E0562"));
        let e = binop(Op::And, Side::Scalar(&Cell::Int(5)), col(&[b(true)])).unwrap_err();
        assert!(e.contains("in parentheses"), "{e}");
    }

    #[test]
    fn comparar_propaga_nulos_e_recusa_tipos_diferentes() {
        let c = [Cell::Int(1), Cell::Null, Cell::Float(0.5)];
        let um = Cell::Int(1);
        assert_eq!(binop(Op::Ge, col(&c), Side::Scalar(&um)).unwrap().0, [b(true), Cell::Null, b(false)]);
        assert_eq!(binop(Op::Ne, col(&c), Side::Scalar(&um)).unwrap().0, [b(false), Cell::Null, b(true)]);
        // o escalar à esquerda não troca o sentido: 1 >= c
        assert_eq!(binop(Op::Ge, Side::Scalar(&um), col(&c)).unwrap().0, [b(true), Cell::Null, b(true)]);
        assert!(binop(Op::Eq, col(&c), Side::Scalar(&Cell::Str("1".into()))).unwrap_err().contains("E0531"));
        assert!(binop(Op::Gt, col(&[b(true)]), Side::Scalar(&b(false))).unwrap_err().contains("E0531"));
        assert!(binop(Op::Eq, col(&c), Side::Scalar(&Cell::Null)).unwrap_err().contains("is_null"));
        let grande = 1i64 << 53;
        assert_eq!(binop(Op::Eq, col(&[Cell::Int(grande + 1)]), Side::Scalar(&Cell::Int(grande))).unwrap().0, [b(false)]);
    }

    #[test]
    fn contas_guardam_o_int_menos_na_divisao() {
        let c = [Cell::Int(7), Cell::Null];
        let dois = Cell::Int(2);
        let r = |op, a, b| binop(op, a, b).unwrap();
        assert_eq!(r(Op::Mul, col(&c), Side::Scalar(&dois)), (vec![Cell::Int(14), Cell::Null], Some(ColDtype::Int)));
        assert_eq!(r(Op::Div, col(&c), Side::Scalar(&dois)), (vec![Cell::Float(3.5), Cell::Null], Some(ColDtype::Float)));
        assert_eq!(r(Op::Sub, Side::Scalar(&dois), col(&c)).0, [Cell::Int(-5), Cell::Null]);
        assert_eq!(r(Op::Add, col(&c), Side::Scalar(&Cell::Float(0.5))).0, [Cell::Float(7.5), Cell::Null]);
        // uma coluna `float` não passa a `int` por só ter nulos
        assert_eq!(r(Op::Add, Side::Col(&[Cell::Null], Some(ColDtype::Float)), Side::Scalar(&dois)).1, Some(ColDtype::Float));
        let e = binop(Op::Add, col(&[Cell::Int(i64::MAX)]), Side::Scalar(&dois)).unwrap_err();
        assert!(e.contains("E0521") && e.contains("row 0"), "{e}");
        assert!(binop(Op::Mul, col(&[Cell::Str("a".into())]), Side::Scalar(&dois)).unwrap_err().contains("E0531"));
        assert!(neg(&[Cell::Int(i64::MIN)], None).unwrap_err().contains("E0521"));
    }

    #[test]
    fn expressao_funda_e_erro_e_nao_rebenta_a_pilha() {
        let mut e = Expr::col("a");
        let r = (0..MAX_DEPTH + 1).try_for_each(|_| {
            e = Expr::bin(Op::Add, Arg::Expr(e.clone()), Arg::Scalar(Cell::Int(1)))?;
            Ok::<_, String>(())
        });
        assert!(r.unwrap_err().contains("levels"));
        let f = Frame::from_cols(vec![("a".into(), vec![Cell::Int(0)])]).unwrap();
        assert_eq!(e.eval(&f).unwrap().0, [Cell::Int(MAX_DEPTH as i64 - 1)]);
    }
}
