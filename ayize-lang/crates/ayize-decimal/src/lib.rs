//! O `decimal` da Ayize (AEP-0074): um inteiro até 2^96 - 1 e uma escala de 0 a 28.
//!
//! PORQUÊ um crate: o `check` e o interpretador têm de concordar sobre que literais cabem.
//!
//! PORQUÊ não o `rust_decimal` tal como vem: as operações `checked_*` dele só acusam um resultado grande de
//! mais. Um pequeno de mais arredonda-se sem aviso (`MAX + 0.4` dá `MAX`), e o mesmo faz a leitura de um texto
//! comprido. Aqui o `+`, `-` e `*` fazem-se em inteiros, e o que não cabe é [`Inexact`]. Dele usa-se a
//! representação, a comparação, a escrita e a divisão.

mod digits;

use digits::Digits;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

/// As casas decimais que cabem.
pub const MAX_SCALE: u32 = 28;
/// O maior inteiro que cabe.
pub const MAX: u128 = (1 << 96) - 1;
/// Até onde vão as contas intermédias de uma potência. Com mais algarismos demorava segundos.
const MAX_POW_DIGITS: u64 = 200_000;

#[derive(Clone, Copy)]
pub struct Decimal(rust_decimal::Decimal);

/// O resultado exacto não cabe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inexact;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowError {
    Inexact,
    /// As contas intermédias passavam de [`MAX_POW_DIGITS`].
    TooLong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// Não é um número.
    Syntax,
    /// É um número, mas não cabe sem arredondar.
    Inexact,
}

/// Como se arredonda. Os `Half*` só diferem quando o valor está mesmo a meio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    HalfEven,
    HalfUp,
    HalfDown,
    /// Para longe do zero.
    Up,
    /// Para o zero.
    Down,
    Ceil,
    Floor,
}

impl Mode {
    pub const NAMES: [(&'static str, Mode); 7] = [
        ("half_even", Mode::HalfEven),
        ("half_up", Mode::HalfUp),
        ("half_down", Mode::HalfDown),
        ("up", Mode::Up),
        ("down", Mode::Down),
        ("ceil", Mode::Ceil),
        ("floor", Mode::Floor),
    ];

    pub fn from_name(n: &str) -> Option<Mode> {
        Mode::NAMES.iter().find(|(name, _)| *name == n).map(|(_, m)| *m)
    }

    /// Se `q` passa ao inteiro seguinte (em valor absoluto), sabendo o que se cortou.
    fn bumps(self, q: u128, cut: Cut, negative: bool) -> bool {
        let Cut::Some(half) = cut else { return false };
        match self {
            Mode::HalfEven => half == Ordering::Greater || half == Ordering::Equal && q % 2 == 1,
            Mode::HalfUp => half != Ordering::Less,
            Mode::HalfDown => half == Ordering::Greater,
            Mode::Up => true,
            Mode::Down => false,
            Mode::Ceil => !negative,
            Mode::Floor => negative,
        }
    }
}

/// O que se perdeu ao cortar algarismos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    Nothing,
    /// Alguma coisa: menos, tanto ou mais do que meia unidade.
    Some(Ordering),
}

impl Decimal {
    pub const ZERO: Decimal = Decimal(rust_decimal::Decimal::ZERO);

    /// `m / 10^scale`, se couber. Os zeros à direita só saem se for preciso.
    fn new(negative: bool, mut m: u128, mut scale: u32) -> Result<Decimal, Inexact> {
        if m == 0 {
            scale = scale.min(MAX_SCALE);
        }
        while scale > 0 && (scale > MAX_SCALE || m > MAX) && m.is_multiple_of(10) {
            m /= 10;
            scale -= 1;
        }
        if scale > MAX_SCALE || m > MAX {
            return Err(Inexact);
        }
        // `m` cabe em 96 bits, e não há zero negativo.
        let n = if negative { -(m as i128) } else { m as i128 };
        rust_decimal::Decimal::try_from_i128_with_scale(n, scale).map(Decimal).map_err(|_| Inexact)
    }

