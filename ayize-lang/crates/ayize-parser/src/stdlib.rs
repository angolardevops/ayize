//! As assinaturas da biblioteca: o tipo de cada função e método nativo (AEP-0043, F3).
//!
//! Vivem aqui, em `stdlib/*.azi`, porque o verificador de tipos e o LSP não dependem do interpretador, que é
//! quem regista as funções. Um teste do interpretador falha se uma função registada não tiver assinatura, ou
//! se uma assinatura não tiver função; outro compara-as com as chamadas que os programas de teste fazem.
//!
//! O formato é o da linguagem, com uma declaração por linha:
//!
//! ```text
//! module fs                                  as funções de um módulo; `module builtins` são as globais
//! fn walk(path: string, follow_links?: bool) -> Result<list<string>, string>
//! type list<T>                               os métodos de um tipo
//! fn map<U>(f: fn(T) -> U) -> list<U>
//! let nome: string                           uma constante de um módulo, ou um campo de um struct
//! ```
//!
//! `x?: T` é opcional; `*xs: T` são os que vierem a mais; depois de um `*` só se passa por nome; `A | B` é um
//! tipo ou o outro; `named fn` é uma função que lê ela própria os argumentos com nome; `integer` é qualquer
//! inteiro e `number` qualquer número; `function` é uma função com quaisquer parâmetros. O mesmo nome duas
//! vezes são duas formas de chamar. Sem `->`, devolve `()`.
//!
//! Antes de cada função vai o efeito dela (AEP-0058): `@pure` não tem nenhum; `@mut` altera o valor sobre o
//! qual se chama; `@impure` tem outro. `@impure` antes de `module` ou `type` vale para todas as funções dele.
//! Uma função sem marca conta como impura, e o teste daqui falha: a verificação de `@pure` depende disto.

use crate::ast::Type;
use crate::Parser;
use ayize_lexer::Token;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    /// As alternativas de `A | B`.
    pub types: Vec<Type>,
    pub optional: bool,
    pub named_only: bool,
    pub variadic: bool,
}

/// O que uma função da biblioteca faz além de devolver um valor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Nada, a não ser o que fizerem as funções que recebe.
    Pure,
    /// Altera o valor sobre o qual se chama (`xs.push`).
    Mut,
    /// I/O, relógio, aleatoriedade, canais, ou estado que fica guardado.
    Impure,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sig {
    pub name: String,
    pub generics: Vec<String>,
    pub params: Vec<Param>,
    pub ret: Vec<Type>,
    /// `named fn`: a função nativa lê ela própria os argumentos com nome. Às outras, o runtime põe-nos na posição.
    pub reads_names: bool,
    pub effect: Effect,
    /// A linha tal como está escrita, sem o `fn`: é o que se mostra.
    pub text: String,
}

/// Um módulo, ou os métodos de um tipo.
#[derive(Debug, Default)]
pub struct Group {
    pub generics: Vec<String>,
    /// `@impure module …`: todas as funções dele o são.
    pub impure: bool,
    /// Cada nome tem uma ou mais formas de chamar.
    pub fns: BTreeMap<String, Vec<Sig>>,
    /// As constantes de um módulo, ou os campos de um struct.
    pub lets: BTreeMap<String, Const>,
}

/// Uma constante ou um campo.
#[derive(Debug, Clone, PartialEq)]
pub struct Const {
    pub ty: Type,
    /// `nome: tipo`, como está escrito.
    pub text: String,
}

impl Group {
    /// `list<T>`: o nome com os parâmetros de tipo.
    pub fn title(&self, name: &str) -> String {
        if self.generics.is_empty() { name.to_string() } else { format!("{name}<{}>", self.generics.join(", ")) }
    }

    /// O efeito de `name`, o pior das suas formas de chamar. `None` se não existe.
    pub fn effect(&self, name: &str) -> Option<Effect> {
        let sigs = self.fns.get(name)?;
        Some(sigs.iter().map(|s| s.effect).max_by_key(|e| *e as u8).unwrap_or(Effect::Impure))
    }
}

#[derive(Debug, Default)]
pub struct Stdlib {
    pub modules: BTreeMap<String, Group>,
    pub types: BTreeMap<String, Group>,
}

