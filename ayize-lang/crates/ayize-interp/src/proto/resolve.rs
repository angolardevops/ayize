//! Nomes → índices. Comum aos dois motores: cada variável local tem um lugar fixo no frame da função, e
//! cada função de topo um número. O lugar de um bloco que acabou volta a ser usado pelo seguinte.

use crate::value::Value;
use ayize_parser::ast::{BinOp, Block, CallArg, Expr, Function, Program, Stmt, Type};
use std::rc::Rc;

pub enum E {
    Const(Value),
    Local(u16),
    Bin(BinOp, Box<E>, Box<E>),
    And(Box<E>, Box<E>),
    Or(Box<E>, Box<E>),
    Call(u16, Vec<E>),
    Print(Vec<E>),
    Method(Rc<str>, Box<E>, Vec<E>),
    Index(Box<E>, Box<E>),
    List(Vec<E>),
}

pub enum S {
    Set(u16, E),
    SetIndex(E, E, E),
    Expr(E),
    Ret(Option<E>),
    If(E, Vec<At>, Vec<At>),
    While(E, Vec<At>),
    /// `for slot in lo..hi`; `slot + 1` é o contador e `slot + 2` o limite.
    Range(u16, E, E, Vec<At>),
    /// `for slot in itens`.
    Each(u16, E, Vec<At>),
}

/// Um statement e a sua linha.
pub struct At(pub u32, pub S);

pub struct F {
    pub name: Rc<str>,
    pub checks: Vec<Check>,
    pub ret: Check,
    pub slots: u16,
    pub body: Vec<At>,
}

pub struct P {
    pub fns: Vec<F>,
    pub main: u16,
}

/// Uma anotação a verificar. As que o protótipo não sabe verificar recusam-se ao compilar.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Any,
    Int,
    Float,
    Bool,
}

impl Check {
    fn of(t: Option<&Type>) -> Result<Check, String> {
        Ok(match t {
            None => Check::Any,
            Some(Type::Named(n)) if n == "int" => Check::Int,
            Some(Type::Named(n)) if n == "float" => Check::Float,
            Some(Type::Named(n)) if n == "bool" => Check::Bool,
            Some(t) => return Err(format!("prototype: unsupported annotation {t:?}")),
        })
    }

    #[inline(always)]
    pub fn ok(self, v: &Value) -> bool {
        matches!((self, v), (Check::Any, _) | (Check::Int, Value::Int(_)) | (Check::Float, Value::Float(_)) | (Check::Bool, Value::Bool(_)))
    }
}

struct Scope<'a> {
    fns: &'a [Function],
    vars: Vec<(String, u16)>,
    next: u16,
    max: u16,
}

pub fn program(p: &Program) -> Result<P, String> {
    let fns = p.functions.iter().map(|f| function(f, &p.functions)).collect::<Result<Vec<_>, _>>()?;
    let main = p.functions.iter().position(|f| f.name == "main").ok_or("prototype: no `main`")? as u16;
    Ok(P { fns, main })
}

fn function(f: &Function, fns: &[Function]) -> Result<F, String> {
    let mut sc = Scope { fns, vars: Vec::new(), next: 0, max: 0 };
    let mut checks = Vec::new();
    for p in &f.params {
        sc.declare(p.name.as_str());
        checks.push(Check::of(p.ty.as_ref())?);
    }
    let body = sc.block(&f.body)?;
    Ok(F { name: Rc::from(f.name.as_str()), checks, ret: Check::of(f.ret.as_ref())?, slots: sc.max, body })
}