    /// O mesmo, com `m` já arredondado para `scale` casas.
    fn rounded(negative: bool, q: Option<u128>, cut: Cut, scale: u32, mode: Mode) -> Result<Decimal, Inexact> {
        let q = q.ok_or(Inexact)?;
        let q = q.checked_add(mode.bumps(q, cut, negative).into()).ok_or(Inexact)?;
        Decimal::new(negative, q, scale)
    }

    fn mantissa(self) -> u128 {
        self.0.mantissa().unsigned_abs()
    }

    fn negative(self) -> bool {
        self.0.mantissa() < 0
    }

    /// Um inteiro qualquer da linguagem: cabe sempre, porque o maior tem 64 bits.
    pub fn from_int(n: i128) -> Result<Decimal, Inexact> {
        Decimal::new(n < 0, n.unsigned_abs(), 0)
    }

    /// `[+-]?algarismos[.algarismos]`, sem mais nada.
    pub fn parse(s: &str) -> Result<Decimal, ParseError> {
        if s.contains(['_', 'e', 'E']) {
            return Err(ParseError::Syntax);
        }
        Decimal::parse_literal(s)
    }

    /// Um literal como está no código: também pode ter `_` e expoente.
    pub fn parse_literal(s: &str) -> Result<Decimal, ParseError> {
        let s = s.replace('_', "");
        let (negative, s) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, &s[..]),
        };
        let (number, exp) = match s.split_once(['e', 'E']) {
            Some((n, e)) => (n, e.parse::<i32>().map_err(|_| ParseError::Syntax)?),
            None => (s, 0),
        };
        let (whole, frac) = number.split_once('.').unwrap_or((number, "0"));
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(whole) || !digits(frac) {
            return Err(ParseError::Syntax);
        }
        let frac = if number.contains('.') { frac } else { "" };
        let all = format!("{whole}{frac}");
        // As casas que há, e as que sobram depois de tirar os zeros que não são precisos.
        let mut scale = frac.len() as i64 - i64::from(exp);
        let mut kept = all.trim_start_matches('0');
        while kept.ends_with('0') && scale > 0 && (scale > MAX_SCALE.into() || kept.len() > 29) {
            kept = &kept[..kept.len() - 1];
            scale -= 1;
        }
        if kept.is_empty() {
            let scale = u32::try_from(scale.clamp(0, MAX_SCALE.into())).unwrap_or(0);
            return Decimal::new(false, 0, scale).map_err(|_| ParseError::Inexact);
        }
        // Um expoente positivo (`1e3`) acrescenta zeros ao inteiro.
        let zeros = usize::try_from(-scale).unwrap_or(0);
        if kept.len().saturating_add(zeros) > 30 {
            return Err(ParseError::Inexact);
        }
        let m: u128 = format!("{kept}{}", "0".repeat(zeros)).parse().map_err(|_| ParseError::Inexact)?;
        let scale = u32::try_from(scale.max(0)).map_err(|_| ParseError::Inexact)?;
        Decimal::new(negative, m, scale).map_err(|_| ParseError::Inexact)
    }

    /// `x` com `dp` casas, a partir do valor exacto do `float`. `None` se não for finito ou não couber.
    pub fn from_float(x: f64, dp: u32) -> Option<Decimal> {
        // O `format!` arredonda o valor binário exacto, a meio para o par.
        x.is_finite().then(|| Decimal::parse(&format!("{x:.*}", dp as usize)).ok())?
    }

    pub fn scale(self) -> u32 {
        self.0.scale()
    }

    pub fn is_zero(self) -> bool {
        self.mantissa() == 0
    }

    /// -1, 0 ou 1.
    pub fn sign(self) -> i64 {
        self.0.mantissa().signum() as i64
    }

    pub fn abs(self) -> Decimal {
        Decimal(self.0.abs())
    }

    #[allow(clippy::should_implement_trait)]
    pub fn neg(self) -> Decimal {
        if self.is_zero() { self } else { Decimal(-self.0) }
    }

    /// O valor sem os zeros à direita: igual para dois decimais iguais.
    pub fn key(self) -> (i128, u32) {
        let (mut m, mut s) = (self.0.mantissa(), self.scale());
        while s > 0 && m % 10 == 0 {
            m /= 10;
            s -= 1;
        }
        (m, s)
    }

    #[allow(clippy::should_implement_trait)] // `a + b` não pode falhar, e isto pode
    pub fn add(self, o: Decimal) -> Result<Decimal, Inexact> {
        let scale = self.scale().max(o.scale());
        let up = |d: Decimal, m: i128| 10i128.checked_pow(scale - d.scale()).and_then(|p| m.checked_mul(p));
        if let (Some(a), Some(b)) = (up(self, self.0.mantissa()), up(o, o.0.mantissa())) {
            // Cada um tem menos de 2^127: a soma cabe sempre em `u128`, sem o sinal.
            return match a.checked_add(b) {
                Some(n) => Decimal::new(n < 0, n.unsigned_abs(), scale),
                None => Err(Inexact),
            };
        }
        // Uma das escalas é grande por causa de zeros à direita: sem eles, ou cabe, ou não cabe mesmo.
        let ((_, s), (_, t)) = (self.key(), o.key());
        if s.max(t) < scale {
            return self.trimmed().add(o.trimmed());
        }
        Err(Inexact)
    }

    fn trimmed(self) -> Decimal {
        let (m, s) = self.key();
        Decimal::new(m < 0, m.unsigned_abs(), s).unwrap_or(self)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, o: Decimal) -> Result<Decimal, Inexact> {
        self.add(o.neg())
    }

    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, o: Decimal) -> Result<Decimal, Inexact> {
        let (negative, scale) = (self.negative() != o.negative(), self.scale() + o.scale());
        if let Some(m) = self.mantissa().checked_mul(o.mantissa()) {
            return Decimal::new(negative, m, scale);
        }
        Decimal::whole(negative, &Digits::from(self.mantissa()).mul(&Digits::from(o.mantissa())), scale)
    }

    /// Exacto se couber; senão, arredondado a meio para o par, com as casas que couberem. O divisor não é zero.
    ///
    /// Um resultado exacto fica com as casas de que precisa, e nunca com menos do que as que `self` tem a mais do
    /// que `o`: `10 / 4` é `2.5`, e `6.00 / 2` é `3.00`. É a regra do `decimal` do Python.
    #[allow(clippy::should_implement_trait)]
    pub fn div(self, o: Decimal) -> Result<Decimal, Inexact> {
        let q = self.0.checked_div(o.0).map(Decimal).ok_or(Inexact)?;
        let (m, needed) = q.key();
        let (mut m, mut scale) = (m.unsigned_abs(), needed);
        while scale < self.scale().saturating_sub(o.scale()) && m <= MAX / 10 {
            (m, scale) = (m * 10, scale + 1);
        }
        Decimal::new(q.negative(), m, scale)
    }

    /// O resto, com o sinal de `self`. O divisor não é zero. Cabe sempre: é menor do que um dos dois.
    #[allow(clippy::should_implement_trait)]
    pub fn rem(self, o: Decimal) -> Result<Decimal, Inexact> {
        let (a, b) = (self.mantissa(), o.mantissa());
        let (sa, sb) = (self.scale(), o.scale());
        let r = if sa >= sb {
            // Um divisor que nem em 128 bits cabe é maior do que `a`.
            10u128.checked_pow(sa - sb).and_then(|p| b.checked_mul(p)).map_or(a, |b| a % b)
        } else {
            (sa..sb).fold(a % b, |r, _| r * 10 % b)
        };
        Decimal::new(self.negative(), r, sa.max(sb))
    }

    /// Com exactamente `dp` casas (com zeros à direita, se couberem).
    pub fn round(self, dp: u32, mode: Mode) -> Result<Decimal, Inexact> {
        let scale = self.scale();
        if scale <= dp {
            let padded = 10u128.checked_pow(dp - scale).and_then(|p| self.mantissa().checked_mul(p));
            return Ok(padded.filter(|m| *m <= MAX).and_then(|m| Decimal::new(self.negative(), m, dp).ok()).unwrap_or(self));
        }
        let (q, cut) = cut(self.mantissa(), scale - dp, false);
        Decimal::rounded(self.negative(), Some(q), cut, dp, mode)
    }

    pub fn trunc(self) -> Decimal {
        self.round(0, Mode::Down).unwrap_or(self)
    }

    /// `self * o`, arredondado uma só vez.
    pub fn mul_round(self, o: Decimal, dp: u32, mode: Mode) -> Result<Decimal, Inexact> {
        let d = Digits::from(self.mantissa()).mul(&Digits::from(o.mantissa()));
        Decimal::cut_digits(self.negative() != o.negative(), &d, self.scale() + o.scale(), dp, mode)
    }

    /// `d / 10^scale`, se couber.
    fn whole(negative: bool, d: &Digits, scale: u32) -> Result<Decimal, Inexact> {
        // Só saem os zeros que têm de sair: 30 algarismos ainda se podem ler, e o `new` trata do resto.
        let extra = d.len().saturating_sub(30).max(scale.saturating_sub(MAX_SCALE) as usize);
        let zeros = d.zeros(extra.min(scale as usize));
        Decimal::new(negative, d.without(zeros).ok_or(Inexact)?, scale - zeros as u32)
    }

    /// `d / 10^scale`, com `dp` casas.
    fn cut_digits(negative: bool, d: &Digits, scale: u32, dp: u32, mode: Mode) -> Result<Decimal, Inexact> {
        // Cortar só zeros não é arredondar: o resultado cabe se couber sem eles.
        let past = scale.saturating_sub(dp) as usize;
        if d.zeros(past) == past {
            return Decimal::whole(negative, d, scale)?.round(dp, mode);
        }
        let (q, cut) = d.cut(scale - dp);
        Decimal::rounded(negative, q, cut, dp, mode)
    }

    /// `self / o`, arredondado uma só vez. O divisor não é zero.
    pub fn div_round(self, o: Decimal, dp: u32, mode: Mode) -> Result<Decimal, Inexact> {
        let b = o.mantissa();
        let (mut q, mut r) = (self.mantissa() / b, self.mantissa() % b);
        let shift = i64::from(dp) + i64::from(o.scale()) - i64::from(self.scale());
        let lost = if shift >= 0 {
            // Divide-se à mão, algarismo a algarismo: `r` tem menos de 97 bits, e `r * 10` cabe.
            for left in (1..=shift).rev() {
                if let (0, Ok(scale)) = (r, u32::try_from(i64::from(dp) - left)) {
                    return Decimal::new(self.negative() != o.negative(), q, scale)?.round(dp, mode);
                }
                r *= 10;
                q = q.checked_mul(10).and_then(|q| q.checked_add(r / b)).ok_or(Inexact)?;
                r %= b;
            }
            if r == 0 { Cut::Nothing } else { Cut::Some((r * 2).cmp(&b)) }
        } else {
            let (cut_q, lost) = cut(q, shift.unsigned_abs() as u32, r != 0);
            q = cut_q;
            lost
        };
        Decimal::rounded(self.negative() != o.negative(), Some(q), lost, dp, mode)
    }

    /// `self^n`, calculado por inteiro e arredondado uma só vez.
    pub fn pow_round(self, n: u32, dp: u32, mode: Mode) -> Result<Decimal, PowError> {
        let (m, scale) = self.key();
        let base = Digits::from(m.unsigned_abs());
        // Zero e um não crescem.
        if m.unsigned_abs() > 1 && u64::from(n) * base.len() as u64 > MAX_POW_DIGITS {
            return Err(PowError::TooLong);
        }
        let mut out = Digits::from(1);
        if m.unsigned_abs() > 1 {
            for bit in (0..u32::BITS - n.leading_zeros()).rev() {
                out = out.mul(&out);
                if n >> bit & 1 == 1 {
                    out = out.mul(&base);
                }
            }
        } else if n > 0 {
            out = base;
        }
        let negative = m < 0 && n % 2 == 1;
        // `scale * n` só é grande quando há algarismos para isso, menos em 0.1^n.
        let scale = scale.checked_mul(n).ok_or(PowError::TooLong)?;
        Decimal::cut_digits(negative, &out, scale, dp, mode).map_err(|_| PowError::Inexact)
    }

    /// O `float` mais próximo.
    pub fn to_float(self) -> f64 {
        // O texto é um número válido, e o `parse` arredonda bem.
        self.to_string().parse().unwrap_or(f64::NAN)
    }

    /// O inteiro, se não tiver parte decimal.
    pub fn to_int(self) -> Option<i128> {
        let (m, s) = self.key();
        (s == 0).then_some(m)
    }
}

