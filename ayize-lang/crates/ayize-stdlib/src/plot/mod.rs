//! Gráficos de um `Frame` (AEP-0076).
//!
//! Cada função valida os dados e produz uma lista de formas já em píxeis, que os formatos de saída só têm
//! de escrever. O que não se desenha é dito no próprio gráfico: um nulo que desaparecesse mudava a leitura
//! sem ninguém dar por isso. Pela mesma razão, valores repetidos são um erro, e não uma soma escondida.

mod scale;
mod svg;

use crate::codes::{err, Code};
use crate::frame::{only_dates, Cell, ColDtype, Frame};
use crate::{datetime, stats};
use scale::Scale;
use std::collections::{HashMap, HashSet};

const WIDTH: f64 = 720.0;
const HEIGHT: f64 = 440.0;
const EDGE: f64 = 16.0;
/// Tamanhos do texto: o título, e tudo o resto.
const TITLE: f64 = 16.0;
const SMALL: f64 = 12.0;
/// As cores que se distinguem umas das outras.
const MAX_SERIES: usize = 8;
const MAX_POINTS: usize = 20_000;
const MAX_BARS: usize = 300;
const MAX_BOXES: usize = 100;
const MAX_CELLS: (usize, usize) = (200, 60);
/// Acima disto, uma linha deixa de ter uma zona sensível ao rato em cada ponto.
const MAX_HOVER: usize = 2_000;
const MAX_AUTO_BINS: usize = 100;
const MAX_BINS: i64 = 1_000;
/// Linhas da tabela da página HTML, e o comprimento máximo de um nome no desenho.
const MAX_TABLE: usize = 1_000;
const MAX_NAME: usize = 24;

/// O que é comum a todos os gráficos.
#[derive(Default, Clone)]
pub struct Options {
    pub title: Option<String>,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    pub x_unit: Option<String>,
    pub y_unit: Option<String>,
}

/// Um gráfico pronto a escrever.
pub struct Plot {
    width: f64,
    height: f64,
    title: String,
    summary: String,
    items: Vec<Item>,
    table: Table,
}

struct Table {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    total: usize,
}

struct Item {
    shape: Shape,
    tip: Option<String>,
}

#[derive(Clone, Copy)]
enum Anchor {
    Start,
    Middle,
    End,
}

/// O papel de uma cor. O formato de saída decide qual é.
#[derive(Clone, Copy)]
enum Ink {
    Clear,
    Surface,
    Text,
    Muted,
    Grid,
    Axis,
    Series(usize),
    /// `t` de 0 a 1, ou de -1 a 1 se `diverging`.
    Heat { t: f64, diverging: bool },
    /// Texto por cima de `Heat { t, .. }`.
    OnHeat(f64),
}

enum Shape {
    Line { from: (f64, f64), to: (f64, f64), ink: Ink, width: f64 },
    Path { points: Vec<(f64, f64)>, ink: Ink },
    Bar { x: f64, y: f64, w: f64, h: f64, up: bool, ink: Ink },
    Rect { x: f64, y: f64, w: f64, h: f64, ink: Ink, stroke: Option<Ink> },
    Mark { x: f64, y: f64, r: f64, kind: usize, ink: Ink, ring: bool },
    Text { x: f64, y: f64, text: String, size: f64, ink: Ink, anchor: Anchor, bold: bool, turned: bool },
}

impl Plot {
    pub fn to_svg(&self) -> String {
        svg::svg(self, false)
    }

    pub fn to_html(&self) -> String {
        svg::html(self)
    }

    /// Numa linha: `Plot[line: vendas by mes, 2 series, 12 points]`.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Grava no formato da extensão do caminho.
    pub fn save(&self, path: &str) -> Result<(), String> {
        let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let text = match ext.as_str() {
            "svg" => self.to_svg(),
            "html" => self.to_html(),
            _ => {
                let got = if ext.is_empty() { "no extension".to_string() } else { format!("`.{ext}`") };
                return Err(err(Code::E0534, format!("Plot.save writes `.svg` or `.html`, got {got} in '{path}'")));
            }
        };
        std::fs::write(path, text).map_err(|e| err(Code::E0536, format!("could not write '{path}': {e}")))
    }
}

// ── Texto ───────────────────────────────────────────────────────────────────────────────────────

/// A largura aproximada de um texto. Não consulta fontes: o mesmo gráfico sai igual em qualquer sistema.
fn text_width(s: &str, size: f64) -> f64 {
    let em: f64 = s
        .chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | ' ' | '\u{a0}' => 0.3,
            'f' | 'r' | 't' | '(' | ')' | '-' | '/' => 0.4,
            'm' | 'w' | 'M' | 'W' | '%' | '@' => 0.92,
            'A'..='Z' => 0.7,
            c if (c as u32) >= 0x1100 => 1.05,
            _ => 0.58,
        })
        .sum();
    em * size
}

/// Parte um texto em linhas que cabem em `room` píxeis, entre palavras sempre que possível.
fn wrap(s: &str, size: f64, room: f64) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in s.split_whitespace() {
        let last = lines.len() - 1;
        let joined = if lines[last].is_empty() { word.to_string() } else { format!("{} {word}", lines[last]) };
        if text_width(&joined, size) <= room {
            lines[last] = joined;
            continue;
        }
        if !lines[last].is_empty() {
            lines.push(String::new());
        }
        // Uma palavra maior do que a linha parte-se onde for preciso.
        for c in word.chars() {
            let last = lines.len() - 1;
            if !lines[last].is_empty() && text_width(&lines[last], size) + text_width(&c.to_string(), size) > room {
                lines.push(String::new());
            }
            let last = lines.len() - 1;
            lines[last].push(c);
        }
    }
    lines
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_NAME {
        return s.to_string();
    }
    s.chars().take(MAX_NAME - 1).chain(['…']).collect()
}

fn cell_text(c: &Cell, dates: bool) -> String {
    match c {
        Cell::Time(t) => datetime::short(*t, dates),
        c => c.display(),
    }
}

