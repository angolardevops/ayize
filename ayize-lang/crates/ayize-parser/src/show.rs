//! O texto de uma expressão, para uma mensagem de erro: `f(2) == 5`.
//!
//! PORQUÊ não o do formatter: esse escreve código que se volta a ler, com as linhas todas. Aqui é uma linha,
//! e um bloco (`fn`, `if`, `match`) fica `{ … }`.

use crate::ast::{BinOp, CallArg, Expr, InterpPart, Pattern, Subscript, UnOp};
use crate::fmtspec::quote;

pub fn expr(e: &Expr) -> String {
    at(e, 0)
}

const POSTFIX: u8 = 19;
const PREFIX: u8 = 14;

pub fn symbol(op: &BinOp) -> &'static str {
    power(op).0
}

/// O operador, e a força com que liga.
fn power(op: &BinOp) -> (&'static str, u8) {
    match op {
        BinOp::Pipe => ("|>", 1),
        BinOp::Or => ("||", 3),
        BinOp::And => ("&&", 5),
        BinOp::Eq => ("==", 7),
        BinOp::Ne => ("!=", 7),
        BinOp::Lt => ("<", 7),
        BinOp::Gt => (">", 7),
        BinOp::Le => ("<=", 7),
        BinOp::Ge => (">=", 7),
        BinOp::In => ("in", 7),
        BinOp::BitOr => ("|", 8),
        BinOp::BitXor => ("^", 9),
        BinOp::BitAnd => ("&", 10),
        BinOp::Shl => ("<<", 11),
        BinOp::Shr => (">>", 11),
        BinOp::Add => ("+", 13),
        BinOp::Sub => ("-", 13),
        BinOp::Mul => ("*", 15),
        BinOp::Div => ("/", 15),
        BinOp::Mod => ("%", 15),
        BinOp::MatMul => ("@", 15),
        BinOp::Pow => ("**", 17),
    }
}

/// `e`, com parêntesis se ligar com menos força do que `min`.
fn at(e: &Expr, min: u8) -> String {
    let wrap = |s: String, own: u8| if own < min { format!("({s})") } else { s };
    let list = |xs: &[Expr]| xs.iter().map(expr).collect::<Vec<_>>().join(", ");
    match e {
        Expr::Int(n) => n.to_string(),
        Expr::Big(n) => n.to_string(),
        Expr::Spelled(text, _) => text.clone(),
        Expr::Float(x) => format!("{x:?}"),
        Expr::Str(s) => quote(s),
        Expr::Bytes(b) => format!("b\"{}\"", crate::ast::escape_bytes(b)),
        Expr::Interp(parts) => {
            let mut out = String::from("\"");
            for p in parts {
                match p {
                    InterpPart::Text(t) => {
                        let t = quote(t);
                        out.push_str(&t[1..t.len() - 1]);
                    }
                    InterpPart::Expr(e, None) => out.push_str(&format!("${{{}}}", expr(e))),
                    InterpPart::Expr(e, Some(f)) => out.push_str(&format!("${{{}:{}}}", expr(e), f.raw)),
                }
            }
            out + "\""
        }
        Expr::Bool(b) => b.to_string(),
        Expr::Nil => "nil".into(),
        Expr::Ident(n, _) => n.to_string(),
        Expr::Unary { op, expr } => {
            let sign = match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
                UnOp::BitNot => "~",
            };
            wrap(format!("{sign}{}", at(expr, 18)), PREFIX)
        }
        Expr::Binary { op, left, right } => {
            let (sign, own) = power(op);
            wrap(format!("{} {sign} {}", at(left, own), at(right, own + 1)), own)
        }
        Expr::Range { start, end, inclusive } => {
            wrap(format!("{}{}{}", at(start, 4), if *inclusive { "..=" } else { ".." }, at(end, 4)), 2)
        }
        Expr::Call { callee, args } => {
            let args: Vec<String> = args
                .iter()
                .map(|a| match a {
                    CallArg::Positional(e) => expr(e),
                    CallArg::Named(n, e) => format!("{n}: {}", expr(e)),
                })
                .collect();
            format!("{}({})", at(callee, POSTFIX), args.join(", "))
        }
        Expr::Lambda { params, body, .. } => {
            let params: Vec<&str> = params.iter().map(|p| p.as_str()).collect();
            let body = match body.first().map(|s| &s.node) {
                Some(crate::ast::Stmt::Return(Some(e))) if body.len() == 1 && !body.tail => format!("=> {}", expr(e)),
                _ => "{ … }".into(),
            };
            wrap(format!("fn({}) {body}", params.join(", ")), 0)
        }
        Expr::Index { base, index } => format!("{}[{}]", at(base, POSTFIX), expr(index)),
        Expr::Slice { base, start, end, inclusive } => format!("{}[{}]", at(base, POSTFIX), span(start, end, *inclusive)),
        Expr::MultiIndex { base, items } => {
            let items: Vec<String> = items
                .iter()
                .map(|i| match i {
                    Subscript::At(e) => expr(e),
                    Subscript::Span { start, end, inclusive } => span(start, end, *inclusive),
                })
                .collect();
            format!("{}[{}]", at(base, POSTFIX), items.join(", "))
        }
        Expr::List(xs) => format!("[{}]", list(xs)),
        Expr::SetLit(xs) => format!("set{{{}}}", list(xs)),
        Expr::Tuple(xs) if xs.len() == 1 => format!("({},)", list(xs)),
        Expr::Tuple(xs) => format!("({})", list(xs)),
        Expr::ListComp { map, expr: item, pattern: p, iter, cond } => {
            let cond = cond.as_ref().map_or(String::new(), |c| format!(" if {}", expr(c)));
            let tail = format!("for {} in {}{cond}", pattern(p), expr(iter));
            match item.as_ref() {
                Expr::Tuple(kv) if *map && kv.len() == 2 => format!("{{{}: {} {tail}}}", expr(&kv[0]), expr(&kv[1])),
                item => format!("[{} {tail}]", expr(item)),
            }
        }
        Expr::Map(pairs) => {
            let pairs: Vec<String> = pairs.iter().map(|(k, v)| format!("{}: {}", expr(k), expr(v))).collect();
            format!("{{{}}}", pairs.join(", "))
        }
        Expr::Field { base, name } => format!("{}.{name}", at(base, POSTFIX)),
        Expr::Try { expr } => format!("{}?", at(expr, POSTFIX)),
        Expr::StructLit { name, base, fields } => {
            let base = base.iter().map(|b| format!("..{}", expr(b)));
            let fields: Vec<String> = base.chain(fields.iter().map(|(k, v)| format!("{k}: {}", expr(v)))).collect();
            format!("{name} {{ {} }}", fields.join(", "))
        }
        Expr::MakeChan(cap) => format!("chan({})", cap.as_ref().map_or(String::new(), |c| expr(c))),
        Expr::Recv(e) => wrap(format!("<- {}", at(e, 17)), PREFIX),
        Expr::Go(e) => wrap(format!("spawn go {}", at(e, 17)), PREFIX),
        Expr::Spawn(e) => wrap(format!("spawn {}", at(e, 17)), PREFIX),
        Expr::If { cond, .. } => format!("if {} {{ … }}", expr(cond)),
        Expr::Match { scrutinee, .. } => format!("match {} {{ … }}", expr(scrutinee)),
        Expr::Train { model, .. } => format!("train {} {{ … }}", at(model, 18)),
        Expr::Infer { model, input, .. } => wrap(format!("infer {} on {}", at(model, 18), expr(input)), 0),
        Expr::Embed { model, input } => wrap(format!("embed {} on {}", at(model, 18), expr(input)), 0),
    }
}

