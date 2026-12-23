//! Tempo: `Duration`, relógio monotónico (`Instant`/`Stopwatch`) e hora UNIX.
//!
//! Pervasivo: timeouts, benchmarks, schedulers, observabilidade. Assenta no
//! `std::time` (monotónico e correto). `Instant` serve só para medir **intervalos**
//! (não tem relação com a hora do calendário); para timestamps usa `unix_secs`.

use std::time::{Duration as StdDuration, Instant as StdInstant, SystemTime, UNIX_EPOCH};

/// Um intervalo de tempo (resolução de nanossegundos).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Duration(StdDuration);

impl Duration {
    pub fn from_secs(s: u64) -> Self {
        Self(StdDuration::from_secs(s))
    }
    pub fn from_millis(ms: u64) -> Self {
        Self(StdDuration::from_millis(ms))
    }
    pub fn from_micros(us: u64) -> Self {
        Self(StdDuration::from_micros(us))
    }
    pub fn from_nanos(ns: u64) -> Self {
        Self(StdDuration::from_nanos(ns))
    }

    /// Total em milissegundos (truncado).
    pub fn millis(&self) -> u128 {
        self.0.as_millis()
    }
    pub fn micros(&self) -> u128 {
        self.0.as_micros()
    }
    pub fn nanos(&self) -> u128 {
        self.0.as_nanos()
    }
    /// Total em segundos como vírgula flutuante (ex.: `1.5`).
    pub fn secs_f64(&self) -> f64 {
        self.0.as_secs_f64()
    }

    /// Soma de dois intervalos.
    pub fn add(&self, other: Duration) -> Duration {
        Self(self.0 + other.0)
    }
    /// O `std::time::Duration` (para timeouts de sockets e afins).
    pub fn as_std(&self) -> StdDuration {
        self.0
    }
}

/// Um ponto no relógio **monotónico** — só serve para medir intervalos.
#[derive(Debug, Clone, Copy)]
pub struct Instant(StdInstant);

/// O instante atual no relógio monotónico.
pub fn now() -> Instant {
    Instant(StdInstant::now())
}

impl Instant {
    /// Quanto tempo passou desde este instante.
    pub fn elapsed(&self) -> Duration {
        Duration(self.0.elapsed())
    }
    /// O intervalo entre `earlier` e este instante (este deve ser ≥ `earlier`).
    pub fn since(&self, earlier: Instant) -> Duration {
        Duration(self.0.saturating_duration_since(earlier.0))
    }
    /// O `std::time::Instant` (para prazos de sockets e afins).
    pub fn as_std(&self) -> StdInstant {
        self.0
    }
}

/// Um cronómetro: arranca em `start()`, lê-se com `elapsed()`.
#[derive(Debug, Clone, Copy)]
pub struct Stopwatch {
    start: StdInstant,
}

impl Stopwatch {
    pub fn start() -> Self {
        Self { start: StdInstant::now() }
    }
    pub fn elapsed(&self) -> Duration {
        Duration(self.start.elapsed())
    }
}

/// A hora do calendário em segundos desde a época UNIX (1970-01-01 UTC).
pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Milissegundos desde a época UNIX.
pub fn unix_millis() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// Suspende a execução por `secs` segundos (fracionários). `Err` se `secs` for
/// negativo, NaN, infinito ou grande demais para uma `Duration` (antes: pânico em
/// `from_secs_f64`, e negativos eram ignorados em silêncio).
pub fn sleep(secs: f64) -> Result<(), String> {
    let d = sleep_duration(secs)?;
    if !d.is_zero() {
        std::thread::sleep(d);
    }
    Ok(())
}

/// A duração de um `sleep(secs)`, validada (para quem dorme de outra maneira).
pub fn sleep_duration(secs: f64) -> Result<StdDuration, String> {
    StdDuration::try_from_secs_f64(secs)
        .map_err(|_| format!("time.sleep: invalid duration {secs} (must be a finite number of seconds >= 0)"))
}

/// Decompõe um timestamp UNIX (segundos) em componentes de calendário **UTC**:
/// `(ano, mês, dia, hora, minuto, segundo, dia_da_semana)` (dia_da_semana: 0=domingo).
/// Algoritmo de Howard Hinnant (`civil_from_days`), exacto para qualquer data.
pub fn civil(unix: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs_of_day = unix.rem_euclid(86_400);
    let (hour, minute, second) =
        ((secs_of_day / 3600) as u32, ((secs_of_day % 3600) / 60) as u32, (secs_of_day % 60) as u32);
    // dia da semana: 1970-01-01 foi quinta (4). 0=domingo.
    let weekday = (days.rem_euclid(7) + 4).rem_euclid(7) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day, hour, minute, second, weekday)
}

