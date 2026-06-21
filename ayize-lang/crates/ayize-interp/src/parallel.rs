//! Paralelismo de dados **restrito** (AEP-7): `parallel.map(xs, f)` corre `f` sobre os
//! elementos de `xs` em **vários núcleos ao mesmo tempo**.
//!
//! Porque é restrito: o modelo de valores (`Value` = `Rc<RefCell<…>>`) **não é `Send`**,
//! logo não se pode partilhar valores Ayize entre *threads* do SO nem correr o
//! interpretador partilhado em paralelo. A estratégia (a "opção 2" do AEP-7) é cruzar a
//! fronteira **por cópia**: tira-se um *snapshot* `Send` (`SendValue`) do subconjunto
//! seguro de valores (números, strings, bools, nil, listas/conjuntos/tuplos/mapas
//! destes, módulos e funções nativas, e *closures puras*), corre-se cada worker com o
//! seu **próprio** interpretador sobre a sua fatia, e converte-se o resultado de volta.
//!
//! Garantias (pilar "nunca falhar em silêncio"):
//! - Determinismo: o resultado é a lista na **ordem de entrada**, igual ao `map` serial.
//! - Se `f` capturar algo não-`Send` (objeto opaco, canal) → **erro explícito**.
//! - Se `f` **mutar** uma variável capturada (a mutação perder-se-ia no worker) → **erro**.
//! - Se `f` capturar uma função recursiva/cíclica → **erro** (não um *hang*).

use crate::env;
use crate::eval;
use crate::value::Value;
use ayize_parser::ast::{Block, Expr, InterpPart, Pattern, SelectOp, Stmt};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Espelho `Send` do subconjunto seguro de `Value`. Tudo aqui é `Send` (sem `Rc`):
/// dados por valor, ponteiros de função (que são `Send`) e closures com o corpo (AST,
/// `Send`) + as suas capturas já em `SendValue`. Partilhado com o módulo `queue`
/// (filas que atravessam threads guardam `SendValue`).
#[derive(Clone)]
pub(crate) enum SendValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Nil,
    List(Vec<SendValue>),
    Set(Vec<SendValue>),
    Tuple(Vec<SendValue>),
    Map(Vec<(String, SendValue)>),
    Native(fn(&[Value]) -> Value),
    NativeFn(fn(&[Value]) -> Result<Value, String>),
    Module(String, Vec<(String, SendValue)>),
    Closure { name: String, params: Vec<String>, body: Box<Block>, captures: Vec<(String, SendValue)> },
    EnumCtor { enum_name: String, variant: String, arity: usize },
    Enum { enum_name: String, variant: String, payload: Vec<SendValue> },
    /// Handle de uma fila (`queue`): o id no registo global. Atravessa threads/workers
    /// por valor (é só um índice), tal como um canal.
    Queue(usize),
    /// Handle genérico de um recurso por id (sockets `TcpStream`/`TcpListener`/`UdpSocket`):
    /// `(tag, id)`. Atravessa threads/workers por valor.
    Handle(String, usize),
}

/// Tags de `Object` que são apenas handles (um `usize`) num registo global, logo
/// atravessam a fronteira de threads por valor.
fn is_handle_tag(tag: &str) -> bool {
    matches!(tag, "TcpStream" | "TcpListener" | "UdpSocket")
}

// SendValue contém apenas tipos Send (incl. ponteiros de função e a AST). A asserção
// abaixo falha a compilação se alguma variante deixar de ser Send (proteção do invariante).
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<SendValue>();
};