/// O que `integer` abrevia numa assinatura. `number` são estes, `float` e `f32`.
const INTEGER: &[&str] = &["int", "i8", "i16", "i32", "u8", "u16", "u32", "u64"];

const FILES: &[(&str, &str)] = &[
    ("core.azi", include_str!("stdlib/core.azi")),
    ("system.azi", include_str!("stdlib/system.azi")),
    ("data.azi", include_str!("stdlib/data.azi")),
    ("numeric.azi", include_str!("stdlib/numeric.azi")),
    ("models.azi", include_str!("stdlib/models.azi")),
];

/// As assinaturas de toda a biblioteca. Uma linha mal escrita fica de fora, e o teste daqui aponta-a.
pub fn stdlib() -> &'static Stdlib {
    static LIB: OnceLock<Stdlib> = OnceLock::new();
    LIB.get_or_init(|| read(FILES).0)
}

/// O que se leu, e os erros (`ficheiro:linha: mensagem`).
fn read(files: &[(&str, &str)]) -> (Stdlib, Vec<String>) {
    let (mut lib, mut errors) = (Stdlib::default(), Vec::new());
    for (file, src) in files {
        // O grupo aberto: `(é um tipo, nome)`.
        let mut open = (false, String::new());
        for (i, line) in src.lines().map(str::trim).enumerate() {
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            if let Err(m) = declaration(line, &mut lib, &mut open) {
                errors.push(format!("{file}:{}: {m}", i + 1));
            }
        }
    }
    (lib, errors)
}

/// O nome no início de `s`, e o resto. À mão porque um método pode chamar-se como uma palavra reservada.
fn word(s: &str) -> Result<(&str, &str), String> {
    let s = s.trim_start();
    let end = s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(s.len());
    if end == 0 || s.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(format!("expected a name at `{s}`"));
    }
    Ok(s.split_at(end))
}

fn declaration(line: &str, lib: &mut Stdlib, open: &mut (bool, String)) -> Result<(), String> {
    let (effect, line) = match line.split_once(' ') {
        Some(("@pure", l)) => (Some(Effect::Pure), l),
        Some(("@mut", l)) => (Some(Effect::Mut), l),
        Some(("@impure", l)) => (Some(Effect::Impure), l),
        _ => (None, line),
    };
    let (reads_names, line) = line.strip_prefix("named ").map_or((false, line), |l| (true, l));
    let (kind, rest) = word(line)?;
    let (mut name, mut rest) = word(rest)?;
    // `module time.Duration`: um módulo dentro de outro.
    if kind == "module" {
        let full = line[kind.len()..].trim();
        (name, rest) = full.split_at(full.find([' ', '<']).unwrap_or(full.len()));
    }
    let toks = ayize_lexer::tokenize(rest).map_err(|e| e.message())?;
    let mut p = Parser::new(toks).with_src(rest);
    match kind {
        "module" | "type" => {
            *open = (kind == "type", name.to_string());
            let generics = p.generic_names().map_err(|e| e.msg)?;
            let map = if open.0 { &mut lib.types } else { &mut lib.modules };
            if effect.is_some_and(|e| e != Effect::Impure) {
                return Err(format!("only `@impure` applies to the whole of `{name}`"));
            }
            let group = Group { generics, impure: effect.is_some(), ..Group::default() };
            if map.insert(open.1.clone(), group).is_some() {
                return Err(format!("`{name}` is declared twice"));
            }
        }
        "fn" | "let" => {
            let map = if open.0 { &mut lib.types } else { &mut lib.modules };
            let group = map.get_mut(&open.1).ok_or("a declaration outside a `module` or a `type`")?;
            if kind == "fn" {
                let mut sig = p.signature(name, format!("{name}{rest}"), rest).map_err(|e| e.msg)?;
                sig.reads_names = reads_names;
                sig.effect = match (effect, group.impure) {
                    (Some(e), false) => e,
                    (None, true) => Effect::Impure,
                    (Some(_), true) => return Err(format!("`{name}` is already marked by its `@impure` group")),
                    // Fica lá, como impura: sem ela, o verificador de tipos perdia a função.
                    (None, false) => {
                        group.fns.entry(name.to_string()).or_default().push(sig);
                        return Err(format!("`{name}` has no effect mark (`@pure`, `@mut` or `@impure`)"));
                    }
                };
                group.fns.entry(name.to_string()).or_default().push(sig);
            } else {
                p.expect(Token::Colon).map_err(|e| e.msg)?;
                let ty = p.parse_type().map_err(|e| e.msg)?;
                group.lets.insert(name.to_string(), Const { ty, text: format!("{name}{rest}") });
            }
        }
        _ => return Err(format!("unknown declaration `{kind}`")),
    }
    if p.at_end() { Ok(()) } else { Err(format!("unexpected text after `{name}`")) }
}

