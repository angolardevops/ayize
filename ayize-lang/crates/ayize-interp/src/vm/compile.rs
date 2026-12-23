//! AST → bytecode, uma função de cada vez.
//!
//! Tudo ou nada: o que o compilador não sabe tratar é um `Err` com a razão, e a função inteira fica no
//! avaliador de árvore. Nunca há uma função a meio caminho.

use super::{Bop, Code, I};
use crate::eval;
use crate::value::{Closure, Value};
use ayize_lexer::Span;
use ayize_parser::ast::{BinOp, Block, CallArg, Expr, InterpPart, MatchArm, Pattern, Stmt, UnOp};
use ayize_parser::name::Name;
use std::rc::Rc;

/// A razão de uma função ficar no avaliador.
pub(crate) type Refused = &'static str;
type R<T> = Result<T, Refused>;

const TOO_BIG: Refused = "function too large";

/// Um registo guarda-se durante a chamada toda; um literal maior do que isto não os merece.
const MAX_WINDOW: usize = 1024;

struct Local {
    name: Name,
    reg: u16,
    /// Só guarda números, booleanos ou `nil`: não há nada para largar no fim do bloco.
    plain: bool,
}

struct Loop {
    /// Os registos a limpar em cada volta: daqui até ao que estiver em uso no `continue`.
    from: u16,
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct Gen {
    c: Code,
    locals: Vec<Local>,
    /// Onde começam as locais do bloco actual: um `let` repetido no mesmo bloco reutiliza o registo.
    scope: usize,
    /// Onde começam as dos blocos de fora, do primeiro (o da função) para o último.
    outer: Vec<usize>,
    next: u16,
    loops: Vec<Loop>,
    /// Temporários da instrução actual que podem guardar algo para largar: `[início, fim)`.
    dirty: Option<(u16, u16)>,
    /// Os nomes a que o programa atribui algo que pode não ser um número.
    tainted: Vec<Name>,
    /// Um bloco com valor pode atribuir a qualquer nome.
    all_tainted: bool,
    place: u16,
    /// Dentro de um `if`/`match` com valor, onde não se pode sair da função.
    in_value: bool,
}

/// Se o corpo tem algum ciclo (ver `vm::warm`).
pub(super) fn has_loop(b: &Block) -> bool {
    b.iter().any(|s| match &s.node {
        Stmt::For { .. } | Stmt::While { .. } | Stmt::Loop { .. } => true,
        Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
            has_loop(then_block) || else_block.as_ref().is_some_and(has_loop)
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| has_loop(&a.body)),
        _ => false,
    })
}

pub(super) fn compile(f: &Closure) -> R<Code> {
    let mut tainted = Vec::new();
    let mut any = false;
    taints(&f.body, &mut tainted, &mut any);
    let mut g = Gen {
        c: Code::default(),
        locals: Vec::new(),
        scope: 0,
        outer: Vec::new(),
        next: 0,
        loops: Vec::new(),
        dirty: None,
        tainted,
        all_tainted: any,
        place: 0,
        in_value: false,
    };
    g.c.places.push((0, 0..0));
    for p in f.params.iter() {
        let reg = g.temp()?;
        g.locals.push(Local { name: *p, reg, plain: false });
    }
    if let Some(sig) = &f.sig {
        for (i, (name, _)) in sig.params.iter().enumerate() {
            let reg = g.local(*name).ok_or("annotation without a parameter")?;
            g.c.checks.push((reg, idx(i)?));
        }
    }
    for s in f.body.iter() {
        g.stmt(s)?;
    }
    g.emit(I::RetNil)?;
    Ok(g.c)
}

fn idx(i: usize) -> R<u16> {
    u16::try_from(i).map_err(|_| TOO_BIG)
}

/// Os nomes que recebem, por atribuição, algo que não é certo ser um número.
fn taints(b: &Block, out: &mut Vec<Name>, any: &mut bool) {
    for s in b.iter() {
        // Um bloco com valor também pode atribuir; não vale a pena ir ver a quê.
        *any |= stmt_exprs(&s.node).into_iter().any(may_assign);
        match &s.node {
            Stmt::Assign { name, value } if !numeric(value, *name) => out.push(*name),
            Stmt::CompoundAssign { target: Expr::Ident(name, _), value, .. } if !numeric(value, *name) => out.push(*name),
            Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
                taints(then_block, out, any);
                else_block.iter().for_each(|b| taints(b, out, any));
            }
            Stmt::Match { arms, .. } => arms.iter().for_each(|a| taints(&a.body, out, any)),
            Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Loop { body } => taints(body, out, any),
            _ => {}
        }
    }
}

/// As expressões de um statement (sem as dos blocos dele).
fn stmt_exprs(s: &Stmt) -> Vec<&Expr> {
    match s {
        Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Assign { value, .. } => vec![value],
        Stmt::CompoundAssign { target, value, .. } => vec![target, value],
        Stmt::SetField { object, value, .. } => vec![object, value],
        Stmt::SetIndex { base, index, value } => vec![base, index, value],
        Stmt::Send { chan, value } => vec![chan, value],
        Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => vec![e],
        Stmt::If { cond, .. } | Stmt::While { cond, .. } => vec![cond],
        Stmt::IfLet { expr, .. } => vec![expr],
        Stmt::For { iter, .. } => vec![iter],
        Stmt::Match { scrutinee, .. } => vec![scrutinee],
        _ => Vec::new(),
    }
}

