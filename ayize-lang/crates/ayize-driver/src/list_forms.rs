//! As formas que devolvem uma **lista de bytes** (AEP-0041 F3): `s.bytes()`, `bytes(s)` e
//! `io.read_bytes(p)`. Um só sítio decide quais são certas e como se reescrevem, para que o
//! aviso W0028 (`analyse`) e o `ayize fix` nunca discordem.
//!
//! Só conta o que é CERTO. `x.bytes()` também é um método de `QTensor` (e pode ser o de um
//! struct do utilizador), por isso exige-se que `x` seja uma string conhecida: um literal, ou
//! um nome que o typeck prova ser `str` e que nunca é reatribuído (o runtime verifica a
//! anotação no `let` e nos parâmetros, não nas atribuições). O resto não dá aviso.
//!
//! A reescrita nunca muda o programa: onde quem recebe aceita `bytes`, fica `s.to_bytes()`;
//! em qualquer outro sítio fica `s.to_bytes().to_list()`, que é a mesma lista.

use ayize_lexer::{tokenize, Span, Token};
use ayize_parser::ast::Program;
use ayize_parser::Parser;
use std::collections::HashSet;

/// Uma substituição do intervalo de bytes `span` por `text`.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub span: Span,
    pub text: String,
}

/// Uma forma que devolve uma lista de bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct ListForm {
    /// A expressão inteira na fonte.
    pub span: Span,
    /// Como se escreve com `bytes` (para a mensagem).
    pub from: &'static str,
    pub to: &'static str,
    /// Os edits que a migram; vazio = tem de ser feito à mão.
    pub edits: Vec<Edit>,
}

/// As formas certas de `src`, por ordem de posição. Erra se a fonte não lexa/parseia.
/// Corre na stack grande, como `analyse`.
pub fn list_forms(src: &str) -> Result<Vec<ListForm>, String> {
    let s = src.to_string();
    crate::on_big_stack("analysis", move || list_forms_inner(&s))
}

fn list_forms_inner(src: &str) -> Result<Vec<ListForm>, String> {
    let toks = tokenize(src).map_err(|e| format!("a fonte não lexa: {e:?}"))?;
    let prog = Parser::new(toks.clone()).parse_script().map_err(|e| format!("a fonte não parseia: {e:?}"))?;
    let strs = ayize_typeck::str_bytes_receivers(&prog);
    Ok(find(&toks, &prog, &strs))
}

