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
    /// Grupo de captura `(...)` com o seu índice (1-based). `(?:...)` não gera Group.
    Group(usize, Box<Node>),
}

/// Um padrão compilado, reutilizável em vários textos.
#[derive(Debug, Clone)]
pub struct Regex {
    root: Node,
    ngroups: usize,
}

impl Regex {
    /// Compila um padrão. `Err` (em EN) se a sintaxe for inválida.
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = PatParser { chars: &chars, pos: 0, groups: 0, depth: 0 };
        let root = p.parse_alt()?;
        if p.pos != chars.len() {
            return Err(format!("{}: unexpected '{}' in regex", Code::E0590.as_str(), chars[p.pos]));
        }
        Ok(Regex { root, ngroups: p.groups })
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

    /// Captura: textos dos grupos da primeira correspondência. Índice 0 = a
    /// correspondência inteira; 1..n = os grupos `(...)`. Um grupo opcional
    /// não-correspondido é `None`. `None` se o padrão não casar. Usa um backtracker
    /// com orçamento (anti-ReDoS): padrões patológicos devolvem `None`, não bloqueiam.
    pub fn captures(&self, text: &str) -> Option<Vec<Option<String>>> {
        let chars: Vec<char> = text.chars().collect();
        let bt = Bt { chars: &chars, budget: std::cell::Cell::new(5_000_000) };
        for s in 0..=chars.len() {
            let mut caps: Vec<Option<(usize, usize)>> = vec![None; self.ngroups + 1];
            let end = std::cell::Cell::new(None);
            let ok = bt.m(&self.root, s, &mut caps, &|p, _| {
                end.set(Some(p));
                true
            });
            if ok {
                let e = end.get().unwrap();
                let mut out = Vec::with_capacity(self.ngroups + 1);
                out.push(Some(chars[s..e].iter().collect::<String>())); // grupo 0
                for span in caps.iter().skip(1) {
                    out.push(span.map(|(a, b)| chars[a..b].iter().collect::<String>()));
                }
                return Some(out);
            }
            bt.budget.set(5_000_000); // orçamento por posição de início
        }
        None
    }

    /// Todas as correspondências (não sobrepostas, da esquerda para a direita).
    pub fn find_all<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let chars: Vec<char> = text.chars().collect();
        let byte_at = byte_offsets(text, chars.len());
        let mut out = Vec::new();
        let mut s = 0;
        while s <= chars.len() {
            let mut starts = BTreeSet::new();
            starts.insert(s);
            match step(&self.root, &chars, &starts).iter().max() {
                Some(&e) if e > s => {
                    out.push(&text[byte_at[s]..byte_at[e]]);
                    s = e;
                }
                _ => s += 1,
            }
        }
        out
    }

    /// Divide o texto pelas correspondências do padrão (como `re.split`).
    pub fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let chars: Vec<char> = text.chars().collect();
        let byte_at = byte_offsets(text, chars.len());
        let mut out = Vec::new();
        let mut last = 0usize;
        let mut s = 0usize;
        while s <= chars.len() {
            let mut starts = BTreeSet::new();
            starts.insert(s);
            match step(&self.root, &chars, &starts).iter().max() {
                Some(&e) if e > s => {
                    out.push(&text[byte_at[last]..byte_at[s]]);
                    last = e;
                    s = e;
                }
                _ => s += 1,
            }
        }
        out.push(&text[byte_at[last]..]);
        out
    }
}

/// Backtracker para captura de grupos (CPS com continuação). Separado do motor de
/// conjuntos (que é rápido mas não rastreia sub-correspondências). `budget` limita
/// os passos para garantir terminação em padrões patológicos.
struct Bt<'a> {
    chars: &'a [char],
    budget: std::cell::Cell<u64>,
}

type Spans = Vec<Option<(usize, usize)>>;