/// Um numérico, se `me` também o for.
fn numeric(e: &Expr, me: Name) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Nil => true,
        Expr::Ident(n, _) => *n == me,
        Expr::Binary { op, left, right } => {
            !matches!(op, BinOp::Pipe | BinOp::In | BinOp::MatMul) && numeric(left, me) && numeric(right, me)
        }
        _ => false,
    }
}

/// Se avaliar `e` pode atribuir a uma local (os blocos de um `if`/`match` com valor).
fn may_assign(e: &Expr) -> bool {
    let args = |xs: &[CallArg]| xs.iter().any(|a| may_assign(a.expr()));
    match e {
        Expr::If { .. } | Expr::Match { .. } => true,
        Expr::Unary { expr, .. } | Expr::Try { expr } => may_assign(expr),
        Expr::Recv(e) => may_assign(e),
        Expr::MakeChan(e) => e.as_ref().is_some_and(|e| may_assign(e)),
        Expr::Binary { left, right, .. } => may_assign(left) || may_assign(right),
        Expr::Range { start, end, .. } => may_assign(start) || may_assign(end),
        Expr::Index { base, index } => may_assign(base) || may_assign(index),
        Expr::Call { callee, args: xs } => may_assign(callee) || args(xs),
        Expr::Field { base, .. } => may_assign(base),
        Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => xs.iter().any(may_assign),
        Expr::Map(xs) => xs.iter().any(|(k, v)| may_assign(k) || may_assign(v)),
        Expr::StructLit { fields, .. } => fields.iter().any(|(_, e)| may_assign(e)),
        Expr::Interp(ps) => ps.iter().any(|p| matches!(p, InterpPart::Expr(e) if may_assign(e))),
        _ => false,
    }
}

/// Os nomes que um padrão liga, pela ordem em que [`eval::pattern_match`] os dá.
fn bound(p: &Pattern, out: &mut Vec<Name>) {
    match p {
        Pattern::Binding(n) => out.push(*n),
        Pattern::Ctor(_, args) => args.iter().for_each(|a| bound(a, out)),
        _ => {}
    }
}

impl Gen {
    fn emit(&mut self, i: I) -> R<usize> {
        self.c.code.push(i);
        self.c.at.push(self.place);
        Ok(self.c.code.len() - 1)
    }

    fn temp(&mut self) -> R<u16> {
        let t = self.next;
        self.next = t.checked_add(1).ok_or(TOO_BIG)?;
        self.c.regs = self.c.regs.max(self.next);
        Ok(t)
    }

    fn konst(&mut self, v: Value) -> R<u16> {
        let same = |k: &Value| match (k, &v) {
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            _ => false,
        };
        if let Some(i) = self.c.consts.iter().position(same) {
            return idx(i);
        }
        self.c.consts.push(v);
        idx(self.c.consts.len() - 1)
    }

    fn name(&mut self, n: Name) -> R<u16> {
        if let Some(i) = self.c.names.iter().position(|g| g.name == n) {
            return idx(i);
        }
        self.c.names.push(super::Global::new(n));
        idx(self.c.names.len() - 1)
    }

    fn text(&mut self, s: &str) -> R<u16> {
        if let Some(i) = self.c.texts.iter().position(|t| **t == *s) {
            return idx(i);
        }
        self.c.texts.push(Rc::from(s));
        idx(self.c.texts.len() - 1)
    }

    fn local(&self, n: Name) -> Option<u16> {
        self.locals.iter().rev().find(|l| l.name == n).map(|l| l.reg)
    }

    fn is_tainted(&self, n: Name) -> bool {
        self.all_tainted || self.tainted.contains(&n)
    }

    fn here(&self) -> usize {
        self.c.code.len()
    }

    /// Acerta o salto em `at` para a próxima instrução.
    fn patch(&mut self, at: usize) -> R<()> {
        let to = self.here();
        self.aim(at, to)
    }

    fn patch_all(&mut self, js: Vec<usize>) -> R<()> {
        js.into_iter().try_for_each(|j| self.patch(j))
    }

    /// Os saltos contam-se a partir da instrução a seguir à do salto.
    fn aim(&mut self, at: usize, to: usize) -> R<()> {
        let delta = i16::try_from(to as i64 - at as i64 - 1).map_err(|_| TOO_BIG)?;
        match self.c.code[at].target() {
            Some(t) => *t = delta,
            None => return Err("internal: patching something that is not a jump"),
        }
        Ok(())
    }

    fn jump_back(&mut self, to: usize) -> R<()> {
        let j = self.emit(I::Jmp { to: 0 })?;
        self.aim(j, to)
    }

    fn clear(&mut self, r: Option<(u16, u16)>) -> R<()> {
        if let Some((a, end)) = r.filter(|(a, end)| end > a) {
            self.emit(I::Clear { a, n: end - a })?;
        }
        Ok(())
    }

    fn soil(&mut self, r: u16) {
        self.dirty = Some(match self.dirty {
            Some((a, b)) => (a.min(r), b.max(r + 1)),
            None => (r, r + 1),
        });
    }

