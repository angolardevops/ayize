//! Motor B: bytecode de registos. Cada função é uma lista plana de instruções de 8 bytes sobre os lugares
//! do frame, e uma chamada não usa a pilha do Rust.

use super::closures::bad_type;
use super::resolve::{At, Check, E, F, P, S};
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

/// `d`, `a`, `b` são registos; `k` é uma constante da função; `to` é um salto relativo.
#[derive(Clone, Copy)]
enum I {
    Const { d: u16, k: u16 },
    Move { d: u16, a: u16 },
    AddRR { d: u16, a: u16, b: u16 }, AddRK { d: u16, a: u16, k: u16 },
    SubRR { d: u16, a: u16, b: u16 }, SubRK { d: u16, a: u16, k: u16 },
    MulRR { d: u16, a: u16, b: u16 }, MulRK { d: u16, a: u16, k: u16 },
    DivRR { d: u16, a: u16, b: u16 }, DivRK { d: u16, a: u16, k: u16 },
    ModRR { d: u16, a: u16, b: u16 }, ModRK { d: u16, a: u16, k: u16 },
    EqRR { d: u16, a: u16, b: u16 }, NeRR { d: u16, a: u16, b: u16 },
    LtRR { d: u16, a: u16, b: u16 }, GtRR { d: u16, a: u16, b: u16 },
    LeRR { d: u16, a: u16, b: u16 }, GeRR { d: u16, a: u16, b: u16 },
    /// Comparar e saltar se for falso.
    JEqRR { a: u16, b: u16, to: i16 }, JEqRK { a: u16, k: u16, to: i16 },
    JNeRR { a: u16, b: u16, to: i16 }, JNeRK { a: u16, k: u16, to: i16 },
    JLtRR { a: u16, b: u16, to: i16 }, JLtRK { a: u16, k: u16, to: i16 },
    JGtRR { a: u16, b: u16, to: i16 }, JGtRK { a: u16, k: u16, to: i16 },
    JLeRR { a: u16, b: u16, to: i16 }, JLeRK { a: u16, k: u16, to: i16 },
    JGeRR { a: u16, b: u16, to: i16 }, JGeRK { a: u16, k: u16, to: i16 },
    /// Salta se `a` for falso (ou verdadeiro).
    JF { a: u16, to: i16 },
    JT { a: u16, to: i16 },
    Jmp { to: i16 },
    /// O salto para trás de um `while`: cede a vez.
    Back { to: i16 },
    /// `a + 1` é o contador e `a + 2` o limite: copia para `a` e avança, ou salta para o fim.
    Next { a: u16, to: i16 },
    /// Valida os limites do intervalo em `a + 1` e `a + 2`.
    Range { a: u16 },
    /// Troca o iterável em `a + 2` por uma cópia da lista, e põe o contador a zero.
    Iter { a: u16 },
    NextItem { a: u16, to: i16 },
    Index { d: u16, a: u16, b: u16 },
    SetIndex { a: u16, i: u16, v: u16 },
    /// Chama `f` com os argumentos a partir de `a`; o resultado fica em `a`.
    Call { f: u16, a: u16 },
    Print { a: u16, n: u16 },
    List { d: u16, a: u16, n: u16 },
    /// `names[m]` sobre `a`, com `n` argumentos a seguir; o resultado fica em `a`.
    Method { m: u16, a: u16, n: u16 },
    Ret { a: u16 },
    RetNil,
}

struct Code_ {
    code: Vec<I>,
    lines: Vec<u32>,
    consts: Vec<Value>,
    names: Vec<Rc<str>>,
    checks: Vec<Check>,
    ret: Check,
    regs: u16,
}

struct Gen {
    c: Code_,
    next: u16,
    line: u32,
}

impl Gen {
    fn emit(&mut self, i: I) -> usize {
        self.c.code.push(i);
        self.c.lines.push(self.line);
        self.c.code.len() - 1
    }

    fn konst(&mut self, v: &Value) -> u16 {
        self.c.consts.push(v.clone());
        (self.c.consts.len() - 1) as u16
    }

    fn temp(&mut self) -> u16 {
        let t = self.next;
        self.next += 1;
        self.c.regs = self.c.regs.max(self.next);
        t
    }

