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
    Num(ayize_parser::num::NumKind, u64),
    Decimal(ayize_decimal::Decimal),
    Float(f64),
    Bool(bool),
    Str(String),
    Bytes(crate::bytes::Bytes),
    Nil,
    List(Vec<SendValue>),
    Set(Vec<SendValue>),
    Tuple(Vec<SendValue>),
    Map(Vec<(String, SendValue)>),
    Native(fn(&[Value]) -> Value),
    NativeFn(fn(&[Value]) -> Result<Value, String>),
    Module(String, Vec<(String, SendValue)>),
    /// Uma closure isolada. `defs` é a tabela PLANA das funções nomeadas alcançáveis
    /// (incl. a própria, se recursiva) e `data` as variáveis livres não-closure — na
    /// reconstrução, todas as `defs` partilham um scope que as contém por nome, o que
    /// **liga o nó** (tie-the-knot) e suporta recursão e recursão mútua.
    Closure {
        name: String,
        params: Params,
        body: Box<Block>,
        /// As anotações continuam a contar no worker.
        sig: Option<std::sync::Arc<crate::typing::Sig>>,
        data: Vec<(String, SendValue)>,
        /// Ver [`crate::vm::Slot::me`].
        me: Option<ayize_parser::name::Name>,
        defs: Vec<(String, ClosureDef)>,
    },
    EnumCtor { enum_name: String, variant: String, arity: usize },
    Enum { enum_name: String, variant: String, payload: Vec<SendValue> },
    /// Um callback NATIVO *snapshotável* (trampolim do backend compilado, AEP-0022). Em vez de
    /// partilhar o ambiente nativo (refcount NÃO-atómico), atravessa por: o endereço da função
    /// içada (`fn_ptr`, um `usize` — `Send`) + as capturas DEEP-COPIADAS. Cada worker reconstrói
    /// o ambiente nativo localmente (via o despachador registado) por-chamada. O `fn_ptr` é estável
    /// (código JIT vivo durante a corrida / símbolo ligado em AOT).
    /// `arity`: a aridade DECLARADA da lambda (`-1` se desconhecida). A worker revalida-a antes de
    /// invocar o `fn_ptr` (que despacha pela ABI escolhida por `args.len()`) — sem isto, uma lambda
    /// de aridade errada leria um parâmetro não passado (UB / null-deref). É a mesma garantia que o
    /// `thunk` same-thread dá, estendida à fronteira de threads.
    NativeClosure { fn_ptr: usize, captures: Vec<SendValue>, arity: i64 },
    /// Handle de uma fila (`queue`): o id no registo global. Atravessa threads/workers
    /// por valor (é só um índice), tal como um canal.
    Queue(usize),
    /// Um socket (`TcpStream`/`TcpListener`/`UdpSocket`): um clone do seu dono, que o fecha
    /// quando o último clone morre (AEP-0032 F3). Atravessa threads/workers.
    Handle(std::sync::Arc<ayize_stdlib::net::Sock>),
    /// Uma chave do `crypto`: partilha a memória.
    Key(ayize_stdlib::secret::Key),
}

type Params = std::sync::Arc<[ayize_parser::name::Name]>;

/// Definição de uma função nomeada (params + corpo AST) na tabela `defs` de um bundle.
#[derive(Clone)]
pub(crate) struct ClosureDef {
    params: Params,
    body: Box<Block>,
    sig: Option<std::sync::Arc<crate::typing::Sig>>,
    me: Option<ayize_parser::name::Name>,
    /// As etiquetas do módulo dela (`env::labels`), se não é o da função que se envia.
    labels: Option<Vec<(String, String)>>,
}

