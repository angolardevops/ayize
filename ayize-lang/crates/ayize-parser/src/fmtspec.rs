//! A especificação de formato de `"${x:>8.3f}"` (AEP-0048, §1).
//!
//! A mini-linguagem é a do Python e do `format!` do Rust, para quem já a conhece a ler sem
//! surpresas. Vive no parser porque um `FormatSpec` inválido é erro de análise; a mesma
//! função formata no interpretador, no `check` (que só pergunta se o tipo serve) e no
//! executável nativo (pela ponte da stdlib), para os três darem o mesmo texto.
//!
//! Onde o Python adivinha, aqui há erro: `.2f` numa string, `d` num `float` (não trunca),
//! um sinal numa string, `.2` num `float` sem tipo (no Python é o `g`, que poucos esperam).

/// O alinhamento dentro da largura.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// O sinal dos números.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    /// `-` (por omissão): só os negativos.
    Minus,
    /// `+`: sempre.
    Plus,
    /// ` `: espaço nos positivos.
    Space,
}

/// `[[fill]align][sign][#][0][width][,][.precision][type]`.
#[derive(Debug, Clone, PartialEq)]
pub struct FormatSpec {
    /// O texto como foi escrito, para o `fmt` o reimprimir e as mensagens o citarem.
    pub raw: String,
    pub fill: Option<char>,
    pub align: Option<Align>,
    pub sign: Sign,
    pub alt: bool,
    pub zero: bool,
    pub width: Option<usize>,
    pub grouping: bool,
    pub precision: Option<usize>,
    /// `d f e % x X o b s ?`, ou nenhum.
    pub ty: Option<char>,
}

/// O que se formata, já sem o `Value` de quem chama.
pub enum Arg<'a> {
    Int(i128),
    Float(f64),
    Str(&'a str),
    /// Qualquer outro valor: o texto do `print`, e o da depuração (`?`).
    Other { display: String, debug: String, kind: &'static str },
}

/// O tipo de um valor para [`FormatSpec::accepts`]: o `check` sabe-o antes de correr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int,
    Float,
    Str,
    Other,
}

const TYPES: &str = "dfe%xXobs?";
/// Mais do que isto não é uma largura, é um engano (e uma string de gigabytes).
const MAX_WIDTH: usize = 10_000;

/// Lê uma especificação. O erro diz em que caracter (contado a partir de 0) e porquê.
pub fn parse(raw: &str) -> Result<FormatSpec, (usize, String)> {
    let cs: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let mut spec = FormatSpec {
        raw: raw.to_string(),
        fill: None,
        align: None,
        sign: Sign::Minus,
        alt: false,
        zero: false,
        width: None,
        grouping: false,
        precision: None,
        ty: None,
    };
    let align_of = |c: char| match c {
        '<' => Some(Align::Left),
        '>' => Some(Align::Right),
        '^' => Some(Align::Center),
        _ => None,
    };
    if let (Some(&f), Some(a)) = (cs.first(), cs.get(1).and_then(|&c| align_of(c))) {
        spec.fill = Some(f);
        spec.align = Some(a);
        i = 2;
    } else if let Some(a) = cs.first().and_then(|&c| align_of(c)) {
        spec.align = Some(a);
        i = 1;
    }
    match cs.get(i) {
        Some('+') => (spec.sign, i) = (Sign::Plus, i + 1),
        Some('-') => i += 1,
        Some(' ') => (spec.sign, i) = (Sign::Space, i + 1),
        _ => {}
    }
    if cs.get(i) == Some(&'#') {
        spec.alt = true;
        i += 1;
    }
    if cs.get(i) == Some(&'0') {
        spec.zero = true;
        i += 1;
    }
    let number = |i: &mut usize| -> Result<Option<usize>, (usize, String)> {
        let start = *i;
        while cs.get(*i).is_some_and(char::is_ascii_digit) {
            *i += 1;
        }
        if *i == start {
            return Ok(None);
        }
        let text: String = cs[start..*i].iter().collect();
        match text.parse::<usize>() {
            Ok(n) if n <= MAX_WIDTH => Ok(Some(n)),
            _ => Err((start, format!("`{text}` is too large (at most {MAX_WIDTH})"))),
        }
    };
    spec.width = number(&mut i)?;
    if cs.get(i) == Some(&',') {
        spec.grouping = true;
        i += 1;
    }
    if cs.get(i) == Some(&'.') {
        i += 1;
        match number(&mut i)? {
            Some(p) => spec.precision = Some(p),
            None => return Err((i, "expected the precision, a number, after `.`".into())),
        }
    }
    if let Some(&c) = cs.get(i) {
        if TYPES.contains(c) {
            spec.ty = Some(c);
            i += 1;
        }
    }
    if let Some(&c) = cs.get(i) {
        let why = if c.is_ascii_alphabetic() {
            format!("unknown format type `{c}` (the types are d f e % x X o b s ?)")
        } else {
            format!("unexpected `{c}`; the form is [[fill]align][sign][#][0][width][,][.precision][type]")
        };
        return Err((i, why));
    }
    if spec.ty == Some('?') && (spec.sign != Sign::Minus || spec.alt || spec.grouping || spec.precision.is_some()) {
        return Err((0, "`?` takes only fill, align and width".into()));
    }
    if spec.grouping && matches!(spec.ty, Some('x' | 'X' | 'o' | 'b' | 's')) {
        return Err((0, format!("`,` does not apply to `{}`", spec.ty.unwrap_or('s'))));
    }
    Ok(spec)
}

