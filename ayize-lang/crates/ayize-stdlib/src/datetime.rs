//! Instantes do calendário em UTC (AEP-0049, §1): ler, escrever, separar em campos e truncar.
//!
//! Um instante é um `i64` de nanossegundos desde 1970, o mesmo no valor solto (`Timestamp`) e nas
//! células de uma coluna `datetime`. Vai de 1677 a 2262; fora disso é um erro, e não uma volta ao
//! princípio. Uma data que não existe (30 de Fevereiro) também é um erro, nunca o dia seguinte.

use crate::codes::{err, Code};
use crate::time::{civil, try_timestamp};

/// Um instante em UTC, em nanossegundos desde 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub i64);

const SEC: i64 = 1_000_000_000;
const DAY: i64 = 86_400 * SEC;

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];
/// Pela ordem do `time.civil`: 0 é domingo.
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// O nome por que se pede o formato por omissão.
pub const RFC3339: &str = "rfc3339";

/// Um formato já lido: um erro no padrão aparece uma vez, e não em cada linha.
#[derive(Clone, Debug, PartialEq)]
pub enum Layout {
    /// `2024-01-05`, `2024-01-05 10:30` ou `2024-01-05T10:30:00.5+01:00`. Escreve-se sempre completo.
    Rfc3339,
    /// `%s`: segundos desde 1970.
    Unix,
    Strftime(Vec<Item>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Lit(char),
    Field(char),
}

const DIRECTIVES: &str = "YymdHIMSfpbBaAz";

impl Layout {
    pub fn new(s: &str) -> Result<Layout, String> {
        if s == RFC3339 {
            return Ok(Layout::Rfc3339);
        }
        if s == "%s" {
            return Ok(Layout::Unix);
        }
        let bad = |why: String| {
            err(Code::E0534, format!("invalid date format `{s}`: {why}\n  hint: use \"rfc3339\", \"%s\", or a pattern like \"%d/%m/%Y %H:%M\""))
        };
        let mut items = Vec::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            items.push(match c {
                '%' => match it.next() {
                    Some('%') => Item::Lit('%'),
                    Some(d) if DIRECTIVES.contains(d) => Item::Field(d),
                    Some('s') => return Err(bad("`%s` has to be the whole format".into())),
                    Some(d) => return Err(bad(format!("unknown directive `%{d}`"))),
                    None => return Err(bad("it ends in `%`".into())),
                },
                c => Item::Lit(c),
            });
        }
        if !items.iter().any(|i| matches!(i, Item::Field(_))) {
            return Err(bad("it has no directive".into()));
        }
        Ok(Layout::Strftime(items))
    }

    /// O instante que `s` diz. Sem fuso, é UTC. O erro só diz a razão: o texto e a linha são de quem chama.
    pub fn parse(&self, s: &str) -> Result<i64, String> {
        let mut p = Reader { s: s.trim() };
        let d = match self {
            Layout::Rfc3339 => p.rfc3339()?,
            Layout::Unix => {
                return s.trim().parse::<i64>().ok().and_then(|n| n.checked_mul(SEC)).ok_or_else(|| "expected whole seconds since 1970".into())
            }
            Layout::Strftime(items) => p.strftime(items)?,
        };
        if !p.s.is_empty() {
            return Err(format!("unexpected `{}` at the end", p.s));
        }
        d.nanos()
    }

    pub fn format(&self, t: i64) -> String {
        let (y, mo, d, h, mi, s, wd) = civil(t.div_euclid(SEC));
        let ns = t.rem_euclid(SEC);
        let items = match self {
            Layout::Rfc3339 => return format!("{y:04}-{mo:02}-{d:02}T{}Z", clock(t)),
            Layout::Unix => return t.div_euclid(SEC).to_string(),
            Layout::Strftime(items) => items,
        };
        let (month, day) = (MONTHS[mo as usize - 1], DAYS[wd as usize]);
        let mut out = String::new();
        for i in items {
            match i {
                Item::Lit(c) => out.push(*c),
                Item::Field(f) => out.push_str(&match f {
                    'Y' => format!("{y:04}"),
                    'y' => format!("{:02}", y.rem_euclid(100)),
                    'm' => format!("{mo:02}"),
                    'd' => format!("{d:02}"),
                    'H' => format!("{h:02}"),
                    'I' => format!("{:02}", (h + 11) % 12 + 1),
                    'M' => format!("{mi:02}"),
                    'S' => format!("{s:02}"),
                    // Seis casas, como no Python; nove quando há nanossegundos que se perdiam.
                    'f' if ns % 1000 == 0 => format!("{:06}", ns / 1000),
                    'f' => format!("{ns:09}"),
                    'p' => if h < 12 { "AM" } else { "PM" }.into(),
                    'b' => month[..3].into(),
                    'B' => month.into(),
                    'a' => day[..3].into(),
                    'A' => day.into(),
                    _ => "+0000".into(), // `z`: um instante é sempre UTC
                }),
            }
        }
        out
    }
}