    /// Acerta o salto em `at` para a próxima instrução.
    fn patch(&mut self, at: usize) {
        let delta = i16::try_from(self.c.code.len() - at).expect("prototype: jump too long");
        match &mut self.c.code[at] {
            I::JEqRR { to, .. } | I::JEqRK { to, .. } | I::JNeRR { to, .. } | I::JNeRK { to, .. } | I::JLtRR { to, .. } | I::JLtRK { to, .. }
            | I::JGtRR { to, .. } | I::JGtRK { to, .. } | I::JLeRR { to, .. } | I::JLeRK { to, .. } | I::JGeRR { to, .. } | I::JGeRK { to, .. }
            | I::JF { to, .. } | I::JT { to, .. } | I::Jmp { to } | I::Next { to, .. } | I::NextItem { to, .. } => *to = delta,
            _ => unreachable!(),
        }
    }

    fn back(&mut self, to: usize) {
        let delta = i16::try_from(self.c.code.len() - to).expect("prototype: jump too long");
        self.emit(I::Back { to: -delta });
    }

    /// O registo onde está `e`: o da variável, ou um temporário.
    fn reg(&mut self, e: &E) -> u16 {
        if let E::Local(s) = e {
            return *s;
        }
        let t = self.temp();
        self.into(e, t);
        t
    }

    /// Avalia `e` para o registo `d`.
    fn into(&mut self, e: &E, d: u16) {
        let saved = self.next;
        match e {
            E::Const(v) => {
                let k = self.konst(v);
                self.emit(I::Const { d, k });
            }
            E::Local(a) => {
                self.emit(I::Move { d, a: *a });
            }
            E::Bin(op, l, r) => {
                let a = self.reg(l);
                let i = match (op, &**r) {
                    (BinOp::Add, E::Const(v)) => I::AddRK { d, a, k: self.konst(v) },
                    (BinOp::Sub, E::Const(v)) => I::SubRK { d, a, k: self.konst(v) },
                    (BinOp::Mul, E::Const(v)) => I::MulRK { d, a, k: self.konst(v) },
                    (BinOp::Div, E::Const(v)) => I::DivRK { d, a, k: self.konst(v) },
                    (BinOp::Mod, E::Const(v)) => I::ModRK { d, a, k: self.konst(v) },
                    (op, r) => {
                        let b = self.reg(r);
                        match op {
                            BinOp::Add => I::AddRR { d, a, b },
                            BinOp::Sub => I::SubRR { d, a, b },
                            BinOp::Mul => I::MulRR { d, a, b },
                            BinOp::Div => I::DivRR { d, a, b },
                            BinOp::Mod => I::ModRR { d, a, b },
                            BinOp::Eq => I::EqRR { d, a, b },
                            BinOp::Ne => I::NeRR { d, a, b },
                            BinOp::Lt => I::LtRR { d, a, b },
                            BinOp::Gt => I::GtRR { d, a, b },
                            BinOp::Le => I::LeRR { d, a, b },
                            BinOp::Ge => I::GeRR { d, a, b },
                            _ => unreachable!(),
                        }
                    }
                };
                self.emit(i);
            }
            E::And(l, r) | E::Or(l, r) => {
                self.into(l, d);
                let j = self.emit(if matches!(e, E::And(..)) { I::JF { a: d, to: 0 } } else { I::JT { a: d, to: 0 } });
                self.into(r, d);
                // O segundo operando também tem de ser booleano.
                let k = self.emit(I::JF { a: d, to: 1 });
                self.patch(k);
                self.patch(j);
            }
            E::Index(b, i) => {
                let a = self.reg(b);
                let b = self.reg(i);
                self.emit(I::Index { d, a, b });
            }
            E::Call(f, xs) => {
                let a = self.args(xs);
                self.emit(I::Call { f: *f, a });
                self.emit(I::Move { d, a });
            }
            E::Print(xs) => {
                let a = self.args(xs);
                self.emit(I::Print { a, n: xs.len() as u16 });
                self.emit(I::Move { d, a });
            }
            E::List(xs) => {
                let a = self.args(xs);
                self.emit(I::List { d, a, n: xs.len() as u16 });
            }
            E::Method(m, b, xs) => {
                let a = self.temp();
                self.into(b, a);
                self.args(xs);
                self.c.names.push(m.clone());
                self.emit(I::Method { m: (self.c.names.len() - 1) as u16, a, n: xs.len() as u16 });
                self.emit(I::Move { d, a });
            }
        }
        self.next = saved;
    }