impl Scope<'_> {
    fn declare(&mut self, name: &str) -> u16 {
        let s = self.reserve(1);
        self.vars.push((name.to_string(), s));
        s
    }

    fn reserve(&mut self, n: u16) -> u16 {
        let s = self.next;
        self.next += n;
        self.max = self.max.max(self.next);
        s
    }

    fn slot(&self, name: &str) -> Option<u16> {
        self.vars.iter().rev().find(|(n, _)| n == name).map(|(_, s)| *s)
    }

    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        let (vars, next) = (self.vars.len(), self.next);
        let r = f(self);
        self.vars.truncate(vars);
        self.next = next;
        r
    }

    fn block(&mut self, b: &Block) -> Result<Vec<At>, String> {
        self.scoped(|s| b.iter().map(|sp| Ok(At(sp.line, s.stmt(&sp.node)?))).collect())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<S, String> {
        Ok(match s {
            Stmt::Let { name, ty: None, value, .. } => {
                let v = self.expr(value)?;
                S::Set(self.declare(name.as_str()), v)
            }
            Stmt::Assign { name, value } => {
                let v = self.expr(value)?;
                S::Set(self.slot(name.as_str()).ok_or_else(|| format!("prototype: `{name}` is not a local"))?, v)
            }
            Stmt::SetIndex { base, index, value } => S::SetIndex(self.expr(base)?, self.expr(index)?, self.expr(value)?),
            Stmt::Expr(e) => S::Expr(self.expr(e)?),
            Stmt::Return(e) => S::Ret(e.as_ref().map(|e| self.expr(e)).transpose()?),
            Stmt::If { cond, then_block, else_block } => {
                let c = self.expr(cond)?;
                let t = self.block(then_block)?;
                let e = else_block.as_ref().map(|b| self.block(b)).transpose()?.unwrap_or_default();
                S::If(c, t, e)
            }
            Stmt::While { cond, body } => S::While(self.expr(cond)?, self.block(body)?),
            Stmt::For { vars, iter, body } if vars.len() == 1 => match iter {
                Expr::Range { start, end, inclusive: false } => {
                    let (lo, hi) = (self.expr(start)?, self.expr(end)?);
                    self.scoped(|s| {
                        let v = s.declare(vars[0].as_str());
                        s.reserve(2);
                        Ok(S::Range(v, lo, hi, s.block(body)?))
                    })?
                }
                e => {
                    let it = self.expr(e)?;
                    self.scoped(|s| {
                        let v = s.declare(vars[0].as_str());
                        s.reserve(2);
                        Ok(S::Each(v, it, s.block(body)?))
                    })?
                }
            },
            s => return Err(format!("prototype: unsupported statement {s:?}")),
        })
    }

    fn args(&mut self, args: &[CallArg]) -> Result<Vec<E>, String> {
        args.iter()
            .map(|a| match a {
                CallArg::Positional(e) => self.expr(e),
                CallArg::Named(..) => Err("prototype: no named arguments".to_string()),
            })
            .collect()
    }

    fn expr(&mut self, e: &Expr) -> Result<E, String> {
        Ok(match e {
            Expr::Int(n) => E::Const(Value::Int(*n)),
            Expr::Float(f) => E::Const(Value::Float(*f)),
            Expr::Bool(b) => E::Const(Value::Bool(*b)),
            Expr::Nil => E::Const(Value::Nil),
            Expr::Ident(n, _) => E::Local(self.slot(n.as_str()).ok_or_else(|| format!("prototype: `{n}` is not a local"))?),
            Expr::Binary { op, left, right } => {
                let (l, r) = (Box::new(self.expr(left)?), Box::new(self.expr(right)?));
                match op {
                    BinOp::And => E::And(l, r),
                    BinOp::Or => E::Or(l, r),
                    BinOp::Pipe | BinOp::In | BinOp::MatMul | BinOp::Pow => return Err(format!("prototype: unsupported operator {op:?}")),
                    op => E::Bin(op.clone(), l, r),
                }
            }
            Expr::Call { callee, args } => match callee.as_ref() {
                Expr::Ident(n, _) if self.slot(n.as_str()).is_none() => {
                    let args = self.args(args)?;
                    match self.fns.iter().position(|f| f.name == n.as_str()) {
                        Some(i) if self.fns[i].params.len() == args.len() => E::Call(i as u16, args),
                        None if n.as_str() == "print" => E::Print(args),
                        _ => return Err(format!("prototype: cannot call `{n}`")),
                    }
                }
                Expr::Field { base, name } => {
                    let b = self.expr(base)?;
                    E::Method(Rc::from(name.as_str()), Box::new(b), self.args(args)?)
                }
                c => return Err(format!("prototype: cannot call {c:?}")),
            },
            Expr::Index { base, index } => E::Index(Box::new(self.expr(base)?), Box::new(self.expr(index)?)),
            Expr::List(xs) => E::List(xs.iter().map(|x| self.expr(x)).collect::<Result<_, _>>()?),
            e => return Err(format!("prototype: unsupported expression {e:?}")),
        })
    }
}