/// O nome de um eixo: o que foi pedido ou o da coluna, com a unidade.
fn axis_name(label: &Option<String>, column: &str, unit: &Option<String>) -> String {
    let name = label.as_deref().unwrap_or(column);
    match unit {
        Some(u) if !u.is_empty() => format!("{name} ({u})"),
        _ => name.to_string(),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ── Leitura das colunas ─────────────────────────────────────────────────────────────────────────

/// O que ficou por desenhar.
#[derive(Default)]
struct Skipped {
    nulls: usize,
    odd: usize,
}

impl Skipped {
    /// O valor, se se puder desenhar; senão conta-o.
    fn keep(&mut self, v: Option<f64>) -> Option<f64> {
        match v {
            None => self.nulls += 1,
            Some(v) if !v.is_finite() => self.odd += 1,
            Some(v) => return Some(v),
        }
        None
    }

    fn note(&self) -> Option<String> {
        let nulls = (self.nulls > 0).then(|| plural(self.nulls, "null", "nulls"));
        let odd = (self.odd > 0).then(|| plural(self.odd, "NaN or infinite value", "NaN or infinite values"));
        let parts: Vec<String> = nulls.into_iter().chain(odd).collect();
        (!parts.is_empty()).then(|| format!("not shown: {}", parts.join(", ")))
    }

    fn nothing(&self, what: &str) -> String {
        let why = self.note().map(|n| format!(" ({n})")).unwrap_or_default();
        err(Code::E0534, format!("{what}: there are no values to draw{why}"))
    }
}

/// Uma coluna de números; outro tipo é um erro que diz o que fazer.
fn numbers<'a>(f: &'a Frame, name: &str, what: &str, param: &str) -> Result<(&'a [Cell], ColDtype), String> {
    let i = f.col_idx(name)?;
    match f.dtypes[i] {
        dt @ (ColDtype::Int | ColDtype::Float | ColDtype::Null) => Ok((&f.cols[i], dt)),
        dt => Err(err(
            Code::E0531,
            format!("{what}: `{param}` needs a column of numbers, but `{name}` is {}\n  hint: convert it with `cast(\"float\")`", dt.as_str()),
        )),
    }
}

/// Os valores distintos de uma coluna, pela ordem em que aparecem, e o índice de cada linha neles.
struct Groups {
    names: Vec<String>,
    of: Vec<usize>,
}

fn groups(cells: &[Cell]) -> Groups {
    let dates = only_dates(cells);
    let mut index = HashMap::new();
    let mut names = Vec::new();
    let of = cells
        .iter()
        .map(|c| {
            *index.entry(c.key()).or_insert_with(|| {
                names.push(cell_text(c, dates));
                names.len() - 1
            })
        })
        .collect();
    Groups { names, of }
}

/// As séries de `by:`. Sem ele há uma só, sem nome.
fn series(f: &Frame, by: Option<&str>, what: &str) -> Result<Groups, String> {
    let Some(by) = by else { return Ok(Groups { names: vec![String::new()], of: vec![0; f.nrows()] }) };
    let g = groups(f.column(by)?);
    if g.names.len() > MAX_SERIES {
        return Err(err(
            Code::E0534,
            format!(
                "{what}: `{by}` has {} values, and at most {MAX_SERIES} series can be told apart\n  \
                 hint: keep the ones that matter with `filter`, or group the others under one name",
                g.names.len()
            ),
        ));
    }
    Ok(g)
}

/// A posição horizontal de cada linha: um número, um instante ou uma categoria.
enum Across {
    Numbers { whole: bool },
    Times,
    Names(Vec<String>),
}

fn across(f: &Frame, x: &str) -> Result<(Across, Vec<Option<f64>>), String> {
    let i = f.col_idx(x)?;
    let cells = &f.cols[i];
    Ok(match f.dtypes[i] {
        ColDtype::Str | ColDtype::Bool => {
            let present: Vec<Cell> = cells.iter().filter(|c| **c != Cell::Null).cloned().collect();
            let mut at = groups(&present);
            let mut next = at.of.drain(..);
            let xs = cells.iter().map(|c| if *c == Cell::Null { None } else { next.next().map(|i| i as f64) }).collect();
            drop(next);
            (Across::Names(at.names), xs)
        }
        ColDtype::Time => {
            let xs = cells.iter().map(|c| if let Cell::Time(t) = c { Some(*t as f64) } else { None }).collect();
            (Across::Times, xs)
        }
        dt => (Across::Numbers { whole: dt == ColDtype::Int }, cells.iter().map(Cell::as_f64).collect()),
    })
}

fn extent(vs: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    vs.fold(None, |m, v| match m {
        None => Some((v, v)),
        Some((lo, hi)) => Some((lo.min(v), hi.max(v))),
    })
}

fn ticks(lo: f64, hi: f64, max: usize, whole: bool, what: &str) -> Result<Vec<f64>, String> {
    let all = scale::ticks(lo, hi, max)
        .ok_or_else(|| err(Code::E0534, format!("{what}: the values go from {lo} to {hi}, which one axis cannot show")))?;
    let ints: Vec<f64> = all.iter().copied().filter(|v| v.fract() == 0.0).collect();
    // Os extremos têm de continuar a conter os dados.
    let fits = ints.first().is_some_and(|v| *v <= lo) && ints.last().is_some_and(|v| *v >= hi);
    Ok(if whole && ints.len() > 1 && fits { ints } else { all })
}

// ── A folha ─────────────────────────────────────────────────────────────────────────────────────

/// O desenho a crescer: as margens dependem do texto, e o resto do espaço é dos dados.
struct Sheet {
    items: Vec<Item>,
    height: f64,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
}

/// O que rodeia os dados.
struct Around<'a> {
    opts: &'a Options,
    legend: &'a [String],
    /// A forma da legenda: uma linha, uma barra ou as marcas do `scatter`.
    key: fn(f64, f64, usize) -> Shape,
    x_name: String,
    y_name: String,
    y_ticks: &'a [String],
    /// Nomes sob o eixo, um por faixa; vazio num eixo contínuo.
    bands: &'a [String],
    note: Option<String>,
    right: f64,
    height: f64,
}

impl<'a> Around<'a> {
    fn new(opts: &'a Options, x: &str, y: &str, y_ticks: &'a [String]) -> Around<'a> {
        Around {
            opts,
            legend: &[],
            key: |x, y, i| Shape::Rect { x, y: y - 9.0, w: 10.0, h: 10.0, ink: Ink::Series(i), stroke: None },
            x_name: axis_name(&opts.x_label, x, &opts.x_unit),
            y_name: axis_name(&opts.y_label, y, &opts.y_unit),
            y_ticks,
            bands: &[],
            note: None,
            right: 24.0,
            height: HEIGHT,
        }
    }
}

