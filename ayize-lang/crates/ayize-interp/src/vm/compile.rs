//! AST → bytecode, uma função de cada vez.
//!
//! Aceita qualquer função. O que só é um erro se o programa lá chegar vira uma instrução que o levanta
//! (`I::Fail`); só uma função grande de mais para as tabelas não se compila (E0616).

use super::{Ai, Bop, Code, Pack, Pad, Select, Site, I};
use crate::codes::Code as Err_;
use crate::eval;
use crate::value::{Closure, Value};
use ayize_lexer::Span;
use ayize_parser::ast::{BinOp, Block, CallArg, Expr, InterpPart, MatchArm, Pattern, SelectOp, Spanned, Stmt, UnOp};
use ayize_parser::name::Name;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// A razão de uma função não se compilar.
pub(crate) type Refused = &'static str;
type R<T> = Result<T, Refused>;

const TOO_BIG: Refused = "function too large";
/// Um salto que não cabe em 16 bits: tenta-se outra vez com saltos longos (ver [`Gen::emit`]).
const TOO_FAR: Refused = "jump too far";

/// Um registo guarda-se durante a chamada toda; um literal maior do que isto não os merece.
const MAX_WINDOW: usize = 1024;

/// Onde vive uma variável da função.
#[derive(Clone, Copy)]
enum Home {
    Reg(u16),
    /// No escopo número `n` do frame: uma closure usa-a, e pode viver mais do que a chamada.
    Scope(u16),
}

struct Local {
    name: Name,
    home: Home,
    /// Só guarda números, booleanos ou `nil`: não há nada para largar no fim do bloco.
    plain: bool,
}

/// Um bloco aberto.
struct Open {
    /// A primeira local dele: um `let` repetido no mesmo bloco reutiliza o registo.
    first: usize,
    /// Se tem um escopo seu, para as variáveis que as closures usam.
    scope: bool,
    /// Os `defer` que já passaram: quantas locais havia em cada um.
    defers: Vec<usize>,
    /// Os `Defers` e as redes que têm de apontar para o código dos `defer`, que só se escreve no fim do
    /// bloco: `(onde, quantos `defer` correm)`.
    begins: Vec<(usize, usize)>,
    pads: Vec<(usize, usize)>,
    /// A rede do bloco de fora.
    guard: u16,
}

struct Loop {
    /// Os registos a limpar em cada volta: daqui até ao que estiver em uso no `continue`.
    from: u16,
    /// O número de blocos abertos fora do corpo.
    depth: usize,
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct Gen {
    c: Code,
    locals: Vec<Local>,
    /// O primeiro é o da função.
    blocks: Vec<Open>,
    /// Quantos escopos estão abertos.
    scopes: u16,
    /// Os nomes que as closures criadas nesta função usam.
    captured: HashSet<String>,
    /// Quem trata um erro das instruções que se escrevem agora (0 = ninguém; ver `Code::pads`).
    guard: u16,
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
    /// Onde o resultado de um `return` espera pelos `defer`, se a função tiver algum.
    result: Option<u16>,
    /// As variáveis do bloco de fora são as do escopo que se recebe (uma entrada do REPL).
    top: bool,
    /// Com o depurador ligado, todas as variáveis vivem em escopos (é lá que ele as lê), e cada statement
    /// pergunta se é para parar.
    debug: bool,
    /// Usa saltos longos.
    long: bool,
}

/// Se `e` é um literal que se pode copiar de um modelo.
fn literal(e: &Expr) -> Option<Value> {
    Some(match e {
        Expr::Int(n) => Value::Int(*n),
        Expr::Float(f) => Value::Float(*f),
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Nil => Value::Nil,
        Expr::Str(s) => Value::Str(Rc::new(s.clone())),
        Expr::Unary { op: UnOp::Neg, expr } => match expr.as_ref() {
            Expr::Int(n) => Value::Int(n.checked_neg()?),
            Expr::Float(f) => Value::Float(-f),
            _ => return None,
        },
        _ => return None,
    })
}

/// Se algum statement do corpo respeita `p` (sem entrar nos blocos das expressões).
fn any_stmt(b: &Block, p: &dyn Fn(&Stmt) -> bool) -> bool {
    b.iter().any(|s| {
        p(&s.node)
            || match &s.node {
                Stmt::If { then_block, else_block, .. } | Stmt::IfLet { then_block, else_block, .. } => {
                    any_stmt(then_block, p) || else_block.as_ref().is_some_and(|b| any_stmt(b, p))
                }
                Stmt::Match { arms, .. } => arms.iter().any(|a| any_stmt(&a.body, p)),
                Stmt::Select { cases, default } => {
                    cases.iter().any(|c| any_stmt(&c.body, p)) || default.as_ref().is_some_and(|b| any_stmt(b, p))
                }
                Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Loop { body } => any_stmt(body, p),
                _ => false,
            }
    })
}

/// O código de `f`. `top`: o corpo corre no próprio escopo da closure, e um `?` sai como erro.
pub(super) fn compile(f: &Closure, top: bool) -> R<Code> {
    match generate(f, top, false) {
        Err(TOO_FAR) => generate(f, top, true),
        r => r,
    }
}

fn generate(f: &Closure, top: bool, long: bool) -> R<Code> {
    let mut tainted = Vec::new();
    let mut any = false;
    taints(&f.body, &mut tainted, &mut any);
    let mut g = Gen {
        c: Code::default(),
        locals: Vec::new(),
        blocks: Vec::new(),
        scopes: 0,
        captured: crate::parallel::captured_names(&f.body),
        guard: 0,
        next: 0,
        loops: Vec::new(),
        dirty: None,
        tainted,
        all_tainted: any,
        place: 0,
        in_value: false,
        result: None,
        top,
        debug: crate::debug::enabled(),
        long,
    };
    g.c.top = top;
    g.c.places.push((0, 0..0));
    for _ in f.params.iter() {
        g.temp()?;
    }
    if any_stmt(&f.body, &|s| matches!(s, Stmt::Defer(_))) {
        g.result = Some(g.temp()?);
    }
    if let Some(sig) = &f.sig {
        for (i, (name, _)) in sig.params.iter().enumerate() {
            let reg = f.params.iter().rposition(|p| p == name).ok_or("annotation without a parameter")?;
            g.c.checks.push((idx(reg)?, idx(i)?));
        }
    }
    let names: Vec<Name> = f.code.me.into_iter().chain(f.params.iter().copied()).collect();
    g.open(&names, if top { &[] } else { &f.body })?;
    if let Some(me) = f.code.me {
        let d = g.temp()?;
        g.emit(I::Me { d })?;
        g.own(me, d, false)?;
    }
    for (i, p) in f.params.iter().enumerate() {
        g.own(*p, idx(i)?, false)?;
    }
    g.stmts(&f.body)?;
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
            Stmt::Select { cases, default } => {
                cases.iter().for_each(|c| taints(&c.body, out, any));
                default.iter().for_each(|b| taints(b, out, any));
            }
            _ => {}
        }
    }
}

