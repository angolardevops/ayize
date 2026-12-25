//! Expressões regulares (sem dependências) — limpeza e validação de texto, o
//! companheiro do `csv` num pipeline de dados. Suporta literais, `.`, `*`, `+`,
//! `?`, `{n,m}`, classes `[...]` (intervalos e negação `[^...]`), alternância `|`,
//! grupos `()`/`(?:)` e âncoras `^`/`$`, com escapes `\`.
//!
//! Decisão de design: o padrão compila para um programa de NFA e corre numa **Pike VM**
//! (simulação de Thompson numa só passagem, com capturas por thread) — o mesmo modelo
//! do `regexp` do Go e do `regex` do Rust. Consequências:
//! - tempo **linear** no texto (`O(n·m)`, m = tamanho do programa): sem backtracking
//!   catastrófico, e `find`/`captures`/`replace_all`/`find_all`/`split` partilham um
//!   único motor, por isso **concordam sempre** (antes `captures` era um backtracker
//!   com orçamento e podia devolver outra correspondência que `find`);
//! - semântica **leftmost-first** (Perl/Go/Rust/Python): a correspondência começa o
//!   mais à esquerda possível e, aí, ganha a alternativa preferida (`a|ab` em "ab" → "a";
//!   quantificadores gulosos);
//! - o programa compilado tem um teto de tamanho (`MAX_PROG`): `((a{100}){100}){100}`
//!   é um `Err` de compilação, não gigabytes de memória;
//! - cada operação tem um **orçamento global de passos** (`Budget`), proporcional a
//!   `(len(texto)+1) × len(programa)`. Uma única passagem da VM nunca o esgota; o que ele
//!   trava é o custo *quadrático* das operações que repetem a procura (`find_all`,
//!   `replace_all`, `split`): com `.*b|a` sobre `"aaaa…"` cada procura varre o texto até
//!   ao fim antes de devolver um `"a"` de um carácter. Esgotado, a operação devolve
//!   `Err(E0588)` — nunca um resultado truncado em silêncio.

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

/// Instrução da Pike VM.
#[derive(Debug, Clone)]
enum Inst {
    Char(char),
    Any,
    Class { neg: bool, ranges: Vec<(char, char)> },
    /// Ramifica: `.0` é o ramo preferido (prioridade leftmost-first).
    Split(usize, usize),
    Jmp(usize),
    /// Grava a posição atual na ranhura de captura.
    Save(usize),
    AssertStart,
    AssertEnd,
    Match,
}

/// Teto de instruções do programa compilado (anti-DoS de memória e de tempo: o custo
/// por carácter é proporcional a este número). Acima disto `Regex::new` é `Err`.
const MAX_PROG: usize = 100_000;

/// Fator do orçamento de passos: uma operação pode gastar até `BUDGET_FACTOR` passagens
/// completas da VM sobre o texto. Uma passagem custa no máximo ~3 passos por instrução e
/// por posição (fecho-ε com `Split` + passo consumidor), por isso `find`/`is_match`/
/// `captures` nunca chegam perto; só a repetição de procuras que re-varrem o texto
/// (custo O(n²·m)) o esgota.
const BUDGET_FACTOR: u64 = 16;

/// Piso do orçamento (passos): abaixo disto o trabalho é sempre barato (~décimas de
/// segundo), por isso nem padrões patológicos sobre textos curtos dão erro.
const BUDGET_FLOOR: u64 = 10_000_000;

/// Orçamento de passos de UMA operação (partilhado pelas várias procuras de `find_all`,
/// `replace_all` e `split`).
struct Budget {
    left: u64,
}

impl Budget {
    fn for_input(text_chars: usize, prog_len: usize) -> Budget {
        let prop = BUDGET_FACTOR
            .saturating_mul(text_chars as u64 + 1)
            .saturating_mul(prog_len.max(1) as u64);
        Budget { left: prop.max(BUDGET_FLOOR) }
    }