impl Sheet {
    fn new(a: Around) -> Sheet {
        let widest = |v: &[String]| v.iter().map(|s| text_width(s, SMALL)).fold(0.0, f64::max);
        let mut s = Sheet { items: Vec::new(), height: a.height, left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };
        let mut y = EDGE;
        if let Some(t) = a.opts.title.as_deref().filter(|t| !t.is_empty()) {
            for text in wrap(t, TITLE * 1.06, WIDTH - 2.0 * EDGE) {
                y += 14.0;
                s.put(Shape::Text { x: EDGE, y, text, size: TITLE, ink: Ink::Text, anchor: Anchor::Start, bold: true, turned: false });
                y += 6.0;
            }
            y += 2.0;
        }
        if a.legend.len() > 1 {
            let mut x = EDGE;
            y += 14.0;
            for (i, name) in a.legend.iter().enumerate() {
                let name = clip(name);
                let w = 16.0 + text_width(&name, SMALL) + 16.0;
                if x > EDGE && x + w > WIDTH - EDGE {
                    x = EDGE;
                    y += 18.0;
                }
                s.put((a.key)(x, y, i));
                s.text(x + 16.0, y, name, Ink::Muted, Anchor::Start);
                x += w;
            }
            y += 6.0;
        }
        if !a.y_name.is_empty() {
            y += 14.0;
            s.text(EDGE, y, a.y_name, Ink::Muted, Anchor::Start);
        }
        s.top = y + 14.0;
        // O que está por cima dos dados não lhes tira altura.
        s.height += (s.top - 90.0).max(0.0);
        s.left = EDGE + widest(a.y_ticks) + 8.0;
        s.right = WIDTH - a.right;
        let mut bottom = s.height - 12.0;
        if let Some(n) = a.note {
            s.text(EDGE, bottom, n, Ink::Muted, Anchor::Start);
            bottom -= 20.0;
        }
        if !a.x_name.is_empty() {
            let x = (s.left + s.right) / 2.0;
            s.text(x, bottom, a.x_name, Ink::Muted, Anchor::Middle);
            bottom -= 20.0;
        }
        // Os nomes que não cabem lado a lado ficam inclinados; se nem assim, saltam-se alguns.
        let names: Vec<String> = a.bands.iter().map(|n| clip(n)).collect();
        let band = (s.right - s.left) / names.len().max(1) as f64;
        let turned = widest(&names) + 8.0 > band;
        let drop = if turned { widest(&names) * 0.65 + 14.0 } else { 18.0 };
        s.bottom = bottom - drop;
        let every = if turned { (15.0 / band).ceil().max(1.0) as usize } else { 1 };
        for (i, text) in names.into_iter().enumerate().step_by(every) {
            let x = s.left + band * (i as f64 + 0.5);
            let (anchor, y) = if turned { (Anchor::End, s.bottom + 14.0) } else { (Anchor::Middle, s.bottom + 17.0) };
            s.put(Shape::Text { x: x + if turned { 4.0 } else { 0.0 }, y, text, size: SMALL, ink: Ink::Muted, anchor, bold: false, turned });
        }
        s
    }

    fn put(&mut self, shape: Shape) {
        self.items.push(Item { shape, tip: None });
    }

    fn mark(&mut self, shape: Shape, tip: String) {
        self.items.push(Item { shape, tip: Some(tip) });
    }

    fn text(&mut self, x: f64, y: f64, text: String, ink: Ink, anchor: Anchor) {
        self.put(Shape::Text { x, y, text, size: SMALL, ink, anchor, bold: false, turned: false });
    }

    /// O eixo vertical: uma linha fina e o valor em cada marca.
    fn y_axis(&mut self, ticks: &[f64], labels: &[String]) -> Scale {
        let sc = Scale { lo: ticks[0], hi: ticks[ticks.len() - 1], a: self.bottom, b: self.top };
        for (v, l) in ticks.iter().zip(labels) {
            let y = sc.at(*v);
            self.put(Shape::Line { from: (self.left, y), to: (self.right, y), ink: Ink::Grid, width: 1.0 });
            self.text(self.left - 8.0, y + 4.0, l.clone(), Ink::Muted, Anchor::End);
        }
        sc
    }

    fn baseline(&mut self, y: f64) {
        self.put(Shape::Line { from: (self.left, y), to: (self.right, y), ink: Ink::Axis, width: 1.0 });
    }

    /// As marcas de um eixo horizontal contínuo. As que não cabem ao lado da anterior não se escrevem.
    fn x_axis(&mut self, sc: Scale, ticks: Vec<(f64, String)>) {
        self.baseline(self.bottom);
        let mut free = 0.0;
        for (v, l) in ticks {
            let (x, half) = (sc.at(v), text_width(&l, SMALL) / 2.0);
            self.put(Shape::Line { from: (x, self.bottom), to: (x, self.bottom + 4.0), ink: Ink::Axis, width: 1.0 });
            if x - half >= free && x + half <= WIDTH {
                free = x + half + 8.0;
                self.text(x, self.bottom + 17.0, l, Ink::Muted, Anchor::Middle);
            }
        }
    }

    fn done(self, opts: &Options, summary: String, table: Table) -> Plot {
        let summary = format!("Plot[{summary}]");
        let title = opts.title.clone().unwrap_or_else(|| summary.clone());
        Plot { width: WIDTH, height: self.height, title, summary, items: self.items, table }
    }
}

/// O eixo horizontal de `line` e `scatter`, com `pad` píxeis de folga de cada lado.
fn continuous(s: &mut Sheet, kind: &Across, lo: f64, hi: f64, pad: f64, what: &str) -> Result<Scale, String> {
    let (a, b) = (s.left + pad, s.right - pad);
    match kind {
        Across::Names(names) => {
            let band = (s.right - s.left) / names.len() as f64;
            s.baseline(s.bottom);
            // O nome `i` está ao centro da sua faixa.
            Ok(Scale { lo: 0.0, hi: names.len() as f64, a: s.left + band / 2.0, b: s.right + band / 2.0 })
        }
        Across::Times => {
            let (lo, hi) = if lo == hi { (lo - 43_200e9, hi + 43_200e9) } else { (lo, hi) };
            let sc = Scale { lo, hi, a, b };
            s.x_axis(sc, scale::time_ticks(lo, hi, 7));
            Ok(sc)
        }
        Across::Numbers { whole } => {
            let t = ticks(lo, hi, 8, *whole, what)?;
            let (lo, hi) = if lo == hi { (t[0], t[t.len() - 1]) } else { (lo, hi) };
            let sc = Scale { lo, hi, a, b };
            let slack = (hi - lo) * 1e-9;
            let inside: Vec<f64> = t.into_iter().filter(|v| *v >= lo - slack && *v <= hi + slack).collect();
            let labels = scale::labels(&inside);
            s.x_axis(sc, inside.into_iter().zip(labels).collect());
            Ok(sc)
        }
    }
}

/// O texto de uma marca ao passar o rato: uma linha por coluna.
fn tip(parts: &[(&str, String)]) -> String {
    parts.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n")
}