    /// Avalia `xs` para registos seguidos; devolve o primeiro (existe sempre um, para o resultado).
    fn args(&mut self, xs: &[E]) -> u16 {
        let first = self.next;
        if xs.is_empty() {
            self.temp();
        }
        for x in xs {
            let t = self.temp();
            self.into(x, t);
        }
        first
    }

    /// Emite os saltos para quando `e` é falso, e devolve-os para acertar.
    fn unless(&mut self, e: &E) -> Vec<usize> {
        let saved = self.next;
        let r = match e {
            E::And(l, r) => {
                let mut js = self.unless(l);
                js.extend(self.unless(r));
                js
            }
            E::Bin(op, l, r) if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge) => {
                let a = self.reg(l);
                let to = 0;
                let i = if let E::Const(v) = &**r {
                    let k = self.konst(v);
                    match op {
                        BinOp::Eq => I::JEqRK { a, k, to },
                        BinOp::Ne => I::JNeRK { a, k, to },
                        BinOp::Lt => I::JLtRK { a, k, to },
                        BinOp::Gt => I::JGtRK { a, k, to },
                        BinOp::Le => I::JLeRK { a, k, to },
                        _ => I::JGeRK { a, k, to },
                    }
                } else {
                    let b = self.reg(r);
                    match op {
                        BinOp::Eq => I::JEqRR { a, b, to },
                        BinOp::Ne => I::JNeRR { a, b, to },
                        BinOp::Lt => I::JLtRR { a, b, to },
                        BinOp::Gt => I::JGtRR { a, b, to },
                        BinOp::Le => I::JLeRR { a, b, to },
                        _ => I::JGeRR { a, b, to },
                    }
                };
                vec![self.emit(i)]
            }
            e => {
                let a = self.reg(e);
                vec![self.emit(I::JF { a, to: 0 })]
            }
        };
        self.next = saved;
        r
    }

    fn block(&mut self, b: &[At]) {
        for At(line, s) in b {
            self.line = *line;
            let saved = self.next;
            self.stmt(s);
            self.next = saved;
        }
    }

    fn stmt(&mut self, s: &S) {
        match s {
            S::Set(d, e) => self.into(e, *d),
            S::SetIndex(b, i, v) => {
                let a = self.reg(b);
                let i = self.reg(i);
                let v = self.reg(v);
                self.emit(I::SetIndex { a, i, v });
            }
            S::Expr(e) => {
                let t = self.temp();
                self.into(e, t);
            }
            S::Ret(None) => {
                self.emit(I::RetNil);
            }
            S::Ret(Some(e)) => {
                let a = self.reg(e);
                self.emit(I::Ret { a });
            }
            S::If(c, t, e) => {
                let js = self.unless(c);
                self.block(t);
                if e.is_empty() {
                    js.into_iter().for_each(|j| self.patch(j));
                } else {
                    let end = self.emit(I::Jmp { to: 0 });
                    js.into_iter().for_each(|j| self.patch(j));
                    self.block(e);
                    self.patch(end);
                }
            }
            S::While(c, b) => {
                let top = self.c.code.len();
                let js = self.unless(c);
                self.block(b);
                self.back(top);
                js.into_iter().for_each(|j| self.patch(j));
            }
            S::Range(s, lo, hi, b) => {
                self.into(lo, s + 1);
                self.into(hi, s + 2);
                self.emit(I::Range { a: *s });
                self.repeat(I::Next { a: *s, to: 0 }, b);
            }
            S::Each(s, it, b) => {
                self.into(it, s + 2);
                self.emit(I::Iter { a: *s });
                self.repeat(I::NextItem { a: *s, to: 0 }, b);
            }
        }
    }

    fn repeat(&mut self, next: I, b: &[At]) {
        let top = self.emit(next);
        self.block(b);
        self.back(top);
        self.patch(top);
    }
}

fn compile(f: &F) -> Code_ {
    let c = Code_ { code: vec![], lines: vec![], consts: vec![], names: vec![], checks: f.checks.clone(), ret: f.ret, regs: f.slots.max(1) };
    let mut g = Gen { c, next: f.slots, line: 0 };
    g.block(&f.body);
    g.emit(I::RetNil);
    g.c
}

/// Uma chamada à espera: a função, a próxima instrução e onde começam os registos dela.
struct Frame {
    f: u16,
    pc: u32,
    base: u32,
}