    /// Gasta um passo; `Err(E0588)` quando o orçamento acabou.
    #[inline]
    fn step(&mut self) -> Result<(), String> {
        if self.left == 0 {
            return Err(err(
                Code::E0588,
                "regex: match step budget exhausted (this pattern re-scans the text quadratically; \
                 simplify the pattern or split the text)",
            ));
        }
        self.left -= 1;
        Ok(())
    }
}

/// Um padrão compilado, reutilizável em vários textos.
#[derive(Debug, Clone)]
pub struct Regex {
    prog: Vec<Inst>,
    ngroups: usize,
}

impl Regex {
    /// Compila um padrão. `Err` (em EN) se a sintaxe for inválida ou o programa
    /// compilado exceder o teto de tamanho.
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = PatParser { chars: &chars, pos: 0, groups: 0, depth: 0, expanded: 0 };
        let root = p.parse_alt()?;
        if p.pos != chars.len() {
            return Err(format!("{}: unexpected '{}' in regex", Code::E0590.as_str(), chars[p.pos]));
        }
        let mut prog = Vec::new();
        compile(&root, &mut prog)?;
        prog.push(Inst::Match);
        Ok(Regex { prog, ngroups: p.groups })
    }

    /// `true` se o padrão corresponder a alguma subcadeia de `text` (sem âncoras),
    /// ou à posição ancorada (com `^`/`$`). `Err(E0588)` se o orçamento de passos esgotar.
    pub fn is_match(&self, text: &str) -> Result<bool, String> {
        let chars: Vec<char> = text.chars().collect();
        let mut budget = Budget::for_input(chars.len(), self.prog.len());
        Ok(self.search(&chars, 0, 2, &mut budget)?.is_some())
    }

    /// Devolve a primeira correspondência (leftmost-first) como subcadeia, ou `None`.
    pub fn find<'t>(&self, text: &'t str) -> Result<Option<&'t str>, String> {
        let chars: Vec<char> = text.chars().collect();
        let byte_at = byte_offsets(text, chars.len());
        let mut budget = Budget::for_input(chars.len(), self.prog.len());
        Ok(self.search(&chars, 0, 2, &mut budget)?.map(|(s, e, _)| &text[byte_at[s]..byte_at[e]]))
    }

    /// Substitui todas as correspondências (não sobrepostas, da esquerda para a
    /// direita) por `replacement`. Correspondências vazias avançam um carácter
    /// para garantir terminação (como o `re.sub` do Python).
    pub fn replace_all(&self, text: &str, replacement: &str) -> Result<String, String> {
        let chars: Vec<char> = text.chars().collect();
        let mut budget = Budget::for_input(chars.len(), self.prog.len());
        let mut out = String::new();
        let mut s = 0;
        while s <= chars.len() {
            let Some((ms, me, _)) = self.search(&chars, s, 2, &mut budget)? else {
                out.extend(&chars[s..]);
                break;
            };
            out.extend(&chars[s..ms]);
            out.push_str(replacement);
            if me > ms {
                s = me;
            } else {
                if ms < chars.len() {
                    out.push(chars[ms]);
                }
                s = ms + 1;
            }
        }
        Ok(out)
    }

    /// Captura: textos dos grupos da primeira correspondência (a MESMA que `find`).
    /// Índice 0 = a correspondência inteira; 1..n = os grupos `(...)`. Um grupo
    /// não-correspondido é `None`. `Ok(None)` se o padrão não casar.
    pub fn captures(&self, text: &str) -> Result<Option<Vec<Option<String>>>, String> {
        let chars: Vec<char> = text.chars().collect();
        let mut budget = Budget::for_input(chars.len(), self.prog.len());
        let Some((_, _, slots)) = self.search(&chars, 0, 2 * (self.ngroups + 1), &mut budget)? else {
            return Ok(None);
        };
        let mut out = Vec::with_capacity(self.ngroups + 1);
        for g in 0..=self.ngroups {
            out.push(match (slots[2 * g], slots[2 * g + 1]) {
                (Some(a), Some(b)) if a <= b => Some(chars[a..b].iter().collect::<String>()),
                _ => None,
            });
        }
        Ok(Some(out))
    }

    /// Todas as correspondências não-vazias (não sobrepostas, da esquerda para a direita).
    pub fn find_all<'t>(&self, text: &'t str) -> Result<Vec<&'t str>, String> {
        let chars: Vec<char> = text.chars().collect();
        let byte_at = byte_offsets(text, chars.len());
        let mut budget = Budget::for_input(chars.len(), self.prog.len());
        let mut out = Vec::new();
        let mut s = 0;
        while s <= chars.len() {
            match self.search(&chars, s, 2, &mut budget)? {
                Some((ms, me, _)) if me > ms => {
                    out.push(&text[byte_at[ms]..byte_at[me]]);
                    s = me;
                }
                Some((ms, _, _)) => s = ms + 1,
                None => break,
            }
        }
        Ok(out)
    }

    /// Divide o texto pelas correspondências não-vazias do padrão (como `re.split`).
    pub fn split<'t>(&self, text: &'t str) -> Result<Vec<&'t str>, String> {
        let chars: Vec<char> = text.chars().collect();
        let byte_at = byte_offsets(text, chars.len());
        let mut budget = Budget::for_input(chars.len(), self.prog.len());
        let mut out = Vec::new();
        let mut last = 0usize;
        let mut s = 0usize;
        while s <= chars.len() {
            match self.search(&chars, s, 2, &mut budget)? {
                Some((ms, me, _)) if me > ms => {
                    out.push(&text[byte_at[last]..byte_at[ms]]);
                    last = me;
                    s = me;
                }
                Some((ms, _, _)) => s = ms + 1,
                None => break,
            }
        }
        out.push(&text[byte_at[last]..]);
        Ok(out)
    }

    /// Pike VM: procura a primeira correspondência (leftmost-first) que começa em
    /// `from` ou depois. `nslots` = ranhuras de captura a seguir (2 = só a
    /// correspondência inteira). Devolve `(início, fim, ranhuras)`. Cada thread
    /// processada (fecho-ε e passo consumidor) gasta um passo de `budget`.
    #[allow(clippy::type_complexity)]
    fn search(
        &self,
        chars: &[char],
        from: usize,
        nslots: usize,
        budget: &mut Budget,
    ) -> Result<Option<(usize, usize, Vec<Option<usize>>)>, String> {
        let n = chars.len();
        let mut clist: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut nlist: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        // marca de visita por pc (geração = passo atual), sem limpar o vetor a cada passo.
        let mut seen: Vec<usize> = vec![usize::MAX; self.prog.len()];
        let mut stack: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut matched: Option<Vec<Option<usize>>> = None;
        let mut pos = from;
        loop {
            // nova thread a partir desta posição, com a prioridade mais baixa — só
            // enquanto não houver correspondência (leftmost: um início mais à
            // direita nunca bate uma correspondência já encontrada).
            if matched.is_none() {
                let mut caps = vec![None; nslots];
                caps[0] = Some(pos);
                self.add_thread(&mut clist, &mut seen, &mut stack, 0, caps, pos, n, budget)?;
            }
            if clist.is_empty() {
                break;
            }
            for (pc, caps) in clist.drain(..) {
                budget.step()?;
                match &self.prog[pc] {
                    Inst::Match => {
                        let mut c = caps;
                        c[1] = Some(pos);
                        matched = Some(c);
                        // threads de prioridade inferior são descartadas.
                        break;
                    }
                    inst => {
                        if pos < n && step_ok(inst, chars[pos]) {
                            self.add_thread(&mut nlist, &mut seen, &mut stack, pc + 1, caps, pos + 1, n, budget)?;
                        }
                    }
                }
            }
            std::mem::swap(&mut clist, &mut nlist);
            nlist.clear();
            if pos >= n {
                break;
            }
            pos += 1;
        }
        Ok(matched.map(|c| (c[0].unwrap_or(0), c[1].unwrap_or(0), c)))
    }

    /// Fecho-ε a partir de `pc` na posição `pos`, com pilha explícita (sem recursão:
    /// programas grandes não esgotam a pilha nativa). A ordem de inserção em `list` é
    /// a ordem de prioridade.
    #[allow(clippy::too_many_arguments)]
    fn add_thread(
        &self,
        list: &mut Vec<(usize, Vec<Option<usize>>)>,
        seen: &mut [usize],
        stack: &mut Vec<(usize, Vec<Option<usize>>)>,
        pc: usize,
        caps: Vec<Option<usize>>,
        pos: usize,
        n: usize,
        budget: &mut Budget,
    ) -> Result<(), String> {
        stack.push((pc, caps));
        while let Some((pc, mut caps)) = stack.pop() {
            budget.step()?;
            if seen[pc] == pos {
                continue;
            }
            seen[pc] = pos;
            match &self.prog[pc] {
                Inst::Jmp(x) => stack.push((*x, caps)),
                Inst::Split(x, y) => {
                    stack.push((*y, caps.clone()));
                    stack.push((*x, caps));
                }
                Inst::Save(slot) => {
                    if *slot < caps.len() {
                        caps[*slot] = Some(pos);
                    }
                    stack.push((pc + 1, caps));
                }
                Inst::AssertStart => {
                    if pos == 0 {
                        stack.push((pc + 1, caps));
                    }
                }
                Inst::AssertEnd => {
                    if pos == n {
                        stack.push((pc + 1, caps));
                    }
                }
                _ => list.push((pc, caps)),
            }
        }
        Ok(())
    }
}