/// `parallel.map(xs, f)` — ponto de entrada (assinatura de função nativa do módulo).
pub fn par_map(args: &[Value]) -> Result<Value, String> {
    let xs = match args.first() {
        Some(Value::List(xs)) => xs,
        Some(other) => return Err(err(format!("parallel.map: o 1.º argumento tem de ser uma lista, não {}", crate::value::type_name(other)))),
        None => return Err(err("parallel.map: faltam argumentos (xs, f)".into())),
    };
    let f = args.get(1).ok_or_else(|| err("parallel.map: falta a função (2.º argumento)".into()))?;

    // `f` tem de ser uma função de 1 argumento (closure) ou uma função nativa.
    match f {
        Value::Closure { params, .. } if params.len() == 1 => {}
        Value::Native(_) | Value::NativeFn(_) | Value::EnumCtor { arity: 1, .. } => {}
        Value::Closure { params, .. } => return Err(err(format!("parallel.map: a função tem de receber 1 argumento, recebe {}", params.len()))),
        other => return Err(err(format!("parallel.map: o 2.º argumento tem de ser uma função, não {}", crate::value::type_name(other)))),
    }

    // Snapshot Send da função (uma vez) e dos elementos.
    let sf = to_send(f).map_err(|e| err(format!("parallel.map: a função {e}")))?;
    let elems: Vec<SendValue> = {
        let borrow = xs.borrow();
        let mut v = Vec::with_capacity(borrow.len());
        for (i, e) in borrow.iter().enumerate() {
            v.push(to_send(e).map_err(|m| err(format!("parallel.map: elemento {i} {m}")))?);
        }
        v
    };
    let n = elems.len();
    if n == 0 {
        return Ok(Value::List(Rc::new(std::cell::RefCell::new(Vec::new()))));
    }

    // Reparte por worker (≤ cores), cada um com o seu interpretador.
    let threads = std::thread::available_parallelism().map(|t| t.get()).unwrap_or(1).min(n);
    let per = n.div_ceil(threads).max(1);
    let sf = &sf;
    let results: Vec<Result<SendValue, String>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in elems.chunks(per) {
            handles.push(scope.spawn(move || run_chunk(sf, chunk)));
        }
        let mut out = Vec::with_capacity(n);
        for h in handles {
            // Um panic do worker vira erro explícito (não fica silencioso).
            match h.join() {
                Ok(part) => out.extend(part),
                Err(_) => out.push(Err("parallel.map: um worker entrou em pânico".to_string())),
            }
        }
        out
    });

    // Reconstrói os valores Ayize (na thread chamadora) pela ordem de entrada.
    let mut out = Vec::with_capacity(n);
    for r in results {
        out.push(from_send(&r.map_err(err)?));
    }
    Ok(Value::List(Rc::new(std::cell::RefCell::new(out))))
}

/// Corre `f` sobre uma fatia de elementos, num worker, com um interpretador próprio.
/// Curto-circuita no primeiro erro (que é propagado com a sua mensagem completa).
fn run_chunk(sf: &SendValue, chunk: &[SendValue]) -> Vec<Result<SendValue, String>> {
    let mut out = Vec::with_capacity(chunk.len());
    for se in chunk {
        let f = from_send(sf);
        let arg = from_send(se);
        match eval::call(f, vec![arg]) {
            Ok(v) => match to_send(&v) {
                Ok(sv) => out.push(Ok(sv)),
                Err(m) => out.push(Err(format!("o resultado {m}"))),
            },
            Err(c) => out.push(Err(c.into_message())),
        }
    }
    out
}

fn err(m: String) -> String {
    format!("{}: {m}", crate::codes::Code::E0531.as_str())
}

// ── Value → SendValue (snapshot na thread chamadora) ─────────────────────────

pub(crate) fn to_send(v: &Value) -> Result<SendValue, String> {
    to_send_guard(v, &mut Vec::new())
}