/// `list_forms` sobre tokens e AST já feitos; `strs` são os spans dos nomes que o typeck
/// provou serem `str` em `nome.bytes()`.
pub(crate) fn find(toks: &[(Token, Span)], prog: &Program, strs: &[Span]) -> Vec<ListForm> {
    let c = Cx::new(toks, prog);
    let strs: HashSet<usize> = strs.iter().map(|s| s.start).collect();
    let builtin = !c.rebound("bytes") && !prog.imports.iter().any(|i| i.binding == "bytes");
    let mut out = Vec::new();
    for i in 0..toks.len() {
        if !matches!(c.at(i + 1), Some(Token::LParen)) {
            continue;
        }
        match c.ident(i) {
            // `x.bytes()`
            Some("bytes") if c.is(i.wrapping_sub(1), &Token::Dot) && i >= 2 => {
                if !c.is(i + 2, &Token::RParen) {
                    continue;
                }
                let r = i - 2;
                let known = match &toks[r].0 {
                    Token::Str(_) => true,
                    Token::Ident(n) => strs.contains(&toks[r].1.start) && !c.reassigned(n),
                    _ => false,
                };
                if known {
                    let tail = if c.takes_bytes(r, i + 2) { ")" } else { ").to_list()" };
                    out.push(ListForm {
                        span: toks[r].1.start..toks[i + 2].1.end,
                        from: "s.bytes()",
                        to: "s.to_bytes()",
                        edits: vec![c.edit(i, i, "to_bytes"), c.edit(i + 2, i + 2, tail)],
                    });
                }
            }
            // `bytes(x)`, a função embutida: só aceita uma string.
            Some("bytes") if builtin && !c.is(i.wrapping_sub(1), &Token::Fn) => {
                let Some(close) = c.close_of(i + 1) else { continue };
                let arg = i + 2..close;
                if arg.is_empty() || c.has_comma(arg.clone()) {
                    continue;
                }
                let simple = c.is_postfix_chain(arg);
                let edits = if simple || c.parens_are_safe(i) {
                    let (open, shut) = if simple { ("", "") } else { ("(", ")") };
                    let list = if c.takes_bytes(i, close) { "" } else { ".to_list()" };
                    vec![c.edit(i, i + 1, open), c.edit(close, close, &format!("{shut}.to_bytes(){list}"))]
                } else {
                    Vec::new()
                };
                out.push(ListForm {
                    span: toks[i].1.start..toks[close].1.end,
                    from: "bytes(s)",
                    to: "s.to_bytes()",
                    edits,
                });
            }
            // `io.read_bytes(p)`: migrar pede `import bytes`, por isso é à mão.
            Some("read_bytes") if i >= 2 && c.module_before(i) == Some("io") => {
                let Some(close) = c.close_of(i + 1) else { continue };
                out.push(ListForm {
                    span: toks[i - 2].1.start..toks[close].1.end,
                    from: "io.read_bytes(p)",
                    to: "bytes.read(p)",
                    edits: Vec::new(),
                });
            }
            _ => {}
        }
    }
    out
}

struct Cx<'a> {
    toks: &'a [(Token, Span)],
    prog: &'a Program,
    /// Ver `rebound`, `reassigned` e `module_before`. Calculados uma vez: procurá-los em
    /// cada forma tornava o `check` quadrático num ficheiro grande.
    rebound: HashSet<&'a str>,
    reassigned: HashSet<&'a str>,
    bare: HashSet<&'a str>,
    fns: HashSet<&'a str>,
}

impl<'a> Cx<'a> {
    fn new(toks: &'a [(Token, Span)], prog: &'a Program) -> Self {
        let mut c = Cx {
            toks,
            prog,
            rebound: HashSet::new(),
            reassigned: HashSet::new(),
            bare: HashSet::new(),
            fns: HashSet::new(),
        };
        let mut import_toks = HashSet::new();
        for im in &prog.imports {
            let from = toks.partition_point(|t| t.1.start < im.span.start);
            import_toks.extend((from..toks.len()).take_while(|k| toks[*k].1.start < im.span.end));
        }
        for (i, (t, _)) in toks.iter().enumerate() {
            let Token::Ident(name) = t else { continue };
            let name = name.as_str();
            let prev = i.checked_sub(1).map(|p| &toks[p].0);
            let next = toks.get(i + 1).map(|t| &t.0);
            if prev == Some(&Token::Fn) {
                c.fns.insert(name);
            }
            if prev == Some(&Token::Dot) {
                continue;
            }
            if next != Some(&Token::LParen) || prev == Some(&Token::Fn) {
                c.rebound.insert(name);
            }
            if next == Some(&Token::Eq) && !matches!(prev, Some(Token::Let | Token::Mut)) {
                c.reassigned.insert(name);
            }
            if next != Some(&Token::Dot) && !import_toks.contains(&i) {
                c.bare.insert(name);
            }
        }
        c
    }

    fn at(&self, i: usize) -> Option<&Token> {
        self.toks.get(i).map(|t| &t.0)
    }
    fn is(&self, i: usize, t: &Token) -> bool {
        self.at(i) == Some(t)
    }
    fn ident(&self, i: usize) -> Option<&str> {
        match self.at(i) {
            Some(Token::Ident(s)) => Some(s),
            _ => None,
        }
    }
    fn edit(&self, from: usize, to: usize, text: &str) -> Edit {
        Edit { span: self.toks[from].1.start..self.toks[to].1.end, text: text.into() }
    }