/// `true` se a instrução consumidora aceita o carácter `c`.
fn step_ok(inst: &Inst, c: char) -> bool {
    match inst {
        Inst::Char(x) => *x == c,
        Inst::Any => true,
        Inst::Class { neg, ranges } => ranges.iter().any(|(lo, hi)| c >= *lo && c <= *hi) != *neg,
        _ => false,
    }
}

/// Compila um nó para instruções no fim de `prog`. `Err` se exceder `MAX_PROG`.
fn compile(node: &Node, prog: &mut Vec<Inst>) -> Result<(), String> {
    if prog.len() > MAX_PROG {
        return Err(err(Code::E0595, "regex: compiled pattern is too large"));
    }
    match node {
        Node::Char(c) => prog.push(Inst::Char(*c)),
        Node::Any => prog.push(Inst::Any),
        Node::Class { neg, ranges } => prog.push(Inst::Class { neg: *neg, ranges: ranges.clone() }),
        Node::Start => prog.push(Inst::AssertStart),
        Node::End => prog.push(Inst::AssertEnd),
        Node::Seq(items) => {
            for it in items {
                compile(it, prog)?;
            }
        }
        Node::Alt(branches) => {
            let mut jumps = Vec::new();
            for (i, b) in branches.iter().enumerate() {
                if i + 1 < branches.len() {
                    let split = prog.len();
                    prog.push(Inst::Split(split + 1, 0));
                    compile(b, prog)?;
                    jumps.push(prog.len());
                    prog.push(Inst::Jmp(0));
                    let next = prog.len();
                    prog[split] = Inst::Split(split + 1, next);
                } else {
                    compile(b, prog)?;
                }
            }
            let end = prog.len();
            for j in jumps {
                prog[j] = Inst::Jmp(end);
            }
        }
        Node::Star(inner) => {
            let split = prog.len();
            prog.push(Inst::Split(split + 1, 0));
            compile(inner, prog)?;
            prog.push(Inst::Jmp(split));
            let end = prog.len();
            prog[split] = Inst::Split(split + 1, end);
        }
        Node::Plus(inner) => {
            let start = prog.len();
            compile(inner, prog)?;
            let split = prog.len();
            prog.push(Inst::Split(start, split + 1));
        }
        Node::Opt(inner) => {
            let split = prog.len();
            prog.push(Inst::Split(split + 1, 0));
            compile(inner, prog)?;
            let end = prog.len();
            prog[split] = Inst::Split(split + 1, end);
        }
        Node::Group(idx, inner) => {
            prog.push(Inst::Save(2 * idx));
            compile(inner, prog)?;
            prog.push(Inst::Save(2 * idx + 1));
        }
    }
    if prog.len() > MAX_PROG {
        return Err(err(Code::E0595, "regex: compiled pattern is too large"));
    }
    Ok(())
}