/// As colunas desenhadas, em texto, para a tabela da página.
fn table_of(f: &Frame, columns: &[&str]) -> Table {
    let mut seen = HashSet::new();
    let cols: Vec<usize> = columns.iter().filter(|c| seen.insert(**c)).filter_map(|c| f.col_idx(c).ok()).collect();
    let dates: Vec<bool> = cols.iter().map(|i| only_dates(&f.cols[*i])).collect();
    let rows = (0..f.nrows().min(MAX_TABLE))
        .map(|r| cols.iter().zip(&dates).map(|(i, d)| cell_text(&f.cols[*i][r], *d)).collect())
        .collect();
    Table { header: cols.iter().map(|i| f.names[*i].clone()).collect(), rows, total: f.nrows() }
}

fn repeated(what: &str, x: &str, at: &str, by: Option<(&str, &str)>, y: &str) -> String {
    let (within, keys) = match by {
        Some((by, s)) => (format!(" for {by} `{s}`"), format!("[\"{x}\", \"{by}\"]")),
        None => (String::new(), format!("\"{x}\"")),
    };
    err(
        Code::E0534,
        format!(
            "{what}: {x} `{at}` appears more than once{within}\n  \
             hint: say how to join the values, as in `df.group_by({keys}, {{\"{y}\": \"sum\"}})`"
        ),
    )
}

// ── Os gráficos ─────────────────────────────────────────────────────────────────────────────────

/// Um ponto de `line` ou `scatter`: a linha da tabela e a posição.
type Point = (usize, f64, Option<f64>);

/// `line` e `scatter`: `x`, `y` e séries, sobre dois eixos.
struct Pairs<'a> {
    f: &'a Frame,
    x: &'a str,
    y: &'a str,
    by: Option<&'a str>,
    kind: Across,
    whole: bool,
    series: Groups,
    points: Vec<Vec<Point>>,
    skipped: Skipped,
}

impl<'a> Pairs<'a> {
    fn read(f: &'a Frame, x: &'a str, y: &'a str, by: Option<&'a str>, what: &str) -> Result<Pairs<'a>, String> {
        let (kind, xs) = across(f, x)?;
        let (ys, dt) = numbers(f, y, what, "y")?;
        let series = series(f, by, what)?;
        let mut skipped = Skipped::default();
        let mut points = vec![Vec::new(); series.names.len()];
        for r in 0..f.nrows() {
            // Uma linha conta uma vez, mesmo sem `x` nem `y`.
            if let Some(x) = skipped.keep(xs[r]) {
                points[series.of[r]].push((r, x, skipped.keep(ys[r].as_f64())));
            }
        }
        Ok(Pairs { f, x, y, by, kind, whole: dt == ColDtype::Int, series, points, skipped })
    }

    fn drawn(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.points.iter().flatten().filter_map(|(_, x, y)| y.map(|y| (*x, y)))
    }

    /// A folha com os dois eixos, e as escalas.
    fn axes(&self, o: &Options, key: fn(f64, f64, usize) -> Shape, pad: f64, what: &str) -> Result<(Sheet, Scale, Scale), String> {
        let Some((lo, hi)) = extent(self.drawn().map(|p| p.1)) else { return Err(self.skipped.nothing(what)) };
        // Um `x` só com nulos em `y` continua no eixo.
        let (x0, x1) = extent(self.points.iter().flatten().map(|p| p.1)).unwrap_or((0.0, 1.0));
        let yt = ticks(lo, hi, 6, self.whole, what)?;
        let yl = scale::labels(&yt);
        let bands: &[String] = if let Across::Names(n) = &self.kind { n } else { &[] };
        let mut s = Sheet::new(Around {
            legend: &self.series.names,
            key,
            bands,
            note: self.skipped.note(),
            ..Around::new(o, self.x, self.y, &yl)
        });
        let sy = s.y_axis(&yt, &yl);
        let sx = continuous(&mut s, &self.kind, x0, x1, pad, what)?;
        Ok((s, sx, sy))
    }

    fn tip(&self, r: usize) -> String {
        let text = |c: &str| self.f.column(c).map_or(String::new(), |v| cell_text(&v[r], matches!(v[r], Cell::Time(t) if datetime::is_date(t))));
        let mut parts: Vec<(&str, String)> = self.by.map(|b| (b, text(b))).into_iter().collect();
        parts.extend([(self.x, text(self.x)), (self.y, text(self.y))]);
        tip(&parts)
    }

    fn done(self, s: Sheet, o: &Options, name: &str) -> Plot {
        let n = self.drawn().count();
        let many = self.by.map(|b| format!(", {} of {b}", plural(self.series.names.len(), "value", "values"))).unwrap_or_default();
        let summary = format!("{name}: {} by {}{many}, {}", self.y, self.x, plural(n, "point", "points"));
        let columns: Vec<&str> = [self.x, self.y].into_iter().chain(self.by).collect();
        s.done(o, summary, table_of(self.f, &columns))
    }
}

/// Uma linha com mais pontos do que píxeis: em cada coluna de píxeis ficam o primeiro, o mínimo, o máximo e
/// o último, que cobrem os mesmos píxeis.
fn thin(points: Vec<(f64, f64)>, width: f64) -> Vec<(f64, f64)> {
    if points.len() as f64 <= 4.0 * width {
        return points;
    }
    let mut out = Vec::new();
    for col in points.chunk_by(|a, b| a.0.floor() == b.0.floor()) {
        let by_y = |a: &usize, b: &usize| col[*a].1.total_cmp(&col[*b].1);
        let lo = (0..col.len()).min_by(by_y).unwrap_or(0);
        let hi = (0..col.len()).max_by(by_y).unwrap_or(0);
        let mut keep = [0, lo, hi, col.len() - 1];
        keep.sort_unstable();
        let mut last = None;
        for i in keep {
            if last != Some(i) {
                out.push(col[i]);
            }
            last = Some(i);
        }
    }
    out
}

