//! As partes directas de um statement e de uma expressão, pela ordem da fonte. Quem percorre a árvore
//! decide onde entra (uma closure, por exemplo, é outra função).

use crate::ast::{Block, CallArg, Expr, InterpPart, SelectOp, Stmt};

#[derive(Debug, Clone, Copy)]
pub enum Part<'a> {
    Expr(&'a Expr),
    Block(&'a Block),
}

type Visit<'a, 'f> = &'f mut dyn FnMut(Part<'a>);

pub fn stmt_parts<'a>(s: &'a Stmt, f: Visit<'a, '_>) {
    use Part::{Block as B, Expr as E};
    match s {
        Stmt::Let { value: e, .. }
        | Stmt::LetPat { value: e, .. }
        | Stmt::Assign { value: e, .. }
        | Stmt::Return(Some(e))
        | Stmt::Expr(e)
        | Stmt::Defer(e)
        | Stmt::Spawn(e) => f(E(e)),
        Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        Stmt::SetField { object: a, value: b, .. }
        | Stmt::CompoundAssign { target: a, value: b, .. }
        | Stmt::Send { chan: a, value: b } => {
            f(E(a));
            f(E(b));
        }
        Stmt::SetIndex { base, index, value } => [base, index, value].into_iter().for_each(|e| f(E(e))),
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { chan, .. } => f(E(chan)),
                    SelectOp::Send { chan, value } => {
                        f(E(chan));
                        f(E(value));
                    }
                }
                f(B(&c.body));
            }
            default.iter().for_each(|b| f(B(b)));
        }
        Stmt::If { cond: e, then_block, else_block } | Stmt::IfLet { expr: e, then_block, else_block, .. } => {
            f(E(e));
            f(B(then_block));
            else_block.iter().for_each(|b| f(B(b)));
        }
        Stmt::For { iter: e, body, .. } | Stmt::While { cond: e, body } => {
            f(E(e));
            f(B(body));
        }
        Stmt::Loop { body } => f(B(body)),
        Stmt::Match { scrutinee, arms } => {
            f(E(scrutinee));
            for a in arms {
                a.guard.iter().for_each(|g| f(E(g)));
                f(B(&a.body));
            }
        }
    }
}

pub fn expr_parts<'a>(e: &'a Expr, f: Visit<'a, '_>) {
    use Part::{Block as B, Expr as E};
    match e {
        Expr::If { cond, then_block, else_block } => {
            f(E(cond));
            f(B(then_block));
            else_block.iter().for_each(|b| f(B(b)));
        }
        Expr::Match { scrutinee, arms } => {
            f(E(scrutinee));
            for a in arms {
                a.guard.iter().for_each(|g| f(E(g)));
                f(B(&a.body));
            }
        }
        Expr::Train { model, config, .. } => {
            f(E(model));
            config.iter().for_each(|(_, e)| f(E(e)));
        }
        Expr::Infer { model: a, input: b, .. }
        | Expr::Embed { model: a, input: b }
        | Expr::Binary { left: a, right: b, .. }
        | Expr::Range { start: a, end: b, .. }
        | Expr::Index { base: a, index: b } => {
            f(E(a));
            f(E(b));
        }
        Expr::Unary { expr: e, .. }
        | Expr::Try { expr: e }
        | Expr::Recv(e)
        | Expr::Go(e)
        | Expr::Spawn(e)
        | Expr::Field { base: e, .. } => f(E(e)),
        Expr::MakeChan(e) => e.iter().for_each(|e| f(E(e))),
        Expr::Call { callee, args } => {
            f(E(callee));
            args.iter().for_each(|a| f(E(CallArg::expr(a))));
        }
        Expr::List(xs) | Expr::Tuple(xs) | Expr::SetLit(xs) => xs.iter().for_each(|e| f(E(e))),
        Expr::ListComp { expr, iter, cond, .. } => {
            f(E(expr));
            f(E(iter));
            cond.iter().for_each(|c| f(E(c)));
        }
        Expr::Map(kvs) => kvs.iter().for_each(|(k, v)| {
            f(E(k));
            f(E(v));
        }),
        Expr::Interp(parts) => parts.iter().for_each(|p| {
            if let InterpPart::Expr(e, _) = p {
                f(E(e));
            }
        }),
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| f(E(b)));
            fields.iter().for_each(|(_, e)| f(E(e)));
        }
        Expr::Slice { base, start, end, .. } => {
            f(E(base));
            start.iter().chain(end).for_each(|e| f(E(e)));
        }
        Expr::MultiIndex { base, items } => {
            f(E(base));
            items.iter().flat_map(|i| i.exprs()).for_each(|e| f(E(e)));
        }
        Expr::Lambda { body, .. } => f(B(body)),
        Expr::Ident(..)
        | Expr::Int(_)
        | Expr::Big(_)
        | Expr::Spelled(..)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bytes(_)
        | Expr::Bool(_)
        | Expr::Nil => {}
    }
}