impl Bt<'_> {
    fn tick(&self) -> bool {
        let b = self.budget.get();
        if b == 0 {
            return false;
        }
        self.budget.set(b - 1);
        true
    }

    /// Casa `node` em `pos`; em cada sucesso parcial chama a continuação `k` (que
    /// casa o resto). Devolve true se houver um caminho completo até `k` aceitar.
    fn m(&self, node: &Node, pos: usize, caps: &mut Spans, k: &dyn Fn(usize, &mut Spans) -> bool) -> bool {
        if !self.tick() {
            return false;
        }
        match node {
            Node::Char(c) => pos < self.chars.len() && self.chars[pos] == *c && k(pos + 1, caps),
            Node::Any => pos < self.chars.len() && k(pos + 1, caps),
            Node::Class { neg, ranges } => {
                pos < self.chars.len()
                    && (ranges.iter().any(|(lo, hi)| self.chars[pos] >= *lo && self.chars[pos] <= *hi) != *neg)
                    && k(pos + 1, caps)
            }
            Node::Start => pos == 0 && k(pos, caps),
            Node::End => pos == self.chars.len() && k(pos, caps),
            Node::Seq(items) => self.seq(items, pos, caps, k),
            Node::Alt(bs) => bs.iter().any(|b| self.m(b, pos, caps, k)),
            Node::Opt(inner) => self.m(inner, pos, caps, k) || k(pos, caps),
            Node::Plus(inner) => self.m(inner, pos, caps, &|p, c| self.star(inner, p, c, k)),
            Node::Star(inner) => self.star(inner, pos, caps, k),
            Node::Group(idx, inner) => {
                let (idx, start) = (*idx, pos);
                self.m(inner, pos, caps, &|p, c| {
                    let prev = c[idx];
                    c[idx] = Some((start, p));
                    if k(p, c) {
                        true
                    } else {
                        c[idx] = prev;
                        false
                    }
                })
            }
        }
    }

    fn seq(&self, items: &[Node], pos: usize, caps: &mut Spans, k: &dyn Fn(usize, &mut Spans) -> bool) -> bool {
        match items.split_first() {
            None => k(pos, caps),
            Some((head, rest)) => self.m(head, pos, caps, &|p, c| self.seq(rest, p, c, k)),
        }
    }

    /// Fecho guloso com guarda de progresso (uma iteração tem de avançar `pos`).
    fn star(&self, inner: &Node, pos: usize, caps: &mut Spans, k: &dyn Fn(usize, &mut Spans) -> bool) -> bool {
        self.m(inner, pos, caps, &|p, c| if p > pos { self.star(inner, p, c, k) } else { false })
            || k(pos, caps)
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
        // O motor de conjuntos ignora a fronteira do grupo (a captura é feita pelo
        // backtracker em `captures`); aqui só interessa o que o interior consome.
        Node::Group(_, inner) => out = step(inner, chars, starts),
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
    groups: usize, // nº de grupos de captura vistos (numeração 1-based, ordem-fonte)
    depth: usize,  // profundidade de grupos aninhados (anti stack-overflow)
}

/// Profundidade máxima de grupos aninhados `(((…)))`. Um padrão hostil com milhares de
/// `(` deixa de causar *stack overflow* (a descida recursiva do parser **e** do motor
/// `step`/`m`) e passa a um `Err` limpo (anti-DoS).
const MAX_REGEX_DEPTH: usize = 200;

