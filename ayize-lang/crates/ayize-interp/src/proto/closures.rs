//! Motor C: cada nó do programa torna-se uma closure Rust que chama as dos filhos. O trabalho de decidir
//! *o que* fazer (que operador, que forma têm os operandos) faz-se uma vez, ao compilar.

use super::resolve::{At, Check, E, F, P, S};
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

/// O estado de uma tarefa: os lugares de todas as chamadas activas, seguidos.
struct Vm {
    stack: Vec<Value>,
    base: usize,
    /// `(função, linha)` de cada chamada activa, para o traceback.
    frames: Vec<(u16, u32)>,
    line: u32,
    fns: Rc<[Code_]>,
}

type Node = Box<dyn Fn(&mut Vm) -> EvalResult<Value>>;
type Cond = Box<dyn Fn(&mut Vm) -> EvalResult<bool>>;
type Step = Box<dyn Fn(&mut Vm) -> EvalResult<Option<Value>>>;

struct Code_ {
    slots: usize,
    checks: Vec<Check>,
    ret: Check,
    body: Step,
}

impl Vm {
    #[inline(always)]
    fn get(&self, s: usize) -> &Value {
        &self.stack[self.base + s]
    }
    #[inline(always)]
    fn set(&mut self, s: usize, v: Value) {
        let i = self.base + s;
        self.stack[i] = v;
    }
}

/// Um operando: um lugar, uma constante ou outra expressão. Um tipo para cada, para o caso comum não
/// passar por uma chamada indirecta.
trait Arg: 'static {
    fn val(&self, vm: &mut Vm) -> EvalResult<Value>;
}
struct Loc(usize);
struct Con(Value);
impl Arg for Loc {
    #[inline(always)]
    fn val(&self, vm: &mut Vm) -> EvalResult<Value> {
        Ok(copy(vm.get(self.0)))
    }
}
impl Arg for Con {
    #[inline(always)]
    fn val(&self, _: &mut Vm) -> EvalResult<Value> {
        Ok(copy(&self.0))
    }
}
impl Arg for Node {
    #[inline(always)]
    fn val(&self, vm: &mut Vm) -> EvalResult<Value> {
        self(vm)
    }
}

/// Gera o código para cada forma dos dois operandos.
macro_rules! shapes {
    ($l:expr, $r:expr, $f:ident) => {
        match ($l, $r) {
            (E::Local(a), E::Local(b)) => $f(Loc(*a as usize), Loc(*b as usize)),
            (E::Local(a), E::Const(b)) => $f(Loc(*a as usize), Con(b.clone())),
            (E::Const(a), E::Local(b)) => $f(Con(a.clone()), Loc(*b as usize)),
            (E::Local(a), r) => $f(Loc(*a as usize), expr(r)),
            (l, E::Local(b)) => $f(expr(l), Loc(*b as usize)),
            (l, E::Const(b)) => $f(expr(l), Con(b.clone())),
            (E::Const(a), r) => $f(Con(a.clone()), expr(r)),
            (l, r) => $f(expr(l), expr(r)),
        }
    };
}

fn expr(e: &E) -> Node {
    match e {
        E::Const(v) => {
            let v = v.clone();
            Box::new(move |_| Ok(copy(&v)))
        }
        E::Local(s) => {
            let s = *s as usize;
            Box::new(move |vm| Ok(copy(vm.get(s))))
        }
        E::Bin(op, l, r) => {
            fn bin<O: Op, A: Arg, B: Arg>(a: A, b: B) -> Node {
                Box::new(move |vm| {
                    let a = a.val(vm)?;
                    let b = b.val(vm)?;
                    O::apply(&a, &b)
                })
            }
            macro_rules! go {
                ($o:ident) => {{
                    fn f<A: Arg, B: Arg>(a: A, b: B) -> Node {
                        bin::<$o, A, B>(a, b)
                    }
                    shapes!(&**l, &**r, f)
                }};
            }
            with_op!(op, go, unreachable!())
        }
        E::And(..) | E::Or(..) => {
            let c = cond(e);
            Box::new(move |vm| c(vm).map(Value::Bool))
        }
        E::Index(b, i) => {
            fn ix<A: Arg, B: Arg>(a: A, b: B) -> Node {
                Box::new(move |vm| {
                    let a = a.val(vm)?;
                    let b = b.val(vm)?;
                    index(&a, &b)
                })
            }
            if let E::Local(b) = &**b {
                // A lista num lugar: lê-se de lá, sem mexer na contagem de referências.
                let (b, i) = (*b as usize, expr(i));
                return Box::new(move |vm| {
                    let i = i(vm)?;
                    index(vm.get(b), &i)
                });
            }
            shapes!(&**b, &**i, ix)
        }
        E::List(xs) => {
            let xs: Vec<Node> = xs.iter().map(expr).collect();
            Box::new(move |vm| {
                let v = xs.iter().map(|x| x(vm)).collect::<EvalResult<Vec<_>>>()?;
                Ok(Value::List(Rc::new(RefCell::new(v))))
            })
        }
        E::Print(xs) => {
            let xs: Vec<Node> = xs.iter().map(expr).collect();
            Box::new(move |vm| {
                let v = xs.iter().map(|x| x(vm)).collect::<EvalResult<Vec<_>>>()?;
                Ok(crate::ayize_print(&v))
            })
        }
        E::Method(name, b, xs) => {
            let (name, b) = (name.clone(), expr(b));
            let xs: Vec<Node> = xs.iter().map(expr).collect();
            Box::new(move |vm| {
                let b = b(vm)?;
                let v = xs.iter().map(|x| x(vm)).collect::<EvalResult<Vec<_>>>()?;
                crate::eval::dispatch_builtin_method(&b, &name, &v).map_err(crate::eval::native_err)
            })
        }
        E::Call(f, xs) => {
            let f = *f as usize;
            let xs: Box<[Node]> = xs.iter().map(expr).collect();
            Box::new(move |vm| {
                // Os argumentos vão para o topo da pilha, onde começa o frame de quem é chamado.
                let top = vm.stack.len();
                for x in xs.iter() {
                    let v = x(vm)?;
                    vm.stack.push(v);
                }
                call(vm, f, top)
            })
        }
    }
}

