//! Expressões regulares (sem dependências) — limpeza e validação de texto, o
//! companheiro do `csv` num pipeline de dados. Suporta literais, `.`, `*`, `+`,
//! `?`, classes `[...]` (intervalos e negação `[^...]`), alternância `|`, grupos
//! `()` e âncoras `^`/`$`, com escapes `\`.
//!
//! Decisão de design: a correspondência é feita por **simulação de conjuntos de
//! posições** (estilo NFA de Thompson), não por backtracking. Cada nó transforma
//! um conjunto de posições de início no conjunto de posições de fim alcançáveis;
//! como os conjuntos são deduplicados, não há **backtracking catastrófico**
//! (o `(a+)+$` que paralisa motores ingénuos corre aqui em tempo polinomial).

use std::collections::BTreeSet;
use crate::codes::{err, Code};

/// O nó de um padrão compilado.
#[derive(Debug, Clone)]
enum Node {
    Char(char),
    Any,
    Class { neg: bool, ranges: Vec<(char, char)> },
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Star(Box<Node>),
    Plus(Box<Node>),
    Opt(Box<Node>),
    Start,
    End,
}

/// Um padrão compilado, reutilizável em vários textos.
#[derive(Debug, Clone)]
pub struct Regex {
    root: Node,
}

impl Regex {
    /// Compila um padrão. `Err` (em EN) se a sintaxe for inválida.
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = PatParser { chars: &chars, pos: 0 };
        let root = p.parse_alt()?;
        if p.pos != chars.len() {
            return Err(format!("{}: unexpected '{}' in regex", Code::E0590.as_str(), chars[p.pos]));
        }
        Ok(Regex { root })
    }

    /// `true` se o padrão corresponder a alguma subcadeia de `text` (sem âncoras),
    /// ou à posição ancorada (com `^`/`$`).
    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        (0..=chars.len()).any(|s| {
            let mut starts = BTreeSet::new();
            starts.insert(s);
            !step(&self.root, &chars, &starts).is_empty()
        })
    }

    /// Devolve a primeira correspondência (mais à esquerda, mais longa) como
    /// subcadeia, ou `None`.
    pub fn find<'t>(&self, text: &'t str) -> Option<&'t str> {
        let chars: Vec<char> = text.chars().collect();
        let byte_at = byte_offsets(text, chars.len());
        for s in 0..=chars.len() {
            let mut starts = BTreeSet::new();
            starts.insert(s);
            let ends = step(&self.root, &chars, &starts);
            if let Some(&e) = ends.iter().max() {
                return Some(&text[byte_at[s]..byte_at[e]]);
            }
        }
        None
    }

    /// Substitui todas as correspondências (não sobrepostas, da esquerda para a
    /// direita) por `replacement`. Correspondências vazias avançam um carácter
    /// para garantir terminação.
    pub fn replace_all(&self, text: &str, replacement: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut s = 0;
        while s <= chars.len() {
            let mut starts = BTreeSet::new();
            starts.insert(s);
            let ends = step(&self.root, &chars, &starts);
            match ends.iter().max() {
                // correspondência não-vazia: substitui e salta para o fim.
                Some(&e) if e > s => {
                    out.push_str(replacement);
                    s = e;
                }
                // correspondência vazia (ex.: `x*`): substitui aqui e avança um
                // carácter (como o `re.sub` do Python) para não entrar em loop.
                Some(&e) if e == s => {
                    out.push_str(replacement);
                    if s < chars.len() {
                        out.push(chars[s]);
                    }
                    s += 1;
                }
                // sem correspondência: copia o carácter e avança.
                _ => {
                    if s < chars.len() {
                        out.push(chars[s]);
                    }
                    s += 1;
                }
            }
        }
        out
    }
}

/// Conveniência: compila e testa de uma vez. `Err` se o padrão for inválido.
pub fn is_match(pattern: &str, text: &str) -> Result<bool, String> {
    Ok(Regex::new(pattern)?.is_match(text))
}

// ── Simulação baseada em conjuntos (estilo Thompson) ────────────────────────