/// As expressões de um statement (sem as dos blocos dele).
fn stmt_exprs(s: &Stmt) -> Vec<&Expr> {
    match s {
        Stmt::Let { value, .. } | Stmt::LetPat { value, .. } | Stmt::Assign { value, .. } => vec![value],
        Stmt::CompoundAssign { target, value, .. } => vec![target, value],
        Stmt::SetField { object, value, .. } => vec![object, value],
        Stmt::SetIndex { base, index, value } => vec![base, index, value],
        Stmt::Send { chan, value } => vec![chan, value],
        Stmt::Return(Some(e)) | Stmt::Expr(e) | Stmt::Defer(e) | Stmt::Spawn(e) => vec![e],
        Stmt::If { cond, .. } | Stmt::While { cond, .. } => vec![cond],
        Stmt::IfLet { expr, .. } => vec![expr],
        Stmt::For { iter, .. } => vec![iter],
        Stmt::Match { scrutinee, arms } => {
            std::iter::once(scrutinee).chain(arms.iter().filter_map(|a| a.guard.as_ref())).collect()
        }
        Stmt::Select { cases, .. } => cases
            .iter()
            .flat_map(|c| match &c.op {
                SelectOp::Recv { chan, .. } => vec![chan],
                SelectOp::Send { chan, value } => vec![chan, value],
            })
            .collect(),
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

/// Se avaliar `e` pode atribuir a uma local (os blocos de um `if`/`match` com valor). Uma closure também
/// pode, mas só às variáveis que usa, e essas não estão em registos.
fn may_assign(e: &Expr) -> bool {
    let args = |xs: &[CallArg]| xs.iter().any(|a| may_assign(a.expr()));
    match e {
        Expr::If { .. } | Expr::Match { .. } => true,
        Expr::Unary { expr, .. } | Expr::Try { expr } => may_assign(expr),
        Expr::Recv(e) | Expr::Spawn(e) => may_assign(e),
        Expr::ListComp { expr, iter, cond, .. } => {
            may_assign(expr) || may_assign(iter) || cond.as_ref().is_some_and(|c| may_assign(c))
        }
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
        Expr::Train { model, config, .. } => {
            may_assign(model) || config.iter().any(|(_, e)| may_assign(e))
        }
        Expr::Infer { model, input } | Expr::Embed { model, input } => may_assign(model) || may_assign(input),
        _ => false,
    }
}

impl Gen {
    /// Escreve uma instrução. Para um salto, devolve onde se acerta o destino.
    fn emit(&mut self, mut i: I) -> R<usize> {
        // Um salto longo: o que já existe salta por cima de um `Jmp`, para um `Far` que vai a qualquer lado.
        if self.long {
            if let Some(to) = i.target() {
                *to = 1;
                self.push(i);
                self.push(I::Jmp { to: 1 });
                return Ok(self.push(I::Far { to: 0 }));
            }
        }
        Ok(self.push(i))
    }

    fn push(&mut self, i: I) -> usize {
        self.c.code.push(i);
        self.c.at.push(self.place);
        if self.c.guards.last().map_or(0, |g| g.1) != self.guard {
            self.c.guards.push((self.c.code.len() - 1, self.guard));
        }
        self.c.code.len() - 1
    }

    /// O erro que o programa dá se chegar aqui.
    fn fail(&mut self, code: Err_, msg: &'static str) -> R<()> {
        self.c.fails.push((code, msg));
        let k = idx(self.c.fails.len() - 1)?;
        self.emit(I::Fail { k }).map(drop)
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

    fn home(&self, n: Name) -> Option<Home> {
        self.locals.iter().rev().find(|l| l.name == n).map(|l| l.home)
    }

    /// O registo de `n`, se viver num.
    fn local(&self, n: Name) -> Option<u16> {
        match self.home(n) {
            Some(Home::Reg(r)) => Some(r),
            _ => None,
        }
    }

    fn is_captured(&self, n: Name) -> bool {
        self.debug || self.captured.contains(n.as_str())
    }

    /// Declara `name`, cujo valor está em `reg`.
    fn own(&mut self, name: Name, reg: u16, plain: bool) -> R<()> {
        if self.top && self.blocks.len() == 1 {
            let k = self.name(name)?;
            return self.emit(I::Bind { a: reg, k }).map(drop);
        }
        let home = if self.is_captured(name) {
            let k = self.name(name)?;
            self.emit(I::Bind { a: reg, k })?;
            Home::Scope(self.scopes - 1)
        } else {
            Home::Reg(reg)
        };
        self.locals.push(Local { name, home, plain: plain && matches!(home, Home::Reg(_)) });
        Ok(())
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
        if let I::Far { to: t } = &mut self.c.code[at] {
            *t = u32::try_from(to).map_err(|_| TOO_BIG)?;
            return Ok(());
        }
        let delta = i16::try_from(to as i64 - at as i64 - 1).map_err(|_| TOO_FAR)?;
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
            Expr::Ident(n, _) => match self.home(*n) {
                Some(Home::Reg(a)) if a == d => return Ok(()),
                Some(Home::Reg(a)) => I::Move { d, a },
                Some(Home::Scope(s)) => I::GetOwn { d, s, k: self.name(*n)? },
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
            Expr::List(xs) if xs.len() > 8 && xs.iter().all(|x| literal(x).is_some()) => {
                // Uma tabela de números: um modelo que se copia, em vez de um registo por elemento.
                self.c.consts.push(Value::List(Rc::new(RefCell::new(xs.iter().filter_map(literal).collect()))));
                I::CopyList { d, k: idx(self.c.consts.len() - 1)? }
            }
            Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) if xs.len() > MAX_WINDOW => {
                let a = self.gather(xs.iter())?;
                match e {
                    Expr::List(_) => I::Take { d, a },
                    Expr::SetLit(_) => I::Pack { what: Pack::Set, d, a },
                    _ => I::Pack { what: Pack::Tuple, d, a },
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
                    let a = self.gather(xs.iter().flat_map(|(k, v)| [k, v]))?;
                    return self.emit(I::Pack { what: Pack::Map, d, a }).map(drop);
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
                // `Ponto.norma` é o método do tipo; o valor de `Ponto` não o distingue de um `Ponto` sem campos.
                let last = match base.as_ref() {
                    Expr::Ident(n, _) if self.home(*n).is_none() => Some(n.as_str()),
                    Expr::Field { name, .. } => Some(name.as_str()),
                    _ => None,
                };
                match last.filter(|n| n.starts_with(char::is_uppercase)) {
                    Some(n) => I::GetMember { d, a, k: self.text(&format!("{n}.{name}"))? },
                    None => I::GetField { d, a, k: self.text(name)? },
                }
            }
            Expr::Try { expr } => {
                let a = self.temp()?;
                self.into(expr, a)?;
                if self.guard != 0 || self.top {
                    // Há `defer` pelo caminho, ou não há função de onde sair: sai como um erro.
                    I::TryRaise { d, a }
                } else {
                    if self.holds(1) {
                        let ok = self.emit(I::TryOr { a, to: 0 })?;
                        self.leave(1)?;
                        self.emit(I::Ret { a })?;
                        self.patch(ok)?;
                    }
                    I::Try { d, a }
                }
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
            Expr::Lambda { params, types, body, def } => {
                let name = def.as_ref().map_or(crate::typing::LAMBDA, |d| d.name.as_str());
                let sig = types.as_ref().and_then(|t| crate::typing::lambda_sig(name, params, t));
                let me = def.as_ref().map(|d| d.name).filter(|n| crate::parallel::uses(body, params, *n));
                let k = self.site(name, params.clone(), body.clone(), sig)?;
                self.c.sites[usize::from(k)].me = me;
                I::Lambda { d, k }
            }
            Expr::ListComp { expr, pattern, iter, cond } => return self.comprehension(expr, pattern, iter, cond.as_deref(), d),
            Expr::Go(e) => {
                let k = self.site(eval::GO_NAME, Vec::new().into(), eval::go_body(e), None)?;
                I::Go { d, k }
            }
            Expr::Spawn(e) => {
                let (n, a, k) = self.spawn_target(e)?;
                I::SpawnTask { n, d, a, k }
            }
            Expr::Train { model, config, .. } => {
                let a = self.temp()?;
                self.into(model, a)?;
                let first = self.next;
                for (_, e) in config {
                    let t = self.temp()?;
                    self.into(e, t)?;
                }
                if config.is_empty() {
                    self.temp()?;
                }
                self.c.kwargs.push(config.iter().map(|(k, _)| k.name.clone()).collect());
                self.emit(I::KwArgs { a: first, k: idx(self.c.kwargs.len() - 1)? })?;
                I::Ai { what: Ai::Train, d, a }
            }
            Expr::Infer { model, input } | Expr::Embed { model, input } => {
                let a = self.temp()?;
                self.into(model, a)?;
                let b = self.temp()?;
                self.into(input, b)?;
                I::Ai { what: if matches!(e, Expr::Infer { .. }) { Ai::Infer } else { Ai::Embed }, d, a }
            }
        };
        self.emit(i).map(drop)
    }

    /// Os elementos de um literal grande, um a um para uma lista. Devolve o registo dela.
    fn gather<'a>(&mut self, xs: impl Iterator<Item = &'a Expr>) -> R<u16> {
        let out = self.temp()?;
        self.emit(I::List { d: out, a: out, n: 0 })?;
        for x in xs {
            let saved = self.next;
            let t = self.temp()?;
            self.into(x, t)?;
            self.emit(I::Push { d: out, a: t })?;
            self.next = saved;
        }
        Ok(out)
    }

    /// Os elementos de um literal, em registos seguidos.
    fn window(&mut self, xs: &[Expr]) -> R<u16> {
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
    /// juntam-se num só, no fim.
    fn args(&mut self, args: &[CallArg]) -> R<u8> {
        let positional = args.iter().filter(|a| matches!(a, CallArg::Positional(_))).count();
        let first = self.next;
        for a in args {
            let t = self.temp()?;
            self.into(a.expr(), t)?;
        }
        let mut n = args.len();
        if positional < args.len() {
            let is_named = |a: &CallArg| matches!(a, CallArg::Named(..));
            if args[..positional].iter().any(is_named) {
                // `f(1, c: 2, 3)`: avaliam-se por ordem, mas os nomeados passam para o fim.
                let from = self.next;
                let order = (0..args.len()).filter(|i| !is_named(&args[*i])).chain((0..args.len()).filter(|i| is_named(&args[*i])));
                let mut moves = Vec::with_capacity(args.len());
                for i in order {
                    let t = self.temp()?;
                    self.emit(I::Take { d: t, a: first + idx(i)? })?;
                    moves.push(t);
                }
                for (i, t) in moves.into_iter().enumerate() {
                    self.emit(I::Take { d: first + idx(i)?, a: t })?;
                }
                self.next = from;
            }
            let names = args.iter().filter_map(|a| if let CallArg::Named(k, _) = a { Some(k.clone()) } else { None }).collect();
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
            Expr::Ident(name, _) if self.home(*name).is_none() => {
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
            Expr::Ident(name, _) if self.home(*name).is_none() => I::CallName { n, d, a, k: self.name(*name)? },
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

    /// Abre um bloco que liga `names` e corre `stmts`.
    fn open(&mut self, names: &[Name], stmts: &[Spanned<Stmt>]) -> R<()> {
        let scope = names.iter().any(|n| self.is_captured(*n))
            || stmts.iter().any(|s| match &s.node {
                Stmt::Let { name, .. } => self.is_captured(*name),
                Stmt::LetPat { pattern, .. } => pattern.names().iter().any(|n| self.is_captured(*n)),
                _ => false,
            });
        if scope {
            self.emit(I::Open)?;
            self.scopes = self.scopes.checked_add(1).ok_or(TOO_BIG)?;
        }
        let first = self.locals.len();
        self.blocks.push(Open { first, scope, defers: Vec::new(), begins: Vec::new(), pads: Vec::new(), guard: self.guard });
        Ok(())
    }

    /// Corre `body` num bloco novo (ver [`Self::open`]); o que ele declarou larga-se no fim.
    fn scoped<T>(&mut self, names: &[Name], stmts: &[Spanned<Stmt>], body: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let (next, dirty) = (self.next, self.dirty.take());
        self.open(names, stmts)?;
        let r = body(self)?;
        self.release(self.blocks.len() - 1)?;
        let b = self.blocks.pop().ok_or("internal: block stack")?;
        self.locals.truncate(b.first);
        self.scopes -= u16::from(b.scope);
        (self.next, self.dirty) = (next, dirty);
        Ok(r)
    }

    /// Larga o que o bloco `b` tem.
    fn release(&mut self, b: usize) -> R<()> {
        let owned = self.owned(b);
        self.clear(owned)?;
        if self.blocks[b].scope {
            self.emit(I::Close)?;
        }
        Ok(())
    }

    /// Os registos das locais do bloco `b` que possam guardar algo para largar.
    fn owned(&self, b: usize) -> Option<(u16, u16)> {
        let end = self.blocks.get(b + 1).map_or(self.locals.len(), |n| n.first);
        self.locals[self.blocks[b].first..end]
            .iter()
            .filter(|l| !l.plain)
            .filter_map(|l| match l.home {
                Home::Reg(r) => Some((r, r + 1)),
                Home::Scope(_) => None,
            })
            .reduce(|(a, b), (x, y)| (a.min(x), b.max(y)))
    }

    /// Se os blocos a partir do número `depth` têm algo para largar.
    fn holds(&self, depth: usize) -> bool {
        (depth..self.blocks.len()).any(|b| self.blocks[b].scope || self.owned(b).is_some())
    }

    /// Sai dos blocos a partir do número `depth`, do mais de dentro para o mais de fora:
    /// corre os `defer` de cada um e larga o que ele tinha. O da função larga-o o `Ret`. Um erro daqui em
    /// diante já não é destes blocos: quem chama repõe o `guard` depois do salto.
    fn leave(&mut self, depth: usize) -> R<()> {
        for b in (depth..self.blocks.len()).rev() {
            let n = self.blocks[b].defers.len();
            if n > 0 {
                let at = self.emit(I::Defers { to: 0 })?;
                self.blocks[b].begins.push((at, n));
                self.guard = self.blocks[b].guard;
            }
            if b > 0 {
                self.release(b)?;
            }
        }
        Ok(())
    }

    fn block(&mut self, b: &Block) -> R<()> {
        self.scoped(&[], b, |g| g.stmts(b))
    }

    /// Os statements do bloco aberto, e os `defer` deles no fim.
    fn stmts(&mut self, b: &[Spanned<Stmt>]) -> R<()> {
        let me = self.blocks.len() - 1;
        for s in b {
            if self.debug {
                self.at(s.line, &s.span)?;
                self.emit(I::Stmt)?;
            }
            self.stmt(s)?;
            if matches!(s.node, Stmt::Defer(_)) {
                self.blocks[me].defers.push(self.locals.len());
            }
            // Um erro a partir daqui corre os `defer` que já passaram, com as variáveis já declaradas.
            let n = self.blocks[me].defers.len();
            let same = |&(p, m): &(usize, usize)| m == n && self.c.pads[p].from == self.next;
            if n > 0 && !self.blocks[me].pads.last().is_some_and(same) {
                self.c.pads.push(Pad { entry: 0, from: self.next, scopes: self.scopes, failed: false });
                let id = self.c.pads.len();
                self.blocks[me].pads.push((id - 1, n));
                self.guard = idx(id)?;
            }
        }
        self.run_defers(b)
    }

    /// O fim normal do bloco aberto, e o código dos `defer` dele, que todas as saídas partilham: do último
    /// para o primeiro, e no fim volta a quem o chamou (ou levanta o erro).
    fn run_defers(&mut self, b: &[Spanned<Stmt>]) -> R<()> {
        let me = self.blocks.len() - 1;
        let views = std::mem::take(&mut self.blocks[me].defers);
        if views.is_empty() {
            return Ok(());
        }
        let place = self.place;
        let begin = self.emit(I::Defers { to: 0 })?;
        self.blocks[me].begins.push((begin, views.len()));
        let over = self.emit(I::Jmp { to: 0 })?;
        let mut entries = vec![0; views.len()];
        let defers = b.iter().filter_map(|s| if let Stmt::Defer(e) = &s.node { Some((s, e)) } else { None });
        for (i, ((s, e), locals)) in defers.zip(&views).enumerate().collect::<Vec<_>>().into_iter().rev() {
            entries[i] = self.here();
            // Um nome é o que era quando se escreveu o `defer`: uma variável declarada depois não conta.
            let later = self.locals.split_off(*locals);
            self.c.pads.push(Pad { entry: 0, from: self.next, scopes: self.scopes, failed: true });
            let pad = self.c.pads.len() - 1;
            self.guard = idx(pad + 1)?;
            self.at(s.line, &s.span)?;
            let saved = self.next;
            let t = self.reg_unused(e)?;
            self.soil(t);
            let dirty = self.dirty.take();
            self.clear(dirty)?;
            self.next = saved;
            self.locals.extend(later);
            self.c.pads[pad].entry = self.here();
        }
        self.guard = self.blocks[me].guard;
        self.emit(I::EndDefers)?;
        self.patch(over)?;
        self.place = place;
        for (at, n) in std::mem::take(&mut self.blocks[me].begins) {
            self.aim(at, entries[n - 1])?;
        }
        for (pad, n) in std::mem::take(&mut self.blocks[me].pads) {
            self.c.pads[pad].entry = entries[n - 1];
        }
        Ok(())
    }

    /// O valor de `b` (o da última expressão) para `d`.
    fn block_value(&mut self, b: &Block, d: u16) -> R<()> {
        let outer = std::mem::replace(&mut self.in_value, true);
        // Um ciclo de fora não se alcança daqui de dentro.
        let loops = std::mem::take(&mut self.loops);
        let place = self.place;
        let r = self.scoped(&[], b, |g| {
            let Some((last, init)) = b.split_last() else { return g.load(Value::Nil, d) };
            g.stmts(init)?;
            g.at(last.line, &last.span)?;
            match &last.node {
                Stmt::Expr(e) => g.into(e, d)?,
                Stmt::If { cond, then_block, else_block } => g.if_value(cond, then_block, else_block.as_ref(), d)?,
                Stmt::Match { scrutinee, arms } => g.matches(scrutinee, arms, Some(d))?,
                Stmt::IfLet { name, expr, then_block, else_block } => {
                    g.if_let(*name, expr, then_block, else_block.as_ref(), Some(d))?;
                }
                Stmt::Spawn(e) => {
                    let (n, a, k) = g.spawn_target(e)?;
                    g.emit(I::SpawnTask { n, d, a, k })?;
                }
                // Um `defer` sem nada a seguir não corre: é o último passo do bloco.
                Stmt::Defer(_) => return g.load(Value::Nil, d),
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

    /// Um `if let`, com valor (para `d`) ou sem ele.
    fn if_let(&mut self, name: Name, e: &Expr, then: &Block, other: Option<&Block>, d: Option<u16>) -> R<()> {
        let outer = self.dirty.take();
        let saved = self.next;
        let v = self.temp()?;
        self.into(e, v)?;
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        let j = self.emit(I::JNil { a: v, to: 0 })?;
        self.scoped(&[name], if d.is_some() { &[] } else { then }, |g| {
            g.own(name, v, false)?;
            match d {
                Some(d) => g.block_value(then, d),
                None => g.stmts(then),
            }
        })?;
        let end = match (other, d) {
            (None, None) => None,
            _ => Some(self.emit(I::Jmp { to: 0 })?),
        };
        self.patch(j)?;
        match (other, d) {
            (Some(b), Some(d)) => self.block_value(b, d)?,
            (Some(b), None) => self.block(b)?,
            (None, Some(d)) => self.load(Value::Nil, d)?,
            (None, None) => {}
        }
        if let Some(end) = end {
            self.patch(end)?;
        }
        self.next = saved;
        self.dirty = outer;
        Ok(())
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
            let names = arm.pattern.names();
            let first = self.next;
            self.c.patterns.push((arm.pattern.clone(), first));
            let k = idx(self.c.patterns.len() - 1)?;
            let miss = self.emit(I::Match { a: v, k, to: 0 })?;
            let mut refused = (Vec::new(), false);
            self.scoped(&names, if d.is_some() { &[] } else { &arm.body }, |g| {
                for _ in &names {
                    g.temp()?;
                }
                for (i, n) in names.iter().enumerate() {
                    g.own(*n, first + idx(i)?, false)?;
                }
                if let Some(c) = &arm.guard {
                    refused = (g.unless(c)?, g.blocks.last().is_some_and(|b| b.scope));
                    let tested = g.dirty.take();
                    g.clear(tested)?;
                }
                match d {
                    Some(d) => g.block_value(&arm.body, d),
                    // O corpo corre no próprio escopo das ligações.
                    None => g.stmts(&arm.body),
                }
            })?;
            ends.push(self.emit(I::Jmp { to: 0 })?);
            if arm.guard.is_some() {
                // A guarda disse que não: larga o que o padrão ligou e segue para o braço seguinte.
                let (js, scope) = refused;
                self.patch_all(js)?;
                if scope {
                    self.emit(I::Close)?;
                }
                if !names.is_empty() {
                    self.clear(Some((first, first + idx(names.len())?)))?;
                }
            }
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

    fn stmt(&mut self, s: &Spanned<Stmt>) -> R<()> {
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
        let first = self.blocks.last().map_or(0, |b| b.first);
        if let Some(l) = self.locals[first..].iter_mut().rev().find(|l| l.name == name) {
            if let Home::Reg(reg) = l.home {
                l.plain &= plain;
                return Ok((reg, false));
            }
        }
        let reg = self.temp()?;
        Ok((reg, true))
    }

    /// Verifica a anotação de um `let` com padrão, no valor ainda inteiro.
    fn check_let(&mut self, p: &Pattern, check: Option<Rc<crate::typing::Check>>, a: u16) -> R<()> {
        if let Some(check) = check {
            self.c.lets.push((p.to_string().as_str().into(), check));
            let k = idx(self.c.lets.len() - 1)?;
            self.emit(I::CheckLet { a, k })?;
        }
        Ok(())
    }

    /// Desfaz o registo `v` com um padrão que tem de casar. Devolve o primeiro registo das ligações.
    fn fit(&mut self, p: &Pattern, v: u16) -> R<u16> {
        let first = self.next;
        for _ in p.names() {
            self.temp()?;
        }
        self.c.patterns.push((p.clone(), first));
        let k = idx(self.c.patterns.len() - 1)?;
        self.emit(I::Fit { a: v, k })?;
        Ok(first)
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
                    self.own(*name, reg, plain)?;
                }
                // O valor de uma variável de escopo saiu do registo.
                return Ok(new && self.local(*name).is_some());
            }
            Stmt::LetPat { pattern, ty, value } => {
                let check = ty.as_ref().and_then(|t| crate::typing::let_check(s, t));
                // Os valores ficam em registos seguidos; um nome repetido no bloco passa a ser o novo.
                let (a, names) = match pattern.flat() {
                    Some(names) if names.len() > 1 => {
                        let a = self.next;
                        for _ in 0..names.len() {
                            self.temp()?;
                        }
                        self.into(value, a)?;
                        self.check_let(pattern, check, a)?;
                        self.emit(I::Unpack { who_let: true, a, n: idx(names.len())? })?;
                        (a, names)
                    }
                    _ => {
                        let v = self.temp()?;
                        self.into(value, v)?;
                        self.check_let(pattern, check, v)?;
                        (self.fit(pattern, v)?, pattern.names().into_iter().map(Some).collect())
                    }
                };
                let first = self.blocks.last().map_or(0, |b| b.first);
                for (i, n) in names.iter().enumerate() {
                    let from = a + idx(i)?;
                    let Some(n) = n else {
                        self.clear(Some((from, from + 1)))?;
                        continue;
                    };
                    // Um nome que o bloco já tem é a mesma variável.
                    match self.locals[first..].iter_mut().rev().find(|l| l.name == *n) {
                        Some(Local { home: Home::Reg(d), plain, .. }) => {
                            *plain = false;
                            let d = *d;
                            self.emit(I::Take { d, a: from })?;
                        }
                        _ => self.own(*n, from, false)?,
                    }
                }
                return Ok(true);
            }
            Stmt::Assign { name, value } => match self.home(*name) {
                Some(Home::Reg(d)) => self.assign(value, d)?,
                Some(Home::Scope(s)) => {
                    let a = self.temp()?;
                    self.into(value, a)?;
                    let k = self.name(*name)?;
                    self.emit(I::SetOwn { a, s, k })?;
                }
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
            Stmt::Return(e) if self.in_value => {
                if let Some(e) = e {
                    self.reg_unused(e)?;
                }
                self.fail(Err_::E0580, eval::EXPR_FLOW)?;
            }
            Stmt::Break | Stmt::Continue if self.loops.is_empty() && self.in_value => self.fail(Err_::E0580, eval::EXPR_FLOW)?,
            // A análise apanha-o antes (E0451); sem ela, acaba a função.
            Stmt::Break | Stmt::Continue if self.loops.is_empty() => return self.stmt_inner(&Stmt::Return(None)),
            Stmt::Return(None) => {
                let guard = self.guard;
                self.leave(0)?;
                self.emit(I::RetNil)?;
                self.guard = guard;
            }
            Stmt::Return(Some(e)) if self.guard != 0 => {
                // O código dos `defer` usa os registos de cima: o resultado espera num que é só dele.
                let a = match self.result {
                    Some(a) => a,
                    None => return Err("internal: no register for the result"),
                };
                self.into(e, a)?;
                let dirty = self.dirty.take();
                self.clear(dirty)?;
                let guard = self.guard;
                self.leave(0)?;
                self.emit(I::Ret { a })?;
                self.guard = guard;
            }
            Stmt::Return(Some(e)) => {
                let mut a = self.reg(e, &[])?;
                self.dirty = None; // o `Ret` limpa tudo
                if self.holds(1) {
                    // O resultado pode ser uma das variáveis que morrem agora.
                    let t = self.temp()?;
                    self.emit(I::Take { d: t, a })?;
                    a = t;
                }
                self.leave(0)?;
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
                self.if_let(*name, expr, then_block, else_block.as_ref(), None)?;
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
                let Some(l) = self.loops.last() else { return Err("internal: loop stack") };
                // Salta por cima do fim dos blocos de dentro: larga já o que eles tinham, e o valor de um
                // `match` a meio.
                let (from, depth) = (l.from, l.depth);
                let guard = self.guard;
                self.leave(depth)?;
                self.clear(Some((from, end)))?;
                let j = self.emit(I::Jmp { to: 0 })?;
                self.guard = guard;
                let l = &mut self.loops[n - 1];
                if matches!(s, Stmt::Break) { l.breaks.push(j) } else { l.continues.push(j) }
            }
            Stmt::Defer(_) => {} // corre no fim do bloco (ver `stmts`)
            Stmt::Spawn(e) => {
                let (n, a, k) = self.spawn_target(e)?;
                self.emit(I::Spawn { n, a, k })?;
            }
            Stmt::Select { cases, default } => self.select(cases, default.as_ref())?,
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
            Expr::Ident(name, _) => match self.home(*name) {
                Some(Home::Reg(d)) => {
                    let a = self.reg(target, &[value])?;
                    let i = self.arith(op, d, a, value)?;
                    self.emit(i)?;
                }
                Some(Home::Scope(s)) => {
                    let k = self.name(*name)?;
                    let a = self.temp()?;
                    self.emit(I::GetOwn { d: a, s, k })?;
                    let i = self.arith(op, a, a, value)?;
                    self.emit(i)?;
                    self.emit(I::SetOwn { a, s, k })?;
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
            _ => self.fail(Err_::E0540, "the target of a compound assignment must be a name, a field, or an index")?,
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
        self.loops.push(Loop { from, depth: self.blocks.len(), breaks: Vec::new(), continues: Vec::new() });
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
            self.emit(I::ForPrep { a, vars: if ayize_parser::pattern::takes_pairs(vars) { 2 } else { 1 } })?;
            false
        };
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        let top = self.here();
        let done = self.emit(if lazy { I::NextInt { a, to: 0 } } else { I::NextItem { a, to: 0 } })?;
        let from = self.next;
        // `for` sem variáveis não existe; com várias, desempacota-se o item no sítio.
        let one = vars.len() == 1;
        let breaks = self.body(
            from,
            |g| {
                g.scoped(vars, body, |g| {
                    for _ in vars {
                        g.temp()?;
                    }
                    if !one {
                        g.emit(I::Unpack { who_let: false, a: from, n: idx(vars.len())? })?;
                    }
                    for (i, v) in vars.iter().enumerate() {
                        let plain = lazy && one && !g.is_tainted(*v);
                        g.own(*v, from + idx(i)?, plain)?;
                    }
                    // O corpo corre no escopo das variáveis (um `let` com o nome de uma substitui-a).
                    g.stmts(body)
                })
            },
            |g| g.jump_back(top),
        )?;
        self.patch(done)?;
        self.patch_all(breaks)?;
        if !lazy {
            self.emit(I::Clear { a: state, n: 1 })?;
        }
        Ok(())
    }

    // ── Closures, tarefas, `select` e comprehensions ──

    /// Um sítio do programa onde se cria uma closure.
    fn site(
        &mut self,
        name: &str,
        params: std::sync::Arc<[Name]>,
        body: std::sync::Arc<Block>,
        sig: Option<std::sync::Arc<crate::typing::Sig>>,
    ) -> R<u16> {
        self.c.sites.push(Site { name: Rc::from(name), params, body, sig, me: None, code: Rc::default() });
        idx(self.c.sites.len() - 1)
    }

    /// Os argumentos de `spawn f(args)`: quantos são, onde começam, e o nome de `f`.
    fn spawn_target(&mut self, e: &Expr) -> R<(u8, u16, u16)> {
        let a = self.next;
        let (name, args) = match e {
            Expr::Call { callee, args } => match callee.as_ref() {
                Expr::Ident(name, _) => (name, args),
                // `spawn f(x).wait()`: o `spawn` apanha a expressão toda.
                Expr::Field { base, .. } if matches!(base.as_ref(), Expr::Call { .. }) => {
                    self.fail(Err_::E0575, eval::SPAWN_METHOD)?;
                    return Ok((0, a, 0));
                }
                _ => {
                    self.fail(Err_::E0575, eval::SPAWN_TARGET)?;
                    return Ok((0, a, 0));
                }
            },
            _ => {
                self.fail(Err_::E0575, eval::SPAWN_TARGET)?;
                return Ok((0, a, 0));
            }
        };
        let n = self.args(args)?;
        Ok((n, a, self.text(name.as_str())?))
    }

    fn select(&mut self, cases: &[ayize_parser::ast::SelectCase], default: Option<&Block>) -> R<()> {
        // Os canais e os valores a enviar ficam até ao fim do statement.
        let a = self.next;
        let mut sends = Vec::with_capacity(cases.len());
        for c in cases {
            let (chan, value) = match &c.op {
                SelectOp::Recv { chan, .. } => (chan, None),
                SelectOp::Send { chan, value } => (chan, Some(value)),
            };
            sends.push(value.is_some());
            for e in std::iter::once(chan).chain(value) {
                let t = self.temp()?;
                self.into(e, t)?;
                self.soil(t);
            }
        }
        let v = self.temp()?;
        self.soil(v);
        self.c.selects.push(Select { sends, default: default.is_some(), to: vec![0; cases.len() + 1] });
        let k = self.c.selects.len() - 1;
        self.emit(I::Select { a, v, k: idx(k)? })?;
        let mut ends = Vec::new();
        for (i, c) in cases.iter().enumerate() {
            self.c.selects[k].to[i] = self.here();
            let var = match &c.op {
                SelectOp::Recv { var: Some(n), .. } => vec![*n],
                _ => Vec::new(),
            };
            self.scoped(&var, &c.body, |g| {
                for n in &var {
                    g.own(*n, v, false)?;
                }
                g.stmts(&c.body)
            })?;
            ends.push(self.emit(I::Jmp { to: 0 })?);
        }
        self.c.selects[k].to[cases.len()] = self.here();
        if let Some(b) = default {
            self.block(b)?;
        }
        self.patch_all(ends)
    }

    /// `[expr for var in iter if cond]`. Não cede a vez.
    fn comprehension(&mut self, expr: &Expr, pattern: &Pattern, iter: &Expr, cond: Option<&Expr>, d: u16) -> R<()> {
        let outer = self.dirty.take();
        let out = self.temp()?;
        self.emit(I::List { d: out, a: out, n: 0 })?;
        let a = self.temp()?;
        let state = self.temp()?;
        let ints = if let Expr::Range { start, end, inclusive } = iter {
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
            self.emit(I::CompPrep { a, pairs: matches!(pattern, Pattern::Tuple(_)) })?;
            false
        };
        let dirty = self.dirty.take();
        self.clear(dirty)?;
        let top = self.here();
        let done = self.emit(I::CompNext { a, to: 0 })?;
        self.scoped(&pattern.names(), &[], |g| {
            let reg = g.temp()?;
            match pattern {
                Pattern::Binding(var) => {
                    let plain = ints && !g.is_tainted(*var);
                    g.own(*var, reg, plain)?;
                }
                p => {
                    let first = g.fit(p, reg)?;
                    for (i, n) in p.names().into_iter().enumerate() {
                        g.own(n, first + idx(i)?, false)?;
                    }
                }
            }
            let (js, tested) = match cond {
                Some(c) => (g.unless(c)?, g.dirty.take()),
                None => (Vec::new(), None),
            };
            g.clear(tested)?;
            let t = g.temp()?;
            g.into(expr, t)?;
            let dirty = g.dirty.take();
            g.clear(dirty)?;
            g.emit(I::Push { d: out, a: t })?;
            g.patch_all(js)?;
            g.clear(tested)
        })?;
        self.jump_back(top)?;
        self.patch(done)?;
        self.emit(I::Clear { a: state, n: 1 })?;
        self.emit(I::Take { d, a: out })?;
        self.dirty = outer;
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
