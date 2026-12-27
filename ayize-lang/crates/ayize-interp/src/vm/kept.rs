//! Porque é que uma chamada recursiva gasta pilha: o que a nota do E0522 diz (AEP-0059).

use ayize_parser::ast::{BinOp, Block, CallArg, Expr, InterpPart, Stmt};

/// O que falta fazer ao resultado da primeira chamada de `name` a si própria que não está em posição de
/// cauda. `None` se não se encontrar nenhuma.
pub(super) fn why(name: &str, body: &Block) -> Option<String> {
    block(name, body, true)
}

/// `tail`: o valor do bloco é o da função.
fn block(name: &str, b: &Block, tail: bool) -> Option<String> {
    let defers = b.iter().any(|s| matches!(s.node, Stmt::Defer(_)));
    b.iter().enumerate().find_map(|(i, s)| {
        let last = tail && i + 1 == b.len();
        match &s.node {
            Stmt::Return(Some(e)) if defers && calls(name, e) => Some("a `defer` runs after it".into()),
            Stmt::Return(Some(e)) => result(name, e),
            Stmt::Expr(e) if last && !defers => result(name, e).or_else(|| calls(name, e).then(after)),
            Stmt::Let { value, .. } | Stmt::LetPat { value, .. } | Stmt::Assign { value, .. } if calls(name, value) => {
                Some(operation(name, value).unwrap_or_else(after))
            }
            Stmt::Expr(e) if calls(name, e) => Some(operation(name, e).unwrap_or_else(after)),
            Stmt::If { cond, then_block, else_block } => operation_or(name, cond)
                .or_else(|| block(name, then_block, last))
                .or_else(|| block(name, else_block.as_ref()?, last)),
            Stmt::IfLet { expr, then_block, else_block, .. } => operation_or(name, expr)
                .or_else(|| block(name, then_block, last))
                .or_else(|| block(name, else_block.as_ref()?, last)),
            Stmt::Match { scrutinee, arms } => {
                operation_or(name, scrutinee).or_else(|| arms.iter().find_map(|a| block(name, &a.body, last)))
            }
            Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Loop { body } => block(name, body, false),
            _ => None,
        }
    })
}

fn after() -> String {
    "the function goes on after it".into()
}

/// Uma chamada em `e`, que não é o resultado da função.
fn operation_or(name: &str, e: &Expr) -> Option<String> {
    calls(name, e).then(|| operation(name, e).unwrap_or_else(after))
}

/// `e` é o resultado da função.
fn result(name: &str, e: &Expr) -> Option<String> {
    match e {
        Expr::If { cond, then_block, else_block } => operation_or(name, cond)
            .or_else(|| block(name, then_block, true))
            .or_else(|| block(name, else_block.as_ref()?, true)),
        Expr::Match { scrutinee, arms } => {
            operation_or(name, scrutinee).or_else(|| arms.iter().find_map(|a| block(name, &a.body, true)))
        }
        e => operation(name, e),
    }
}

/// O que `e` faz ao resultado de uma chamada a `name` que tem lá dentro.
fn operation(name: &str, e: &Expr) -> Option<String> {
    let inner = children(e);
    let at = inner.iter().position(|c| calls(name, c))?;
    // O mais de dentro: em `1 + n * f(n - 1)` é o `*`.
    if let Some(why) = operation(name, inner[at]) {
        return Some(why);
    }
    Some(match e {
        Expr::Binary { op: BinOp::Pipe, .. } | Expr::Call { .. } => "its result goes to another call".into(),
        Expr::Binary { op, .. } => format!("`{}` still needs its result", symbol(op)),
        Expr::Unary { .. } => "an operator still needs its result".into(),
        Expr::Try { .. } => "`?` still has to open its result".into(),
        Expr::List(_) | Expr::SetLit(_) | Expr::Tuple(_) | Expr::Map(_) | Expr::StructLit { .. } => {
            "its result goes into another value".into()
        }
        _ => after(),
    })
}

fn symbol(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::Pow => "**",
        BinOp::MatMul => "@",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        _ => "an operator",
    }
}

fn calls(name: &str, e: &Expr) -> bool {
    let me = |f: &Expr| match f {
        Expr::Ident(n, _) => n.as_str() == name,
        Expr::Field { name: n, .. } => n == name,
        _ => false,
    };
    match e {
        Expr::Call { callee, .. } if me(callee) => true,
        Expr::Binary { op: BinOp::Pipe, right, .. } if me(right) => true,
        e => children(e).into_iter().any(|c| calls(name, c)),
    }
}

/// As expressões que se avaliam para dar `e`. Os corpos dos lambdas ficam de fora: correm noutra chamada.
fn children(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Unary { expr, .. } | Expr::Try { expr } => vec![expr],
        Expr::Binary { left, right, .. } => vec![left, right],
        Expr::Index { base, index } => vec![base, index],
        Expr::Slice { base, start, end, .. } => {
            std::iter::once(base).chain([start, end].into_iter().flatten()).map(|e| e.as_ref()).collect()
        }
        Expr::MultiIndex { base, items } => std::iter::once(base.as_ref()).chain(items.iter().flat_map(|i| i.exprs())).collect(),
        Expr::Field { base, .. } => vec![base],
        Expr::Call { callee, args } => std::iter::once(callee.as_ref()).chain(args.iter().map(CallArg::expr)).collect(),
        Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => xs.iter().collect(),
        Expr::Map(kvs) => kvs.iter().flat_map(|(k, v)| [k, v]).collect(),
        Expr::StructLit { base, fields, .. } => base.iter().map(|b| b.as_ref()).chain(fields.iter().map(|(_, e)| e)).collect(),
        Expr::Interp(ps) => ps.iter().filter_map(|p| if let InterpPart::Expr(e, _) = p { Some(e) } else { None }).collect(),
        _ => Vec::new(),
    }
}
