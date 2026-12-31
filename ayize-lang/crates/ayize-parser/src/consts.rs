//! `const N = 3` (AEP-0048, §2): dobra cada constante num literal e troca cada uso do nome por ele.
//!
//! PORQUÊ no parser: depois desta passagem, um `const` é só um literal para todos os outros
//! passos. O `match` casa com ele como com `3`, um `for i in 0..N` tem um limite fixo, e o
//! `check`, o interpretador e o executável nativo não precisam de saber que as constantes
//! existem. Só o formatter vê o programa por dobrar (com [`crate::Parser::keep_spelling`]),
//! para reimprimir `N` e não `3`.
//!
//! A aritmética é a do runtime, medida nele: `/` e `%` de inteiros truncam como no Rust,
//! `int` com `float` dá `float`, um `%` de floats não existe, e um overflow ou uma divisão
//! por zero são o E0521 e o E0501, mas antes de o programa correr.
//!
//! Um nome de constante não pode ser reutilizado num `let`, num parâmetro ou num `for`
//! (E0629): `N` quer dizer uma coisa só no módulo todo.

use crate::ast::*;
use crate::name::Name;
use crate::ParseError;
use ayize_lexer::Span;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
enum Lit {
    Int(i64),
    /// Com o texto, que é o que um `decimal` lê: `const IVA = 0.14` tem de lá chegar exacto.
    Float(FloatLit),
    Bool(bool),
    Str(String),
}

/// O resultado de uma conta, por extenso: `0.1 + 0.2` não é `0.3`, e um `decimal` tem de o recusar (E0640) em vez de
/// ficar com o arredondamento.
fn computed(value: f64) -> Lit {
    let text = format!("{value:.1074}");
    let text = text.trim_end_matches('0');
    let text = if text.ends_with('.') { format!("{text}0") } else { text.to_string() };
    Lit::Float(FloatLit { value, text: text.into() })
}

impl Lit {
    fn expr(&self) -> Expr {
        match self {
            Lit::Int(n) => Expr::Int(*n),
            Lit::Float(x) => Expr::Float(x.clone()),
            Lit::Bool(b) => Expr::Bool(*b),
            Lit::Str(s) => Expr::Str(s.clone()),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Lit::Int(_) => "int",
            Lit::Float(_) => "float",
            Lit::Bool(_) => "bool",
            Lit::Str(_) => "string",
        }
    }
}

const NOT_CONST: &str = "a const is a literal (int, float, bool, string), another const, or operators and \
                         interpolation on them; for a list, a map or a call, use a function";

enum State {
    Todo,
    Busy,
    Done(Lit),
}

struct Folder<'a> {
    decls: &'a [ConstDecl],
    index: HashMap<&'a str, usize>,
    state: Vec<State>,
}

type R<T> = Result<T, String>;

fn err(code: &str, msg: impl std::fmt::Display) -> String {
    format!("{code}: {msg}")
}