fn call(vm: &mut Vm, f: usize, top: usize) -> EvalResult<Value> {
    if vm.frames.len() >= MAX_DEPTH {
        return Err(too_deep());
    }
    tick()?;
    let fns = vm.fns.clone();
    let c = &fns[f];
    for (i, k) in c.checks.iter().enumerate() {
        if !k.ok(&vm.stack[top + i]) {
            return Err(bad_type());
        }
    }
    vm.stack.resize(top + c.slots, Value::Nil);
    let (base, line) = (std::mem::replace(&mut vm.base, top), vm.line);
    vm.frames.push((f as u16, line));
    let r = (c.body)(vm)?.unwrap_or(Value::Nil);
    vm.frames.pop();
    vm.stack.truncate(top);
    vm.base = base;
    vm.line = line;
    if !c.ret.ok(&r) {
        return Err(bad_type());
    }
    Ok(r)
}

#[cold]
#[inline(never)]
pub(super) fn bad_type() -> Control {
    rt(Code::E0531, "prototype: value does not match its annotation")
}

/// Uma condição dá um `bool` directamente, sem passar por um `Value`.
fn cond(e: &E) -> Cond {
    match e {
        E::Bin(op, l, r) => {
            fn cmp<O: Op, A: Arg, B: Arg>(a: A, b: B) -> Cond {
                Box::new(move |vm| {
                    let a = a.val(vm)?;
                    let b = b.val(vm)?;
                    match O::apply(&a, &b)? {
                        Value::Bool(b) => Ok(b),
                        v => Err(not_bool(&v)),
                    }
                })
            }
            macro_rules! go {
                ($o:ident) => {{
                    fn f<A: Arg, B: Arg>(a: A, b: B) -> Cond {
                        cmp::<$o, A, B>(a, b)
                    }
                    shapes!(&**l, &**r, f)
                }};
            }
            with_op!(op, go, unreachable!())
        }
        E::And(l, r) => {
            let (l, r) = (cond(l), cond(r));
            Box::new(move |vm| Ok(l(vm)? && r(vm)?))
        }
        E::Or(l, r) => {
            let (l, r) = (cond(l), cond(r));
            Box::new(move |vm| Ok(l(vm)? || r(vm)?))
        }
        e => {
            let e = expr(e);
            Box::new(move |vm| match e(vm)? {
                Value::Bool(b) => Ok(b),
                v => Err(not_bool(&v)),
            })
        }
    }
}