/// O parâmetro que recebe cada argumento, pela ordem deles: `None` é um argumento por posição, `Some` o nome
/// de um passado por nome. O erro diz o que está a mais ou a menos.
pub fn place<'s>(label: &str, sig: &'s Sig, args: &[Option<&str>]) -> Result<Vec<&'s Param>, String> {
    let rest = sig.params.iter().find(|p| p.variadic);
    let count = |n: usize| match n {
        0 => format!("`{label}` takes no arguments, got {}", args.len()),
        _ => format!("`{label}` expects {n} argument(s), got {}", args.len()),
    };
    let mut placed: Vec<&Param> = Vec::with_capacity(args.len());
    for (i, arg) in args.iter().enumerate() {
        let p = match arg {
            None => sig.params.get(i).filter(|p| !p.named_only).or(rest).ok_or_else(|| {
                let most = sig.params.iter().filter(|p| !p.named_only).count();
                if sig.params.len() > most {
                    format!("`{label}` takes at most {most} argument(s) by position: {}", sig.text)
                } else if sig.params.iter().any(|p| p.optional) {
                    format!("`{label}` expects at most {most} argument(s), got {}", args.len())
                } else {
                    count(most)
                }
            })?,
            Some(n) => match sig.params.iter().find(|p| p.name == *n && !p.variadic) {
                Some(p) if placed.iter().any(|q| q.name == *n) => {
                    return Err(format!("`{label}` got `{}` twice", p.name));
                }
                Some(p) => p,
                // `func.partial(f, k: v)`
                None => rest.filter(|_| sig.reads_names).ok_or_else(|| {
                    let names: Vec<&str> = sig.params.iter().map(|p| p.name.as_str()).collect();
                    if names.is_empty() {
                        return format!("`{label}` takes no arguments, got `{n}`");
                    }
                    format!("`{label}` has no parameter `{n}` (parameters: {})", names.join(", "))
                })?,
            },
        };
        placed.push(p);
    }
    let absent = |p: &Param| !p.variadic && !placed.iter().any(|q| q.name == p.name);
    match sig.params.iter().find(|p| !p.optional && absent(p)) {
        Some(_) if sig.params.iter().all(|p| !p.optional && !p.variadic) && args.iter().all(Option::is_none) => {
            // Como numa função do utilizador.
            let missing: Vec<&str> = sig.params.iter().filter(|p| absent(p)).map(|p| p.name.as_str()).collect();
            return Err(format!("{} (missing: {})", count(sig.params.len()), missing.join(", ")));
        }
        Some(p) => return Err(format!("`{label}` is missing the argument `{}`: {}", p.name, sig.text)),
        None => {}
    }
    // Quem lê por posição não tem como saber que falta um do meio.
    if !sig.reads_names {
        let last = sig.params.iter().rposition(|p| !absent(p)).unwrap_or(0);
        if let Some(p) = sig.params[..last].iter().find(|p| absent(p)) {
            return Err(format!("`{label}` needs `{}` too, before `{}`: {}", p.name, sig.params[last].name, sig.text));
        }
    }
    Ok(placed)
}

impl Parser {
    /// `<T, U>`, se houver.
    fn generic_names(&mut self) -> Result<Vec<String>, crate::ParseError> {
        Ok(self.parse_type_params()?.into_iter().map(|t| t.name).collect())
    }