impl Folder<'_> {
    fn constant(&mut self, i: usize) -> R<Lit> {
        match &self.state[i] {
            State::Done(l) => return Ok(l.clone()),
            State::Busy => {
                return Err(err("E0629", format!("const `{}` depends on itself", self.decls[i].name)));
            }
            State::Todo => {}
        }
        self.state[i] = State::Busy;
        let d = &self.decls[i];
        let lit = self.eval(&d.value)?;
        let lit = match (&d.ty, lit) {
            (None, l) => l,
            (Some(t), l) => {
                let want = match t {
                    Type::Named(n) => n.as_str(),
                    _ => "",
                };
                match (want, l) {
                    ("int" | "i64" | "isize", l @ Lit::Int(_)) => l,
                    ("float" | "f64", Lit::Int(n)) => computed(n as f64),
                    ("float" | "f64", l @ Lit::Float(_)) => l,
                    ("bool", l @ Lit::Bool(_)) => l,
                    ("string" | "str", l @ Lit::Str(_)) => l,
                    ("int" | "i64" | "isize" | "float" | "f64" | "bool" | "string" | "str", l) => {
                        return Err(err(
                            "E0629",
                            format!("const `{}` is declared `{want}`, but its value is {}", d.name, l.kind()),
                        ))
                    }
                    _ => return Err(err("E0629", format!("const `{}`: a const is int, float, bool or string", d.name))),
                }
            }
        };
        self.state[i] = State::Done(lit.clone());
        Ok(lit)
    }

    fn eval(&mut self, e: &Expr) -> R<Lit> {
        Ok(match e {
            Expr::Int(n) => Lit::Int(*n),
            Expr::Big(n) => return Err(err("E0521", format!("{n} does not fit in an int"))),
            Expr::Spelled(_, e) => return self.eval(e),
            Expr::Float(x) => Lit::Float(x.clone()),
            Expr::Bool(b) => Lit::Bool(*b),
            Expr::Str(s) => Lit::Str(s.clone()),
            Expr::Ident(n, _) => match self.index.get(n.as_str()) {
                Some(&j) => self.constant(j)?,
                None => return Err(err("E0629", format!("`{n}` is not a constant; {NOT_CONST}"))),
            },
            Expr::Unary { op, expr } => match (op, self.eval(expr)?) {
                (UnOp::Neg, Lit::Int(n)) => {
                    Lit::Int(n.checked_neg().ok_or_else(|| err("E0521", format!("integer overflow: -({n})")))?)
                }
                (UnOp::Neg, Lit::Float(x)) => {
                    let text = x.text.strip_prefix('-').map_or_else(|| format!("-{}", x.text), str::to_string);
                    Lit::Float(FloatLit { value: -x.value, text: text.into() })
                }
                (UnOp::Not, Lit::Bool(b)) => Lit::Bool(!b),
                (op, l) => return Err(err("E0629", format!("`{}` does not apply to {} in a const", unop(op), l.kind()))),
            },
            Expr::Binary { op, left, right } => {
                let (a, b) = (self.eval(left)?, self.eval(right)?);
                binary(op, a, b)?
            }
            Expr::Interp(parts) => {
                let mut out = String::new();
                for p in parts {
                    match p {
                        InterpPart::Text(t) => out.push_str(t),
                        InterpPart::Expr(e, None) => {
                            let l = self.eval(e)?;
                            out.push_str(&display(&l));
                        }
                        // `${N:03d}` numa constante dá o mesmo texto que daria ao correr (AEP-0048 §1).
                        InterpPart::Expr(e, Some(spec)) => {
                            let l = self.eval(e)?;
                            let text = display(&l);
                            let arg = match &l {
                                Lit::Int(n) => crate::fmtspec::Arg::Int(i128::from(*n)),
                                Lit::Float(x) => crate::fmtspec::Arg::Float(x.value),
                                Lit::Str(s) => crate::fmtspec::Arg::Str(s),
                                Lit::Bool(_) => crate::fmtspec::Arg::Other { display: text.clone(), debug: text, kind: "bool" },
                            };
                            out.push_str(&spec.apply(&arg).map_err(|m| err("E0531", m))?);
                        }
                    }
                }
                Lit::Str(out)
            }
            _ => return Err(err("E0629", NOT_CONST)),
        })
    }
}

/// O texto do `print`: `2.0` e não `2`, como o `display` do interpretador.
fn display(l: &Lit) -> String {
    match l {
        Lit::Int(n) => n.to_string(),
        Lit::Float(x) if x.value.is_finite() && x.value.fract() == 0.0 => format!("{:.1}", x.value),
        Lit::Float(x) => x.value.to_string(),
        Lit::Bool(b) => b.to_string(),
        Lit::Str(s) => s.clone(),
    }
}

fn unop(op: &UnOp) -> &'static str {
    match op {
        UnOp::Neg => "-",
        UnOp::Not => "!",
        UnOp::BitNot => "~",
    }
}