/// `visiting` guarda os ponteiros dos corpos de closure em curso, para detetar
/// recursão/ciclos de captura (que não se podem copiar) e errar em vez de pendurar.
fn to_send_guard(v: &Value, visiting: &mut Vec<usize>) -> Result<SendValue, String> {
    Ok(match v {
        Value::Int(n) => SendValue::Int(*n),
        Value::Float(f) => SendValue::Float(*f),
        Value::Bool(b) => SendValue::Bool(*b),
        Value::Str(s) => SendValue::Str((**s).clone()),
        Value::Nil => SendValue::Nil,
        Value::List(xs) => SendValue::List(vec_to_send(&xs.borrow(), visiting)?),
        Value::Set(xs) => SendValue::Set(vec_to_send(&xs.borrow(), visiting)?),
        Value::Tuple(xs) => SendValue::Tuple(vec_to_send(xs, visiting)?),
        Value::Map(m) => {
            let mut out = Vec::with_capacity(m.borrow().len());
            for (k, val) in m.borrow().iter() {
                out.push((k.clone(), to_send_guard(val, visiting)?));
            }
            SendValue::Map(out)
        }
        Value::Native(f) => SendValue::Native(*f),
        Value::NativeFn(f) => SendValue::NativeFn(*f),
        Value::Module { name, items } => {
            let mut out = Vec::with_capacity(items.len());
            for (k, val) in items.iter() {
                out.push((k.clone(), to_send_guard(val, visiting)?));
            }
            SendValue::Module((**name).clone(), out)
        }
        Value::EnumCtor { enum_name, variant, arity } => SendValue::EnumCtor {
            enum_name: (**enum_name).clone(),
            variant: (**variant).clone(),
            arity: *arity,
        },
        Value::Enum { enum_name, variant, payload } => SendValue::Enum {
            enum_name: (**enum_name).clone(),
            variant: (**variant).clone(),
            payload: vec_to_send(payload, visiting)?,
        },
        Value::Closure { name, params, body, env } => {
            let ptr = Rc::as_ptr(body) as usize;
            if visiting.contains(&ptr) {
                return Err("captura uma função recursiva/cíclica (não suportado em paralelo)".to_string());
            }
            visiting.push(ptr);
            // Só as variáveis LIVRES do corpo são capturadas (mantém o snapshot mínimo
            // e acíclico — não arrasta todo o ambiente global).
            let analysis = free_analysis(body, params);
            if !analysis.bad_mut.is_empty() {
                let mut names: Vec<_> = analysis.bad_mut.into_iter().collect();
                names.sort();
                visiting.pop();
                return Err(format!(
                    "muta a(s) variável(eis) capturada(s) {{{}}} — a mutação perder-se-ia no worker (a função tem de ser pura)",
                    names.join(", ")
                ));
            }
            let mut captures = Vec::new();
            for nm in analysis.free {
                if let Some(val) = env::lookup(env, &nm) {
                    captures.push((nm, to_send_guard(&val, visiting)?));
                }
                // Um nome livre não encontrado no env é um builtin global ausente do
                // snapshot; se faltar mesmo, o worker erra com "name not defined" — nunca
                // um resultado errado.
            }
            visiting.pop();
            SendValue::Closure {
                name: name.to_string(),
                params: params.clone(),
                body: Box::new((**body).clone()),
                captures,
            }
        }
        Value::Struct { .. } => return Err("é um struct (não suportado em paralelo)".to_string()),
        // Uma fila (`queue`) atravessa por id (handle partilhado), como um canal.
        Value::Object { type_name, data } if type_name.as_str() == "Queue" => {
            match data.downcast_ref::<usize>() {
                Some(id) => SendValue::Queue(*id),
                None => return Err("handle de fila corrompido".to_string()),
            }
        }
        // Sockets (TcpStream/Listener/UdpSocket) também são handles por id.
        Value::Object { type_name, data } if is_handle_tag(type_name) => {
            match data.downcast_ref::<usize>() {
                Some(id) => SendValue::Handle((**type_name).clone(), *id),
                None => return Err(format!("handle `{type_name}` corrompido")),
            }
        }
        Value::Object { type_name, .. } => return Err(format!("é um objeto `{type_name}` não-`Send` (não suportado em paralelo)")),
        Value::Channel(_) => return Err("é um canal (não suportado em paralelo)".to_string()),
        Value::Result(ok, inner) => {
            // Result<subconjunto seguro> é Send.
            let sv = to_send_guard(inner, visiting)?;
            return Ok(SendValue::Enum {
                enum_name: "Result".to_string(),
                variant: if *ok { "Ok" } else { "Err" }.to_string(),
                payload: vec![sv],
            });
        }
    })
}

