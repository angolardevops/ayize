//! Um [`Plot`] em SVG e numa página HTML.
//!
//! O SVG leva as cores claras escritas, para qualquer programa o abrir. Na página, as mesmas formas usam
//! variáveis de CSS, e o modo escuro só troca os valores.

use super::{Anchor, Ink, Plot, Shape, Table};
use std::fmt::Write as _;

const FONT: &str = "system-ui, -apple-system, 'Segoe UI', 'Noto Sans', sans-serif";
const SERIES: [&str; 8] = ["#257de0", "#f47230", "#00b894", "#f2a600", "#ee7fac", "#008a17", "#6a4ce2", "#ec4647"];
const SERIES_DARK: [&str; 8] = ["#338ced", "#e76624", "#00a888", "#d28e05", "#e24d8b", "#0aac23", "#9887ef", "#eb6263"];

/// Os papéis das cores: variável, claro e escuro.
const ROLES: [(&str, &str, &str); 13] = [
    ("surface", "#ffffff", "#191919"),
    ("text", "#191919", "#efefef"),
    ("muted", "#666666", "#9c9c9c"),
    ("grid", "#e7e7e7", "#303030"),
    ("axis", "#c2c2c2", "#474747"),
    ("low", "#e6f1fe", "#22303f"),
    ("mid", "#efefef", "#383838"),
    ("pos", "#1757ac", "#6aabf1"),
    ("neg", "#b5292b", "#f08c8c"),
    // O texto dentro de uma célula do `heatmap`, dos valores fracos aos fortes.
    ("cell0", "#191919", "#efefef"),
    ("cell1", "#191919", "#0b0b0b"),
    ("cell2", "#ffffff", "#0b0b0b"),
    ("page", "#f9f9f9", "#0b0b0b"),
];

fn role(name: &str) -> &'static str {
    ROLES.iter().find(|r| r.0 == name).map_or("#191919", |r| r.1)
}

/// Mistura de duas cores `#rrggbb`: `t` = 0 dá `a`, 1 dá `b`. É a de `color-mix(in srgb, …)`.
fn mix(a: &str, b: &str, t: f64) -> String {
    let ch = |s: &str, i: usize| i64::from_str_radix(&s[i..i + 2], 16).unwrap_or(0) as f64;
    let m = |i| (ch(a, i) * (1.0 - t) + ch(b, i) * t).round() as u8;
    format!("#{:02x}{:02x}{:02x}", m(1), m(3), m(5))
}

fn color(ink: Ink, page: bool) -> String {
    let var = |name: &str| if page { format!("var(--{name})") } else { role(name).to_string() };
    match ink {
        Ink::Clear => "transparent".into(),
        Ink::Surface => var("surface"),
        Ink::Text => var("text"),
        Ink::Muted => var("muted"),
        Ink::Grid => var("grid"),
        Ink::Axis => var("axis"),
        Ink::Series(i) if page => format!("var(--s{})", i % SERIES.len()),
        Ink::Series(i) => SERIES[i % SERIES.len()].into(),
        Ink::Heat { t, diverging } => {
            let (from, to) = (if diverging { "mid" } else { "low" }, if t < 0.0 { "neg" } else { "pos" });
            let t = t.abs().min(1.0);
            if page {
                format!("color-mix(in srgb, var(--{to}) {}%, var(--{from}))", num(t * 100.0))
            } else {
                mix(role(from), role(to), t)
            }
        }
        Ink::OnHeat(t) => var(if t.abs() < 0.6 { "cell0" } else if t.abs() < 0.7 { "cell1" } else { "cell2" }),
    }
}