fn binop(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Pow => "**",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::MatMul => "@",
        BinOp::Pipe => "|>",
        BinOp::In => "in",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

fn binary(op: &BinOp, a: Lit, b: Lit) -> R<Lit> {
    use BinOp::*;
    use Lit::*;
    let overflow = |a: i64, b: i64| err("E0521", format!("integer overflow: {a} {} {b}", binop(op)));
    Ok(match (op, a, b) {
        (Add, Int(x), Int(y)) => Int(x.checked_add(y).ok_or_else(|| overflow(x, y))?),
        (Sub, Int(x), Int(y)) => Int(x.checked_sub(y).ok_or_else(|| overflow(x, y))?),
        (Mul, Int(x), Int(y)) => Int(x.checked_mul(y).ok_or_else(|| overflow(x, y))?),
        (Div | Mod, Int(x), Int(0)) => {
            let what = if *op == Div { "division" } else { "modulo" };
            return Err(err("E0501", format!("{what} by zero: {x} {} 0", binop(op))));
        }
        (Div, Int(x), Int(y)) => Int(x.checked_div(y).ok_or_else(|| overflow(x, y))?),
        (Mod, Int(x), Int(y)) => Int(x.checked_rem(y).ok_or_else(|| overflow(x, y))?),
        (Pow, Int(x), Int(y)) => {
            let e = u32::try_from(y).map_err(|_| {
                err("E0512", format!("negative exponent ({y}) in an integer power: use floats (e.g. 2.0 ** -1.0)"))
            })?;
            Int(x.checked_pow(e).ok_or_else(|| overflow(x, y))?)
        }
        (Add | Sub | Mul | Div | Pow, Int(x), Float(y)) => float_op(op, x as f64, y.value),
        (Add | Sub | Mul | Div | Pow, Float(x), Int(y)) => float_op(op, x.value, y as f64),
        (Add | Sub | Mul | Div | Pow, Float(x), Float(y)) => float_op(op, x.value, y.value),
        (Eq | Ne | Lt | Gt | Le | Ge, Int(x), Int(y)) => Bool(cmp(op, x.cmp(&y))),
        (Eq | Ne | Lt | Gt | Le | Ge, x @ (Int(_) | Float(_)), y @ (Int(_) | Float(_))) => {
            let f = |l: Lit| match l {
                Int(n) => n as f64,
                Float(x) => x.value,
                _ => 0.0,
            };
            let (x, y) = (f(x), f(y));
            Bool(match op {
                Eq => x == y,
                Ne => x != y,
                Lt => x < y,
                Gt => x > y,
                Le => x <= y,
                _ => x >= y,
            })
        }
        (Add, Str(x), Str(y)) => Str(x + &y),
        (Eq, Str(x), Str(y)) => Bool(x == y),
        (Ne, Str(x), Str(y)) => Bool(x != y),
        (Eq, Bool(x), Bool(y)) => Bool(x == y),
        (Ne, Bool(x), Bool(y)) => Bool(x != y),
        (And, Bool(x), Bool(y)) => Bool(x && y),
        (Or, Bool(x), Bool(y)) => Bool(x || y),
        (op, a, b) => {
            return Err(err(
                "E0629",
                format!("`{}` between {} and {} is not a constant operation", binop(op), a.kind(), b.kind()),
            ))
        }
    })
}

fn float_op(op: &BinOp, x: f64, y: f64) -> Lit {
    computed(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        BinOp::Div => x / y,
        _ => x.powf(y),
    })
}

fn cmp(op: &BinOp, o: std::cmp::Ordering) -> bool {
    use std::cmp::Ordering::*;
    match op {
        BinOp::Eq => o == Equal,
        BinOp::Ne => o != Equal,
        BinOp::Lt => o == Less,
        BinOp::Gt => o == Greater,
        BinOp::Le => o != Greater,
        _ => o != Less,
    }
}