/// Uma linha por série, pela ordem de `x`, interrompida onde falta um valor.
pub fn line(f: &Frame, x: &str, y: &str, by: Option<&str>, o: &Options) -> Result<Plot, String> {
    const WHAT: &str = "plot.line";
    let mut p = Pairs::read(f, x, y, by, WHAT)?;
    for (i, pts) in p.points.iter_mut().enumerate() {
        pts.sort_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(w) = pts.windows(2).find(|w| w[0].1 == w[1].1) {
            let c = &f.column(x)?[w[0].0];
            let at = cell_text(c, matches!(c, Cell::Time(t) if datetime::is_date(*t)));
            return Err(repeated(WHAT, x, &at, by.map(|b| (b, p.series.names[i].as_str())), y));
        }
    }
    let key = |x: f64, y: f64, i| Shape::Path { points: vec![(x, y - 4.0), (x + 11.0, y - 4.0)], ink: Ink::Series(i) };
    let (mut s, sx, sy) = p.axes(o, key, 4.0, WHAT)?;
    let width = s.right - s.left;
    for (i, pts) in p.points.iter().enumerate() {
        for run in pts.split(|q| q.2.is_none()) {
            let at: Vec<(f64, f64)> = run.iter().filter_map(|q| q.2.map(|y| (sx.at(q.1), sy.at(y)))).collect();
            match at[..] {
                [] => {}
                // Sozinho entre dois nulos, um ponto não tinha traço nenhum.
                [(x, y)] => s.put(Shape::Mark { x, y, r: 4.0, kind: 0, ink: Ink::Series(i), ring: true }),
                _ => s.put(Shape::Path { points: thin(at, width), ink: Ink::Series(i) }),
            }
        }
    }
    if p.drawn().count() <= MAX_HOVER {
        for (r, x, y) in p.points.iter().flatten().filter_map(|q| q.2.map(|y| (q.0, q.1, y))) {
            s.mark(Shape::Mark { x: sx.at(x), y: sy.at(y), r: 8.0, kind: 0, ink: Ink::Clear, ring: false }, p.tip(r));
        }
    }
    Ok(p.done(s, o, "line"))
}

/// Um ponto por linha da tabela. Cada série tem uma cor e uma forma.
pub fn scatter(f: &Frame, x: &str, y: &str, by: Option<&str>, o: &Options) -> Result<Plot, String> {
    const WHAT: &str = "plot.scatter";
    let p = Pairs::read(f, x, y, by, WHAT)?;
    if matches!(p.kind, Across::Names(_)) {
        return Err(err(
            Code::E0531,
            format!("{WHAT}: `x` needs numbers or dates, but `{x}` is {}\n  hint: `plot.box` compares numbers across names", kind_of(f, x)),
        ));
    }
    let n = p.drawn().count();
    if n > MAX_POINTS {
        return Err(err(
            Code::E0534,
            format!("{WHAT}: {n} points are too many to read (the limit is {MAX_POINTS})\n  hint: draw some of them, as in `df.sample({MAX_POINTS}, 0)`"),
        ));
    }
    let key = |x: f64, y: f64, i| Shape::Mark { x: x + 5.0, y: y - 4.0, r: 4.0, kind: i, ink: Ink::Series(i), ring: false };
    let (mut s, sx, sy) = p.axes(o, key, 12.0, WHAT)?;
    // Com muitos pontos, mais pequenos e sem o anel que os separa.
    let few = n <= 500;
    for (i, pts) in p.points.iter().enumerate() {
        for (r, x, y) in pts.iter().filter_map(|q| q.2.map(|y| (q.0, q.1, y))) {
            let r_px = if few { 4.5 } else { 2.5 };
            s.mark(Shape::Mark { x: sx.at(x), y: sy.at(y), r: r_px, kind: i, ink: Ink::Series(i), ring: few }, p.tip(r));
        }
    }
    Ok(p.done(s, o, "scatter"))
}

fn kind_of(f: &Frame, name: &str) -> &'static str {
    f.dtype_of(name).map_or("null", ColDtype::as_str)
}

/// Uma barra por linha da tabela, a partir do zero.
pub fn bar(f: &Frame, x: &str, y: &str, by: Option<&str>, o: &Options) -> Result<Plot, String> {
    const WHAT: &str = "plot.bar";
    let cats = groups(f.column(x)?);
    let (ys, dt) = numbers(f, y, WHAT, "y")?;
    let sr = series(f, by, WHAT)?;
    let mut seen = HashSet::new();
    if let Some(r) = (0..f.nrows()).find(|r| !seen.insert((cats.of[*r], sr.of[*r]))) {
        let at = &cats.names[cats.of[r]];
        return Err(repeated(WHAT, x, at, by.map(|b| (b, sr.names[sr.of[r]].as_str())), y));
    }
    let (n, k) = (cats.names.len(), sr.names.len());
    if n * k > MAX_BARS {
        return Err(err(
            Code::E0534,
            format!("{WHAT}: {} bars are too many to read (the limit is {MAX_BARS})\n  hint: keep the largest, as in `df.sort(\"{y}\", true).head(20)`", n * k),
        ));
    }
    let mut skipped = Skipped::default();
    let vals: Vec<Option<f64>> = ys.iter().map(|c| skipped.keep(c.as_f64())).collect();
    let Some((lo, hi)) = extent(vals.iter().flatten().copied()) else { return Err(skipped.nothing(WHAT)) };
    let yt = ticks(lo.min(0.0), hi.max(0.0), 6, dt == ColDtype::Int, WHAT)?;
    let yl = scale::labels(&yt);
    let mut s = Sheet::new(Around { legend: &sr.names, bands: &cats.names, note: skipped.note(), ..Around::new(o, x, y, &yl) });
    let sy = s.y_axis(&yt, &yl);
    let band = (s.right - s.left) / n as f64;
    let gap = if band * 0.8 / k as f64 > 5.0 { 2.0 } else { 0.0 };
    let w = ((band * 0.8) / k as f64 - gap).min(24.0);
    let zero = sy.at(0.0);
    for (r, v) in vals.iter().enumerate() {
        let Some(v) = *v else { continue };
        let group = (w + gap) * k as f64 - gap;
        let left = s.left + band * (cats.of[r] as f64 + 0.5) - group / 2.0 + (w + gap) * sr.of[r] as f64;
        let (top, end) = (sy.at(v.max(0.0)), sy.at(v.min(0.0)));
        let mut parts: Vec<(&str, String)> = by.map(|b| (b, sr.names[sr.of[r]].clone())).into_iter().collect();
        parts.extend([(x, cats.names[cats.of[r]].clone()), (y, ys[r].display())]);
        s.mark(Shape::Bar { x: left, y: top, w, h: end - top, up: v >= 0.0, ink: Ink::Series(sr.of[r]) }, tip(&parts));
        let label = scale::value(v);
        if k == 1 && n <= 12 && text_width(&label, SMALL) < band - 4.0 {
            let y = if v >= 0.0 { top - 5.0 } else { end + 14.0 };
            s.text(left + w / 2.0, y, label, Ink::Text, Anchor::Middle);
        }
    }
    s.baseline(zero);
    let bars = plural(vals.iter().flatten().count(), "bar", "bars");
    let many = by.map(|b| format!(", {} of {b}", plural(k, "value", "values"))).unwrap_or_default();
    let columns: Vec<&str> = [x, y].into_iter().chain(by).collect();
    Ok(s.done(o, format!("bar: {y} by {x}{many}, {bars}"), table_of(f, &columns)))
}