    fn union(&mut self) -> Result<Vec<Type>, crate::ParseError> {
        let mut ts = Vec::new();
        loop {
            let named = |names: &[&str]| names.iter().map(|n| Type::Named(n.to_string())).collect::<Vec<_>>();
            match self.parse_type()? {
                Type::Named(n) if n == "integer" => ts.extend(named(INTEGER)),
                Type::Named(n) if n == "number" => ts.extend(named(INTEGER).into_iter().chain(named(&["float", "f32"]))),
                t => ts.push(t),
            }
            if !self.eat(&Token::Pipe) {
                return Ok(ts);
            }
        }
    }

    fn signature(&mut self, name: &str, text: String, src: &str) -> Result<Sig, crate::ParseError> {
        let generics = self.generic_names()?;
        self.expect(Token::LParen)?;
        let (mut params, mut named_only) = (Vec::new(), false);
        while self.peek() != Some(&Token::RParen) {
            let star = self.eat(&Token::Star);
            if star && matches!(self.peek(), Some(Token::Comma | Token::RParen)) {
                named_only = true;
            } else {
                // Pelo texto: um parâmetro pode chamar-se `model` ou `type`.
                let at = self.cur_span();
                self.advance();
                let param = src.get(at).unwrap_or_default().to_string();
                if word(&param).map_or(true, |(_, rest)| !rest.is_empty()) {
                    return Err(self.error_prev("expected a parameter name"));
                }
                let optional = self.eat(&Token::Question);
                self.expect(Token::Colon)?;
                params.push(Param { name: param, types: self.union()?, optional, named_only, variadic: star });
            }
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) { self.union()? } else { vec![Type::Tuple(Vec::new())] };
        Ok(Sig { name: name.to_string(), generics, params, ret, reads_names: false, effect: Effect::Impure, text })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Um tipo que uma assinatura devolve tem de se poder escrever numa anotação (E0617).
    #[test]
    fn os_tipos_das_assinaturas_podem_escrever_se() {
        use crate::builtin_types::{PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS};
        let known = [PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS, &["list", "set", "chan"]].concat();
        let missing: Vec<_> = stdlib().types.keys().filter(|t| !known.contains(&t.as_str())).collect();
        assert!(missing.is_empty(), "faltam em builtin_types.rs: {missing:?}");
    }

    #[test]
    fn as_declaracoes_leem_se_todas() {
        let (lib, errors) = read(FILES);
        assert!(errors.is_empty(), "{}", errors.join("\n"));
        assert!(!lib.modules.is_empty() && !lib.types.is_empty());
    }

    #[test]
    fn le_o_formato() {
        let src = "@impure module m\nfn f(a: int | string, b?: float, *, model?: list<int>) -> Result<int, string>\nfn g(*xs: dyn)\nlet pi: float\n\
                   type caixa<T>\n@pure fn map<U>(f: fn(T) -> U) -> U | ()";
        let (lib, errors) = read(&[("t", src)]);
        assert_eq!(errors, Vec::<String>::new());
        let f = &lib.modules["m"].fns["f"][0];
        let seen: Vec<_> = f.params.iter().map(|p| (p.name.as_str(), p.types.len(), p.optional, p.named_only)).collect();
        assert_eq!(seen, [("a", 2, false, false), ("b", 1, true, false), ("model", 1, true, true)]);
        let g = &lib.modules["m"].fns["g"][0];
        assert!(g.params[0].variadic && g.ret == [Type::Tuple(Vec::new())]);
        assert_eq!((lib.types["caixa"].generics.len(), lib.types["caixa"].fns["map"][0].ret.len()), (1, 2));
        assert_eq!((lib.modules["m"].effect("f"), lib.types["caixa"].effect("map")), (Some(Effect::Impure), Some(Effect::Pure)));
        for bad in [
            "fn f()",
            "@impure module m\nfn f(1: int)",
            "@impure module m\nfn f() -> ",
            "@impure module m\nfn f() x",
            "module m\nmodule m",
            "module m\nfn f()",
            "@pure module m",
            "@impure module m\n@pure fn f()",
        ] {
            assert_eq!(read(&[("t", bad)]).1.len(), 1, "{bad}");
        }
    }
}
