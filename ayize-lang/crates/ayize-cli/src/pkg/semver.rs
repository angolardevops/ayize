//! Semver mínimo (sem dependências) — tipo, ordenação e *matching* de constraints.
//!
//! Cobre o que o ecossistema Ayize precisa: `MAJOR.MINOR.PATCH` (com prefixo `v`
//! opcional nas tags git) e constraints simples (exacta `=X.Y.Z`, caret `^X.Y.Z`,
//! e `latest`/`*`). Determinístico, à imagem do `go.mod` (Go-style): prefere a tag
//! EXACTA; caso contrário, a MAIS ALTA compatível.

use std::cmp::Ordering;
use std::fmt;

/// Uma versão semântica `MAJOR.MINOR.PATCH`. Pre-release/build são ignorados (a
/// parte a seguir a `-` ou `+`) — suficiente para tags git de bibliotecas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Faz o parse de `"1.2.3"` ou `"v1.2.3"` (prefixo `v` tolerado). Componentes
    /// em falta assumem 0 (`"1"` → `1.0.0`, `"1.2"` → `1.2.0`).
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        // descarta pre-release/build (`1.2.3-rc1`, `1.2.3+meta`)
        let core = s.split(['-', '+']).next().unwrap_or(s);
        let mut it = core.split('.');
        let major = it.next()?.parse().ok()?;
        let minor = it.next().map(|x| x.parse().ok()).unwrap_or(Some(0))?;
        let patch = it.next().map(|x| x.parse().ok()).unwrap_or(Some(0))?;
        // não pode sobrar mais componentes
        if it.next().is_some() {
            return None;
        }
        Some(Version { major, minor, patch })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}

/// Uma constraint de versão pedida no manifesto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constraint {
    /// `latest` / `*` — a tag semver mais alta disponível.
    Latest,
    /// `=X.Y.Z` ou `X.Y.Z` (sem operador) — exactamente esta versão.
    Exact(Version),
    /// `^X.Y.Z` — compatível: mesma `MAJOR` e `>=` (Go/cargo-style).
    Caret(Version),
}

impl Constraint {
    /// Faz o parse de uma string de constraint. Aceita `latest`, `*`, `^X.Y.Z`,
    /// `=X.Y.Z` ou `X.Y.Z` (exacta por omissão). Devolve `None` se inválida.
    pub fn parse(s: &str) -> Option<Constraint> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("latest") || s == "*" {
            return Some(Constraint::Latest);
        }
        if let Some(rest) = s.strip_prefix('^') {
            return Version::parse(rest).map(Constraint::Caret);
        }
        if let Some(rest) = s.strip_prefix('=') {
            return Version::parse(rest).map(Constraint::Exact);
        }
        Version::parse(s).map(Constraint::Exact)
    }

    /// `true` se `v` satisfaz a constraint.
    pub fn matches(&self, v: &Version) -> bool {
        match self {
            Constraint::Latest => true,
            Constraint::Exact(want) => v == want,
            Constraint::Caret(base) => v.major == base.major && v >= base,
        }
    }

    /// Escolhe a versão a usar de entre `candidates` (tags git já parseadas):
    /// a MAIS ALTA que satisfaz a constraint. Determinístico. `None` se nenhuma.
    pub fn select<'a>(&self, candidates: &'a [Version]) -> Option<&'a Version> {
        candidates.iter().filter(|v| self.matches(v)).max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_com_e_sem_prefixo_v() {
        assert_eq!(Version::parse("1.2.3"), Some(Version { major: 1, minor: 2, patch: 3 }));
        assert_eq!(Version::parse("v1.2.3"), Some(Version { major: 1, minor: 2, patch: 3 }));
        assert_eq!(Version::parse("v2"), Some(Version { major: 2, minor: 0, patch: 0 }));
        assert_eq!(Version::parse("1.4"), Some(Version { major: 1, minor: 4, patch: 0 }));
        assert_eq!(Version::parse("1.2.3-rc1"), Some(Version { major: 1, minor: 2, patch: 3 }));
        assert_eq!(Version::parse("nope"), None);
        assert_eq!(Version::parse("1.2.3.4"), None);
    }

    #[test]
    fn ordenacao() {
        let mut v = [
            Version::parse("1.0.0").unwrap(),
            Version::parse("1.2.0").unwrap(),
            Version::parse("1.1.9").unwrap(),
            Version::parse("2.0.0").unwrap(),
        ];
        v.sort();
        assert_eq!(v.last().unwrap().to_string(), "2.0.0");
        assert!(Version::parse("1.2.0").unwrap() > Version::parse("1.1.9").unwrap());
    }

    #[test]
    fn constraints_e_seleccao() {
        let cands = vec![
            Version::parse("1.0.0").unwrap(),
            Version::parse("1.2.0").unwrap(),
            Version::parse("1.5.3").unwrap(),
            Version::parse("2.0.0").unwrap(),
        ];
        // exacta
        assert_eq!(
            Constraint::parse("1.2.0").unwrap().select(&cands).map(|v| v.to_string()),
            Some("1.2.0".to_string())
        );
        // caret: mesma major, mais alta
        assert_eq!(
            Constraint::parse("^1.0.0").unwrap().select(&cands).map(|v| v.to_string()),
            Some("1.5.3".to_string())
        );
        // latest: a mais alta de todas
        assert_eq!(
            Constraint::parse("latest").unwrap().select(&cands).map(|v| v.to_string()),
            Some("2.0.0".to_string())
        );
        // exacta inexistente → None
        assert_eq!(Constraint::parse("9.9.9").unwrap().select(&cands), None);
    }
}