/// Os limites de `bins` intervalos iguais, como o `numpy.histogram`; sem `bins`, como o seu `"auto"`.
fn edges(vals: &[f64], whole: bool, bins: Option<usize>) -> Vec<f64> {
    let Some((lo, hi)) = extent(vals.iter().copied()) else { return Vec::new() };
    let n = bins.unwrap_or_else(|| {
        let count = vals.len() as f64;
        let sturges = (hi - lo) / (count.log2() + 1.0);
        let q = |p| stats::quantile(vals, p).unwrap_or(0.0);
        let fd = 2.0 * (q(0.75) - q(0.25)) / count.cbrt();
        let width = if fd > 0.0 { fd.min(sturges) } else { sturges };
        let width = if whole { width.max(1.0) } else { width };
        if hi > lo { (((hi - lo) / width).ceil() as usize).clamp(1, MAX_AUTO_BINS) } else { 1 }
    });
    let (lo, hi) = if lo == hi { (lo - 0.5, hi + 0.5) } else { (lo, hi) };
    let step = (hi - lo) / n as f64;
    (0..n).map(|i| i as f64 * step + lo).chain([hi]).collect()
}

/// Quantos valores caem em cada intervalo `[e[i], e[i+1])`; o último inclui o fim.
fn counts(vals: &[f64], e: &[f64]) -> Vec<usize> {
    let n = e.len() - 1;
    let mut out = vec![0; n];
    for v in vals {
        let i = e.partition_point(|x| x <= v).saturating_sub(1).min(n - 1);
        out[i] += 1;
    }
    out
}

/// Quantos valores há em cada intervalo.
pub fn hist(f: &Frame, x: &str, bins: Option<i64>, o: &Options) -> Result<Plot, String> {
    const WHAT: &str = "plot.hist";
    if let Some(b) = bins.filter(|b| !(1..=MAX_BINS).contains(b)) {
        return Err(err(Code::E0534, format!("{WHAT}: `bins` goes from 1 to {MAX_BINS}, got {b}")));
    }
    let (cells, dt) = numbers(f, x, WHAT, "x")?;
    let mut skipped = Skipped::default();
    let vals: Vec<f64> = cells.iter().filter_map(|c| skipped.keep(c.as_f64())).collect();
    let e = edges(&vals, dt == ColDtype::Int, bins.map(|b| b as usize));
    if e.is_empty() {
        return Err(skipped.nothing(WHAT));
    }
    // Confirma que o eixo se representa antes de contar.
    ticks(e[0], e[e.len() - 1], 8, false, WHAT)?;
    let n = counts(&vals, &e);
    let top = n.iter().copied().max().unwrap_or(0) as f64;
    let yt = ticks(0.0, top, 6, true, WHAT)?;
    let yl = scale::labels(&yt);
    let mut s = Sheet::new(Around { note: skipped.note(), ..Around::new(o, x, "count", &yl) });
    let sy = s.y_axis(&yt, &yl);
    let kind = Across::Numbers { whole: false };
    let sx = continuous(&mut s, &kind, e[0], e[e.len() - 1], 0.0, WHAT)?;
    let mut rows = Vec::new();
    for (i, c) in n.iter().enumerate() {
        let (a, b) = (sx.at(e[i]), sx.at(e[i + 1]));
        let gap = 2f64.min((b - a) * 0.2);
        let range = (scale::value(e[i]), scale::value(e[i + 1]));
        if *c > 0 {
            let (y, w) = (sy.at(*c as f64), b - a - gap);
            let tip = tip(&[(x, format!("{} to {}", range.0, range.1)), ("count", c.to_string())]);
            s.mark(Shape::Bar { x: a + gap / 2.0, y, w, h: s.bottom - y, up: true, ink: Ink::Series(0) }, tip);
        }
        rows.push(vec![range.0, range.1, c.to_string()]);
    }
    s.baseline(s.bottom);
    let total = rows.len();
    let table = Table { header: vec!["from".into(), "to".into(), "count".into()], rows, total };
    Ok(s.done(o, format!("hist: {x}, {} in {}", plural(vals.len(), "value", "values"), plural(total, "bin", "bins")), table))
}

/// Mediana, quartis, bigodes até 1,5 × IQR e os valores de fora, um por categoria de `x`.
pub fn boxes(f: &Frame, y: &str, x: Option<&str>, o: &Options) -> Result<Plot, String> {
    const WHAT: &str = "plot.box";
    let (cells, dt) = numbers(f, y, WHAT, "y")?;
    let cats = match x {
        Some(x) => groups(f.column(x)?),
        None => Groups { names: vec![String::new()], of: vec![0; f.nrows()] },
    };
    if cats.names.len() > MAX_BOXES {
        return Err(err(
            Code::E0534,
            format!("{WHAT}: {} boxes are too many to read (the limit is {MAX_BOXES})\n  hint: keep the ones that matter with `filter`", cats.names.len()),
        ));
    }
    let mut skipped = Skipped::default();
    let mut vals = vec![Vec::new(); cats.names.len()];
    for (c, g) in cells.iter().zip(&cats.of) {
        vals[*g].extend(skipped.keep(c.as_f64()));
    }
    let Some((lo, hi)) = extent(vals.iter().flatten().copied()) else { return Err(skipped.nothing(WHAT)) };
    let yt = ticks(lo, hi, 6, dt == ColDtype::Int, WHAT)?;
    let yl = scale::labels(&yt);
    let bands: &[String] = if x.is_some() { &cats.names } else { &[] };
    let mut s = Sheet::new(Around { bands, note: skipped.note(), ..Around::new(o, x.unwrap_or(""), y, &yl) });
    let sy = s.y_axis(&yt, &yl);
    let band = (s.right - s.left) / cats.names.len() as f64;
    let w = (band * 0.6).min(48.0);
    let mut rows = Vec::new();
    for (i, v) in vals.iter_mut().enumerate() {
        v.sort_by(f64::total_cmp);
        let q = |p| stats::quantile(v, p);
        let (Some(q1), Some(med), Some(q3)) = (q(0.25), q(0.5), q(0.75)) else { continue };
        let reach = 1.5 * (q3 - q1);
        let low = v.iter().copied().find(|a| *a >= q1 - reach).unwrap_or(q1).min(q1);
        let high = v.iter().rev().copied().find(|a| *a <= q3 + reach).unwrap_or(q3).max(q3);
        let cx = s.left + band * (i as f64 + 0.5);
        let name = &cats.names[i];
        let stem = |s: &mut Sheet, from: f64, to: f64| {
            s.put(Shape::Line { from: (cx, sy.at(from)), to: (cx, sy.at(to)), ink: Ink::Muted, width: 1.5 });
            s.put(Shape::Line { from: (cx - w / 4.0, sy.at(to)), to: (cx + w / 4.0, sy.at(to)), ink: Ink::Muted, width: 1.5 });
        };
        stem(&mut s, q1, low);
        stem(&mut s, q3, high);
        let t = scale::value;
        let mut parts: Vec<(&str, String)> = x.map(|x| (x, name.clone())).into_iter().collect();
        parts.extend([("max", t(high)), ("q3", t(q3)), ("median", t(med)), ("q1", t(q1)), ("min", t(low)), ("count", v.len().to_string())]);
        let (top, h) = (sy.at(q3), sy.at(q1) - sy.at(q3));
        s.mark(Shape::Rect { x: cx - w / 2.0, y: top, w, h: h.max(2.0), ink: Ink::Series(0), stroke: None }, tip(&parts));
        if h > 4.0 {
            s.put(Shape::Line { from: (cx - w / 2.0, sy.at(med)), to: (cx + w / 2.0, sy.at(med)), ink: Ink::Surface, width: 2.0 });
        }
        // Dois valores no mesmo píxel são um só ponto no desenho.
        let mut out = 0;
        let mut last = None;
        for a in v.iter().filter(|a| **a < low || **a > high) {
            out += 1;
            let y = (sy.at(*a) * 2.0).round() / 2.0;
            if last != Some(y) {
                let mut parts: Vec<(&str, String)> = x.map(|x| (x, name.clone())).into_iter().collect();
                parts.push(("outlier", t(*a)));
                s.mark(Shape::Mark { x: cx, y, r: 3.0, kind: 0, ink: Ink::Series(0), ring: true }, tip(&parts));
            }
            last = Some(y);
        }
        let mut row: Vec<String> = x.map(|_| name.clone()).into_iter().collect();
        row.extend([v.len().to_string(), t(low), t(q1), t(med), t(q3), t(high), out.to_string()]);
        rows.push(row);
    }
    let mut header: Vec<String> = x.map(str::to_string).into_iter().collect();
    header.extend(["count", "min", "q1", "median", "q3", "max", "outliers"].map(String::from));
    let n = plural(rows.len(), "box", "boxes");
    let of = x.map(|x| format!(" by {x}")).unwrap_or_default();
    let total = rows.len();
    Ok(s.done(o, format!("box: {y}{of}, {n}"), Table { header, rows, total }))
}