/// Compõe um timestamp UNIX (segundos UTC) a partir de componentes de calendário.
/// Inverso de `civil` (`days_from_civil` de Howard Hinnant).
pub fn timestamp(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let d = day as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64
}

/// `timestamp` validado: `Err` se mês, dia (para esse mês/ano), hora, minuto ou
/// segundo estiverem fora do intervalo, ou se o resultado não couber em i64. Antes
/// `timestamp(2024, -1, 1)` dava o ano 359834188 (o `-1` virava u32 gigante).
pub fn try_timestamp(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Result<i64, String> {
    let bad = |what: &str, v: i64| format!("time.timestamp: {what} {v} is out of range");
    if !(1..=12).contains(&month) {
        return Err(bad("month", month));
    }
    let leap = year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0);
    let mdays = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month as usize - 1];
    if !(1..=mdays).contains(&day) {
        return Err(bad("day", day));
    }
    if !(0..=23).contains(&hour) {
        return Err(bad("hour", hour));
    }
    if !(0..=59).contains(&minute) {
        return Err(bad("minute", minute));
    }
    if !(0..=59).contains(&second) {
        return Err(bad("second", second));
    }
    // ±2.9e11 anos cabe em i64 segundos; acima o cálculo transbordaria.
    if year.unsigned_abs() > 292_000_000_000 {
        return Err(bad("year", year));
    }
    Ok(timestamp(year, month as u32, day as u32, hour as u32, minute as u32, second as u32))
}

/// Formata um timestamp UNIX em ISO-8601 UTC: `YYYY-MM-DDTHH:MM:SSZ`.
pub fn iso8601(unix: i64) -> String {
    let (y, mo, d, h, mi, s, _) = civil(unix);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversoes_de_duration() {
        assert_eq!(Duration::from_secs(2).millis(), 2000);
        assert_eq!(Duration::from_millis(1500).secs_f64(), 1.5);
        assert_eq!(Duration::from_micros(1).nanos(), 1000);
    }

    #[test]
    fn ordem_e_soma() {
        assert!(Duration::from_millis(100) < Duration::from_secs(1));
        let total = Duration::from_millis(300).add(Duration::from_millis(700));
        assert_eq!(total.millis(), 1000);
    }

    #[test]
    fn relogio_monotonico_nao_anda_para_tras() {
        let a = now();
        let b = now();
        // b foi medido depois de a → o intervalo nunca é negativo (monotónico).
        // (saturating_duration_since garante-o mesmo no pior caso.)
        let _ = b.since(a).nanos(); // não entra em pânico; é um u128 válido
    }

    #[test]
    fn stopwatch_mede() {
        let sw = Stopwatch::start();
        let mut acc: u64 = 0;
        for i in 0..10_000 {
            acc = acc.wrapping_add(i);
        }
        assert!(acc > 0);
        let _ = sw.elapsed().nanos(); // mede sem pânico
    }

    #[test]
    fn unix_secs_e_recente() {
        // depois de 2020-01-01 (1_577_836_800) — sanidade do relógio de calendário.
        assert!(unix_secs() > 1_577_836_800);
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn audit_sleep_invalido_e_err() {
        // antes: from_secs_f64 entrava em pânico (E0500) com 1e30/inf/NaN.
        for bad in [1.0e30, f64::INFINITY, f64::NAN, -1.0] {
            assert!(sleep(bad).is_err(), "{bad}");
        }
        assert!(sleep(0.0).is_ok());
        assert!(sleep(0.001).is_ok());
    }

    #[test]
    fn audit_timestamp_validado() {
        assert!(try_timestamp(2024, -1, 1, 0, 0, 0).is_err());
        assert!(try_timestamp(2023, 2, 29, 0, 0, 0).is_err());
        assert!(try_timestamp(2024, 1, 1, 24, 0, 0).is_err());
        assert!(try_timestamp(i64::MAX, 1, 1, 0, 0, 0).is_err());
        assert_eq!(try_timestamp(2024, 2, 29, 0, 0, 0), Ok(timestamp(2024, 2, 29, 0, 0, 0)));
        assert_eq!(try_timestamp(1970, 1, 1, 0, 0, 0), Ok(0));
        let big = try_timestamp(292_000_000_000, 12, 31, 23, 59, 59).unwrap();
        assert_eq!(civil(big).0, 292_000_000_000);
    }
}