/// Tags de `Object` que são sockets (um [`ayize_stdlib::net::Sock`] partilhado), logo
/// atravessam a fronteira de threads.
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
        Some(other) => return Err(err(format!("parallel.map: the 1st argument must be a list, not {}", crate::value::type_name(other)))),
        None => return Err(err("parallel.map: missing arguments (xs, f)".into())),
    };
    let f = args.get(1).ok_or_else(|| err("parallel.map: missing the function (2nd argument)".into()))?;

    // `f` tem de ser uma função de 1 argumento (closure), uma função nativa, ou um callback NATIVO
    // (trampolim do backend compilado — AEP-0022). `map` chama sempre com 1 arg, por isso um callback
    // nativo com aridade DECLARADA ≠ 1 é rejeitado já aqui (igual à closure `.az` em baixo) — e o
    // thunk da worker revalida na fronteira de threads (defesa em profundidade: nunca a ABI errada).
    match f {
        Value::Closure(c) if c.params.len() == 1 => {}
        Value::Native(_) | Value::NativeFn(_) | Value::EnumCtor { arity: 1, .. } => {}
        Value::NativeClosure(nc) if nc.arity < 0 || nc.arity == 1 => {}
        Value::NativeClosure(nc) => return Err(err(format!("parallel.map: the function must take 1 argument, it takes {}", nc.arity))),
        Value::Closure(c) => return Err(err(format!("parallel.map: the function must take 1 argument, it takes {}", c.params.len()))),
        other => return Err(err(format!("parallel.map: the 2nd argument must be a function, not {}", crate::value::type_name(other)))),
    }

    // Snapshot Send da função (uma vez) e dos elementos. Se a função/elementos NÃO forem
    // snapshotáveis E `f` for um callback nativo, corre SERIAL (same-thread, via o thunk) em vez de
    // erro — evita abortar o AOT e dá o MESMO resultado (a ordem é preservada). Closures nativas
    // SNAPSHOTÁVEIS (puras / capturas-`Send`) e .az correm em paralelo como antes.
    let snapshot = (|| -> Result<(SendValue, Vec<SendValue>), String> {
        let sf = to_send(f).map_err(|e| with_ctx("parallel.map: the function ", e))?;
        let borrow = xs.borrow();
        let mut v = Vec::with_capacity(borrow.len());
        for (i, e) in borrow.iter().enumerate() {
            v.push(to_send(e).map_err(|m| with_ctx(&format!("parallel.map: element {i} "), m))?);
        }
        Ok((sf, v))
    })();
    let (sf, elems) = match snapshot {
        Ok(pair) => pair,
        Err(e) => {
            if let Value::NativeClosure(nc) = f {
                let borrow = xs.borrow();
                let mut out = Vec::with_capacity(borrow.len());
                for el in borrow.iter() {
                    out.push((nc.thunk)(std::slice::from_ref(el)).map_err(coded_or_err)?);
                }
                return Ok(Value::list(out));
            }
            return Err(coded_or_err(e));
        }
    };
    let n = elems.len();
    if n == 0 {
        return Ok(Value::list(Vec::new()));
    }

    // Sem threads, os mesmos passos em sequência: a ordem e o resultado são iguais.
    if crate::sched::no_tasks().is_err() {
        return in_sequence(&sf, &elems);
    }

    // Reparte por worker (≤ cores), cada um com o seu interpretador.
    let threads = std::thread::available_parallelism().map(|t| t.get()).unwrap_or(1).min(n);
    let per = n.div_ceil(threads).max(1);
    let sf = &sf;
    // Dentro de uma tarefa `spawn`, esperar pelas workers não pode segurar o token do
    // escalonador cooperativo: as outras tarefas continuam a correr (`conc::blocking`).
    // Os dados das workers são `SendValue` — nada do env da tarefa é partilhado.
    crate::mem::going_parallel();
    let results: Vec<Result<SendValue, String>> = crate::conc::blocking(|| std::thread::scope(|scope| {
        let mut handles = Vec::new();
        // O SO pode recusar a thread (tecto de threads, memória): erro-valor com a
        // causa, não um `.expect` que se apresentava como pânico do interpretador.
        // As workers já criadas terminam normalmente (o `scope` junta-as).
        let mut refused = None;
        for chunk in elems.chunks(per) {
            match std::thread::Builder::new()
                .stack_size(crate::eval::EVAL_STACK)
                .spawn_scoped(scope, move || run_chunk(sf, chunk))
            {
                Ok(h) => handles.push(h),
                Err(e) => {
                    refused = Some(format!(
                        "parallel.map: cannot create a worker thread: {}",
                        crate::sched::thread_spawn_failure(&e)
                    ));
                    break;
                }
            }
        }
        let mut out = Vec::with_capacity(n);
        if let Some(msg) = refused {
            out.push(Err(msg));
        }
        for h in handles {
            // Um pânico do worker (bug do interpretador) vira erro com código (LE-006).
            match h.join() {
                Ok(part) => out.extend(part),
                Err(_) => out.push(Err(
                    "[E0500] internal error in a parallel.map worker (this is a bug; please report)".to_string(),
                )),
            }
        }
        out
    }));

    // Reconstrói os valores Ayize (na thread chamadora) pela ordem de entrada.
    let mut out = Vec::with_capacity(n);
    for r in results {
        out.push(from_send(&r.map_err(coded_or_err)?));
    }
    Ok(Value::list(out))
}

/// O `parallel.map` sem threads (wasm). Um erro sai igual ao das workers: elas começam com a pilha de chamadas
/// vazia, e quem chama acrescenta a sua. Aqui guarda-se a pilha à parte, para não aparecer duas vezes.
fn in_sequence(sf: &SendValue, elems: &[SendValue]) -> Result<Value, String> {
    struct Restore(Vec<crate::task_ctx::Frame>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::task_ctx::with(|t| t.frames.replace(std::mem::take(&mut self.0)));
        }
    }
    let caller = Restore(crate::task_ctx::with(|t| t.frames.take()));
    let results = run_chunk(sf, elems);
    drop(caller);
    let out: Result<Vec<Value>, _> =
        results.into_iter().map(|r| r.map(|v| from_send(&v)).map_err(coded_or_err)).collect();
    Ok(Value::list(out?))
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
                Err(m) => out.push(Err(with_ctx("the result ", m))),
            },
            Err(c) => out.push(Err(c.into_message())),
        }
    }
    // A thread vai morrer e leva o registo do colector: o que resta recolhe-se agora.
    crate::gc::collect_at_task_end();
    out
}

fn err(m: String) -> String {
    format!("{}: {m}", crate::codes::Code::E0531.as_str())
}

/// Acrescenta um prefixo de contexto a um erro PRESERVANDO o seu código (`E0558: …`
/// → `E0558: <prefixo>…`); sem código, fica sem código (os chamadores decidem).
fn with_ctx(prefix: &str, e: String) -> String {
    match e.split_once(": ") {
        Some((code, rest)) if crate::codes::Code::from_code(code).is_some() => format!("{code}: {prefix}{rest}"),
        _ => format!("{prefix}{e}"),
    }
}

/// Um erro que já traz código (`E0558: …`, ou `[E0554] …` se veio da função chamada) segue intacto; senão
/// leva o E0531.
fn coded_or_err(e: String) -> String {
    let inner = e.strip_prefix('[').and_then(|s| s.split_once("] "));
    if inner.is_some_and(|(code, _)| crate::codes::Code::from_code(code).is_some()) {
        return e;
    }
    match e.split_once(": ") {
        Some((code, _)) if crate::codes::Code::from_code(code).is_some() => e,
        _ => err(e),
    }
}

/// Métodos built-in que MUTAM o receptor (lista/mapa/conjunto). Chamados sobre um
/// valor CAPTURADO por uma função de `parallel.go`/`parallel.map`, a mutação aconteceria
/// numa CÓPIA no worker e perder-se-ia em silêncio (auditoria 2026-12, #8).
/// (`sort`/`reverse`/`map`/`filter` devolvem listas novas — não estão aqui.)
const MUTATING_METHODS: &[&str] =
    &["push", "pop", "insert", "remove", "remove_at", "extend", "clear", "add", "merge"];

