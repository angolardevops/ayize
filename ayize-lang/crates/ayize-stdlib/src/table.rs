//! O texto de um `Frame` ou de uma `Column` no `print` e no REPL.
//!
//! Mostra o que se quer saber antes de usar os dados: nomes, tipos, valores, nulos e dimensões. É uma
//! função pura dos dados: não olha para a largura do terminal, para o mesmo programa dar sempre a mesma
//! saída. Tudo o que fica de fora é dito: `…` no sítio e a contagem no rodapé.

use crate::frame::{only_dates, Cell, ColDtype, Frame};

/// Até este número de linhas mostram-se todas; acima, as primeiras e as últimas `EDGE_ROWS`.
const MAX_ROWS: usize = 20;
const EDGE_ROWS: usize = 5;
/// Largura máxima de uma célula ou de um nome, e da tabela, em colunas do terminal.
const MAX_CELL: usize = 32;
const MAX_WIDTH: usize = 100;
/// Casas decimais mostradas. O valor não muda: `to_list()` dá-o inteiro.
const MAX_DECIMALS: usize = 6;
/// Nomes listados no rodapé antes de se passar a uma contagem.
const MAX_NAMES: usize = 8;
const GAP: &str = "  ";

/// A tabela de um `Frame`: nomes, tipos, linhas e um rodapé com as dimensões e os nulos.
pub fn frame(f: &Frame) -> String {
    let cols: Vec<TextCol> = f
        .names
        .iter()
        .zip(&f.cols)
        .zip(&f.dtypes)
        .map(|((name, cells), dt)| TextCol::new(Some(name), cells, *dt))
        .collect();
    let shown = fitting(&cols);
    let mut out = render(&cols[..shown], shown < cols.len());
    out.push_str(&format!("[{} × {}]", plural(f.nrows(), "row"), plural(f.ncols(), "column")));
    if shown < cols.len() {
        out.push_str(&format!("{GAP}not shown: {}", listed(f.names[shown..].iter().map(|n| clip(n)))));
    }
    let nulls = f.names.iter().zip(&f.cols).filter_map(|(n, c)| match nulls(c) {
        0 => None,
        k => Some(format!("{} {k}", clip(n))),
    });
    let nulls = listed(nulls);
    if !nulls.is_empty() {
        out.push_str(&format!("{GAP}nulls: {nulls}"));
    }
    out
}

/// A tabela de uma `Column`: como a de um `Frame`, sem nome.
pub fn column(cells: &[Cell], dtype: Option<ColDtype>) -> String {
    let dt = dtype.unwrap_or_else(|| ColDtype::from_cells(cells));
    let mut out = render(&[TextCol::new(None, cells, dt)], false);
    out.push_str(&format!("[{}]", plural(cells.len(), "value")));
    match nulls(cells) {
        0 => {}
        k => out.push_str(&format!("{GAP}nulls: {k}")),
    }
    out
}