/// `10:30:00`, com 3, 6 ou 9 casas se houver fracção.
fn clock(t: i64) -> String {
    let s = t.rem_euclid(DAY);
    let (secs, ns) = (s / SEC, s % SEC);
    let mut out = format!("{:02}:{:02}:{:02}", secs / 3600, secs % 3600 / 60, secs % 60);
    if ns != 0 {
        let digits = format!("{ns:09}");
        let cut = if ns % 1_000_000 == 0 { 3 } else if ns % 1000 == 0 { 6 } else { 9 };
        out.push('.');
        out.push_str(&digits[..cut]);
    }
    out
}

pub fn rfc3339(t: i64) -> String {
    Layout::Rfc3339.format(t)
}

/// Meia-noite: uma data sem hora.
pub fn is_date(t: i64) -> bool {
    t % DAY == 0
}

/// Para uma tabela: `2024-01-05`, ou `2024-01-05 10:30:00`.
pub fn short(t: i64, date_only: bool) -> String {
    let (y, m, d, ..) = civil(t.div_euclid(SEC));
    if date_only { format!("{y:04}-{m:02}-{d:02}") } else { format!("{y:04}-{m:02}-{d:02} {}", clock(t)) }
}

/// Dias desde 1970 → instante; `None` fora do alcance.
pub fn from_days(d: i64) -> Option<i64> {
    d.checked_mul(DAY)
}

/// Os campos lidos de um texto.
struct Parts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    nanos: i64,
    /// Segundos a leste de UTC.
    offset: i64,
}

impl Parts {
    fn date(year: i64, month: i64, day: i64) -> Parts {
        Parts { year, month, day, hour: 0, minute: 0, second: 0, nanos: 0, offset: 0 }
    }

    fn nanos(&self) -> Result<i64, String> {
        let secs = try_timestamp(self.year, self.month, self.day, self.hour, self.minute, self.second)
            .map_err(|e| e.trim_start_matches("time.timestamp: ").to_string())?;
        // Em 128 bits: o primeiro segundo do alcance só cabe em 64 depois de somar a fracção.
        let t = (secs - self.offset) as i128 * SEC as i128 + self.nanos as i128;
        i64::try_from(t).map_err(|_| format!("year {} is outside 1677-2262", self.year))
    }
}

struct Reader<'a> {
    s: &'a str,
}