/// Uma célula por valor: a primeira coluna dá os nomes das linhas, e as outras as colunas.
pub fn heatmap(f: &Frame, o: &Options) -> Result<Plot, String> {
    const WHAT: &str = "plot.heatmap";
    if f.ncols() < 2 {
        return Err(err(
            Code::E0534,
            format!("{WHAT} needs a column of names and then the columns of numbers, got {}\n  hint: `df.corr()` and `df.pivot(…)` have that shape", plural(f.ncols(), "column", "columns")),
        ));
    }
    let (nr, nc) = (f.nrows(), f.ncols() - 1);
    if nr > MAX_CELLS.0 || nc > MAX_CELLS.1 {
        return Err(err(Code::E0534, format!("{WHAT}: {nr} rows by {nc} columns are too many to read (the limit is {} by {})", MAX_CELLS.0, MAX_CELLS.1)));
    }
    let mut skipped = Skipped::default();
    let mut vals: Vec<Vec<Option<f64>>> = Vec::new();
    for name in &f.names[1..] {
        let (cells, _) = numbers(f, name, WHAT, "each column after the first")?;
        vals.push(cells.iter().map(|c| skipped.keep(c.as_f64())).collect());
    }
    let Some((lo, hi)) = extent(vals.iter().flatten().flatten().copied()) else { return Err(skipped.nothing(WHAT)) };
    let diverging = lo < 0.0 && hi > 0.0;
    let (from, to) = if diverging { (-hi.max(-lo), hi.max(-lo)) } else { (lo, hi) };
    let strength = |v: f64| {
        if diverging { v / to } else if hi > lo { (v / 2.0 - lo / 2.0) / (hi / 2.0 - lo / 2.0) } else { 0.5 }
    };
    let dates = only_dates(&f.cols[0]);
    let names: Vec<String> = f.cols[0].iter().map(|c| clip(&cell_text(c, dates))).collect();
    let height = HEIGHT.max(nr as f64 * 16.0 + 160.0);
    let mut s = Sheet::new(Around { bands: &f.names[1..], note: skipped.note(), right: 84.0, height, ..Around::new(o, "", &f.names[0], &names) });
    let (w, h) = ((s.right - s.left) / nc as f64, (s.bottom - s.top) / nr as f64);
    let gap = if w.min(h) > 10.0 { 2.0 } else { 0.0 };
    for (r, name) in names.iter().enumerate() {
        let y = s.top + h * r as f64;
        s.text(s.left - 8.0, y + h / 2.0 + 4.0, name.clone(), Ink::Muted, Anchor::End);
        for (c, col) in vals.iter().enumerate() {
            let x = s.left + w * c as f64;
            let parts = [(f.names[0].as_str(), cell_text(&f.cols[0][r], dates)), (f.names[c + 1].as_str(), f.cols[c + 1][r].display())];
            let (ink, stroke) = match col[r] {
                Some(v) => (Ink::Heat { t: strength(v), diverging }, None),
                None => (Ink::Surface, Some(Ink::Grid)),
            };
            let half = gap / 2.0;
            s.mark(Shape::Rect { x: x + half, y: y + half, w: w - gap, h: h - gap, ink, stroke }, tip(&parts));
            let Some(v) = col[r] else { continue };
            let label = short_value(v);
            if h >= 16.0 && text_width(&label, SMALL) + 8.0 <= w {
                s.text(x + w / 2.0, y + h / 2.0 + 4.0, label, Ink::OnHeat(strength(v)), Anchor::Middle);
            }
        }
    }
    // A escala das cores, do maior para o menor.
    const STEPS: usize = 32;
    let (x, tall) = (s.right + 14.0, (s.bottom - s.top).min(200.0));
    for i in 0..STEPS {
        let t = 1.0 - i as f64 / (STEPS - 1) as f64;
        let ink = Ink::Heat { t: if diverging { 2.0 * t - 1.0 } else { t }, diverging };
        let step = tall / STEPS as f64;
        s.put(Shape::Rect { x, y: s.top + step * i as f64, w: 10.0, h: step + 0.5, ink, stroke: None });
    }
    s.text(x + 16.0, s.top + 9.0, short_value(to), Ink::Muted, Anchor::Start);
    if diverging {
        s.text(x + 16.0, s.top + tall / 2.0 + 4.0, "0".into(), Ink::Muted, Anchor::Start);
    }
    s.text(x + 16.0, s.top + tall, short_value(from), Ink::Muted, Anchor::Start);
    let columns: Vec<&str> = f.names.iter().map(String::as_str).collect();
    Ok(s.done(o, format!("heatmap: {} × {}", plural(nr, "row", "rows"), plural(nc, "column", "columns")), table_of(f, &columns)))
}