fn nulls(cells: &[Cell]) -> usize {
    cells.iter().filter(|c| **c == Cell::Null).count()
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// `a, b, c`, ou os primeiros e `+n more`.
fn listed(items: impl Iterator<Item = String>) -> String {
    let mut items: Vec<String> = items.collect();
    if items.len() > MAX_NAMES {
        let more = items.len() - MAX_NAMES;
        items.truncate(MAX_NAMES);
        items.push(format!("+{more} more"));
    }
    items.join(", ")
}

/// Uma coluna já em texto: o cabeçalho (nome e tipo) e as linhas mostradas.
struct TextCol {
    head: Vec<String>,
    /// `None` é a linha do `…`.
    rows: Vec<Option<String>>,
    right: bool,
    width: usize,
}

impl TextCol {
    fn new(name: Option<&str>, cells: &[Cell], dt: ColDtype) -> TextCol {
        let n = cells.len();
        let (top, bottom) = if n > MAX_ROWS { (EDGE_ROWS, n - EDGE_ROWS) } else { (n, n) };
        let visible = || cells[..top].iter().chain(&cells[bottom..]);
        let decimals = visible().filter_map(decimals).max().unwrap_or(1);
        let dates = only_dates(cells);
        let text = |c: &Cell| {
            Some(match c {
                Cell::Time(t) => crate::datetime::short(*t, dates),
                c => cell(c, decimals),
            })
        };
        let mut rows: Vec<Option<String>> = cells[..top].iter().map(text).collect();
        if top < bottom {
            rows.push(None);
        }
        rows.extend(cells[bottom..].iter().map(text));
        let mut head: Vec<String> = name.map(clip).into_iter().collect();
        head.push(dt.as_str().to_string());
        let width = head.iter().chain(rows.iter().flatten()).map(|s| width(s)).max().unwrap_or(0);
        TextCol { head, rows, right: matches!(dt, ColDtype::Int | ColDtype::Float), width }
    }
}

/// Quantas colunas cabem em `MAX_WIDTH` (pelo menos uma), a contar com o `…` das que não cabem.
fn fitting(cols: &[TextCol]) -> usize {
    let mut used = 0;
    for (i, c) in cols.iter().enumerate() {
        let gap = if i == 0 { 0 } else { GAP.len() };
        let more = if i + 1 < cols.len() { GAP.len() + 1 } else { 0 };
        if i > 0 && used + gap + c.width + more > MAX_WIDTH {
            return i;
        }
        used += gap + c.width;
    }
    cols.len()
}

fn render(cols: &[TextCol], more: bool) -> String {
    let Some(first) = cols.first() else { return String::new() };
    let mut out = String::new();
    let mut line = |cell: &dyn Fn(&TextCol) -> Option<String>| {
        let mut l = String::new();
        for (i, c) in cols.iter().enumerate() {
            if i > 0 {
                l.push_str(GAP);
            }
            let s = cell(c).unwrap_or_else(|| "…".into());
            let pad = " ".repeat(c.width.saturating_sub(width(&s)));
            l.push_str(&if c.right { pad + &s } else { s + &pad });
        }
        if more {
            l.push_str(GAP);
            l.push('…');
        }
        out.push_str(l.trim_end());
        out.push('\n');
    };
    for h in 0..first.head.len() {
        line(&|c| Some(c.head[h].clone()));
    }
    for r in 0..first.rows.len() {
        line(&|c| c.rows[r].clone());
    }
    out
}

/// Um float que se escreve com casas fixas; os outros vão em notação científica.
fn is_plain(x: f64) -> bool {
    x == 0.0 || (1e-4..1e15).contains(&x.abs())
}

/// Casas decimais que uma célula pede, entre 1 e `MAX_DECIMALS`. A coluna usa o máximo, para o ponto
/// decimal ficar alinhado.
fn decimals(c: &Cell) -> Option<usize> {
    match c {
        Cell::Float(x) if x.is_finite() && is_plain(*x) => {
            let s = format!("{x:.MAX_DECIMALS$}");
            let frac = s.trim_end_matches('0').split_once('.').map_or(0, |(_, f)| f.len());
            Some(frac.max(1))
        }
        _ => None,
    }
}

fn cell(c: &Cell, decimals: usize) -> String {
    match c {
        Cell::Float(x) if x.is_finite() && is_plain(*x) => format!("{x:.decimals$}"),
        Cell::Float(x) if x.is_finite() => {
            // `1.500000e-7` → `1.5e-7`
            let s = format!("{x:.MAX_DECIMALS$e}");
            match s.split_once('e') {
                Some((m, e)) => format!("{}e{e}", m.trim_end_matches('0').trim_end_matches('.')),
                None => s,
            }
        }
        Cell::Str(s) => clip(s),
        other => other.display(),
    }
}

/// Uma string numa só linha: os caracteres de controlo aparecem escapados (`\n`, `\u{1b}`), para um
/// dado não partir a tabela nem mandar sequências ao terminal, e o que passa de `MAX_CELL` dá `…`.
fn clip(s: &str) -> String {
    let mut out = String::new();
    let mut used = 0;
    // Onde cortar se o texto não couber, com lugar para o `…`.
    let mut cut = 0;
    for ch in s.chars() {
        let piece = if is_control(ch) { ch.escape_default().to_string() } else { ch.to_string() };
        used += width(&piece);
        if used > MAX_CELL {
            out.truncate(cut);
            out.push('…');
            return out;
        }
        out.push_str(&piece);
        if used < MAX_CELL {
            cut = out.len();
        }
    }
    out
}

/// Controlo, separadores de linha do Unicode e marcas bidireccionais (que trocam a ordem do texto).
fn is_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Colunas que um texto ocupa no terminal: 2 para os caracteres largos (CJK, emoji), 0 para as marcas
/// que se combinam com o anterior. Cobre os blocos comuns, e não a tabela East Asian Width inteira.
fn width(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            0x0300..=0x036F | 0x200B..=0x200D | 0x20D0..=0x20FF | 0xFE00..=0xFE0F => 0,
            0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Cell {
        Cell::Str(x.into())
    }

    fn table(cols: Vec<(&str, Vec<Cell>)>) -> String {
        frame(&Frame::from_cols(cols.into_iter().map(|(n, c)| (n.to_string(), c)).collect()).unwrap())
    }

    #[test]
    fn tipos_alinhamento_nulos_e_dimensoes() {
        let t = table(vec![
            ("loja", vec![s("A"), s("Benfica")]),
            ("qtd", vec![Cell::Int(3), Cell::Null]),
            ("preco", vec![Cell::Float(1.5), Cell::Float(20.25)]),
            ("ok", vec![Cell::Bool(true), Cell::Null]),
        ]);
        assert_eq!(
            t,
            "loja      qtd  preco  ok\n\
             string    int  float  bool\n\
             A           3   1.50  true\n\
             Benfica  null  20.25  null\n\
             [2 rows × 4 columns]  nulls: qtd 1, ok 1"
        );
    }

    #[test]
    fn muitas_linhas_mostram_as_pontas() {
        let ids = |n| (0..n).map(Cell::Int).collect::<Vec<_>>();
        assert_eq!(column(&ids(20), None).lines().count(), 22, "20 linhas cabem todas");
        let t = column(&ids(21), None);
        let linhas: Vec<&str> = t.lines().map(str::trim).collect();
        assert_eq!(linhas, ["int", "0", "1", "2", "3", "4", "…", "16", "17", "18", "19", "20", "[21 values]"]);
    }

    #[test]
    fn colunas_a_mais_sao_nomeadas_no_rodape() {
        let nomes: Vec<String> = (0..40).map(|i| format!("coluna_{i:02}")).collect();
        let t = table(nomes.iter().map(|n| (n.as_str(), vec![Cell::Int(1)])).collect());
        assert!(t.lines().take(3).all(|l| width(l) <= MAX_WIDTH && l.ends_with('…')), "{t}");
        let mostradas = t.lines().next().unwrap().matches("coluna_").count();
        let rodape = t.lines().last().unwrap();
        assert!(rodape.contains(&format!("not shown: coluna_{mostradas:02}, ")), "{t}");
        assert!(rodape.ends_with(&format!("+{} more", 40 - mostradas - MAX_NAMES)), "{t}");
    }

    #[test]
    fn floats_arredondam_so_no_ecra() {
        let f = |x| Cell::Float(x);
        let t = column(&[f(0.1 + 0.2), f(1.0 / 3.0), f(2.0), f(f64::NAN)], None);
        assert_eq!(t, "   float\n0.300000\n0.333333\n2.000000\n     NaN\n[4 values]");
        assert_eq!(column(&[f(1.5e-7), f(1e300), f(0.0)], None), " float\n1.5e-7\n 1e300\n   0.0\n[3 values]");
    }

    #[test]
    fn texto_nao_parte_a_tabela() {
        let t = column(&[s("a\nb"), s("\u{1b}[31m"), s("日本"), s(&"x".repeat(50)), s(&"y".repeat(32))], None);
        let l: Vec<&str> = t.lines().collect();
        assert_eq!(l[1], "a\\nb");
        assert_eq!(l[2], "\\u{1b}[31m");
        assert_eq!(l[4], format!("{}…", "x".repeat(31)));
        assert_eq!(l[5], "y".repeat(32));
        assert_eq!(width("日本"), 4);
        assert_eq!(width("e\u{301}"), 1);
    }

    #[test]
    fn vazios() {
        assert_eq!(frame(&Frame::empty()), "[0 rows × 0 columns]");
        assert_eq!(table(vec![("a", vec![])]), "a\nnull\n[0 rows × 1 column]");
        assert_eq!(column(&[Cell::Null], Some(ColDtype::Float)), "float\n null\n[1 value]  nulls: 1");
    }
}