fn vec_to_send(xs: &[Value], visiting: &mut Vec<usize>) -> Result<Vec<SendValue>, String> {
    let mut out = Vec::with_capacity(xs.len());
    for x in xs {
        out.push(to_send_guard(x, visiting)?);
    }
    Ok(out)
}

// ── SendValue → Value (reconstrução, na thread chamadora ou no worker) ────────

pub(crate) fn from_send(sv: &SendValue) -> Value {
    match sv {
        SendValue::Queue(id) => Value::Object { type_name: Rc::new("Queue".to_string()), data: Rc::new(*id) },
        SendValue::Handle(tag, id) => Value::Object { type_name: Rc::new(tag.clone()), data: Rc::new(*id) },
        SendValue::Int(n) => Value::Int(*n),
        SendValue::Float(f) => Value::Float(*f),
        SendValue::Bool(b) => Value::Bool(*b),
        SendValue::Str(s) => Value::Str(Rc::new(s.clone())),
        SendValue::Nil => Value::Nil,
        SendValue::List(xs) => Value::List(rc_cell(xs.iter().map(from_send).collect())),
        SendValue::Set(xs) => Value::Set(rc_cell(xs.iter().map(from_send).collect())),
        SendValue::Tuple(xs) => Value::Tuple(Rc::new(xs.iter().map(from_send).collect())),
        SendValue::Map(m) => {
            let v: Vec<(String, Value)> = m.iter().map(|(k, val)| (k.clone(), from_send(val))).collect();
            Value::Map(Rc::new(std::cell::RefCell::new(v)))
        }
        SendValue::Native(f) => Value::Native(*f),
        SendValue::NativeFn(f) => Value::NativeFn(*f),
        SendValue::Module(name, items) => {
            let map: HashMap<String, Value> = items.iter().map(|(k, val)| (k.clone(), from_send(val))).collect();
            Value::Module { name: Rc::new(name.clone()), items: Rc::new(map) }
        }
        SendValue::EnumCtor { enum_name, variant, arity } => Value::EnumCtor {
            enum_name: Rc::new(enum_name.clone()),
            variant: Rc::new(variant.clone()),
            arity: *arity,
        },
        SendValue::Enum { enum_name, variant, payload } if enum_name == "Result" => {
            Value::Result(variant == "Ok", Rc::new(from_send(payload.first().unwrap_or(&SendValue::Nil))))
        }
        SendValue::Enum { enum_name, variant, payload } => Value::Enum {
            enum_name: Rc::new(enum_name.clone()),
            variant: Rc::new(variant.clone()),
            payload: Rc::new(payload.iter().map(from_send).collect()),
        },
        SendValue::Closure { name, params, body, captures } => {
            // Reconstrói o ambiente da closure só com as suas capturas.
            let scope = env::global();
            for (k, val) in captures {
                scope.borrow_mut().define(k, from_send(val));
            }
            Value::Closure {
                name: Rc::from(name.as_str()),
                params: params.clone(),
                body: Rc::new((**body).clone()),
                env: scope,
            }
        }
    }
}

fn rc_cell(v: Vec<Value>) -> Rc<std::cell::RefCell<Vec<Value>>> {
    Rc::new(std::cell::RefCell::new(v))
}

