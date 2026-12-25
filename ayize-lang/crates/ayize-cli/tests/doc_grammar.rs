//! A gramática publicada (`#gramatica-completa`) é a que o parser aceita.
//!
//! O teste lê-a da página e usa-a como reconhecedor: cada programa da conformance e dos exemplos, e cada
//! versão estragada dele (um token a menos, repetido ou trocado), tem de ter a mesma resposta dos dois
//! lados. As palavras reservadas vêm do lexer: uma palavra nova sem documentação faz falhar o teste.

use ayize_lexer::{Span, Token};
use ayize_parser::Parser;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Uma regra em notação EBNF com escolha ordenada (`|` fica com a primeira alternativa que serve).
enum No {
    Seq(Vec<No>),
    Alt(Vec<No>),
    Rep(Box<No>),
    Opt(Box<No>),
    /// `&x` (`true`) e `!x` (`false`): espreita sem consumir.
    Ve(bool, Box<No>),
    Texto(String),
    Ref(String),
}

fn html() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("doc/index.html")).expect("index.html")
}

fn gramatica(html: &str) -> String {
    let s = &html[html.find("<section class=\"page\" id=\"gramatica-completa\">").expect("página da gramática")..];
    let ini = s.find("<code class=\"ebnf\">").expect("bloco ebnf") + "<code class=\"ebnf\">".len();
    let fim = ini + s[ini..].find("</code>").expect("fim do bloco");
    s[ini..fim].replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn simbolos(texto: &str) -> Vec<String> {
    let cs: Vec<char> = texto.chars().collect();
    let (mut i, mut out) = (0, Vec::new());
    while i < cs.len() {
        let ini = i;
        match cs[i] {
            c if c.is_whitespace() => {
                i += 1;
                continue;
            }
            '(' if cs.get(i + 1) == Some(&'*') => {
                while !(cs[i] == '*' && cs[i + 1] == ')') || i == ini + 1 {
                    i += 1;
                }
                i += 2;
                continue;
            }
            '"' => i += 2 + cs[i + 1..].iter().position(|c| *c == '"').expect("aspas por fechar"),
            c if c.is_alphabetic() => {
                while cs.get(i).is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                    i += 1;
                }
            }
            _ => i += 1,
        }
        out.push(cs[ini..i].iter().collect());
    }
    out
}

/// Lê alternativas até um símbolo de fecho, que fica por consumir.
fn alternativas(s: &[String], i: &mut usize) -> No {
    let (mut alts, mut seq) = (Vec::new(), Vec::new());
    loop {
        match s[*i].as_str() {
            ";" | ")" | "]" | "}" => break,
            "|" => {
                *i += 1;
                alts.push(No::Seq(std::mem::take(&mut seq)));
            }
            _ => seq.push(elemento(s, i)),
        }
    }
    alts.push(No::Seq(seq));
    No::Alt(alts)
}

fn elemento(s: &[String], i: &mut usize) -> No {
    let t = s[*i].as_str();
    *i += 1;
    let mut dentro = |fecho: &str| {
        let n = alternativas(s, i);
        assert_eq!(s[*i], fecho, "a gramática fecha mal um grupo");
        *i += 1;
        Box::new(n)
    };
    match t {
        "(" => *dentro(")"),
        "[" => No::Opt(dentro("]")),
        "{" => No::Rep(dentro("}")),
        "&" => No::Ve(true, Box::new(elemento(s, i))),
        "!" => No::Ve(false, Box::new(elemento(s, i))),
        t if t.starts_with('"') => No::Texto(t.trim_matches('"').to_string()),
        t => No::Ref(t.to_string()),
    }
}

fn regras(texto: &str) -> HashMap<String, No> {
    let s = simbolos(texto);
    let (mut i, mut out) = (0, HashMap::new());
    while i < s.len() {
        let nome = s[i].clone();
        assert_eq!(s[i + 1], "=", "esperava `=` depois de `{nome}`");
        i += 2;
        let corpo = alternativas(&s, &mut i);
        assert_eq!(s[i], ";", "a regra `{nome}` não acaba em `;`");
        i += 1;
        assert!(out.insert(nome.clone(), corpo).is_none(), "regra repetida: {nome}");
    }
    out
}

const CLASSES: [&str; 7] = ["NOME", "INTEIRO", "DECIMAL", "CARÁCTER", "STRING", "BYTES", "FIM"];

struct Leitor<'a> {
    regras: &'a HashMap<String, No>,
    toks: &'a [(Token, &'a str)],
    memo: HashMap<(&'a str, usize, bool), Option<usize>>,
}