/// `a..b`, com qualquer dos lados em falta.
fn span(start: &Option<Box<Expr>>, end: &Option<Box<Expr>>, inclusive: bool) -> String {
    let side = |e: &Option<Box<Expr>>| e.as_ref().map_or(String::new(), |e| at(e, 4));
    format!("{}{}{}", side(start), if inclusive { "..=" } else { ".." }, side(end))
}

/// O padrão de uma compreensão. Os que não são nomes nem tuplos ficam abreviados.
fn pattern(p: &Pattern) -> String {
    match p {
        Pattern::Wildcard => "_".into(),
        Pattern::Binding(n) => n.to_string(),
        Pattern::Tuple(ps) => format!("({})", ps.iter().map(pattern).collect::<Vec<_>>().join(", ")),
        _ => "…".into(),
    }
}

#[cfg(test)]
mod tests {
    use crate::Parser;

    /// O texto lê-se de volta como a mesma expressão, com os parêntesis que fazem falta e só esses.
    #[test]
    fn o_texto_e_o_da_expressao() {
        for src in [
            "f(2) == 5",
            "(a + b) * c != a + b * c",
            "a - (b - c) < a - b - c",
            "!(a && b) || c",
            "(-x).abs() >= -x.abs()",
            "xs[1..n] == [1, 2, (3, \"a\\n\")]",
            "p.nome == \"olá ${nome + 1}\"",
            "{\"a\": 1} == m.get(\"a\", default: nil)",
            "xs.map(fn(x) => x + 1).len() == 3",
            "[x * 2 for x in xs if x > 1] == ys",
            "a in set{1, 2}",
            "{k: v + 1 for (k, v) in m} == t[1, ..2]",
            "\"${x:.2f}\" == \"\\$1\"",
            "T { ..p, a: 1 } == p",
            "T { a: 1, b: g()? } == t",
            "(1,) == t",
        ] {
            let e = Parser::new(ayize_lexer::tokenize(src).expect("lex")).parse_expr(0).expect(src);
            assert_eq!(super::expr(&e), src);
        }
    }

    #[test]
    fn um_bloco_fica_abreviado() {
        let e = Parser::new(ayize_lexer::tokenize("f(fn(x) { print(x) }) == 1").expect("lex")).parse_expr(0).expect("parse");
        assert_eq!(super::expr(&e), "f(fn(x) { … }) == 1");
    }
}
