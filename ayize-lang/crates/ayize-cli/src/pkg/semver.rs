//! Semver mínimo (sem dependências): leitura, ordenação e compatibilidade de versões.
//!
//! PORQUÊ não há operadores (`^`, `=`, `latest`): com versões mínimas (MVS, LE-011 e AEP-0067)
//! uma versão no manifesto já quer dizer «esta ou superior compatível». Uma segunda forma de o
//! dizer só acrescentaria casos.

use std::cmp::Ordering;
use std::fmt;

/// Uma versão semântica `MAJOR.MINOR.PATCH[-pre]`. Os metadados de build (`+…`) são ignorados,
/// como o semver manda na ordenação.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// A pré-release, sem o `-` (`rc1`); vazia numa versão estável.
    pub pre: String,
}

/// Classe de compatibilidade: duas versões da mesma classe podem substituir-se (a mais alta serve
/// quem pediu a mais baixa).
pub type Compat = (u64, u64);

impl Version {
    /// Lê `"1.2.3"` ou `"v1.2.3"`. Componentes em falta valem 0 (`"1.2"` → `1.2.0`).
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let s = s.split('+').next().unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((_, "")) => return None,
            Some((core, pre)) => (core, pre),
            None => (s, ""),
        };
        let mut it = core.split('.');
        let major = it.next()?.parse().ok()?;
        let minor = it.next().map_or(Some(0), |x| x.parse().ok())?;
        let patch = it.next().map_or(Some(0), |x| x.parse().ok())?;
        if it.next().is_some() {
            return None;
        }
        Some(Version { major, minor, patch, pre: pre.to_string() })
    }

    /// O mesmo major; em `0.x`, também o mesmo minor.
    pub fn compat(&self) -> Compat {
        if self.major > 0 { (self.major, 0) } else { (0, self.minor) }
    }

    pub fn is_stable(&self) -> bool {
        self.pre.is_empty()
    }
}

/// `1.x` ou `0.2.x`: como se escreve uma classe numa mensagem.
pub fn compat_name(c: Compat) -> String {
    if c.0 > 0 { format!("{}.x", c.0) } else { format!("0.{}.x", c.1) }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if self.pre.is_empty() { Ok(()) } else { write!(f, "-{}", self.pre) }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| cmp_pre(&self.pre, &other.pre))
    }
}

/// Precedência das pré-releases (semver §11): estável > pré-release; identificadores numéricos
/// comparam-se como números e valem menos do que os alfanuméricos; em empate, ganha o mais longo.
fn cmp_pre(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let (mut x, mut y) = (a.split('.'), b.split('.'));
    loop {
        let o = match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) => match (p.parse::<u64>(), q.parse::<u64>()) {
                (Ok(m), Ok(n)) => m.cmp(&n).then_with(|| p.cmp(q)),
                (Ok(_), Err(_)) => Ordering::Less,
                (Err(_), Ok(_)) => Ordering::Greater,
                _ => p.cmp(q),
            },
        };
        if o != Ordering::Equal {
            return o;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("versão inválida: {s}"))
    }

    #[test]
    fn parse_com_e_sem_prefixo_v() {
        assert_eq!(v("1.2.3"), v("v1.2.3"));
        assert_eq!(v("v2").to_string(), "2.0.0");
        assert_eq!(v("1.4").to_string(), "1.4.0");
        assert_eq!(v("1.2.3-rc1+meta").to_string(), "1.2.3-rc1");
        for mau in ["nope", "1.2.3.4", "^1.2.0", "=1.2.0", "latest", "*", "1.2.3-", ""] {
            assert_eq!(Version::parse(mau), None, "{mau}");
        }
    }

    #[test]
    fn ordenacao_com_pre_releases() {
        // a sequência de exemplo do semver §11.
        let s = ["1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2",
                 "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0", "1.1.9", "1.2.0", "2.0.0"];
        for w in s.windows(2) {
            assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
        }
    }

    #[test]
    fn compatibilidade() {
        assert_eq!(v("1.0.0").compat(), v("1.9.3").compat());
        assert_ne!(v("1.0.0").compat(), v("2.0.0").compat());
        assert_eq!(v("0.1.0").compat(), v("0.1.7").compat());
        assert_ne!(v("0.1.0").compat(), v("0.2.0").compat());
        assert_ne!(v("0.1.0").compat(), v("1.1.0").compat());
        assert_eq!(compat_name(v("0.2.1").compat()), "0.2.x");
    }
}