/// Dobra as constantes de `prog` e troca cada uso por um literal. O erro vem já com o código
/// (`E0629: …`) e o sítio.
pub(crate) fn fold(prog: &mut Program) -> Result<(), ParseError> {
    if prog.consts.is_empty() {
        return Ok(());
    }
    let at = |span: &Span, msg: String| ParseError { msg, span: span.clone() };
    let mut index = HashMap::new();
    for (i, d) in prog.consts.iter().enumerate() {
        if index.insert(d.name.as_str(), i).is_some() {
            return Err(at(&d.name_span, err("E0629", format!("const `{}` is declared twice", d.name))));
        }
        let clash = prog.functions.iter().any(|f| f.name == d.name)
            || prog.structs.iter().any(|s| s.name == d.name)
            || prog.enums.iter().any(|e| e.name == d.name || e.variants.iter().any(|v| v.name == d.name))
            || prog.types.iter().any(|t| t.name == d.name)
            || prog.imports.iter().any(|m| m.binding == d.name);
        if clash {
            return Err(at(&d.name_span, err("E0629", format!("`{}` is already declared in this module", d.name))));
        }
    }
    let mut folder = Folder { decls: &prog.consts, index, state: prog.consts.iter().map(|_| State::Todo).collect() };
    let mut values = HashMap::new();
    for (i, d) in prog.consts.iter().enumerate() {
        let lit = folder.constant(i).map_err(|m| at(&d.name_span, m))?;
        values.insert(Name::new(&d.name), lit);
    }
    for d in &mut prog.consts {
        if let Some(l) = values.get(d.name.as_str()) {
            d.value = l.expr();
        }
    }
    let mut s = Subst { values: &values, span: 0..0 };
    let fns = prog
        .functions
        .iter_mut()
        .chain(prog.impl_blocks.iter_mut().flat_map(|b| b.methods.iter_mut()))
        .chain(prog.types.iter_mut().flat_map(|t| t.methods.iter_mut()));
    for f in fns {
        s.span = f.name_span.clone();
        s.function(f).map_err(|m| at(&s.span, m))?;
    }
    let fields = prog
        .models
        .iter_mut()
        .flat_map(|m| m.fields.iter_mut())
        .chain(prog.datasets.iter_mut().flat_map(|d| d.fields.iter_mut()))
        .chain(prog.checkpoints.iter_mut().flat_map(|c| c.fields.iter_mut()));
    for (_, e) in fields {
        s.expr(e).map_err(|m| at(&s.span, m))?;
    }
    for st in &mut prog.loose_stmts {
        s.span = st.span.clone();
        s.stmt(&mut st.node).map_err(|m| at(&s.span, m))?;
    }
    Ok(())
}

/// Troca cada uso de uma constante pelo seu literal, e recusa que o nome se volte a ligar.
struct Subst<'a> {
    values: &'a HashMap<Name, Lit>,
    span: Span,
}