/// Teto de expansão dos quantificadores `{n}`/`{n,m}`. O motor não tem contadores
/// nativos, por isso `a{n}` é desugar para `n` cópias do átomo; sem teto, `a{1000000000}`
/// alocaria milhares de milhões de nós (OOM/DoS). Acima disto é `Err`.
const MAX_REPEAT: usize = 10_000;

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
            Some('{') => self.parse_brace(atom),
            _ => Ok(atom),
        }
    }

    /// Repetição limitada `{n}`, `{n,}`, `{n,m}` — desugar para concatenação +
    /// `Star`/`Opt` sobre cópias do átomo (o motor não tem contadores nativos).
    fn parse_brace(&mut self, atom: Node) -> Result<Node, String> {
        self.pos += 1; // consome '{'
        let num = |this: &mut Self| -> Option<usize> {
            let start = this.pos;
            while matches!(this.peek(), Some(c) if c.is_ascii_digit()) {
                this.pos += 1;
            }
            if this.pos == start {
                return None;
            }
            this.chars[start..this.pos].iter().collect::<String>().parse().ok()
        };
        let n = num(self);
        let (lo, hi): (usize, Option<usize>) = match self.peek() {
            Some('}') => match n {
                Some(k) => (k, Some(k)), // {n}
                None => return Err(err(Code::E0595, "empty {} quantifier in regex")),
            },
            Some(',') => {
                self.pos += 1;
                let m = num(self);
                if self.peek() != Some('}') {
                    return Err(err(Code::E0595, "expected '}' in {n,m} quantifier"));
                }
                (n.unwrap_or(0), m) // {n,} ou {,m} ou {n,m}
            }
            _ => return Err(err(Code::E0595, "malformed {n,m} quantifier in regex")),
        };
        self.pos += 1; // consome '}'
        if let Some(h) = hi {
            if lo > h {
                return Err(err(Code::E0595, "{n,m} quantifier has n > m"));
            }
        }
        // Teto anti-DoS: o desugar abaixo cria uma cópia do átomo por repetição; um
        // `{n}`/`{n,m}` gigante esgotaria memória. Recusa com `Err` em vez de OOM.
        if lo > MAX_REPEAT || hi.is_some_and(|h| h > MAX_REPEAT) {
            return Err(err(Code::E0595, "regex: {n,m} quantifier bound is too large"));
        }
        // n cópias obrigatórias, depois opcionais (ou Star se ilimitado).
        let mut items: Vec<Node> = (0..lo).map(|_| atom.clone()).collect();
        match hi {
            None => items.push(Node::Star(Box::new(atom))),
            Some(h) => {
                for _ in lo..h {
                    items.push(Node::Opt(Box::new(atom.clone())));
                }
            }
        }
        Ok(match items.len() {
            0 => Node::Seq(vec![]), // {0} → casa o vazio
            1 => items.pop().unwrap(),
            _ => Node::Seq(items),
        })
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        match self.peek() {
            Some('(') => {
                self.pos += 1;
                // `(?:...)` = grupo não-capturante; `(...)` = grupo de captura.
                let capturing = if self.peek() == Some('?') && self.chars.get(self.pos + 1) == Some(&':') {
                    self.pos += 2;
                    false
                } else {
                    true
                };
                let idx = if capturing {
                    self.groups += 1;
                    Some(self.groups)
                } else {
                    None
                };
                // Guarda de profundidade: grupos muito aninhados fariam a descida
                // recursiva (parser e motor) estourar a pilha — `Err` limpo (anti-DoS).
                self.depth += 1;
                if self.depth > MAX_REGEX_DEPTH {
                    return Err(err(Code::E0591, "regex: groups nested too deep"));
                }
                let inner = self.parse_alt()?;
                self.depth -= 1;
                if self.peek() != Some(')') {
                    return Err(err(Code::E0591, "unbalanced '(' in regex"));
                }
                self.pos += 1;
                Ok(match idx {
                    Some(i) => Node::Group(i, Box::new(inner)),
                    None => inner,
                })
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
                        // classes-atalho: \d \w \s e as negadas \D \W \S.
                        let digit = vec![('0', '9')];
                        let word = vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')];
                        let space = vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r'), ('\u{b}', '\u{c}')];
                        Ok(match c {
                            'd' => Node::Class { neg: false, ranges: digit },
                            'D' => Node::Class { neg: true, ranges: digit },
                            'w' => Node::Class { neg: false, ranges: word },
                            'W' => Node::Class { neg: true, ranges: word },
                            's' => Node::Class { neg: false, ranges: space },
                            'S' => Node::Class { neg: true, ranges: space },
                            'n' => Node::Char('\n'),
                            't' => Node::Char('\t'),
                            'r' => Node::Char('\r'),
                            // backreferences (\1..\9): o motor é NFA sem backtracking
                            // de grupos — não as suporta. Erro explícito (nunca tratar
                            // como literal '1' em silêncio).
                            '1'..='9' => return Err(err(Code::E0598, "regex: backreferences are not supported")),
                            _ => Node::Char(c), // escape: o carácter literal
                        })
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
                let e = self.peek().ok_or_else(|| err(Code::E0595, "trailing '\\' in class"))?;
                // classes-atalho dentro de `[...]`: expande as positivas para as suas
                // gamas; as negadas (\D \W \S) e backrefs não são exprimíveis numa
                // classe positiva → erro explícito (nunca o literal em silêncio).
                let shorthand: Option<&[(char, char)]> = match e {
                    'd' => Some(&[('0', '9')]),
                    'w' => Some(&[('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')]),
                    's' => Some(&[(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r'), ('\u{b}', '\u{c}')]),
                    _ => None,
                };
                if let Some(rs) = shorthand {
                    ranges.extend_from_slice(rs);
                    self.pos += 1;
                    continue;
                }
                if matches!(e, 'D' | 'W' | 'S' | '1'..='9') {
                    return Err(err(Code::E0599, "regex: negated shorthand class is not supported inside `[...]`"));
                }
                // escapes de carácter (\n \t \r e literais como \. \\ \])
                match e {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                }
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
    fn shorthand_dentro_de_classe() {
        // \d \w \s expandem dentro de [...] (regressão: antes eram o literal 'd').
        assert!(m(r"[\d]+", "abc123"));
        assert!(!m(r"^[\d]+$", "abcd")); // não casa letras
        assert!(m(r"[\d]", "5"));
        assert!(!Regex::new(r"[\d]").unwrap().is_match("d")); // NÃO casa o literal 'd'
        assert!(m(r"[\w]+", "abc_1"));
        assert!(m(r"[\s]", " "));
        assert!(m(r"[a\d]+", "a1a1")); // mistura literal + atalho
        // as negadas dentro de classe não são exprimíveis → erro explícito.
        assert!(Regex::new(r"[\D]").unwrap_err().contains("E0599"));
        assert!(Regex::new(r"[\S]").unwrap_err().contains("E0599"));
    }

    #[test]
    fn backreferences_erram_explicitamente() {
        // o motor é NFA sem backtracking de grupos: \1 não é suportado e tem de
        // ERRAR (regressão: antes era silenciosamente o literal '1').
        assert!(Regex::new(r"(a)\1").unwrap_err().contains("E0598"));
        assert!(Regex::new(r"\9").unwrap_err().contains("E0598"));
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
    fn classes_atalho() {
        assert!(m(r"\d", "7") && !m(r"\d", "d")); // \d é dígito, não a letra 'd'
        assert!(m(r"\w+", "abc_9") && m(r"\s", " "));
        assert!(m(r"\D", "x") && !m(r"\D", "5"));
    }

    #[test]
    fn repeticao_limitada() {
        assert!(Regex::new(r"a{2,3}").unwrap().is_match("aa"));
        assert!(!Regex::new(r"^a{2,3}$").unwrap().is_match("a"));
        assert!(!Regex::new(r"^a{2,3}$").unwrap().is_match("aaaa"));
        assert_eq!(Regex::new(r"\d{4}").unwrap().find("y2026z"), Some("2026"));
    }

    #[test]
    fn captura_de_grupos() {
        let re = Regex::new(r"(\d{4})-(\d{2})-(\d{2})").unwrap();
        let caps = re.captures("d: 2026-06-20!").unwrap();
        assert_eq!(caps[0].as_deref(), Some("2026-06-20"));
        assert_eq!(caps[1].as_deref(), Some("2026"));
        assert_eq!(caps[2].as_deref(), Some("06"));
        assert_eq!(caps[3].as_deref(), Some("20"));
        assert!(re.captures("sem data").is_none());
        // grupo opcional não-correspondido → None
        let opt = Regex::new(r"a(b)?c").unwrap();
        assert_eq!(opt.captures("ac").unwrap()[1], None);
        // grupo não-capturante (?:...) não conta
        let nc = Regex::new(r"(?:ab)(c)").unwrap().captures("abc").unwrap();
        assert_eq!(nc.len(), 2); // [match, grupo1]
        assert_eq!(nc[1].as_deref(), Some("c"));
    }

    #[test]
    fn find_all_e_split() {
        let re = Regex::new(r"\d+").unwrap();
        assert_eq!(re.find_all("a1b22c333"), vec!["1", "22", "333"]);
        let comma = Regex::new(r"\s*,\s*").unwrap();
        assert_eq!(comma.split("a, b ,c"), vec!["a", "b", "c"]);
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

    #[test]
    fn limites_anti_dos() {
        // grupos muito aninhados → Err limpo, não stack overflow.
        let nested = "(".repeat(1000) + "a" + &")".repeat(1000);
        assert!(Regex::new(&nested).unwrap_err().contains("E0591"));
        // quantificador gigante → Err, não OOM (não expandir mil milhões de cópias).
        assert!(Regex::new("a{1000000000}").unwrap_err().contains("E0595"));
        assert!(Regex::new("a{0,2000000000}").unwrap_err().contains("E0595"));
        // aninhamento e repetição moderados continuam a compilar e a casar.
        assert!(Regex::new(&("(".repeat(50) + "a" + &")".repeat(50))).is_ok());
        assert!(Regex::new("a{3,5}").unwrap().is_match("aaaa"));
    }

    /// PRNG determinista (SplitMix64) — sem deps, sem entropia do sistema.
    struct Sm(u64);
    impl Sm {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn fuzz_robustez_sem_panicos() {
        // Compila padrões aleatórios e, se compilarem, corre TODOS os métodos públicos
        // contra textos pequenos → ZERO pânicos. Inputs deliberadamente CURTOS: o
        // catch_unwind NÃO apanha hangs, por isso mantemos padrão e texto pequenos.
        // O motor de `is_match`/`find`/`split`/`find_all`/`replace_all` é baseado em
        // conjuntos (sem backtracking ⇒ sem explosão); `captures` tem orçamento (anti-
        // ReDoS) e devolve None em vez de bloquear. Os caps de profundidade/repetição
        // (testados acima) impedem stack-overflow/OOM na compilação.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut panics: Vec<String> = Vec::new();

        // alfabeto de metacaracteres + literais (texto curto para casar).
        let meta: &[char] = &['a', 'b', 'c', '.', '*', '+', '?', '|', '(', ')', '[', ']', '^', '$', '\\', '-', 'd', 'w', 's', '{', '}', '1', '2', ':'];
        let texts = ["", "a", "ab", "aaa", "a1b2", "  x ", "()[]", "abcabc"];

        let mut r = Sm(0x9001);
        let mut iters = 0u32;
        for _ in 0..4000 {
            let plen = r.below(12) as usize; // padrão CURTO
            let pat: String = (0..plen).map(|_| meta[r.below(meta.len() as u64) as usize]).collect();
            let pat2 = pat.clone();
            let res = std::panic::catch_unwind(move || {
                if let Ok(re) = Regex::new(&pat2) {
                    for t in texts {
                        let _ = re.is_match(t);
                        let _ = re.find(t);
                        let _ = re.find_all(t);
                        let _ = re.split(t);
                        let _ = re.captures(t);
                        let _ = re.replace_all(t, "#");
                    }
                }
            });
            if res.is_err() {
                panics.push(format!("pattern {pat:?}"));
            }
            iters += 1;
        }
        assert!(iters == 4000);

        std::panic::set_hook(prev);
        assert!(panics.is_empty(), "regex entrou em pânico para: {panics:?}");
    }
}