// ── Value → SendValue (snapshot na thread chamadora) ─────────────────────────

pub(crate) fn to_send(v: &Value) -> Result<SendValue, String> {
    to_send_guard(v, &mut Vec::new())
}

/// `visiting` guarda os ponteiros dos corpos de closure em curso, para detetar
/// recursão/ciclos de captura (que não se podem copiar) e errar em vez de pendurar.
fn to_send_guard(v: &Value, visiting: &mut Vec<usize>) -> Result<SendValue, String> {
    // Só estes se podem conter a si próprios. Sem isto, a cópia de `xs.push(xs)` esgotava a stack.
    let container = match v {
        Value::List(xs) => Some(Rc::as_ptr(xs) as *const () as usize),
        Value::Set(xs) => Some(Rc::as_ptr(xs) as *const () as usize),
        Value::Map(m) => Some(Rc::as_ptr(m) as *const () as usize),
        _ => None,
    };
    let Some(ptr) = container else { return to_send_inner(v, visiting) };
    if visiting.contains(&ptr) {
        return Err(crate::codes::err(
            crate::codes::Code::E0571,
            format!("is a {} that contains itself, which has no finite copy", crate::value::type_name(v)),
        ));
    }
    visiting.push(ptr);
    let r = to_send_inner(v, visiting);
    visiting.pop();
    r
}