/// Três algarismos significativos, para caber numa célula: o valor inteiro está ao passar o rato e na tabela.
fn short_value(v: f64) -> String {
    if v == 0.0 || v.abs() >= 1000.0 && v.abs() < 1e6 {
        return scale::value(v.round());
    }
    let k = 10f64.powi(2 - v.abs().log10().floor() as i32);
    let r = (v * k).round() / k;
    scale::value(if r.is_finite() { r } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(csv: &str) -> Frame {
        Frame::from_csv_rows(csv.lines().map(|l| l.split(',').map(String::from).collect()).collect()).unwrap()
    }

    fn o() -> Options {
        Options::default()
    }

    fn erro(r: Result<Plot, String>) -> String {
        r.err().expect("tinha de ser um erro")
    }

    /// Os valores de referência são do `numpy.histogram` 2.x.
    #[test]
    fn hist_conta_como_o_numpy() {
        let v = [1.0, 2.0, 2.0, 3.0, 4.0, 7.0, 7.5, 10.0];
        assert_eq!(counts(&v, &edges(&v, false, Some(3))), [4, 1, 3]);
        assert_eq!(edges(&v, false, None).len() - 1, 4);
        let many: Vec<f64> = (0..1000).map(|i| ((i * 7919) % 997) as f64 / 7.0).collect();
        assert_eq!(edges(&many, false, None).len() - 1, 11);
        assert_eq!(edges(&[4.0, 4.0], true, None), [3.5, 4.5]);
        // Um valor em cima de um limite conta no intervalo que começa nele, e o último inclui o fim.
        assert_eq!(counts(&[0.0, 1.0, 2.0], &[0.0, 1.0, 2.0]), [1, 2]);
    }

    #[test]
    fn a_linha_parte_se_nos_nulos_e_o_grafico_diz_quantos() {
        let svg = line(&frame("x,y\n1,1\n2,2\n3,\n4,4\n5,5\n6,\n7,7"), "x", "y", None, &o()).unwrap().to_svg();
        assert_eq!(svg.matches("stroke-linejoin").count(), 2);
        assert!(svg.contains("not shown: 2 nulls"));
        // O ponto sozinho no fim continua visível.
        assert_eq!(svg.matches("r=\"4\"").count(), 1);
    }

    #[test]
    fn repetidos_e_vazios_sao_erros() {
        let f = frame("x,y,g\na,1,p\na,2,q\nb,3,p");
        let e = erro(bar(&f, "x", "y", None, &o()));
        assert!(e.contains("E0534") && e.contains("x `a` appears more than once") && e.contains("group_by(\"x\""), "{e}");
        assert!(bar(&f, "x", "y", Some("g"), &o()).is_ok());
        let e = erro(line(&frame("x,y\n1,\n2,"), "x", "y", None, &o()));
        assert!(e.contains("no values to draw (not shown: 2 nulls)"), "{e}");
        assert!(erro(hist(&Frame::empty(), "x", None, &o())).contains("E0553"));
    }

    #[test]
    fn mais_de_oito_series_e_erro() {
        let rows: String = (0..9).map(|i| format!("\n{i},{i},s{i}")).collect();
        let e = erro(scatter(&frame(&format!("x,y,g{rows}")), "x", "y", Some("g"), &o()));
        assert!(e.contains("9 values, and at most 8 series"), "{e}");
    }

    /// Afinar uma linha não muda os píxeis que ela cobre em cada coluna.
    #[test]
    fn a_linha_afinada_cobre_os_mesmos_pixeis() {
        let pts: Vec<(f64, f64)> = (0..50_000).map(|i| (i as f64 / 100.0, ((i * 7919) % 997) as f64)).collect();
        let few = thin(pts.clone(), 500.0);
        assert!(few.len() <= 2_000);
        let range = |v: &[(f64, f64)], px: f64| extent(v.iter().filter(|p| p.0.floor() == px).map(|p| p.1));
        for px in 0..500 {
            assert_eq!(range(&pts, px as f64), range(&few, px as f64), "coluna {px}");
        }
    }

    #[test]
    fn o_texto_dos_dados_nunca_e_marcacao() {
        let f = frame("x,y\n<script>alert(1)</script>,1\n\"&',2");
        let p = bar(&f, "x", "y", None, &Options { title: Some("</title><b>".into()), ..o() }).unwrap();
        for out in [p.to_svg(), p.to_html()] {
            assert!(!out.contains("<script>alert") && !out.contains("</title><b>"), "{out}");
            assert!(out.contains("&lt;script&gt;alert(1)"));
        }
        assert_eq!(svg::escape("a\u{1}\nb"), "a\u{fffd}&#10;b");
    }

    /// Valores no limite: nenhum pode dar `NaN` ou `inf` numa coordenada.
    #[test]
    fn as_coordenadas_sao_sempre_numeros() {
        for csv in ["x,y\n5,7", "x,y\n0,0\n1,0", "x,y\n1,1e300\n2,-1e300", "x,y\n1,1e-300\n2,2e-300", "x,y\n1,NaN\n2,3", "x,y\n1,inf\n2,3"] {
            let f = frame(csv);
            let all = [
                line(&f, "x", "y", None, &o()),
                bar(&f, "x", "y", None, &o()),
                scatter(&f, "x", "y", None, &o()),
                hist(&f, "y", None, &o()),
                boxes(&f, "y", None, &o()),
                heatmap(&f, &o()),
            ];
            for r in all {
                match r {
                    Ok(p) => {
                        let svg = p.to_svg();
                        let coords = svg.lines().filter(|l| !l.starts_with("<svg") && !l.contains("title>") && !l.starts_with("<text"));
                        assert!(coords.clone().count() > 0);
                        for l in coords {
                            assert!(!l.contains("NaN") && !l.contains("inf"), "{csv:?}: {l}");
                        }
                    }
                    Err(e) => assert!(e.contains("E0534") || e.contains("E0531"), "{csv:?}: {e}"),
                }
            }
        }
    }

    #[test]
    fn o_titulo_comprido_parte_se_e_nao_perde_nada() {
        let t = "palavra ".repeat(40);
        let lines = wrap(&t, TITLE, 600.0);
        assert!(lines.len() > 1 && lines.iter().all(|l| text_width(l, TITLE) <= 600.0));
        assert_eq!(lines.join(" "), t.trim());
        assert_eq!(wrap(&"x".repeat(300), TITLE, 600.0).concat(), "x".repeat(300));
    }
}