impl Subst<'_> {
    fn bind(&self, n: &Name) -> R<()> {
        if self.values.contains_key(n.as_str()) {
            return Err(err("E0629", format!("`{n}` is a const of this module; use another name here")));
        }
        Ok(())
    }

    fn function(&mut self, f: &mut Function) -> R<()> {
        for p in &f.params {
            self.bind(&p.name)?;
        }
        self.block(Arc::make_mut(&mut f.body))
    }

    fn block(&mut self, b: &mut Block) -> R<()> {
        for st in &mut b.stmts {
            if st.span.end > st.span.start {
                self.span = st.span.clone();
            }
            self.stmt(&mut st.node)?;
        }
        Ok(())
    }

    fn assign(&self, n: &Name) -> R<()> {
        if self.values.contains_key(n.as_str()) {
            return Err(err("E0434", format!("cannot assign to const `{n}`")));
        }
        Ok(())
    }

    fn stmt(&mut self, s: &mut Stmt) -> R<()> {
        match s {
            Stmt::Let { name, value, .. } => {
                self.bind(name)?;
                self.expr(value)
            }
            Stmt::LetPat { pattern, value, .. } => {
                pattern.names().iter().try_for_each(|n| self.bind(n))?;
                self.expr(value)
            }
            Stmt::Assign { name, value } => {
                self.assign(name)?;
                self.expr(value)
            }
            Stmt::CompoundAssign { target, value, .. } => {
                if let Expr::Ident(n, _) = target {
                    self.assign(n)?;
                }
                self.expr(target)?;
                self.expr(value)
            }
            Stmt::SetField { object, value, .. } => {
                self.expr(object)?;
                self.expr(value)
            }
            Stmt::SetIndex { base, index, value } => {
                self.expr(base)?;
                self.expr(index)?;
                self.expr(value)
            }
            Stmt::Return(e) => e.as_mut().map_or(Ok(()), |e| self.expr(e)),
            Stmt::If { cond, then_block, else_block } => {
                self.expr(cond)?;
                self.block(then_block)?;
                else_block.as_mut().map_or(Ok(()), |b| self.block(b))
            }
            Stmt::IfLet { name, expr, then_block, else_block } => {
                self.bind(name)?;
                self.expr(expr)?;
                self.block(then_block)?;
                else_block.as_mut().map_or(Ok(()), |b| self.block(b))
            }
            Stmt::For { vars, iter, body } => {
                vars.iter().try_for_each(|n| self.bind(n))?;
                self.expr(iter)?;
                self.block(body)
            }
            Stmt::While { cond, body } => {
                self.expr(cond)?;
                self.block(body)
            }
            Stmt::Loop { body } => self.block(body),
            Stmt::Break | Stmt::Continue => Ok(()),
            Stmt::Match { scrutinee, arms } => {
                self.expr(scrutinee)?;
                self.arms(arms)
            }
            Stmt::Defer(e) | Stmt::Spawn(e) | Stmt::Expr(e) => self.expr(e),
            Stmt::Send { chan, value } => {
                self.expr(chan)?;
                self.expr(value)
            }
            Stmt::Select { cases, default } => {
                for c in cases {
                    match &mut c.op {
                        SelectOp::Recv { var, chan } => {
                            if let Some(v) = var {
                                self.bind(v)?;
                            }
                            self.expr(chan)?;
                        }
                        SelectOp::Send { chan, value } => {
                            self.expr(chan)?;
                            self.expr(value)?;
                        }
                    }
                    self.block(&mut c.body)?;
                }
                default.as_mut().map_or(Ok(()), |b| self.block(b))
            }
        }
    }

    fn arms(&mut self, arms: &mut [MatchArm]) -> R<()> {
        for a in arms {
            self.pattern(&mut a.pattern)?;
            a.guard.as_mut().map_or(Ok(()), |g| self.expr(g))?;
            self.block(&mut a.body)?;
        }
        Ok(())
    }

    /// Um nome de constante num padrão casa com o valor dela, como o literal.
    fn pattern(&self, p: &mut Pattern) -> R<()> {
        match p {
            Pattern::Binding(n) => {
                if let Some(l) = self.values.get(n.as_str()) {
                    *p = match l {
                        Lit::Int(v) => Pattern::Int(*v),
                        Lit::Str(s) => Pattern::Str(s.clone()),
                        Lit::Bool(b) => Pattern::Bool(*b),
                        Lit::Float(_) => {
                            return Err(err("E0629", format!("const `{n}` is a float, and a float is not a match pattern")))
                        }
                    };
                }
                Ok(())
            }
            // `N` com maiúscula lê-se como uma variante sem campos
            Pattern::Ctor(n, ps) if ps.is_empty() && self.values.contains_key(n.as_str()) => {
                let mut b = Pattern::Binding(Name::new(n));
                self.pattern(&mut b)?;
                *p = b;
                Ok(())
            }
            Pattern::Ctor(_, ps) | Pattern::Tuple(ps) | Pattern::Or(ps) => ps.iter_mut().try_for_each(|p| self.pattern(p)),
            Pattern::List { before, rest, after } => {
                before.iter_mut().chain(after).try_for_each(|p| self.pattern(p))?;
                rest.iter().flatten().try_for_each(|n| self.bind(n))
            }
            Pattern::Struct { fields, .. } => fields.iter_mut().try_for_each(|(_, p)| self.pattern(p)),
            Pattern::Int(_) | Pattern::Str(_) | Pattern::Bool(_) | Pattern::Wildcard | Pattern::Nil => Ok(()),
        }
    }

    fn exprs(&mut self, xs: &mut [Expr]) -> R<()> {
        xs.iter_mut().try_for_each(|e| self.expr(e))
    }

    fn expr(&mut self, e: &mut Expr) -> R<()> {
        match e {
            Expr::Ident(n, _) => {
                if let Some(l) = self.values.get(n.as_str()) {
                    *e = l.expr();
                }
                Ok(())
            }
            Expr::Int(_)
            | Expr::Big(_)
            | Expr::Spelled(..)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Bytes(_)
            | Expr::Bool(_)
            | Expr::Nil
            | Expr::MakeChan(None) => Ok(()),
            Expr::Range { start, end, .. } => {
                self.expr(start)?;
                self.expr(end)
            }
            Expr::Unary { expr, .. } | Expr::Try { expr } => self.expr(expr),
            Expr::Binary { left, right, .. } => {
                self.expr(left)?;
                self.expr(right)
            }
            Expr::Call { callee, args } => {
                self.expr(callee)?;
                for a in args {
                    match a {
                        CallArg::Positional(e) | CallArg::Named(_, e) => self.expr(e)?,
                    }
                }
                Ok(())
            }
            Expr::Lambda { params, body, .. } => {
                params.iter().try_for_each(|n| self.bind(n))?;
                self.block(Arc::make_mut(body))
            }
            Expr::Index { base, index } => {
                self.expr(base)?;
                self.expr(index)
            }
            Expr::MultiIndex { base, items } => {
                self.expr(base)?;
                for it in items {
                    match it {
                        Subscript::At(e) => self.expr(e)?,
                        Subscript::Span { start, end, .. } => {
                            start.as_deref_mut().map_or(Ok(()), |e| self.expr(e))?;
                            end.as_deref_mut().map_or(Ok(()), |e| self.expr(e))?;
                        }
                    }
                }
                Ok(())
            }
            Expr::Slice { base, start, end, .. } => {
                self.expr(base)?;
                start.as_deref_mut().map_or(Ok(()), |e| self.expr(e))?;
                end.as_deref_mut().map_or(Ok(()), |e| self.expr(e))
            }
            Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => self.exprs(xs),
            Expr::ListComp { expr, pattern, iter, cond, .. } => {
                pattern.names().iter().try_for_each(|n| self.bind(n))?;
                self.expr(expr)?;
                self.expr(iter)?;
                cond.as_mut().map_or(Ok(()), |c| self.expr(c))
            }
            Expr::Map(kvs) => {
                for (k, v) in kvs {
                    self.expr(k)?;
                    self.expr(v)?;
                }
                Ok(())
            }
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPart::Expr(e, _) = p {
                        self.expr(e)?;
                    }
                }
                Ok(())
            }
            Expr::Field { base, .. } => self.expr(base),
            Expr::StructLit { base, fields, .. } => {
                base.as_deref_mut().map_or(Ok(()), |b| self.expr(b))?;
                fields.iter_mut().try_for_each(|(_, e)| self.expr(e))
            }
            Expr::MakeChan(Some(e)) | Expr::Recv(e) | Expr::Go(e) | Expr::Spawn(e) => self.expr(e),
            Expr::If { cond, then_block, else_block } => {
                self.expr(cond)?;
                self.block(then_block)?;
                else_block.as_mut().map_or(Ok(()), |b| self.block(b))
            }
            Expr::Match { scrutinee, arms } => {
                self.expr(scrutinee)?;
                self.arms(arms)
            }
            Expr::Train { model, config, .. } => {
                self.expr(model)?;
                config.iter_mut().try_for_each(|(_, e)| self.expr(e))
            }
            Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
                self.expr(model)?;
                self.expr(input)
            }
        }
    }
}
