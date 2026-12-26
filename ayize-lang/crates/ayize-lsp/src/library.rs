//! As assinaturas da biblioteca no editor: ao passar o rato, ao abrir `(` e depois de um `.`.
//!
//! Trabalha sobre o texto, e não sobre a árvore: enquanto se escreve uma chamada, o programa quase nunca é
//! válido. O tipo de `x` em `x.metodo` não se conhece aqui, por isso mostram-se todos os métodos com esse nome.

use crate::LspPos;
use ayize_parser::stdlib::{Effect, stdlib, Group, Sig};

/// Uma sugestão, com a assinatura se a tiver.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: Option<String>,
}

/// As formas de chamar uma função, e o argumento em que o cursor está.
#[derive(Debug, Clone, PartialEq)]
pub struct SignatureHelp {
    pub signatures: Vec<Signature>,
    pub active_parameter: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Signature {
    pub label: String,
    /// Cada parâmetro, tal como está em `label`.
    pub params: Vec<String>,
}

/// O offset em bytes de uma posição LSP (colunas em UTF-16).
fn offset(src: &str, pos: LspPos) -> usize {
    let mut start = 0;
    for (i, line) in src.split_inclusive('\n').enumerate() {
        if i == pos.line {
            let mut units = 0;
            for (at, c) in line.char_indices() {
                if units >= pos.character || c == '\n' {
                    return start + at;
                }
                units += c.len_utf16();
            }
            return start + line.len();
        }
        start += line.len();
    }
    src.len()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// O caminho `a.b.c` que acaba em `end`, do primeiro nome ao último. Vazio no princípio quando o que está
/// antes do ponto não é um nome: `f(x).c` dá `["", "c"]`.
fn path_before(src: &str, end: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut end = end;
    loop {
        let start = src[..end].rfind(|c| !is_word(c)).map_or(0, |i| i + src[i..].chars().next().map_or(1, char::len_utf8));
        out.push(&src[start..end]);
        if start == end && out.len() > 1 || !src[..start].ends_with('.') {
            break;
        }
        end = start - 1;
    }
    out.reverse();
    out
}

/// O módulo da biblioteca a que `name` está ligado pelos `import` do documento.
fn module_named<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    src.lines().find_map(|l| {
        let mut words = l.trim().strip_prefix("import ")?.trim_end_matches(';').split_whitespace();
        let module = words.next()?;
        let binding = match (words.next(), words.next()) {
            (Some("as"), Some(b)) => b,
            _ => module,
        };
        (binding == name && stdlib().modules.contains_key(module)).then_some(module)
    })
}

/// O módulo que `path` nomeia: `fs`, `time.Duration`.
fn module_at(src: &str, path: &[&str]) -> Option<(String, &'static Group)> {
    let (first, rest) = path.split_first()?;
    let name = std::iter::once(module_named(src, first)?).chain(rest.iter().copied()).collect::<Vec<_>>().join(".");
    stdlib().modules.get(&name).map(|g| (name, g))
}

/// As assinaturas do que `path` nomeia, cada uma com o nome de quem a tem: `fs.exists(path: string) -> bool`.
fn signatures_of(src: &str, path: &[&str]) -> Vec<(String, &'static Sig)> {
    let Some((name, owner)) = path.split_last() else { return Vec::new() };
    if owner.is_empty() {
        let own = |s: &&Sig| !src.contains(&format!("fn {}(", s.name));
        let builtin = stdlib().modules.get("builtins").and_then(|g| g.fns.get(*name));
        return builtin.into_iter().flatten().filter(own).map(|s| (s.text.clone(), s)).collect();
    }
    if let Some((module, group)) = module_at(src, owner) {
        let sigs = group.fns.get(*name).into_iter().flatten();
        return sigs.map(|s| (format!("{module}.{}", s.text), s)).collect();
    }
    let methods = stdlib().types.iter().filter_map(|(ty, g)| Some((ty, g, g.fns.get(*name)?)));
    methods.flat_map(|(ty, g, sigs)| sigs.iter().map(move |s| (format!("{}.{}", g.title(ty), s.text), s))).collect()
}

/// Uma assinatura como se mostra a quem lê: com `@pure`, se uma função pura a pode usar.
fn marked((label, sig): (String, &'static Sig)) -> String {
    if sig.effect == Effect::Pure { format!("@pure {label}") } else { label }
}

/// O texto a mostrar sobre o nome em `pos`, em markdown.
pub fn hover(src: &str, pos: LspPos) -> Option<String> {
    let at = offset(src, pos);
    let end = at + src[at..].find(|c| !is_word(c)).unwrap_or(src.len() - at);
    let path = path_before(src, end);
    let mut lines: Vec<String> = signatures_of(src, &path).into_iter().map(marked).collect();
    if let Some((name, owner)) = path.split_last() {
        if let Some((module, group)) = module_at(src, owner) {
            lines.extend(group.lets.get(*name).map(|c| format!("{module}.{}", c.text)));
        }
    }
    (!lines.is_empty()).then(|| format!("```ayize\n{}\n```", lines.join("\n")))
}

/// A chamada em que o cursor está: onde abre o `(`, quantas vírgulas há até ao cursor, e onde começa o
/// argumento actual.
fn open_call(before: &str) -> Option<(usize, usize, usize)> {
    let mut stack: Vec<(char, usize, usize, usize)> = Vec::new();
    let mut chars = before.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => {
                while let Some((_, c)) = chars.next() {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if chars.peek().is_some_and(|(_, c)| *c == '/') => {
                while chars.next_if(|(_, c)| *c != '\n').is_some() {}
            }
            '(' | '[' | '{' => stack.push((c, i, 0, i + 1)),
            ')' | ']' | '}' => {
                stack.pop();
            }
            ',' => {
                if let Some(top) = stack.last_mut() {
                    top.2 += 1;
                    top.3 = i + 1;
                }
            }
            _ => {}
        }
    }
    // Um literal dentro dos argumentos ainda é a mesma chamada; o corpo de uma função não.
    let (_, at, commas, start) = *stack.iter().rev().take_while(|s| s.0 != '{').find(|s| s.0 == '(')?;
    Some((at, commas, start))
}

/// A ajuda para a chamada em que o cursor está.
pub fn signature_help(src: &str, pos: LspPos) -> Option<SignatureHelp> {
    let before = &src[..offset(src, pos)];
    let (open, commas, start) = open_call(before)?;
    let sigs = signatures_of(src, &path_before(src, open));
    let named = before[start..].split_once(':').map(|(n, _)| n.trim());
    let (_, first) = sigs.first()?;
    let by_name = named.and_then(|n| first.params.iter().position(|p| p.name == n));
    let signatures = sigs.iter().map(|(label, s)| Signature { label: label.clone(), params: param_texts(s) }).collect();
    Some(SignatureHelp { signatures, active_parameter: by_name.unwrap_or(commas) })
}

/// Cada parâmetro, tal como está escrito na assinatura.
fn param_texts(sig: &Sig) -> Vec<String> {
    let Some(open) = sig.text.find('(') else { return Vec::new() };
    let (mut out, mut depth, mut start) = (Vec::new(), 0, open + 1);
    let mut prev = ' ';
    for (i, c) in sig.text.char_indices().skip_while(|(i, _)| *i <= open) {
        let closes = c == ')' && depth == 0;
        if closes || c == ',' && depth == 0 {
            let p = sig.text[start..i].trim();
            out.extend((!p.is_empty() && p != "*").then(|| p.to_string()));
            start = i + 1;
        }
        if closes {
            break;
        }
        match c {
            '(' | '<' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '>' if prev != '-' => depth -= 1,
            _ => {}
        }
        prev = c;
    }
    out
}

/// As sugestões em `pos`: depois de um ponto, o que esse módulo tem, ou os métodos dos tipos da biblioteca.
/// `None` se o cursor não está depois de um ponto.
pub fn members(src: &str, pos: LspPos) -> Option<Vec<Item>> {
    let path = path_before(src, offset(src, pos));
    let (_, owner) = path.split_last().filter(|(_, owner)| !owner.is_empty())?;
    let item = |name: &str, sigs: &[Sig]| Item { label: name.to_string(), detail: sigs.first().map(|s| s.text.clone()) };
    if let Some((module, group)) = module_at(src, owner) {
        let inner = stdlib().modules.keys().filter_map(|m| m.strip_prefix(&format!("{module}.")));
        let plain = |n: &str| Item { label: n.to_string(), detail: None };
        let fns = group.fns.iter().map(|(n, s)| item(n, s));
        return Some(fns.chain(group.lets.iter().map(|(n, c)| Item { label: n.clone(), detail: Some(c.text.clone()) })).chain(inner.map(plain)).collect());
    }
    let mut out: Vec<Item> = Vec::new();
    for (ty, group) in &stdlib().types {
        for (name, sigs) in &group.fns {
            if !out.iter().any(|i| i.label == *name) {
                let detail = sigs.first().map(|s| format!("{}.{}", group.title(ty), s.text));
                out.push(Item { label: name.clone(), detail });
            }
        }
        out.extend(group.lets.iter().map(|(n, c)| Item { label: n.clone(), detail: Some(format!("{ty}.{}", c.text)) }));
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out.dedup_by(|a, b| a.label == b.label);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O texto sem o `|`, e a posição em que ele estava.
    fn cursor(s: &str) -> (String, LspPos) {
        let at = s.find('|').expect("um |");
        let line = s[..at].matches('\n').count();
        let col = s[..at].rsplit('\n').next().unwrap_or("").encode_utf16().count();
        (s.replacen('|', "", 1), LspPos { line, character: col })
    }

    #[test]
    fn hover_de_funcoes_modulos_e_metodos() {
        let at = |s: &str| {
            let (src, pos) = cursor(s);
            hover(&src, pos)
        };
        let is = |s: &str, want: &str| assert_eq!(at(s).as_deref(), Some(format!("```ayize\n{want}\n```").as_str()), "{s}");
        is("import fs\nfs.exi|sts(\"é\")", "fs.exists(path: string) -> bool");
        is("import fs as f\nf.|exists(p)", "fs.exists(path: string) -> bool");
        is("import random\nlet x = 1\nl|en(x)", &format!("@pure {}", stdlib().modules["builtins"].fns["len"][0].text));
        assert!(at("\"é\".upp|er()").is_some_and(|h| h.contains("string.upper() -> string")));
        assert!(at("xs.sort_|by(f)").is_some_and(|h| h.contains("list<T>.sort_by<K>(key: fn(T) -> K) -> list<T>")));
        is("import math\nmath.|pi", "math.pi: float");
        assert_eq!(at("fn len(x) { return x }\nl|en(1)"), None);
        assert_eq!(at("fs.exi|sts(p)"), None, "o módulo não foi importado");
        assert_eq!(at("|"), None);
    }

    #[test]
    fn ajuda_enquanto_se_escreve_a_chamada() {
        let at = |s: &str| {
            let (src, pos) = cursor(s);
            signature_help(&src, pos).map(|h| (h.signatures[0].params.clone(), h.active_parameter))
        };
        let split = vec!["from: string".to_string(), "to: string".to_string()];
        assert_eq!(at("fn main() { s.replace(|"), Some((split.clone(), 0)));
        assert_eq!(at("s.replace(\"a, (b\", |"), Some((split.clone(), 1)));
        assert_eq!(at("s.replace(f(1, 2), |) // )"), Some((split.clone(), 1)));
        assert_eq!(at("s.replace(to: |"), Some((split, 1)));
        assert_eq!(at("s.replace(\"a\", \"b\") |"), None);
        assert_eq!(at("xs.map(fn(x) { |"), None);
        let (src, pos) = cursor("xs.reduce(|");
        let help = signature_help(&src, pos).expect("reduce");
        assert!(help.signatures.iter().any(|s| s.params == ["f: fn(A, T) -> A", "init: A"]), "{help:?}");
    }

    #[test]
    fn sugestoes_depois_do_ponto() {
        let at = |s: &str| {
            let (src, pos) = cursor(s);
            members(&src, pos)
        };
        let has = |s: &str, n: &str| at(s).is_some_and(|m| m.iter().any(|i| i.label == n));
        assert!(has("import time\ntime.|", "Duration") && has("import time\ntime.Duration.|", "from_secs"));
        assert!(has("import math\nmath.p|", "pi") && !has("import math\nmath.p|", "push"));
        assert!(has("xs.|", "push") && has("f(x).|", "upper"));
        assert_eq!(at("le|"), None);
    }

    /// O nome de cada parâmetro da assinatura aparece no texto que se destaca.
    #[test]
    fn os_parametros_do_texto_sao_os_da_assinatura() {
        let groups = stdlib().modules.values().chain(stdlib().types.values());
        for sig in groups.flat_map(|g| g.fns.values().flatten()) {
            let texts = param_texts(sig);
            assert_eq!(texts.len(), sig.params.len(), "{}: {texts:?}", sig.text);
            for (t, p) in texts.iter().zip(&sig.params) {
                assert!(t.trim_start_matches('*').starts_with(p.name.as_str()), "{}: {t}", sig.text);
            }
        }
    }
}