impl Reader<'_> {
    /// Entre `min` e `max` algarismos.
    fn digits(&mut self, min: usize, max: usize, what: &str) -> Result<i64, String> {
        let n = self.s.bytes().take(max).take_while(u8::is_ascii_digit).count();
        if n < min {
            return Err(self.expected(what));
        }
        let (d, rest) = self.s.split_at(n);
        self.s = rest;
        d.parse().map_err(|_| self.expected(what))
    }

    fn expected(&self, what: &str) -> String {
        match self.s {
            "" => format!("expected {what}, but the text ends"),
            s => format!("expected {what} at `{s}`"),
        }
    }

    fn eat(&mut self, c: char) -> bool {
        let rest = self.s.strip_prefix(c);
        self.s = rest.unwrap_or(self.s);
        rest.is_some()
    }

    fn lit(&mut self, c: char) -> Result<(), String> {
        if self.eat(c) { Ok(()) } else { Err(self.expected(&format!("`{c}`"))) }
    }

    /// A fracção de um segundo. Mais de nove casas não cabem num instante, e cortá-las mudava o valor.
    fn fraction(&mut self) -> Result<i64, String> {
        let before = self.s.len();
        let n = self.digits(1, 9, "a fraction of a second")?;
        if self.s.starts_with(|c: char| c.is_ascii_digit()) {
            return Err("more than 9 digits in the fraction of a second".into());
        }
        Ok(n * 10i64.pow(9 - (before - self.s.len()) as u32))
    }

    /// `Z`, `+01`, `+0100` ou `+01:00`, em segundos.
    fn offset(&mut self) -> Result<i64, String> {
        if self.eat('Z') || self.eat('z') {
            return Ok(0);
        }
        let sign = if self.eat('-') { -1 } else { 1 };
        if sign == 1 && !self.eat('+') {
            return Err(self.expected("a zone, like `Z` or `+01:00`"));
        }
        let h = self.digits(2, 2, "the hours of the zone")?;
        let m = if self.eat(':') || !self.s.is_empty() { self.digits(2, 2, "the minutes of the zone")? } else { 0 };
        if h > 23 || m > 59 {
            return Err("the zone is out of range".into());
        }
        Ok(sign * (h * 3600 + m * 60))
    }

    fn rfc3339(&mut self) -> Result<Parts, String> {
        let year = self.digits(4, 4, "a 4-digit year")?;
        self.lit('-')?;
        let month = self.digits(2, 2, "a 2-digit month")?;
        self.lit('-')?;
        let mut p = Parts::date(year, month, self.digits(2, 2, "a 2-digit day")?);
        if !(self.eat('T') || self.eat('t') || self.eat(' ')) {
            return Ok(p);
        }
        p.hour = self.digits(2, 2, "a 2-digit hour")?;
        self.lit(':')?;
        p.minute = self.digits(2, 2, "2-digit minutes")?;
        if self.eat(':') {
            p.second = self.digits(2, 2, "2-digit seconds")?;
            if self.eat('.') {
                p.nanos = self.fraction()?;
            }
        }
        if !self.s.is_empty() {
            p.offset = self.offset()?;
        }
        Ok(p)
    }

    /// Um dos nomes, inteiro ou com três letras, sem ligar a maiúsculas.
    fn name(&mut self, names: &[&str], what: &str) -> Result<usize, String> {
        let starts = |n: &str| self.s.get(..n.len()).is_some_and(|p| p.eq_ignore_ascii_case(n));
        let found = names.iter().enumerate().find_map(|(i, n)| [*n, &n[..3]].into_iter().find(|n| starts(n)).map(|n| (i, n.len())));
        let (i, len) = found.ok_or_else(|| self.expected(what))?;
        self.s = &self.s[len..];
        Ok(i)
    }

    /// `AM` ou `PM`: `true` à tarde.
    fn meridiem(&mut self) -> Result<bool, String> {
        let pm = match self.s.get(..2).map(str::to_ascii_uppercase).as_deref() {
            Some("AM") => false,
            Some("PM") => true,
            _ => return Err(self.expected("`AM` or `PM`")),
        };
        self.s = &self.s[2..];
        Ok(pm)
    }

    fn strftime(&mut self, items: &[Item]) -> Result<Parts, String> {
        let mut year = None;
        let (mut p, mut pm, mut weekday, mut twelve) = (Parts::date(0, 1, 1), None, None, false);
        for i in items {
            let f = match i {
                Item::Lit(c) if c.is_whitespace() => {
                    if !self.s.starts_with(char::is_whitespace) {
                        return Err(self.expected("a space"));
                    }
                    self.s = self.s.trim_start();
                    continue;
                }
                Item::Lit(c) => {
                    self.lit(*c)?;
                    continue;
                }
                Item::Field(f) => f,
            };
            match f {
                'Y' => year = Some(self.digits(4, 4, "a 4-digit year")?),
                // O corte do POSIX e do Python: 69 é 1969, 68 é 2068.
                'y' => year = Some(self.digits(2, 2, "a 2-digit year")?).map(|y| if y < 69 { 2000 + y } else { 1900 + y }),
                'm' => p.month = self.digits(1, 2, "a month")?,
                'd' => p.day = self.digits(1, 2, "a day")?,
                'H' => p.hour = self.digits(1, 2, "an hour")?,
                'I' => {
                    p.hour = self.digits(1, 2, "an hour")?;
                    twelve = true;
                    if !(1..=12).contains(&p.hour) {
                        return Err(format!("hour {} is out of range for `%I`", p.hour));
                    }
                }
                'M' => p.minute = self.digits(1, 2, "minutes")?,
                'S' => p.second = self.digits(1, 2, "seconds")?,
                'f' => p.nanos = self.fraction()?,
                'p' => pm = Some(self.meridiem()?),
                'b' | 'B' => p.month = self.name(&MONTHS, "a month name in English")? as i64 + 1,
                'a' | 'A' => weekday = Some(self.name(&DAYS, "a weekday name in English")?),
                _ => p.offset = self.offset()?,
            }
        }
        p.year = year.ok_or("the format has no year (`%Y`)")?;
        if twelve {
            let pm = pm.ok_or("`%I` needs `%p`")?;
            p.hour = p.hour % 12 + if pm { 12 } else { 0 };
        }
        let t = p.nanos()?;
        if let Some(w) = weekday {
            let real = civil(t.div_euclid(SEC) + p.offset).6 as usize;
            if real != w {
                return Err(format!("the date is a {}, not a {}", DAYS[real], DAYS[w]));
            }
        }
        Ok(p)
    }
}

