//! Escalas e marcas dos eixos: de valores para píxeis, e os valores redondos que se escrevem.

use crate::datetime;
use crate::time::{civil, timestamp};

const SEC: f64 = 1e9;
const DAY: f64 = 86_400.0 * SEC;

/// Uma escala linear de `[lo, hi]` para `[a, b]` em píxeis.
#[derive(Clone, Copy)]
pub struct Scale {
    pub lo: f64,
    pub hi: f64,
    pub a: f64,
    pub b: f64,
}

impl Scale {
    pub fn at(&self, v: f64) -> f64 {
        // Metade de cada vez: `hi - lo` de dois extremos enormes seria infinito.
        let span = self.hi / 2.0 - self.lo / 2.0;
        self.a + (v / 2.0 - self.lo / 2.0) / span * (self.b - self.a)
    }
}

/// O menor passo redondo (1, 2, 2,5 ou 5 vezes uma potência de dez) que dá até `max` intervalos.
fn nice_step(span: f64, max: usize) -> f64 {
    let raw = span / max as f64;
    let mag = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 2.5, 5.0, 10.0].iter().map(|m| m * mag).find(|s| *s >= raw * (1.0 - 1e-9)).unwrap_or(10.0 * mag)
}

/// Marcas redondas que contêm `[lo, hi]`, e os limites do eixo. Um só valor ganha espaço dos dois lados.
/// `None` se os extremos forem tão afastados que o eixo não se representa.
pub fn ticks(lo: f64, hi: f64, max: usize) -> Option<Vec<f64>> {
    let (mut lo, mut hi) = (lo, hi);
    if hi - lo <= lo.abs().max(hi.abs()) * 1e-12 {
        let pad = if lo == 0.0 { 1.0 } else { lo.abs() * 0.1 };
        (lo, hi) = (lo - pad, hi + pad);
    }
    let step = nice_step(hi - lo, max);
    let (first, last) = ((lo / step + 1e-9).floor(), (hi / step - 1e-9).ceil());
    let n = last - first;
    if !step.is_normal() || !n.is_finite() || n > 4.0 * max as f64 {
        return None;
    }
    let out: Vec<f64> = (0..=n as usize).map(|i| (first + i as f64) * step).collect();
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// As marcas escritas todas com as mesmas casas decimais, e os milhares separados.
pub fn labels(ticks: &[f64]) -> Vec<String> {
    let top = ticks.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let step = ticks.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min);
    if top >= 1e12 || (top > 0.0 && top < 1e-4) {
        return ticks.iter().map(|v| if *v == 0.0 { "0".into() } else { sci(*v) }).collect();
    }
    let decimals = (0..10).find(|d| {
        let k = 10f64.powi(*d) * step;
        (k - k.round()).abs() < 1e-6 * k.max(1.0)
    });
    ticks.iter().map(|v| fixed(*v, decimals.unwrap_or(10) as usize)).collect()
}

fn sci(v: f64) -> String {
    let s = format!("{v:.3e}");
    match s.split_once('e') {
        Some((m, e)) if m.contains('.') => format!("{}e{e}", m.trim_end_matches('0').trim_end_matches('.')),
        _ => s,
    }
}