/// Mapeia um conjunto de posições de início no conjunto de posições de fim
/// alcançáveis ao consumir `node`. Conjuntos deduplicados ⇒ sem explosão.
fn step(node: &Node, chars: &[char], starts: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    match node {
        Node::Char(c) => {
            for &p in starts {
                if p < chars.len() && chars[p] == *c {
                    out.insert(p + 1);
                }
            }
        }
        Node::Any => {
            for &p in starts {
                if p < chars.len() {
                    out.insert(p + 1);
                }
            }
        }
        Node::Class { neg, ranges } => {
            for &p in starts {
                if p < chars.len() {
                    let inside = ranges.iter().any(|(lo, hi)| chars[p] >= *lo && chars[p] <= *hi);
                    if inside != *neg {
                        out.insert(p + 1);
                    }
                }
            }
        }
        Node::Start => {
            for &p in starts {
                if p == 0 {
                    out.insert(p);
                }
            }
        }
        Node::End => {
            for &p in starts {
                if p == chars.len() {
                    out.insert(p);
                }
            }
        }
        Node::Seq(items) => {
            let mut cur = starts.clone();
            for it in items {
                cur = step(it, chars, &cur);
                if cur.is_empty() {
                    break;
                }
            }
            out = cur;
        }
        Node::Alt(branches) => {
            for b in branches {
                out.extend(step(b, chars, starts));
            }
        }
        Node::Opt(inner) => {
            out.extend(starts.iter().copied());
            out.extend(step(inner, chars, starts));
        }
        Node::Star(inner) => {
            // fecho: aplica `inner` repetidamente até não surgirem novas posições.
            let mut reached = starts.clone();
            let mut frontier = starts.clone();
            loop {
                let next = step(inner, chars, &frontier);
                let fresh: BTreeSet<usize> = next.difference(&reached).copied().collect();
                if fresh.is_empty() {
                    break;
                }
                reached.extend(fresh.iter().copied());
                frontier = fresh;
            }
            out = reached;
        }
        Node::Plus(inner) => {
            // uma vez obrigatória, depois fecho (Star).
            let once = step(inner, chars, starts);
            out = step(&Node::Star(inner.clone()), chars, &once);
        }
    }
    out
}

/// Offsets em bytes de cada índice de carácter (0..=n), para fatiar `&str`.
fn byte_offsets(text: &str, n: usize) -> Vec<usize> {
    let mut v = Vec::with_capacity(n + 1);
    v.push(0);
    for (b, _) in text.char_indices() {
        if b > 0 {
            v.push(b);
        }
    }
    v.push(text.len());
    v
}

// ── Parser do padrão (descida recursiva) ────────────────────────────────────

struct PatParser<'a> {
    chars: &'a [char],
    pos: usize,
}