/// Um campo do calendário, em UTC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    /// 0 é domingo, como no `time.civil`.
    Weekday,
}

impl Field {
    pub fn from_name(name: &str) -> Option<Field> {
        Some(match name {
            "year" => Field::Year,
            "month" => Field::Month,
            "day" => Field::Day,
            "hour" => Field::Hour,
            "minute" => Field::Minute,
            "second" => Field::Second,
            "weekday" => Field::Weekday,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Field::Year => "year",
            Field::Month => "month",
            Field::Day => "day",
            Field::Hour => "hour",
            Field::Minute => "minute",
            Field::Second => "second",
            Field::Weekday => "weekday",
        }
    }

    pub fn of(self, t: i64) -> i64 {
        let (y, mo, d, h, mi, s, wd) = civil(t.div_euclid(SEC));
        match self {
            Field::Year => y,
            Field::Month => mo.into(),
            Field::Day => d.into(),
            Field::Hour => h.into(),
            Field::Minute => mi.into(),
            Field::Second => s.into(),
            Field::Weekday => wd.into(),
        }
    }
}

/// Onde começa o período a que um instante pertence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Year,
    Quarter,
    Month,
    /// Da segunda-feira ao domingo (ISO 8601).
    Week,
    Day,
    Hour,
    Minute,
    Second,
}

impl Unit {
    pub fn new(name: &str) -> Result<Unit, String> {
        Ok(match name {
            "year" => Unit::Year,
            "quarter" => Unit::Quarter,
            "month" => Unit::Month,
            "week" => Unit::Week,
            "day" => Unit::Day,
            "hour" => Unit::Hour,
            "minute" => Unit::Minute,
            "second" => Unit::Second,
            _ => {
                return Err(err(
                    Code::E0534,
                    format!("trunc: unknown unit `{name}` (use year/quarter/month/week/day/hour/minute/second)"),
                ))
            }
        })
    }

