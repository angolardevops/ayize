//! O avaliador tree-walking.

use crate::env::{assign, child, lookup, Env};
use crate::value::Value;
use ayeze_parser::ast::{BinOp, Block, Expr, Stmt, UnOp};
use std::rc::Rc;

/// Sinal de fluxo de controlo (não é um erro de verdade).
pub enum Flow {
    Normal,
    Return(Value),
}

pub fn eval_expr(e: &Expr, env: &Env) -> Value {
    match e {
        Expr::Int(n) => Value::Int(*n),
        Expr::Float(f) => Value::Float(*f),
        Expr::Str(s) => Value::Str(Rc::new(s.clone())),
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Ident(n) => lookup(env, n).unwrap_or(Value::Nil),
        Expr::Unary { op, expr } => apply_unop(op, eval_expr(expr, env)),
        Expr::Binary { op, left, right } => {
            let l = eval_expr(left, env);
            let r = eval_expr(right, env);
            apply_binop(op, l, r)
        }
        Expr::Call { callee, args } => {
            let f = eval_expr(callee, env);
            let argv: Vec<Value> = args.iter().map(|a| eval_expr(a, env)).collect();
            call(f, argv)
        }
        Expr::Index { base, index } => {
            let b = eval_expr(base, env);
            let i = eval_expr(index, env);
            match (b, i) {
                (Value::List(xs), Value::Int(idx)) => {
                    xs.borrow().get(idx as usize).cloned().unwrap_or(Value::Nil)
                }
                _ => Value::Nil,
            }
        }
        Expr::Await { expr } => eval_expr(expr, env), // no modo síncrono, await é transparente
        Expr::Try { expr } => eval_expr(expr, env),   // simplificado nesta fase
        Expr::Field { .. } => Value::Nil,
    }
}

/// Chama uma closure ou função nativa.
pub fn call(f: Value, args: Vec<Value>) -> Value {
    match f {
        Value::Closure { params, body, env } => {
            let local = child(&env);
            for (p, a) in params.iter().zip(args) {
                local.borrow_mut().define(p, a);
            }
            match exec_block(&body, &local) {
                Flow::Return(v) => v,
                Flow::Normal => Value::Nil,
            }
        }
        Value::Native(nf) => nf(&args),
        _ => Value::Nil,
    }
}

/// Executa um bloco, respeitando `return`, `if`, `for` e `defer`.
pub fn exec_block(block: &Block, env: &Env) -> Flow {
    let mut deferred: Vec<&Expr> = Vec::new();
    let mut result = Flow::Normal;

    'outer: for stmt in block {
        match stmt {
            Stmt::Let { name, value, .. } => {
                let v = eval_expr(value, env);
                env.borrow_mut().define(name, v);
            }
            Stmt::Assign { name, value } => {
                let v = eval_expr(value, env);
                assign(env, name, v);
            }
            Stmt::Return(opt) => {
                let v = opt.as_ref().map(|e| eval_expr(e, env)).unwrap_or(Value::Nil);
                result = Flow::Return(v);
                break 'outer; // sai, mas os defers ainda correm
            }
            Stmt::If { cond, then_block, else_block } => {
                let take = matches!(eval_expr(cond, env), Value::Bool(true));
                let branch = if take { Some(then_block) } else { else_block.as_ref() };
                if let Some(b) = branch {
                    let scope = child(env);
                    if let Flow::Return(v) = exec_block(b, &scope) {
                        result = Flow::Return(v);
                        break 'outer;
                    }
                }
            }
            Stmt::For { var, iter, body } => {
                if let Value::List(items) = eval_expr(iter, env) {
                    let snapshot: Vec<Value> = items.borrow().clone();
                    for item in snapshot {
                        let scope = child(env);
                        scope.borrow_mut().define(var, item);
                        if let Flow::Return(v) = exec_block(body, &scope) {
                            result = Flow::Return(v);
                            break 'outer;
                        }
                    }
                }
            }
            Stmt::Defer(e) => deferred.push(e), // empilha (LIFO)
            Stmt::Spawn(e) => {
                eval_expr(e, env); // no modo síncrono, corre imediatamente
            }
            Stmt::Expr(e) => {
                eval_expr(e, env);
            }
        }
    }

    for e in deferred.into_iter().rev() {
        eval_expr(e, env); // LIFO ao sair do bloco
    }
    result
}

fn apply_unop(op: &UnOp, v: Value) -> Value {
    match (op, v) {
        (UnOp::Neg, Value::Int(n)) => Value::Int(-n),
        (UnOp::Neg, Value::Float(f)) => Value::Float(-f),
        (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
        _ => Value::Nil,
    }
}

fn apply_binop(op: &BinOp, l: Value, r: Value) -> Value {
    use BinOp::*;
    use Value::*;
    match (l, r) {
        (Int(a), Int(b)) => match op {
            Add => Int(a + b),
            Sub => Int(a - b),
            Mul => Int(a * b),
            Div => Int(if b != 0 { a / b } else { 0 }),
            Mod => Int(if b != 0 { a % b } else { 0 }),
            Pow => Int(a.pow(b.max(0) as u32)),
            Eq => Bool(a == b),
            Ne => Bool(a != b),
            Lt => Bool(a < b),
            Gt => Bool(a > b),
            Le => Bool(a <= b),
            Ge => Bool(a >= b),
            _ => Nil,
        },
        (Float(a), Float(b)) => match op {
            Add => Float(a + b),
            Sub => Float(a - b),
            Mul => Float(a * b),
            Div => Float(a / b),
            Lt => Bool(a < b),
            Gt => Bool(a > b),
            Le => Bool(a <= b),
            Ge => Bool(a >= b),
            Eq => Bool(a == b),
            Ne => Bool(a != b),
            _ => Nil,
        },
        (Bool(a), Bool(b)) => match op {
            And => Bool(a && b),
            Or => Bool(a || b),
            Eq => Bool(a == b),
            Ne => Bool(a != b),
            _ => Nil,
        },
        (Str(a), Str(b)) => match op {
            Add => Str(Rc::new(format!("{a}{b}"))),
            Eq => Bool(a == b),
            Ne => Bool(a != b),
            _ => Nil,
        },
        _ => Nil,
    }
}