impl<'a> Leitor<'a> {
    /// Onde acaba `n` se começar em `i`. `cond`: dentro de uma condição, sem literais de struct.
    fn le(&mut self, n: &'a No, i: usize, cond: bool) -> Option<usize> {
        match n {
            No::Seq(xs) => {
                let (mut i, mut cond) = (i, cond);
                for x in xs {
                    // Dentro de parênteses, listas e chavetas de valores, os literais voltam a valer.
                    if matches!(x, No::Texto(t) if t == "(" || t == "[") {
                        cond = false;
                    }
                    i = self.le(x, i, cond)?;
                }
                Some(i)
            }
            No::Alt(xs) => xs.iter().find_map(|x| self.le(x, i, cond)),
            No::Rep(x) => {
                let mut i = i;
                while let Some(j) = self.le(x, i, cond).filter(|j| *j > i) {
                    i = j;
                }
                Some(i)
            }
            No::Opt(x) => Some(self.le(x, i, cond).unwrap_or(i)),
            No::Ve(quer, x) => (self.le(x, i, cond).is_some() == *quer).then_some(i),
            // O lexer dá dois tokens, porque em `list<list<int>>` são dois fechos: o parser exige-os colados.
            No::Texto(t) if t == ">>" => {
                let (a, b) = (self.toks.get(i)?.1, self.toks.get(i + 1)?.1);
                (a == ">" && b == ">" && a.as_bytes().as_ptr_range().end == b.as_ptr()).then_some(i + 2)
            }
            No::Texto(t) => (self.toks.get(i)?.1 == t).then_some(i + 1),
            No::Ref(r) if CLASSES.contains(&r.as_str()) => {
                let t = self.toks.get(i).map(|(t, _)| t);
                match (r.as_str(), t) {
                    ("FIM", None) => Some(i),
                    ("NOME", Some(Token::Ident(_)))
                    | ("INTEIRO", Some(Token::Int(_) | Token::Big(_)))
                    | ("DECIMAL", Some(Token::Float(_)))
                    | ("CARÁCTER", Some(Token::Char(_)))
                    | ("STRING", Some(Token::Str(_)))
                    | ("BYTES", Some(Token::Bytes(_))) => Some(i + 1),
                    _ => None,
                }
            }
            No::Ref(r) => {
                let cond = match r.as_str() {
                    "literal_struct" if cond => return None,
                    "condição" | "alvo" => true,
                    "mapa" | "conjunto" | "literal_struct" => false,
                    _ => cond,
                };
                if let Some(v) = self.memo.get(&(r.as_str(), i, cond)) {
                    return *v;
                }
                let corpo = self.regras.get(r).unwrap_or_else(|| panic!("regra por definir: {r}"));
                let v = self.le(corpo, i, cond);
                self.memo.insert((r, i, cond), v);
                v
            }
        }
    }
}

fn aceita(regras: &HashMap<String, No>, toks: &[(Token, &str)]) -> bool {
    Leitor { regras, toks, memo: HashMap::new() }.le(&regras["programa"], 0, false) == Some(toks.len())
}

/// Os tokens de um programa, sem os `///` (a página trata-os como comentários).
fn tokens(src: &str) -> Vec<(Token, Span)> {
    let toks = ayize_lexer::tokenize(src).unwrap_or_default();
    toks.into_iter().filter(|(t, _)| !matches!(t, Token::DocComment(_))).collect()
}

fn compara(regras: &HashMap<String, No>, src: &str, toks: &[(Token, Span)]) -> Result<bool, String> {
    let vistos: Vec<(Token, &str)> = toks.iter().map(|(t, s)| (t.clone(), &src[s.clone()])).collect();
    let parser = Parser::new(toks.to_vec()).parse_script();
    let gram = aceita(regras, &vistos);
    // Regras que não são de sintaxe: a página diz que há mais verificações depois desta.
    let sentido = |m: &str| ["E0611", "declared twice", "out of range", "interpolation"].iter().any(|x| m.contains(x));
    match parser {
        Ok(_) if gram => Ok(true),
        Err(e) if !gram || sentido(&e.msg) => Ok(false),
        r => {
            let texto: Vec<&str> = vistos.iter().map(|(_, s)| *s).collect();
            let (de, ate) = match &r {
                Err(e) => {
                    let k = toks.iter().position(|(_, s)| s.start >= e.span.start).unwrap_or(toks.len());
                    (k.saturating_sub(12), (k + 8).min(texto.len()))
                }
                Ok(_) => (0, texto.len().min(60)),
            };
            Err(format!("parser: {:?}\n  gramática aceita: {gram}\n  {}", r.map(|_| ()).map_err(|e| e.msg), texto[de..ate].join(" ")))
        }
    }
}