/// Um número com até duas casas, sem zeros a mais: o ficheiro fica pequeno e igual em qualquer sistema.
fn num(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// Texto para dentro de um elemento ou de um atributo. Os caracteres de controlo, que o XML não aceita,
/// saem como `�`.
pub(super) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push(' '),
            c if (c as u32) < 0x20 || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// O contorno de uma marca, centrado em `(x, y)`. Cada série de `scatter` tem a sua.
fn mark(x: f64, y: f64, r: f64, kind: usize) -> String {
    let poly = |pts: &[(f64, f64)]| {
        let p: Vec<String> = pts.iter().map(|(dx, dy)| format!("{},{}", num(x + dx * r), num(y + dy * r))).collect();
        format!("<polygon points=\"{}\"", p.join(" "))
    };
    match kind {
        1 => poly(&[(-0.9, -0.9), (0.9, -0.9), (0.9, 0.9), (-0.9, 0.9)]),
        2 => poly(&[(0.0, -1.2), (1.1, 0.8), (-1.1, 0.8)]),
        3 => poly(&[(0.0, -1.3), (1.3, 0.0), (0.0, 1.3), (-1.3, 0.0)]),
        4 => poly(&[(0.0, 1.2), (1.1, -0.8), (-1.1, -0.8)]),
        5 => {
            let (a, b) = (0.4, 1.2);
            poly(&[(-a, -b), (a, -b), (a, -a), (b, -a), (b, a), (a, a), (a, b), (-a, b), (-a, a), (-b, a), (-b, -a), (-a, -a)])
        }
        6 => poly(&[(-0.6, -1.1), (0.6, -1.1), (1.2, 0.0), (0.6, 1.1), (-0.6, 1.1), (-1.2, 0.0)]),
        7 => {
            let star: Vec<(f64, f64)> = [(0.0, -1.4), (0.35, -0.45), (1.33, -0.43), (0.56, 0.18), (0.82, 1.13), (0.0, 0.58)]
                .into_iter()
                .collect();
            let left = star[1..5].iter().rev().map(|(dx, dy)| (-dx, *dy));
            poly(&star.iter().copied().chain(left).collect::<Vec<_>>())
        }
        _ => format!("<circle cx=\"{}\" cy=\"{}\" r=\"{}\"", num(x), num(y), num(r)),
    }
}

/// Um rectângulo com o lado do valor arredondado; `up` diz qual é.
fn bar(x: f64, y: f64, w: f64, h: f64, up: bool) -> String {
    let r = 4f64.min(w / 2.0).min(h);
    let (base, tip, s) = if up { (y + h, y, 1.0) } else { (y, y + h, -1.0) };
    format!(
        "M{} {}V{}Q{} {} {} {}H{}Q{} {} {} {}V{}Z",
        num(x), num(base), num(tip + s * r), num(x), num(tip), num(x + r), num(tip), num(x + w - r), num(x + w), num(tip),
        num(x + w), num(tip + s * r), num(base)
    )
}

fn shape(s: &Shape, page: bool) -> (String, &'static str) {
    let c = |i: &Ink| color(*i, page);
    match s {
        Shape::Line { from, to, ink, width } => (
            format!(
                "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{}\"",
                num(from.0), num(from.1), num(to.0), num(to.1), c(ink), num(*width)
            ),
            "line",
        ),
        Shape::Path { points, ink } => {
            let mut d = String::new();
            for (i, (x, y)) in points.iter().enumerate() {
                let _ = write!(d, "{}{} {}", if i == 0 { 'M' } else { 'L' }, num(*x), num(*y));
            }
            let look = "fill=\"none\" stroke-width=\"2\" stroke-linejoin=\"round\" stroke-linecap=\"round\"";
            (format!("<path d=\"{d}\" {look} stroke=\"{}\"", c(ink)), "path")
        }
        Shape::Bar { x, y, w, h, up, ink } => (format!("<path d=\"{}\" fill=\"{}\"", bar(*x, *y, *w, *h, *up), c(ink)), "path"),
        Shape::Rect { x, y, w, h, ink, stroke } => {
            let border = stroke.map(|s| format!(" stroke=\"{}\"", c(&s))).unwrap_or_default();
            (
                format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\"{border}", num(*x), num(*y), num(*w), num(*h), c(ink)),
                "rect",
            )
        }
        Shape::Mark { x, y, r, kind, ink, ring } => {
            let el = mark(*x, *y, *r, *kind);
            let tag = if el.starts_with("<circle") { "circle" } else { "polygon" };
            let ring = if *ring { format!(" stroke=\"{}\" stroke-width=\"1.5\"", c(&Ink::Surface)) } else { String::new() };
            (format!("{el} fill=\"{}\"{ring}", c(ink)), tag)
        }
        Shape::Text { .. } => (String::new(), "text"),
    }
}

/// O elemento `<svg>`. Com `page`, as cores são variáveis e o valor de cada marca vai em `data-tip`; sem
/// ela, vai num `<title>`, que o browser mostra ao passar o rato.
pub(super) fn svg(p: &Plot, page: bool) -> String {
    let (w, h) = (num(p.width), num(p.height));
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\" role=\"img\" aria-label=\"{}\" font-family=\"{FONT}\">\n",
        escape(&p.summary)
    );
    if !page {
        let _ = writeln!(out, "<rect width=\"{w}\" height=\"{h}\" fill=\"{}\"/>", role("surface"));
    }
    for item in &p.items {
        if let Shape::Text { x, y, text, size, ink, anchor, bold, turned } = &item.shape {
            let anchor = match anchor {
                Anchor::Start => "",
                Anchor::Middle => " text-anchor=\"middle\"",
                Anchor::End => " text-anchor=\"end\"",
            };
            let turn = if *turned { format!(" transform=\"rotate(-40 {} {})\"", num(*x), num(*y)) } else { String::new() };
            let bold = if *bold { " font-weight=\"600\"" } else { "" };
            let _ = writeln!(
                out,
                "<text x=\"{}\" y=\"{}\" font-size=\"{}\" fill=\"{}\"{anchor}{bold}{turn}>{}</text>",
                num(*x), num(*y), num(*size), color(*ink, page), escape(text)
            );
            continue;
        }
        let (el, tag) = shape(&item.shape, page);
        let _ = match &item.tip {
            None => writeln!(out, "{el}/>"),
            Some(t) if page => writeln!(out, "{el} data-tip=\"{}\"/>", escape(t)),
            Some(t) => writeln!(out, "{el}><title>{}</title></{tag}>", escape(t)),
        };
    }
    out.push_str("</svg>\n");
    out
}

