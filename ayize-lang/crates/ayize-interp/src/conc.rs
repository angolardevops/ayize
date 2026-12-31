//! Cola entre o avaliador e o escalonador cooperativo ([`crate::sched`]): o
//! contexto de execução por-thread, as conversões `Value`↔`OwnedValue` (a fronteira
//! "share by communicating") e o arranque do programa dentro do escalonador.
//! (Sprint 1 do épico de concorrência.)
use crate::codes::{err, Code};

use crate::sched::{Ctx, EndWait, OwnedValue, Scheduler, SelOp, SelResult, Stop};
use crate::task_ctx;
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
    /// A sessão de `ayize test` desta corrida, partilhada com as tarefas `spawn`
    /// (`None` fora de `ayize test`: os resultados de `test.it` não têm quem os leia).
    pub test: Option<Arc<ayize_stdlib::testkit::TestSession>>,
    /// Os módulos `.az` desta corrida já lidos, partilhados com as tarefas `spawn`.
    pub modules: Arc<ModuleCache>,
}

/// Os módulos `.az` de uma corrida, lidos e analisados uma só vez.
///
/// PORQUÊ: cada tarefa `spawn` constrói o seu env, e com ele o de cada módulo `.az` que o
/// programa importa. Sem esta cache, isso era procurar o ficheiro, lê-lo do disco e
/// analisá-lo outra vez a cada `spawn` (~24 µs por tarefa com um módulo pequeno). A cache
/// vive na corrida (a `main` e as tarefas que ela cria), e não no processo: o REPL e quem
/// corre vários programas no mesmo processo continuam a ver o ficheiro como está.
/// Chave: (pasta de quem importa, nome do módulo); valor: o caminho canónico e o programa.
#[derive(Default)]
pub struct ModuleCache(std::sync::Mutex<std::collections::HashMap<ModuleKey, (PathBuf, Arc<Program>)>>);

/// (pasta de quem importa, nome do módulo).
type ModuleKey = (PathBuf, String);

impl ModuleCache {
    pub(crate) fn get(&self, base: &Path, name: &str) -> Option<(PathBuf, Arc<Program>)> {
        let m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        m.get(&(base.to_path_buf(), name.to_string())).cloned()
    }

    pub(crate) fn insert(&self, base: &Path, name: &str, canon: PathBuf, prog: Arc<Program>) {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        m.insert((base.to_path_buf(), name.to_string()), (canon, prog));
    }
}

/// A cache de módulos `.az` da corrida corrente (`None` fora do escalonador: o REPL).
pub(crate) fn module_cache() -> Option<Arc<ModuleCache>> {
    current_exec().map(|e| e.modules.clone())
}

// O `ExecCtx` da tarefa corrente vive no `TaskCtx` (AEP-0029 F1), não num thread-local.
fn set_exec(e: ExecCtx) {
    crate::trace::run(e.ctx.id);
    task_ctx::with(|t| *t.exec.borrow_mut() = Some(Rc::new(e)));
    crate::profile::resume(); // a tarefa começa aqui: a thread pode ter corrido outra antes
}
fn clear_exec() {
    crate::profile::flush();
    task_ctx::with(|t| *t.exec.borrow_mut() = None);
}

/// O `ExecCtx` da tarefa corrente, SEM segurar o `borrow` (é um `Rc`): quem o usa pode
/// fazer uma operação que passa o token. A operação não pode correr dentro
/// de `task_ctx::with` (ver a regra lá).
fn current_exec() -> Option<Rc<ExecCtx>> {
    task_ctx::with(|t| t.exec.borrow().clone())
}

/// A sessão de `ayize test` da tarefa corrente, se houver.
pub(crate) fn current_test_session() -> Option<Arc<ayize_stdlib::testkit::TestSession>> {
    current_exec().and_then(|e| e.test.clone())
}

fn outside_token() -> bool {
    task_ctx::with(|t| t.outside_token.get())
}

fn with_ctx<T>(f: impl FnOnce(&ExecCtx) -> T) -> Result<T, String> {
    // Rede de segurança: uma operação de escalonador (canal, `spawn`, `select`, espera numa
    // fila) a partir de código que corre FORA do token ([`blocking`]) partia o protocolo — a
    // tarefa não tem o token que a operação pressupõe. As regras de [`native`] nunca deixam isso
    // acontecer; se algum dia acontecer, é um erro explícito, nunca um hang ou corrupção.
    if outside_token() {
        return Err("E0500: internal error: a channel/spawn/select operation ran outside the scheduler token (this is a bug; please report)".to_string());
    }
    current_exec()
        .as_deref()
        .map(f)
        .ok_or_else(|| err(Code::E0570, "spawn/chan/`<-` need a running program (use `ayize run`)"))
}

/// As contagens de tarefas do escalonador desta tarefa; `None` fora dele (REPL, `parallel.*`).
pub(crate) fn task_counts() -> Option<crate::sched::TaskCounts> {
    current_exec().map(|e| e.ctx.sched.counts())
}

// ── chamadas bloqueantes e preempção ──

/// Corre `f` — uma chamada que BLOQUEIA a thread do SO (sleep, I/O de ficheiros,
/// rede, stdin, `os.exec`, HTTP) — SEM segurar o token do escalonador cooperativo.
///
/// Antes, um `time.sleep(3.0)` numa tarefa parava TODAS as outras durante 3 s (só
/// uma tarefa corre de cada vez e o token só passava em operações de canal —
/// auditoria 2026-12). Agora a tarefa entra em `Wait::External` (como o `<- q` de
/// uma `queue`): o token passa à próxima executável, `f` corre em paralelo com
/// elas, e no fim a tarefa readquire o token e retoma. O detector de deadlock sabe
/// que uma tarefa bloqueada fora do escalonador ainda pode voltar.
///
/// **Fora do escalonador** (REPL, workers `parallel.*`, `spawn go`, testes) é só
/// `f()`. Regra para quem chama: `f` não deve tocar em estado do escalonador
/// (canais, `spawn`); valores `Rc` da própria tarefa são seguros (nenhuma outra
/// tarefa os vê — cada uma tem o seu env). Se o escalonador abortar enquanto `f`
/// corre (ex.: `main` terminou), o resultado é devolvido na mesma e a tarefa
/// desiste na próxima operação de canal ou [`maybe_yield`].
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    outside(false, f)
}

/// [`blocking`] para uma computação: o mesmo protocolo, mas no perfil (`profile`) o tempo de `f` conta,
/// em vez de ser uma espera.
pub fn computing<T>(f: impl FnOnce() -> T) -> T {
    outside(true, f)
}

fn outside<T>(computes: bool, f: impl FnOnce() -> T) -> T {
    use crate::sched::ExternalWaitOutcome;
    // REENTRANTE: uma chamada aninhada (p.ex. um método pesado que use outro) já corre fora do
    // token — liberta-lo outra vez desfazia o protocolo do escalonador (a tarefa ficava marcada
    // como em espera externa sem ter o token). Corre `f` directamente.
    if outside_token() {
        return f();
    }
    // Clona o `Ctx` (um `Arc`): não segura o `borrow` do `TaskCtx` durante `f`.
    let ctx = current_exec().map(|x| x.ctx.clone());
    let Some(ctx) = ctx else {
        crate::profile::flush();
        let r = f();
        if !computes {
            crate::profile::resume();
        }
        return r;
    };
    // Antes de largar o token: depois, esta tarefa já não é a única a correr.
    crate::trace::park(ctx.id, if computes { "native" } else { "external" });
    let released = ctx.begin_external_wait() == ExternalWaitOutcome::Proceed;
    // O guarda repõe o flag mesmo se `f` entrar em pânico (o pânico continua a subir).
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            task_ctx::with(|t| t.outside_token.set(false));
        }
    }
    task_ctx::with(|t| t.outside_token.set(true));
    let r = {
        let _reset = Reset;
        f()
    };
    if computes {
        crate::profile::flush();
    }
    if released {
        let _ = ctx.end_external_wait();
    }
    r
}



/// Limiar de trabalho (em multiplicações-acumulações, MACs) a partir do qual uma
/// computação nativa da stdlib (matmul/`@`) corre FORA do token ([`heavy`]). 2²¹ ≈ um
/// matmul 128³ — ~1–3 ms no CPU; abaixo disto o custo da troca de token (dois locks e
/// um acordar de thread, dezenas de µs) não compensa, e o escalonamento de programas
/// pequenos fica exactamente o de sempre.
pub const HEAVY_MACS: usize = 1 << 21;

/// Corre uma computação nativa PESADA (`work` ≥ [`HEAVY_MACS`]) sem segurar o token do
/// escalonador — como [`blocking`], mas para CPU/GPU em vez de I/O. Antes, um `@`
/// enorme ou um `gpt.train` numa tarefa pendurava TODAS as outras (só a contagem do
/// avaliador, [`maybe_yield`], preemptava — auditoria 2026-12, item aberto).
///
/// Segurança (a regra de [`blocking`]): `f` só pode tocar em dados PRÓPRIOS da tarefa
/// que a chama — tensores/modelos extraídos dos seus valores (os `Rc` de uma tarefa
/// nunca são vistos por outra: cada uma tem o seu env, na sua thread, e só cópias
/// `OwnedValue` atravessam canais) e estado global `Sync` (o device GPU num
/// `OnceLock`). `f` NUNCA chama de volta o interpretador (closures `.az`, canais,
/// `spawn`) — não há callbacks nas operações envolvidas.
///
/// Determinismo: o RESULTADO de `f` é o mesmo; o que passa a depender do tempo é só
/// QUANTO as outras tarefas avançam enquanto `f` corre (como num `sleep`/I/O). O
/// protocolo de passagem é determinista num ponto: as tarefas executáveis no instante
/// em que `f` começa correm (pelo menos até ao seu próximo ponto de escalonamento)
/// ANTES de esta tarefa retomar — o token é-lhes entregue já, por round-robin.
pub fn heavy<T>(work: usize, f: impl FnOnce() -> T) -> T {
    if work >= HEAVY_MACS {
        computing(f)
    } else {
        f()
    }
}

// ── regra GERAL para as chamadas nativas ──

