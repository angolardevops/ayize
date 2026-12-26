//! Assinaturas completas (AEP-0043, F4): uma função com nome e um método dizem o tipo de cada parâmetro e do
//! que devolvem, e um campo de struct o seu (E0622). Assim, um erro de tipo aparece na função que o tem, e
//! não em quem a chama. Sem `->`, a função não devolve nada.

use crate::diag::Diagnostic;
use ayize_lexer::Span;
use ayize_parser::ast::{Block, Expr, Field, Function, MethodKind, Param, Program, Stmt};
use ayize_parser::visit::{expr_parts, stmt_parts, Part};

const HINT: &str = "`ayize fix <file>` writes the types it can infer; `dyn` accepts any value";

/// As assinaturas incompletas de `prog`.
pub fn check_signatures(prog: &Program) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for f in &prog.functions {
        function(f, &mut out);
    }
    for s in &prog.structs {
        fields(&s.name, &s.fields, &s.name_span, &mut out);
    }
    for t in &prog.types {
        fields(&t.name, &t.fields, &t.name_span, &mut out);
        t.methods.iter().for_each(|m| function(m, &mut out));
    }
    for c in &prog.contracts {
        for m in &c.methods {
            params(&m.name, &m.params, &mut out);
        }
    }
    for b in &prog.impl_blocks {
        for (i, m) in b.methods.iter().enumerate() {
            // Um setter devolve o struct mudado, ou um `Result` com ele: a linguagem é que o usa.
            match b.kind(i) {
                MethodKind::Setter => params(&m.name, &m.params, &mut out),
                _ => function(m, &mut out),
            }
        }
    }
    out
}

fn incomplete(msg: String, at: &Span) -> Diagnostic {
    Diagnostic::error_span("E0622", msg, at).with_hint(HINT)
}

fn fields(owner: &str, fs: &[Field], at: &Span, out: &mut Vec<Diagnostic>) {
    for f in fs.iter().filter(|f| f.ty.is_none()) {
        out.push(incomplete(format!("field `{}` of `{owner}` has no type", f.name), at));
    }
}

fn params(name: &str, ps: &[Param], out: &mut Vec<Diagnostic>) {
    for p in ps.iter().filter(|p| p.ty.is_none() && !p.is_self()) {
        out.push(incomplete(format!("parameter `{}` of `{name}` has no type", p.name), &p.name_span));
    }
}

fn function(f: &Function, out: &mut Vec<Diagnostic>) {
    params(&f.name, &f.params, out);
    if f.ret.is_some() {
        return;
    }
    // Um só diagnóstico por função: o que falta é o mesmo.
    match gives(&f.body) {
        Some(Gives::Value(at)) => out.push(incomplete(
            format!("`{}` returns a value, but its signature has no `->`", f.name),
            if at.end > at.start { &at } else { &f.name_span },
        )),
        // Num `main` sem retorno, um `?` que falha termina o programa com esse erro.
        Some(Gives::Try(at)) if f.name != "main" => out.push(incomplete(
            format!("`{}` uses `?`, which returns the error, but its signature has no `->`", f.name),
            if at.end > at.start { &at } else { &f.name_span },
        )),
        _ => {}
    }
}

/// Como é que um corpo devolve alguma coisa.
#[derive(Debug, PartialEq)]
pub enum Gives {
    /// `return e`.
    Value(Span),
    /// `e?`, que devolve o erro.
    Try(Span),
}

/// O primeiro `return e` do corpo; se não houver, o primeiro `?`. Não entra em closures. `return nil` é o
/// mesmo que `return`.
pub fn gives(b: &Block) -> Option<Gives> {
    let mut found = None;
    block(b, &mut found);
    found
}

fn block(b: &Block, found: &mut Option<Gives>) {
    for s in b {
        match &s.node {
            _ if matches!(found, Some(Gives::Value(_))) => return,
            Stmt::Return(Some(e)) if *e != Expr::Nil => *found = Some(Gives::Value(s.span.clone())),
            node => stmt_parts(node, &mut |p| part(p, &s.span, found)),
        }
    }
}

fn part(p: Part<'_>, at: &Span, found: &mut Option<Gives>) {
    match p {
        Part::Block(b) => block(b, found),
        Part::Expr(Expr::Lambda { .. }) => {}
        Part::Expr(e) => {
            if matches!(e, Expr::Try { .. }) {
                found.get_or_insert(Gives::Try(at.clone()));
            }
            expr_parts(e, &mut |p| part(p, at, found));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_parser::Parser;

    fn msgs(src: &str) -> Vec<String> {
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).parse_script().unwrap();
        check_signatures(&prog).into_iter().map(|d| format!("{} {}", d.code, d.msg)).collect()
    }

    #[test]
    fn assinatura_completa_nao_da_nada() {
        for src in [
            "fn main() { print(1) }",
            "fn f(x: int) -> int { return x }",
            "fn f(x: int) { if x > 0 { return } print(x) return nil }",
            // O que um lambda devolve não é da função.
            "fn f() { let g = fn(x) => x g(1) }",
            "fn main() { let x = g()? print(x) }",
            "struct P { x: int } impl P { fn get(self) -> int { return self.x } @property fn d(self) -> int { return 2 } \
             @setter fn d(self, v: int) { return P { x: v } } }",
        ] {
            assert!(msgs(src).is_empty(), "{src}: {:?}", msgs(src));
        }
    }

    #[test]
    fn o_que_falta_e_e0622() {
        assert_eq!(
            msgs("fn f(x, y: int) { return x }"),
            ["E0622 parameter `x` of `f` has no type", "E0622 `f` returns a value, but its signature has no `->`"]
        );
        assert_eq!(msgs("fn f() { if true { for x in [1] { return x } } }").len(), 1);
        assert_eq!(msgs("fn f() { let x = g()? print(x) }"), ["E0622 `f` uses `?`, which returns the error, but its signature has no `->`"]);
        assert_eq!(msgs("struct P { x } fn main() { }"), ["E0622 field `x` of `P` has no type"]);
        assert_eq!(msgs("contract C { fn f(self, x) -> int } fn main() { }"), ["E0622 parameter `x` of `f` has no type"]);
        assert_eq!(msgs("fn main() { return 1 }").len(), 1);
    }
}