fn table(t: &Table) -> String {
    let mut out = String::from("<div class=\"scroll\"><table>\n<tr>");
    for h in &t.header {
        let _ = write!(out, "<th scope=\"col\">{}</th>", escape(h));
    }
    out.push_str("</tr>\n");
    for r in &t.rows {
        out.push_str("<tr>");
        for c in r {
            let _ = write!(out, "<td>{}</td>", escape(c));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table></div>\n");
    if t.total > t.rows.len() {
        let _ = writeln!(out, "<p>first {} of {} rows</p>", t.rows.len(), t.total);
    }
    out
}

const STYLE: &str = "
* { box-sizing: border-box; }
body { margin: 0; padding: 24px 16px; background: var(--page); color: var(--text); font: 14px system-ui, -apple-system, 'Segoe UI', 'Noto Sans', sans-serif; }
main { max-width: 960px; margin: 0 auto; background: var(--surface); padding: 16px; border-radius: 8px; }
svg { display: block; width: 100%; height: auto; }
[data-tip]:hover, [data-tip]:focus { filter: brightness(1.12); outline: none; }
[data-tip]:focus-visible { stroke: var(--text); stroke-width: 2; }
#tip { position: fixed; pointer-events: none; background: var(--text); color: var(--surface); padding: 6px 8px; border-radius: 4px; font-size: 12px; white-space: pre-line; max-width: 320px; overflow-wrap: anywhere; }
summary { cursor: pointer; color: var(--muted); padding: 8px 0; }
.scroll { overflow: auto; max-height: 420px; }
table { border-collapse: collapse; font-variant-numeric: tabular-nums; }
th, td { text-align: left; padding: 4px 16px 4px 0; border-bottom: 1px solid var(--grid); }
p { color: var(--muted); }
";

/// Mostra o `data-tip` ao rato e ao teclado. Com milhares de marcas, só as primeiras entram na ordem do
/// Tab: os dados todos estão na tabela.
const SCRIPT: &str = "
const tip = document.getElementById('tip'), marks = document.querySelectorAll('[data-tip]');
function show(el, x, y) {
  tip.textContent = el.dataset.tip; tip.hidden = false;
  const b = tip.getBoundingClientRect();
  tip.style.left = Math.max(4, Math.min(x + 12, innerWidth - b.width - 4)) + 'px';
  tip.style.top = Math.max(4, y - b.height - 12) + 'px';
}
document.addEventListener('pointermove', e => {
  const el = e.target.closest && e.target.closest('[data-tip]');
  if (el) show(el, e.clientX, e.clientY); else tip.hidden = true;
});
marks.forEach((el, i) => {
  if (i < 200) el.setAttribute('tabindex', '0');
  el.setAttribute('role', 'img'); el.setAttribute('aria-label', el.dataset.tip);
  el.addEventListener('focus', () => { const b = el.getBoundingClientRect(); show(el, b.right, b.top); });
  el.addEventListener('blur', () => { tip.hidden = true; });
});
";

/// Uma página completa, sem nada a carregar da rede.
pub(super) fn html(p: &Plot) -> String {
    let vars = |dark: bool| {
        let roles = ROLES.iter().map(|(n, l, d)| format!("--{n}: {};", if dark { d } else { l }));
        let series = if dark { SERIES_DARK } else { SERIES };
        let series = series.iter().enumerate().map(|(i, c)| format!("--s{i}: {c};")).collect::<Vec<_>>();
        roles.chain(series).collect::<Vec<_>>().join(" ")
    };
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n<style>\n:root {{ color-scheme: light dark; {} }}\n@media (prefers-color-scheme: dark) {{ :root {{ {} }} }}{STYLE}</style>\n</head>\n\
         <body>\n<main>\n{}<details>\n<summary>Data</summary>\n{}</details>\n</main>\n<div id=\"tip\" hidden></div>\n<script>{SCRIPT}</script>\n</body>\n</html>\n",
        escape(&p.title),
        vars(false),
        vars(true),
        svg(p, true),
        table(&p.table),
    )
}