/// `1234567.5` com uma casa → `1 234 567.5`. Abaixo de 10 000 não separa.
fn fixed(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    let s = if s.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') { s.trim_start_matches('-').into() } else { s };
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') { ("-", r) } else { ("", s.as_str()) };
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    let mut out = String::from(sign);
    for (i, c) in int.chars().enumerate() {
        if int.len() > 4 && i > 0 && (int.len() - i) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// Um valor solto, para uma etiqueta: até seis algarismos significativos, sem zeros a mais.
pub fn value(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-4..1e12).contains(&a) {
        return sci(v);
    }
    let decimals = if a == 0.0 { 0 } else { (5 - a.log10().floor() as i32).clamp(0, 9) as usize };
    let s = fixed(v, decimals);
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

enum Step {
    Nanos(f64),
    Months(i64),
}

/// Marcas de um eixo de datas (nanossegundos desde 1970), em começos de hora, dia, mês ou ano, com o
/// texto de cada uma. As marcas ficam dentro de `[lo, hi]`.
pub fn time_ticks(lo: f64, hi: f64, max: usize) -> Vec<(f64, String)> {
    const MIN: f64 = 60.0 * SEC;
    const HOUR: f64 = 60.0 * MIN;
    let raw = (hi - lo) / max as f64;
    let fixed_steps = [
        SEC, 2.0 * SEC, 5.0 * SEC, 15.0 * SEC, 30.0 * SEC, MIN, 2.0 * MIN, 5.0 * MIN, 15.0 * MIN, 30.0 * MIN, HOUR,
        3.0 * HOUR, 6.0 * HOUR, 12.0 * HOUR, DAY, 2.0 * DAY, 7.0 * DAY, 14.0 * DAY,
    ];
    let step = if raw < SEC {
        Step::Nanos(nice_step(hi - lo, max).max(1.0).round())
    } else if let Some(s) = fixed_steps.iter().find(|s| **s >= raw) {
        Step::Nanos(*s)
    } else {
        let months = raw / (30.44 * DAY);
        let m = [1, 3, 6, 12, 24, 60, 120, 240, 600, 1200].into_iter().find(|m| *m as f64 >= months);
        Step::Months(m.unwrap_or(2400))
    };
    let mut out = Vec::new();
    match step {
        Step::Nanos(s) => {
            // As semanas começam à segunda: 1970-01-05 foi segunda-feira.
            let origin = if s >= 7.0 * DAY { 4.0 * DAY } else { 0.0 };
            let mut k = ((lo - origin) / s).ceil();
            while origin + k * s <= hi && out.len() <= 4 * max {
                let t = origin + k * s;
                let ns = t as i64;
                let day = datetime::short(ns, true);
                let clock = datetime::short(ns, false)[day.len()..].trim_start().to_string();
                out.push((t, if s >= DAY { day } else if s >= MIN { clock[..5].to_string() } else { clock }));
                k += 1.0;
            }
        }
        Step::Months(m) => {
            let (y, mo, ..) = civil((lo / SEC).floor() as i64);
            let mut k = (y * 12 + mo as i64 - 1).div_euclid(m);
            while out.len() <= 4 * max {
                let (y, mo) = ((k * m).div_euclid(12), (k * m).rem_euclid(12) + 1);
                let t = timestamp(y, mo as u32, 1, 0, 0, 0) as f64 * SEC;
                if t > hi {
                    break;
                }
                if t >= lo {
                    out.push((t, if m >= 12 { format!("{y:04}") } else { format!("{y:04}-{mo:02}") }));
                }
                k += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_marcas_sao_redondas_e_contem_os_dados() {
        assert_eq!(ticks(0.0, 97.0, 5), Some(vec![0.0, 20.0, 40.0, 60.0, 80.0, 100.0]));
        assert_eq!(labels(&ticks(0.13, 0.42, 5).unwrap()), ["0.1", "0.2", "0.3", "0.4", "0.5"]);
        assert_eq!(labels(&[0.0, 25_000.0]), ["0", "25\u{a0}000"]);
        assert_eq!(labels(&[-0.5, 0.0, 0.5]), ["-0.5", "0.0", "0.5"]);
        for (lo, hi) in [(5.0, 5.0), (0.0, 0.0), (-3.0, 1e-9), (1e-300, 2e-300), (-1e300, 1e300), (1e15, 1e15 + 1.0)] {
            if let Some(t) = ticks(lo, hi, 5) {
                let slack = (t[1] - t[0]) * 1e-6;
                assert!(t[0] - slack <= lo && t[t.len() - 1] + slack >= hi, "{lo}..{hi}: {t:?}");
            }
        }
    }

    #[test]
    fn valores_soltos_sem_zeros_a_mais() {
        let got: Vec<String> = [0.0, 1.0, 0.1 + 0.2, -2.5, 1234567.0, 1e-9, 3.3333333333].iter().map(|v| value(*v)).collect();
        assert_eq!(got, ["0", "1", "0.3", "-2.5", "1\u{a0}234\u{a0}567", "1e-9", "3.33333"]);
    }

    #[test]
    fn as_datas_caem_no_comeco_do_periodo() {
        let t = |y, m, d, h| timestamp(y, m, d, h, 0, 0) as f64 * SEC;
        let texto = |v: Vec<(f64, String)>| v.into_iter().map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(texto(time_ticks(t(2026, 1, 1, 0), t(2026, 6, 1, 0), 6)), ["2026-01", "2026-02", "2026-03", "2026-04", "2026-05", "2026-06"]);
        assert_eq!(texto(time_ticks(t(2026, 1, 1, 0), t(2026, 1, 1, 12), 6)), ["00:00", "03:00", "06:00", "09:00", "12:00"]);
        assert_eq!(texto(time_ticks(t(2010, 5, 1, 0), t(2026, 1, 1, 0), 6)), ["2015", "2020", "2025"]);
    }
}