/// Um bloco. `Some(v)` = `return v`.
fn block(b: &[At]) -> Step {
    let mut steps: Vec<Step> = b.iter().map(stmt).collect();
    match steps.len() {
        1 => steps.pop().unwrap(),
        2 => {
            let (b, a) = (steps.pop().unwrap(), steps.pop().unwrap());
            Box::new(move |vm| match a(vm)? {
                None => b(vm),
                r => Ok(r),
            })
        }
        _ => {
            let steps = steps.into_boxed_slice();
            Box::new(move |vm| {
                for s in steps.iter() {
                    if let Some(v) = s(vm)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            })
        }
    }
}

fn stmt(At(line, s): &At) -> Step {
    let line = *line;
    match s {
        S::Set(s, E::Bin(op, l, r)) => {
            let s = *s as usize;
            fn set<O: Op, A: Arg, B: Arg>(line: u32, s: usize, a: A, b: B) -> Step {
                Box::new(move |vm| {
                    vm.line = line;
                    let a = a.val(vm)?;
                    let b = b.val(vm)?;
                    let v = O::apply(&a, &b)?;
                    vm.set(s, v);
                    Ok(None)
                })
            }
            macro_rules! go {
                ($o:ident) => {{
                    match (&**l, &**r) {
                        (E::Local(a), E::Local(b)) => set::<$o, _, _>(line, s, Loc(*a as usize), Loc(*b as usize)),
                        (E::Local(a), E::Const(b)) => set::<$o, _, _>(line, s, Loc(*a as usize), Con(b.clone())),
                        (E::Const(a), E::Local(b)) => set::<$o, _, _>(line, s, Con(a.clone()), Loc(*b as usize)),
                        (E::Local(a), r) => set::<$o, _, _>(line, s, Loc(*a as usize), expr(r)),
                        (l, E::Local(b)) => set::<$o, _, _>(line, s, expr(l), Loc(*b as usize)),
                        (l, E::Const(b)) => set::<$o, _, _>(line, s, expr(l), Con(b.clone())),
                        (l, r) => set::<$o, _, _>(line, s, expr(l), expr(r)),
                    }
                }};
            }
            with_op!(op, go, unreachable!())
        }
        S::Set(s, e) => {
            let (s, e) = (*s as usize, expr(e));
            Box::new(move |vm| {
                vm.line = line;
                let v = e(vm)?;
                vm.set(s, v);
                Ok(None)
            })
        }
        S::SetIndex(b, i, v) => {
            let (i, v) = (expr(i), expr(v));
            if let E::Local(b) = b {
                let b = *b as usize;
                return Box::new(move |vm| {
                    vm.line = line;
                    let i = i(vm)?;
                    let v = v(vm)?;
                    set_index(vm.get(b), &i, v)?;
                    Ok(None)
                });
            }
            let b = expr(b);
            Box::new(move |vm| {
                vm.line = line;
                let b = b(vm)?;
                let i = i(vm)?;
                let v = v(vm)?;
                set_index(&b, &i, v)?;
                Ok(None)
            })
        }
        S::Expr(e) => {
            let e = expr(e);
            Box::new(move |vm| {
                vm.line = line;
                e(vm)?;
                Ok(None)
            })
        }
        S::Ret(None) => Box::new(|_| Ok(Some(Value::Nil))),
        S::Ret(Some(e)) => {
            let e = expr(e);
            Box::new(move |vm| {
                vm.line = line;
                e(vm).map(Some)
            })
        }
        S::If(c, t, e) => {
            let (c, t) = (cond(c), block(t));
            if e.is_empty() {
                return Box::new(move |vm| {
                    vm.line = line;
                    if c(vm)? {
                        t(vm)
                    } else {
                        Ok(None)
                    }
                });
            }
            let e = block(e);
            Box::new(move |vm| {
                vm.line = line;
                if c(vm)? {
                    t(vm)
                } else {
                    e(vm)
                }
            })
        }
        S::While(c, b) => {
            let (c, b) = (cond(c), block(b));
            Box::new(move |vm| {
                vm.line = line;
                while c(vm)? {
                    tick()?;
                    if let Some(v) = b(vm)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            })
        }
        S::Range(s, lo, hi, b) => {
            let (s, lo, hi, b) = (*s as usize, expr(lo), expr(hi), block(b));
            Box::new(move |vm| {
                vm.line = line;
                let (Value::Int(lo), Value::Int(hi)) = (lo(vm)?, hi(vm)?) else {
                    return Err(bad_type());
                };
                for i in lo..hi {
                    tick()?;
                    vm.set(s, Value::Int(i));
                    if let Some(v) = b(vm)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            })
        }
        S::Each(s, it, b) => {
            let (s, it, b) = (*s as usize, expr(it), block(b));
            Box::new(move |vm| {
                vm.line = line;
                for x in items(it(vm)?)? {
                    tick()?;
                    vm.set(s, x);
                    if let Some(v) = b(vm)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            })
        }
    }
}

pub fn run(p: &P) -> EvalResult<()> {
    let code = |f: &F| Code_ { slots: f.slots as usize, checks: f.checks.clone(), ret: f.ret, body: block(&f.body) };
    let mut vm = Vm { stack: Vec::with_capacity(1024), base: 0, frames: Vec::new(), line: 0, fns: p.fns.iter().map(code).collect() };
    call(&mut vm, p.main as usize, 0).map(|_| ())
}