/// Tamanho de um valor para efeitos de [`native`] — RASO (O(1)): o nº de elementos de uma
/// lista/mapa/conjunto/tuplo, os bytes de uma string, os elementos de um `Tensor`/`Var`, as
/// células de um `Frame`. Mede o volume de dados que a operação nativa vai percorrer.
pub fn value_work(v: &Value) -> usize {
    use ayize_stdlib::{autograd::Var, frame::Frame, linalg::Tensor};
    let numel = |s: &[usize]| s.iter().fold(1usize, |a, &d| a.saturating_mul(d));
    match v {
        Value::List(xs) => xs.borrow().len(),
        Value::Tuple(xs) => xs.len(),
        Value::Map(m) => m.borrow().len(),
        Value::Set(s) => s.borrow().len(),
        Value::Str(s) => s.len(),
        Value::Bytes(b) => b.len(),
        Value::Object { data, .. } => {
            if let Some(t) = data.downcast_ref::<Tensor>() {
                t.data.len()
            } else if let Some(v) = data.downcast_ref::<Var>() {
                numel(&v.shape())
            } else if let Some(f) = data.downcast_ref::<Frame>() {
                f.nrows().saturating_mul(f.ncols().max(1))
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// Objectos da stdlib que são SÓ DADOS (não guardam callbacks nem tocam no escalonador).
/// Qualquer outro objecto nos argumentos de uma chamada nativa mantém-na no token.
const PURE_DATA_OBJECTS: &[&str] = &[
    "Tensor", "Var", "Frame", "Column", "Rolling", "Matrix", "Regex", "Complex", "Image", "QTensor",
    "Q4Tensor", "Duration", "Timestamp", "Instant", "Error", "Plot",
];

/// `true` se algum argumento (em profundidade: listas, mapas, conjuntos, tuplos, `Result`,
/// enums) pode fazer a operação nativa chamar código `.az` ou mexer no escalonador: uma
/// função (closure, nativa, construtor), um módulo, um canal, um `struct` (pode ter métodos
/// `.az`), ou um objecto que não seja só dados (fila, tarefa, dataset, servidor, …).
/// Percorre cada contentor uma vez (sem ciclos).
pub fn may_call_back(args: &[Value]) -> bool {
    let mut seen: HashSet<usize> = HashSet::new();
    let mut stack: Vec<Value> = args.to_vec();
    while let Some(v) = stack.pop() {
        match v {
            Value::Closure { .. }
            | Value::Native(_)
            | Value::NativeFn(_)
            | Value::NativeClosure(_)
            | Value::EnumCtor { .. }
            | Value::Module { .. }
            | Value::Channel(_) => return true,
            Value::Object { type_name, .. } => {
                if !PURE_DATA_OBJECTS.contains(&type_name.as_str()) {
                    return true;
                }
            }
            Value::List(xs) => {
                if seen.insert(Rc::as_ptr(&xs) as *const u8 as usize) {
                    stack.extend(xs.borrow().iter().cloned());
                }
            }
            Value::Map(m) => {
                if seen.insert(Rc::as_ptr(&m) as *const u8 as usize) {
                    stack.extend(m.borrow().iter().map(|(_, v)| v.clone()));
                }
            }
            Value::Set(st) => {
                if seen.insert(Rc::as_ptr(&st) as *const u8 as usize) {
                    stack.extend(st.borrow().iter().cloned());
                }
            }
            Value::Tuple(xs) => stack.extend(xs.iter().cloned()),
            Value::Result(_, inner) => stack.push((*inner).clone()),
            // Um `struct` pode ter métodos `.az` (`impl`) que uma operação use — p.ex. uma
            // ordenação ou um `str` que chame um contrato. Por prudência, fica no token.
            Value::Struct { .. } => return true,
            Value::Enum { payload, .. } => stack.extend(payload.iter().cloned()),
            Value::KwArgs(kw) => stack.extend(kw.iter().map(|(_, v)| v.clone())),
            _ => {}
        }
    }
    false
}

/// A regra GERAL para uma operação nativa (função de módulo, builtin O(n), método de um
/// objecto de dados) sobre os dados `inputs`: se o volume (a soma de [`value_work`]) passar
/// [`HEAVY_MACS`] e nenhum valor puder chamar código `.az` ou mexer no escalonador
/// ([`may_call_back`]), `f` corre FORA do token ([`blocking`]) — as outras tarefas avançam.
/// Senão corre no token, como antes. O custo no caminho comum (dados pequenos) é somar os
/// tamanhos rasos dos argumentos; a verificação em profundidade só corre nos casos pesados,
/// onde é proporcional ao trabalho que a operação já vai fazer.
///
/// Segurança: memória — os `Rc` desta tarefa nunca são vistos por outra (cada tarefa na sua
/// thread, só cópias `OwnedValue` atravessam canais). Protocolo — o código fora do token não
/// cede ([`yield_now`] é no-op) e uma operação de escalonador dá erro explícito (`with_ctx`).
pub fn native<T>(inputs: &[&Value], f: impl FnOnce() -> T) -> T {
    let work = inputs.iter().fold(0usize, |a, v| a.saturating_add(value_work(v)));
    if work < HEAVY_MACS {
        return f();
    }
    let owned: Vec<Value> = inputs.iter().map(|v| (*v).clone()).collect();
    if may_call_back(&owned) {
        return f();
    }
    computing(f)
}

/// De quantas em quantas chamadas a [`maybe_yield`] cede o token. Contagem (não
/// tempo) → a preempção é DETERMINISTA: o mesmo programa intercala sempre igual.
pub const YIELD_EVERY: u32 = 1024;
const _: () = assert!(YIELD_EVERY.is_power_of_two());


/// Ponto de preempção barato para os *back-edges* dos laços do avaliador (`while`,
/// `loop`, `for`) e para a entrada de chamadas de função: de [`YIELD_EVERY`] em
/// [`YIELD_EVERY`] chamadas, se houver outra tarefa executável, cede-lhe o token.
/// Sem isto, `while true {}` numa tarefa pendurava todas as outras (auditoria
/// 2026-12). Custo no caminho comum: um incremento de um `Cell` thread-local.
///
/// `Err` se o escalonador abortou (deadlock, ou `main` terminou e esta tarefa foi
/// abandonada) — a tarefa deve parar (`?`). Fora do escalonador, sempre `Ok`.
#[inline]
pub fn maybe_yield() -> Result<(), String> {
    if task_ctx::with(count_tick) {
        yield_now()
    } else {
        Ok(())
    }
}

/// Conta um passo da tarefa; `true` se é altura de ceder a vez.
#[inline]
pub(crate) fn count_tick(t: &task_ctx::TaskCtx) -> bool {
    let n = t.yield_ticks.get().wrapping_add(1);
    t.yield_ticks.set(n);
    // YIELD_EVERY é potência de 2: máscara em vez de divisão no caminho quente.
    n & (YIELD_EVERY - 1) == 0
}

/// Cede o token já (ver [`maybe_yield`]). No-op fora do escalonador.
pub fn yield_now() -> Result<(), String> {
    // Fora do token ([`blocking`]) não há nada para ceder: as outras tarefas já correm.
    if outside_token() {
        return Ok(());
    }
    let ctx = current_exec().map(|x| x.ctx.clone());
    match ctx {
        None => Ok(()),
        Some(ctx) if ctx.yield_now() => Ok(()),
        Some(ctx) if ctx.stopping() => Err(match ctx.take_interrupted() {
            Some(why) => stopped_err(why),
            None => deadlock(),
        }),
        Some(ctx) if ctx.main_exited() => Err(err(Code::E0576, "task abandoned: `main` has returned")),
        Some(_) => Err(deadlock()),
    }
}

// ── conversões: a fronteira onde só passam DADOS (não Rc partilhado) ──

/// Converte um `Value` no seu equivalente transferível. Erro para tipos que não
/// podem cruzar um canal (closures, structs, objetos da stdlib, …).
pub fn to_owned(v: &Value) -> Result<OwnedValue, String> {
    to_owned_guarded(v, &mut Vec::new())
}

/// `to_owned` com deteção de CICLOS por identidade de `Rc` (mesmo guard que o
/// `display`/`==` já têm): uma lista/mapa auto-referente (`a.push(a)`) não tem cópia
/// finita, por isso NÃO pode atravessar um canal — devolve E0571 em vez de recursar
/// até ao *stack overflow* (que abortava o processo com SIGABRT, violando a
/// invariante #1 "erros nunca silenciosos, nunca pânico"). Só List/Map podem formar
/// ciclos (têm `RefCell`); tuplos são imutáveis e os restantes tipos ou são folhas
/// ou caem no `other` (E0571) antes de qualquer recursão.
fn to_owned_guarded(v: &Value, seen: &mut Vec<*const ()>) -> Result<OwnedValue, String> {
    let cyclic = || {
        format!("{}: a cyclic value cannot cross a channel \
             (channels transfer data by copy — a self-referential list/map has no finite copy)",
            Code::E0571.as_str())
    };
    Ok(match v {
        Value::Nil => OwnedValue::Nil,
        Value::Int(n) => OwnedValue::Int(*n),
        Value::Num(k, bits) => OwnedValue::Num(*k, *bits),
        Value::Decimal(d) => OwnedValue::Decimal(**d),
        Value::Float(x) => OwnedValue::Float(*x),
        Value::Bool(b) => OwnedValue::Bool(*b),
        Value::Str(s) => OwnedValue::Str((**s).clone()),
        Value::Bytes(b) => OwnedValue::Bytes(b.clone()), // sem cópia: o buffer é imutável
        Value::List(xs) => {
            let ptr = Rc::as_ptr(xs) as *const ();
            if seen.contains(&ptr) {
                return Err(cyclic());
            }
            seen.push(ptr);
            let r = xs.borrow().iter().map(|x| to_owned_guarded(x, seen)).collect::<Result<_, _>>();
            seen.pop();
            OwnedValue::List(r?)
        }
        Value::Tuple(xs) => {
            OwnedValue::Tuple(xs.iter().map(|x| to_owned_guarded(x, seen)).collect::<Result<_, _>>()?)
        }
        Value::Map(m) => {
            let ptr = Rc::as_ptr(m) as *const ();
            if seen.contains(&ptr) {
                return Err(cyclic());
            }
            seen.push(ptr);
            let r = m
                .borrow()
                .iter()
                .map(|(k, v)| Ok::<_, String>((k.clone(), to_owned_guarded(v, seen)?)))
                .collect::<Result<_, _>>();
            seen.pop();
            OwnedValue::Map(r?)
        }
        Value::Channel(c) => OwnedValue::Chan(c.clone()),
        // Uma fila atravessa por id (registo global).
        Value::Object { type_name, data } if type_name.as_str() == "Queue" => {
            match data.downcast_ref::<usize>() {
                Some(id) => OwnedValue::Handle((**type_name).clone(), *id),
                None => return Err(format!("{}: handle `{type_name}` corrompido", Code::E0571.as_str())),
            }
        }
        // Um socket atravessa como um clone do seu dono: fecha quando a última tarefa o larga.
        Value::Object { type_name, data }
            if matches!(type_name.as_str(), "TcpStream" | "TcpListener" | "UdpSocket") =>
        {
            match data.downcast_ref::<std::sync::Arc<ayize_stdlib::net::Sock>>() {
                Some(s) => OwnedValue::Sock(s.clone()),
                None => return Err(format!("{}: handle `{type_name}` corrompido", Code::E0571.as_str())),
            }
        }
        Value::Object { type_name, data } if type_name.as_str() == "Context" => {
            match data.downcast_ref::<ayize_stdlib::context::Context>() {
                Some(c) => OwnedValue::Ctx(c.clone()),
                None => return Err(format!("{}: handle `Context` corrompido", Code::E0571.as_str())),
            }
        }
        Value::Object { type_name, .. } if type_name.as_str() == "Task" => {
            return Err(err(
                Code::E0571,
                "a `Task` cannot cross a channel or a `spawn` (wait for it and pass the result: `t.wait()?`)",
            ))
        }
        other => {
            if let Some(k) = secret_key(other) {
                return Ok(OwnedValue::Key(k.clone()));
            }
            return Err(format!("{}: a value of type {} cannot cross a channel \
                 (only int/float/bool/string/bytes/nil/list/tuple/map/channel/queue/socket/context/secret key)", Code::E0571.as_str(),
                type_name(other)
            ))
        }
    })
}

fn secret_key(v: &Value) -> Option<&ayize_stdlib::secret::Key> {
    match v {
        Value::Object { data, .. } => data.downcast_ref(),
        _ => None,
    }
}

/// Reconstrói um `Value` (com `Rc` fresco) a partir do valor transferido.
pub fn from_owned(o: OwnedValue) -> Value {
    match o {
        OwnedValue::Nil => Value::Nil,
        OwnedValue::Int(n) => Value::Int(n),
        OwnedValue::Num(k, bits) => Value::Num(k, bits),
        OwnedValue::Decimal(d) => crate::decimal::value(d),
        OwnedValue::Float(x) => Value::Float(x),
        OwnedValue::Bool(b) => Value::Bool(b),
        OwnedValue::Str(s) => Value::Str(Rc::new(s)),
        OwnedValue::Bytes(b) => Value::Bytes(b),
        OwnedValue::List(xs) => {
            Value::list(xs.into_iter().map(from_owned).collect())
        }
        OwnedValue::Tuple(xs) => Value::Tuple(Rc::new(xs.into_iter().map(from_owned).collect())),
        OwnedValue::Map(m) => Value::Map(Rc::new(RefCell::new(
            m.into_iter().map(|(k, v)| (k, from_owned(v))).collect(),
        ))),
        OwnedValue::Chan(c) => Value::Channel(c),
        OwnedValue::Handle(tag, id) => Value::Object { type_name: Rc::new(tag), data: Rc::new(id) },
        OwnedValue::Sock(s) => Value::Object {
            type_name: Rc::new(s.kind().type_name().to_string()),
            data: Rc::new(s),
        },
        OwnedValue::Ctx(c) => Value::Object { type_name: Rc::new("Context".to_string()), data: Rc::new(c) },
        OwnedValue::Key(k) => crate::crypto::value(k),
    }
}

fn chan_id(v: &Value) -> Result<usize, String> {
    match v {
        Value::Channel(c) => Ok(c.id()),
        other => Err(format!("{}: expected a channel, got {}", Code::E0573.as_str(), type_name(other))),
    }
}

/// Se `v` for uma `queue` (fila M:N), devolve o seu id no registo global. As `queue`
/// partilham os operadores CSP (`<-`, `c <- v`, `close`, `for v in c`) com os canais — a
/// ÚNICA diferença é o backend de execução (cooperativo determinista para `chan`, threads
/// reais M:N para `queue`). Ver `send`/`recv`/`recv_opt`/`close` abaixo.
fn queue_id(v: &Value) -> Option<usize> {
    match v {
        Value::Object { type_name, data } if type_name.as_str() == "Queue" => {
            data.downcast_ref::<usize>().copied()
        }
        _ => None,
    }
}

// ── operações chamadas pelo avaliador ──

pub fn make_chan(cap: usize) -> Result<Value, String> {
    with_ctx(|e| Value::Channel(e.ctx.chan(cap)))
}

/// `time.after(secs)`: um canal (capacidade 1) que recebe UMA vez, daqui a `secs`, os
/// segundos que de facto passaram. É o temporizador do `select`:
/// `select { case v = <- c: … case _ = <- time.after(1.0): … }`.
pub fn time_after(after: std::time::Duration) -> Result<Value, String> {
    let (sched, ch) = with_ctx(|e| (e.ctx.sched.clone(), e.ctx.chan(1)))?;
    sched.add_timer(after, ch.clone(), crate::sched::TimerAction::Elapsed(std::time::Instant::now()))?;
    Ok(Value::Channel(ch))
}

/// `time.tick(secs)`: um canal (capacidade 1) que recebe de `every` em `every` os segundos desde a
/// criação. Pára quando o programa o fecha ou deixa de o referir.
pub fn time_tick(every: std::time::Duration) -> Result<Value, String> {
    let (sched, ch) = with_ctx(|e| (e.ctx.sched.clone(), e.ctx.chan(1)))?;
    sched.add_timer(every, ch.clone(), crate::sched::TimerAction::Tick { start: std::time::Instant::now(), every })?;
    Ok(Value::Channel(ch))
}

/// `ctx.done()`: um canal que FECHA quando o contexto termina — por `cancel()` (de qualquer
/// cópia, em qualquer tarefa) ou pelo prazo. É sempre o mesmo canal para o mesmo contexto,
/// como no Go: um `select` num ciclo não cria (nem acumula) um canal por volta.
pub fn ctx_done(c: &ayize_stdlib::context::Context) -> Result<Value, String> {
    let (sched, fresh) = with_ctx(|e| (e.ctx.sched.clone(), e.ctx.chan(0)))?;
    let mut created = false;
    let ch = c.done_slot(|| {
        created = true;
        Arc::new(fresh)
    });
    if created {
        let id = ch.id();
        if c.is_external() {
            // Um sinal ainda o pode fechar: quem espera nele não está em deadlock.
            sched.add_source((*ch).clone(), 0);
        }
        if c.is_done() {
            sched.close_from_outside(id);
        } else {
            // O cancelamento fecha o canal. `Weak`: o contexto não segura o escalonador.
            let w = Arc::downgrade(&sched);
            c.on_cancel(move || {
                if let Some(s) = w.upgrade() {
                    s.close_from_outside(id);
                }
            });
            if let Some(deadline) = c.deadline() {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                sched.add_timer(left, (*ch).clone(), crate::sched::TimerAction::Close)?;
            }
        }
    }
    Ok(Value::Channel((*ch).clone()))
}

/// `os.signal(names)`: um canal (buffer 8) que recebe o nome de cada sinal pedido que chega
/// (`"INT"`, `"TERM"`, `"HUP"`). Enquanto alguém referir o canal, esses sinais deixam de
/// terminar o processo; quando ninguém o referir, voltam a fazê-lo.
pub fn os_signal(names: &[String]) -> Result<Value, String> {
    use ayize_stdlib::signal::{self, Handled};
    let mask = signal::mask_of(names).map_err(|e| crate::codes::err(Code::E0534, format!("os.signal: {e}")))?;
    let (sched, ch) = with_ctx(|e| (e.ctx.sched.clone(), e.ctx.chan(8)))?;
    sched.add_source(ch.clone(), mask);
    let (ws, wc) = (Arc::downgrade(&sched), ch.downgrade());
    signal::subscribe(mask, move |sig| match (ws.upgrade(), wc.upgrade()) {
        (Some(s), Some(c)) if s.deliver_to(&c, signal::name(sig)) => Handled::Keep,
        _ => Handled::Gone,
    })
    .map_err(|e| crate::codes::err(Code::E0534, format!("os.signal: {e}")))?;
    Ok(Value::Channel(ch))
}

/// `context.with_signal(names)`: um contexto que se cancela no primeiro dos sinais pedidos
/// (como o `signal.NotifyContext` do Go). Depois disso, o próximo sinal volta a terminar o
/// processo — um servidor preso a drenar ainda pára com um segundo Ctrl-C.
pub fn context_with_signal(names: &[String]) -> Result<ayize_stdlib::context::Context, String> {
    use ayize_stdlib::signal::{self, Handled};
    let mask = signal::mask_of(names).map_err(|e| crate::codes::err(Code::E0534, format!("context.with_signal: {e}")))?;
    let ctx = ayize_stdlib::context::Context::background();
    ctx.mark_external();
    let c = ctx.clone();
    signal::subscribe(mask, move |_| {
        if c.is_done() {
            return Handled::Gone; // já cancelado por outra via: não consome este sinal
        }
        c.cancel();
        Handled::Done
    })
    .map_err(|e| crate::codes::err(Code::E0534, format!("context.with_signal: {e}")))?;
    Ok(ctx)
}

pub fn close(chan: &Value) -> Result<(), String> {
    if let Some(qid) = queue_id(chan) {
        crate::queue::close(qid);
        return Ok(());
    }
    let id = chan_id(chan)?;
    if with_ctx(|e| e.ctx.close(id))? {
        Ok(())
    } else {
        Err(err(Code::E0565, "close of an already-closed channel (`close` called twice)"))
    }
}

pub fn send(chan: &Value, value: &Value) -> Result<(), String> {
    // `queue` partilha o operador `c <- v` com `chan` (backend M:N em vez de cooperativo).
    if let Some(qid) = queue_id(chan) {
        let sv = crate::parallel::to_send(value)
            .map_err(|e| format!("{}: a value sent on a queue {e}", Code::E0571.as_str()))?;
        return crate::queue::push(qid, sv, 0)
            .map_err(|_| err(Code::E0572, "send on a closed queue"));
    }
    let id = chan_id(chan)?;
    let ov = to_owned(value)?;
    if with_ctx(|e| e.ctx.send(id, ov))? {
        Ok(())
    } else {
        aborted()?;
        Err(err(Code::E0572, "send on a closed channel"))
    }
}

/// Recv de uma `queue` (fila M:N) que RESPEITA o escalonador cooperativo. Dentro de
/// uma tarefa cooperativa, bloquear a thread do SO no condvar da fila SEGURANDO o
/// token deixaria um produtor `spawn` cooperativo sem NUNCA correr — um hang eterno.
/// Protocolo `Wait::External`: `try_pop` → se vazia, `begin_external_wait` LIBERTA o
/// token (a tarefa fica não-executável para o round-robin; o token passa a outra
/// tarefa, ou fica NOBODY) → `pop_blocking` bloqueia a 0% de CPU no condvar da FILA
/// (o push/close externo acorda-nos; o pop lá dentro é atómico sob o mutex da fila,
/// por isso com vários consumidores cada item sai exatamente uma vez) →
/// `end_external_wait` readquire o token. O detector de deadlock (E0576) conhece as
/// esperas externas: enquanto houver uma, nunca há shutdown. Fora do escalonador
/// (workers `parallel.*`), é o pop bloqueante clássico.
/// Devolve `None` quando a fila fecha e esvazia (fim de stream).
pub(crate) fn queue_recv(qid: usize) -> Result<Option<Value>, String> {
    use crate::queue::PopStatus;
    use crate::sched::ExternalWaitOutcome;
    let in_sched = current_exec().is_some();
    if !in_sched {
        return Ok(crate::queue::pop_blocking(qid).map(|sv| crate::parallel::from_send(&sv)));
    }
    // caminho rápido: item já disponível (ou fila fechada) — sem largar o token.
    match crate::queue::try_pop_status(qid) {
        PopStatus::Item(sv) => return Ok(Some(crate::parallel::from_send(&sv))),
        PopStatus::Closed => return Ok(None),
        PopStatus::Empty => {}
    }
    // caminho lento: liberta o token e bloqueia no condvar da fila.
    crate::trace::park(current_task_id(), "queue.recv");
    match with_ctx(|e| e.ctx.begin_external_wait())? {
        ExternalWaitOutcome::Proceed => {}
        ExternalWaitOutcome::Shutdown => return Err(deadlock()),
    }
    let ctx = with_ctx(|e| e.ctx.clone()).ok().filter(|c| c.can_be_stopped());
    let popped = match &ctx {
        None => crate::queue::pop_blocking(qid),
        Some(c) => crate::queue::pop_until(qid, Some(&|| c.stopping())),
    };
    match with_ctx(|e| e.ctx.end_external_wait())? {
        ExternalWaitOutcome::Proceed => {
            // Um item já retirado não se perde: entrega-se, e a paragem fica para a operação seguinte.
            if let (None, Some(why)) = (&popped, ctx.and_then(|c| c.stop_point())) {
                return Err(stopped_err(why));
            }
            Ok(popped.map(|sv| crate::parallel::from_send(&sv)))
        }
        // Inalcançável na prática (com uma External viva o escalonador nunca faz
        // shutdown), mas defensivo: se o escalonador abortou, a tarefa aborta também.
        ExternalWaitOutcome::Shutdown => Err(deadlock()),
    }
}

pub fn recv(chan: &Value) -> Result<Value, String> {
    // `<- q`: recv cooperativo; fila fechada e vazia → `nil` (igual a um canal fechado).
    if let Some(qid) = queue_id(chan) {
        return Ok(queue_recv(qid)?.unwrap_or(Value::Nil));
    }
    let id = chan_id(chan)?;
    match with_ctx(|e| e.ctx.recv(id))? {
        Some(o) => Ok(from_owned(o)),
        // canal fechado → `nil`, salvo se a operação falhou por outra razão.
        None => aborted().map(|()| Value::Nil),
    }
}

/// Como `recv`, mas distingue "canal/fila fechada" (`None`) de "recebeu um valor" (mesmo
/// que esse valor seja `nil`). Usado por `for v in canal` (stream até fechar).
pub fn recv_opt(chan: &Value) -> Result<Option<Value>, String> {
    if let Some(qid) = queue_id(chan) {
        return queue_recv(qid);
    }
    let id = chan_id(chan)?;
    match with_ctx(|e| e.ctx.recv(id))? {
        Some(o) => Ok(Some(from_owned(o))),
        None => aborted().map(|()| None),
    }
}

/// Porque é que uma operação de canal falhou sem o canal estar fechado: a tarefa foi mandada parar,
/// ou o escalonador abortou. `Ok` se não foi nenhuma das duas.
fn aborted() -> Result<(), String> {
    let (stop, shutdown) = with_ctx(|e| (e.ctx.take_interrupted(), e.ctx.is_shutdown()))?;
    match stop {
        Some(why) => Err(stopped_err(why)),
        None if shutdown => Err(deadlock()),
        None => Ok(()),
    }
}

/// O erro que uma tarefa mandada parar recebe no ponto de troca seguinte.
fn stopped_err(why: Stop) -> String {
    match why {
        Stop::Cancelled => err(Code::E0586, "task cancelled"),
        Stop::Deadline => err(Code::E0587, "deadline exceeded"),
    }
}

/// `msg` é o erro que a própria tarefa recebeu por a mandarem parar? Isso não é uma falha.
///
/// O código sozinho não chega: uma tarefa que ninguém mandou parar pode devolver o `Err` de um
/// `task.scope` seu cujo prazo passou, e esse é um erro como outro. E só conta a causa: o que um
/// `defer` acrescentou não desculpa o erro que o precedeu.
fn is_stop(ctx: &Ctx, msg: &str) -> bool {
    let cause = msg.split(crate::eval::DEFER_FAILED).next().unwrap_or(msg);
    [Code::E0586, Code::E0587].iter().any(|c| cause.contains(c.as_str())) && ctx.was_stopped()
}

/// Ver [`defer_guard`].
pub(crate) struct Deferring(Ctx);

impl Drop for Deferring {
    fn drop(&mut self) {
        self.0.deferring(false);
    }
}

/// Enquanto existe, a tarefa está a correr `defer`s (ver `sched::StopRequest`). `None` se ninguém a
/// pode mandar parar.
pub(crate) fn defer_guard() -> Option<Deferring> {
    let ctx = current_exec().map(|x| x.ctx.clone()).filter(|c| c.can_be_stopped())?;
    ctx.deferring(true);
    Some(Deferring(ctx))
}

fn deadlock() -> String {
    err(
        Code::E0576,
        "deadlock — every task is blocked on channels (no send can make progress; \
         tasks waiting on external queues are not counted as deadlocked)",
    )
}

/// Uma operação de `select` já avaliada (canal + valor de envio, se for um send).
pub struct SelCaseInput {
    pub is_send: bool,
    pub chan: Value,
    pub value: Option<Value>,
}

/// Executa um `select`. Devolve `(escolha, ligação)`: escolha `None` → correr o
/// `default`; `Some(i)` → correr o caso `i`, com `ligação` = o valor recebido (recv)
/// ou `None` (send).
pub fn select(
    cases: &[SelCaseInput],
    has_default: bool,
) -> Result<(Option<usize>, Option<Value>), String> {
    let mut ops = Vec::with_capacity(cases.len());
    for c in cases {
        let id = chan_id(&c.chan)?;
        if c.is_send {
            let v = c.value.as_ref().ok_or_else(|| err(Code::E0578, "select send case without a value"))?;
            ops.push(SelOp::Send(id, to_owned(v)?));
        } else {
            ops.push(SelOp::Recv(id));
        }
    }
    match with_ctx(|e| e.ctx.select(ops, has_default))? {
        SelResult::Default => Ok((None, None)),
        SelResult::Recv(i, Some(ov)) => Ok((Some(i), Some(from_owned(ov)))),
        SelResult::Recv(i, None) => Ok((Some(i), Some(Value::Nil))),
        SelResult::Sent(i) => Ok((Some(i), None)),
        SelResult::SendClosed(_) => Err(err(Code::E0572, "send on a closed channel")),
        SelResult::Aborted => Err(aborted().err().unwrap_or_else(deadlock)),
    }
}

/// O fim de uma tarefa `spawn` com handle, partilhado entre ela e o handle.
struct TaskEnd {
    name: String,
    sched: Arc<Scheduler>,
    /// Canal que a tarefa fecha ao acabar. Esperar por ela é recebê-lo: a espera passa a ser
    /// um ponto de troca como outro qualquer, com o mesmo determinismo e detecção de deadlock.
    ended: crate::sched::ChanRef,
    /// `None` enquanto a tarefa corre (ou se ela entrou em pânico).
    result: std::sync::Mutex<Option<TaskResult>>,
    /// Alguém já recebeu o resultado: um `wait`, ou o `task.scope` da tarefa.
    observed: std::sync::atomic::AtomicBool,
    /// O id da tarefa, conhecido logo depois de a criar.
    task: std::sync::OnceLock<usize>,
    /// O `task.scope` a que pertence.
    scope: Option<Arc<ScopeShared>>,
    /// O teste que a criou: é ele que falha com ela, seja quem for a largar o último handle.
    case: Option<Arc<crate::testrun::TestCase>>,
}

/// O que uma tarefa deixou: o `Ok(v)` ou o `Err(e)` que o `wait` devolve.
#[derive(Clone)]
struct TaskResult {
    ok: bool,
    value: OwnedValue,
    /// Falhou porque a mandaram parar.
    stopped: bool,
}

impl TaskResult {
    /// A tarefa falhou por si, e não por a mandarem parar.
    fn failed(&self) -> bool {
        !self.ok && !self.stopped
    }
}

impl TaskEnd {
    fn new(ctx: &Ctx, name: &str, scope: Option<Arc<ScopeShared>>) -> Arc<TaskEnd> {
        Arc::new(TaskEnd {
            name: name.to_string(),
            sched: ctx.sched.clone(),
            ended: ctx.chan(1),
            result: Default::default(),
            observed: Default::default(),
            task: Default::default(),
            scope,
            case: crate::testrun::current_case(),
        })
    }

    fn observe(&self) {
        self.observed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn panicked(&self) -> String {
        format!("spawned `{}` panicked", self.name)
    }

    fn result(&self) -> std::sync::MutexGuard<'_, Option<TaskResult>> {
        self.result.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Um erro que ninguém recebeu com `wait` aparece quando o último dos dois (a tarefa e o handle)
/// desaparece: guardar o handle não pode calar a falha que o `spawn` sem handle mostraria.
impl Drop for TaskEnd {
    fn drop(&mut self) {
        if *self.observed.get_mut() {
            return;
        }
        let failed = self.result.get_mut().unwrap_or_else(|p| p.into_inner()).take().filter(TaskResult::failed);
        if let Some(r) = failed {
            // A `main` já terminou: o programa está a sair (ver `run_task`).
            if !self.sched.main_exited() {
                let msg = crate::value::display(&from_owned(r.value));
                task_failed(&self.sched, self.case.as_ref(), &self.name, &msg);
            }
        }
    }
}

/// Fecha o canal de fim mesmo que a tarefa entre em pânico: quem espera não pode ficar preso.
struct EndGuard {
    ctx: Ctx,
    end: Arc<TaskEnd>,
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        if let Some(scope) = &self.end.scope {
            // Uma tarefa que entrou em pânico não deixou resultado: também é uma falha.
            let error = match &*self.end.result() {
                Some(r) if !r.failed() => None,
                Some(r) => Some(r.value.clone()),
                None if self.ctx.is_shutdown() => None,
                None => Some(OwnedValue::Str(self.end.panicked())),
            };
            self.ctx.sched.scope_leave(scope.id, self.ctx.id);
            if let Some(e) = error {
                scope.child_failed(&self.ctx.sched, e);
            }
        }
        self.ctx.close(self.end.ended.id());
    }
}

/// O handle de `let t = spawn f(x)` (AEP-0030 F1).
pub(crate) struct SpawnTask(Arc<TaskEnd>);

impl SpawnTask {
    pub(crate) fn method(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        if matches!(method, "wait" | "done" | "cancel") && !args.is_empty() {
            return Err(err(Code::E0581, format!("Task.{method} takes no arguments, got {}", args.len())));
        }
        match method {
            "wait" => self.wait(),
            "done" => Ok(Value::Bool(with_ctx(|e| e.ctx.is_closed(self.0.ended.id()))?)),
            // Só pede: a tarefa pára no ponto de troca seguinte. Se já acabou, não faz nada.
            "cancel" => {
                if let Some(id) = self.0.task.get() {
                    self.0.sched.cancel_task(*id);
                }
                Ok(Value::Nil)
            }
            other => Err(err(Code::E0542, format!("Task has no method `{other}` (try wait/done/cancel)"))),
        }
    }

    /// Espera pela tarefa e devolve `Ok(valor)` ou `Err(erro)`. Pode repetir-se: o resultado fica.
    fn wait(&self) -> Result<Value, String> {
        match with_ctx(|e| e.ctx.wait_end(self.0.ended.id(), false))? {
            EndWait::Ended => {}
            EndWait::Stopped(why) => return Err(stopped_err(why)),
            EndWait::Shutdown => return Err(deadlock()),
        }
        self.0.observe();
        let r = self.0.result().clone();
        Ok(match r {
            Some(r) => Value::Result(r.ok, Rc::new(from_owned(r.value))),
            // O pânico já foi impresso e contado (`FinishGuard`).
            None => Value::Result(false, Rc::new(Value::Str(Rc::new(self.0.panicked())))),
        })
    }
}

/// A função que uma tarefa nova vai correr: uma de topo do programa ou de um módulo `.az`.
///
/// Só isto atravessa para a tarefa, e não a closure (é um `Rc`): a tarefa refaz os envs a partir
/// dos programas já lidos e procura nela o mesmo nome no mesmo módulo.
pub(crate) struct Target {
    name: String,
    module: Option<ModuleId>,
}

/// A etiqueta de um módulo (ver `typing::module_label`) e o ficheiro dele.
struct ModuleId {
    name: String,
    file: PathBuf,
}

impl ModuleId {
    fn of(lz: &crate::env::LazyGlobal) -> Option<ModuleId> {
        Some(ModuleId { name: lz.module.clone()?, file: lz.file.clone()? })
    }
}

impl Target {
    /// O `f` de `spawn f(..)`, escrito numa função cujo escopo é `scope`: uma função de topo do ficheiro
    /// onde o `spawn` está.
    ///
    /// Resolve o nome AGORA, em quem chama: `spawn engano(c)` falha de imediato e com a causa certa, em
    /// vez de a tarefa não correr e quem espera no canal acabar num deadlock que escondia o nome errado.
    pub(crate) fn named(name: &str, scope: &Env) -> Result<Target, String> {
        let unknown =
            || format!("{}: unknown function `{name}` in spawn (spawn needs a top-level function)", Code::E0575.as_str());
        if let Some(lz) = crate::env::lazy_of(&crate::env::root(scope)) {
            if let Some(module) = ModuleId::of(&lz) {
                let known = lz.prog.functions.iter().any(|f| f.name == name);
                return known.then(|| Target { name: name.to_string(), module: Some(module) }).ok_or_else(unknown);
            }
        }
        let known = with_ctx(|e| e.program.functions.iter().any(|f| f.name == name))?;
        known.then(|| Target { name: name.to_string(), module: None }).ok_or_else(unknown)
    }

    /// A função `f`, se for de topo. Uma closure ou uma função nativa dá `None`.
    pub(crate) fn of(f: &Value) -> Option<Target> {
        let Value::Closure(c) = f else { return None };
        if is_top_level_fn(&c.name, &c.body) {
            return Some(Target { name: c.name.to_string(), module: None });
        }
        let lz = crate::env::lazy_of(&c.env)?;
        // Compara o corpo: uma closure criada no módulo pode ter o nome de uma função dele.
        let top = lz.prog.functions.iter().rfind(|f| f.name == *c.name).is_some_and(|f| Arc::ptr_eq(&f.body, &c.body));
        let module = ModuleId::of(&lz).filter(|_| top)?;
        Some(Target { name: c.name.to_string(), module: Some(module) })
    }

    /// Como aparece nas mensagens e no `trace`: `f`, ou `m.f`.
    fn label(&self) -> String {
        match &self.module {
            Some(m) => format!("{}.{}", crate::typing::shown(&m.name), self.name),
            None => self.name.clone(),
        }
    }

    /// A função, no env `env` que a tarefa construiu para o programa.
    fn find(&self, env: &Env) -> Option<Value> {
        let Some(m) = &self.module else { return crate::lookup(env, &self.name) };
        let mut found = None;
        walk_envs(env, |e| {
            let here = crate::env::lazy_of(e).is_some_and(|lz| {
                lz.module.as_deref() == Some(m.name.as_str()) && lz.file.as_deref() == Some(m.file.as_path())
            });
            if here {
                found = Some(e.clone());
            }
        });
        crate::lookup(&found?, &self.name)
    }
}

/// `spawn f(args)` como instrução: ninguém fica com o handle.
pub(crate) fn spawn(f: Target, args: &[Value]) -> Result<(), String> {
    launch(f, args, None)
}

/// `spawn f(args)` como expressão: devolve a `Task`.
pub(crate) fn spawn_task(f: Target, args: &[Value]) -> Result<Value, String> {
    spawn_in(f, args, None).map(task_value)
}

fn spawn_in(f: Target, args: &[Value], scope: Option<Arc<ScopeShared>>) -> Result<Arc<TaskEnd>, String> {
    let end = with_ctx(|e| TaskEnd::new(&e.ctx, &f.label(), scope))?;
    launch(f, args, Some(end.clone()))?;
    Ok(end)
}

fn task_value(end: Arc<TaskEnd>) -> Value {
    Value::Object { type_name: Rc::new("Task".to_string()), data: Rc::new(SpawnTask(end)) }
}

// ── task.scope (AEP-0030 F3) ──

/// O que um `task.scope` partilha com as suas filhas.
struct ScopeShared {
    id: u64,
    /// O erro da primeira filha que falhou.
    error: std::sync::Mutex<Option<OwnedValue>>,
}

impl ScopeShared {
    /// Uma filha falhou: se for a primeira, guarda o erro e manda parar o resto.
    fn child_failed(&self, sched: &Scheduler, error: OwnedValue) {
        if sched.scope_stop(self.id, Stop::Cancelled) {
            *self.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(error);
        }
    }
}

/// O `s` de `task.scope(fn(s) {..})`.
pub(crate) struct ScopeHandle {
    shared: Arc<ScopeShared>,
    children: RefCell<Vec<Arc<TaskEnd>>>,
}

impl ScopeHandle {
    pub(crate) fn method(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        if method != "spawn" {
            return Err(err(Code::E0542, format!("Scope has no method `{method}` (try spawn)")));
        }
        let target = match args.first() {
            Some(f @ (Value::Closure(_) | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_))) => {
                Target::of(f).ok_or_else(|| err(Code::E0575, "s.spawn: the task must be a top-level function of a `.az` file (like `spawn`), with its arguments after it: `s.spawn(f, x)`"))?
            }
            _ => return Err(err(Code::E0533, "s.spawn expects a function and its arguments, e.g. `s.spawn(f, x)` (not a call: `s.spawn(f(x))` runs `f` first)")),
        };
        with_ctx(|e| e.ctx.sched.scope_state(self.shared.id))?.map_err(|why| match why {
            Some(why) => stopped_err(why),
            None => err(Code::E0575, "s.spawn: this `task.scope` has already ended"),
        })?;
        let end = spawn_in(target, &args[1..], Some(self.shared.clone()))?;
        let mut children = self.children.borrow_mut();
        // As que já acabaram saem da lista: um scope longo não cresce com as tarefas que já criou.
        if children.len() >= 64 && children.len().is_power_of_two() {
            children.retain(|c| {
                let running = c.result().is_none();
                if !running {
                    c.observe();
                }
                running
            });
        }
        children.push(end.clone());
        Ok(task_value(end))
    }
}

/// `task.scope(f, timeout: secs?)`: corre `f(s)` e só volta quando todas as tarefas de `s.spawn`
/// acabaram. O primeiro erro de uma filha, ou o prazo, manda parar o corpo e as outras.
///
/// Devolve `Ok(valor)`/`Err(erro)`. Um erro de execução do próprio corpo sobe como erro, com o seu
/// traceback, depois de as filhas acabarem.
pub(crate) fn task_scope(f: Value, timeout: Option<std::time::Duration>) -> Result<Value, String> {
    let ctx = with_ctx(|e| e.ctx.clone())?;
    let id = ctx.sched.scope_open(ctx.id, timeout)?;
    /// Fecha o scope também se o corpo entrar em pânico.
    struct Close(Ctx, u64);
    impl Drop for Close {
        fn drop(&mut self) {
            self.0.sched.scope_close(self.1);
        }
    }
    let _close = Close(ctx.clone(), id);
    let shared = Arc::new(ScopeShared { id, error: Default::default() });
    let handle = Rc::new(ScopeHandle { shared: shared.clone(), children: RefCell::default() });
    let s = Value::Object { type_name: Rc::new("Scope".to_string()), data: handle.clone() };
    let body = crate::eval::call(f, vec![s]);

    // O corpo falhou por si: as filhas param, e o erro é o dele.
    let body_failed = matches!(&body, Err(_) | Ok(Value::Result(false, _)));
    let body_first = body_failed && ctx.sched.scope_stop(id, Stop::Cancelled);
    let mut shield = body_failed;
    for child in handle.children.take() {
        loop {
            match ctx.wait_end(child.ended.id(), shield) {
                EndWait::Ended => break,
                // Uma filha falhou, o prazo passou, ou quem nos contém mandou parar: pára as filhas
                // (se ainda não) e espera por elas sem voltar a ser interrompido.
                EndWait::Stopped(why) => {
                    ctx.sched.scope_stop(id, why);
                    shield = true;
                }
                EndWait::Shutdown => return Err(deadlock()),
            }
        }
        child.observe();
    }
    let stopped = ctx.sched.scope_close(id);
    // Um pedido que não era para este scope continua a subir.
    if let Some(why) = ctx.stop_point() {
        return Err(stopped_err(why));
    }
    let failure = |v| Ok(Value::Result(false, Rc::new(v)));
    if let Some(e) = shared.error.lock().unwrap_or_else(|p| p.into_inner()).take() {
        return failure(from_owned(e));
    }
    if stopped == Some(Stop::Deadline) && !body_first {
        return failure(Value::Str(Rc::new(stopped_err(Stop::Deadline))));
    }
    match body {
        Ok(r @ Value::Result(..)) => Ok(r),
        Ok(v) => Ok(Value::Result(true, Rc::new(v))),
        Err(e) => Err(e.into_native()),
    }
}

/// `task.guard(f)` (AEP-0042): corre `f()` nesta tarefa. Um erro de execução dá `Err(mensagem)`, com o
/// texto que o `wait` dá, e a tarefa continua. O que `f` já tinha alterado fica alterado.
///
/// Um pânico do Rust não é um `Err` e não passa por aqui: segue até à fronteira da tarefa.
pub(crate) fn task_guard(f: Value) -> Result<Value, String> {
    let e = match crate::eval::call(f, Vec::new()) {
        Ok(r @ Value::Result(..)) => return Ok(r),
        Ok(v) => return Ok(Value::Result(true, Rc::new(v))),
        // Um `?` fora de uma função: a chamada já o devolve como valor, mas se aqui chegar é um `Err`.
        Err(crate::eval::Control::Propagate(v)) => return Ok(Value::Result(false, Rc::new(v))),
        Err(e) => e,
    };
    // Esta tarefa foi mandada parar, ou o programa está em deadlock. Conter a paragem tornava o `cancel`
    // ineficaz. Só o escalonador lança estes códigos: o resultado de OUTRA tarefa parada é um valor.
    if matches!(Code::from_code(e.code()), Some(Code::E0586 | Code::E0587 | Code::E0576)) {
        return Err(e.into_native());
    }
    let msg = e.into_message();
    if crate::trace::on() {
        crate::trace::contained(scheduled_task(), &msg);
    }
    Ok(Value::Result(false, Rc::new(Value::Str(Rc::new(msg)))))
}

/// `time.sleep`: larga o token enquanto dorme, e acorda se a tarefa for mandada parar.
pub fn sleep(d: std::time::Duration) -> Result<(), String> {
    let ctx = if outside_token() { None } else { current_exec().map(|e| e.ctx.clone()) };
    let Some(ctx) = ctx else {
        std::thread::sleep(d);
        return Ok(());
    };
    // Um século chega: `Instant + d` rebenta com durações absurdas.
    let d = d.min(std::time::Duration::from_secs(100 * 365 * 86_400));
    blocking(|| ctx.sleep(d));
    ctx.stop_point().map_or(Ok(()), |why| Err(stopped_err(why)))
}

/// Corre `target` numa nova tarefa cooperativa, que reconstrói o seu próprio
/// environment a partir do `Program` partilhado.
fn launch(target: Target, args: &[Value], end: Option<Arc<TaskEnd>>) -> Result<(), String> {
    let owned: Vec<OwnedValue> = args.iter().map(to_owned).collect::<Result<_, _>>()?;
    let name = target.label();
    let label = name.clone();
    let handle = end.clone();
    with_ctx(|e| {
        let program = e.program.clone();
        let base = e.base.clone();
        let inherited = InheritedTest::of(e);
        let modules = e.modules.clone();
        let child = Scheduler::spawn(&e.ctx.sched, move |child| {
            let sched = child.sched.clone();
            let end = end.map(|end| EndGuard { ctx: child.clone(), end });
            set_exec(ExecCtx { ctx: child, program: program.clone(), base: base.clone(), test: inherited.session.clone(), modules });
            let _case = inherited.install();
            // Mandada parar antes de começar (o scope já falhou): não chega a correr.
            if let Some(g) = &end {
                if let Some(why) = g.ctx.stop_point() {
                    *g.end.result() = Some(TaskResult { ok: false, value: OwnedValue::Str(stopped_err(why)), stopped: true });
                    clear_exec();
                    return;
                }
            }
            // Erro numa goroutine não derruba o processo, mas tem de ser VISÍVEL
            // (nunca mascarado por um deadlock a jusante — pilar).
            let env = build_env(&program, base.as_deref(), crate::env::Origin::Task);
            if let Ok(env) = &env {
                run_task(&sched, target.find(env), &name, owned, end.as_ref());
                teardown_env(env, &program);
            }
            if let Err(e) = env {
                task_failed(&sched, None, &name, &format!("could not build env: {e}"));
            }
            clear_exec();
        })?;
        crate::trace::spawned(e.ctx.id, child, &label);
        if let Some(case) = crate::testrun::current_case() {
            case.adopt(child, &label);
        }
        if let Some(h) = handle {
            let _ = h.task.set(child);
            e.ctx.sched.adopt(child, h.scope.as_ref().map(|s| s.id));
        }
        e.ctx.sched.publish(child);
        Ok(())
    })?
}

/// O id da tarefa que corre nesta thread (0 = `main`, e fora do escalonador).
pub fn current_task_id() -> usize {
    current_exec().map(|x| x.ctx.id).unwrap_or(0)
}

/// O id da tarefa que corre nesta thread; `None` fora do escalonador (REPL, `parallel.*`).
pub(crate) fn scheduled_task() -> Option<usize> {
    current_exec().map(|x| x.ctx.id)
}

/// `true` se o código corre DENTRO do escalonador (com o token): é aí que [`spawn_native`] pode
/// criar tarefas. Fora dele (REPL, workers `parallel.*`, dentro de [`blocking`]) é `false`.
pub fn in_scheduler() -> bool {
    !outside_token() && current_exec().is_some()
}

/// `true` se esta é uma função de TOPO do programa em execução — a única coisa que uma tarefa nova
/// consegue resolver (constrói o seu próprio env a partir do programa, e procura-a pelo nome).
///
/// Compara também o corpo: a função de um módulo pode ter o mesmo nome que uma do programa, e a tarefa
/// correria a outra.
pub(crate) fn is_top_level_fn(name: &str, body: &Arc<ayize_parser::ast::Block>) -> bool {
    current_exec().is_some_and(|x| {
        x.program.functions.iter().rfind(|f| f.name == name).is_some_and(|f| Arc::ptr_eq(&f.body, body))
    })
}

/// `true` quando a `main` já terminou: o processo está a sair e as tarefas que restam são
/// abandonadas (como goroutines) — um erro que venha daí não é para mostrar.
pub fn main_exited() -> bool {
    current_exec().is_some_and(|x| x.ctx.main_exited())
}

/// O `spawn` para código NATIVO que chama de volta uma função `.az`: corre `body` numa tarefa
/// nova do escalonador, com o env do programa construído nessa tarefa e a função de topo
/// `fn_name` resolvida nele (é o `Value` que `body` recebe).
///
/// PORQUÊ: o `http.serve` precisa de uma tarefa por ligação, e o handler é uma closure `Rc` que
/// não atravessa threads. Como o `spawn` normal, o que atravessa é o NOME; a tarefa refaz o env.
/// `body` gere os seus próprios erros (uma ligação que falha não é uma tarefa falhada).
/// Se o SO recusar a thread, `body` é largado sem correr e o erro (E0575) volta a quem chama.
pub fn spawn_native<F>(fn_name: &str, body: F) -> Result<(), String>
where
    F: FnOnce(Value) + Send + 'static,
{
    let name = fn_name.to_string();
    let known = with_ctx(|e| e.program.functions.iter().any(|f| f.name == name))?;
    if !known {
        return Err(format!("{}: unknown top-level function `{name}`", Code::E0575.as_str()));
    }
    let n = name.clone();
    spawn_native_env(fn_name, move |env| match crate::lookup(env, &n) {
        Some(f) => body(f),
        None => {
            let _ = with_ctx(|e| task_failed(&e.ctx.sched, None, &n, "function not found at run"));
        }
    })
}

/// O [`spawn_native`] para quem resolve sozinho o que precisa no env da tarefa (o
/// `http.serve` de um router, que procura várias funções). `label` é o nome no trace.
pub fn spawn_native_env<F>(label: &str, body: F) -> Result<(), String>
where
    F: FnOnce(&Env) + Send + 'static,
{
    let label_s = label.to_string();
    with_ctx(|e| {
        let program = e.program.clone();
        let base = e.base.clone();
        let inherited = InheritedTest::of(e);
        let modules = e.modules.clone();
        let child = Scheduler::spawn(&e.ctx.sched, move |child| {
            let sched = child.sched.clone();
            set_exec(ExecCtx { ctx: child, program: program.clone(), base: base.clone(), test: inherited.session.clone(), modules });
            let _case = inherited.install();
            match build_env(&program, base.as_deref(), crate::env::Origin::Task) {
                Ok(env) => {
                    body(&env);
                    teardown_env(&env, &program);
                }
                Err(e) => {
                    task_failed(&sched, None, &label_s, &format!("could not build env: {e}"));
                }
            }
            clear_exec();
        })?;
        crate::trace::spawned(e.ctx.id, child, label);
        if let Some(case) = crate::testrun::current_case() {
            case.adopt(child, label);
        }
        e.ctx.sched.publish(child);
        Ok(())
    })?
}

/// Parte os ciclos `Rc` do env de uma tarefa que terminou. As funções de topo são
/// closures que capturam o env global onde estão definidas (env → closure → env):
/// sem isto, CADA `spawn` vazava o env inteiro do programa (60k `spawn` sequenciais
/// = centenas de MB, proporcional ao nº de funções — auditoria 2026-12). O mesmo
/// ciclo existe no env PRÓPRIO de cada módulo `.az` importado (as suas funções
/// capturam-no): esses envs são os que o importador segura (`Scope::keep_module`), e são
/// esvaziados também ([`Scope::clear`](crate::env::Scope::clear)), recursivamente
/// (imports de imports), cada um uma só vez. No fim recolhe os ciclos LOCAIS que a tarefa
/// deixou (`let f = fn…`), que o colector só veria no limiar seguinte.
///
/// Seguro: a tarefa terminou e os valores que dela saíram foram por canal como
/// cópias (`OwnedValue`) — nada fora dela partilha estes `Rc`.
fn teardown_env(env: &Env, _program: &Program) {
    // Retira os valores com o borrow curto; larga-os fora dele.
    walk_envs(env, |e| {
        let gone = {
            let mut scope = e.borrow_mut();
            (scope.take_modules(), scope.clear())
        };
        drop(gone);
    });
    // Só agora: o que os globais seguravam também já pode ser lixo.
    crate::gc::collect_at_task_end();
}

/// Visita uma só vez o env `env` e os dos módulos `.az` que se alcançam a partir dele.
fn walk_envs(env: &Env, mut visit: impl FnMut(&Env)) {
    let mut seen: Vec<*const std::cell::RefCell<crate::env::Scope>> = Vec::new();
    let mut work: Vec<Env> = vec![env.clone()];
    while let Some(e) = work.pop() {
        let p = Rc::as_ptr(&e);
        if seen.contains(&p) {
            continue;
        }
        seen.push(p);
        work.extend(e.borrow().modules());
        visit(&e);
    }
}

/// Corre a função `f` (`name` nas mensagens) de uma tarefa `spawn` e reporta (sem engolir) a falha: a quem tem o
/// handle, se houver (`end`), ou em stderr.
fn run_task(sched: &Scheduler, f: Option<Value>, name: &str, owned: Vec<OwnedValue>, end: Option<&EndGuard>) {
    let Some(f) = f else {
        task_failed(sched, None, name, "function not found at run");
        return;
    };
    let vals: Vec<Value> = owned.into_iter().map(from_owned).collect();
    let expects = crate::testrun::expect_mark();
    let r = crate::call(f, vals);
    if let (Err(msg), true) = (crate::testrun::compared_since(expects), r.is_ok() && crate::testrun::current_case().is_some()) {
        task_failed(sched, None, name, &msg);
    }
    // `main` já terminou: o processo está a sair e esta tarefa foi abandonada (como
    // uma goroutine no Go) — o erro de "abortada" que a fez parar não é uma falha,
    // nem deve sujar o stderr.
    if sched.main_exited() {
        return;
    }
    if let Some(end) = end {
        let (ok, value) = match r {
            Ok(Value::Result(ok, inner)) => (ok, to_owned(&inner)),
            Ok(v) => (true, to_owned(&v)),
            // Um deadlock derruba o programa inteiro, e é a `main` que o reporta.
            Err(e) => match e.into_message() {
                msg if msg.contains(Code::E0576.as_str()) => return,
                msg => (false, Ok(OwnedValue::Str(msg))),
            },
        };
        // O resultado atravessa por cópia, como uma mensagem; se não puder, é esse o erro.
        let (ok, value) = value.map_or_else(|e| (false, OwnedValue::Str(e)), |v| (ok, v));
        let stopped = !ok && matches!(&value, OwnedValue::Str(m) if is_stop(&end.ctx, m));
        if !ok {
            crate::trace::failed(current_task_id(), &crate::value::display(&from_owned(value.clone())));
        }
        *end.end.result() = Some(TaskResult { ok, value, stopped });
        return;
    }
    match r {
        // Erro de controlo directo.
        Err(e) => {
            let msg = e.into_message();
            crate::trace::failed(current_task_id(), &msg);
            // Um deadlock (E0576) também derruba a `main`, que o reporta — não é
            // contado duas vezes. Tudo o resto é uma falha da tarefa.
            if msg.contains(Code::E0576.as_str()) {
                eprintln!("error in spawned `{name}`: {msg}");
            } else {
                task_failed(sched, None, name, &msg);
            }
        }
        // Um `?` que se propagou até ao topo da tarefa volta como `Result(false, e)`;
        // não-tratado é também um erro a mostrar (não pode cair em silêncio).
        Ok(Value::Result(false, inner)) => {
            let msg = format!("uncaught Err({})", crate::value::display(&inner));
            crate::trace::failed(current_task_id(), &msg);
            task_failed(sched, None, name, &msg);
        }
        Ok(_) => {}
    }
}

// ── arranque ──

/// Mensagem de saída quando `main` terminou bem mas `n` tarefas `spawn` falharam.
pub(crate) fn failed_tasks_msg(n: usize) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} spawned task{s} failed (see the error{s} above)")
}

/// O programa da tarefa que corre nesta thread e o directório base dos seus imports. `None`
/// fora do escalonador (REPL, workers do `parallel.map`).
pub(crate) fn current_program() -> Option<(Arc<Program>, Option<PathBuf>)> {
    current_exec().map(|x| (x.program.clone(), x.base.clone()))
}

/// Um interpretador ISOLADO numa thread fora do escalonador: o env completo do programa,
/// construído uma vez. É o que cada worker do reactor do `http.serve` usa (LE-019, AEP-0040).
/// Não tem token: canais e `spawn` dão E0570 nesse env, como nos workers do `parallel.map`.
/// Quem o cria desmonta-o com [`teardown_isolated`].
pub(crate) fn isolated_env(program: &Arc<Program>, base: Option<&Path>) -> Result<Env, String> {
    build_env(program, base, crate::env::Origin::Task)
}

/// Parte os ciclos `Rc` de um env criado com [`isolated_env`] (ver [`teardown_env`]).
pub(crate) fn teardown_isolated(env: &Env, program: &Program) {
    teardown_env(env, program)
}

fn build_env(program: &Arc<Program>, base: Option<&Path>, origin: crate::env::Origin) -> Result<Env, String> {
    let g = crate::env::global_lazy(program.clone(), origin);
    let mut visited = Vec::new();
    crate::define_program_into(program, &g, base, &mut visited)?;
    Ok(g)
}

/// A tarefa `name` falhou. Num teste, a falha é dele (`case`, ou o da tarefa corrente); fora de um
/// teste, mostra-se já e conta para o código de saída.
fn task_failed(sched: &Scheduler, case: Option<&Arc<crate::testrun::TestCase>>, name: &str, msg: &str) {
    if case.cloned().or_else(crate::testrun::current_case).is_some_and(|c| c.task_failed(name, msg)) {
        return;
    }
    eprintln!("error in spawned `{name}`: {msg}");
    sched.record_failure();
}

/// O que uma tarefa `spawn` herda de `ayize test`: a sessão, o caminho dos `describe` activos de
/// quem a cria (um `it` na tarefa nova fica sob o mesmo `describe`) e o teste a que pertence.
struct InheritedTest {
    session: Option<Arc<ayize_stdlib::testkit::TestSession>>,
    path: Vec<String>,
    tags: Vec<String>,
    case: Option<Arc<crate::testrun::TestCase>>,
}

impl InheritedTest {
    fn of(e: &ExecCtx) -> InheritedTest {
        match &e.test {
            Some(s) => InheritedTest {
                session: Some(s.clone()),
                path: task_ctx::with(|t| t.test_path.borrow().clone()),
                tags: task_ctx::with(|t| t.test_tags.borrow().clone()),
                case: crate::testrun::current_case(),
            },
            None => InheritedTest { session: None, path: Vec::new(), tags: Vec::new(), case: None },
        }
    }

    /// Na tarefa nova, depois do `set_exec`. O que devolve vive até ao fim dela.
    fn install(self) -> crate::testrun::PanicWatch {
        task_ctx::with(|t| {
            *t.test_path.borrow_mut() = self.path;
            *t.test_tags.borrow_mut() = self.tags;
            *t.test_case.borrow_mut() = self.case.clone();
        });
        crate::testrun::PanicWatch(self.case)
    }
}

/// Como ficaram as tarefas que um teste deixou (ver [`drain_tasks`]).
pub(crate) enum Drained {
    Done,
    Blocked(Vec<usize>),
    /// O prazo passou e estas ainda correm.
    Late(Vec<usize>),
}

/// Deixa correr as tarefas `ids` até acabarem, até se ver que nunca acabam, ou até passar `limit`.
/// `ids` volta a ser lido a cada volta: uma tarefa pode criar outras.
pub(crate) fn drain_tasks(ids: impl Fn() -> Vec<usize>, limit: std::time::Duration) -> Drained {
    use crate::sched::DrainStep;
    let Some(ctx) = current_exec().map(|x| x.ctx.clone()) else { return Drained::Done };
    let start = std::time::Instant::now();
    let mut pause = std::time::Duration::from_micros(50);
    loop {
        let (left, ready) = match ctx.drain_step(&ids()) {
            DrainStep::Done => return Drained::Done,
            DrainStep::Blocked(left) => return Drained::Blocked(left),
            DrainStep::Pending { left, ready } => (left, ready),
        };
        if start.elapsed() > limit {
            ctx.drain_give_up();
            return Drained::Late(left);
        }
        // Com várias tarefas ao mesmo tempo, ceder pode voltar logo: aí dorme-se, para não gastar um
        // núcleo à espera.
        let switched = ready && ctx.is_serial() && ctx.yield_now();
        if !switched {
            blocking(|| std::thread::sleep(pause));
            pause = (pause * 2).min(std::time::Duration::from_millis(5));
        }
    }
}

/// `true` se o escalonador desta corrida abortou (deadlock): nenhuma operação de canal volta a servir.
pub(crate) fn scheduler_aborted() -> bool {
    current_exec().is_some_and(|x| x.ctx.is_shutdown())
}

/// Corre `body` como `main` de um programa dentro do escalonador, com a sessão de
/// testes `test` (para `ayize test`: um `spawn` num teste funciona como no `ayize run`,
/// e os resultados das tarefas chegam à mesma sessão). Devolve o valor de `body` e o
/// número de tarefas `spawn` que falharam; `Err` se a própria `main` ficou em deadlock.
pub fn run_with_test_session<R>(
    program: Arc<Program>,
    base: Option<PathBuf>,
    test: Arc<ayize_stdlib::testkit::TestSession>,
    body: impl FnOnce() -> R,
) -> Result<(R, usize), String> {
    Scheduler::run_checked(move |ctx| {
        set_exec(ExecCtx { ctx, program, base, test: Some(test), modules: Arc::default() });
        task_ctx::with(|t| {
            t.test_path.borrow_mut().clear();
            t.test_tags.borrow_mut().clear();
        });
        let r = body();
        clear_exec();
        r
    })
}

/// Corre um programa (fonte) dentro do escalonador cooperativo — `main` é a tarefa
/// 0, na thread atual. Devolve o valor de `main`, ou erro (parse/exec/deadlock).
pub fn run_program(src: &str, base: Option<&Path>) -> Result<Value, String> {
    run_program_with(crate::sched::Backend::from_env(), src, base)
}

/// `run_program` num backend escolhido (os testes correm o mesmo programa nos dois).
pub(crate) fn run_program_with(
    backend: crate::sched::Backend,
    src: &str,
    base: Option<&Path>,
) -> Result<Value, String> {
    let program = Arc::new(crate::parse_src(src)?);
    let base_buf = base.map(Path::to_path_buf);
    let prog = program.clone();
    match Scheduler::run_checked_with(backend, move |ctx| {
        set_exec(ExecCtx { ctx, program: prog.clone(), base: base_buf.clone(), test: None, modules: Arc::default() });
        let r = build_env(&prog, base_buf.as_deref(), crate::env::Origin::Main).and_then(crate::run_loaded);
        clear_exec();
        r
    }) {
        Ok((Ok(_), n)) if n > 0 => Err(err(Code::E0583, failed_tasks_msg(n))),
        Ok((r, _)) => r,
        Err(deadlock) => Err(deadlock),
    }
}

/// Como `run_program`, mas preserva o erro ESTRUTURADO (`RunError`). O parse e o
/// deadlock (que vêm como `String`) são embrulhados num `RunError` sem span (a sua
/// posição já foi mostrada, ou não é de statement).
pub fn run_program_diag(src: &str, base: Option<&Path>) -> Result<Value, crate::RunError> {
    let program = Arc::new(crate::parse_src(src).map_err(crate::RunError::from_load)?);
    let base_buf = base.map(Path::to_path_buf);
    let prog = program.clone();
    match Scheduler::run_checked(move |ctx| {
        set_exec(ExecCtx { ctx, program: prog.clone(), base: base_buf.clone(), test: None, modules: Arc::default() });
        let r = build_env(&prog, base_buf.as_deref(), crate::env::Origin::Main)
            .map_err(crate::RunError::from_load)
            .and_then(crate::run_loaded_diag);
        clear_exec();
        r
    }) {
        Ok((Ok(_), n)) if n > 0 => Err(crate::RunError {
            code: "E0583".to_string(), msg: failed_tasks_msg(n), span: (0, 0), trace: Vec::new(),
        }),
        Ok((r, _)) => r,
        Err(deadlock) => Err(crate::RunError {
            code: "E0576".to_string(), msg: deadlock, span: (0, 0), trace: Vec::new(),
        }),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn teardown_parte_o_ciclo_do_env_dos_modulos_importados() {
        // regressão (auditoria 2026-12): o env PRÓPRIO de um módulo `.az` importado
        // (env → closure → env) sobrevivia ao fim de cada `spawn` — 20k spawns de uma
        // função que usa um módulo = ~600 MB. O teardown tem de o libertar.
        use crate::value::Value;
        let dir = std::env::temp_dir().join(format!("ayize-teardown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("helper.az"), "fn dobro(x) { return x * 2 }\nfn tri(x) { return dobro(x) + x }\n").unwrap();
        let prog = std::sync::Arc::new(crate::parse_src("import helper\nfn main() { return helper.tri(1) }").unwrap());
        let env = super::build_env(&prog, Some(&dir), crate::env::Origin::Task).unwrap();
        let menv = match crate::lookup(&env, "helper") {
            Some(Value::Module { items, .. }) => match items.get("tri") {
                Some(Value::Closure(c)) => std::rc::Rc::downgrade(&c.env),
                _ => panic!("helper.tri não é closure"),
            },
            _ => panic!("helper não é módulo"),
        };
        let genv = std::rc::Rc::downgrade(&env);
        super::teardown_env(&env, &prog);
        drop(env);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(genv.upgrade().is_none(), "o env global da tarefa ficou vivo (ciclo Rc)");
        assert!(menv.upgrade().is_none(), "o env do módulo importado ficou vivo (ciclo Rc)");
    }

    #[test]
    fn um_modulo_so_com_tipos_vive_enquanto_o_importador() {
        // O ciclo aqui é dos métodos: env → closure de `ola` → env, sem função exportada.
        let dir = std::env::temp_dir().join(format!("ayize-so-tipos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tipos.az"), "struct User { name: string }\nimpl User { fn ola(self) { return self.name } }\n").unwrap();
        let prog = std::sync::Arc::new(crate::parse_src("import tipos\nfn main() { return 1 }").unwrap());
        let env = super::build_env(&prog, Some(&dir), crate::env::Origin::Task).unwrap();
        let info = crate::typing::type_info("tipos.User").expect("tipos.User não se encontra");
        let menv = std::rc::Rc::downgrade(&info.env);
        assert!(crate::lookup(&info.env, "User#ola").is_some(), "o método não se encontra");
        drop(info);
        super::teardown_env(&env, &prog);
        drop(env);
        crate::task_ctx::with(|t| t.types.borrow_mut().clear()); // o que o fim da tarefa faz
        let _ = std::fs::remove_dir_all(&dir);
        assert!(menv.upgrade().is_none(), "o env do módulo ficou vivo (ciclo Rc)");
    }

    #[test]
    fn imports_da_stdlib_numa_tarefa_constroem_se_no_primeiro_uso() {
        // AEP-0029: o env de uma tarefa não constrói os módulos da stdlib que não usa.
        let prog = std::sync::Arc::new(crate::parse_src("import time\nimport math\nfn main() { }").unwrap());
        let env = super::build_env(&prog, None, crate::env::Origin::Task).unwrap();
        let modulos = |env: &crate::Env| {
            let vals = env.borrow_mut().clear();
            vals.iter().filter(|v| matches!(v, crate::value::Value::Module { .. })).count()
        };
        assert_eq!(modulos(&env), 0, "o env já tinha os módulos construídos");
        let env = super::build_env(&prog, None, crate::env::Origin::Task).unwrap();
        assert!(matches!(crate::lookup(&env, "time"), Some(crate::value::Value::Module { .. })));
        assert_eq!(modulos(&env), 1, "o lookup devia ter definido só o `time`");
        let env = super::build_env(&prog, None, crate::env::Origin::Task).unwrap();
        assert!(crate::lookup(&env, "nao_importado").is_none());
        // O que o programa vê não muda: alias com nome de builtin, atribuição sem `let`
        // a um import ainda por construir, e o módulo usado dentro das tarefas.
        let src = "import math\nimport math as len\nimport time\n\
            fn w(c) { c <- len.sqrt(16.0) }\n\
            fn z(c) { math = 5\n c <- math }\n\
            fn u(c) { c <- str(time.Duration.from_millis(3)) }\n\
            fn main() { let c = chan(3)\n spawn w(c)\n spawn z(c)\n spawn u(c)\n \
            return [<- c, <- c, <- c, math.sqrt(9.0)] }";
        let v = super::run_program(src, None).unwrap();
        assert_eq!(crate::value::display(&v), "[4.0, 5, <Duration>, 3.0]");
    }

    #[test]
    fn env_da_tarefa_constroi_funcoes_metodos_e_tipos_no_primeiro_uso() {
        // AEP-0029: construir o env de uma tarefa custava uma closure (e as anotações
        // resolvidas) por função e por método, e um registo por tipo, do programa todo.
        use crate::value::Value;
        let prog = std::sync::Arc::new(
            crate::parse_src(
                "struct P { x: int }\nimpl P { fn m(self) { return self.x } }\n\
                 fn f(p: P) -> int { return p.m() }\nfn g() { }\nfn main() { }",
            )
            .unwrap(),
        );
        let closures = |env: &crate::Env| {
            let vals = env.borrow_mut().clear();
            vals.iter().filter(|v| matches!(v, Value::Closure { .. })).count()
        };
        let registado = || crate::task_ctx::with(|t| t.types.borrow().contains_key("P"));
        let env = super::build_env(&prog, None, crate::env::Origin::Task).unwrap();
        assert_eq!(closures(&env), 0, "o env já tinha as funções construídas");
        assert!(!registado(), "o tipo `P` já estava registado");
        let env = super::build_env(&prog, None, crate::env::Origin::Task).unwrap();
        assert!(matches!(crate::lookup(&env, "f"), Some(Value::Closure { .. })));
        assert!(matches!(crate::lookup(&env, "P#m"), Some(Value::Closure { .. })));
        assert!(crate::typing::type_info("P").is_some());
        assert!(registado());
        assert_eq!(closures(&env), 2, "o lookup devia ter definido só `f` e `P#m`");
    }

    #[test]
    fn nomes_iguais_resolvem_igual_na_main_e_numa_tarefa() {
        // Construído no primeiro uso, cada nome tem de valer o mesmo que na construção
        // imediata da `main`, em que o último a ser definido ganha: uma variante de enum
        // redefine a função homónima, e um `struct` declarado depois redefine a variante.
        let src = "struct Ponto { x: int }\n\
            impl Ponto {\n fn dobro(self) { return self.x * 2 }\n \
            @property\n fn y(self) { return self.x + 1 }\n \
            @setter\n fn y(self, v) { self.x = v - 1 }\n}\n\
            type Caixa {\n v: int\n fn get(self) { return self.v }\n}\n\
            enum Forma { Circulo, Quadrado }\n\
            fn Quadrado() { return 99 }\n\
            struct Circulo { r: int }\n\
            fn conta(p: Ponto) -> int { let q: Ponto = p\n q.y = 10\n return q.dobro() + q.y }\n\
            fn tudo() { return [conta(Ponto { x: 3 }), Caixa { v: 7 }.get(), str(Quadrado), \
                str(Circulo { r: 1 }), reflect(Ponto).properties] }\n\
            fn w(c) { c <- tudo() }\n\
            fn main() { let c = chan(1)\n spawn w(c)\n return [tudo(), <- c] }";
        let v = super::run_program(src, None).unwrap();
        let um = "[28, 7, Quadrado, Circulo { r: 1 }, [y]]";
        assert_eq!(crate::value::display(&v), format!("[{um}, {um}]"));
    }

    #[test]
    fn corrida_nova_na_mesma_thread_nao_ve_os_tipos_da_anterior() {
        // Os tipos registam-se no primeiro pedido e ficam no registo da thread: o `U` de
        // uma corrida anterior não pode responder pelo `U` (com outros campos) desta.
        let a = super::run_program("struct U { age: int }\nfn main() { return U { age: 30 }.age }", None);
        assert_eq!(crate::value::display(&a.unwrap()), "30");
        let b = super::run_program(
            "struct U { name: string\n age: int }\nfn main() { return U { name: \"Ana\", age: 30 }.name }",
            None,
        );
        assert_eq!(crate::value::display(&b.unwrap()), "Ana");
    }

    #[test]
    fn tipos_de_um_modulo_numa_tarefa_ficam_qualificados() {
        // As anotações de uma função de módulo construída no primeiro uso resolvem-se no
        // contexto do módulo (`lib.P`), não no de quem a chama: o `struct P` homónimo da
        // `main` continua a ser recusado.
        let dir = std::env::temp_dir().join(format!("ayize-lazymod-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lib.az"),
            "struct P { x: int }\nimpl P { fn dobro(self) { return self.x * 2 } }\n\
             fn mk(x: int) -> P { return P { x: x } }\n\
             fn usa(p: P) -> int { let q: P = p\n return q.dobro() }\n",
        )
        .unwrap();
        let ok = "import lib\nstruct P { x: int }\n\
            fn w(c) { c <- [lib.usa(lib.mk(2)), reflect(lib.mk(1)).name] }\n\
            fn main() { let c = chan(1)\n spawn w(c)\n return <- c }";
        let v = super::run_program(ok, Some(&dir)).unwrap();
        assert_eq!(crate::value::display(&v), "[4, lib.P]");
        // Na `main` (o env do módulo também é preguiçoso) e numa tarefa.
        let erro = "import lib\nstruct P { x: int }\nfn main() { return lib.usa(P { x: 2 }) }";
        let e = super::run_program(erro, Some(&dir)).unwrap_err();
        assert!(e.contains("E0554") && e.contains("expects lib.P, got struct P"), "veio: {e}");
        let erro = "import lib\nstruct P { x: int }\n\
            fn w() { let _n = lib.usa(P { x: 2 }) }\nfn ok(c) { c <- 1 }\n\
            fn main() { let c = chan()\n spawn w()\n spawn ok(c)\n <- c }";
        let e = super::run_program(erro, Some(&dir)).unwrap_err();
        assert!(e.contains("E0583"), "veio: {e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modulo_az_lido_uma_vez_por_corrida() {
        // As tarefas usam o módulo que a `main` leu, sem voltar ao disco: apagar o
        // ficheiro depois do import não as afecta. Uma corrida nova volta a lê-lo.
        let dir = std::env::temp_dir().join(format!("ayize-modcache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("helper.az");
        std::fs::write(&file, "fn v() { return 1 }\n").unwrap();
        let src = format!(
            "import fs\nimport helper\nfn w(c) {{ c <- helper.v() }}\n\
             fn main() {{ fs.remove_file(\"{}\")?\n let c = chan(2)\n spawn w(c)\n spawn w(c)\n \
             return [<- c, <- c] }}",
            file.display().to_string().replace('\\', "/") // numa string da Ayize, `\` é um escape
        );
        let v = super::run_program(&src, Some(&dir)).unwrap();
        assert_eq!(crate::value::display(&v), "[1, 1]");
        assert!(!file.exists());
        std::fs::write(&file, "fn v() { return 2 }\n").unwrap();
        let v = super::run_program(&src, Some(&dir)).unwrap();
        assert_eq!(crate::value::display(&v), "[2, 2]", "a corrida nova tem de ler o ficheiro outra vez");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_duas_vezes_e_erro() {
        let e = super::run_program("fn main() { let c = chan(1)  close(c)  close(c) }", None).unwrap_err();
        assert!(e.contains("E0565") && e.contains("already-closed"), "veio: {e}");
        // fechar uma vez e drenar continua a funcionar (recv de fechado → nil).
        let v = super::run_program("fn main() { let c = chan(2)  c <- 1  close(c)  let a = <- c  let b = <- c  return [a, b] }", None).unwrap();
        assert_eq!(crate::value::display(&v), "[1, nil]");
    }

    #[test]
    fn falha_em_spawn_nao_sai_com_sucesso() {
        // regressão (auditoria 2026-12): um erro (ou pânico) numa tarefa `spawn` era só
        // impresso — ou nem isso — e o programa terminava com sucesso (exit 0).
        // (`main` espera num canal para a tarefa chegar a correr: quando `main` termina,
        // o programa termina — as tarefas que nunca correram não falham.)
        let erro = "fn w() { let x = 9223372036854775807 + 1 }\nfn ok(c) { c <- 1 }\n\
                    fn main() { let c = chan()  spawn w()  spawn ok(c)  <- c }";
        let e = super::run_program(erro, None).unwrap_err();
        assert!(e.contains("E0583"), "veio: {e}");
        let e = super::run_program_diag(erro, None).unwrap_err();
        assert_eq!(e.code, "E0583");
        // pânico interno do interpretador dentro da tarefa (o E0500 que era silencioso).
        let panico = "fn w() { let xs = [1]  xs[0] += xs.pop() }\nfn ok(c) { c <- 1 }\n\
                      fn main() { let c = chan()  spawn w()  spawn ok(c)  <- c }";
        assert!(super::run_program(panico, None).unwrap_err().contains("E0583"));
        // uma tarefa abandonada bloqueada num canal após `main` sair não é falha (como no Go).
        let abandonada = "fn w(c, v) { c <- v }\nfn main() { let c = chan()  spawn w(c, 1)  spawn w(c, 2)  <- c }";
        assert!(super::run_program(abandonada, None).is_ok());
        // tarefas bem-sucedidas: sem mudança.
        assert!(super::run_program("fn w(c) { c <- 1 }\nfn main() { let c = chan()  spawn w(c)  <- c }", None).is_ok());
    }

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
    fn cyclic_value_cannot_cross_a_channel() {
        // `a.push(a)` cria uma lista auto-referente. Enviá-la por um canal recursava
        // no `to_owned` até ao *stack overflow* (SIGABRT, exit 134) — um pânico de
        // safe-code que violava a invariante #1. Agora o guard de ciclos devolve E0571.
        use std::cell::RefCell;
        use std::rc::Rc;
        let xs = Rc::new(RefCell::new(crate::items::Items::from(vec![crate::Value::Int(1), crate::Value::Int(2)])));
        xs.borrow_mut().push(crate::Value::List(xs.clone())); // o ciclo
        let err = super::to_owned(&crate::Value::List(xs.clone())).unwrap_err();
        assert!(err.contains("E0571"), "esperava E0571, veio: {err}");
        assert!(err.contains("cyclic"), "a mensagem devia nomear o ciclo: {err}");
        // desfaz o ciclo para o `Rc` poder libertar (o teste não deve vazar de propósito).
        xs.borrow_mut().pop();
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

    #[test]
    fn select_recv_from_two_channels() {
        let src = "fn p(c,v){ c <- v } \
                   fn main(){ let a=chan(1)  let b=chan(1)  spawn p(a,10)  spawn p(b,20) \
                              let mut t=0  for _ in 0..2 { \
                                select { case x = <- a: { t += x } case y = <- b: { t += y } } } \
                              return t }";
        assert_eq!(run_int(src), 30);
    }

    #[test]
    fn select_default_is_non_blocking() {
        let src = "fn main(){ let c=chan(1)  let mut r=0 \
                   select { case v = <- c: { r = v } default: { r = 0 - 1 } }  return r }";
        assert_eq!(run_int(src), -1);
    }

    #[test]
    fn select_send_case() {
        let src = "fn main(){ let c=chan(1)  select { case c <- 42: {} default: {} }  return <- c }";
        assert_eq!(run_int(src), 42);
    }

    #[test]
    fn for_over_channel_streams_until_closed() {
        let src = "fn gen(c, n){ for i in 0..n { c <- i * i }  close(c) } \
                   fn main(){ let c=chan(2)  spawn gen(c, 5)  let mut t=0  for v in c { t += v }  return t }";
        assert_eq!(run_int(src), 30);
    }

    #[test]
    fn for_over_channel_passes_nil_as_a_value() {
        // `nil` é um valor que flui; só `close` termina a iteração.
        let src = "fn gen(c){ c <- 1  c <- nil  c <- 3  close(c) } \
                   fn main(){ let c=chan(3)  spawn gen(c)  let mut n=0  for v in c { n += 1 }  return n }";
        assert_eq!(run_int(src), 3);
    }

    #[test]
    fn lazy_range_sums() {
        assert_eq!(run_int("fn main(){ let mut s=0  for i in 0..100 { s += i }  return s }"), 4950);
        assert_eq!(run_int("fn main(){ let mut s=0  for i in 1..=5 { s += i }  return s }"), 15);
    }

    /// Superfície UNIFICADA: uma `queue` aceita os operadores CSP do canal
    /// (`q <- v`, `<- q`, `close(q)`). Mesma API, backend M:N em vez de cooperativo.
    #[test]
    fn queue_uses_channel_operators() {
        let src = "import queue \
                   fn main(){ let q = queue.new()  q <- 10  q <- 20  close(q) \
                              let a = <- q  let b = <- q  return a + b }";
        assert_eq!(run_int(src), 30);
    }

    fn both(src: &str) -> Vec<Result<String, String>> {
        [crate::sched::Backend::Threads, crate::sched::Backend::Green]
            .into_iter()
            .map(|b| super::run_program_with(b, src, None).map(|v| crate::value::display(&v)))
            .collect()
    }

    /// Um scope dentro de uma tarefa cancelada pára as suas filhas antes de a tarefa acabar.
    #[test]
    fn cancelling_a_task_stops_its_scope() {
        let src = "import task \
                   fn diz(c, v) { c <- v } fn neta(c, out) { defer diz(out, \"neta\") return <- c } \
                   fn filha(c, out) { let r = task.scope(fn(s) { s.spawn(neta, c, out) return <- c })  out <- \"nunca\"  return r } \
                   fn main() { let c = chan() let out = chan(4)  let t = spawn filha(c, out) \
                               import_ok(out)  t.cancel()  let r = t.wait()  close(out)  let mut l = []  for v in out { l.push(v) }  return [is_err(r), l] } \
                   fn import_ok(_o) { let c = chan(1) spawn um(c)  return <- c } fn um(c) { c <- 1 }";
        for r in both(src) {
            assert_eq!(r.as_deref(), Ok("[true, [neta]]"));
        }
    }

    /// O erro de execução do corpo sobe como erro, com o código dele, e só depois de as filhas acabarem.
    #[test]
    fn scope_body_error_keeps_its_code() {
        let src = "import task fn f(c) { return <- c } \
                   fn main() { let c = chan()  let _r = task.scope(fn(s) { s.spawn(f, c) return 1 / 0 })  return 1 }";
        for r in both(src) {
            assert!(r.as_ref().is_err_and(|e| e.contains("[E0501]") && !e.contains("E0531")), "{r:?}");
        }
    }

    /// Um scope em que ninguém pode avançar é um deadlock; com prazo, é o prazo que o resolve.
    #[test]
    fn stuck_scope_is_a_deadlock_unless_it_has_a_deadline() {
        let src = |t: &str| format!("import task fn f(c) {{ return <- c }} \
                   fn main() {{ let c = chan()  return is_err(task.scope(fn(s) {{ s.spawn(f, c) return 1 }}{t})) }}");
        for r in both(&src("")) {
            assert!(r.as_ref().is_err_and(|e| e.contains("E0576")), "{r:?}");
        }
        for r in both(&src(", timeout: 0.01")) {
            assert_eq!(r.as_deref(), Ok("true"));
        }
    }

    /// O pedido de paragem do scope acaba com ele: a tarefa continua a poder bloquear e criar scopes.
    #[test]
    fn the_task_goes_on_after_a_stopped_scope() {
        let src = "import task import time fn um(c) { time.sleep(0.005) c <- 7 } fn mau() { return Err(1) } \
                   fn main() { let c = chan()  let mut n = 0 \
                     for _i in 0..50 { if is_err(task.scope(fn(s) { s.spawn(mau) return <- c })) { n += 1 } } \
                     spawn um(c)  return [n, <- c] }";
        for r in both(src) {
            assert_eq!(r.as_deref(), Ok("[50, 7]"));
        }
    }

    #[test]
    fn misuse_of_the_scope_handle_is_an_error() {
        let run = |body: &str| both(&format!("import task fn f(x) {{ return x }} fn main() {{ {body} }}"));
        for (body, code) in [
            ("return task.scope(fn(s) => s.spawn(f(1)))", "E0533"),
            ("return task.scope(fn(s) => s.spawn(fn() => 1))", "E0575"),
            ("let r = task.scope(fn(s) => [1])  return task.scope(fn(s) => s.stop())", "E0542"),
            ("return task.scope(fn(s) => 1, timeout: 0.0 - 1.0)", "E0534"),
            ("return task.scope(fn(s) => 1, timeout_ms: 5)", "E0581"),
            ("return task.scope(3)", "E0533"),
            ("let mut fora = [] task.scope(fn(s) { fora.push(s) return 1 })?  return fora[0].spawn(f, 1)", "E0575"),
        ] {
            for r in run(body) {
                assert!(r.as_ref().is_err_and(|e| e.contains(code)), "{body}: {r:?}");
            }
        }
    }

    /// Depois da primeira falha, as filhas que ainda não começaram não correm.
    #[test]
    fn children_that_never_started_do_not_run() {
        let src = "import task fn mau() { return Err(\"x\") } fn conta(c) { c <- 1 } \
                   fn main() { let c = chan(100)  let r = task.scope(fn(s) { s.spawn(mau)  for _i in 0..50 { s.spawn(conta, c) } }) \
                               close(c)  let mut n = 0  for v in c { n += v }  return [is_err(r), n] }";
        for r in both(src) {
            assert_eq!(r.as_deref(), Ok("[true, 0]"));
        }
    }

    /// O erro de uma `Task` por que ninguém esperou conta como falha; o de uma esperada, não.
    #[test]
    fn unobserved_task_error_is_counted() {
        use crate::sched::Backend;
        let run = |backend, body: &str| {
            let src = format!("fn f() {{ return 1 / 0 }} fn main() {{ let _t = spawn f()  {body}  return 7 }}");
            super::run_program_with(backend, &src, None)
        };
        for b in [Backend::Threads, Backend::Green] {
            // A tarefa corre enquanto a `main` espera por outra coisa, e acaba antes dela.
            let lost = run(b, "let c = chan() select { case v = <- c: { print(v) } case _ = <- c: {} default: {} } let u = spawn f() let _r = u.wait()");
            assert!(lost.as_ref().is_err_and(|e| e.contains("E0583")), "{b:?}: {lost:?}");
            let seen = run(b, "let _r = _t.wait()");
            assert!(matches!(seen, Ok(Value::Int(7))), "{b:?}: {seen:?}");
        }
    }

    /// No `green`, a `main` corre numa corrotina: a recursão a mais tem de dar E0522 antes de a stack acabar.
    #[test]
    fn green_main_recursion_is_a_clean_error() {
        let src = "fn f(n) { return 1 + f(n + 1) } fn main() { return f(0) }";
        let r = super::run_program_with(crate::sched::Backend::Green, src, None);
        assert!(r.as_ref().is_err_and(|e| e.contains("E0522")), "{r:?}");
    }

    /// Esperar por uma tarefa presa é um deadlock, e não um `Err` que o programa possa ignorar.
    #[test]
    fn waiting_on_a_stuck_task_is_a_deadlock() {
        let src = "fn f(c) { return <- c } fn main() { let c = chan()  let t = spawn f(c)  let _r = t.wait()  return 1 }";
        for b in [crate::sched::Backend::Threads, crate::sched::Backend::Green] {
            let r = super::run_program_with(b, src, None);
            assert!(r.as_ref().is_err_and(|e| e.contains("E0576")), "{b:?}: {r:?}");
        }
    }

    /// `for v in q` faz stream de uma fila até fechar, igual a `for v in canal`.
    #[test]
    fn for_over_queue_streams_until_closed() {
        let src = "import queue \
                   fn fill(q, n){ for i in 0..n { q <- i * i }  close(q) } \
                   fn main(){ let q = queue.new()  spawn go fill(q, 5)  \
                              let mut t = 0  for v in q { t += v }  return t }";
        assert_eq!(run_int(src), 30);
    }

    /// O caso central da unificação: UMA fila partilhada entre um produtor M:N
    /// (`spawn go`) e o consumidor cooperativo (a main), usando os MESMOS operadores
    /// de um canal. (Um `chan` não pode cruzar a fronteira M:N — ver doc da unificação.)
    #[test]
    fn queue_bridges_spawn_go_producer_and_cooperative_consumer() {
        let src = "import queue \
                   fn produce(q){ q <- 7  q <- 35  close(q) } \
                   fn main(){ let q = queue.new()  let t = spawn go produce(q) \
                              let mut s = 0  for v in q { s += v }  t.wait()  return s }";
        assert_eq!(run_int(src), 42);
    }

    /// Enviar para uma fila FECHADA é um erro (não silêncio), tal como num canal fechado.
    #[test]
    fn send_on_closed_queue_is_an_error() {
        let src = "import queue \
                   fn main(){ let q = queue.new()  close(q)  q <- 1  return 0 }";
        assert!(crate::try_run(src).is_err());
    }

    /// DOIS consumidores cooperativos em DUAS filas vazias + um produtor `spawn go`
    /// a alimentar ambas: com `Wait::External` ambos largam o token e bloqueiam a
    /// 0% de CPU no condvar da fila (antes: ping-pong de yields com backoff).
    /// Corrido 100× — o resultado tem de ser sempre o mesmo.
    #[test]
    fn two_external_waiters_fed_by_go_producer() {
        let src = "import queue \
                   fn feed(a, b){ a <- 1  a <- 2  close(a)  b <- 10  b <- 20  close(b) } \
                   fn drain(q, c){ let mut s = 0  for v in q { s += v }  c <- s } \
                   fn main(){ let a = queue.new()  let b = queue.new()  let c = chan(2) \
                              spawn drain(a, c)  spawn drain(b, c) \
                              let t = spawn go feed(a, b) \
                              let r = (<- c) + (<- c)  t.wait()  return r }";
        for _ in 0..100 {
            assert_eq!(run_int(src), 33);
        }
    }

    /// Consumidor cooperativo ÚNICO numa fila vazia, fechada por um `spawn go`
    /// externo: o recv acorda no close e devolve `nil` (fim de stream) — sem E0576.
    #[test]
    fn external_wait_sees_close_from_go() {
        let src = "import queue \
                   fn closer(q){ close(q) } \
                   fn main(){ let q = queue.new()  let t = spawn go closer(q) \
                              let v = <- q  t.wait() \
                              if v == nil { return 1 }  return 0 }";
        for _ in 0..100 {
            assert_eq!(run_int(src), 1);
        }
    }

    /// Deadlock puro de canais (sem NENHUMA espera externa) continua a ser E0576:
    /// a regra NOBODY só suspende o veredicto quando existe uma `Wait::External`.
    #[test]
    fn pure_chan_deadlock_still_detected_with_two_tasks() {
        let src = "fn w(c, d){ let v = <- c  d <- v } \
                   fn main(){ let c = chan(1)  let d = chan(1)  spawn w(c, d)  return <- d }";
        assert!(crate::try_run(src).is_err());
    }

    /// A regra None+External ao nível da linguagem: a main bloqueia num CANAL, a
    /// única outra tarefa cooperativa espera numa FILA externa — não é deadlock,
    /// porque o push do `spawn go` reanima a ponte, que envia no canal. Corrido 100×.
    #[test]
    fn chan_blocked_task_revived_by_external_push() {
        let src = "import queue \
                   fn bridge(q, c){ let v = <- q  c <- v } \
                   fn feeder(q){ q <- 42 } \
                   fn main(){ let q = queue.new()  let c = chan(1) \
                              spawn bridge(q, c) \
                              let t = spawn go feeder(q) \
                              let r = <- c  t.wait()  return r }";
        for _ in 0..100 {
            assert_eq!(run_int(src), 42);
        }
    }

    #[test]
    fn select_is_deterministic() {
        let src = "fn p(c,v){ c <- v } \
                   fn main(){ let a=chan(1)  let b=chan(1)  spawn p(a,1)  spawn p(b,2) \
                              let mut s=0  for _ in 0..2 { \
                                select { case x = <- a: { s = s*10 + x } case y = <- b: { s = s*10 + y } } } \
                              return s }";
        let base = run_int(src);
        for _ in 0..50 {
            assert_eq!(run_int(src), base, "select scheduling is NOT deterministic");
        }
    }

    /// Contexto mínimo para chamar `blocking`/`maybe_yield` a partir de uma tarefa
    /// Rust do escalonador (como faria um nativo da stdlib).
    fn with_exec(ctx: crate::sched::Ctx) {
        super::set_exec(super::ExecCtx {
            ctx,
            program: std::sync::Arc::new(ayize_parser::ast::Program::default()),
            base: None,
            test: None,
            modules: std::sync::Arc::default(),
        });
    }

    /// Regressão (auditoria 2026-12, t34): uma chamada bloqueante (sleep) numa tarefa
    /// parava TODAS as outras. Com `conc::blocking`, a tarefa liberta o token: a
    /// outra tarefa responde de imediato, não ao fim do sleep.
    #[test]
    fn blocking_liberta_o_token_para_as_outras_tarefas() {
        use crate::sched::{OwnedValue, Scheduler};
        use std::time::{Duration, Instant};
        let r = Scheduler::run(|ctx| {
            with_exec(ctx.clone());
            let slow = ctx.chan(1).leak();
            let fast = ctx.chan(1).leak();
            ctx.spawn(move |k| {
                with_exec(k.clone());
                super::blocking(|| std::thread::sleep(Duration::from_millis(400)));
                k.send(slow, OwnedValue::Int(1));
                super::clear_exec();
            })
            .expect("spawn de teste");
            ctx.spawn(move |k| {
                k.send(fast, OwnedValue::Int(2));
            })
            .expect("spawn de teste");
            let t0 = Instant::now();
            let f = ctx.recv(fast);
            let fast_ms = t0.elapsed().as_millis();
            let s = ctx.recv(slow);
            super::clear_exec();
            (f, s, fast_ms)
        })
        .unwrap();
        assert_eq!(r.0, Some(OwnedValue::Int(2)));
        assert_eq!(r.1, Some(OwnedValue::Int(1)));
        assert!(r.2 < 300, "a tarefa rápida esperou {} ms pelo sleep da outra", r.2);
    }

    /// `blocking` ANINHADO numa tarefa (um nativo pesado que use outro): o interior corre
    /// directo, sem voltar a libertar o token — senão a tarefa ficava em espera externa sem o
    /// ter e o protocolo partia. A tarefa continua a trocar mensagens normalmente depois.
    #[test]
    fn blocking_aninhado_nao_volta_a_libertar_o_token() {
        use crate::sched::{OwnedValue, Scheduler};
        let r = Scheduler::run(|ctx| {
            with_exec(ctx.clone());
            let c = ctx.chan(1).leak();
            ctx.spawn(move |k| {
                with_exec(k.clone());
                let v = super::blocking(|| {
                    assert!(super::outside_token(), "dentro de blocking");
                    super::blocking(|| 41) + 1
                });
                assert!(!super::outside_token(), "flag reposto");
                k.send(c, OwnedValue::Int(v));
                super::clear_exec();
            })
            .expect("spawn de teste");
            let got = ctx.recv(c);
            super::clear_exec();
            got
        })
        .unwrap();
        assert_eq!(r, Some(OwnedValue::Int(42)));
    }

    /// Rede de segurança: DENTRO de `blocking` (fora do token), ceder é no-op e uma operação
    /// de canal dá um erro explícito — nunca um hang nem um protocolo partido.
    #[test]
    fn fora_do_token_ceder_e_noop_e_canal_da_erro() {
        use crate::sched::Scheduler;
        let r = Scheduler::run(|ctx| {
            with_exec(ctx.clone());
            let out = super::blocking(|| {
                let y = super::yield_now();
                let c = super::make_chan(1);
                (y.is_ok(), c.err().unwrap_or_default())
            });
            super::clear_exec();
            out
        })
        .unwrap();
        assert!(r.0, "ceder fora do token é no-op");
        assert!(r.1.contains("E0500") && r.1.contains("outside the scheduler token"), "{}", r.1);
    }

    /// A regra geral: dados pequenos ficam no token; dados grandes com uma função lá dentro
    /// também (a operação poderia chamar `.az`); dados grandes só com dados saem.
    #[test]
    fn regra_geral_mede_e_detecta_callbacks() {
        use crate::value::Value;
        use std::cell::RefCell;
        use std::rc::Rc;
        let big = Value::list(vec![Value::Int(1); super::HEAVY_MACS]);
        assert_eq!(super::value_work(&big), super::HEAVY_MACS);
        assert!(!super::may_call_back(std::slice::from_ref(&big)));
        let with_fn = Value::list(vec![Value::Int(1), Value::NativeFn(|_| Ok(Value::Nil))]);
        assert!(super::may_call_back(&[Value::Tuple(Rc::new(vec![with_fn]))]));
        // ciclo: uma lista que se contém não pendura a verificação
        let cyc = Rc::new(RefCell::new(crate::items::Items::default()));
        cyc.borrow_mut().push(Value::List(cyc.clone()));
        assert!(!super::may_call_back(&[Value::List(cyc.clone())]));
        cyc.borrow_mut().clear();
    }

    /// `blocking` fora do escalonador (REPL, workers) é só a chamada.
    #[test]
    fn blocking_fora_do_escalonador_e_transparente() {
        assert_eq!(super::blocking(|| 6 * 7), 42);
        assert!(super::maybe_yield().is_ok());
    }

    /// Regressão (auditoria 2026-12, t20): um laço sem operações de canal numa tarefa
    /// pendurava todas as outras. Com `maybe_yield` nos back-edges, as outras correm.
    #[test]
    fn maybe_yield_deixa_correr_as_outras_tarefas() {
        use crate::sched::{OwnedValue, Scheduler};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let r = Scheduler::run(move |ctx| {
            with_exec(ctx.clone());
            let c = ctx.chan(1).leak();
            ctx.spawn(move |k| {
                with_exec(k);
                // `while true {}` com o ponto de preempção que o avaliador insere.
                while !s2.load(Ordering::SeqCst) {
                    if super::maybe_yield().is_err() {
                        break;
                    }
                }
                super::clear_exec();
            })
            .expect("spawn de teste");
            let s3 = stop.clone();
            ctx.spawn(move |k| {
                s3.store(true, Ordering::SeqCst);
                k.send(c, OwnedValue::Int(42));
            })
            .expect("spawn de teste");
            let v = ctx.recv(c);
            super::clear_exec();
            v
        });
        assert_eq!(r, Ok(Some(OwnedValue::Int(42))));
    }

    /// t03 ao nível da linguagem: `select` send num `chan()` sem receptor → `default`.
    #[test]
    fn select_default_unbuffered_nao_e_deadlock() {
        let src = "fn main(){ let c = chan()  let mut r = 0 \
                   select { case c <- 1: { r = 1 } default: { r = 2 } }  return r }";
        assert_eq!(run_int(src), 2);
    }

    /// t09 ao nível da linguagem: `main` termina → o programa termina, mesmo com uma
    /// tarefa num laço infinito; e sem E0583 (abandonar não é falhar).
    #[test]
    fn main_que_termina_nao_espera_tarefas_vivas() {
        let src = "fn spin(){ let mut i = 0  while true { i = i + 1 } } \
                   fn idle(c){ <- c } \
                   fn main(){ let c = chan()  spawn idle(c)  let d = chan(1)  d <- 1  <- d  spawn spin()  return 7 }";
        assert_eq!(run_int(src), 7);
    }

    // ── time.after e ctx.done() ──

    /// Um temporizador acorda um `select` e NÃO é deadlock (a main só espera por ele). O
    /// caso do canal que nunca recebe nada perde; repetido para apanhar corridas.
    #[test]
    fn time_after_acorda_um_select_sem_deadlock() {
        let src = "import time \
                   fn main(){ let c = chan() \
                     select { case _ = <- c: { return 1 } case _ = <- time.after(0.01): { return 2 } } }";
        for _ in 0..20 {
            assert_eq!(run_int(src), 2);
        }
    }

    /// Uma TAREFA à espera de um temporizador (`time.after`, prazo de um contexto) acorda nos
    /// dois backends. O temporizador entrega o token de fora de uma tarefa; no `green`, a
    /// corrotina que o recebe não dorme num `Condvar` e precisa que um driver a retome (sem
    /// isso, o programa ficava parado para sempre).
    #[test]
    fn temporizador_acorda_uma_tarefa_nos_dois_backends() {
        let src = "import time \n import context \n\
            fn espera(out) { out <- <- time.after(0.01) > 0.0 }\n\
            fn prazo(out) { let c = context.with_timeout(0.01)\n let _v = <- c.done()\n out <- c.err() }\n\
            fn main() { let out = chan(2)\n spawn espera(out)\n spawn prazo(out)\n return [<- out, <- out] }";
        for backend in [crate::sched::Backend::Threads, crate::sched::Backend::Green] {
            for _ in 0..10 {
                let v = super::run_program_with(backend, src, None).unwrap();
                let mut got = match v {
                    Value::List(l) => l.borrow().iter().map(crate::value::display).collect::<Vec<_>>(),
                    v => panic!("expected list, got {v:?}"),
                };
                got.sort();
                assert_eq!(got, ["context deadline exceeded", "true"], "{backend:?}");
            }
        }
    }

    /// O valor recebido são os segundos que passaram (>= o pedido).
    #[test]
    fn time_after_entrega_os_segundos_que_passaram() {
        let v = crate::try_run("import time \n fn main(){ return <- time.after(0.02) }").unwrap();
        match v {
            Value::Float(x) => assert!((0.02..2.0).contains(&x), "{x}"),
            v => panic!("expected float, got {v:?}"),
        }
    }

    /// Um temporizador cujo canal já ninguém refere não esconde um deadlock: é detectado
    /// logo, não daqui a 60 s.
    #[test]
    fn temporizador_sem_ninguem_nao_esconde_deadlock() {
        let t0 = std::time::Instant::now();
        let e = crate::try_run("import time \n fn main(){ time.after(60.0) \n let c = chan() \n return <- c }").unwrap_err();
        assert!(e.contains("E0576"), "{e}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    /// `ctx.done()`: fecha pelo prazo; fecha pelo `cancel()` noutra tarefa (o contexto
    /// atravessa o `spawn` a partilhar o estado); e é sempre o mesmo canal.
    #[test]
    fn ctx_done_prazo_cancel_e_mesmo_canal() {
        let prazo = "import context \
                     fn main(){ let c = context.with_timeout(0.02)  let v = <- c.done()  return [v, c.err()] }";
        let v = crate::try_run(prazo).unwrap();
        assert_eq!(crate::value::display(&v), "[nil, context deadline exceeded]");
        let cancel = "import context \
                      fn w(ctx, out){ let _v = <- ctx.done()  out <- ctx.err() } \
                      fn main(){ let ctx = context.background()  let out = chan(1) \
                        spawn w(ctx, out)  ctx.cancel()  return <- out }";
        for _ in 0..20 {
            assert_eq!(crate::value::display(&crate::try_run(cancel).unwrap()), "context cancelled");
        }
        // Um contexto também atravessa um canal.
        let por_canal = "import context \
                         fn w(ch){ let ctx = <- ch  ctx.cancel() } \
                         fn main(){ let ctx = context.background()  let ch = chan(1) \
                           spawn w(ch)  ch <- ctx  let _v = <- ctx.done()  return ctx.err() }";
        assert_eq!(crate::value::display(&crate::try_run(por_canal).unwrap()), "context cancelled");
    }

    /// Um contexto cancelado sem ninguém à espera e uma main bloqueada para sempre: é
    /// deadlock (o `ctx.done()` não conta como fonte externa — só um temporizador conta).
    #[test]
    fn ctx_done_sem_prazo_nao_esconde_deadlock() {
        let e = crate::try_run("import context \n fn main(){ let c = context.background()  let _v = <- c.done()  return 0 }").unwrap_err();
        assert!(e.contains("E0576"), "{e}");
    }

    // ── sinais ──

    /// `os.signal`: um sinal levantado no processo chega ao canal; esperar por ele não é
    /// deadlock. HUP (não INT): um Ctrl-C a meio dos testes continua a parar o `cargo test`.
    #[test]
    #[cfg(unix)]
    fn os_signal_entrega_o_nome_e_nao_e_deadlock() {
        // Um subscritor permanente primeiro: um HUP que chegue antes de o programa subscrever
        // não pode terminar o processo de testes.
        ayize_stdlib::signal::subscribe(1 << 1, |_| ayize_stdlib::signal::Handled::Keep).unwrap();
        let fim = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let f = fim.clone();
        let raiser = std::thread::spawn(move || {
            extern "C" {
                fn raise(sig: i32) -> i32;
            }
            while !f.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(20));
                // SAFETY: há um handler do SIGHUP instalado (acima): o sinal não termina o processo.
                unsafe {
                    raise(1);
                }
            }
        });
        let r = crate::try_run("import os \n fn main(){ let s = os.signal(\"HUP\")  return <- s }");
        fim.store(true, std::sync::atomic::Ordering::SeqCst);
        raiser.join().unwrap();
        assert_eq!(crate::value::display(&r.unwrap()), "HUP");
    }

    /// Esperar no `done()` de um contexto de sinais não é deadlock (o sinal ainda pode vir);
    /// e os nomes inválidos são um erro com os válidos.
    #[cfg(unix)] // fora do Unix, `context.with_signal` devolve um erro (E0534)
    #[test]
    fn with_signal_e_nomes_invalidos() {
        let v = crate::try_run(
            "import context \n fn main(){ let c = context.with_signal(\"TERM\") \
             select { case _ = <- c.done(): { return 1 } default: { return [c.is_done(), c.err()] } } }",
        )
        .unwrap();
        assert_eq!(crate::value::display(&v), "[false, nil]");
        let e = crate::try_run("import os \n fn main(){ os.signal(\"KILL\") }").unwrap_err();
        assert!(e.contains("unknown signal `KILL`") && e.contains("INT, TERM, HUP"), "{e}");
        let e = crate::try_run("import os \n fn main(){ os.signal() }").unwrap_err();
        assert!(e.contains("at least one signal"), "{e}");
    }
}