pub fn run(p: &P) -> EvalResult<()> {
    let fns: Vec<Code_> = p.fns.iter().map(compile).collect();
    let mut stack: Vec<Value> = vec![Value::Nil; 256];
    let mut frames: Vec<Frame> = Vec::new();
    let mut f = p.main;
    let mut c = &fns[f as usize];
    let mut base = 0usize;
    let mut pc = 0usize;
    grow(&mut stack, c.regs as usize);
    let mut r = &mut stack[base..base + c.regs as usize];

    macro_rules! bin {
        ($o:ident, $d:expr, $a:expr, $b:expr) => {{
            let v = $o::apply(&r[$a as usize], $b)?;
            r[$d as usize] = v;
        }};
    }
    macro_rules! jump {
        ($o:ident, $a:expr, $b:expr, $to:expr) => {
            match $o::apply(&r[$a as usize], $b)? {
                Value::Bool(true) => {}
                Value::Bool(false) => pc = pc.wrapping_add_signed($to as isize - 1),
                v => return Err(not_bool(&v)),
            }
        };
    }
    loop {
        let i = c.code[pc];
        pc += 1;
        match i {
            I::Const { d, k } => r[d as usize] = copy(&c.consts[k as usize]),
            I::Move { d, a } => r[d as usize] = copy(&r[a as usize]),
            I::AddRR { d, a, b } => bin!(OpAdd, d, a, &r[b as usize]),
            I::AddRK { d, a, k } => bin!(OpAdd, d, a, &c.consts[k as usize]),
            I::SubRR { d, a, b } => bin!(OpSub, d, a, &r[b as usize]),
            I::SubRK { d, a, k } => bin!(OpSub, d, a, &c.consts[k as usize]),
            I::MulRR { d, a, b } => bin!(OpMul, d, a, &r[b as usize]),
            I::MulRK { d, a, k } => bin!(OpMul, d, a, &c.consts[k as usize]),
            I::DivRR { d, a, b } => bin!(OpDiv, d, a, &r[b as usize]),
            I::DivRK { d, a, k } => bin!(OpDiv, d, a, &c.consts[k as usize]),
            I::ModRR { d, a, b } => bin!(OpMod, d, a, &r[b as usize]),
            I::ModRK { d, a, k } => bin!(OpMod, d, a, &c.consts[k as usize]),
            I::EqRR { d, a, b } => bin!(OpEq, d, a, &r[b as usize]),
            I::NeRR { d, a, b } => bin!(OpNe, d, a, &r[b as usize]),
            I::LtRR { d, a, b } => bin!(OpLt, d, a, &r[b as usize]),
            I::GtRR { d, a, b } => bin!(OpGt, d, a, &r[b as usize]),
            I::LeRR { d, a, b } => bin!(OpLe, d, a, &r[b as usize]),
            I::GeRR { d, a, b } => bin!(OpGe, d, a, &r[b as usize]),
            I::JEqRR { a, b, to } => jump!(OpEq, a, &r[b as usize], to),
            I::JEqRK { a, k, to } => jump!(OpEq, a, &c.consts[k as usize], to),
            I::JNeRR { a, b, to } => jump!(OpNe, a, &r[b as usize], to),
            I::JNeRK { a, k, to } => jump!(OpNe, a, &c.consts[k as usize], to),
            I::JLtRR { a, b, to } => jump!(OpLt, a, &r[b as usize], to),
            I::JLtRK { a, k, to } => jump!(OpLt, a, &c.consts[k as usize], to),
            I::JGtRR { a, b, to } => jump!(OpGt, a, &r[b as usize], to),
            I::JGtRK { a, k, to } => jump!(OpGt, a, &c.consts[k as usize], to),
            I::JLeRR { a, b, to } => jump!(OpLe, a, &r[b as usize], to),
            I::JLeRK { a, k, to } => jump!(OpLe, a, &c.consts[k as usize], to),
            I::JGeRR { a, b, to } => jump!(OpGe, a, &r[b as usize], to),
            I::JGeRK { a, k, to } => jump!(OpGe, a, &c.consts[k as usize], to),
            I::JF { a, to } => match &r[a as usize] {
                Value::Bool(true) => {}
                Value::Bool(false) => pc = pc.wrapping_add_signed(to as isize - 1),
                v => return Err(not_bool(v)),
            },
            I::JT { a, to } => match &r[a as usize] {
                Value::Bool(false) => {}
                Value::Bool(true) => pc = pc.wrapping_add_signed(to as isize - 1),
                v => return Err(not_bool(v)),
            },
            I::Jmp { to } => pc = pc.wrapping_add_signed(to as isize - 1),
            I::Back { to } => {
                tick()?;
                pc = pc.wrapping_add_signed(to as isize - 1);
            }
            I::Range { a } => {
                if !matches!((&r[a as usize + 1], &r[a as usize + 2]), (Value::Int(_), Value::Int(_))) {
                    return Err(bad_type());
                }
            }
            I::Next { a, to } => {
                let a = a as usize;
                match (&r[a + 1], &r[a + 2]) {
                    (Value::Int(i), Value::Int(hi)) if i < hi => {
                        let i = *i;
                        r[a] = Value::Int(i);
                        r[a + 1] = Value::Int(i + 1);
                    }
                    _ => pc = pc.wrapping_add_signed(to as isize - 1),
                }
            }
            I::Iter { a } => {
                let a = a as usize;
                let xs = items(std::mem::replace(&mut r[a + 2], Value::Nil))?;
                r[a + 2] = Value::Tuple(Rc::new(xs));
                r[a + 1] = Value::Int(0);
            }
            I::NextItem { a, to } => {
                let a = a as usize;
                let (Value::Int(i), Value::Tuple(xs)) = (&r[a + 1], &r[a + 2]) else { unreachable!() };
                match xs.get(*i as usize).map(copy) {
                    Some(v) => {
                        let i = *i;
                        r[a] = v;
                        r[a + 1] = Value::Int(i + 1);
                    }
                    None => pc = pc.wrapping_add_signed(to as isize - 1),
                }
            }
            I::Index { d, a, b } => {
                let v = index(&r[a as usize], &r[b as usize])?;
                r[d as usize] = v;
            }
            I::SetIndex { a, i, v } => {
                let v = copy(&r[v as usize]);
                set_index(&r[a as usize], &r[i as usize], v)?;
            }
            I::List { d, a, n } => {
                let v = r[a as usize..(a + n) as usize].to_vec();
                r[d as usize] = Value::List(Rc::new(RefCell::new(v)));
            }
            I::Print { a, n } => {
                let v = crate::ayize_print(&r[a as usize..(a + n) as usize]);
                r[a as usize] = v;
            }
            I::Method { m, a, n } => {
                let (b, xs) = r[a as usize..=(a + n) as usize].split_first().unwrap();
                let v = crate::eval::dispatch_builtin_method(b, &c.names[m as usize], xs).map_err(crate::eval::native_err)?;
                r[a as usize] = v;
            }
            I::Call { f: g, a } => {
                if frames.len() >= MAX_DEPTH {
                    return Err(too_deep());
                }
                tick()?;
                let callee = &fns[g as usize];
                for (i, k) in callee.checks.iter().enumerate() {
                    if !k.ok(&r[a as usize + i]) {
                        return Err(bad_type());
                    }
                }
                frames.push(Frame { f, pc: pc as u32, base: base as u32 });
                f = g;
                c = callee;
                base += a as usize;
                pc = 0;
                grow(&mut stack, base + c.regs as usize);
                r = &mut stack[base..base + c.regs as usize];
            }
            I::Ret { .. } | I::RetNil => {
                let v = match i {
                    I::Ret { a } => std::mem::replace(&mut r[a as usize], Value::Nil),
                    _ => Value::Nil,
                };
                if !c.ret.ok(&v) {
                    return Err(bad_type());
                }
                // Larga já o que a função tinha, como o avaliador faz com o escopo dela.
                for x in r.iter_mut() {
                    *x = Value::Nil;
                }
                r[0] = v;
                let Some(fr) = frames.pop() else { return Ok(()) };
                f = fr.f;
                c = &fns[f as usize];
                base = fr.base as usize;
                pc = fr.pc as usize;
                r = &mut stack[base..base + c.regs as usize];
            }
        }
    }
}

#[inline(always)]
fn grow(stack: &mut Vec<Value>, need: usize) {
    if stack.len() < need {
        stack.resize(need * 2, Value::Nil);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uma_instrucao_cabe_em_oito_bytes() {
        assert_eq!(std::mem::size_of::<super::I>(), 8);
    }
}