/// Nº de nós de uma árvore (para limitar a expansão de `{n,m}` ANTES de clonar).
fn node_size(node: &Node) -> usize {
    match node {
        Node::Seq(v) | Node::Alt(v) => 1 + v.iter().map(node_size).sum::<usize>(),
        Node::Star(i) | Node::Plus(i) | Node::Opt(i) | Node::Group(_, i) => 1 + node_size(i),
        _ => 1,
    }
}

/// Conveniência: compila e testa de uma vez. `Err` se o padrão for inválido ou o
/// orçamento de passos esgotar.
pub fn is_match(pattern: &str, text: &str) -> Result<bool, String> {
    Regex::new(pattern)?.is_match(text)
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
    expanded: usize, // nós criados pelo desugar de `{n,m}` (teto cumulativo: MAX_PROG)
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
        // Teto do TAMANHO expandido (não só da contagem): `((a{100}){100}){100}` tem
        // contagens pequenas mas 10⁶ nós. Verificado ANTES de clonar, e cumulativo entre
        // quantificadores irmãos — senão a memória explodia antes do `Err`.
        let copies = hi.unwrap_or(lo).max(lo) + 1;
        let grown = node_size(&atom).saturating_mul(copies);
        self.expanded = self.expanded.saturating_add(grown);
        if grown > MAX_PROG || self.expanded > MAX_PROG {
            return Err(err(Code::E0595, "regex: compiled pattern is too large"));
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
        Regex::new(pat).unwrap().is_match(text).unwrap()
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
        assert!(!Regex::new(r"[\d]").unwrap().is_match("d").unwrap()); // NÃO casa o literal 'd'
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
        assert!(Regex::new(r"a{2,3}").unwrap().is_match("aa").unwrap());
        assert!(!Regex::new(r"^a{2,3}$").unwrap().is_match("a").unwrap());
        assert!(!Regex::new(r"^a{2,3}$").unwrap().is_match("aaaa").unwrap());
        assert_eq!(Regex::new(r"\d{4}").unwrap().find("y2026z").unwrap(), Some("2026"));
    }

    #[test]
    fn captura_de_grupos() {
        let re = Regex::new(r"(\d{4})-(\d{2})-(\d{2})").unwrap();
        let caps = re.captures("d: 2026-06-20!").unwrap().unwrap();
        assert_eq!(caps[0].as_deref(), Some("2026-06-20"));
        assert_eq!(caps[1].as_deref(), Some("2026"));
        assert_eq!(caps[2].as_deref(), Some("06"));
        assert_eq!(caps[3].as_deref(), Some("20"));
        assert!(re.captures("sem data").unwrap().is_none());
        // grupo opcional não-correspondido → None
        let opt = Regex::new(r"a(b)?c").unwrap();
        assert_eq!(opt.captures("ac").unwrap().unwrap()[1], None);
        // grupo não-capturante (?:...) não conta
        let nc = Regex::new(r"(?:ab)(c)").unwrap().captures("abc").unwrap().unwrap();
        assert_eq!(nc.len(), 2); // [match, grupo1]
        assert_eq!(nc[1].as_deref(), Some("c"));
    }

    #[test]
    fn find_all_e_split() {
        let re = Regex::new(r"\d+").unwrap();
        assert_eq!(re.find_all("a1b22c333").unwrap(), vec!["1", "22", "333"]);
        let comma = Regex::new(r"\s*,\s*").unwrap();
        assert_eq!(comma.split("a, b ,c").unwrap(), vec!["a", "b", "c"]);
    }

    #[test]
    fn find_devolve_a_subcadeia() {
        let re = Regex::new("[0-9]+").unwrap();
        assert_eq!(re.find("abc123def45").unwrap(), Some("123")); // mais à esquerda, mais longa
        assert_eq!(re.find("nada").unwrap(), None);
    }

    #[test]
    fn replace_all_substitui() {
        let re = Regex::new("[0-9]+").unwrap();
        assert_eq!(re.replace_all("a1b22c333", "#").unwrap(), "a#b#c#");
        // correspondência vazia avança (não entra em loop)
        let star = Regex::new("x*").unwrap();
        assert_eq!(star.replace_all("ab", "-").unwrap(), "-a-b-");
    }

    #[test]
    fn sem_backtracking_catastrofico() {
        // O padrão que paralisa motores de backtracking corre instantaneamente.
        let re = Regex::new("(a+)+$").unwrap();
        assert!(!re.is_match("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!").unwrap());
    }

    /// Passos que uma procura gasta sobre `n` vezes "a".
    fn passos_de_uma_procura(re: &Regex, n: usize) -> u64 {
        let mut budget = Budget { left: u64::MAX };
        re.search(&vec!['a'; n], 0, 2, &mut budget).unwrap();
        u64::MAX - budget.left
    }

    #[test]
    fn audit_tempo_linear() {
        // antes: reinício do NFA em cada posição ⇒ quadrático (2.9 s para n=8000).
        let re = Regex::new("a*b").unwrap();
        let text = "a".repeat(100_000);
        assert!(!re.is_match(&text).unwrap());
        assert_eq!(re.find(&text).unwrap(), None);
        assert!(re.captures(&text).unwrap().is_none());
        // Conta passos, não segundos: um limite de tempo depende da carga da máquina. O dobro do
        // texto custa o dobro dos passos (num custo quadrático seria o quádruplo).
        let (um, dois) = (passos_de_uma_procura(&re, 50_000), passos_de_uma_procura(&re, 100_000));
        assert!(um >= 50_000 && dois <= 2 * um, "{um} -> {dois}");
        let ok = format!("{text}b");
        assert_eq!(re.find(&ok).unwrap().map(str::len), Some(100_001));
    }

    #[test]
    fn audit_teto_de_programa() {
        // antes: compilava usando 4.2 GB de RSS.
        let e = Regex::new("((((a{100}){100}){100}){100})").unwrap_err();
        assert!(e.contains("too large"), "{e}");
        assert!(Regex::new("(a{10000}){10000}").is_err());
        // cumulativo entre irmãos
        assert!(Regex::new(&"a{9000}".repeat(20)).is_err());
        assert!(Regex::new("(a{100}){100}").is_ok());
    }

    #[test]
    fn audit_find_e_captures_concordam_leftmost_first() {
        // leftmost-first (Go/Rust/Python/Perl): a alternativa preferida ganha.
        let re = Regex::new("a|ab").unwrap();
        assert_eq!(re.find("ab").unwrap(), Some("a"));
        assert_eq!(re.captures("ab").unwrap().unwrap()[0].as_deref(), Some("a"));
        // antes: find = 60 a's + y; captures = 26 a's + y (orçamento esgotado).
        let re = Regex::new("(?:(a|aa)*c|(a+)y)").unwrap();
        let text = format!("{}y", "a".repeat(60));
        let caps = re.captures(&text).unwrap().unwrap();
        assert_eq!(re.find(&text).unwrap(), Some(text.as_str()));
        assert_eq!(caps[0].as_deref(), Some(text.as_str()));
        assert_eq!(caps[1], None);
        assert_eq!(caps[2].as_deref(), Some(&text[..60]));
        // grupo dentro de repetição: fica a última iteração (como Go/Rust/Python)
        let caps = Regex::new("(a|b)+").unwrap().captures("abab").unwrap().unwrap();
        assert_eq!(caps[1].as_deref(), Some("b"));
        // ancoras com o motor novo
        assert_eq!(Regex::new("^b").unwrap().find("ab").unwrap(), None);
        assert_eq!(Regex::new("b$").unwrap().find("abb").unwrap(), Some("b"));
        assert_eq!(Regex::new("(x*)*y").unwrap().find("xxy").unwrap(), Some("xxy"));
        // muitas capturas num texto longo continuam lineares
        let re = Regex::new("(a)(a)(a)(a)(a)(a)(a)(a)b").unwrap();
        assert!(re.captures(&"a".repeat(20_000)).unwrap().is_none());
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
        assert!(Regex::new("a{3,5}").unwrap().is_match("aaaa").unwrap());
    }

    #[test]
    fn orcamento_trava_o_caso_quadratico() {
        // `.*b|a` sobre "aaaa…": cada procura de `find_all` varre o texto até ao fim (o
        // ramo `.*b`, preferido, nunca morre antes) e só depois devolve o "a" de um
        // carácter ⇒ O(n²·m) passos. Antes: ~10¹¹ passos para n = 200 000 (horas).
        let re = Regex::new(".*b|a").unwrap();
        let text = "a".repeat(200_000);
        // O orçamento é o máximo de passos de uma operação: proporcional ao texto, e milhares de
        // vezes abaixo dos ~n² que a operação gastaria. É ele que limita o tempo; um limite em
        // segundos dependia da carga da máquina.
        let n = text.len() as u64;
        let budget = Budget::for_input(text.len(), re.prog.len()).left;
        assert!(budget <= BUDGET_FACTOR * (n + 1) * re.prog.len() as u64, "{budget}");
        assert!(budget < n * n / 1_000, "{budget}");
        let e = re.find_all(&text).unwrap_err();
        assert!(e.starts_with("E0588") && e.contains("budget"), "{e}");
        assert!(re.replace_all(&text, "#").unwrap_err().starts_with("E0588"));
        assert!(re.split(&text).unwrap_err().starts_with("E0588"));
        // a MESMA procura feita uma só vez é linear e cabe à vontade no orçamento.
        assert_eq!(re.find(&text).unwrap(), Some("a"));
        assert!(re.is_match(&text).unwrap());
        assert_eq!(re.captures(&text).unwrap().unwrap()[0].as_deref(), Some("a"));
        // abaixo do piso o trabalho é barato: o padrão patológico num texto curto passa.
        assert_eq!(re.find_all(&"a".repeat(500)).unwrap().len(), 500);
    }

    #[test]
    fn orcamento_nao_parte_usos_normais_grandes() {
        // ~260 KiB de texto com padrões típicos de limpeza/extração: resultado inalterado
        // (o orçamento é proporcional, por isso o tamanho não muda a conclusão; o texto
        // é moderado só para o `cargo test` em debug ficar rápido).
        let line = "2026-12-21 GET /api/v1/items?id=12345 200 12ms user=ana@kaeso.co\n";
        let n = 4_000;
        let text = line.repeat(n);
        assert_eq!(Regex::new(r"\d+").unwrap().find_all(&text).unwrap().len(), 7 * n);
        assert_eq!(Regex::new(r"[a-z]+@[a-z]+\.[a-z]+").unwrap().find_all(&text).unwrap().len(), n);
        assert_eq!(Regex::new(r"\s+").unwrap().split(&text).unwrap().len(), 6 * n + 1);
        let masked = Regex::new(r"\d{4}-\d{2}-\d{2}").unwrap().replace_all(&text, "D").unwrap();
        assert_eq!(masked.matches('D').count(), n);
        // `x*` casa vazio em cada posição: n+1 procuras curtas, linear.
        let star = Regex::new("x*").unwrap().replace_all(&text, "").unwrap();
        assert_eq!(star.len(), text.len());
        // alternância grande (muitas instruções) sobre texto grande.
        let words: Vec<String> = (0..60).map(|i| format!("palavra{i}")).collect();
        let big = Regex::new(&words.join("|")).unwrap();
        assert!(big.find_all(&text).unwrap().is_empty());
        // âncoras: uma passagem, sem rescans.
        assert!(!Regex::new("^(a|b)*c$").unwrap().is_match(&"ab".repeat(200_000)).unwrap());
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
        // Todos os métodos partilham a Pike VM (sem backtracking ⇒ sem explosão) e o
        // orçamento global de passos (E0588 em vez de bloquear). Os caps de
        // profundidade/repetição (testados acima) impedem stack-overflow/OOM na compilação.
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
                        let _ = re.is_match(t).unwrap();
                        let _ = re.find(t).unwrap();
                        let _ = re.find_all(t).unwrap();
                        let _ = re.split(t).unwrap();
                        let _ = re.captures(t).unwrap();
                        let _ = re.replace_all(t, "#").unwrap();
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