fn to_send_inner(v: &Value, visiting: &mut Vec<usize>) -> Result<SendValue, String> {
    Ok(match v {
        Value::Int(n) => SendValue::Int(*n),
        Value::Num(k, bits) => SendValue::Num(*k, *bits),
        Value::Decimal(d) => SendValue::Decimal(**d),
        Value::Float(f) => SendValue::Float(*f),
        Value::Bool(b) => SendValue::Bool(*b),
        Value::Str(s) => SendValue::Str((**s).clone()),
        Value::Bytes(b) => SendValue::Bytes(b.clone()),
        Value::Nil => SendValue::Nil,
        Value::List(xs) => SendValue::List(vec_to_send(&xs.borrow(), visiting)?),
        Value::Set(xs) => SendValue::Set(vec_to_send(xs.borrow().as_slice(), visiting)?),
        Value::Tuple(xs) => SendValue::Tuple(vec_to_send(xs, visiting)?),
        Value::Map(m) => {
            let mut out = Vec::with_capacity(m.borrow().len());
            for (k, val) in m.borrow().iter() {
                let sv = to_send_guard(val, visiting)
                    .map_err(|e| with_ctx(&format!("contains key `{k}` whose value "), e))?;
                out.push((k.clone(), sv));
            }
            SendValue::Map(out)
        }
        // KwArgs não atravessa canais — é um envelope interno de named args
        Value::KwArgs(_) => return Err(crate::codes::err(
            crate::codes::Code::E0571,
            "kwargs envelope cannot be sent over a channel (internal value)",
        )),
        Value::Native(f) => SendValue::Native(*f),
        Value::NativeFn(f) => SendValue::NativeFn(*f),
        // Um callback nativo (trampolim do backend compilado, AEP-0022). É SNAPSHOTÁVEL se tiver
        // `fn_ptr != 0` E todas as capturas forem `Send` (deep-copiáveis): atravessa por `fn_ptr`
        // (endereço, `Send`) + capturas em `SendValue`; cada worker reconstrói o ambiente nativo
        // LOCALMENTE (sem partilhar a célula de refcount não-atómico). Senão (fn_ptr=0, ex.: closure
        // do interpretador da MIR; ou captura não-`Send` como um Object) → erro explícito → fallback
        // honesto (pilar "nunca falhar em silêncio").
        Value::NativeClosure(nc) => {
            if nc.fn_ptr == 0 {
                return Err("is a native callback that cannot be transferred to a parallel worker (no fn_ptr)".to_string());
            }
            let mut caps = Vec::with_capacity(nc.captures.len());
            for c in &nc.captures {
                caps.push(to_send_guard(c, visiting)?);
            }
            SendValue::NativeClosure { fn_ptr: nc.fn_ptr, captures: caps, arity: nc.arity }
        }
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
        Value::Closure(c) => snapshot_closure(c)?,
        Value::Struct { .. } => return Err("is a struct: structs cannot cross into a parallel worker yet (pass its fields, or a map)".to_string()),
        // Uma fila (`queue`) atravessa por id (handle partilhado), como um canal.
        Value::Object { type_name, data } if type_name.as_str() == "Queue" => {
            match data.downcast_ref::<usize>() {
                Some(id) => SendValue::Queue(*id),
                None => return Err("is a corrupted queue handle".to_string()),
            }
        }
        // Sockets (TcpStream/Listener/UdpSocket) também são handles por id.
        Value::Object { type_name, data } if is_handle_tag(type_name) => {
            if let Some(e) = crate::crossing::moved_object(data) {
                return Err(e);
            }
            match data.downcast_ref::<std::sync::Arc<ayize_stdlib::net::Sock>>() {
                Some(s) => SendValue::Handle(s.clone()),
                None => return Err(format!("is a corrupted `{type_name}` handle")),
            }
        }
        // Uma `Task` não atravessa (o handle vive no registo da thread que a lançou), mas o
        // seu RESULTADO sim: a dica aponta o caminho em vez de só recusar.
        Value::Object { type_name, .. } if type_name.as_str() == "Task" => {
            return Err("is a `Task`: tasks cannot cross into a parallel worker \
                        (wait for it first and pass the result: `t.wait()`)"
                .to_string())
        }
        Value::Object { type_name, data } => {
            if let Some(k) = data.downcast_ref::<ayize_stdlib::secret::Key>() {
                return Ok(SendValue::Key(k.clone()));
            }
            return Err(format!("is a `{type_name}` object: objects cannot cross into a parallel worker"))
        }
        Value::Channel(_) => {
            return Err("is a channel: channels cannot cross into a parallel worker \
                        (channels connect cooperative `spawn` tasks; with `spawn go`, use a `queue`)"
                .to_string())
        }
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
    for (i, x) in xs.iter().enumerate() {
        out.push(
            to_send_guard(x, visiting)
                .map_err(|e| with_ctx(&format!("contains an element [{i}] that "), e))?,
        );
    }
    Ok(out)
}

// ── SendValue → Value (reconstrução, na thread chamadora ou no worker) ────────

pub(crate) fn from_send(sv: &SendValue) -> Value {
    match sv {
        SendValue::Queue(id) => Value::Object { type_name: Rc::new("Queue".to_string()), data: Rc::new(*id) },
        SendValue::Handle(s) => Value::Object {
            type_name: Rc::new(s.kind().type_name().to_string()),
            data: Rc::new(s.clone()),
        },
        SendValue::Key(k) => crate::crypto::value(k.clone()),
        SendValue::Int(n) => Value::Int(*n),
        SendValue::Num(k, bits) => Value::Num(*k, *bits),
        SendValue::Decimal(d) => crate::decimal::value(*d),
        SendValue::Float(f) => Value::Float(*f),
        SendValue::Bool(b) => Value::Bool(*b),
        SendValue::Str(s) => Value::Str(Rc::new(s.clone())),
        SendValue::Bytes(b) => Value::Bytes(b.clone()),
        SendValue::Nil => Value::Nil,
        SendValue::List(xs) => Value::list(xs.iter().map(from_send).collect()),
        SendValue::Set(xs) => Value::Set(Rc::new(std::cell::RefCell::new(xs.iter().map(from_send).collect()))),
        SendValue::Tuple(xs) => Value::Tuple(Rc::new(xs.iter().map(from_send).collect())),
        SendValue::Map(m) => {
            let v: Vec<(String, Value)> = m.iter().map(|(k, val)| (k.clone(), from_send(val))).collect();
            Value::Map(Rc::new(std::cell::RefCell::new(v.into())))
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
        SendValue::Closure { name, params, body, sig, me, data, defs } => {
            // Reconstrói um scope partilhado com os dados + TODAS as funções nomeadas
            // alcançáveis. Como as funções partilham este scope (que as contém por nome),
            // a recursão e a recursão mútua resolvem-se (tie-the-knot).
            // Filho de um global vazio, e não ele próprio um global: esse o colector de ciclos dá
            // por vivo, e o ciclo escopo → função → escopo fugia em cada elemento do `map`.
            let scope = env::child(&env::global());
            for (k, val) in data {
                scope.borrow_mut().define(k, from_send(val));
            }
            for (k, def) in defs {
                let c = Value::Closure(Rc::new(crate::value::Closure {
                    name: Rc::from(k.as_str()),
                    params: def.params.clone(),
                    body: std::sync::Arc::new((*def.body).clone()),
                    env: match &def.labels {
                        None => scope.clone(),
                        Some(ls) => {
                            let own = env::child(&scope);
                            ls.iter().for_each(|(k, l)| own.borrow_mut().define(k, Value::Str(Rc::new(l.clone()))));
                            own
                        }
                    },
                    sig: def.sig.clone(),
                    code: crate::vm::Slot::named(def.me),
                }));
                scope.borrow_mut().define(k, c);
            }
            if !defs.is_empty() && crate::gc::enabled() {
                crate::gc::note_env(&scope);
            }
            Value::Closure(Rc::new(crate::value::Closure {
                name: Rc::from(name.as_str()),
                params: params.clone(),
                body: std::sync::Arc::new((**body).clone()),
                env: scope.clone(),
                sig: sig.clone(),
                code: crate::vm::Slot::named(*me),
            }))
        }
        // Reconstrói um callback nativo NA WORKER: cada worker tem a SUA cópia das capturas; o
        // thunk fecha sobre o `fn_ptr` + essa cópia e chama o despachador nativo registado, que
        // reconstrói o ambiente nativo THREAD-LOCAL por-chamada (refcount não-atómico nunca
        // partilhado entre threads). O `fn_ptr` é estável (código JIT vivo / símbolo AOT ligado).
        SendValue::NativeClosure { fn_ptr, captures, arity } => {
            let fp = *fn_ptr;
            let ar = *arity;
            let caps: Vec<Value> = captures.iter().map(from_send).collect();
            let caps_for_thunk = caps.clone();
            let thunk = move |args: &[Value]| -> Result<Value, String> {
                // Revalida a aridade ANTES de despachar (o `fn_ptr` escolhe a ABI por `args.len()`;
                // uma lambda de aridade errada leria um parâmetro não passado → UB / null-deref).
                // Mesma garantia E0581 que o `thunk` same-thread da ponte (`ayize-rt-std`).
                if ar >= 0 && args.len() as i64 != ar {
                    return Err(format!(
                        "E0581: `<lambda>` expects {ar} argument(s), got {}",
                        args.len()
                    ));
                }
                crate::value::call_native_dispatch(fp, &caps_for_thunk, args)
            };
            Value::NativeClosure(Rc::new(crate::value::NativeClosure {
                thunk: Box::new(thunk),
                fn_ptr: fp,
                captures: caps,
                arity: ar,
                held: None,
            }))
        }
    }
}

/// Snapshot de uma closure → bundle isolado. Recolhe, por BFS, todas as **funções
/// nomeadas** alcançáveis pelas variáveis livres (deduplicadas por nome, incl. a própria
/// se recursiva) e as variáveis livres não-closure (`data`). Erra se alguma função mutar
/// uma variável capturada.
fn snapshot_closure(f: &crate::value::Closure) -> Result<SendValue, String> {
    use std::collections::HashSet;
    let home = env::labels(&f.env);
    let mut data: Vec<(String, SendValue)> = Vec::new();
    let mut data_seen: HashSet<String> = HashSet::new();
    let mut defs: Vec<(String, ClosureDef)> = Vec::new();
    let mut def_seen: HashSet<String> = HashSet::new();
    // Os nomes que não são de fora: os parâmetros e, numa `fn` local, o dela.
    let own = |c: &crate::value::Closure| c.params.iter().copied().chain(c.code.me).collect::<Vec<_>>();
    // funções por processar (nomes dela, corpo, env onde resolver as suas variáveis livres).
    let mut work = vec![(own(f), f.body.clone(), f.env.clone())];
    while let Some((ps, bd, ev)) = work.pop() {
        let fa = free_analysis(&bd, &ps);
        // Mutação por método sobre um contentor capturado (copiado para o worker) → perdida.
        let mut bad = fa.bad_mut;
        for nm in &fa.method_mut {
            if let Some(v) = env::lookup(&ev, nm) {
                if matches!(v, Value::List(_) | Value::Map(_) | Value::Set(_) | Value::Struct { .. }) {
                    bad.insert(nm.clone());
                }
            }
        }
        if !bad.is_empty() {
            let mut names: Vec<_> = bad.into_iter().collect();
            names.sort();
            return Err(format!(
                "{}: mutates captured variable(s) {{{}}}; the mutation would be lost (the worker \
                 runs on a copy). Return the result instead (the task's / `map`'s return value) \
                 or send it through a `queue`",
                crate::codes::Code::E0558.as_str(),
                names.join(", ")
            ));
        }
        let mut frees: Vec<String> = fa.free.into_iter().collect();
        frees.sort(); // ordem determinística
        for nm in frees {
            if def_seen.contains(&nm) || data_seen.contains(&nm) {
                continue;
            }
            match env::lookup(&ev, &nm) {
                Some(Value::Closure(c)) => {
                    def_seen.insert(nm.clone());
                    let labels = Some(env::labels(&c.env)).filter(|ls| *ls != home);
                    defs.push((nm, ClosureDef { params: c.params.clone(), body: Box::new((*c.body).clone()), sig: c.sig.clone(), me: c.code.me, labels }));
                    work.push((own(&c), c.body.clone(), c.env.clone()));
                }
                Some(other) => {
                    data_seen.insert(nm.clone());
                    // Nomear o valor: antes o erro subia como "a função é um canal" — errado
                    // (a função não é um canal; usa um) e sem dizer QUAL variável.
                    let sv = to_send(&other).map_err(|e| with_ctx(&format!("uses `{nm}`, which "), e))?;
                    data.push((nm, sv));
                }
                None => {} // builtin global ausente → o worker erra ao usar (nunca silêncio)
            }
        }
    }
    data.extend(home.into_iter().map(|(k, l)| (k, SendValue::Str(l))));
    Ok(SendValue::Closure { name: f.name.to_string(), params: f.params.clone(), body: Box::new((*f.body).clone()), sig: f.sig.clone(), me: f.code.me, data, defs })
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

/// Registo global das tarefas M:N (`spawn go` / `parallel.go`).
///
/// Antes era um `Vec<Option<TaskHandle>>` que **só crescia** — cada `spawn go` empurrava
/// uma entrada e o `wait` punha-a a `None`, mas nunca a removia: o id era o índice, por
/// isso o `Vec` não podia encolher (memória crescia sem limite; #3 da crítica do Pike).
///
/// Agora é um `HashMap<id, TaskHandle>` com um contador monótono para os ids. Assim:
/// - `wait(id)` **remove** a entrada após o `join` → a memória volta à linha de base;
/// - uma tarefa que terminou mas ainda não foi esperada FICA no registo, para o seu
///   resultado/erro continuar observável (nunca se descarta em silêncio um pânico ou um
///   valor — pilar da Ayize);
/// - o tamanho do registo fica assim limitado a {tarefas em curso} ∪ {terminadas-não-
///   esperadas}, e NÃO ao total histórico de tarefas lançadas.
struct TaskReg {
    tasks: HashMap<u64, TaskHandle>,
    next_id: u64,
}

type Reg = SMutex<TaskReg>;

fn tasks() -> &'static Reg {
    static T: OnceLock<Reg> = OnceLock::new();
    T.get_or_init(|| SMutex::new(TaskReg { tasks: HashMap::new(), next_id: 0 }))
}
fn tlock() -> std::sync::MutexGuard<'static, TaskReg> {
    tasks().lock().unwrap_or_else(|p| p.into_inner())
}

/// Lança `f` numa thread real (paralelo M:N) e devolve o id da `Task`. `f` tem de ser uma
/// função de 0 argumentos e Send-safe (capturas no subconjunto seguro).
pub(crate) fn go(f: &Value) -> Result<usize, String> {
    match f {
        Value::Closure(c) if c.params.is_empty() => {}
        Value::Native(_) | Value::NativeFn(_) => {}
        Value::Closure(c) => return Err(format!("go: the function must take 0 arguments, it takes {}", c.params.len())),
        other => return Err(format!("go: the argument must be a function, not {}", crate::value::type_name(other))),
    }
    crate::sched::no_tasks()?;
    let sf = to_send(f).map_err(|e| with_ctx("go: the task ", e))?;
    crate::mem::going_parallel();
    let handle = std::thread::Builder::new()
        .stack_size(crate::eval::EVAL_STACK)
        .spawn(move || -> Result<SendValue, String> {
            let func = from_send(&sf);
            let r = match crate::eval::call(func, vec![]) {
                Ok(v) => to_send(&v).map_err(|m| with_ctx("go: the task's result ", m)),
                Err(c) => Err(c.into_message()),
            };
            crate::gc::collect_at_task_end();
            r
        })
        .map_err(|e| format!("go: cannot create the task's thread: {}", crate::sched::thread_spawn_failure(&e)))?;
    let mut t = tlock();
    let id = t.next_id;
    t.next_id += 1;
    t.tasks.insert(id, handle);
    Ok(id as usize)
}

/// Espera que a `Task` termine e devolve o seu resultado (ou um `Err` da linguagem se
/// a função falhou / a thread entrou em pânico). Só pode ser chamado uma vez: ao esperar,
/// a entrada é **removida** do registo (memória limitada).
pub(crate) fn wait(id: usize) -> Result<Value, String> {
    // Remove a entrada SOB o lock, mas faz o `join` (bloqueante) FORA do lock — senão uma
    // tarefa demorada prenderia o registo a todas as outras (`go`/`done`/`wait`).
    let handle = tlock().tasks.remove(&(id as u64));
    match handle {
        // `join` bloqueante: liberta o token do escalonador cooperativo enquanto espera
        // (um `t.wait()` numa tarefa `spawn` parava todas as outras).
        Some(h) => match crate::conc::blocking(|| h.join()) {
            Ok(Ok(sv)) => Ok(from_send(&sv)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("go: the task panicked".to_string()),
        },
        None => Err("go: invalid task, or already waited for".to_string()),
    }
}

/// `true` se a tarefa já terminou (não bloqueia). `false` se ainda a correr ou já esperada.
pub(crate) fn done(id: usize) -> bool {
    tlock().tasks.get(&(id as u64)).map(|h| h.is_finished()).unwrap_or(false)
}

/// Nº de tarefas vivas no registo (em curso + terminadas-não-esperadas). Usado pelos testes
/// para confirmar que o registo NÃO cresce sem limite (volta à linha de base após `wait`).
#[cfg(test)]
pub(crate) fn registry_len() -> usize {
    tlock().tasks.len()
}

// ── Análise de variáveis livres do corpo da closure ──────────────────────────

struct FreeAnalysis {
    /// Nomes usados mas não ligados localmente — têm de ser capturados (snapshot).
    free: HashSet<String>,
    /// Nomes capturados que o corpo MUTA (a mutação perder-se-ia no worker) → erro.
    bad_mut: HashSet<String>,
    /// Nomes capturados sobre os quais se chama um método MUTANTE (`xs.push(v)`). Só é
    /// erro se o valor capturado for um contentor COPIADO (lista/mapa/conjunto/struct);
    /// um handle partilhado (`queue.push`) é o canal legítimo de volta.
    method_mut: HashSet<String>,
    /// Nomes de fora usados dentro de uma closure do corpo (`fn(…)`, `spawn go`), locais do corpo ou não.
    captured: HashSet<String>,
}

impl FreeAnalysis {
    fn new() -> FreeAnalysis {
        FreeAnalysis { free: HashSet::new(), bad_mut: HashSet::new(), method_mut: HashSet::new(), captured: HashSet::new() }
    }

    /// Junta o que uma closure do corpo (`inner`, analisada sozinha) usa de fora dela.
    fn absorb(&mut self, inner: FreeAnalysis, bound: &HashSet<String>) {
        let outside = |n: &String| !bound.contains(n);
        self.captured.extend(inner.free.iter().chain(&inner.bad_mut).cloned());
        self.free.extend(inner.free.into_iter().filter(outside));
        self.bad_mut.extend(inner.bad_mut.into_iter().filter(outside));
        self.method_mut.extend(inner.method_mut.into_iter().filter(outside));
    }
}

/// Os nomes de fora que as closures criadas em `body` usam: as variáveis que têm de viver num escopo, e
/// não num registo (`vm`).
pub(crate) fn captured_names(body: &Block) -> HashSet<String> {
    let mut fa = FreeAnalysis::new();
    walk_block(body, &HashSet::new(), &mut fa);
    fa.captured
}

/// Se `body`, de uma função com estes parâmetros, usa o nome `n` de fora.
pub(crate) fn uses(body: &Block, params: &[ayize_parser::name::Name], n: ayize_parser::name::Name) -> bool {
    free_analysis(body, params).free.contains(n.as_str())
}

fn free_analysis(body: &Block, params: &[ayize_parser::name::Name]) -> FreeAnalysis {
    let mut fa = FreeAnalysis::new();
    let bound: HashSet<String> = params.iter().map(|p| p.to_string()).collect();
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

/// O nome na raiz de um lugar (`xs`, `obj.campo`, `m["k"][0]` → `xs`/`obj`/`m`).
fn root_ident(e: &Expr) -> Option<&str> {
    match e {
        Expr::Ident(n, _) => Some(n),
        Expr::Field { base, .. } | Expr::Index { base, .. } => root_ident(base),
        _ => None,
    }
}

fn bind_pattern(p: &Pattern, b: &mut HashSet<String>) {
    b.extend(p.names().iter().map(|n| n.to_string()));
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
            bound.insert(name.to_string());
        }
        Stmt::LetPat { pattern, value, .. } => {
            walk_expr(value, bound, fa);
            bind_pattern(pattern, bound);
        }
        Stmt::Assign { name, value } => {
            walk_expr(value, bound, fa);
            mutate_name(name, bound, fa);
        }
        Stmt::SetField { object, value, .. } => {
            walk_expr(object, bound, fa);
            walk_expr(value, bound, fa);
            if let Expr::Ident(n, _) = object {
                mutate_name(n, bound, fa);
            }
        }
        Stmt::SetIndex { base, index, value } => {
            walk_expr(base, bound, fa);
            walk_expr(index, bound, fa);
            walk_expr(value, bound, fa);
            if let Expr::Ident(n, _) = base {
                mutate_name(n, bound, fa);
            }
        }
        Stmt::CompoundAssign { target, value, .. } => {
            // O alvo é lido E escrito (o lugar aparece dos dois lados).
            walk_expr(target, bound, fa);
            walk_expr(value, bound, fa);
            match target {
                Expr::Ident(n, _) => mutate_name(n, bound, fa),
                Expr::Field { base, .. } | Expr::Index { base, .. } => {
                    if let Expr::Ident(n, _) = base.as_ref() {
                        mutate_name(n, bound, fa);
                    }
                }
                _ => {}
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
            b.insert(name.to_string());
            walk_block(then_block, &b, fa);
            if let Some(eb) = else_block {
                walk_block(eb, bound, fa);
            }
        }
        Stmt::For { vars, iter, body } => {
            walk_expr(iter, bound, fa);
            let mut b = bound.clone();
            for v in vars {
                b.insert(v.to_string());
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
                arm.guard.iter().for_each(|g| walk_expr(g, &b, fa));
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
                            b.insert(v.to_string());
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
        Expr::Int(_) | Expr::Big(_) | Expr::Spelled(..) | Expr::Float(_) | Expr::Str(_) | Expr::Bytes(_) | Expr::Bool(_) | Expr::Nil => {}
        Expr::Range { start, end, .. } => {
            walk_expr(start, bound, fa);
            walk_expr(end, bound, fa);
        }
        Expr::Ident(n, _) => use_name(n, bound, fa),
        Expr::Unary { expr, .. } => walk_expr(expr, bound, fa),
        Expr::Binary { left, right, .. } => {
            walk_expr(left, bound, fa);
            walk_expr(right, bound, fa);
        }
        Expr::Call { callee, args } => {
            // `xs.push(v)` sobre um nome capturado: mutação por método (perder-se-ia).
            if let Expr::Field { base, name } = callee.as_ref() {
                if MUTATING_METHODS.contains(&name.as_str()) {
                    if let Some(root) = root_ident(base) {
                        if !bound.contains(root) {
                            fa.method_mut.insert(root.to_string());
                        }
                    }
                }
            }
            walk_expr(callee, bound, fa);
            for a in args {
                walk_expr(a.expr(), bound, fa);
            }
        }
        Expr::Lambda { params, body, def, .. } => {
            let mut own = params.to_vec();
            own.extend(def.iter().map(|d| d.name)); // uma `fn` local não se captura a si própria
            fa.absorb(free_analysis(body, &own), bound);
        }
        Expr::Index { base, index } => {
            walk_expr(base, bound, fa);
            walk_expr(index, bound, fa);
        }
        Expr::Slice { base, start, end, .. } => {
            walk_expr(base, bound, fa);
            for e in [start, end].into_iter().flatten() {
                walk_expr(e, bound, fa);
            }
        }
        Expr::MultiIndex { base, items } => {
            walk_expr(base, bound, fa);
            for e in items.iter().flat_map(|s| s.exprs()) {
                walk_expr(e, bound, fa);
            }
        }
        Expr::List(xs) | Expr::SetLit(xs) | Expr::Tuple(xs) => {
            for x in xs {
                walk_expr(x, bound, fa);
            }
        }
        Expr::ListComp { expr, pattern, iter, cond, .. } => {
            walk_expr(iter, bound, fa);
            let mut b = bound.clone();
            bind_pattern(pattern, &mut b);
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
                if let InterpPart::Expr(e, _) = part {
                    walk_expr(e, bound, fa);
                }
            }
        }
        Expr::Field { base, .. } => walk_expr(base, bound, fa),
        Expr::Try { expr } => walk_expr(expr, bound, fa),
        Expr::StructLit { base, fields, .. } => {
            base.iter().for_each(|b| walk_expr(b, bound, fa));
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
        Expr::Spawn(e) => walk_expr(e, bound, fa),
        Expr::Go(e) => {
            let mut inner = FreeAnalysis::new();
            walk_expr(e, &HashSet::new(), &mut inner);
            fa.absorb(inner, bound);
        }
        Expr::Train { model, config, .. } => {
            walk_expr(model, bound, fa);
            for (_, e) in config { walk_expr(e, bound, fa); }
        }
        Expr::Infer { model, input, .. } | Expr::Embed { model, input } => {
            walk_expr(model, bound, fa);
            walk_expr(input, bound, fa);
        }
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
                arm.guard.iter().for_each(|g| walk_expr(g, &b, fa));
                walk_block(&arm.body, &b, fa);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ilist(xs: &[i64]) -> Value {
        Value::list(xs.iter().map(|&n| Value::Int(n)).collect())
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

    /// No wasm, o erro da função saía com um segundo código à frente.
    #[test]
    fn sem_threads_o_erro_e_o_mesmo() {
        let f = crate::try_run("fn main() { return fn(x: string) => x }").unwrap();
        let xs = ilist(&[1, 2]);
        let (sf, elems) = (to_send(&f).unwrap(), vec![to_send(&Value::Int(1)).unwrap()]);
        let threads = par_map(&[xs, f]).unwrap_err();
        assert!(threads.starts_with("[E0554]"), "veio: {threads}");
        assert_eq!(in_sequence(&sf, &elems).unwrap_err(), threads);
        // Dentro de uma função, a pilha dela não entra no erro, e volta ao lugar.
        let frames = || crate::task_ctx::with(|t| t.frames.borrow().len());
        crate::task_ctx::with(|t| t.frames.borrow_mut().push(("main".into(), 3, 0..0, 0)));
        let sequence = in_sequence(&sf, &elems).unwrap_err();
        assert_eq!(frames(), 1);
        crate::task_ctx::with(|t| t.frames.borrow_mut().pop());
        assert_eq!(sequence, threads);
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

    fn boom(_a: &[Value]) -> Value {
        panic!("worker on fire");
    }

    /// #3 (crítica do Pike): o registo de tarefas M:N CRESCIA sem limite. Lançar muitas
    /// tarefas num ciclo, esperando cada uma, tem de manter o registo limitado — volta à
    /// linha de base após o `wait` (a entrada é removida no `join`).
    #[test]
    fn registry_nao_cresce_sem_limite() {
        let baseline = registry_len();
        for _ in 0..2000 {
            let id = go(&Value::Native(ret42)).unwrap();
            assert_eq!(wait(id).unwrap(), Value::Int(42)); // resultado observável
        }
        // Sem a correção, isto seria ~2000 (o Vec só crescia). Agora volta à base. A folga
        // (+64) cobre tarefas em curso de OUTROS testes a correr em paralelo no mesmo registo
        // global — continua a apanhar um leak de ~2000 entradas.
        let after = registry_len();
        assert!(
            after <= baseline + 64,
            "registo de tarefas cresceu sem limite: base {baseline}, depois {after}"
        );
    }

    /// O erro/pânico de uma tarefa continua observável após o `wait` (não cai em silêncio),
    /// E a entrada é igualmente removida (registo limitado mesmo no caminho de erro).
    #[test]
    fn erro_de_tarefa_e_observavel_e_entrada_removida() {
        let baseline = registry_len();
        let id = go(&Value::Native(boom)).unwrap();
        let r = wait(id); // junta a thread em pânico → erro visível
        assert!(r.is_err(), "um pânico da tarefa tem de ser observável");
        assert!(wait(id).is_err()); // já removida → segunda espera erra
        assert!(registry_len() <= baseline + 64, "entrada não foi reclamada após erro");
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
            Value::list(vec![Value::Float(1.5), Value::Bool(true), Value::Nil]),
        ]));
        let back = from_send(&to_send(&v).unwrap());
        assert_eq!(v, back);
    }

    #[test]
    fn to_send_rejeita_nao_send() {
        // objeto opaco e canal não são Send → erro explícito (não silêncio).
        let obj = Value::Object { type_name: Rc::new("X".into()), data: Rc::new(5u8) };
        assert!(to_send(&obj).is_err());
        assert!(to_send(&Value::Channel(crate::sched::ChanRef::detached(0))).is_err());
    }

    /// Constrói um callback nativo *snapshotável* (fn_ptr≠0) com a aridade declarada `arity`.
    /// O `thunk` é um manequim — só o caminho de ENVIO (to_send/from_send) e a verificação de
    /// aridade são exercitados, por isso nunca chega a invocar despacho nativo.
    fn fake_native_closure(arity: i64) -> Value {
        Value::NativeClosure(Rc::new(crate::value::NativeClosure {
            thunk: Box::new(|_: &[Value]| Ok(Value::Nil)),
            fn_ptr: 1, // ≠ 0 ⇒ snapshotável (atravessa para uma worker)
            captures: Vec::new(),
            arity,
            held: None,
        }))
    }

    /// REGRESSÃO (painel Graydon, BLOCKER): `parallel.map` chama sempre o callback com 1 arg.
    /// Um callback nativo com aridade DECLARADA ≠ 1 tem de ser rejeitado já na entrada — antes,
    /// passava e a ABI errada lia um parâmetro não passado (UB / null-deref numa worker).
    #[test]
    fn par_map_rejeita_callback_nativo_de_aridade_errada() {
        let r = par_map(&[ilist(&[1, 2, 3]), fake_native_closure(2)]);
        assert!(r.is_err(), "callback nativo de aridade 2 tem de ser recusado por parallel.map");
        let msg = r.unwrap_err();
        assert!(msg.contains("1 argument"), "a mensagem deve apontar a aridade, foi: {msg}");
        // Uma closure de aridade DECLARADA 1 passa o guarda de entrada (a falha posterior, se houver,
        // seria só por o despacho nativo não estar registado num teste unitário — não é a aridade).
        let ok_guard = par_map(&[ilist(&[1, 2, 3]), fake_native_closure(1)]);
        let rejected_by_arity = ok_guard.as_ref().is_err_and(|e| e.contains("1 argument"));
        assert!(!rejected_by_arity, "aridade 1 não pode ser recusada pelo guarda de aridade");
    }

    /// REGRESSÃO (painel Graydon, BLOCKER): a `SendValue::NativeClosure` carrega agora a `arity`,
    /// e o `thunk` reconstruído na worker REVALIDA-a ANTES de despachar (defesa em profundidade).
    /// Sem isto, a worker chamaria a ABI errada — exatamente o que a correção v0.32 deixou em aberto
    /// no caminho paralelo. Aqui chamamos o thunk com 1 arg numa closure de aridade 2 → erro E0581
    /// limpo, sem nunca tocar no despacho nativo (não registado).
    #[test]
    fn from_send_revalida_aridade_na_worker() {
        let sent = to_send(&fake_native_closure(2)).expect("snapshotável");
        // a aridade tem de atravessar a fronteira de envio.
        match &sent {
            SendValue::NativeClosure { arity, .. } => assert_eq!(*arity, 2),
            _ => panic!("esperado SendValue::NativeClosure"),
        }
        let back = from_send(&sent);
        let Value::NativeClosure(nc) = &back else { panic!("esperado NativeClosure reconstruída") };
        let err = (nc.thunk)(&[Value::Int(1)]).expect_err("aridade 2 chamada com 1 arg → erro");
        assert!(err.contains("E0581"), "erro de aridade na worker deve ser E0581: {err}");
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
            Spanned::no_span(1, Stmt::Let {
                name: "y".into(), name_span: 0..0, mutable: false, ty: None,
                value: Expr::Binary {
                    op: ayize_parser::ast::BinOp::Add,
                    left: Box::new(Expr::Ident("x".into(), 0..0)),
                    right: Box::new(Expr::Ident("k".into(), 0..0)),
                },
            }),
            Spanned::no_span(2, Stmt::Assign {
                name: "total".into(),
                value: Expr::Binary {
                    op: ayize_parser::ast::BinOp::Add,
                    left: Box::new(Expr::Ident("total".into(), 0..0)),
                    right: Box::new(Expr::Int(1)),
                },
            }),
            Spanned::no_span(3, Stmt::Return(Some(Expr::Ident("y".into(), 0..0)))),
        ]
        .into();
        let fa = free_analysis(&body, &["x".into()]);
        // `x` (param) e `y` (local) não são livres; `k` e `total` são.
        assert!(fa.free.contains("k"));
        assert!(fa.free.contains("total"));
        assert!(!fa.free.contains("x"));
        assert!(!fa.free.contains("y"));
        // `total` é mutado e é capturado → bad_mut.
        assert!(fa.bad_mut.contains("total"));
    }
}
