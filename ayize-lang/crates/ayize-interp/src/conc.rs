//! Cola entre o avaliador e o escalonador cooperativo ([`crate::sched`]): o
//! contexto de execução por-thread, as conversões `Value`↔`OwnedValue` (a fronteira
//! "share by communicating") e o arranque do programa dentro do escalonador.
//! (Sprint 1 do épico de concorrência.)

use crate::sched::{Ctx, OwnedValue, Scheduler};
use crate::value::{type_name, Value};
use crate::Env;
use ayize_parser::ast::Program;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

/// Contexto de concorrência da tarefa atual (um por OS-thread/goroutine).
pub struct ExecCtx {
    pub ctx: Ctx,
    pub program: Arc<Program>,
    pub base: Option<PathBuf>,
}

thread_local! {
    static EXEC: RefCell<Option<ExecCtx>> = const { RefCell::new(None) };
}

fn set_exec(e: ExecCtx) {
    EXEC.with(|c| *c.borrow_mut() = Some(e));
}
fn clear_exec() {
    EXEC.with(|c| *c.borrow_mut() = None);
}

fn with_ctx<T>(f: impl FnOnce(&ExecCtx) -> T) -> Result<T, String> {
    EXEC.with(|e| {
        e.borrow().as_ref().map(f).ok_or_else(|| {
            "E0570: spawn/chan/`<-` need a running program (use `ayize run`)".to_string()
        })
    })
}

// ── conversões: a fronteira onde só passam DADOS (não Rc partilhado) ──

/// Converte um `Value` no seu equivalente transferível. Erro para tipos que não
/// podem cruzar um canal (closures, structs, objetos da stdlib, …).
pub fn to_owned(v: &Value) -> Result<OwnedValue, String> {
    Ok(match v {
        Value::Nil => OwnedValue::Nil,
        Value::Int(n) => OwnedValue::Int(*n),
        Value::Float(x) => OwnedValue::Float(*x),
        Value::Bool(b) => OwnedValue::Bool(*b),
        Value::Str(s) => OwnedValue::Str((**s).clone()),
        Value::List(xs) => {
            OwnedValue::List(xs.borrow().iter().map(to_owned).collect::<Result<_, _>>()?)
        }
        Value::Tuple(xs) => OwnedValue::Tuple(xs.iter().map(to_owned).collect::<Result<_, _>>()?),
        Value::Map(m) => OwnedValue::Map(
            m.borrow()
                .iter()
                .map(|(k, v)| Ok::<_, String>((k.clone(), to_owned(v)?)))
                .collect::<Result<_, _>>()?,
        ),
        Value::Channel(id) => OwnedValue::Chan(*id),
        other => {
            return Err(format!(
                "E0571: a value of type {} cannot cross a channel \
                 (only int/float/bool/string/nil/list/tuple/map/channel)",
                type_name(other)
            ))
        }
    })
}

/// Reconstrói um `Value` (com `Rc` fresco) a partir do valor transferido.
pub fn from_owned(o: OwnedValue) -> Value {
    match o {
        OwnedValue::Nil => Value::Nil,
        OwnedValue::Int(n) => Value::Int(n),
        OwnedValue::Float(x) => Value::Float(x),
        OwnedValue::Bool(b) => Value::Bool(b),
        OwnedValue::Str(s) => Value::Str(Rc::new(s)),
        OwnedValue::List(xs) => {
            Value::List(Rc::new(RefCell::new(xs.into_iter().map(from_owned).collect())))
        }
        OwnedValue::Tuple(xs) => Value::Tuple(Rc::new(xs.into_iter().map(from_owned).collect())),
        OwnedValue::Map(m) => Value::Map(Rc::new(RefCell::new(
            m.into_iter().map(|(k, v)| (k, from_owned(v))).collect(),
        ))),
        OwnedValue::Chan(id) => Value::Channel(id),
    }
}

fn chan_id(v: &Value) -> Result<usize, String> {
    match v {
        Value::Channel(id) => Ok(*id),
        other => Err(format!("E0573: expected a channel, got {}", type_name(other))),
    }
}

// ── operações chamadas pelo avaliador ──

pub fn make_chan(cap: usize) -> Result<Value, String> {
    with_ctx(|e| Value::Channel(e.ctx.chan(cap)))
}

pub fn close(chan: &Value) -> Result<(), String> {
    let id = chan_id(chan)?;
    with_ctx(|e| e.ctx.close(id))
}

pub fn send(chan: &Value, value: &Value) -> Result<(), String> {
    let id = chan_id(chan)?;
    let ov = to_owned(value)?;
    if with_ctx(|e| e.ctx.send(id, ov))? {
        Ok(())
    } else if with_ctx(|e| e.ctx.is_shutdown())? {
        Err(DEADLOCK.into())
    } else {
        Err("E0572: send on a closed channel".into())
    }
}