impl FormatSpec {
    fn numeric_flags(&self) -> bool {
        self.sign != Sign::Minus || self.alt || self.zero || self.grouping
    }

    /// Se esta especificação serve para um valor deste tipo. A mensagem é a do erro.
    pub fn accepts(&self, kind: Kind) -> Result<(), String> {
        let bad = |what: &str| Err(format!("format `{}` does not apply to {what}", self.raw));
        match (kind, self.ty) {
            (_, Some('?')) => Ok(()),
            (Kind::Int, None | Some('d' | 'f' | 'e' | '%' | 'x' | 'X' | 'o' | 'b')) => {
                if self.precision.is_some() && matches!(self.ty, None | Some('d' | 'x' | 'X' | 'o' | 'b')) {
                    return Err(format!(
                        "format `{}`: an int has no precision (use `.{}f` for decimals)",
                        self.raw,
                        self.precision.unwrap_or(0)
                    ));
                }
                if self.alt && matches!(self.ty, None | Some('d')) {
                    return bad("an int in base 10 (`#` is for x, o and b)");
                }
                Ok(())
            }
            (Kind::Float, Some('d' | 'x' | 'X' | 'o' | 'b')) => Err(format!(
                "format `{}` is for ints; a float is not truncated (use `.0f`, or convert with `int(x)`)",
                self.raw
            )),
            (Kind::Float, None) if self.precision.is_some() => Err(format!(
                "format `{}`: a float with a precision needs a type, `.{}f` or `.{}e`",
                self.raw,
                self.precision.unwrap_or(0),
                self.precision.unwrap_or(0)
            )),
            (Kind::Float, None | Some('f' | 'e' | '%')) => {
                if self.alt && self.ty.is_none() {
                    return bad("a float without a type (`#` is for x, o, b, f and e)");
                }
                Ok(())
            }
            (Kind::Str, None | Some('s')) if self.numeric_flags() => {
                bad("a string (sign, `#`, `0` and `,` are for numbers)")
            }
            (Kind::Str, None | Some('s')) => Ok(()),
            (Kind::Str, _) => bad("a string"),
            (Kind::Other, None) if self.numeric_flags() || self.precision.is_some() => {
                bad("this value (only fill, align and width; or `?`)")
            }
            (Kind::Other, None) => Ok(()),
            (Kind::Int, _) => bad("an int"),
            (Kind::Float, _) => bad("a float"),
            (Kind::Other, _) => bad("this value"),
        }
    }

    /// Formata `arg`. Erro se o tipo não servir (o mesmo de [`Self::accepts`]).
    pub fn apply(&self, arg: &Arg) -> Result<String, String> {
        let kind = match arg {
            Arg::Int(_) => Kind::Int,
            Arg::Float(_) => Kind::Float,
            Arg::Str(_) => Kind::Str,
            Arg::Other { .. } => Kind::Other,
        };
        self.accepts(kind).map_err(|e| match arg {
            Arg::Other { kind, .. } => e.replace("this value", &format!("a {kind}")),
            _ => e,
        })?;
        if self.ty == Some('?') {
            let text = match arg {
                Arg::Int(n) => n.to_string(),
                Arg::Float(x) => float_display(*x),
                Arg::Str(s) => quote(s),
                Arg::Other { debug, .. } => debug.clone(),
            };
            return Ok(self.pad("", &text, Align::Left));
        }
        match arg {
            Arg::Str(s) => {
                let s: String = match self.precision {
                    Some(p) => s.chars().take(p).collect(),
                    None => s.to_string(),
                };
                Ok(self.pad("", &s, Align::Left))
            }
            Arg::Other { display, .. } => Ok(self.pad("", display, Align::Left)),
            Arg::Int(n) => match self.ty {
                Some('f' | 'e' | '%') => Ok(self.float(*n as f64)),
                _ => Ok(self.int(*n)),
            },
            Arg::Float(x) => Ok(self.float(*x)),
        }
    }