// ── go: tarefas paralelas M:N (estilo Go), isoladas ──────────────────────────
//
// `parallel.go(f)` corre `f` (uma closure de 0 args) numa **OS-thread real** — paralelo
// de verdade, escalonado pelo SO (M:N) —, ao contrário do `spawn` cooperativo. `f` é
// **isolada** (snapshot `Send` das suas variáveis livres, como no `parallel.map`); a
// comunicação faz-se por `queue` (que atravessa threads). Devolve uma `Task`; `task.wait()`
// junta e devolve o resultado. É o "share by communicating" do Go, sem partilhar `Rc`.

use std::sync::{Mutex as SMutex, OnceLock};
use std::thread::JoinHandle;

/// Uma tarefa em curso: a thread devolve o resultado já em `SendValue` (ou um erro).
type TaskHandle = JoinHandle<Result<SendValue, String>>;
type TaskReg = SMutex<Vec<Option<TaskHandle>>>;

fn tasks() -> &'static TaskReg {
    static T: OnceLock<TaskReg> = OnceLock::new();
    T.get_or_init(|| SMutex::new(Vec::new()))
}
fn tlock() -> std::sync::MutexGuard<'static, Vec<Option<TaskHandle>>> {
    tasks().lock().unwrap_or_else(|p| p.into_inner())
}

/// Lança `f` numa thread real (paralelo M:N) e devolve o id da `Task`. `f` tem de ser uma
/// função de 0 argumentos e Send-safe (capturas no subconjunto seguro).
pub(crate) fn go(f: &Value) -> Result<usize, String> {
    match f {
        Value::Closure { params, .. } if params.is_empty() => {}
        Value::Native(_) | Value::NativeFn(_) => {}
        Value::Closure { params, .. } => return Err(format!("go: a função tem de ter 0 argumentos, tem {}", params.len())),
        other => return Err(format!("go: o argumento tem de ser uma função, não {}", crate::value::type_name(other))),
    }
    let sf = to_send(f).map_err(|e| format!("go: a função {e}"))?;
    let handle = std::thread::spawn(move || -> Result<SendValue, String> {
        let func = from_send(&sf);
        match crate::eval::call(func, vec![]) {
            Ok(v) => to_send(&v).map_err(|m| format!("go: o resultado {m}")),
            Err(c) => Err(c.into_message()),
        }
    });
    let mut t = tlock();
    t.push(Some(handle));
    Ok(t.len() - 1)
}