    /// `name` aparece como outra coisa que não uma chamada (`name(…)`) ou um membro
    /// (`.name`): pode ser uma ligação que esconde a função embutida. Conservador.
    fn rebound(&self, name: &str) -> bool {
        self.rebound.contains(name)
    }

    /// `name = …` em qualquer ponto (fora do `let` que o declara).
    fn reassigned(&self, name: &str) -> bool {
        self.reassigned.contains(name)
    }

    /// O módulo da stdlib em `m.<nome i>`, se `m` é um import e nada o esconde.
    fn module_before(&self, i: usize) -> Option<&str> {
        if i < 2 || !self.is(i - 1, &Token::Dot) || (i > 2 && self.is(i - 3, &Token::Dot)) {
            return None;
        }
        let m = self.ident(i - 2)?;
        let imp = self.prog.imports.iter().find(|imp| imp.binding == m)?;
        // Um uso sem `.` a seguir, fora da linha do import, pode ser uma ligação local.
        let hidden = self.bare.contains(m);
        if hidden { None } else { Some(&imp.module) }
    }

    /// O índice do `)` que fecha o `(` em `open`.
    fn close_of(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for i in open..self.toks.len() {
            match self.toks[i].0 {
                Token::LParen | Token::LBracket | Token::LBrace => depth += 1,
                Token::RParen | Token::RBracket | Token::RBrace => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Os índices de `r` que não estão dentro de parênteses, `[]` ou `{}` (os próprios
    /// delimitadores contam como fora).
    fn top_level(&self, r: std::ops::Range<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        for i in r {
            match self.toks[i].0 {
                Token::LParen | Token::LBracket | Token::LBrace => {
                    if depth == 0 {
                        out.push(i);
                    }
                    depth += 1;
                }
                Token::RParen | Token::RBracket | Token::RBrace => depth -= 1,
                _ if depth == 0 => out.push(i),
                _ => {}
            }
        }
        out
    }

    fn has_comma(&self, r: std::ops::Range<usize>) -> bool {
        self.top_level(r).iter().any(|i| self.is(*i, &Token::Comma))
    }

    /// `nome`, `"lit"`, `a.b(c)[d]?`: aceita `.to_bytes()` no fim sem parênteses.
    fn is_postfix_chain(&self, r: std::ops::Range<usize>) -> bool {
        matches!(self.at(r.start), Some(Token::Ident(_) | Token::Str(_)))
            && self.top_level(r.start + 1..r.end).iter().all(|i| {
                matches!(
                    self.toks[*i].0,
                    Token::Dot | Token::Ident(_) | Token::LParen | Token::LBracket | Token::Question
                )
            })
    }

    /// Trocar o token `i` por `(` não o cola à expressão anterior como uma chamada
    /// (`foo\n(a + b)` é `foo(a + b)`): só depois de um token que pede um operando.
    fn parens_are_safe(&self, i: usize) -> bool {
        i > 0
            && matches!(
                self.toks[i - 1].0,
                Token::Eq
                    | Token::LParen
                    | Token::LBracket
                    | Token::Comma
                    | Token::Colon
                    | Token::Return
                    | Token::In
                    | Token::Plus
                    | Token::EqEq
                    | Token::NotEq
                    | Token::FatArrow
            )
    }

    /// `true` se quem recebe a expressão `[first, last]` trata `bytes` e a lista por igual:
    /// `for x in E {`, `E.len()`, ou o argumento inteiro de uma função que aceita `bytes`.
    fn takes_bytes(&self, first: usize, last: usize) -> bool {
        if self.is(last + 1, &Token::Dot) {
            return self.ident(last + 2) == Some("len")
                && self.is(last + 3, &Token::LParen)
                && self.is(last + 4, &Token::RParen);
        }
        if first >= 3
            && self.is(last + 1, &Token::LBrace)
            && self.is(first - 1, &Token::In)
            && self.ident(first - 2).is_some()
            && self.is(first - 3, &Token::For)
        {
            return true;
        }
        if first == 0
            || !matches!(self.toks[first - 1].0, Token::LParen | Token::Comma)
            || !matches!(self.at(last + 1), Some(Token::RParen | Token::Comma))
        {
            return false;
        }
        // Recua até ao `(` da chamada, contando os argumentos.
        let (mut depth, mut nth, mut open) = (0i32, 0usize, None);
        for i in (0..first).rev() {
            match self.toks[i].0 {
                Token::RParen | Token::RBracket | Token::RBrace => depth += 1,
                Token::LParen if depth == 0 => {
                    open = Some(i);
                    break;
                }
                Token::LBracket | Token::LBrace if depth == 0 => return false,
                Token::LParen | Token::LBracket | Token::LBrace => depth -= 1,
                Token::Comma if depth == 0 => nth += 1,
                _ => {}
            }
        }
        let Some(f) = open.and_then(|o| o.checked_sub(1)) else { return false };
        let Some(name) = self.ident(f) else { return false };
        let member = f > 0 && self.is(f - 1, &Token::Dot);
        if !member {
            return name == "from_bytes" && !self.rebound("from_bytes");
        }
        match self.module_before(f) {
            Some("hash") => {
                nth == 0 && matches!(name, "sha256" | "sha256_hex" | "sha512" | "sha512_hex")
                    || nth <= 1 && matches!(name, "hmac_sha256" | "hmac_sha256_hex")
            }
            Some("encoding") => nth == 0 && matches!(name, "base64_encode" | "hex_encode"),
            Some("io") => nth == 1 && name == "write_bytes",
            Some(_) => false,
            // Os sockets do `net`: na stdlib só eles têm `send`/`send_to`. Um ficheiro que
            // defina um método com esse nome fica de fora.
            None => {
                nth == 0
                    && matches!(name, "send" | "send_to")
                    && self.prog.imports.iter().any(|i| i.module == "net")
                    && !self.fns.contains(name)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(src: &str) -> String {
        let mut edits: Vec<Edit> = list_forms(src).unwrap().into_iter().flat_map(|f| f.edits).collect();
        edits.sort_by_key(|e| std::cmp::Reverse(e.span.start));
        let mut out = src.to_string();
        for e in edits {
            out.replace_range(e.span, &e.text);
        }
        list_forms(&out).expect("o resultado parseia");
        out
    }

    /// Reescreve `stmt` dentro de um `main` que importa `hash`, `net`, `io` e tem `s: str`.
    fn stmt(stmt: &str) -> String {
        let pre = "import hash\nimport io\nimport net\nfn f(s: str, c, k, x) {\n";
        let out = fixed(&format!("{pre}{stmt}\n}}\n"));
        out[pre.len()..out.len() - 3].to_string()
    }

    #[test]
    fn so_o_que_e_certo_e_uma_forma() {
        let n = |body: &str| {
            list_forms(&format!("import io\nfn f(s: str, q) {{\n{body}\n}}\n")).unwrap().len()
        };
        assert_eq!(n("return s.bytes()"), 1);
        assert_eq!(n("return \"a${q}\".bytes()"), 1);
        assert_eq!(n("let t = \"a\"\nreturn t.bytes()"), 1);
        assert_eq!(n("return bytes(q)"), 1);
        assert_eq!(n("return io.read_bytes(s)"), 1);
        // receptor desconhecido (QTensor, struct do utilizador): nada.
        assert_eq!(n("return q.bytes()"), 0);
        assert_eq!(n("return q.s.bytes()"), 0);
        // o nome pode já não ser uma string.
        assert_eq!(n("let mut t = \"a\"\nt = q\nreturn t.bytes()"), 0);
        // numa closure o `s` pode ser outro.
        assert_eq!(n("return fn(s) => s.bytes()"), 0);
        // `bytes` escondido.
        assert_eq!(n("let bytes = q\nreturn bytes(s)"), 0);
        assert_eq!(list_forms("import bytes\nfn f(s) { return bytes.from(s) }\n").unwrap().len(), 0);
        assert_eq!(list_forms("fn bytes(s) { return s }\nfn f(s) { return bytes(s) }\n").unwrap().len(), 0);
        // `io` escondido.
        assert_eq!(list_forms("import io\nfn f(io, p) { return io.read_bytes(p) }\n").unwrap().len(), 0);
    }

    #[test]
    fn onde_bytes_serve_fica_to_bytes() {
        assert_eq!(stmt("hash.sha256_hex(s.bytes())"), "hash.sha256_hex(s.to_bytes())");
        assert_eq!(stmt("hash.hmac_sha256(k, \"a\".bytes())"), "hash.hmac_sha256(k, \"a\".to_bytes())");
        assert_eq!(stmt("io.write_bytes(\"p\", bytes(s))?"), "io.write_bytes(\"p\", s.to_bytes())?");
        assert_eq!(stmt("c.send(s.bytes(), k)?"), "c.send(s.to_bytes(), k)?");
        assert_eq!(stmt("for b in s.bytes() { print(b) }"), "for b in s.to_bytes() { print(b) }");
        assert_eq!(stmt("return s.bytes().len()"), "return s.to_bytes().len()");
        assert_eq!(stmt("return from_bytes(bytes(s))?"), "return from_bytes(s.to_bytes())?");
    }

    #[test]
    fn no_resto_fica_a_mesma_lista() {
        assert_eq!(stmt("let l = s.bytes()"), "let l = s.to_bytes().to_list()");
        assert_eq!(stmt("return s.bytes() == x"), "return s.to_bytes().to_list() == x");
        assert_eq!(stmt("return s.bytes()[0]"), "return s.to_bytes().to_list()[0]");
        assert_eq!(stmt("c.f(bytes(s))"), "c.f(s.to_bytes().to_list())");
        assert_eq!(stmt("hash.sha256([s.bytes()])"), "hash.sha256([s.to_bytes().to_list()])");
        assert_eq!(stmt("if x in s.bytes() { print(x) }"), "if x in s.to_bytes().to_list() { print(x) }");
        // um `send` do utilizador pode querer a lista.
        let src = "import net\nstruct F { a: int }\nimpl F { fn send(self, l) { return l.map(fn(b) => b) } }\nfn g(f, s: str) { net.dial(\"a\")\nreturn f.send(s.bytes()) }\n";
        assert!(fixed(src).contains("f.send(s.to_bytes().to_list())"));
    }

    #[test]
    fn argumentos_compostos_e_aninhados() {
        assert_eq!(stmt("let l = bytes(s + \"a\")"), "let l = (s + \"a\").to_bytes().to_list()");
        assert_eq!(stmt("c.send(bytes(x[\"k\"].trim()))"), "c.send(x[\"k\"].trim().to_bytes())");
        assert_eq!(
            stmt("c.send(bytes(from_bytes(s.bytes())?))"),
            "c.send(from_bytes(s.to_bytes())?.to_bytes())"
        );
        // `print\n(a + b)` seria uma chamada: fica por fazer à mão.
        assert_eq!(stmt("k\nbytes(s + \"a\")"), "k\nbytes(s + \"a\")");
    }

    #[test]
    fn e_idempotente() {
        let src = "import hash\nfn f(s: str) {\n    let l = bytes(s)\n    return hash.sha256(s.bytes())\n}\n";
        let once = fixed(src);
        assert_eq!(fixed(&once), once);
        assert!(list_forms(&once).unwrap().is_empty());
    }
}