    fn sign_of(&self, negative: bool) -> &'static str {
        match (negative, self.sign) {
            (true, _) => "-",
            (false, Sign::Plus) => "+",
            (false, Sign::Space) => " ",
            (false, Sign::Minus) => "",
        }
    }

    fn int(&self, n: i128) -> String {
        let m = n.unsigned_abs();
        let (digits, prefix) = match self.ty {
            Some('x') => (format!("{m:x}"), "0x"),
            Some('X') => (format!("{m:X}"), "0X"),
            Some('o') => (format!("{m:o}"), "0o"),
            Some('b') => (format!("{m:b}"), "0b"),
            _ => (m.to_string(), ""),
        };
        let head = format!("{}{}", self.sign_of(n < 0), if self.alt { prefix } else { "" });
        self.number(&head, &digits, "")
    }

    fn float(&self, x: f64) -> String {
        let negative = x.is_sign_negative() && !x.is_nan();
        let a = x.abs();
        let head = self.sign_of(negative);
        if !a.is_finite() {
            let text = if a.is_nan() { "nan" } else { "inf" };
            let tail = if self.ty == Some('%') { "%" } else { "" };
            // sem zeros: "000inf" não é um número (o Python escreve-o, mas não ajuda ninguém)
            return self.pad(head, &format!("{text}{tail}"), Align::Right);
        }
        let p = self.precision.unwrap_or(6);
        let (int_part, rest) = match self.ty {
            Some('f') => split_point(&format!("{a:.p$}")),
            Some('%') => {
                let (i, r) = split_point(&format!("{:.p$}", a * 100.0));
                (i, format!("{r}%"))
            }
            Some('e') => {
                let t = format!("{a:.p$e}");
                let (mant, exp) = t.split_once('e').unwrap_or((&t, "0"));
                let e: i32 = exp.parse().unwrap_or(0);
                let (i, r) = split_point(mant);
                (i, format!("{r}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs()))
            }
            // sem tipo: o texto do `print` (`2.0`, `0.1`), com `,` se pedido
            _ => split_point(&float_display(a)),
        };
        let rest = if self.alt && !rest.starts_with('.') { format!(".{rest}") } else { rest };
        self.number(head, &int_part, &rest)
    }

    /// Junta sinal/prefixo, dígitos (agrupados) e o resto, com os zeros do `0` entre o sinal e
    /// os dígitos, ou o preenchimento normal.
    fn number(&self, head: &str, digits: &str, rest: &str) -> String {
        let group = |d: &str| if self.grouping { group3(d) } else { d.to_string() };
        if self.zero && self.align.is_none() {
            let target = self.width.unwrap_or(0).saturating_sub(head.chars().count() + rest.chars().count());
            let mut d = digits.to_string();
            while group(&d).chars().count() < target {
                d.insert(0, '0');
            }
            return format!("{head}{}{rest}", group(&d));
        }
        self.pad(head, &format!("{}{rest}", group(digits)), Align::Right)
    }

    fn pad(&self, head: &str, body: &str, default: Align) -> String {
        let len = head.chars().count() + body.chars().count();
        let w = self.width.unwrap_or(0);
        if len >= w {
            return format!("{head}{body}");
        }
        let fill = self.fill.unwrap_or(if self.zero { '0' } else { ' ' });
        let n = w - len;
        let (l, r) = match self.align.unwrap_or(default) {
            Align::Left => (0, n),
            Align::Right => (n, 0),
            Align::Center => (n / 2, n - n / 2),
        };
        let rep = |k: usize| std::iter::repeat_n(fill, k).collect::<String>();
        format!("{}{head}{body}{}", rep(l), rep(r))
    }
}

/// O texto de um `float` no `print`: `2.0`, `0.1`, `1e300` como o Rust o escreve.
pub fn float_display(x: f64) -> String {
    if x.is_finite() && x.fract() == 0.0 {
        format!("{x:.1}")
    } else {
        x.to_string()
    }
}

/// Uma string entre aspas, com os escapes da Ayize.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '$' => out.push_str("\\$"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn split_point(t: &str) -> (String, String) {
    match t.find(['.', 'e', 'i', 'N']) {
        Some(k) => (t[..k].to_string(), t[k..].to_string()),
        None => (t.to_string(), String::new()),
    }
}

/// `1234567` → `1,234,567`.
fn group3(d: &str) -> String {
    let cs: Vec<char> = d.chars().collect();
    let mut out = String::new();
    for (k, c) in cs.iter().enumerate() {
        if k > 0 && (cs.len() - k).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(spec: &str, a: Arg) -> String {
        parse(spec).and_then(|s| s.apply(&a).map_err(|e| (0, e))).unwrap_or_else(|e| format!("ERR {e:?}"))
    }

    #[test]
    fn como_o_python() {
        assert_eq!(f(">8.3f", Arg::Float(1.23456)), "   1.235");
        assert_eq!(f(",", Arg::Int(1234567)), "1,234,567");
        assert_eq!(f("#x", Arg::Int(255)), "0xff");
        assert_eq!(f("^7", Arg::Str("ab")), "  ab   ");
        assert_eq!(f("08.2f", Arg::Float(-3.5)), "-0003.50");
        assert_eq!(f("010,", Arg::Int(1234)), "00,001,234");
        assert_eq!(f(".2e", Arg::Float(1234.5)), "1.23e+03");
        assert_eq!(f(".1%", Arg::Float(0.256)), "25.6%");
        assert_eq!(f("?", Arg::Str("a\"b")), "\"a\\\"b\"");
    }

    #[test]
    fn erros() {
        assert!(parse(".").is_err());
        assert!(parse("q").is_err());
        assert!(parse("5.2fz").is_err());
        assert!(f(".2f", Arg::Str("x")).starts_with("ERR"));
        assert!(f("d", Arg::Float(1.5)).starts_with("ERR"));
        assert!(f("+", Arg::Str("x")).starts_with("ERR"));
    }
}