pub fn recv(chan: &Value) -> Result<Value, String> {
    let id = chan_id(chan)?;
    match with_ctx(|e| e.ctx.recv(id))? {
        Some(o) => Ok(from_owned(o)),
        // canal fechado → `nil`; mas se foi o escalonador a abortar, é deadlock.
        None if with_ctx(|e| e.ctx.is_shutdown())? => Err(DEADLOCK.into()),
        None => Ok(Value::Nil),
    }
}

const DEADLOCK: &str = "E0576: deadlock — every task is blocked (no send can make progress)";

/// `spawn f(args)`: corre a função de topo `f` numa nova tarefa cooperativa, que
/// reconstrói o seu próprio environment a partir do `Program` partilhado.
pub fn spawn(fn_name: &str, args: &[Value]) -> Result<(), String> {
    let owned: Vec<OwnedValue> = args.iter().map(to_owned).collect::<Result<_, _>>()?;
    let name = fn_name.to_string();
    with_ctx(|e| {
        let program = e.program.clone();
        let base = e.base.clone();
        Scheduler::spawn(&e.ctx.sched, move |child| {
            set_exec(ExecCtx { ctx: child, program: program.clone(), base: base.clone() });
            if let Ok(env) = build_env(&program, base.as_deref()) {
                if let Some(f) = crate::lookup(&env, &name) {
                    let vals: Vec<Value> = owned.into_iter().map(from_owned).collect();
                    // Erro numa goroutine não derruba o processo, mas tem de ser
                    // VISÍVEL (não mascarado por um deadlock a jusante).
                    if let Err(e) = crate::call(f, vals) {
                        eprintln!("error in spawned `{name}`: {}", e.into_message());
                    }
                }
            }
            clear_exec();
        });
    })
}

// ── arranque ──

fn build_env(program: &Program, base: Option<&Path>) -> Result<Env, String> {
    let g = crate::global();
    crate::define_builtins(&g);
    let mut visited = HashSet::new();
    crate::define_program_into(program, &g, base, &mut visited)?;
    Ok(g)
}

/// Corre um programa (fonte) dentro do escalonador cooperativo — `main` é a tarefa
/// 0, na thread atual. Devolve o valor de `main`, ou erro (parse/exec/deadlock).
pub fn run_program(src: &str, base: Option<&Path>) -> Result<Value, String> {
    let program = Arc::new(crate::parse_src(src)?);
    let base_buf = base.map(Path::to_path_buf);
    let prog = program.clone();
    match Scheduler::run(move |ctx| {
        set_exec(ExecCtx { ctx, program: prog.clone(), base: base_buf.clone() });
        let r = build_env(&prog, base_buf.as_deref()).and_then(crate::run_loaded);
        clear_exec();
        r
    }) {
        Ok(r) => r,
        Err(deadlock) => Err(deadlock),
    }
}

#[cfg(test)]
mod tests {
    fn run_int(src: &str) -> i64 {
        match crate::try_run(src).unwrap() {
            Value::Int(n) => n,
            v => panic!("expected int, got {v:?}"),
        }
    }
    use crate::Value;

    #[test]
    fn ping() {
        assert_eq!(run_int("fn w(c){ c <- 42 } fn main(){ let c = chan()  spawn w(c)  return <- c }"), 42);
    }

    #[test]
    fn producer_sum() {
        let src = "fn p(c,n){ for i in 0..n { c <- i } } \
                   fn main(){ let c=chan(1)  spawn p(c,5)  let mut s=0  for _ in 0..5 { s += <- c }  return s }";
        assert_eq!(run_int(src), 10);
    }

    #[test]
    fn fan_in_is_deterministic() {
        let src = "fn p(c,b){ c <- b  c <- b+1 } \
                   fn main(){ let c=chan(1)  spawn p(c,1)  spawn p(c,5)  \
                              let mut s=0  for _ in 0..4 { s = s*10 + (<- c) }  return s }";
        let base = run_int(src);
        for _ in 0..50 {
            assert_eq!(run_int(src), base, "concurrent scheduling is NOT deterministic");
        }
    }

    #[test]
    fn deadlock_is_an_error_not_a_hang() {
        assert!(crate::try_run("fn main(){ let c=chan(1)  return <- c }").is_err());
    }

    #[test]
    fn recv_on_closed_channel_is_nil() {
        let src = "fn p(c){ c <- 7  close(c) } \
                   fn main(){ let c=chan(1)  spawn p(c)  let a = <- c  let b = <- c  \
                              if b == nil { return a }  return 0 }";
        assert_eq!(run_int(src), 7);
    }

    #[test]
    fn non_transferable_value_is_rejected() {
        // enviar uma closure por um canal não pode devolver um valor errado em silêncio.
        assert!(crate::try_run("fn w(c){ c <- fn(x)=>x } fn main(){ let c=chan(1)  spawn w(c)  return <- c }").is_err());
    }
}