    /// `None` se o começo do período ficar antes do primeiro instante que se consegue guardar.
    pub fn trunc(self, t: i64) -> Option<i64> {
        let down = |to: i64| t.checked_sub(t.rem_euclid(to));
        let first = |month: u32| crate::time::timestamp(civil(t.div_euclid(SEC)).0, month, 1, 0, 0, 0).checked_mul(SEC);
        let month = civil(t.div_euclid(SEC)).1;
        match self {
            Unit::Year => first(1),
            Unit::Quarter => first((month - 1) / 3 * 3 + 1),
            Unit::Month => first(month),
            // 1970-01-01 foi uma quinta-feira, três dias depois da segunda.
            Unit::Week => t.checked_sub((t.rem_euclid(7 * DAY) + 3 * DAY) % (7 * DAY)),
            Unit::Day => down(DAY),
            Unit::Hour => down(3600 * SEC),
            Unit::Minute => down(60 * SEC),
            Unit::Second => down(SEC),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(s: &str) -> Result<i64, String> {
        Layout::Rfc3339.parse(s)
    }

    /// Lê com `f` e escreve em RFC 3339.
    fn read(f: &str, s: &str) -> Result<String, String> {
        Layout::new(f).unwrap().parse(s).map(rfc3339)
    }

    #[test]
    fn rfc3339_exemplos_da_norma() {
        // Secção 5.8 do RFC 3339.
        for (s, want) in [
            ("1985-04-12T23:20:50.52Z", "1985-04-12T23:20:50.520Z"),
            ("1996-12-19T16:39:57-08:00", "1996-12-20T00:39:57Z"),
            ("1937-01-01T12:00:27.87+00:20", "1937-01-01T11:40:27.870Z"),
            ("2024-01-05", "2024-01-05T00:00:00Z"),
            ("2024-01-05 10:30", "2024-01-05T10:30:00Z"),
            ("2024-01-05 10:30:00+01", "2024-01-05T09:30:00Z"),
            ("1969-12-31T23:59:59.999999999Z", "1969-12-31T23:59:59.999999999Z"),
        ] {
            assert_eq!(iso(s).map(rfc3339).as_deref(), Ok(want), "{s}");
        }
        for s in [
            "2026-02-30", "2023-02-29", "2024-13-01", "2024-1-5", "05/01/2024", "2024-01-05T", "2024-01-05T24:00:00Z",
            "2024-01-05x", "2024-01-05T10:30:00+25:00", "2024-01-05T10:30:00.1234567891Z", "", "2024", "1500-01-01", "é024-01-01",
        ] {
            assert!(iso(s).is_err(), "{s}");
        }
        assert!(iso("2026-02-30").unwrap_err().contains("day 30"));
    }

    #[test]
    fn os_limites_do_alcance() {
        assert_eq!(rfc3339(i64::MIN), "1677-09-21T00:12:43.145224192Z");
        assert_eq!(rfc3339(i64::MAX), "2262-04-11T23:47:16.854775807Z");
        for t in [i64::MIN, i64::MAX, 0, -1] {
            assert_eq!(iso(&rfc3339(t)), Ok(t));
        }
        assert!(iso("2262-04-11T23:47:16.854775808Z").is_err());
        assert_eq!(Unit::Year.trunc(i64::MIN), None);
        assert_eq!(Unit::Day.trunc(i64::MIN), None);
    }

    #[test]
    fn strftime_le_e_escreve() {
        for (f, s, want) in [
            ("%d/%m/%Y", "5/1/2024", "2024-01-05T00:00:00Z"),
            ("%d/%m/%y %H:%M", "05/01/69  7:05", "1969-01-05T07:05:00Z"),
            ("%Y%m%d", "20240105", "2024-01-05T00:00:00Z"),
            ("%Y-%m", "2024-03", "2024-03-01T00:00:00Z"),
            ("%b %d, %Y %I:%M %p", "may 07, 2024 12:15 am", "2024-05-07T00:15:00Z"),
            ("%a, %d %B %Y %H:%M:%S %z", "Fri, 05 January 2024 00:30:00 +0200", "2024-01-04T22:30:00Z"),
            ("%Y-%m-%d %H:%M:%S.%f", "2024-01-05 10:30:00.25", "2024-01-05T10:30:00.250Z"),
            ("%s", "-1", "1969-12-31T23:59:59Z"),
            ("100%% %Y", "100% 2024", "2024-01-01T00:00:00Z"),
        ] {
            assert_eq!(read(f, s).as_deref(), Ok(want), "{f}");
        }
        for (f, s) in [
            ("%d/%m/%Y", "31/02/2024"), ("%d/%m/%Y", "2024-01-05"), ("%d/%m/%Y", "05/01/2024 10:00"), ("%m", "3"),
            ("%Y %I", "2024 3"), ("%Y %I %p", "2024 13 PM"), ("%a %Y-%m-%d", "Mon 2024-01-05"), ("%s", "1.5"), ("%b %Y", "é 2024"),
        ] {
            assert!(read(f, s).is_err(), "{f} {s}");
        }
        for f in ["%Q", "%", "abc", "", "%s %Y"] {
            assert!(Layout::new(f).unwrap_err().contains("E0534"), "{f}");
        }
        let t = iso("2024-01-05T15:04:09.5Z").unwrap();
        let f = Layout::new("%A %a %B %b %y %I%p %f %z %%").unwrap();
        assert_eq!(f.format(t), "Friday Fri January Jan 24 03PM 500000 +0000 %");
    }

    #[test]
    fn truncar_vai_ao_comeco_do_periodo() {
        let at = |u: &str, s: &str| rfc3339(Unit::new(u).unwrap().trunc(iso(s).unwrap()).unwrap());
        for (u, want) in [
            ("year", "2024-01-01T00:00:00Z"),
            ("quarter", "2024-07-01T00:00:00Z"),
            ("month", "2024-08-01T00:00:00Z"),
            ("week", "2024-08-12T00:00:00Z"),
            ("day", "2024-08-18T00:00:00Z"),
            ("hour", "2024-08-18T13:00:00Z"),
            ("minute", "2024-08-18T13:45:00Z"),
            ("second", "2024-08-18T13:45:59Z"),
        ] {
            assert_eq!(at(u, "2024-08-18T13:45:59.9Z"), want, "{u}");
        }
        // Antes de 1970 trunca para trás, e não para zero.
        assert_eq!(at("week", "1969-12-31"), "1969-12-29T00:00:00Z");
        assert_eq!(at("week", "1970-01-05"), "1970-01-05T00:00:00Z");
        assert_eq!(at("hour", "1969-12-31T23:59:59Z"), "1969-12-31T23:00:00Z");
        assert!(Unit::new("mes").unwrap_err().contains("E0534"));
        // 18 de Agosto de 2024 foi um domingo.
        assert_eq!(Field::Weekday.of(iso("2024-08-18").unwrap()), 0);
    }
}