impl PatParser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        Ok(if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alt(branches) })
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            items.push(self.parse_repeat()?);
        }
        Ok(if items.len() == 1 { items.pop().unwrap() } else { Node::Seq(items) })
    }

    fn parse_repeat(&mut self) -> Result<Node, String> {
        let atom = self.parse_atom()?;
        match self.peek() {
            Some('*') => {
                self.pos += 1;
                Ok(Node::Star(Box::new(atom)))
            }
            Some('+') => {
                self.pos += 1;
                Ok(Node::Plus(Box::new(atom)))
            }
            Some('?') => {
                self.pos += 1;
                Ok(Node::Opt(Box::new(atom)))
            }
            _ => Ok(atom),
        }
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        match self.peek() {
            Some('(') => {
                self.pos += 1;
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return Err(err(Code::E0591, "unbalanced '(' in regex"));
                }
                self.pos += 1;
                Ok(inner)
            }
            Some('[') => self.parse_class(),
            Some('.') => {
                self.pos += 1;
                Ok(Node::Any)
            }
            Some('^') => {
                self.pos += 1;
                Ok(Node::Start)
            }
            Some('$') => {
                self.pos += 1;
                Ok(Node::End)
            }
            Some('\\') => {
                self.pos += 1;
                match self.peek() {
                    Some(c) => {
                        self.pos += 1;
                        Ok(Node::Char(c)) // escape: o carácter literal
                    }
                    None => Err(err(Code::E0592, "trailing '\\' in regex")),
                }
            }
            Some(')') | Some('*') | Some('+') | Some('?') | Some('|') => {
                Err(format!("{}: unexpected '{}' in regex", Code::E0593.as_str(), self.peek().unwrap()))
            }
            Some(c) => {
                self.pos += 1;
                Ok(Node::Char(c))
            }
            None => Err(err(Code::E0594, "unexpected end of regex")),
        }
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        self.pos += 1; // consome '['
        let neg = self.peek() == Some('^');
        if neg {
            self.pos += 1;
        }
        let mut ranges = Vec::new();
        while let Some(c) = self.peek() {
            if c == ']' {
                self.pos += 1;
                return Ok(Node::Class { neg, ranges });
            }
            // carácter (com escape) e intervalo opcional `a-z`
            let lo = if c == '\\' {
                self.pos += 1;
                self.peek().ok_or_else(|| err(Code::E0595, "trailing '\\' in class"))?
            } else {
                c
            };
            self.pos += 1;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                self.pos += 1; // consome '-'
                let hi = self.peek().ok_or_else(|| err(Code::E0596, "bad range in class"))?;
                self.pos += 1;
                ranges.push((lo, hi));
            } else {
                ranges.push((lo, lo));
            }
        }
        Err(err(Code::E0597, "unbalanced '[' in regex"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pat: &str, text: &str) -> bool {
        Regex::new(pat).unwrap().is_match(text)
    }

    #[test]
    fn literais_e_ponto() {
        assert!(m("abc", "xxabcyy"));
        assert!(!m("abc", "abx"));
        assert!(m("a.c", "axc"));
        assert!(!m("a.c", "ac"));
    }

    #[test]
    fn quantificadores() {
        assert!(m("ab*c", "ac")); // zero
        assert!(m("ab*c", "abbbc")); // muitos
        assert!(m("ab+c", "abc"));
        assert!(!m("ab+c", "ac")); // + exige ≥1
        assert!(m("ab?c", "ac"));
        assert!(m("ab?c", "abc"));
    }

    #[test]
    fn classes_intervalos_e_negacao() {
        assert!(m("[a-z]+", "hello"));
        assert!(!m("^[a-z]+$", "Hello")); // maiúscula falha ancorado
        assert!(m("[0-9]+", "abc123"));
        assert!(m("[^0-9]", "a"));
        assert!(!m("^[^0-9]+$", "12")); // só dígitos → negação falha ancorada
        assert!(m("[-a]", "-")); // '-' literal no fim
    }

    #[test]
    fn alternancia_e_grupos() {
        assert!(m("cat|dog", "I have a dog"));
        assert!(m("(ab)+", "ababab"));
        assert!(!m("^(ab)+$", "aba"));
        assert!(m("gr(a|e)y", "grey"));
        assert!(m("gr(a|e)y", "gray"));
    }

    #[test]
    fn ancoras() {
        assert!(m("^hello", "hello world"));
        assert!(!m("^world", "hello world"));
        assert!(m("world$", "hello world"));
        assert!(!m("hello$", "hello world"));
        assert!(m("^$", "")); // string vazia
    }

    #[test]
    fn escapes() {
        assert!(m(r"a\.b", "a.b"));
        assert!(!m(r"a\.b", "axb")); // '.' escapado é literal
        assert!(m(r"\(\)", "()"));
    }

    #[test]
    fn find_devolve_a_subcadeia() {
        let re = Regex::new("[0-9]+").unwrap();
        assert_eq!(re.find("abc123def45"), Some("123")); // mais à esquerda, mais longa
        assert_eq!(re.find("nada"), None);
    }

    #[test]
    fn replace_all_substitui() {
        let re = Regex::new("[0-9]+").unwrap();
        assert_eq!(re.replace_all("a1b22c333", "#"), "a#b#c#");
        // correspondência vazia avança (não entra em loop)
        let star = Regex::new("x*").unwrap();
        assert_eq!(star.replace_all("ab", "-"), "-a-b-");
    }

    #[test]
    fn sem_backtracking_catastrofico() {
        // O padrão que paralisa motores de backtracking corre instantaneamente.
        let re = Regex::new("(a+)+$").unwrap();
        assert!(!re.is_match("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!"));
    }

    #[test]
    fn padroes_invalidos_dao_erro() {
        assert!(Regex::new("(ab").is_err()); // parêntese sem fecho
        assert!(Regex::new("[a-z").is_err()); // classe sem fecho
        assert!(Regex::new("a\\").is_err()); // escape no fim
        assert!(Regex::new("*ab").is_err()); // quantificador sem átomo
    }
}