/// `m` sem os últimos `k` algarismos. `sticky`: já se tinha perdido alguma coisa abaixo de `m`.
fn cut(m: u128, k: u32, sticky: bool) -> (u128, Cut) {
    let Some(p) = 10u128.checked_pow(k) else {
        // 10^39 é mais do que o dobro de qualquer mantissa: fica abaixo de metade.
        let lost = if m == 0 && !sticky { Cut::Nothing } else { Cut::Some(Ordering::Less) };
        return (0, lost);
    };
    let (q, r) = (m / p, m % p);
    let lost = match r.cmp(&(p - r)) {
        _ if r == 0 && !sticky => Cut::Nothing,
        Ordering::Equal if sticky => Cut::Some(Ordering::Greater),
        o => Cut::Some(o),
    };
    (q, lost)
}

impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        self.0 == o.0
    }
}

impl Eq for Decimal {}

impl Hash for Decimal {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.key().hash(h);
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, o: &Decimal) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Decimal {
    fn cmp(&self, o: &Decimal) -> Ordering {
        self.0.cmp(&o.0)
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests;

/// A mensagem do E0640 de um literal: a mesma no `check` e em runtime.
pub fn literal_too_long(text: &str) -> String {
    format!("the literal {text} does not fit in a decimal without rounding (up to 28 digits)")
}

/// Uma linha do oráculo (`tools/oraculo.py`): `op a b [casas modo]`, com o resultado sem zeros à direita (menos em `divs`).
#[doc(hidden)]
pub fn oracle(line: &str) -> String {
    let f: Vec<&str> = line.split(' ').collect();
    let num = |i: usize| f.get(i).and_then(|s| Decimal::parse(s).ok());
    let dp = f.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mode = f.get(4).and_then(|s| Mode::from_name(s)).unwrap_or(Mode::HalfEven);
    let (Some(a), Some(b)) = (num(1), num(2)) else { return format!("bad line: {line}") };
    let r = match f[0] {
        "add" => a.add(b),
        "sub" => a.sub(b),
        "mul" => a.mul(b),
        "div" => a.div(b),
        "divs" => return a.div(b).map_or("Inexact".into(), |x| x.to_string()),
        "rem" => a.rem(b),
        "cmp" => return format!("{:?}", a.cmp(&b)),
        "round" => a.round(dp, mode),
        "mulr" => a.mul_round(b, dp, mode),
        "divr" => a.div_round(b, dp, mode),
        "pow" => a.pow_round(b.to_int().and_then(|n| n.try_into().ok()).unwrap_or(0), dp, mode).map_err(|_| Inexact),
        op => return format!("bad op: {op}"),
    };
    r.map_or("Inexact".into(), |x| x.trimmed().to_string())
}