    /// Se o valor de `e` é de certeza um número, um booleano ou `nil`.
    fn plain(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Nil => true,
            Expr::Ident(n, _) => self.locals.iter().rev().find(|l| l.name == *n).is_some_and(|l| l.plain),
            Expr::Unary { op: UnOp::Not, .. } => true,
            Expr::Unary { expr, .. } => self.plain(expr),
            Expr::Binary { op, left, right } => match op {
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge | BinOp::And | BinOp::Or => true,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => self.plain(left) && self.plain(right),
                _ => false,
            },
            _ => false,
        }
    }

    // ── Expressões ──

    /// O registo onde está `e`: o da variável, ou um temporário. `later` são os operandos que se avaliam
    /// depois: se um deles puder mudar a variável, copia-se já o valor.
    fn reg(&mut self, e: &Expr, later: &[&Expr]) -> R<u16> {
        if let Expr::Ident(n, _) = e {
            if let Some(r) = self.local(*n) {
                if !later.iter().any(|e| may_assign(e)) {
                    return Ok(r);
                }
            }
        }
        let t = self.temp()?;
        self.into(e, t)?;
        if !self.plain(e) {
            self.soil(t);
        }
        Ok(t)
    }

    /// Avalia `e` para a local `d`, que `e` também pode ler.
    fn assign(&mut self, e: &Expr, d: u16) -> R<()> {
        // Estes escrevem em `d` antes de acabarem de ler.
        let early = matches!(e, Expr::If { .. } | Expr::Match { .. })
            || matches!(e, Expr::Binary { op: BinOp::And | BinOp::Or, .. });
        if !early {
            return self.into(e, d);
        }
        let saved = self.next;
        let t = self.temp()?;
        self.into(e, t)?;
        self.emit(I::Take { d, a: t })?;
        self.next = saved;
        Ok(())
    }

    /// Avalia `e` para o registo `d`.
    fn into(&mut self, e: &Expr, d: u16) -> R<()> {
        let saved = self.next;
        self.value(e, d)?;
        self.next = saved;
        Ok(())
    }

    fn load(&mut self, v: Value, d: u16) -> R<()> {
        let k = self.konst(v)?;
        self.emit(I::Const { d, k }).map(drop)
    }

    fn value(&mut self, e: &Expr, d: u16) -> R<()> {
        let i = match e {
            Expr::Int(n) => return self.load(Value::Int(*n), d),
            Expr::Float(f) => return self.load(Value::Float(*f), d),
            Expr::Bool(b) => return self.load(Value::Bool(*b), d),
            Expr::Nil => return self.load(Value::Nil, d),
            Expr::Str(s) => return self.load(Value::Str(Rc::new(s.clone())), d),
            Expr::Bytes(b) => return self.load(crate::bytes::value(b.clone()), d),
            Expr::Ident(n, _) => match self.local(*n) {
                Some(a) if a == d => return Ok(()),
                Some(a) => I::Move { d, a },
                None => I::GetName { d, k: self.name(*n)? },
            },
            Expr::Interp(parts) => {
                let mut text = Vec::with_capacity(parts.len());
                let a = self.next;
                for p in parts {
                    text.push(match p {
                        InterpPart::Text(t) => Some(t.clone()),
                        InterpPart::Expr(e) => {
                            let t = self.temp()?;
                            self.into(e, t)?;
                            None
                        }
                    });
                }
                self.c.interps.push(text);
                I::Interp { d, a, k: idx(self.c.interps.len() - 1)? }
            }
            Expr::Unary { op, expr } => {
                let a = self.reg(expr, &[])?;
                I::Unary { neg: matches!(op, UnOp::Neg), d, a }
            }
            Expr::Binary { op: BinOp::Pipe, left, right } => return self.pipe(left, right, d),
            Expr::Binary { op: BinOp::In, left, right } => {
                let a = self.reg(right, &[left])?;
                let b = self.reg(left, &[])?;
                I::Contains { d, a, b }
            }
            Expr::Binary { op: op @ (BinOp::And | BinOp::Or), left, right } => {
                self.into(left, d)?;
                let j = self.emit(I::Short { or: matches!(op, BinOp::Or), a: d, to: 0 })?;
                let b = self.reg(right, &[])?;
                self.emit(I::Bin { op: Bop::of(op), d, a: d, b })?;
                return self.patch(j);
            }
            Expr::Binary { op, left, right } => {
                let a = self.reg(left, &[right])?;
                self.arith(op, d, a, right)?
            }
            Expr::Range { start, end, inclusive } => {
                let a = self.temp()?;
                self.into(start, a)?;
                self.emit(I::CheckInt { a, role: eval::RANGE_BOUNDS })?;
                let b = self.temp()?;
                self.into(end, b)?;
                self.emit(I::CheckInt { a: b, role: eval::RANGE_BOUNDS })?;
                I::RangeList { inclusive: *inclusive, d, a }
            }
            Expr::Index { base, index } => {
                if let Expr::Range { start, end, inclusive } = index.as_ref() {
                    // Os limites podem ser os de uma fatia de `bytes`: a base fica ao lado deles.
                    let a = self.temp()?;
                    self.into(base, a)?;
                    let lo = self.temp()?;
                    self.into(start, lo)?;
                    self.emit(I::CheckBound { base: a, a: lo })?;
                    let hi = self.temp()?;
                    self.into(end, hi)?;
                    self.emit(I::CheckBound { base: a, a: hi })?;
                    I::Slice { inclusive: *inclusive, d, a }
                } else {
                    let a = self.reg(base, &[index])?;
                    let b = self.reg(index, &[])?;
                    I::Index { d, a, b }
                }
            }
            Expr::List(xs) => {
                let a = self.window(xs)?;
                I::List { d, a, n: idx(xs.len())? }
            }
            Expr::SetLit(xs) => {
                let a = self.window(xs)?;
                I::Set { d, a, n: idx(xs.len())? }
            }
            Expr::Tuple(xs) => {
                let a = self.window(xs)?;
                I::Tuple { d, a, n: idx(xs.len())? }
            }
            Expr::Map(xs) => {
                if xs.len() > MAX_WINDOW / 2 {
                    return Err(TOO_BIG);
                }
                let a = self.next;
                for (k, v) in xs {
                    let kr = self.temp()?;
                    self.into(k, kr)?;
                    if !matches!(k, Expr::Str(_)) {
                        self.emit(I::CheckKey { a: kr })?;
                    }
                    let vr = self.temp()?;
                    self.into(v, vr)?;
                }
                I::Map { d, a, n: idx(xs.len())? }
            }
            Expr::StructLit { name, fields } => {
                let a = self.next;
                for (_, e) in fields {
                    let t = self.temp()?;
                    self.into(e, t)?;
                }
                self.c.structs.push((name.clone(), fields.iter().map(|(f, _)| f.clone()).collect()));
                I::Struct { d, a, k: idx(self.c.structs.len() - 1)? }
            }
            Expr::Field { base, name } => {
                let a = self.reg(base, &[])?;
                I::GetField { d, a, k: self.text(name)? }
            }
            Expr::Try { expr } => {
                let a = self.temp()?;
                self.into(expr, a)?;
                let exits = self.exits(0);
                if !exits.is_empty() {
                    let ok = self.emit(I::TryOr { a, to: 0 })?;
                    for r in exits {
                        self.clear(Some(r))?;
                    }
                    self.emit(I::Ret { a })?;
                    self.patch(ok)?;
                }
                I::Try { d, a }
            }
            Expr::Call { callee, args } => return self.call(callee, args, d),
            Expr::MakeChan(None) => I::MakeChan { cap: false, d, a: 0 },
            Expr::MakeChan(Some(e)) => {
                let a = self.reg(e, &[])?;
                I::MakeChan { cap: true, d, a }
            }
            Expr::Recv(e) => {
                let a = self.reg(e, &[])?;
                I::Recv { d, a }
            }
            Expr::If { cond, then_block, else_block } => return self.if_value(cond, then_block, else_block.as_ref(), d),
            Expr::Match { scrutinee, arms } => return self.matches(scrutinee, arms, Some(d)),
            Expr::Lambda { .. } => return Err("closure"),
            Expr::ListComp { .. } => return Err("comprehension"),
            Expr::Go(_) | Expr::Spawn(_) => return Err("spawn"),
            Expr::Train { .. } | Expr::Finetune { .. } | Expr::Infer { .. } | Expr::Embed { .. } => return Err("AI expression"),
        };
        self.emit(i).map(drop)
    }

    /// Os elementos de um literal, em registos seguidos.
    fn window(&mut self, xs: &[Expr]) -> R<u16> {
        if xs.len() > MAX_WINDOW {
            return Err(TOO_BIG);
        }
        let a = self.next;
        for x in xs {
            let t = self.temp()?;
            self.into(x, t)?;
        }
        Ok(a)
    }

    fn arith(&mut self, op: &BinOp, d: u16, a: u16, right: &Expr) -> R<I> {
        let k = match right {
            Expr::Int(n) => Some(Value::Int(*n)),
            Expr::Float(f) => Some(Value::Float(*f)),
            _ => None,
        };
        if let (Some(k), BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod) = (k, op) {
            let k = self.konst(k)?;
            return Ok(match op {
                BinOp::Add => I::AddK { d, a, k },
                BinOp::Sub => I::SubK { d, a, k },
                BinOp::Mul => I::MulK { d, a, k },
                BinOp::Div => I::DivK { d, a, k },
                _ => I::ModK { d, a, k },
            });
        }
        let b = self.reg(right, &[])?;
        Ok(Self::arith_rr(op, d, a, b))
    }

    fn arith_rr(op: &BinOp, d: u16, a: u16, b: u16) -> I {
        match op {
            BinOp::Add => I::Add { d, a, b },
            BinOp::Sub => I::Sub { d, a, b },
            BinOp::Mul => I::Mul { d, a, b },
            BinOp::Div => I::Div { d, a, b },
            BinOp::Mod => I::Mod { d, a, b },
            op => I::Bin { op: Bop::of(op), d, a, b },
        }
    }

    /// Os argumentos, em registos seguidos a partir do próximo. Devolve quantos valores são: os nomeados
    /// juntam-se num só, no fim, como em `eval::eval_call_args`.
    fn args(&mut self, args: &[CallArg]) -> R<u8> {
        let positional = args.iter().take_while(|a| matches!(a, CallArg::Positional(_))).count();
        let first = self.next;
        for a in args {
            let t = self.temp()?;
            self.into(a.expr(), t)?;
        }
        let mut n = args.len();
        if positional < args.len() {
            let mut names = Vec::new();
            for a in &args[positional..] {
                match a {
                    CallArg::Named(k, _) => names.push(k.clone()),
                    CallArg::Positional(_) => return Err("positional argument after a named one"),
                }
            }
            self.c.kwargs.push(names);
            let k = idx(self.c.kwargs.len() - 1)?;
            self.emit(I::KwArgs { a: first + idx(positional)?, k })?;
            n = positional + 1;
        }
        u8::try_from(n).map_err(|_| TOO_BIG)
    }

    fn call(&mut self, callee: &Expr, args: &[CallArg], d: u16) -> R<()> {
        let i = match callee {
            Expr::Field { base, name } => {
                let a = self.temp()?;
                self.into(base, a)?;
                let n = self.args(args)?;
                I::Method { n, d, a, k: self.text(name)? }
            }
            Expr::Ident(name, _) if self.local(*name).is_none() => {
                let a = self.next;
                let n = self.args(args)?;
                I::CallName { n, d, a, k: self.name(*name)? }
            }
            callee => {
                let f = self.reg(callee, &args.iter().map(CallArg::expr).collect::<Vec<_>>())?;
                let a = self.next;
                let n = self.args(args)?;
                I::Call { n, d, a, f }
            }
        };
        self.emit(i).map(drop)
    }

    /// `left |> f(args)`: o valor da esquerda é o 1.º argumento, e a função avalia-se no fim.
    fn pipe(&mut self, left: &Expr, right: &Expr, d: u16) -> R<()> {
        let a = self.temp()?;
        self.into(left, a)?;
        let (callee, n) = match right {
            Expr::Call { callee, args } => (callee.as_ref(), self.args(args)?),
            other => (other, 0),
        };
        let n = n.checked_add(1).ok_or(TOO_BIG)?;
        // Os argumentos ocupam `n` registos; os que sobram dos nomeados já estão vazios.
        let i = match callee {
            Expr::Ident(name, _) if self.local(*name).is_none() => I::CallName { n, d, a, k: self.name(*name)? },
            callee => {
                let f = self.reg(callee, &[])?;
                I::Call { n, d, a, f }
            }
        };
        self.emit(i).map(drop)
    }

    /// Emite os saltos para quando `e` é falso, e devolve-os para acertar.
    fn unless(&mut self, e: &Expr) -> R<Vec<usize>> {
        let saved = self.next;
        let js = match e {
            // Uma comparação dá sempre um booleano, e as regras do `&&` são as da condição.
            Expr::Binary { op: BinOp::And, left, right } if compares(left) && compares(right) => {
                let mut js = self.unless(left)?;
                js.extend(self.unless(right)?);
                js
            }
            Expr::Binary { op, left, right } if comparison(op) => {
                let a = self.reg(left, &[right])?;
                let k = match right.as_ref() {
                    Expr::Int(n) => Some(Value::Int(*n)),
                    Expr::Float(f) => Some(Value::Float(*f)),
                    _ => None,
                };
                let to = 0;
                let i = match k {
                    Some(k) => {
                        let k = self.konst(k)?;
                        match op {
                            BinOp::Eq => I::JEqK { a, k, to },
                            BinOp::Ne => I::JNeK { a, k, to },
                            BinOp::Lt => I::JLtK { a, k, to },
                            BinOp::Gt => I::JGtK { a, k, to },
                            BinOp::Le => I::JLeK { a, k, to },
                            _ => I::JGeK { a, k, to },
                        }
                    }
                    None => {
                        let b = self.reg(right, &[])?;
                        match op {
                            BinOp::Eq => I::JEq { a, b, to },
                            BinOp::Ne => I::JNe { a, b, to },
                            BinOp::Lt => I::JLt { a, b, to },
                            BinOp::Gt => I::JGt { a, b, to },
                            BinOp::Le => I::JLe { a, b, to },
                            _ => I::JGe { a, b, to },
                        }
                    }
                };
                vec![self.emit(i)?]
            }
            e => {
                // Se não for um booleano é um erro: depois do salto não há nada para largar aqui.
                let a = match e {
                    Expr::Ident(n, _) => self.local(*n),
                    _ => None,
                };
                let a = match a {
                    Some(a) => a,
                    None => {
                        let t = self.temp()?;
                        self.into(e, t)?;
                        t
                    }
                };
                vec![self.emit(I::JF { a, to: 0 })?]
            }
        };
        self.next = saved;
        Ok(js)
    }

    // ── Blocos ──

    /// Corre `body` num escopo novo; o que ele declarou larga-se no fim.
    fn scoped<T>(&mut self, body: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let (scope, next, dirty) = (self.scope, self.next, self.dirty.take());
        self.outer.push(scope);
        self.scope = self.locals.len();
        let r = body(self)?;
        let owned = self.owned(self.scope, self.locals.len());
        self.clear(owned)?;
        self.locals.truncate(self.scope);
        self.outer.pop();
        (self.scope, self.next, self.dirty) = (scope, next, dirty);
        Ok(r)
    }

    /// Os registos das locais `[from, to)` que possam guardar algo para largar.
    fn owned(&self, from: usize, to: usize) -> Option<(u16, u16)> {
        self.locals[from..to]
            .iter()
            .filter(|l| !l.plain)
            .map(|l| (l.reg, l.reg + 1))
            .reduce(|(a, b), (x, y)| (a.min(x), b.max(y)))
    }

    /// Os registos a limpar para sair dos blocos que começam no registo `from` ou depois, do mais de dentro
    /// para o mais de fora: é a ordem por que o avaliador larga os escopos.
    fn exits(&self, from: u16) -> Vec<(u16, u16)> {
        let mut end = self.locals.len();
        let mut out = Vec::new();
        // O escopo da função fica para o `Ret`.
        for &start in std::iter::once(&self.scope).chain(self.outer.iter().rev()).take(self.outer.len()) {
            if self.locals.get(start).is_some_and(|l| l.reg < from) {
                break;
            }
            out.extend(self.owned(start, end));
            end = start;
        }
        out
    }

    fn block(&mut self, b: &Block) -> R<()> {
        self.scoped(|g| b.iter().try_for_each(|s| g.stmt(s)))
    }

    /// O valor de `b` (o da última expressão) para `d`. As regras são as de `eval::eval_block_value`.
    fn block_value(&mut self, b: &Block, d: u16) -> R<()> {
        let outer = std::mem::replace(&mut self.in_value, true);
        // Um ciclo de fora não se alcança daqui de dentro.
        let loops = std::mem::take(&mut self.loops);
        let place = self.place;
        let r = self.scoped(|g| {
            let Some((last, init)) = b.split_last() else { return g.load(Value::Nil, d) };
            init.iter().try_for_each(|s| g.stmt(s))?;
            g.at(last.line, &last.span)?;
            match &last.node {
                Stmt::Expr(e) => g.into(e, d)?,
                Stmt::If { cond, then_block, else_block } => g.if_value(cond, then_block, else_block.as_ref(), d)?,
                Stmt::Match { scrutinee, arms } => g.matches(scrutinee, arms, Some(d))?,
                Stmt::Spawn(_) => return Err("spawn"),
                _ => {
                    g.stmt(last)?;
                    return g.load(Value::Nil, d);
                }
            }
            let dirty = g.dirty.take();
            g.clear(dirty)
        });
        self.loops = loops;
        self.place = place; // o resto da expressão é do statement de fora
        self.in_value = outer;
        r
    }

    fn if_value(&mut self, cond: &Expr, then: &Block, other: Option<&Block>, d: u16) -> R<()> {
        let outer = self.dirty.take();
        let js = self.unless(cond)?;
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        self.block_value(then, d)?;
        let end = self.emit(I::Jmp { to: 0 })?;
        self.patch_all(js)?;
        self.clear(dirty)?;
        match other {
            Some(b) => self.block_value(b, d)?,
            None => self.load(Value::Nil, d)?,
        }
        self.dirty = outer;
        self.patch(end)
    }

    /// Um `match`, com valor (para `d`) ou sem ele.
    fn matches(&mut self, scrutinee: &Expr, arms: &[MatchArm], d: Option<u16>) -> R<()> {
        let outer = self.dirty.take();
        let saved = self.next;
        let place = self.place;
        let v = self.temp()?;
        self.into(scrutinee, v)?;
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        let mut ends = Vec::new();
        for arm in arms {
            let mut names = Vec::new();
            bound(&arm.pattern, &mut names);
            let first = self.next;
            self.c.patterns.push((arm.pattern.clone(), first));
            let k = idx(self.c.patterns.len() - 1)?;
            let miss = self.emit(I::Match { a: v, k, to: 0 })?;
            self.scoped(|g| {
                for n in names {
                    let reg = g.temp()?;
                    g.locals.push(Local { name: n, reg, plain: false });
                }
                match d {
                    Some(d) => g.block_value(&arm.body, d),
                    // O avaliador corre o corpo no próprio escopo das ligações.
                    None => arm.body.iter().try_for_each(|s| g.stmt(s)),
                }
            })?;
            ends.push(self.emit(I::Jmp { to: 0 })?);
            self.patch(miss)?;
        }
        self.place = place;
        self.emit(I::NoArm)?;
        self.patch_all(ends)?;
        self.emit(I::Clear { a: v, n: 1 })?;
        self.next = saved;
        self.dirty = outer;
        Ok(())
    }

    // ── Statements ──

    fn at(&mut self, line: u32, span: &Span) -> R<()> {
        // A linha 0 é "desconhecida": fica a do statement anterior, como em `set_current_pos`.
        if line != 0 {
            self.c.places.push((line, span.clone()));
            self.place = idx(self.c.places.len() - 1)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &ayize_parser::ast::Spanned<Stmt>) -> R<()> {
        self.at(s.line, &s.span)?;
        let saved = self.next;
        let keep = self.stmt_inner(&s.node)?;
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        if !keep {
            self.next = saved;
        }
        Ok(())
    }

    /// O registo de um `let`: o do mesmo nome neste bloco, ou um novo. Devolve se é novo.
    fn declare(&mut self, name: Name, plain: bool) -> R<(u16, bool)> {
        let plain = plain && !self.is_tainted(name);
        if let Some(l) = self.locals[self.scope..].iter_mut().rev().find(|l| l.name == name) {
            l.plain &= plain;
            return Ok((l.reg, false));
        }
        let reg = self.temp()?;
        Ok((reg, true))
    }

    /// Devolve se o statement declarou uma variável (e o registo dela fica).
    fn stmt_inner(&mut self, s: &Stmt) -> R<bool> {
        match s {
            Stmt::Let { name, ty, value, .. } => {
                let plain = self.plain(value);
                let (reg, new) = self.declare(*name, plain)?;
                if new {
                    self.into(value, reg)?;
                } else {
                    self.assign(value, reg)?;
                }
                if let Some(t) = ty {
                    if let Some(check) = crate::typing::let_check(s, t) {
                        self.c.lets.push((*name, check));
                        let k = idx(self.c.lets.len() - 1)?;
                        self.emit(I::CheckLet { a: reg, k })?;
                    }
                }
                if new {
                    let plain = plain && !self.is_tainted(*name);
                    self.locals.push(Local { name: *name, reg, plain });
                }
                return Ok(new);
            }
            Stmt::LetTuple { names, value } => {
                // Os valores ficam em registos seguidos; um nome repetido no bloco passa a ser o novo.
                let a = self.next;
                for _ in names {
                    self.temp()?;
                }
                if names.is_empty() {
                    return Err("empty destructuring");
                }
                self.into(value, a)?;
                self.emit(I::Unpack { who_let: true, a, n: idx(names.len())? })?;
                for (i, n) in names.iter().enumerate() {
                    self.locals.push(Local { name: *n, reg: a + idx(i)?, plain: false });
                }
                return Ok(true);
            }
            Stmt::Assign { name, value } => match self.local(*name) {
                Some(d) => self.assign(value, d)?,
                None => {
                    let a = self.temp()?;
                    self.into(value, a)?;
                    let k = self.name(*name)?;
                    self.emit(I::SetName { a, k })?;
                }
            },
            Stmt::CompoundAssign { target, op, value } => self.compound(target, op, value)?,
            Stmt::SetField { object, field, value } => {
                let a = self.reg(object, &[value])?;
                let v = self.temp()?;
                self.into(value, v)?;
                let k = self.text(field)?;
                self.emit(I::SetField { a, k, v })?;
            }
            Stmt::SetIndex { base, index, value } => {
                let a = self.reg(base, &[index, value])?;
                let i = self.reg(index, &[value])?;
                let v = self.temp()?;
                self.into(value, v)?;
                self.emit(I::SetIndex { a, i, v })?;
            }
            Stmt::Expr(e) => {
                let t = self.reg_unused(e)?;
                if !self.plain(e) {
                    self.soil(t);
                }
            }
            Stmt::Return(_) if self.in_value => return Err("return inside an expression"),
            Stmt::Return(None) => {
                self.emit(I::RetNil)?;
            }
            Stmt::Return(Some(e)) => {
                let mut a = self.reg(e, &[])?;
                self.dirty = None; // o `Ret` limpa tudo
                let exits = self.exits(0);
                if !exits.is_empty() {
                    // O resultado pode ser uma das variáveis que morrem agora.
                    let t = self.temp()?;
                    self.emit(I::Take { d: t, a })?;
                    a = t;
                }
                for r in exits {
                    self.clear(Some(r))?;
                }
                self.emit(I::Ret { a })?;
            }
            Stmt::If { cond, then_block, else_block } => {
                let js = self.unless(cond)?;
                let dirty = self.dirty.take();
                self.clear(dirty)?;
                self.block(then_block)?;
                if else_block.is_none() && dirty.is_none() {
                    self.patch_all(js)?;
                } else {
                    let end = self.emit(I::Jmp { to: 0 })?;
                    self.patch_all(js)?;
                    self.clear(dirty)?;
                    if let Some(b) = else_block {
                        self.block(b)?;
                    }
                    self.patch(end)?;
                }
            }
            Stmt::IfLet { name, expr, then_block, else_block } => {
                let v = self.temp()?;
                self.into(expr, v)?;
                let dirty = self.dirty.take();
                self.clear(dirty)?;
                let j = self.emit(I::JNil { a: v, to: 0 })?;
                self.scoped(|g| {
                    g.locals.push(Local { name: *name, reg: v, plain: false });
                    then_block.iter().try_for_each(|s| g.stmt(s))
                })?;
                match else_block {
                    Some(b) => {
                        let end = self.emit(I::Jmp { to: 0 })?;
                        self.patch(j)?;
                        self.block(b)?;
                        self.patch(end)?;
                    }
                    None => self.patch(j)?,
                }
            }
            Stmt::Match { scrutinee, arms } => self.matches(scrutinee, arms, None)?,
            Stmt::While { cond, body } => {
                let top = self.here();
                let js = self.unless(cond)?;
                let dirty = self.dirty.take();
                self.clear(dirty)?;
                self.emit(I::Tick)?;
                let breaks = self.body(self.next, |g| g.block(body), |g| g.jump_back(top))?;
                self.patch_all(js)?;
                self.clear(dirty)?;
                self.patch_all(breaks)?;
            }
            Stmt::Loop { body } => {
                let top = self.emit(I::Tick)?;
                let breaks = self.body(self.next, |g| g.block(body), |g| g.jump_back(top))?;
                self.patch_all(breaks)?;
            }
            Stmt::For { vars, iter, body } => self.for_loop(vars, iter, body)?,
            Stmt::Send { chan, value } => {
                let a = self.reg(chan, &[value])?;
                let b = self.reg(value, &[])?;
                self.emit(I::Send { a, b })?;
            }
            Stmt::Break | Stmt::Continue => {
                let (n, end) = (self.loops.len(), self.next);
                let Some(l) = self.loops.last() else { return Err("break/continue outside a loop") };
                // Salta por cima do fim dos blocos de dentro: larga já o que eles tinham, e o valor de um
                // `match` a meio.
                let from = l.from;
                for r in self.exits(from) {
                    self.clear(Some(r))?;
                }
                self.clear(Some((from, end)))?;
                let j = self.emit(I::Jmp { to: 0 })?;
                let l = &mut self.loops[n - 1];
                if matches!(s, Stmt::Break) { l.breaks.push(j) } else { l.continues.push(j) }
            }
            Stmt::Defer(_) => return Err("defer"),
            Stmt::Spawn(_) => return Err("spawn"),
            Stmt::Select { .. } => return Err("select"),
        }
        Ok(false)
    }

    /// Uma expressão cujo resultado ninguém usa.
    fn reg_unused(&mut self, e: &Expr) -> R<u16> {
        let t = self.temp()?;
        self.into(e, t)?;
        Ok(t)
    }

    fn compound(&mut self, target: &Expr, op: &BinOp, value: &Expr) -> R<()> {
        match target {
            Expr::Ident(name, _) => match self.local(*name) {
                Some(d) => {
                    let a = self.reg(target, &[value])?;
                    let i = self.arith(op, d, a, value)?;
                    self.emit(i)?;
                }
                None => {
                    let k = self.name(*name)?;
                    let a = self.temp()?;
                    self.emit(I::GetName { d: a, k })?;
                    let i = self.arith(op, a, a, value)?;
                    self.emit(i)?;
                    self.emit(I::SetName { a, k })?;
                }
            },
            Expr::Field { base, name } => {
                let a = self.reg(base, &[value])?;
                let k = self.text(name)?;
                let d = self.temp()?;
                self.temp()?; // o setter, se for uma propriedade
                self.emit(I::ReadPlace { d, a, k })?;
                let i = self.arith(op, d, d, value)?;
                self.emit(i)?;
                self.emit(I::WritePlace { d, a, k })?;
            }
            Expr::Index { base, index } => {
                let a = self.reg(base, &[index, value])?;
                let i = self.reg(index, &[value])?;
                let d = self.temp()?;
                self.temp()?; // a posição
                self.emit(I::ReadSlot { d, a, i })?;
                let op = self.arith(op, d, d, value)?;
                self.emit(op)?;
                self.emit(I::WriteSlot { d, a, i })?;
            }
            _ => return Err("compound assignment target"),
        }
        Ok(())
    }

    /// O corpo de um ciclo e o salto para a volta seguinte. `from` é o primeiro registo que é da volta.
    /// Devolve os `break` por acertar.
    fn body(
        &mut self,
        from: u16,
        body: impl FnOnce(&mut Self) -> R<()>,
        again: impl FnOnce(&mut Self) -> R<()>,
    ) -> R<Vec<usize>> {
        self.loops.push(Loop { from, breaks: Vec::new(), continues: Vec::new() });
        body(self)?;
        let l = self.loops.pop().ok_or("internal: loop stack")?;
        self.patch_all(l.continues)?;
        again(self)?;
        Ok(l.breaks)
    }

    fn for_loop(&mut self, vars: &[Name], iter: &Expr, body: &Block) -> R<()> {
        // `a` é o contador, `a + 1` o limite ou o iterável, e a seguir vêm as variáveis.
        let a = self.temp()?;
        let state = self.temp()?;
        let lazy = if let Expr::Range { start, end, inclusive } = iter {
            self.into(start, a)?;
            self.emit(I::CheckInt { a, role: eval::RANGE_START })?;
            self.into(end, state)?;
            self.emit(I::CheckInt { a: state, role: eval::RANGE_END })?;
            if *inclusive {
                self.emit(I::PastEnd { a: state })?;
            }
            true
        } else {
            self.into(iter, state)?;
            self.emit(I::ForPrep { a, vars: idx(vars.len())? })?;
            false
        };
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        let top = self.emit(if lazy { I::NextInt { a, to: 0 } } else { I::NextItem { a, to: 0 } })?;
        let from = self.next;
        // `for` sem variáveis não existe; com várias, desempacota-se o item no sítio.
        let one = vars.len() == 1;
        let breaks = self.body(
            from,
            |g| {
                g.scoped(|g| {
                    for v in vars {
                        let reg = g.temp()?;
                        let plain = lazy && one && !g.is_tainted(*v);
                        g.locals.push(Local { name: *v, reg, plain });
                    }
                    if !one {
                        g.emit(I::Unpack { who_let: false, a: from, n: idx(vars.len())? })?;
                    }
                    // O corpo corre no escopo das variáveis (um `let` com o nome de uma substitui-a).
                    body.iter().try_for_each(|s| g.stmt(s))
                })
            },
            |g| g.jump_back(top),
        )?;
        self.patch(top)?;
        self.patch_all(breaks)?;
        if !lazy {
            self.emit(I::Clear { a: state, n: 1 })?;
        }
        Ok(())
    }
}

fn comparison(op: &BinOp) -> bool {
    matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge)
}

/// Uma comparação, ou um `&&` só de comparações.
fn compares(e: &Expr) -> bool {
    match e {
        Expr::Binary { op: BinOp::And, left, right } => compares(left) && compares(right),
        Expr::Binary { op, .. } => comparison(op),
        _ => false,
    }
}