/// Espera que a `Task` termine e devolve o seu resultado (ou um `Err` da linguagem se
/// a função falhou / a thread entrou em pânico). Só pode ser chamado uma vez.
pub(crate) fn wait(id: usize) -> Result<Value, String> {
    let handle = tlock().get_mut(id).and_then(|o| o.take());
    match handle {
        Some(h) => match h.join() {
            Ok(Ok(sv)) => Ok(from_send(&sv)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("go: a tarefa entrou em pânico".to_string()),
        },
        None => Err("go: tarefa inválida ou já esperada".to_string()),
    }
}

/// `true` se a tarefa já terminou (não bloqueia). `false` se ainda a correr ou já esperada.
pub(crate) fn done(id: usize) -> bool {
    tlock().get(id).and_then(|o| o.as_ref()).map(|h| h.is_finished()).unwrap_or(false)
}

// ── Análise de variáveis livres do corpo da closure ──────────────────────────

struct FreeAnalysis {
    /// Nomes usados mas não ligados localmente — têm de ser capturados (snapshot).
    free: HashSet<String>,
    /// Nomes capturados que o corpo MUTA (a mutação perder-se-ia no worker) → erro.
    bad_mut: HashSet<String>,
}

fn free_analysis(body: &Block, params: &[String]) -> FreeAnalysis {
    let mut fa = FreeAnalysis { free: HashSet::new(), bad_mut: HashSet::new() };
    let bound: HashSet<String> = params.iter().cloned().collect();
    walk_block(body, &bound, &mut fa);
    fa
}

fn use_name(n: &str, bound: &HashSet<String>, fa: &mut FreeAnalysis) {
    if !bound.contains(n) {
        fa.free.insert(n.to_string());
    }
}

fn mutate_name(n: &str, bound: &HashSet<String>, fa: &mut FreeAnalysis) {
    if !bound.contains(n) {
        fa.bad_mut.insert(n.to_string());
    }
}

fn bind_pattern(p: &Pattern, b: &mut HashSet<String>) {
    match p {
        Pattern::Binding(n) => {
            b.insert(n.clone());
        }
        Pattern::Ctor(_, subs) => {
            for s in subs {
                bind_pattern(s, b);
            }
        }
        _ => {}
    }
}

fn walk_block(block: &Block, bound: &HashSet<String>, fa: &mut FreeAnalysis) {
    let mut local = bound.clone();
    for sp in block {
        walk_stmt(&sp.node, &mut local, fa);
    }
}

fn walk_stmt(stmt: &Stmt, bound: &mut HashSet<String>, fa: &mut FreeAnalysis) {
    match stmt {
        Stmt::Let { name, value, .. } => {
            walk_expr(value, bound, fa);
            bound.insert(name.clone());
        }
        Stmt::LetTuple { names, value } => {
            walk_expr(value, bound, fa);
            for n in names {
                bound.insert(n.clone());
            }
        }
        Stmt::Assign { name, value } => {
            walk_expr(value, bound, fa);
            mutate_name(name, bound, fa);
        }
        Stmt::SetField { object, value, .. } => {
            walk_expr(object, bound, fa);
            walk_expr(value, bound, fa);
            if let Expr::Ident(n) = object {
                mutate_name(n, bound, fa);
            }
        }
        Stmt::SetIndex { base, index, value } => {
            walk_expr(base, bound, fa);
            walk_expr(index, bound, fa);
            walk_expr(value, bound, fa);
            if let Expr::Ident(n) = base {
                mutate_name(n, bound, fa);
            }
        }
        Stmt::Return(opt) => {
            if let Some(e) = opt {
                walk_expr(e, bound, fa);
            }
        }
        Stmt::If { cond, then_block, else_block } => {
            walk_expr(cond, bound, fa);
            walk_block(then_block, bound, fa);
            if let Some(eb) = else_block {
                walk_block(eb, bound, fa);
            }
        }
        Stmt::IfLet { name, expr, then_block, else_block } => {
            walk_expr(expr, bound, fa);
            let mut b = bound.clone();
            b.insert(name.clone());
            walk_block(then_block, &b, fa);
            if let Some(eb) = else_block {
                walk_block(eb, bound, fa);
            }
        }
        Stmt::For { vars, iter, body } => {
            walk_expr(iter, bound, fa);
            let mut b = bound.clone();
            for v in vars {
                b.insert(v.clone());
            }
            walk_block(body, &b, fa);
        }
        Stmt::While { cond, body } => {
            walk_expr(cond, bound, fa);
            walk_block(body, bound, fa);
        }
        Stmt::Loop { body } => walk_block(body, bound, fa),
        Stmt::Break | Stmt::Continue => {}
        Stmt::Match { scrutinee, arms } => {
            walk_expr(scrutinee, bound, fa);
            for arm in arms {
                let mut b = bound.clone();
                bind_pattern(&arm.pattern, &mut b);
                walk_block(&arm.body, &b, fa);
            }
        }
        Stmt::Defer(e) | Stmt::Spawn(e) => walk_expr(e, bound, fa),
        Stmt::Send { chan, value } => {
            walk_expr(chan, bound, fa);
            walk_expr(value, bound, fa);
        }
        Stmt::Select { cases, default } => {
            for c in cases {
                match &c.op {
                    SelectOp::Recv { var, chan } => {
                        walk_expr(chan, bound, fa);
                        let mut b = bound.clone();
                        if let Some(v) = var {
                            b.insert(v.clone());
                        }
                        walk_block(&c.body, &b, fa);
                    }
                    SelectOp::Send { chan, value } => {
                        walk_expr(chan, bound, fa);
                        walk_expr(value, bound, fa);
                        walk_block(&c.body, bound, fa);
                    }
                }
            }
            if let Some(d) = default {
                walk_block(d, bound, fa);
            }
        }
        Stmt::Expr(e) => walk_expr(e, bound, fa),
    }
}

fn walk_expr(e: &Expr, bound: &HashSet<String>, fa: &mut FreeAnalysis) {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil => {}
        Expr::Range { start, end, .. } => {
            walk_expr(start, bound, fa);
            walk_expr(end, bound, fa);
        }
        Expr::Ident(n) => use_name(n, bound, fa),
        Expr::Unary { expr, .. } => walk_expr(expr, bound, fa),
        Expr::Binary { left, right, .. } => {
            walk_expr(left, bound, fa);
            walk_expr(right, bound, fa);
        }
        Expr::Call { callee, args } => {
            walk_expr(callee, bound, fa);
            for a in args {
                walk_expr(a, bound, fa);
            }
        }
        Expr::Lambda { params, body } => {
            let mut b = bound.clone();
            for p in params {
                b.insert(p.clone());
            }
            walk_block(body, &b, fa);
        }
        Expr::Index { base, index } => {
            walk_expr(base, bound, fa);
            walk_expr(index, bound, fa);
        }
        Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => {
            for x in xs {
                walk_expr(x, bound, fa);
            }
        }
        Expr::ListComp { expr, var, iter, cond } => {
            walk_expr(iter, bound, fa);
            let mut b = bound.clone();
            b.insert(var.clone());
            walk_expr(expr, &b, fa);
            if let Some(c) = cond {
                walk_expr(c, &b, fa);
            }
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                walk_expr(k, bound, fa);
                walk_expr(v, bound, fa);
            }
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPart::Expr(e) = part {
                    walk_expr(e, bound, fa);
                }
            }
        }
        Expr::Field { base, .. } => walk_expr(base, bound, fa),
        Expr::Try { expr } => walk_expr(expr, bound, fa),
        Expr::StructLit { fields, .. } => {
            for (_, fe) in fields {
                walk_expr(fe, bound, fa);
            }
        }
        Expr::MakeChan(opt) => {
            if let Some(e) = opt {
                walk_expr(e, bound, fa);
            }
        }
        Expr::Recv(e) => walk_expr(e, bound, fa),
        Expr::If { cond, then_block, else_block } => {
            walk_expr(cond, bound, fa);
            walk_block(then_block, bound, fa);
            if let Some(eb) = else_block {
                walk_block(eb, bound, fa);
            }
        }
        Expr::Match { scrutinee, arms } => {
            walk_expr(scrutinee, bound, fa);
            for arm in arms {
                let mut b = bound.clone();
                bind_pattern(&arm.pattern, &mut b);
                walk_block(&arm.body, &b, fa);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ilist(xs: &[i64]) -> Value {
        Value::List(rc_cell(xs.iter().map(|&n| Value::Int(n)).collect()))
    }
    fn as_ints(v: &Value) -> Vec<i64> {
        match v {
            Value::List(xs) => xs.borrow().iter().map(|e| match e {
                Value::Int(n) => *n,
                _ => panic!("não-int"),
            }).collect(),
            _ => panic!("não-lista"),
        }
    }

    fn dbl(a: &[Value]) -> Value {
        match a.first() {
            Some(Value::Int(n)) => Value::Int(n * 2),
            _ => Value::Nil,
        }
    }

    #[test]
    fn par_map_nativa_preserva_ordem() {
        // 1000 elementos por várias threads — o resultado tem de vir na ordem de entrada.
        let xs: Vec<i64> = (0..1000).collect();
        let out = par_map(&[ilist(&xs), Value::Native(dbl)]).unwrap();
        let got = as_ints(&out);
        let want: Vec<i64> = xs.iter().map(|n| n * 2).collect();
        assert_eq!(got, want);
    }

    fn ret42(_a: &[Value]) -> Value {
        Value::Int(42)
    }

    #[test]
    fn go_corre_em_paralelo_e_wait_devolve_resultado() {
        // lança 16 tarefas; cada uma devolve 42; wait recolhe todas.
        let ids: Vec<usize> = (0..16).map(|_| go(&Value::Native(ret42)).unwrap()).collect();
        let mut total = 0i64;
        for id in ids {
            match wait(id).unwrap() {
                Value::Int(n) => total += n,
                _ => panic!("esperado int"),
            }
        }
        assert_eq!(total, 16 * 42);
    }

    #[test]
    fn go_argumento_invalido_e_wait_duplicado() {
        assert!(go(&Value::Int(1)).is_err()); // não-função
        let id = go(&Value::Native(ret42)).unwrap();
        assert!(wait(id).is_ok());
        assert!(wait(id).is_err()); // segunda espera → erro (já consumida)
    }

    #[test]
    fn par_map_lista_vazia() {
        let out = par_map(&[ilist(&[]), Value::Native(dbl)]).unwrap();
        assert!(as_ints(&out).is_empty());
    }

    #[test]
    fn to_send_round_trip_dados() {
        let v = Value::Tuple(Rc::new(vec![
            Value::Int(7),
            Value::Str(Rc::new("oi".into())),
            Value::List(rc_cell(vec![Value::Float(1.5), Value::Bool(true), Value::Nil])),
        ]));
        let back = from_send(&to_send(&v).unwrap());
        assert_eq!(v, back);
    }

    #[test]
    fn to_send_rejeita_nao_send() {
        // objeto opaco e canal não são Send → erro explícito (não silêncio).
        let obj = Value::Object { type_name: Rc::new("X".into()), data: Rc::new(5u8) };
        assert!(to_send(&obj).is_err());
        assert!(to_send(&Value::Channel(0)).is_err());
    }

    #[test]
    fn par_map_erros_de_argumento() {
        // 1.º não-lista, 2.º não-função.
        assert!(par_map(&[Value::Int(1), Value::Native(dbl)]).is_err());
        assert!(par_map(&[ilist(&[1, 2]), Value::Int(3)]).is_err());
    }

    #[test]
    fn free_analysis_captura_so_livres_e_deteta_mutacao() {
        use ayize_parser::ast::{Expr, Spanned, Stmt};
        // corpo: { let y = x + k; total = total + 1; return y }  (param: x)
        let body: Block = vec![
            Spanned { line: 1, node: Stmt::Let {
                name: "y".into(), mutable: false, ty: None,
                value: Expr::Binary {
                    op: ayize_parser::ast::BinOp::Add,
                    left: Box::new(Expr::Ident("x".into())),
                    right: Box::new(Expr::Ident("k".into())),
                },
            }},
            Spanned { line: 2, node: Stmt::Assign {
                name: "total".into(),
                value: Expr::Binary {
                    op: ayize_parser::ast::BinOp::Add,
                    left: Box::new(Expr::Ident("total".into())),
                    right: Box::new(Expr::Int(1)),
                },
            }},
            Spanned { line: 3, node: Stmt::Return(Some(Expr::Ident("y".into()))) },
        ];
        let fa = free_analysis(&body, &["x".to_string()]);
        // `x` (param) e `y` (local) não são livres; `k` e `total` são.
        assert!(fa.free.contains("k"));
        assert!(fa.free.contains("total"));
        assert!(!fa.free.contains("x"));
        assert!(!fa.free.contains("y"));
        // `total` é mutado e é capturado → bad_mut.
        assert!(fa.bad_mut.contains("total"));
    }
}