fn programas() -> Vec<(String, String)> {
    let raiz = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    for pasta in ["conformance", "examples", "examples/stdlib"] {
        let mut fs: Vec<_> = std::fs::read_dir(raiz.join(pasta)).expect(pasta).filter_map(|e| Some(e.ok()?.path())).collect();
        fs.retain(|p| p.extension().is_some_and(|x| x == "az"));
        fs.sort();
        out.extend(fs.iter().map(|p| (p.display().to_string(), std::fs::read_to_string(p).expect("ler"))));
    }
    out
}

/// Corre `f` numa thread com uma pilha grande: a gramática e o parser são recursivos.
fn com_pilha(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(256 << 20).spawn(f).expect("thread").join().unwrap_or_else(|e| std::panic::resume_unwind(e));
}

#[test]
fn a_gramatica_publicada_e_a_do_parser() {
    com_pilha(|| {
        let regras = regras(&gramatica(&html()));
        let (mut erros, mut certos, mut errados) = (Vec::new(), 0, 0);
        for (nome, src) in programas() {
            let toks = tokens(&src);
            let mut ve = |como: String, toks: &[(Token, Span)]| match compara(&regras, &src, toks) {
                Ok(true) => certos += 1,
                Ok(false) => errados += 1,
                Err(m) => erros.push(format!("{nome} ({como})\n  {m}")),
            };
            ve("tal e qual".into(), &toks);
            // Só ficheiros pequenos, e até 40 posições em cada: chega a todas as construções em segundos.
            if toks.len() > 700 {
                continue;
            }
            for i in (0..toks.len()).step_by(toks.len() / 40 + 1) {
                let mut sem = toks.clone();
                sem.remove(i);
                ve(format!("sem o token {i}"), &sem);
                let mut dois = toks.clone();
                dois.insert(i, toks[i].clone());
                ve(format!("token {i} repetido"), &dois);
                if i + 1 < toks.len() {
                    let mut troca = toks.clone();
                    troca.swap(i, i + 1);
                    ve(format!("tokens {i} e {} trocados", i + 1), &troca);
                }
            }
        }
        assert!(erros.is_empty(), "{} diferenças:\n{}", erros.len(), erros[..erros.len().min(25)].join("\n"));
        assert!(certos > 100 && errados > 1000, "poucos casos: {certos} aceites, {errados} recusados");
    });
}

#[test]
fn a_gramatica_nao_tem_pontas_soltas() {
    fn refs<'a>(n: &'a No, out: &mut BTreeSet<&'a str>) {
        match n {
            No::Seq(xs) | No::Alt(xs) => xs.iter().for_each(|x| refs(x, out)),
            No::Rep(x) | No::Opt(x) | No::Ve(_, x) => refs(x, out),
            No::Ref(r) => {
                out.insert(r);
            }
            No::Texto(_) => {}
        }
    }
    let regras = regras(&gramatica(&html()));
    let mut usadas = BTreeSet::from(["programa"]);
    regras.values().for_each(|n| refs(n, &mut usadas));
    let falta: Vec<_> = usadas.iter().filter(|r| !regras.contains_key(**r) && !CLASSES.contains(r)).collect();
    let sobra: Vec<_> = regras.keys().filter(|r| !usadas.contains(r.as_str())).collect();
    assert!(falta.is_empty() && sobra.is_empty(), "por definir: {falta:?}; nunca usadas: {sobra:?}");
}

#[test]
fn todas_as_palavras_reservadas_estao_documentadas() {
    let lexer = include_str!("../../ayize-lexer/src/token.rs");
    let palavras: BTreeSet<&str> = lexer
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("#[token(\"")?.split('"').next())
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic()))
        .collect();
    assert!(palavras.len() >= 39, "só {} palavras: o lexer mudou de forma?", palavras.len());
    let html = html();
    let texto = gramatica(&html);
    let lista = texto.split("palavra_reservada =").nth(1).and_then(|r| r.split(';').next()).expect("palavra_reservada");
    let na_gramatica: BTreeSet<&str> = lista.split('"').skip(1).step_by(2).collect();
    assert_eq!(na_gramatica, palavras, "a regra `palavra_reservada` não bate com o lexer");
    let falta: Vec<_> = palavras
        .iter()
        .filter(|p| !html.contains(&format!("id=\"kw-{p}\"")) || !html.contains(&format!("href=\"#kw-{p}\"")))
        .collect();
    assert!(falta.is_empty(), "sem entrada no glossário ou na lista: {falta:?}");
    let n = format!("São {} palavras", palavras.len());
    assert!(html.contains(&n), "a lista deve dizer «{n}»");
}
