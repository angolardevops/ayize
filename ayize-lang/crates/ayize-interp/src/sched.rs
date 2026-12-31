//! Escalonador cooperativo **determinista** + canais — núcleo do CSP da Ayize
//! (Sprint 0: spike/prova de conceito; Sprint 1 liga-o ao avaliador).
//!
//! Modelo: cada `spawn` corre numa OS-thread, mas um *token* (o campo `current`, sob um
//! `Mutex`) garante que **só uma tarefa corre de cada vez**. Cada tarefa dorme no SEU
//! `Condvar`: passar o token acorda só quem o recebe (ver [`Scheduler::give_token`]). A escolha da
//! próxima tarefa é *round-robin* sobre os ids por ordem de criação → o
//! escalonamento é **reprodutível** (alinhado com o determinismo da Ayize).
//!
//! "Share by communicating" (Pike): pelos canais só viajam **valores próprios**
//! ([`OwnedValue`], que é `Send`), nunca `Rc` partilhado do interpretador.

pub use crate::green::{join_drivers, keep_drivers};
use crate::ready::{Claim, Entry, Ready, Role};
use crate::turn::{Ids, Waiting};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

/// Ids de canal cujo ÚLTIMO handle morreu, à espera de serem reciclados pelo próximo
/// `new_chan`. É um `Mutex` SEPARADO do estado do escalonador (`Scheduler::inner`) de
/// propósito: um handle pode morrer em qualquer ponto — inclusive com `inner` já
/// trancado (um `OwnedValue` largado dentro de `send`/`select`) —, por isso o `Drop`
/// só toca nesta lista, nunca em `inner` (sem re-entrada, sem deadlock). Ordem de
/// locks: `inner` → `freed`; ninguém larga um `ChanRef` com `freed` trancado.
type FreeList = Mutex<Vec<usize>>;

fn lock_free(f: &FreeList) -> MutexGuard<'_, Vec<usize>> {
    f.lock().unwrap_or_else(|e| e.into_inner())
}

/// Handle de um canal com **contagem de referências** (`Arc`): é o que vive dentro de
/// `Value::Channel` e de `OwnedValue::Chan`. Clonar o valor clona o `Arc`; quando o
/// último clone morre (em qualquer tarefa/thread — por isso `Arc` e não `Rc`: o handle
/// atravessa canais e `spawn` dentro de `OwnedValue`, que tem de ser `Send`), o id é
/// devolvido ao escalonador e o slot é reutilizado.
///
/// PORQUÊ: antes o handle era um `usize` copiável — o escalonador não sabia se um
/// canal ainda era alcançável, por isso nunca reciclava o id: ~64 B por canal criado,
/// para sempre (um servidor com um canal por pedido crescia sem limite — auditoria
/// 2026-12). Agora a memória do registo é limitada pelo PICO de canais vivos.
///
/// Segurança da reutilização: um slot só é reciclado quando NÃO existe nenhum handle
/// para ele (nem num env, nem numa lista, nem numa mensagem em voo dentro de outro
/// canal) — logo, nenhum handle antigo pode falar com o canal novo que herdou o slot.
/// Não há "handle obsoleto" possível; um `close`/`<-` num canal fechado continua a
/// ter a semântica de sempre (E0565 / `nil`), porque o canal fechado vive enquanto
/// houver quem o refira.
#[derive(Clone)]
pub struct ChanRef(Arc<ChanSlot>);

struct ChanSlot {
    id: usize,
    /// `Weak`: um handle que sobreviva ao escalonador (ex.: o valor devolvido por
    /// `main`) não o mantém vivo nem falha — só deixa de reciclar.
    freed: Weak<FreeList>,
}

impl Drop for ChanSlot {
    fn drop(&mut self) {
        if let Some(f) = self.freed.upgrade() {
            lock_free(&f).push(self.id);
        }
    }
}

/// Um `ChanRef` fraco: não mantém o canal vivo (para quem só o alimenta de fora).
pub struct WeakChan(Weak<ChanSlot>);

impl WeakChan {
    pub fn upgrade(&self) -> Option<ChanRef> {
        self.0.upgrade().map(ChanRef)
    }
}

impl ChanRef {
    pub fn downgrade(&self) -> WeakChan {
        WeakChan(Arc::downgrade(&self.0))
    }
    /// O id (índice no registo) — estável enquanto este handle existir.
    pub fn id(&self) -> usize {
        self.0.id
    }
    /// Testes: devolve o id e "esquece" o handle (o slot nunca é reciclado), para os
    /// testes do escalonador que passam ids crus às tarefas.
    /// Testes: um handle sem escalonador (nunca reciclado).
    #[cfg(test)]
    pub(crate) fn detached(id: usize) -> ChanRef {
        ChanRef(Arc::new(ChanSlot { id, freed: Weak::new() }))
    }
    #[cfg(test)]
    pub fn leak(self) -> usize {
        let id = self.id();
        std::mem::forget(self);
        id
    }
}

impl PartialEq for ChanRef {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

impl std::fmt::Debug for ChanRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChanRef({})", self.id())
    }
}

/// Subconjunto transferível de `Value` (sem `Rc`): atravessa canais/`spawn`.
/// Quem os converte é o módulo `crossing`. Closures e a maioria dos objectos ficam de fora.
#[derive(Debug, Clone, PartialEq)]
pub enum OwnedValue {
    Nil,
    Int(i64),
    Num(ayize_parser::num::NumKind, u64),
    Decimal(ayize_decimal::Decimal),
    Float(f64),
    Bool(bool),
    Str(String),
    Bytes(crate::bytes::Bytes),
    List(Vec<OwnedValue>),
    Tuple(Vec<OwnedValue>),
    Map(Vec<(String, OwnedValue)>),
    Set(Vec<OwnedValue>),
    /// `moves`: tem um recurso lá dentro, e por isso só pode ser entregue uma vez.
    Struct { type_name: String, fields: Vec<(String, OwnedValue)>, moves: bool },
    Enum { enum_name: String, variant: String, payload: Vec<OwnedValue> },
    Result(bool, Box<OwnedValue>),
    /// Um canal viaja como o seu **handle** contado ([`ChanRef`]) — o `Scheduler` é
    /// partilhado por todas as tarefas, por isso o id continua válido na tarefa de
    /// destino, e a mensagem em voo mantém o canal vivo (não reciclável).
    Chan(ChanRef),
    /// Um recurso por handle (fila `Queue`): `(tag, id)`. O registo é global, por isso o id
    /// continua válido na tarefa de destino.
    Handle(String, usize),
    /// Um socket (`TcpStream`/`TcpListener`/`UdpSocket`): viaja como um clone do seu dono
    /// ([`ayize_stdlib::net::Sock`]), para que o socket só feche quando a ÚLTIMA tarefa que o
    /// tem o largar (AEP-0032 F3).
    Sock(std::sync::Arc<ayize_stdlib::net::Sock>),
    /// Um `Context`: atravessa como uma CÓPIA que partilha o estado (`Arc`) — cancelar do
    /// lado de quem o passou é visto pela tarefa que o recebeu, como no Go.
    Ctx(ayize_stdlib::context::Context),
    /// Uma chave do `crypto`: partilha a memória, para não haver outra cópia por apagar.
    Key(ayize_stdlib::secret::Key),
    /// Uma biblioteca do FFI: um handle do processo, válido em qualquer thread.
    Lib(ayize_ffi::Lib),
    /// Um ponteiro do C. Só dentro de um struct que muda de dono.
    Ptr(ayize_ffi::Ptr),
}

impl OwnedValue {
    /// Se `f` é verdade para este valor ou para algum que ele tenha dentro.
    pub(crate) fn any(&self, f: &dyn Fn(&OwnedValue) -> bool) -> bool {
        f(self)
            || match self {
                OwnedValue::List(xs) | OwnedValue::Tuple(xs) | OwnedValue::Set(xs) => xs.iter().any(|x| x.any(f)),
                OwnedValue::Enum { payload, .. } => payload.iter().any(|x| x.any(f)),
                OwnedValue::Map(kv) | OwnedValue::Struct { fields: kv, .. } => kv.iter().any(|(_, x)| x.any(f)),
                OwnedValue::Result(_, x) => x.any(f),
                _ => false,
            }
    }

    /// Se leva um struct que muda de dono: copiá-lo dava dois donos ao mesmo recurso.
    pub(crate) fn moves(&self) -> bool {
        self.any(&|v| matches!(v, OwnedValue::Struct { moves: true, .. }))
    }
}

/// Em que é que uma tarefa está bloqueada (para decidir se já é executável).
#[derive(Clone, PartialEq)]
enum Wait {
    None,
    Recv(usize),
    Send(usize),
    /// Enviou num canal **unbuffered** (cap 0) e espera que a mensagem seja recebida
    /// (rendezvous): executável quando o canal já entregou `.1` mensagens (ou fechar/shutdown).
    ///
    /// Conta mensagens em vez de ver se o buffer esvaziou: entre a recepção desta e a vez do emissor,
    /// outro pode voltar a encher o buffer, e este ficava à espera da mensagem errada — um deadlock
    /// falso, se mais ninguém a recebesse.
    Rendezvous(usize, u64),
    /// Bloqueada num `select`: executável se QUALQUER das operações estiver pronta.
    Select(Vec<SelWait>),
    /// Bloqueada num recurso EXTERNO ao escalonador (o condvar de uma `queue` M:N).
    /// NUNCA executável pelo round-robin: quem a acorda é o recurso externo, e ela
    /// readquire o token via [`Scheduler::end_external_wait`]. Enquanto existir uma
    /// espera externa viva, `pick_next() == None` NÃO é deadlock — um push de fora
    /// pode reanimar o sistema (ver `switch`/`finish`).
    External,
}

impl Wait {
    /// O nome da espera no traço (`trace`).
    fn reason(&self) -> &'static str {
        match self {
            Wait::None => "yield",
            Wait::Recv(_) => "chan.recv",
            Wait::Send(_) | Wait::Rendezvous(..) => "chan.send",
            Wait::Select(_) => "select",
            Wait::External => "external",
        }
    }
}

/// Sentinela para "ninguém detém o token": todas as tarefas estão terminadas ou
/// bloqueadas em recursos externos — a primeira a voltar de [`Wait::External`]
/// agarra o token em [`Scheduler::end_external_wait`].
const NOBODY: usize = usize::MAX;

/// Porque é que uma tarefa tem de parar (AEP-0030 F3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// `t.cancel()`, ou um `task.scope` que falhou.
    Cancelled,
    /// O prazo de um `task.scope` passou.
    Deadline,
}

/// Um pedido para uma tarefa parar.
///
/// A primeira operação de troca depois do pedido falha, mesmo que não bloqueasse. A partir daí falham as
/// que bloqueariam e as voltas dos ciclos, para a tarefa acabar mesmo que algo lhe apanhe o erro. Dentro
/// de um `defer` só falham as que bloqueariam: a limpeza ainda pode fechar um canal ou enviar para um
/// com espaço.
struct StopRequest {
    /// O `task.scope` cujo corpo tem de parar; `None` se é a tarefa inteira.
    scope: Option<u64>,
    why: Stop,
    delivered: bool,
}

/// A operação em que [`Sched::must_stop`] decide se a tarefa pára.
#[derive(Clone, Copy, PartialEq)]
enum StopAt {
    /// Uma operação que pode completar já.
    Op,
    /// A operação ia bloquear.
    Block,
    /// A cedência da vez, num ciclo ou numa chamada.
    Yield,
}

/// Um `task.scope` a correr.
struct ScopeRec {
    owner: usize,
    /// As tarefas `s.spawn` ainda vivas.
    children: BTreeSet<usize>,
    stopped: Option<Stop>,
    /// O temporizador do prazo, para o retirar quando o scope acaba.
    timer: Option<(std::time::Instant, u64)>,
}

/// Como acabou a espera de [`Ctx::wait_end`].
pub enum EndWait {
    Ended,
    /// Quem espera foi mandado parar.
    Stopped(Stop),
    Shutdown,
}

/// A "forma" de uma operação de `select`, para avaliar prontidão (sem o valor).
#[derive(Clone, PartialEq)]
enum SelWait {
    Recv(usize),
    Send(usize),
}

/// Um `select` que recebe e envia no mesmo canal. Não se emparelha consigo mesmo, por isso pode não
/// estar pronto quando os outros que lá enviam estão (ver `Scheduler::runnable`).
fn pairs_with_itself(ops: &[SelWait]) -> bool {
    ops.iter().any(|o| matches!(o, SelWait::Send(ch) if ops.contains(&SelWait::Recv(*ch))))
}

/// Uma operação pedida a um `select`.
pub enum SelOp {
    Recv(usize),
    Send(usize, OwnedValue),
}

/// O resultado de um `select`.
pub enum SelResult {
    /// Nenhum caso pronto → correr o `default`.
    Default,
    /// Recv do caso `i`: `Some(v)` ou `None` (canal fechado → `nil`).
    Recv(usize, Option<OwnedValue>),
    /// Send do caso `i` concluído.
    Sent(usize),
    /// Send do caso `i` num canal fechado (erro a jusante).
    SendClosed(usize),
    /// O escalonador abortou (deadlock).
    Aborted,
}

/// O que um temporizador faz ao canal quando o prazo chega.
pub enum TimerAction {
    /// `time.after`: deposita os segundos que passaram desde `start` (um `float`).
    Elapsed(std::time::Instant),
    /// `time.tick`: como `Elapsed`, de `every` em `every`, enquanto o canal estiver aberto e alguém o
    /// referir.
    Tick { start: std::time::Instant, every: std::time::Duration },
    /// `ctx.done()` com prazo: fecha o canal (quem espera recebe `nil`).
    Close,
    /// O prazo de um `task.scope`: manda parar o corpo e as filhas.
    StopScope(u64),
}

/// Um temporizador pendente. Guarda o handle do canal: o canal vive até o prazo chegar.
struct Timer {
    /// `None` no prazo de um `task.scope`, que não usa canal e sai do mapa com o scope.
    ch: Option<ChanRef>,
    action: TimerAction,
}

impl Timer {
    /// Alguém além do próprio temporizador ainda refere o canal? Se não, ninguém pode
    /// receber dele: o temporizador não acorda ninguém e não impede a detecção de deadlock.
    fn observed(&self) -> bool {
        self.ch.as_ref().is_none_or(|ch| Arc::strong_count(&ch.0) > 1)
    }
}

struct Channel {
    buf: VecDeque<OwnedValue>,
    cap: usize, // capacidade do buffer; 0 = unbuffered (rendezvous)
    closed: bool,
    /// Nº de tarefas bloqueadas à espera de RECEBER deste canal (`<- c` ou um caso
    /// recv de `select`). Num canal unbuffered, um caso *send* de `select` só está
    /// pronto se houver um receptor à espera (semântica do Go) — ver `select_send_ready`.
    recv_waiters: usize,
    /// Quantas mensagens já saíram do buffer (ver `Wait::Rendezvous`).
    delivered: u64,
    /// Com `procs == 1`: quem espera neste canal.
    waiting: Waiting,
}

impl Channel {
    /// Tira a mensagem mais antiga.
    fn pop(&mut self) -> Option<OwnedValue> {
        let v = self.buf.pop_front()?;
        self.delivered += 1;
        Some(v)
    }
    /// Quantas mensagens o canal terá entregado quando a última que está no buffer sair.
    fn ticket(&self) -> u64 {
        self.delivered + self.buf.len() as u64
    }
    /// Capacidade de aceitação de um `send`: um canal unbuffered (cap 0) aceita 1
    /// mensagem de cada vez (que o emissor espera ser recebida — ver `Wait::Rendezvous`).
    fn accept_cap(&self) -> usize {
        if self.cap == 0 {
            1
        } else {
            self.cap
        }
    }
    /// Há algo para receber (ou o canal fechou)?
    fn recv_ready(&self) -> bool {
        !self.buf.is_empty() || self.closed
    }
    /// Há espaço para enviar (ou o canal fechou → o `send` falha, mas não bloqueia)?
    fn send_ready(&self) -> bool {
        self.buf.len() < self.accept_cap() || self.closed
    }
    /// Um caso *send* de `select` está pronto? Num canal com buffer, se houver espaço.
    /// Num canal **unbuffered**, só se `receivers` > 0 tarefas estiverem À ESPERA de
    /// receber (como no Go): antes, o `select` depositava a mensagem e bloqueava no
    /// rendezvous — `select { case c <- 1: … default: … }` sem receptor fazia deadlock
    /// em vez de correr o `default` (auditoria 2026-12).
    fn select_send_ready(&self, receivers: usize) -> bool {
        if self.closed {
            return true; // falha (SendClosed), mas não bloqueia
        }
        if self.cap == 0 {
            self.buf.is_empty() && receivers > 0
        } else {
            self.buf.len() < self.cap
        }
    }
}

pub(crate) struct Sched {
    pub(crate) current: usize, // id da tarefa que detém o token (com `procs == 1`)
    /// Quantas tarefas podem correr ao mesmo tempo (`AYIZE_PROCS`, AEP-0031). Com 1, o token único
    /// (`current`) e o round-robin determinista; com mais, `running`.
    pub(crate) procs: usize,
    /// Com `procs > 1`: as tarefas que têm um dos `procs` lugares.
    pub(crate) running: BTreeSet<usize>,
    /// Com `procs > 1`: tarefas criadas que ainda não podem correr, porque quem as cria ainda não
    /// acabou de as registar (ver [`Scheduler::publish`]).
    newborn: BTreeSet<usize>,
    /// Com `procs > 1`: quem pode correr a seguir.
    ready: Ready,
    /// Com `procs == 1`: as tarefas que podem ter a próxima vez (ver [`crate::turn`]).
    candidates: Ids,
    /// Quantas candidatas o `pick_next` já olhou.
    #[cfg(test)]
    looked: u64,
    /// Tarefas VIVAS (não terminadas) → em que estão bloqueadas. Ordenado por id (=
    /// ordem de criação) para o round-robin determinista. Uma tarefa que termina SAI
    /// do mapa.
    tasks: BTreeMap<usize, Wait>,
    next_id: usize,
    /// Tarefas criadas (sem a `main`) e vezes que uma tarefa recebeu o token: `runtime.stats()`.
    spawned: u64,
    switches: u64,
    /// Nº de tarefas vivas em `Wait::External` (evita varrer `tasks` no detector).
    externals: usize,
    /// Canais (id = índice). Um slot é RECICLADO quando o último [`ChanRef`] para ele
    /// morre (ver `ChanRef`): `chans.len()` é limitado pelo pico de canais vivos.
    chans: Vec<Channel>,
    /// Slots livres (já sem handles), reutilizados do MENOR id para cima — a ordem de
    /// reutilização é determinista (as mortes de handles acontecem em pontos
    /// deterministas do programa: só uma tarefa corre de cada vez).
    free_slots: BTreeSet<usize>,
    pub(crate) shutdown: bool, // aborta tudo (ex.: deadlock, ou `main` terminou)
    /// O `Condvar` de cada tarefa viva — onde ela dorme à espera do token.
    ///
    /// PORQUÊ um por tarefa: antes havia UM `Condvar` partilhado e cada passagem do token
    /// fazia `notify_all` — com N tarefas, acordavam N threads para uma só seguir (as outras
    /// N-1 verificavam `current` e voltavam a dormir). O custo de cada troca crescia com o
    /// número de tarefas VIVAS, mesmo paradas: um `http.serve` com keep-alive caía de 38k para
    /// 6k pedidos/s de 4 para 50 ligações, e 2000 tarefas de eco gastavam 46 s de CPU de
    /// sistema em 4,8 s (medido, 2026-12). Agora cada troca acorda UMA thread.
    cvs: BTreeMap<usize, Arc<Condvar>>,
    /// Tarefas dentro de `end_external_wait` à espera de readquirir o token. São as únicas
    /// que podem agarrar um token livre (`NOBODY`), por isso é a elas que se acorda nesse caso.
    returning: BTreeSet<usize>,
    /// `main` já terminou: o processo vai sair (como no Go), as tarefas restantes
    /// são abandonadas — os seus erros de "abortada" não são falhas a reportar.
    main_exited: bool,
    /// Backend `green` (AEP-0029 F2): corrotinas suspensas, drivers e stacks.
    pub(crate) green: crate::green::GreenPool,
    /// Onde os drivers `green` parados esperam por trabalho.
    pub(crate) driver_cv: Arc<Condvar>,
    /// Temporizadores pendentes (`time.after`, prazo de `ctx.done()`), por prazo e depois
    /// por ordem de criação. Ficam AQUI, sob o mesmo lock, para o detector de deadlock os ver:
    /// uma tarefa à espera de um temporizador que ainda vai disparar não está em deadlock.
    timers: BTreeMap<(std::time::Instant, u64), Timer>,
    timer_seq: u64,
    /// Onde a thread dos temporizadores dorme (com `wait_timeout` até ao próximo prazo).
    timer_cv: Arc<Condvar>,
    /// A thread dos temporizadores já arrancou (uma por escalonador, só se houver algum).
    timer_thread: bool,
    /// Canais que algo FORA do programa ainda pode alimentar ou fechar: `os.signal` (com a
    /// máscara dos sinais) e o `done()` de um contexto de sinais (máscara 0: só fecha). Contam
    /// como espera externa enquanto alguém além deste registo os referir e estiverem abertos.
    sources: Vec<(ChanRef, u32)>,
    /// Pedidos de paragem por tarefa. Vazio num programa que não cancela nada, e é esse o caminho
    /// rápido de todas as verificações.
    stops: BTreeMap<usize, Vec<StopRequest>>,
    /// A operação que acabou de falhar, falhou por um pedido de paragem. Quem a fez lê-o logo a
    /// seguir, ainda com o token.
    ///
    /// Por tarefa: com `procs > 1`, outra pode falhar pelo mesmo motivo entretanto.
    interrupted: BTreeMap<usize, Stop>,
    /// Tarefas numa espera que um pedido de paragem não interrompe (um `task.scope` a recolher as filhas).
    shielded: BTreeSet<usize>,
    /// Onde dorme cada tarefa que está num `time.sleep`, para um pedido de paragem a acordar.
    sleepers: BTreeMap<usize, Arc<Condvar>>,
    /// Tarefas com handle: as que alguém pode mandar parar (além do corpo de um `task.scope`).
    handled: BTreeSet<usize>,
    scopes: BTreeMap<u64, ScopeRec>,
    next_scope: u64,
    /// Tarefas a correr `defer`s, com quantos níveis (um `defer` pode chamar uma função com outros).
    deferring: BTreeMap<usize, usize>,
    /// Um pedido de paragem apanhou uma tarefa numa espera externa, que pode ser a de uma `queue`:
    /// é preciso acordar as filas DEPOIS de largar este lock (elas consultam-no com o seu na mão).
    wake_queues: bool,
    /// Tarefas em [`Ctx::drain_step`] (o fim de um teste), e as que cada uma espera que acabem.
    draining: BTreeMap<usize, Vec<usize>>,
}

/// O que falta às tarefas que um teste deixou (ver [`Ctx::drain_step`]).
pub(crate) enum DrainStep {
    /// Acabaram todas, ou o escalonador abortou.
    Done,
    /// Estas nunca vão acabar: nada as pode acordar.
    Blocked(Vec<usize>),
    /// Estas ainda podem acabar. `ready`: alguma tarefa pode correr já.
    Pending { left: Vec<usize>, ready: bool },
}

impl Sched {
    /// Pede à tarefa `t` que pare. Não faz nada se ela já acabou ou já tem o mesmo pedido.
    fn request_stop(&mut self, t: usize, scope: Option<u64>, why: Stop) {
        if !self.tasks.contains_key(&t) {
            return;
        }
        let reqs = self.stops.entry(t).or_default();
        if reqs.iter().any(|r| r.scope == scope) {
            return;
        }
        reqs.push(StopRequest { scope, why, delivered: false });
        if let Some(cv) = self.sleepers.get(&t) {
            cv.notify_all();
        } else if self.tasks.get(&t) == Some(&Wait::External) {
            self.wake_queues = true;
        }
        if self.procs == 1 {
            self.candidates.insert(t);
        } else if !self.running.contains(&t) {
            self.ready.push(t);
        }
    }

    /// Manda parar o corpo e as filhas do scope. `false` se ele já estava a parar ou já acabou.
    fn stop_scope(&mut self, id: u64, why: Stop) -> bool {
        let Some(s) = self.scopes.get_mut(&id).filter(|s| s.stopped.is_none()) else { return false };
        s.stopped = Some(why);
        let (owner, children) = (s.owner, s.children.clone());
        for c in children {
            self.request_stop(c, None, why);
        }
        self.request_stop(owner, Some(id), why);
        true
    }

    fn stopping(&self, t: usize) -> bool {
        !self.stops.is_empty() && self.stops.contains_key(&t)
    }

    /// A tarefa `me` tem de desistir da operação em que está?
    fn must_stop(&mut self, me: usize, at: StopAt) -> bool {
        if self.stops.is_empty() || self.shielded.contains(&me) {
            return false;
        }
        let Some(reqs) = self.stops.get_mut(&me) else { return false };
        let goes_on = match at {
            StopAt::Block => false,
            StopAt::Op => reqs.iter().all(|r| r.delivered) || self.deferring.contains_key(&me),
            StopAt::Yield => self.deferring.contains_key(&me),
        };
        if goes_on {
            return false;
        }
        for r in reqs.iter_mut() {
            r.delivered = true;
        }
        if let Some(r) = reqs.first() {
            self.interrupted.insert(me, r.why);
        }
        true
    }

    /// Muda o estado de espera da tarefa `t`, mantendo os contadores derivados
    /// (`externals`, `recv_waiters`) coerentes. TODA a escrita em `tasks` passa aqui.
    fn set_wait(&mut self, t: usize, w: Wait) {
        let old = match self.tasks.get_mut(&t) {
            Some(slot) => std::mem::replace(slot, w.clone()),
            None => return,
        };
        self.account(&old, false);
        self.account(&w, true);
        if self.procs == 1 {
            self.leave(t, &old);
            self.join(t, &w);
        } else {
            self.ready.forget(t);
            match w {
                Wait::Recv(ch) => self.ready.wait(t, vec![(ch, Role::Recv)]),
                Wait::Send(ch) => self.ready.wait(t, vec![(ch, Role::Send)]),
                Wait::Rendezvous(ch, n) => self.ready.wait(t, vec![(ch, Role::Delivered(n))]),
                Wait::Select(ops) => {
                    let on = ops.iter().map(|o| match o {
                        SelWait::Recv(ch) => (*ch, Role::Recv),
                        SelWait::Send(ch) => (*ch, Role::SelectSend),
                    });
                    self.ready.wait(t, on.collect());
                }
                Wait::None if !self.running.contains(&t) => self.ready.push(t),
                Wait::None | Wait::External => {}
            }
        }
    }

    /// O canal `ch` mudou: pode haver quem já possa avançar. Toda a escrita num canal passa aqui.
    fn touch(&mut self, ch: usize) {
        if self.procs > 1 {
            return self.ready.touch(ch);
        }
        let Some(c) = self.chans.get_mut(ch).filter(|c| !c.waiting.nobody()) else { return };
        let (recv, send, select_send) = (c.recv_ready(), c.send_ready(), c.select_send_ready(c.recv_waiters));
        let (w, me) = (&mut c.waiting, self.current);
        for (ready, ids) in [(recv, &w.recv), (send, &w.send), (select_send, &w.select_send)] {
            if let Some(t) = ids.next(me).filter(|_| ready) {
                self.candidates.insert(t);
            }
        }
        if let Some(i) = w.delivered.iter().position(|(n, _)| c.closed || c.delivered >= *n) {
            self.candidates.insert(w.delivered.swap_remove(i).1);
        }
    }

    /// Com `procs == 1`: a tarefa `t` passa a esperar por `w`.
    fn join(&mut self, t: usize, w: &Wait) {
        match w {
            // Quem deixa de esperar é quem tem a vez, ou volta de uma espera externa (`end_external_wait`).
            Wait::None | Wait::External => {}
            Wait::Recv(ch) => {
                self.chans[*ch].waiting.recv.insert(t);
                self.receiver_came(*ch);
            }
            Wait::Send(ch) => {
                self.chans[*ch].waiting.send.insert(t);
            }
            Wait::Rendezvous(ch, n) => self.chans[*ch].waiting.delivered.push((*n, t)),
            Wait::Select(ops) => {
                // Pode não estar pronta quando as outras que enviam para o mesmo canal estão, por isso não
                // entra na fila delas: fica candidata, e olha-se para ela em cada escolha. É raro.
                let odd = pairs_with_itself(ops);
                if odd {
                    self.candidates.insert(t);
                }
                for op in ops {
                    match op {
                        SelWait::Recv(ch) => {
                            self.chans[*ch].waiting.recv.insert(t);
                            self.receiver_came(*ch);
                        }
                        SelWait::Send(ch) => {
                            if !odd {
                                self.chans[*ch].waiting.select_send.insert(t);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Um `select` a enviar para o canal `ch` pode ter ficado pronto.
    fn receiver_came(&mut self, ch: usize) {
        if !self.chans[ch].waiting.select_send.is_empty() {
            self.touch(ch);
        }
    }

    /// Com `procs == 1`: a tarefa `t` deixa de esperar por `w`, e a vez dela em cada canal fica para a
    /// seguinte.
    fn leave(&mut self, t: usize, w: &Wait) {
        let mut gone = |ch: usize, from: fn(&mut Waiting) -> &mut Ids| {
            if let Some(c) = self.chans.get_mut(ch) {
                let ids = from(&mut c.waiting);
                ids.remove(t);
                if !ids.is_empty() {
                    self.touch(ch);
                }
            }
        };
        match w {
            Wait::None | Wait::External => {}
            Wait::Recv(ch) => gone(*ch, |w| &mut w.recv),
            Wait::Send(ch) => gone(*ch, |w| &mut w.send),
            Wait::Rendezvous(ch, _) => {
                if let Some(c) = self.chans.get_mut(*ch) {
                    c.waiting.delivered.retain(|(_, x)| *x != t);
                }
            }
            Wait::Select(ops) => {
                for op in ops {
                    match op {
                        SelWait::Recv(ch) => gone(*ch, |w| &mut w.recv),
                        SelWait::Send(ch) => gone(*ch, |w| &mut w.select_send),
                    }
                }
            }
        }
    }

    /// Com `procs == 1`: a próxima tarefa executável depois de `me` (round-robin determinista por ordem de
    /// criação); com `NOBODY`, a primeira de todas.
    fn pick_next(&mut self, me: usize) -> Option<usize> {
        debug_assert_eq!(me, self.current, "the turn passes from the task that has it");
        let found = self.offer(self.candidates.after(me), usize::MAX).or_else(|| self.offer(self.candidates.first(), me));
        debug_assert_eq!(found, self.scan_next(me), "the next task is not a candidate");
        if let Some(t) = found {
            self.candidates.remove(t);
        }
        found
    }

    /// A primeira candidata, a contar de `next` e antes de `end`, que pode correr. As que já não podem
    /// deixam de o ser.
    fn offer(&mut self, mut next: Option<usize>, end: usize) -> Option<usize> {
        while let Some(t) = next.filter(|t| *t < end) {
            #[cfg(test)]
            {
                self.looked += 1;
            }
            let w = self.tasks.get(&t);
            if w.is_some_and(|w| Scheduler::can_run(self, t, w)) {
                return Some(t);
            }
            if !matches!(w, Some(Wait::Select(ops)) if pairs_with_itself(ops)) {
                self.candidates.remove(t);
            }
            next = self.candidates.after(t);
        }
        None
    }

    /// O mesmo que [`Self::pick_next`], à procura em todas. Só para o detector de deadlock e para verificar
    /// as candidatas.
    fn scan_next(&self, me: usize) -> Option<usize> {
        self.tasks
            .range((Excluded(me), Unbounded))
            .chain(self.tasks.range(..me))
            .find(|(t, w)| Scheduler::can_run(self, **t, w))
            .map(|(t, _)| *t)
    }

    /// O SO recusou a tarefa `t`, que nunca existiu.
    fn spawn_refused(&mut self, t: usize) {
        self.remove(t);
        self.spawned -= 1;
    }

    /// Remove a tarefa `t` (terminou), descontando a espera que tinha.
    fn remove(&mut self, t: usize) {
        if let Some(old) = self.tasks.remove(&t) {
            self.account(&old, false);
            if self.procs == 1 {
                self.leave(t, &old);
                self.candidates.remove(t);
            }
        }
        self.cvs.remove(&t);
        self.returning.remove(&t);
        self.stops.remove(&t);
        self.handled.remove(&t);
        self.deferring.remove(&t);
        self.interrupted.remove(&t);
        if self.procs > 1 {
            self.running.remove(&t);
            self.newborn.remove(&t);
            self.ready.forget(t);
        }
    }

    /// A tarefa `t` pode correr código Ayize agora?
    pub(crate) fn holds(&self, t: usize) -> bool {
        if self.procs == 1 { self.current == t } else { self.running.contains(&t) }
    }

    /// Com `procs > 1`: dá os lugares livres a tarefas executáveis. Chama-se depois de tudo o que
    /// pode tornar uma tarefa executável ou libertar um lugar. Com `procs == 1` não faz nada: o
    /// round-robin vê a mudança na próxima troca.
    pub(crate) fn dispatch(&mut self) {
        while self.procs > 1 && self.running.len() < self.procs && !self.shutdown {
            let Some(entry) = self.ready.pop() else {
                debug_assert!(!self.ready.no_claims() || self.first_runnable().is_none(), "a runnable task is not queued");
                return;
            };
            let next = match entry {
                Entry::Task(t) => self.waiting_for_a_slot(t).then(|| {
                    self.ready.forget(t); // mandada parar a meio de uma espera: já não conta com ela
                    t
                }),
                Entry::Chan(ch) => self.wake_one(ch),
            };
            if let Some(t) = next {
                self.grant(t);
            }
        }
    }

    fn grant(&mut self, t: usize) {
        self.running.insert(t);
        self.switches += 1;
        if let Some(cv) = self.cvs.get(&t) {
            cv.notify_all();
        }
    }

    /// Com `procs > 1`: a tarefa `t` pode correr e ainda não tem lugar.
    fn waiting_for_a_slot(&self, t: usize) -> bool {
        !self.running.contains(&t)
            && !self.newborn.contains(&t)
            && self.tasks.get(&t).is_some_and(|w| Scheduler::can_run(self, t, w))
    }

    /// A primeira tarefa sem lugar que pode correr, à procura em todas. Só para o detector de deadlock e
    /// para verificar a fila.
    fn first_runnable(&self) -> Option<usize> {
        self.tasks.keys().copied().find(|t| self.waiting_for_a_slot(*t))
    }

    /// A tarefa que o canal `ch` pode desbloquear, já fora das listas de espera.
    fn wake_one(&mut self, ch: usize) -> Option<usize> {
        let (w, c) = (self.ready.waiters(ch)?, self.chans.get(ch)?);
        let delivered = w.delivered.first().filter(|(n, _)| c.delivered >= *n || c.closed);
        let recv = || w.recv.first().filter(|_| c.closed || c.buf.len() > w.claimed_recv);
        let send = || w.send.first().filter(|_| c.closed || c.buf.len() + w.claimed_send < c.accept_cap());
        // Estes dependem de haver receptores, e isso vê-se um a um. São raros.
        let select_send = || {
            let free = c.closed || w.claimed_send == 0;
            w.select_send.iter().filter(|_| free).find(|(_, t)| self.waiting_for_a_slot(*t))
        };
        let (t, what) = delivered
            .map(|x| (x.1, None))
            .or_else(|| recv().map(|x| (x.1, Some(Claim::Recv))))
            .or_else(|| send().map(|x| (x.1, Some(Claim::Send))))
            .or_else(|| select_send().map(|x| (x.1, Some(Claim::Send))))?;
        self.ready.wake(t, ch, what);
        Some(t)
    }

    /// Com `procs > 1`: ninguém corre, ninguém pode correr, e nada de fora pode acordar alguém.
    fn stuck(&self) -> bool {
        self.running.is_empty() && self.newborn.is_empty() && !self.tasks.is_empty() && !self.external_exists()
    }

    /// O `Condvar` da tarefa `t` (criado se faltar — p.ex. a `main`, ou um teste que chame o
    /// protocolo directamente). Quem espera clona o `Arc`: pode dormir sem segurar o mapa.
    fn cv_of(&mut self, t: usize) -> Arc<Condvar> {
        self.cvs.entry(t).or_insert_with(|| Arc::new(Condvar::new())).clone()
    }

    /// Passa o token a `n` (ou a ninguém, `NOBODY`) e acorda SÓ quem tem de o ver: a tarefa
    /// `n`; ou, com o token livre, a primeira (menor id — determinista) das tarefas que voltam
    /// de uma espera externa, que o agarra. Toda a escrita em `current` passa aqui (salvo a
    /// tarefa que agarra ela própria um token livre, que não tem ninguém a avisar).
    fn give_token(&mut self, n: usize) {
        self.current = n;
        self.switches += u64::from(n != NOBODY);
        let who = if n == NOBODY { self.returning.first().copied() } else { Some(n) };
        if let Some(cv) = who.and_then(|t| self.cvs.get(&t)) {
            cv.notify_all(); // só essa tarefa dorme neste `Condvar`
        }
    }

    /// Aborta o escalonador e acorda TODAS as tarefas (cada uma vê `shutdown` e sai), e
    /// os drivers `green` (que terminam).
    pub(crate) fn shut_down(&mut self) {
        self.shutdown = true;
        for cv in self.cvs.values() {
            cv.notify_all();
        }
        self.driver_cv.notify_all();
        self.green.main_cv.notify_one();
        self.timer_cv.notify_all(); // a thread dos temporizadores vê `shutdown` e sai
    }

    /// Com o token livre (`NOBODY`) e uma mudança vinda de FORA de uma tarefa (um
    /// temporizador disparou, um contexto foi cancelado de fora): entrega o token à primeira
    /// tarefa executável (menor id — determinista). Sem nenhuma, e sem nada externo que ainda
    /// possa acordar alguém, é deadlock. Com o token na mão de uma tarefa, não faz nada: o
    /// round-robin vê a mudança na próxima troca.
    fn kick(&mut self) {
        if self.procs > 1 {
            self.dispatch();
            if !self.shutdown && self.stuck() {
                // Abortar um programa que podia avançar era pior do que uma procura a mais.
                match self.first_runnable() {
                    Some(t) => {
                        self.ready.forget(t);
                        self.grant(t);
                    }
                    None => self.shut_down(),
                }
            }
            return;
        }
        if self.shutdown || self.current != NOBODY {
            return;
        }
        if let Some(n) = self.pick_next(NOBODY) {
            self.give_token(n);
        } else if !self.tasks.is_empty() && !self.external_exists() {
            self.give_up(NOBODY);
        }
    }

    /// Com `procs == 1`: ninguém pode correr e nada de fora pode acordar alguém. Aborta o programa, salvo se
    /// a procura em todas encontrar quem possa: abortar um que podia avançar era pior do que uma procura a
    /// mais. Devolve `true` se encontrou.
    fn give_up(&mut self, me: usize) -> bool {
        match self.scan_next(me) {
            Some(t) => self.give_token(t),
            None => self.shut_down(),
        }
        !self.shutdown
    }

    /// Aplica um temporizador que disparou, marcado para `when`. Um `Tick` volta a marcar-se.
    fn fire(&mut self, when: std::time::Instant, t: Timer) {
        if let TimerAction::StopScope(id) = t.action {
            self.stop_scope(id, Stop::Deadline);
            return;
        }
        let Some(ch) = t.ch.as_ref().map(ChanRef::id) else { return };
        let Some(c) = self.chans.get_mut(ch) else { return };
        if c.closed {
            return; // o programa fechou o canal: nada a entregar
        }
        match t.action {
            TimerAction::Tick { .. } if !t.observed() => return, // já ninguém pode receber
            TimerAction::Elapsed(start) | TimerAction::Tick { start, .. } => {
                // Um `Tick` que o programa ainda não leu fica: os atrasados não se acumulam.
                if c.buf.len() < c.accept_cap() {
                    c.buf.push_back(OwnedValue::Float(start.elapsed().as_secs_f64()));
                }
            }
            TimerAction::Close => {
                c.closed = true;
                if c.buf.is_empty() {
                    c.buf = VecDeque::new();
                }
            }
            TimerAction::StopScope(_) => {} // tratado acima
        }
        self.touch(ch);
        if let TimerAction::Tick { every, .. } = t.action {
            // A partir do prazo e não de agora, para os atrasos não se somarem; os que já passaram
            // (a máquina esteve suspensa) saltam-se.
            let now = std::time::Instant::now();
            let next = when + every;
            let key = (if next > now { next } else { now + every }, self.timer_seq);
            self.timer_seq += 1;
            self.timers.insert(key, t);
        }
        // `t.ch` é largado aqui, com `inner` trancado: permitido (ordem `inner` → `freed`).
    }

    fn account(&mut self, w: &Wait, add: bool) {
        let bump = |n: &mut usize| {
            if add {
                *n += 1
            } else {
                *n = n.saturating_sub(1)
            }
        };
        match w {
            Wait::External => bump(&mut self.externals),
            Wait::Recv(ch) => {
                if let Some(c) = self.chans.get_mut(*ch) {
                    bump(&mut c.recv_waiters)
                }
            }
            Wait::Select(ops) => {
                for o in ops {
                    if let SelWait::Recv(ch) = o {
                        if let Some(c) = self.chans.get_mut(*ch) {
                            bump(&mut c.recv_waiters)
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Há algo FORA do round-robin que ainda pode acordar uma tarefa? Uma espera externa
    /// (I/O, `queue`, sleep) ou um temporizador cujo canal alguém ainda refere.
    fn external_exists(&self) -> bool {
        self.externals > 0 || self.woken_from_outside()
    }

    /// Um temporizador, ou um canal que algo fora do programa alimenta, ainda pode acordar alguém.
    fn woken_from_outside(&self) -> bool {
        self.timers.values().any(Timer::observed)
            || self.sources.iter().any(|(ch, _)| Arc::strong_count(&ch.0) > 1 && self.chans.get(ch.id()).is_some_and(|c| !c.closed))
    }
}

/// Como correm as tarefas `spawn` (AEP-0029). A semântica observável é a mesma nos dois:
/// mesma ordem, mesmos erros, mesmo output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Uma OS-thread por tarefa (`AYIZE_SCHED=threads`).
    Threads,
    /// Uma corrotina com stack própria por tarefa (por omissão): sem o tecto de
    /// threads por processo, e passagens do token entre tarefas sem syscall.
    Green,
}

impl Backend {
    /// O backend escolhido em `AYIZE_SCHED` (`green`, por omissão, ou `threads`). Um valor desconhecido
    /// avisa uma vez e usa `green`.
    pub fn from_env() -> Backend {
        static CHOSEN: std::sync::OnceLock<Backend> = std::sync::OnceLock::new();
        *CHOSEN.get_or_init(|| match std::env::var("AYIZE_SCHED").as_deref() {
            // Sem tarefas não há o que escolher: `main` corre na única thread que existe.
            _ if cfg!(target_family = "wasm") => Backend::Threads,
            Ok("threads") => Backend::Threads,
            Ok("green") | Ok("") | Err(_) => Backend::Green,
            Ok(other) => {
                eprintln!("warning: AYIZE_SCHED={other:?} is not `green` or `threads`; using `green`");
                Backend::Green
            }
        })
    }
}

static PROCS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Escolhe quantas tarefas correm ao mesmo tempo, em vez do `AYIZE_PROCS` (`ayize test --procs`). Só tem
/// efeito antes do primeiro programa.
pub fn set_procs(n: usize) {
    let _ = PROCS.set(n.max(1));
}

/// `AYIZE_PROCS`: quantas tarefas correm ao mesmo tempo (AEP-0031). Por omissão 1. Um valor
/// inválido avisa uma vez e fica em 1.
fn procs_from_env() -> usize {
    *PROCS.get_or_init(|| match std::env::var("AYIZE_PROCS").as_deref() {
        Ok("") | Err(_) => 1,
        Ok(v) => v.parse().ok().filter(|n| (1..=1024).contains(n)).unwrap_or_else(|| {
            eprintln!("warning: AYIZE_PROCS={v:?} is not a number from 1 to 1024; using 1");
            1
        }),
    })
}

/// Ver [`Scheduler::counts`].
#[derive(Clone, Copy)]
pub(crate) struct TaskCounts {
    pub live: u64,
    pub spawned: u64,
    pub switches: u64,
}

/// O escalonador partilhado (via `Arc`) por todas as tarefas.
pub struct Scheduler {
    inner: Mutex<Sched>,
    backend: Backend,
    /// O próprio `Arc` (fraco): o backend `green` precisa dele para criar drivers a partir
    /// de métodos que só têm `&self`.
    me: Weak<Scheduler>,
    /// Ids devolvidos pelos `ChanRef` que morreram (ver [`FreeList`]).
    freed: Arc<FreeList>,
    /// Nº de tarefas filhas que terminaram em erro ou pânico. Antes um pânico numa
    /// `spawn` era totalmente silencioso e o processo saía com 0 (auditoria 2026-12);
    /// agora o programa termina com `E0583` (como o Go, que nunca engole a falha).
    failures: AtomicUsize,
}

/// Liberta o token no fim de uma tarefa — mesmo em caso de pânico (via `Drop`).
/// Um pânico (bug do interpretador) é reportado e contado AQUI, antes de passar o
/// token: as threads das tarefas não são `join`-adas (ficam *detached* — os recursos
/// da thread, incl. a stack, libertam-se mal ela termina; antes ficavam retidos até
/// ao fim do programa: 60k `spawn` = 1,4 GB).
pub(crate) struct FinishGuard {
    sched: Arc<Scheduler>,
    id: usize,
}
impl FinishGuard {
    pub(crate) fn new(sched: Arc<Scheduler>, id: usize) -> Self {
        FinishGuard { sched, id }
    }
}
impl Drop for FinishGuard {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.sched.lock().main_exited {
            // o hook de pânico está silenciado (main.rs): reporta aqui, limpo.
            eprintln!(
                "error in spawned task: [E0500] internal interpreter error (this is a bug; please report)"
            );
            self.sched.record_failure();
        }
        self.sched.finish(self.id);
    }
}

/// Contexto entregue a cada tarefa: o seu id e o escalonador.
#[derive(Clone)]
pub struct Ctx {
    pub sched: Arc<Scheduler>,
    pub id: usize,
}

impl Ctx {
    pub fn chan(&self, cap: usize) -> ChanRef {
        self.sched.new_chan(cap)
    }
    pub fn send(&self, ch: usize, v: OwnedValue) -> bool {
        self.sched.send(self.id, ch, v)
    }
    pub fn recv(&self, ch: usize) -> Option<OwnedValue> {
        self.sched.recv(self.id, ch)
    }
    /// Fecha o canal; `false` se já estava fechado (o chamador reporta o erro).
    pub fn close(&self, ch: usize) -> bool {
        self.sched.close(ch)
    }
    /// `true` se o canal já fechou (o fim de uma tarefa com handle). Não bloqueia nem cede.
    pub fn is_closed(&self, ch: usize) -> bool {
        self.sched.lock().chans.get(ch).is_some_and(|c| c.closed)
    }
    /// `true` se o escalonador abortou (deadlock) — distingue um `send`/`recv` que
    /// falhou por deadlock de um que falhou por o canal estar fechado.
    /// Só corre uma tarefa de cada vez (`AYIZE_PROCS=1`)?
    pub(crate) fn is_serial(&self) -> bool {
        self.sched.lock().procs == 1
    }
    pub fn is_shutdown(&self) -> bool {
        self.sched.lock().shutdown
    }
    /// Porque é que a última operação falhou, se foi por um pedido de paragem.
    pub fn take_interrupted(&self) -> Option<Stop> {
        self.sched.lock().interrupted.remove(&self.id)
    }
    /// Pára aqui se a tarefa foi mandada parar, como uma operação que fosse bloquear.
    pub fn stop_point(&self) -> Option<Stop> {
        let mut g = self.sched.lock();
        g.must_stop(self.id, StopAt::Block);
        g.interrupted.remove(&self.id)
    }
    /// `true` se alguém pode mandar parar esta tarefa: tem handle, ou está num `task.scope`.
    pub fn can_be_stopped(&self) -> bool {
        let g = self.sched.lock();
        g.handled.contains(&self.id) || g.scopes.values().any(|s| s.owner == self.id)
    }
    /// Esta tarefa recebeu o erro de um pedido para parar TODA (não só um `task.scope` dela)?
    pub fn was_stopped(&self) -> bool {
        self.sched.lock().stops.get(&self.id).is_some_and(|rs| rs.iter().any(|r| r.scope.is_none() && r.delivered))
    }
    /// A tarefa começa (`true`) ou acaba (`false`) de correr os `defer`s de um bloco.
    pub fn deferring(&self, on: bool) {
        let mut g = self.sched.lock();
        let depth = g.deferring.entry(self.id).or_default();
        *depth = if on { *depth + 1 } else { depth.saturating_sub(1) };
        if *depth == 0 {
            g.deferring.remove(&self.id);
        }
    }
    /// `true` se há um pedido de paragem para esta tarefa. Não o dá por entregue.
    pub fn stopping(&self) -> bool {
        self.sched.lock().stopping(self.id)
    }
    /// Dorme `d`, ou até a tarefa ser mandada parar. Chama-se SEM o token (`conc::blocking`).
    pub fn sleep(&self, d: std::time::Duration) {
        let until = std::time::Instant::now() + d;
        let mut g = self.sched.lock();
        let cv = g.sleepers.entry(self.id).or_default().clone();
        while !g.stopping(self.id) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            g = cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        g.sleepers.remove(&self.id);
    }
    /// Espera que o canal `ch` feche (o fim de uma tarefa). Com `shield`, um pedido de paragem não
    /// interrompe a espera.
    pub fn wait_end(&self, ch: usize, shield: bool) -> EndWait {
        if shield {
            self.sched.lock().shielded.insert(self.id);
        }
        let _ = self.sched.recv(self.id, ch);
        let mut g = self.sched.lock();
        g.shielded.remove(&self.id);
        match g.interrupted.remove(&self.id) {
            Some(why) => EndWait::Stopped(why),
            None if g.chans.get(ch).is_some_and(|c| c.closed) => EndWait::Ended,
            None => EndWait::Shutdown,
        }
    }
    /// `true` se `main` já terminou (o processo está a sair; esta tarefa foi
    /// abandonada — como uma goroutine no Go).
    pub fn main_exited(&self) -> bool {
        self.sched.lock().main_exited
    }
    pub fn select(&self, ops: Vec<SelOp>, has_default: bool) -> SelResult {
        self.sched.do_select(self.id, ops, has_default)
    }
    /// Cede o token à próxima tarefa executável (se houver) e espera voltar a tê-lo.
    /// Preempção cooperativa: um laço sem operações de canal não pode monopolizar o
    /// escalonador. `false` se o escalonador abortou (a tarefa deve desistir).
    pub fn yield_now(&self) -> bool {
        self.sched.yield_now(self.id)
    }
    /// Vê se as tarefas `ids` já acabaram. Quem espera chama isto em ciclo e cede o token entre as
    /// chamadas: assim a tarefa nunca conta como bloqueada, e o detector de deadlock não aborta o
    /// programa por causa das que ficaram presas.
    pub(crate) fn drain_step(&self, ids: &[usize]) -> DrainStep {
        let mut g = self.sched.lock();
        let left: Vec<usize> = ids.iter().copied().filter(|t| g.tasks.contains_key(t)).collect();
        if left.is_empty() || g.shutdown {
            g.draining.remove(&self.id);
            return DrainStep::Done;
        }
        g.draining.insert(self.id, left.clone());
        let ready = g.tasks.iter().any(|(t, w)| *t != self.id && !g.draining.contains_key(t) && Scheduler::can_run(&g, *t, w));
        // Uma das minhas também espera pelas dela: é a de dentro que decide primeiro.
        let nested = left.iter().any(|t| g.draining.contains_key(t));
        // As pausas de quem também está aqui não acordam ninguém: não contam como espera externa.
        let pausing = g.draining.keys().filter(|t| g.tasks.get(t) == Some(&Wait::External)).count();
        if ready || nested || g.externals > pausing || g.woken_from_outside() {
            return DrainStep::Pending { left, ready: ready || nested };
        }
        g.draining.remove(&self.id);
        DrainStep::Blocked(left)
    }
    /// Desiste de esperar (ver [`drain_step`](Self::drain_step)).
    pub(crate) fn drain_give_up(&self) {
        self.sched.lock().draining.remove(&self.id);
    }
    /// Liberta o token ANTES de bloquear num recurso EXTERNO ao escalonador (o
    /// condvar de uma `queue` M:N). Ver [`Scheduler::begin_external_wait`].
    pub fn begin_external_wait(&self) -> ExternalWaitOutcome {
        self.sched.begin_external_wait(self.id)
    }
    /// Readquire o token DEPOIS de acordar do recurso externo. Ver
    /// [`Scheduler::end_external_wait`].
    pub fn end_external_wait(&self) -> ExternalWaitOutcome {
        self.sched.end_external_wait(self.id)
    }
    pub fn spawn<F>(&self, f: F) -> Result<(), String>
    where
        F: FnOnce(Ctx) + Send + 'static,
    {
        let id = Scheduler::spawn(&self.sched, f)?;
        self.sched.publish(id);
        Ok(())
    }
}

/// `Err` (E0575) nos alvos que só correm `main`.
pub(crate) fn no_tasks() -> Result<(), String> {
    ayize_target::host_supports(ayize_target::Feature::Tasks)
        .map_err(|e| crate::codes::err(crate::codes::Code::E0575, e))
}

/// Explica porque é que o SO recusou criar uma OS-thread do avaliador (tarefa
/// `spawn`, worker de `parallel.map`, `spawn go`), com a causa e o remédio.
///
/// Antes dizia sempre "raise `ulimit -v`", mas o caso comum é outro: o `EAGAIN`
/// (`WouldBlock`) do tecto de threads por processo — no macOS
/// `kern.num_taskthreads` (6144): 10 000 tarefas vivas falham, e subir a memória
/// virtual não muda nada. Só o `ENOMEM` é falta de espaço para a stack.
pub(crate) fn thread_spawn_failure(e: &std::io::Error) -> String {
    let stack_mib = crate::eval::EVAL_STACK / (1024 * 1024);
    match e.kind() {
        std::io::ErrorKind::WouldBlock => format!(
            "the operating system refused another thread ({e}): the per-process thread \
             limit was reached (macOS: `sysctl kern.num_taskthreads`; Linux: `ulimit -u`, \
             `kernel.threads-max`). Each live task is one OS thread, so keep fewer alive \
             at the same time, e.g. a fixed pool of workers reading from a channel"
        ),
        std::io::ErrorKind::OutOfMemory => format!(
            "not enough address space for the thread's stack ({e}): each one reserves \
             {stack_mib} MiB (virtual). Raise `ulimit -v`, or keep fewer tasks alive at the same time"
        ),
        _ => format!("the operating system refused another thread ({e})"),
    }
}

/// Resultado do protocolo de espera externa (liberta-token / readquire-token).
#[derive(Debug, PartialEq, Eq)]
pub enum ExternalWaitOutcome {
    /// `begin`: token libertado — é seguro bloquear a thread no recurso externo.
    /// `end`: token readquirido — a tarefa volta a ser a única a correr.
    Proceed,
    /// O escalonador abortou (deadlock/shutdown) — a tarefa deve desistir.
    Shutdown,
}

impl Scheduler {
    /// Corre `main` como tarefa 0 e espera por ela: na thread atual (`threads`), ou numa corrotina,
    /// com a thread atual parada até ela acabar (`green`). Por isso `main` não precisa de ser `Send`
    /// e pode devolver um valor com `Rc`. `Err` se a **própria `main`** deadlockou, ou se o SO
    /// recusou a stack ou a thread dela (E0575, só `green`).
    pub fn run<F, R>(main: F) -> Result<R, String>
    where
        F: FnOnce(Ctx) -> R,
    {
        Self::run_checked(main).map(|(r, _)| r)
    }

    /// Como [`run`], mas devolve também quantas tarefas filhas falharam (erro não
    /// tratado ou pânico do interpretador) ATÉ `main` terminar — para o chamador não
    /// sair com sucesso.
    ///
    /// Quando `main` termina, o programa termina (como no Go): as tarefas ainda vivas
    /// são abandonadas, não esperadas. Antes, o escalonador passava-lhes o token e
    /// fazia `join` de todas — uma tarefa com um laço infinito pendurava o processo
    /// para sempre depois de `main` acabar (auditoria 2026-12). As tarefas paradas
    /// acordam com `shutdown` e saem; uma que esteja numa chamada bloqueante externa
    /// (sleep, I/O) sai ao voltar dela.
    pub fn run_checked<F, R>(main: F) -> Result<(R, usize), String>
    where
        F: FnOnce(Ctx) -> R,
    {
        Self::run_checked_with(Backend::from_env(), main)
    }

    /// Como [`run`], com um backend escolhido (para os testes correrem os dois).
    pub fn run_with<F, R>(backend: Backend, main: F) -> Result<R, String>
    where
        F: FnOnce(Ctx) -> R,
    {
        Self::run_checked_with(backend, main).map(|(r, _)| r)
    }

    /// Como [`run_checked`], com um backend escolhido.
    pub fn run_checked_with<F, R>(backend: Backend, main: F) -> Result<(R, usize), String>
    where
        F: FnOnce(Ctx) -> R,
    {
        Self::run_procs(backend, procs_from_env(), main)
    }

    /// Como [`run_checked_with`], com o número de tarefas simultâneas escolhido.
    pub fn run_procs<F, R>(backend: Backend, procs: usize, main: F) -> Result<(R, usize), String>
    where
        F: FnOnce(Ctx) -> R,
    {
        // Parar num breakpoint tem de parar o programa todo (ver `debug`), e isso é haver um só lugar.
        let procs = if crate::debug::enabled() { 1 } else { procs };
        if procs > 1 {
            crate::mem::going_parallel();
        }
        let mut tasks = BTreeMap::new();
        tasks.insert(0, Wait::None);
        let mut cvs = BTreeMap::new();
        if backend != Backend::Green {
            cvs.insert(0, Arc::new(Condvar::new())); // no `green`, como as tarefas (ver `spawn`)
        }
        let sched = Arc::new_cyclic(|me| Scheduler {
            backend,
            me: me.clone(),
            inner: Mutex::new(Sched {
                current: 0,
                procs,
                running: BTreeSet::from([0]),
                newborn: BTreeSet::new(),
                ready: Ready::default(),
                candidates: Ids::default(),
                #[cfg(test)]
                looked: 0,
                tasks,
                next_id: 1,
                spawned: 0,
                switches: 0,
                externals: 0,
                chans: Vec::new(),
                free_slots: BTreeSet::new(),
                shutdown: false,
                cvs,
                returning: BTreeSet::new(),
                main_exited: false,
                green: crate::green::GreenPool::default(),
                driver_cv: Arc::new(Condvar::new()),
                timers: BTreeMap::new(),
                timer_seq: 0,
                timer_cv: Arc::new(Condvar::new()),
                timer_thread: false,
                sources: Vec::new(),
                stops: BTreeMap::new(),
                interrupted: BTreeMap::new(),
                shielded: BTreeSet::new(),
                sleepers: BTreeMap::new(),
                handled: BTreeSet::new(),
                scopes: BTreeMap::new(),
                next_scope: 0,
                deferring: BTreeMap::new(),
                wake_queues: false,
                draining: BTreeMap::new(),
            }),
            freed: Arc::new(Mutex::new(Vec::new())),
            failures: AtomicUsize::new(0),
        });

        // A tarefa 0 já detém o token (current == 0): corre já.
        let r = match backend {
            Backend::Green => crate::green::run_main(&sched, main)?,
            Backend::Threads => crate::task_ctx::enter_here(|| main(Ctx { sched: sched.clone(), id: 0 })),
        };
        let main_deadlocked = {
            let mut g = sched.lock();
            // deadlock que afetou a própria main (vs. abandono das filhas após main sair)
            let dl = g.shutdown;
            g.main_exited = true;
            g.remove(0);
            g.current = NOBODY;
            g.shut_down();
            // As corrotinas que ficaram suspensas são abandonadas (como as threads no
            // backend `threads`); a memória delas larga-se noutra thread.
            crate::green::reap(std::mem::take(&mut g.green.parked));
            dl
        };

        if main_deadlocked {
            Err(crate::codes::err(
                crate::codes::Code::E0576,
                "the main task is blocked with no progress",
            ))
        } else {
            Ok((r, sched.failures.load(Ordering::SeqCst)))
        }
    }

    /// As contagens de tarefas de `runtime.stats()`.
    pub(crate) fn counts(&self) -> TaskCounts {
        let g = self.lock();
        TaskCounts { live: g.tasks.len() as u64, spawned: g.spawned, switches: g.switches }
    }

    /// `true` se `main` já terminou (ver [`Ctx::main_exited`]).
    pub fn main_exited(&self) -> bool {
        self.lock().main_exited
    }

    /// Regista que uma tarefa filha falhou (ver `failures`).
    pub fn record_failure(&self) {
        self.failures.fetch_add(1, Ordering::SeqCst);
    }

    /// Adquire o lock do estado, **recuperando** se estiver envenenado por um pânico
    /// de outra tarefa. Uma tarefa em pânico não deve abortar o processo inteiro: o
    /// cleanup (`FinishGuard`) tem de conseguir libertar o token na mesma.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Sched> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_chan(&self, cap: usize) -> ChanRef {
        // cap 0 = unbuffered (rendezvous); >0 = buffer dessa dimensão.
        let fresh = Channel { buf: VecDeque::new(), cap, closed: false, recv_waiters: 0, delivered: 0, waiting: Waiting::default() };
        let (id, garbage) = {
            let mut g = self.lock();
            // Ordem de locks `inner` → `freed` (o `Drop` de um handle só toca em `freed`).
            let died = std::mem::take(&mut *lock_free(&self.freed));
            g.free_slots.extend(died);
            match g.free_slots.pop_first() {
                Some(id) => (id, Some(std::mem::replace(&mut g.chans[id], fresh))),
                None => {
                    g.chans.push(fresh);
                    (g.chans.len() - 1, None)
                }
            }
        };
        // O canal antigo pode ainda ter mensagens no buffer (ninguém as podia ler) com
        // OUTROS handles lá dentro: larga-o FORA do lock — esses handles devolvem os seus
        // ids à `freed` (reciclados no próximo `new_chan`).
        drop(garbage);
        ChanRef(Arc::new(ChanSlot { id, freed: Arc::downgrade(&self.freed) }))
    }

    /// Regista um temporizador: daqui a `after`, aplica `action` ao canal `ch`. Arranca a
    /// thread dos temporizadores na primeira vez. `Err` (com a causa) se o SO a recusar.
    pub fn add_timer(self: &Arc<Self>, after: std::time::Duration, ch: ChanRef, action: TimerAction) -> Result<(), String> {
        let mut g = self.lock();
        self.insert_timer(&mut g, after, Timer { ch: Some(ch), action }).map(drop)
    }

    /// [`Self::add_timer`] com o lock já na mão; devolve a chave do temporizador.
    fn insert_timer(self: &Arc<Self>, g: &mut Sched, after: std::time::Duration, timer: Timer) -> Result<(std::time::Instant, u64), String> {
        if !g.timer_thread {
            no_tasks()?;
            let s = self.clone();
            std::thread::Builder::new()
                .name("ayize-timers".into())
                .spawn(move || s.timer_loop())
                .map_err(|e| format!("{}: cannot start the timer thread: {}", crate::codes::Code::E0575.as_str(), thread_spawn_failure(&e)))?;
            g.timer_thread = true;
        }
        let when = std::time::Instant::now() + after;
        let seq = g.timer_seq;
        g.timer_seq += 1;
        g.timers.insert((when, seq), timer);
        g.timer_cv.notify_all(); // o próximo prazo pode ter mudado
        Ok((when, seq))
    }

    /// Abre um `task.scope` na tarefa `owner`, com prazo opcional.
    pub fn scope_open(self: &Arc<Self>, owner: usize, timeout: Option<std::time::Duration>) -> Result<u64, String> {
        let mut g = self.lock();
        let id = g.next_scope;
        g.next_scope += 1;
        let timer = match timeout {
            Some(after) => Some(self.insert_timer(&mut g, after, Timer { ch: None, action: TimerAction::StopScope(id) })?),
            None => None,
        };
        g.scopes.insert(id, ScopeRec { owner, children: BTreeSet::new(), stopped: None, timer });
        Ok(id)
    }

    /// Fecha o scope: retira o prazo e o pedido de paragem do corpo. Devolve porque é que ele parou.
    pub fn scope_close(&self, id: u64) -> Option<Stop> {
        let mut g = self.lock();
        let s = g.scopes.remove(&id)?;
        if let Some(key) = s.timer {
            g.timers.remove(&key);
        }
        if let Some(reqs) = g.stops.get_mut(&s.owner) {
            reqs.retain(|r| r.scope != Some(id));
            if reqs.is_empty() {
                g.stops.remove(&s.owner);
            }
        }
        s.stopped
    }

    /// Manda parar o scope; `false` se já estava a parar.
    pub fn scope_stop(&self, id: u64, why: Stop) -> bool {
        let mut g = self.lock();
        let first = g.stop_scope(id, why);
        self.changed(&mut g);
        Self::wake_queues(g);
        first
    }

    /// Larga o lock e, se um pedido de paragem apanhou alguém numa espera externa, acorda as filas.
    fn wake_queues(mut g: MutexGuard<'_, Sched>) {
        let wake = std::mem::take(&mut g.wake_queues);
        drop(g);
        if wake {
            crate::queue::wake_all();
        }
    }

    /// O scope ainda aceita filhas? `Err(Some(_))` se está a parar, `Err(None)` se já acabou.
    pub fn scope_state(&self, id: u64) -> Result<(), Option<Stop>> {
        match self.lock().scopes.get(&id) {
            None => Err(None),
            Some(s) => s.stopped.map_or(Ok(()), |why| Err(Some(why))),
        }
    }

    /// A tarefa `child` tem handle e, com `scope`, é filha dele.
    pub fn adopt(&self, child: usize, scope: Option<u64>) {
        let mut g = self.lock();
        g.handled.insert(child);
        if let Some(s) = scope.and_then(|id| g.scopes.get_mut(&id)) {
            s.children.insert(child);
            // O prazo pode ter passado entre a criação da tarefa e agora: esta filha não estava na
            // lista, e sem o pedido o scope esperava por ela até ao fim.
            if let Some(why) = s.stopped {
                g.request_stop(child, None, why);
            }
        }
    }

    /// A filha `child` acabou.
    pub fn scope_leave(&self, id: u64, child: usize) {
        if let Some(s) = self.lock().scopes.get_mut(&id) {
            s.children.remove(&child);
        }
    }

    /// `t.cancel()`.
    pub fn cancel_task(&self, t: usize) {
        let mut g = self.lock();
        g.request_stop(t, None, Stop::Cancelled);
        self.changed(&mut g);
        Self::wake_queues(g);
    }

    /// A thread dos temporizadores: dorme até ao prazo mais próximo, dispara os que
    /// venceram (por prazo e ordem de criação — determinista entre si) e, se o token
    /// estava livre, entrega-o. Sai quando o escalonador pára.
    fn timer_loop(self: Arc<Self>) {
        let mut g = self.lock();
        let cv = g.timer_cv.clone();
        loop {
            if g.shutdown {
                return;
            }
            let now = std::time::Instant::now();
            let mut fired = false;
            while let Some(entry) = g.timers.first_entry() {
                if entry.key().0 > now {
                    break;
                }
                let (when, _) = *entry.key();
                let t = entry.remove();
                g.fire(when, t);
                fired = true;
            }
            if fired {
                self.kick(&mut g);
                Self::wake_queues(g);
                g = self.lock();
                continue;
            }
            g = match g.timers.keys().next().map(|(when, _)| *when) {
                Some(when) => cv.wait_timeout(g, when.saturating_duration_since(now)).unwrap_or_else(|e| e.into_inner()).0,
                None => cv.wait(g).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// Regista um canal que algo fora do programa alimenta (`os.signal`, máscara dos sinais)
    /// ou fecha (o `done()` de um contexto de sinais, máscara 0) — ver `Sched::sources`.
    pub fn add_source(&self, ch: ChanRef, mask: u32) {
        let mut g = self.lock();
        g.sources.retain(|(c, _)| Arc::strong_count(&c.0) > 1);
        g.sources.push((ch, mask));
    }

    /// Um sinal chegou para o canal `ch` (de um `os.signal`): deposita `name` sem bloquear
    /// (com o buffer cheio, junta-se aos que lá estão, como no Go). Devolve `false` se o canal
    /// já não interessa a ninguém (fechado, ou só referido por este registo e por `ch`) — o
    /// subscritor sai, e um sinal sem subscritores faz o que faria sem nós.
    pub fn deliver_to(&self, ch: &ChanRef, name: &str) -> bool {
        let mut g = self.lock();
        if g.shutdown {
            return false;
        }
        let id = ch.id();
        let ours = 1 + g.sources.iter().filter(|(c, _)| c.id() == id).count();
        if Arc::strong_count(&ch.0) <= ours {
            return false;
        }
        let Some(c) = g.chans.get_mut(id) else { return false };
        if c.closed {
            return false;
        }
        if c.buf.len() < c.accept_cap() {
            c.buf.push_back(OwnedValue::Str(name.to_string()));
        }
        g.touch(id);
        self.kick(&mut g);
        true
    }

    /// Fecha o canal `ch` a partir de fora de uma tarefa (o `cancel()` de um contexto chama
    /// isto pelo `on_cancel`): quem espera nele recebe `nil`. Idempotente.
    pub fn close_from_outside(&self, ch: usize) {
        let mut g = self.lock();
        let Some(c) = g.chans.get_mut(ch) else { return };
        if !c.closed {
            c.closed = true;
            if c.buf.is_empty() {
                c.buf = VecDeque::new();
            }
        }
        g.touch(ch);
        self.kick(&mut g);
    }

    /// Nº de slots do registo de canais (vivos + livres) — para os testes de regressão
    /// que verificam que o registo fica limitado pelo pico de canais vivos.
    pub fn chan_slots(&self) -> usize {
        self.lock().chans.len()
    }

    /// Cria uma tarefa e devolve o id dela. Só começa a correr quando quem a cria ceder o token.
    pub fn spawn<F>(sched: &Arc<Scheduler>, f: F) -> Result<usize, String>
    where
        F: FnOnce(Ctx) + Send + 'static,
    {
        no_tasks()?;
        let id = {
            let mut g = sched.lock();
            let id = g.next_id;
            g.next_id += 1;
            g.spawned += 1;
            g.tasks.insert(id, Wait::None);
            if g.procs > 1 {
                g.newborn.insert(id);
            } else {
                g.candidates.insert(id);
            }
            // O `Condvar` existe ANTES da thread: um `give_token(id)` que venha antes de ela
            // chegar a dormir não se perde (ela verifica `current` sob o lock antes de esperar).
            // Uma corrotina `green` não dorme num `Condvar` (suspende-se), salvo numa chamada
            // bloqueante, e aí o `cv_of` cria-o sob o mesmo lock antes de ela esperar.
            if sched.backend != Backend::Green {
                g.cvs.insert(id, Arc::new(Condvar::new()));
            }
            id
        };
        if sched.backend == Backend::Green {
            return Self::spawn_green(sched, id, Box::new(f)).map(|()| id);
        }
        let s = sched.clone();
        // Stack GRANDE (como as workers do parallel.rs): a tarefa corre o avaliador
        // completo, e o MAX_CALL_DEPTH (10.000) está calibrado para uma stack larga —
        // com a stack default de ~2MiB, recursão legal em main() ABORTAVA o processo
        // dentro de um spawn (o E0522 nunca disparava; stack overflow não faz unwind).
        // É reserva virtual (commit preguiçoso) — o custo real é o que a recursão usar.
        let spawned = std::thread::Builder::new()
            .stack_size(crate::eval::EVAL_STACK)
            .spawn(move || {
                {
                    let mut g = s.lock();
                    let cv = g.cv_of(id);
                    while !g.holds(id) && !g.shutdown {
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    if g.shutdown {
                        // nunca chegou a correr: sai do mapa sem tocar no token.
                        g.remove(id);
                        return;
                    }
                }
                // Garante `finish(id)` mesmo se `f` entrar em pânico (um bug do
                // interpretador não pode deixar o token preso → evita um hang).
                let _fin = FinishGuard { sched: s.clone(), id };
                crate::task_ctx::enter_here(|| f(Ctx { sched: s.clone(), id }));
            });
        match spawned {
            // O `JoinHandle` é largado já (thread *detached*): ver `FinishGuard`.
            Ok(_detached) => Ok(id),
            Err(e) => {
                // Falha do SO (ulimit -v, exaustão de threads): ERRO com a causa
                // raiz — antes era um `.expect` que se apresentava como
                // "[E0500] internal interpreter error", uma mentira sobre um
                // limite de ambiente. Liberta o slot reservado (senão o
                // escalonador esperaria para sempre por uma tarefa que não existe)
                // SEM mexer no token, que continua com quem chamou `spawn`.
                sched.lock().spawn_refused(id);
                // Só para o `spawn` (não `parallel.map`/`spawn go`): o backend `green` não
                // usa uma thread por tarefa, por isso o tecto de threads deixa de existir.
                let green_hint = if e.kind() == std::io::ErrorKind::WouldBlock {
                    "; or run without `AYIZE_SCHED=threads`: by default tasks are not OS threads"
                } else {
                    ""
                };
                Err(format!(
                    "{}: cannot create the `spawn` task: {}{green_hint}",
                    crate::codes::Code::E0575.as_str(),
                    thread_spawn_failure(&e)
                ))
            }
        }
    }

    /// A tarefa `id`, criada por [`Self::spawn`], já pode correr: quem a criou acabou de a registar.
    /// Com um só lugar não é preciso, porque ela só corre quando quem a cria ceder o token.
    pub fn publish(&self, id: usize) {
        let mut g = self.lock();
        if g.newborn.remove(&id) {
            g.ready.push(id);
            self.changed(&mut g);
        }
    }

    /// Com `procs > 1`: o estado mudou e quem o mudou continua a correr. Dá os lugares livres.
    fn changed(&self, g: &mut Sched) {
        if g.procs > 1 {
            g.dispatch();
            self.wake_drivers(g, 0);
        }
    }

    /// `procs > 1`, backend `green`: garante um driver a caminho para cada corrotina suspensa que tem
    /// lugar. `spare`: quantas o próprio driver de quem chama vai retomar (1 se se vai suspender).
    pub(crate) fn wake_drivers(&self, g: &mut Sched, spare: usize) {
        if self.backend != Backend::Green || g.shutdown {
            return;
        }
        let waiting = g.running.iter().filter(|t| g.green.parked.contains_key(t)).count();
        let need = waiting.saturating_sub(spare + g.green.waking);
        if need > 0 {
            if let Some(me) = self.me.upgrade() {
                (0..need).for_each(|_| crate::green::ensure_driver(&me, g));
            }
        }
    }

    /// `spawn` no backend `green`: a tarefa é uma corrotina, que começa a correr quando um
    /// driver a retomar (quando o token lhe chegar). Não há thread nem tecto de threads; só
    /// falha se não houver memória virtual para a stack.
    fn spawn_green(sched: &Arc<Scheduler>, id: usize, f: Box<dyn FnOnce(Ctx) + Send>) -> Result<(), String> {
        // A stack nova e a corrotina (um `mmap`, e a primeira escrita na stack, que é uma
        // falta de página) fazem-se FORA do mutex: com ele, os drivers que largam
        // corrotinas terminadas esperavam por isto. Ninguém pode retomar a tarefa antes
        // de ela estar em `parked`: quem a cria tem o token até lá.
        let pooled = sched.lock().green.pooled_stack();
        match pooled.map_or_else(crate::green::new_stack, Ok) {
            Ok(stack) => {
                let co = crate::green::new_task(stack, sched.clone(), id, f);
                sched.lock().green.parked.insert(id, co); // só pode ter lugar depois do `publish`
                Ok(())
            }
            Err(e) => {
                sched.lock().spawn_refused(id);
                Err(format!(
                    "{}: cannot create the `spawn` task: {}",
                    crate::codes::Code::E0575.as_str(),
                    crate::green::stack_refused_msg(&e)
                ))
            }
        }
    }

    /// `Sched::kick` vindo de fora de uma tarefa (temporizadores, sinais, `cancel()`): no
    /// backend `green`, a tarefa que recebe o token pode ser uma corrotina suspensa, que não
    /// dorme num `Condvar`, por isso é preciso um driver que a retome.
    fn kick(&self, g: &mut Sched) {
        g.kick();
        if g.procs > 1 {
            return self.wake_drivers(g, 0);
        }
        self.wake_driver_for_current(g);
    }

    /// No backend `green`, se o token acabou de ir para uma corrotina suspensa e quem o
    /// passou não vai voltar a um driver (uma tarefa que entra numa chamada bloqueante, ou
    /// alguém de fora), garante que algum driver a retoma.
    fn wake_driver_for_current(&self, g: &mut Sched) {
        if g.procs > 1 {
            return self.wake_drivers(g, 0);
        }
        if self.backend == Backend::Green && g.green.parked.contains_key(&g.current) {
            if let Some(me) = self.me.upgrade() {
                crate::green::ensure_driver(&me, g);
            }
        }
    }

    fn send(&self, me: usize, ch: usize, v: OwnedValue) -> bool {
        let mut g = self.lock();
        // Defensivo: um id de canal inválido (impossível a partir de código do
        // utilizador — viajam como `OwnedValue::Chan` cunhados por `new_chan`) não
        // entra em pânico/abort; falha como um canal fechado.
        if ch >= g.chans.len() {
            return false;
        }
        if g.must_stop(me, StopAt::Op) {
            return false;
        }
        loop {
            if g.shutdown || g.chans[ch].closed {
                return false;
            }
            if g.chans[ch].buf.len() < g.chans[ch].accept_cap() {
                g.chans[ch].buf.push_back(v);
                g.touch(ch);
                // Canal **unbuffered** (rendezvous): o `send` só conclui quando a
                // mensagem é recebida — espera que o buffer esvazie (ou feche/aborte).
                if g.chans[ch].cap == 0 {
                    let (_g, ok) = self.rendezvous_wait(g, me, ch);
                    return ok;
                }
                self.changed(&mut g);
                return true;
            }
            if g.must_stop(me, StopAt::Block) {
                return false;
            }
            g.set_wait(me, Wait::Send(ch));
            let (ng, ok) = self.switch(g, me);
            g = ng;
            if !ok {
                return false;
            }
        }
    }

    fn recv(&self, me: usize, ch: usize) -> Option<OwnedValue> {
        let mut g = self.lock();
        if ch >= g.chans.len() {
            return None; // canal inválido → como fechado (defensivo, ver `send`)
        }
        if g.must_stop(me, StopAt::Op) {
            return None;
        }
        loop {
            if g.shutdown {
                return None;
            }
            if let Some(v) = g.chans[ch].pop() {
                let c = &mut g.chans[ch];
                if c.closed && c.buf.is_empty() {
                    c.buf = VecDeque::new(); // fechado e drenado: devolve a memória do buffer
                }
                g.touch(ch);
                self.changed(&mut g);
                return Some(v);
            }
            if g.chans[ch].closed {
                return None;
            }
            if g.must_stop(me, StopAt::Block) {
                return None;
            }
            g.set_wait(me, Wait::Recv(ch));
            let (ng, ok) = self.switch(g, me);
            g = ng;
            if !ok {
                return None;
            }
        }
    }

    /// Devolve `false` se o canal JÁ estava fechado — fechar duas vezes é um bug do
    /// programa (no Go, `panic: close of closed channel`); aqui vira um erro-valor.
    fn close(&self, ch: usize) -> bool {
        let mut g = self.lock();
        if ch >= g.chans.len() {
            return true; // canal inválido → no-op (defensivo, ver `send`)
        }
        if g.chans[ch].closed {
            return false;
        }
        g.chans[ch].closed = true;
        g.touch(ch);
        if g.chans[ch].buf.is_empty() {
            g.chans[ch].buf = VecDeque::new(); // nada por ler: liberta já o buffer
        }
        // Sem notificação: quem espera neste canal só volta a correr quando o round-robin
        // lhe passar o token (`give_token`) — mudar o canal não acorda ninguém.
        self.changed(&mut g);
        true
    }

    fn finish(&self, me: usize) {
        crate::trace::ended(me);
        let mut g = self.lock();
        g.remove(me);
        if g.shutdown {
            // abandonada (main terminou) ou deadlock: as outras já foram acordadas.
            return;
        }
        if g.procs > 1 {
            // Uma corrotina que termina volta ao driver, que retoma a seguinte.
            g.kick();
            self.wake_drivers(&mut g, usize::from(crate::task_ctx::yielder() != 0));
            return;
        }
        match g.pick_next(me) {
            Some(n) => g.give_token(n),
            None => {
                // Nenhuma executável: se restam tarefas por terminar, é deadlock —
                // EXCETO se alguma espera num recurso externo (`Wait::External`): um
                // push de fora pode reanimá-la; o token fica NOBODY para ela o agarrar.
                g.give_token(NOBODY);
                if !g.tasks.is_empty() && !g.external_exists() {
                    g.give_up(NOBODY);
                }
            }
        }
    }

    /// Após depositar numa fila **unbuffered** (cap 0), completa o rendezvous:
    /// bloqueia em `Wait::Rendezvous` até a mensagem ser recebida
    /// ou o canal fechar. `false` se o escalonador abortou (deadlock/shutdown).
    /// Fonte única de verdade partilhada por `send` e por `do_select` (sem divergência).
    fn rendezvous_wait<'a>(
        &'a self,
        mut g: MutexGuard<'a, Sched>,
        me: usize,
        ch: usize,
    ) -> (MutexGuard<'a, Sched>, bool) {
        let ticket = g.chans[ch].ticket();
        loop {
            if g.shutdown {
                return (g, false);
            }
            if g.chans[ch].delivered >= ticket || g.chans[ch].closed {
                return (g, true);
            }
            // A mensagem fica no canal: já não se sabe se é a nossa ou a de outro emissor.
            if g.must_stop(me, StopAt::Block) {
                return (g, false);
            }
            g.set_wait(me, Wait::Rendezvous(ch, ticket));
            let (ng, ok) = self.switch(g, me);
            g = ng;
            if !ok {
                return (g, false);
            }
        }
    }

    /// Cede o token à próxima tarefa executável e espera até voltar a ser a nossa
    /// vez. Recebe e devolve o guard (o `Condvar::wait` consome-o). `false` se
    /// entretanto houve shutdown.
    fn switch<'a>(
        &'a self,
        mut g: MutexGuard<'a, Sched>,
        me: usize,
    ) -> (MutexGuard<'a, Sched>, bool) {
        if g.procs > 1 {
            g.running.remove(&me);
            g.kick();
            if g.shutdown {
                return (g, false);
            }
            g = self.park(g, me);
            g.set_wait(me, Wait::None);
            if g.stopping(me) {
                self.changed(&mut g); // vai desistir: o que lhe estava reservado fica para outra
            }
            let ok = !g.shutdown;
            return (g, ok);
        }
        match g.pick_next(me) {
            Some(n) => g.give_token(n),
            None => {
                // Ninguém executável. Se alguma tarefa espera num recurso externo
                // (`Wait::External`), NÃO é deadlock: um push de fora pode reanimá-la
                // e ela pode, por sua vez, desbloquear-nos (ex.: enviar no canal em
                // que esperamos). Token fica NOBODY; esperamos como as outras.
                if g.external_exists() {
                    g.give_token(NOBODY);
                } else if !g.give_up(me) {
                    return (g, false);
                }
            }
        }
        g = self.park(g, me);
        g.set_wait(me, Wait::None);
        if g.shutdown {
            return (g, false);
        }
        (g, true)
    }

    /// Preempção cooperativa: se houver OUTRA tarefa executável, passa-lhe o token e
    /// espera pela sua vez (round-robin determinista); se não houver, continua já.
    /// Nunca declara deadlock (quem cede está executável). `false` se houve shutdown.
    fn yield_now(&self, me: usize) -> bool {
        let mut g = self.lock();
        if g.shutdown {
            return false;
        }
        if !g.holds(me) {
            // Não detém o token (ex.: voltou de uma espera externa depois de um
            // shutdown) — nada a ceder.
            return !g.shutdown;
        }
        if g.must_stop(me, StopAt::Yield) {
            return false;
        }
        if g.procs > 1 {
            // Só cede se alguém espera por um lugar e não há nenhum livre.
            g.dispatch();
            if g.running.len() < g.procs || g.ready.is_empty() {
                self.wake_drivers(&mut g, 0);
                return true;
            }
            g.running.remove(&me);
            g.ready.push(me); // depois de quem já esperava
            g.dispatch();
            if g.holds(me) {
                return true;
            }
            g = self.park(g, me);
            return !g.shutdown;
        }
        let Some(n) = g.pick_next(me) else {
            return true;
        };
        g.candidates.insert(me); // continua a poder correr
        g.give_token(n);
        g = self.park(g, me);
        !g.shutdown
    }

    /// Liberta o token ANTES de a tarefa bloquear num recurso EXTERNO (condvar de
    /// uma `queue`, um `sleep`, I/O). A tarefa fica `Wait::External` (não-executável:
    /// quem a acorda é o recurso, não o escalonador) e o token passa à próxima
    /// executável — ou fica NOBODY se não houver nenhuma (nunca shutdown aqui: o
    /// evento externo que esperamos é, por definição, um futuro possível). Bloquear a
    /// thread segurando o token deixaria as outras tarefas sem nunca correr.
    pub fn begin_external_wait(&self, me: usize) -> ExternalWaitOutcome {
        crate::profile::flush();
        let mut g = self.lock();
        if g.shutdown {
            return ExternalWaitOutcome::Shutdown;
        }
        g.set_wait(me, Wait::External);
        if g.procs > 1 {
            g.running.remove(&me);
            self.changed(&mut g);
            return ExternalWaitOutcome::Proceed;
        }
        let next = g.pick_next(me).unwrap_or(NOBODY);
        g.give_token(next);
        // A tarefa vai bloquear nesta thread (seja ou não uma corrotina): não volta a
        // um driver, por isso outro tem de retomar quem recebeu o token.
        self.wake_driver_for_current(&mut g);
        ExternalWaitOutcome::Proceed
    }

    /// Readquire o token DEPOIS de a tarefa acordar do recurso externo: volta a
    /// `Wait::None` (executável) e espera a sua vez — agarra o token se estiver
    /// NOBODY (todas as outras terminadas/externas), ou espera que o round-robin
    /// lho entregue. Com vários regressos simultâneos a um token NOBODY, ganha o
    /// primeiro a adquirir o lock (a ordem dos DADOS já foi decidida pelo mutex da
    /// própria fila; isto só ordena a retoma de execução).
    pub fn end_external_wait(&self, me: usize) -> ExternalWaitOutcome {
        let mut g = self.lock();
        g.set_wait(me, Wait::None);
        let cv = g.cv_of(me);
        if g.procs > 1 {
            self.changed(&mut g);
        } else {
            g.candidates.insert(me);
            g.returning.insert(me);
        }
        let out = loop {
            if g.shutdown {
                break ExternalWaitOutcome::Shutdown;
            }
            if g.procs == 1 && g.current == NOBODY {
                g.switches += 1;
                g.current = me; // agarra o token livre: ninguém mais o espera
                break ExternalWaitOutcome::Proceed;
            }
            if g.holds(me) {
                break ExternalWaitOutcome::Proceed;
            }
            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
        };
        g.returning.remove(&me);
        drop(g);
        crate::profile::resume();
        crate::trace::run(me);
        out
    }

    /// Espera até a tarefa `me` voltar a ter o token (ou haver `shutdown`).
    ///
    /// No backend `green`, uma corrotina não dorme na OS-thread: suspende-se e volta ao
    /// seu driver, que retoma logo quem tem o token.
    fn park<'a>(&'a self, g: MutexGuard<'a, Sched>, me: usize) -> MutexGuard<'a, Sched> {
        let yielder = crate::task_ctx::yielder();
        crate::profile::flush();
        if crate::trace::on() {
            crate::trace::park(me, g.tasks.get(&me).map_or("yield", Wait::reason));
        }
        let g = if yielder != 0 {
            self.park_green(g, me, yielder)
        } else {
            self.park_thread(g, me)
        };
        crate::profile::resume();
        crate::trace::run(me);
        g
    }

    /// `park` de uma corrotina (backend `green`).
    ///
    /// PORQUÊ fora do `park`: este frame fica na stack da corrotina durante toda a
    /// suspensão, e o `park` com os dois ramos inlinados tinha ~1 KiB (AEP-0029).
    #[inline(never)]
    fn park_green<'a>(&'a self, mut g: MutexGuard<'a, Sched>, me: usize, yielder: usize) -> MutexGuard<'a, Sched> {
        while !g.holds(me) && !g.shutdown {
            // O driver devolve esta corrotina a `parked` depois de ela se suspender,
            // e retoma-a (ele ou outro) quando `current == me`.
            drop(g);
            crate::green::suspend(yielder);
            g = self.lock();
        }
        if g.procs > 1 {
            // Pode não se ter chegado a suspender (voltou a ter lugar antes): outra que contava com
            // este driver precisa de um.
            self.wake_drivers(&mut g, 0);
        }
        g
    }

    /// `park` de uma tarefa com OS-thread própria (backend `threads`). Fora
    /// do `park` pela mesma razão do [`Self::park_green`]: inlinado, o frame dele ficava na
    /// stack das corrotinas.
    #[inline(never)]
    fn park_thread<'a>(&'a self, mut g: MutexGuard<'a, Sched>, me: usize) -> MutexGuard<'a, Sched> {
        let cv = g.cv_of(me);
        while !g.holds(me) && !g.shutdown {
            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g
    }

    /// A tarefa `t` pode avançar: a sua espera está pronta, ou tem de a abandonar.
    fn can_run(g: &Sched, t: usize, w: &Wait) -> bool {
        Self::runnable(g, w) || (g.stopping(t) && *w != Wait::External && !g.shielded.contains(&t))
    }

    fn runnable(g: &Sched, w: &Wait) -> bool {
        // Prontidão de recv/send está centralizada em `Channel::recv_ready`/`send_ready`
        // (uma só verdade, partilhada com `do_select`).
        match w {
            Wait::None => true,
            Wait::Recv(ch) => g.chans[*ch].recv_ready(),
            Wait::Send(ch) => g.chans[*ch].send_ready(),
            Wait::Rendezvous(ch, ticket) => g.chans[*ch].delivered >= *ticket || g.chans[*ch].closed,
            Wait::Select(ops) => ops.iter().any(|o| match o {
                SelWait::Recv(ch) => g.chans[*ch].recv_ready(),
                SelWait::Send(ch) => {
                    // receptores à espera, sem contar a própria tarefa (um `select`
                    // com recv E send no mesmo canal não se emparelha consigo mesmo).
                    let own = ops.iter().filter(|x| **x == SelWait::Recv(*ch)).count();
                    g.chans[*ch].select_send_ready(g.chans[*ch].recv_waiters.saturating_sub(own))
                }
            }),
            // Acordada pelo recurso externo, nunca pelo round-robin: readquire o
            // token via `end_external_wait`, não via `pick_next`.
            Wait::External => false,
        }
    }

    /// `select`: corre a 1ª operação pronta (ordem de fonte → determinista). Com
    /// `has_default`, devolve `Default` se nenhuma estiver pronta (não bloqueia);
    /// senão, bloqueia até alguma ficar pronta.
    fn do_select(&self, me: usize, ops: Vec<SelOp>, has_default: bool) -> SelResult {
        let mut g = self.lock();
        // Invariante (consistente com `send`/`recv`/`close`): todos os ids de canal são
        // válidos — cunhados por `new_chan`, viajam como `OwnedValue::Chan`. Tornamo-la
        // explícita para que nenhum `g.chans[ch]` abaixo possa indexar fora de limites.
        for op in &ops {
            let ch = match op {
                SelOp::Recv(ch) | SelOp::Send(ch, _) => *ch,
            };
            debug_assert!(ch < g.chans.len(), "select on invalid channel id {ch}");
            if ch >= g.chans.len() {
                return SelResult::Aborted;
            }
        }
        if g.must_stop(me, StopAt::Op) {
            return SelResult::Aborted;
        }
        loop {
            if g.shutdown {
                return SelResult::Aborted;
            }
            for (i, op) in ops.iter().enumerate() {
                match op {
                    SelOp::Recv(ch) => {
                        if let Some(v) = g.chans[*ch].pop() {
                            g.touch(*ch);
                            self.changed(&mut g);
                            return SelResult::Recv(i, Some(v));
                        }
                        if g.chans[*ch].closed {
                            return SelResult::Recv(i, None);
                        }
                    }
                    SelOp::Send(ch, v) => {
                        if g.chans[*ch].closed {
                            return SelResult::SendClosed(i);
                        }
                        // (aqui a própria tarefa está em `Wait::None`: os receptores
                        // contados são todos OUTRAS tarefas.)
                        let receivers = g.chans[*ch].recv_waiters;
                        if g.chans[*ch].select_send_ready(receivers) {
                            g.chans[*ch].buf.push_back(v.clone());
                            g.touch(*ch);
                            // Canal unbuffered: há um receptor à espera, que fica
                            // executável; completa o **rendezvous** (espera a receção),
                            // igual ao `c <- v` — mesma função (`rendezvous_wait`).
                            if g.chans[*ch].cap == 0 {
                                let (_g, ok) = self.rendezvous_wait(g, me, *ch);
                                return if ok { SelResult::Sent(i) } else { SelResult::Aborted };
                            }
                            self.changed(&mut g);
                            return SelResult::Sent(i);
                        }
                    }
                }
            }
            if has_default {
                return SelResult::Default;
            }
            let w = Wait::Select(
                ops.iter()
                    .map(|o| match o {
                        SelOp::Recv(ch) => SelWait::Recv(*ch),
                        SelOp::Send(ch, _) => SelWait::Send(*ch),
                    })
                    .collect(),
            );
            if g.must_stop(me, StopAt::Block) {
                return SelResult::Aborted;
            }
            g.set_wait(me, w);
            let (ng, ok) = self.switch(g, me);
            g = ng;
            if !ok {
                return SelResult::Aborted;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// E0575: o `EAGAIN` (tecto de threads) não pode mandar subir o `ulimit -v` —
    /// era o conselho errado (10 000 tarefas vivas no macOS batem em
    /// `kern.num_taskthreads`, não na memória). Só o `ENOMEM` fala da stack.
    #[test]
    fn e0575_nomeia_a_causa_real_da_recusa_da_thread() {
        let eagain = thread_spawn_failure(&std::io::Error::from(std::io::ErrorKind::WouldBlock));
        assert!(eagain.contains("thread limit"), "{eagain}");
        assert!(eagain.contains("kern.num_taskthreads") && eagain.contains("ulimit -u"), "{eagain}");
        assert!(!eagain.contains("ulimit -v"), "conselho errado para EAGAIN: {eagain}");

        let enomem = thread_spawn_failure(&std::io::Error::from(std::io::ErrorKind::OutOfMemory));
        assert!(enomem.contains("ulimit -v") && enomem.contains("MiB"), "{enomem}");
        assert!(!enomem.contains("thread limit"), "{enomem}");

        let other = thread_spawn_failure(&std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(!other.contains("ulimit"), "sem causa conhecida não se inventa remédio: {other}");
    }

    // ── backend `green` (AEP-0029 F2) ──

    /// Intercalação de 6 tarefas que cedem o token e trocam mensagens: a sequência que
    /// cada uma observa, num backend escolhido.
    fn intercalacao(backend: Backend) -> Vec<i64> {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        Scheduler::run_with(backend, move |ctx| {
            let ch = ctx.chan(0).leak();
            let done = ctx.chan(6).leak();
            for p in 0..6i64 {
                let o2 = o.clone();
                ctx.spawn(move |k| {
                    for i in 0..4 {
                        o2.lock().unwrap().push(p * 100 + i);
                        if p % 2 == 0 {
                            k.send(ch, OwnedValue::Int(p));
                        } else if let Some(OwnedValue::Int(v)) = k.recv(ch) {
                            o2.lock().unwrap().push(1000 + v);
                        }
                        k.yield_now();
                    }
                    k.send(done, OwnedValue::Nil);
                })
                .expect("spawn de teste");
            }
            for _ in 0..6 {
                ctx.recv(done);
            }
        })
        .unwrap();
        let v = out.lock().unwrap().clone();
        v
    }

    /// Invariante 2: a ordem de execução é decidida pelo `pick_next`, não pelo backend.
    /// O `green` tem de produzir exactamente a mesma intercalação que o `threads`, e sempre
    /// a mesma.
    #[test]
    fn green_intercala_exactamente_como_threads() {
        let threads = intercalacao(Backend::Threads);
        assert_eq!(threads.len(), 6 * 4 + 3 * 4);
        for _ in 0..30 {
            assert_eq!(intercalacao(Backend::Green), threads);
        }
    }

    /// Um programa ao acaso, decidido só por `seed`: tarefas que enviam, recebem, fazem `select`, cedem a
    /// vez, fecham canais, criam outras e mandam-nas parar. Devolve o que cada uma fez, pela ordem em que
    /// aconteceu, e se a `main` ficou em deadlock.
    fn programa_ao_acaso(backend: Backend, seed: u64) -> (Vec<(usize, u64, i64)>, bool) {
        type Log = Arc<Mutex<Vec<(usize, u64, i64)>>>;
        fn corpo(k: Ctx, chans: Arc<Vec<usize>>, log: Log, seed: u64, fundo: u32) {
            let mut x = seed | 1;
            let mut dado = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 16) % n
            };
            let int = |v: Option<OwnedValue>| match v {
                Some(OwnedValue::Int(i)) => i,
                _ => -1,
            };
            for i in 0..12 + dado(12) {
                let (a, b) = (chans[dado(chans.len() as u64) as usize], chans[dado(chans.len() as u64) as usize]);
                let op = dado(20);
                let fez = match op {
                    0..=4 => i64::from(k.send(a, OwnedValue::Int(i as i64))),
                    5..=9 => int(k.recv(a)),
                    10..=13 => {
                        // Com `a == b`, um `select` que não se pode emparelhar consigo mesmo.
                        let mut ops = vec![SelOp::Recv(a), SelOp::Send(b, OwnedValue::Int(100 + i as i64))];
                        match dado(4) {
                            0 => ops.swap(0, 1),
                            1 => drop(ops.remove(0)),
                            _ => {}
                        }
                        match k.select(ops, op == 13) {
                            SelResult::Default => -2,
                            SelResult::Recv(c, v) => 1000 * c as i64 + int(v),
                            SelResult::Sent(c) => -10 - c as i64,
                            SelResult::SendClosed(c) => -20 - c as i64,
                            SelResult::Aborted => -30,
                        }
                    }
                    14..=16 => i64::from(k.yield_now()),
                    17 if dado(4) == 0 => i64::from(k.close(a)),
                    18 | 19 if fundo > 0 => {
                        let (c, l, s) = (chans.clone(), log.clone(), dado(u64::MAX));
                        let filha = Scheduler::spawn(&k.sched, move |k| corpo(k, c, l, s, fundo - 1)).expect("spawn");
                        k.sched.adopt(filha, None);
                        k.sched.publish(filha);
                        if dado(3) == 0 {
                            k.sched.cancel_task(filha - dado(2).min(filha as u64 - 1) as usize);
                        }
                        filha as i64
                    }
                    _ => 0,
                };
                if k.is_shutdown() {
                    return;
                }
                log.lock().unwrap().push((k.id, op, fez));
                if k.take_interrupted().is_some() {
                    return;
                }
            }
        }
        let log = Log::default();
        let l = log.clone();
        let r = Scheduler::run_procs(backend, 1, move |ctx| {
            let chans = Arc::new((0..2 + seed as usize % 4).map(|i| ctx.chan(i % 3).leak()).collect::<Vec<_>>());
            for t in 0..2 + seed % 7 {
                let (c, l) = (chans.clone(), l.clone());
                ctx.spawn(move |k| corpo(k, c, l, seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(t * 7919), 2)).expect("spawn");
            }
            corpo(ctx, chans, l, seed.wrapping_mul(0xD1B5_4A32_D192_ED03), 2);
        });
        let v = std::mem::take(&mut *log.lock().unwrap());
        (v, r.is_err())
    }

    /// Invariante 2, em programas que ninguém escolheu: os dois backends fazem o mesmo pela mesma ordem. E,
    /// nos builds de debug, o `pick_next` compara cada escolha com a procura em todas as tarefas.
    #[test]
    fn a_ordem_e_a_do_round_robin_em_programas_ao_acaso() {
        let (mut feito, mut deadlocks) = (0, 0);
        for seed in 1..=600 {
            let green = programa_ao_acaso(Backend::Green, seed);
            assert_eq!(green, programa_ao_acaso(Backend::Threads, seed), "seed {seed}");
            feito += green.0.len();
            deadlocks += usize::from(green.1);
        }
        assert!(feito > 10_000 && (20..580).contains(&deadlocks), "programas fracos: {feito} operações, {deadlocks} deadlocks");
    }

    /// Duas mil tarefas paradas não podem pesar em cada troca: conta as tarefas que o `pick_next` olha, que
    /// não depende da máquina.
    #[test]
    fn as_tarefas_paradas_nao_custam_nada_em_cada_troca() {
        let olhadas = |paradas: usize| {
            Scheduler::run_procs(Backend::Green, 1, move |ctx| {
                let (nunca, c) = (ctx.chan(0).leak(), ctx.chan(0).leak());
                for _ in 0..paradas {
                    ctx.spawn(move |k| drop(k.recv(nunca))).expect("spawn");
                }
                ctx.yield_now(); // as paradas chegam ao canal
                ctx.spawn(move |k| (0..500).for_each(|i| assert!(k.send(c, OwnedValue::Int(i))))).expect("spawn");
                let antes = ctx.sched.lock().looked;
                (0..500).for_each(|_| drop(ctx.recv(c)));
                let depois = ctx.sched.lock().looked;
                depois - antes
            })
            .unwrap()
            .0
        };
        let (poucas, muitas) = (olhadas(1), olhadas(2_000));
        assert!(poucas > 0 && muitas <= poucas + 10, "{poucas} com 1 parada, {muitas} com 2000");
    }

    /// O backend `threads` falha acima do tecto de threads por processo (no macOS 6 144);
    /// o `green` não usa uma thread por tarefa.
    #[test]
    fn green_aguenta_milhares_de_tarefas_vivas() {
        const N: i64 = 8_000;
        let soma = Scheduler::run_with(Backend::Green, |ctx| {
            let go = ctx.chan(N as usize).leak();
            let out = ctx.chan(N as usize).leak();
            for i in 0..N {
                ctx.spawn(move |k| {
                    // todas ficam vivas, bloqueadas aqui, até `main` as soltar
                    let _ = k.recv(go);
                    k.send(out, OwnedValue::Int(i));
                })
                .expect("spawn de teste");
            }
            for _ in 0..N {
                ctx.send(go, OwnedValue::Nil);
            }
            let mut s = 0;
            for _ in 0..N {
                if let Some(OwnedValue::Int(v)) = ctx.recv(out) {
                    s += v;
                }
            }
            s
        })
        .unwrap();
        assert_eq!(soma, N * (N - 1) / 2);
    }

    /// Uma corrotina presa numa espera externa fica com o seu driver; outro driver
    /// continua o round-robin. Sem tempos: a tarefa fica presa até `main` a soltar, o que
    /// só acontece DEPOIS de 200 trocas com outra tarefa. Se a espera externa parasse as
    /// outras, o ping-pong nunca acabava e a espera dava timeout.
    #[test]
    fn green_espera_externa_nao_para_as_outras() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let r = Scheduler::run_with(Backend::Green, move |ctx| {
            let ping = ctx.chan(0).leak();
            let pong = ctx.chan(0).leak();
            let done = ctx.chan(1).leak();
            ctx.spawn(move |k| {
                assert_eq!(k.begin_external_wait(), ExternalWaitOutcome::Proceed);
                let freed = blocked.recv_timeout(std::time::Duration::from_secs(30));
                assert_eq!(k.end_external_wait(), ExternalWaitOutcome::Proceed);
                k.send(done, OwnedValue::Bool(freed.is_ok()));
            })
            .expect("spawn de teste");
            ctx.spawn(move |k| {
                while let Some(OwnedValue::Int(v)) = k.recv(ping) {
                    k.send(pong, OwnedValue::Int(v + 1));
                }
            })
            .expect("spawn de teste");
            let mut x = 0;
            for _ in 0..200 {
                ctx.send(ping, OwnedValue::Int(x));
                if let Some(OwnedValue::Int(v)) = ctx.recv(pong) {
                    x = v;
                }
            }
            release.send(()).expect("a tarefa presa ainda espera");
            ctx.close(ping);
            let freed = matches!(ctx.recv(done), Some(OwnedValue::Bool(true)));
            (x, freed)
        })
        .unwrap();
        assert_eq!(r, (200, true));
    }

    /// Um pânico dentro de uma corrotina (um bug) é contado (E0583) e não mata o driver:
    /// as outras tarefas continuam.
    #[test]
    fn green_panico_e_contado_e_o_driver_sobrevive() {
        let r = Scheduler::run_checked_with(Backend::Green, |ctx| {
            let done = ctx.chan(2).leak();
            ctx.spawn(|_k| panic!("bug simulado")).expect("spawn de teste");
            for _ in 0..2 {
                ctx.spawn(move |k| {
                    k.yield_now();
                    k.send(done, OwnedValue::Nil);
                })
                .expect("spawn de teste");
            }
            ctx.recv(done);
            ctx.recv(done);
        });
        assert_eq!(r.map(|(_, n)| n), Ok(1));
    }

    /// `main` termina com corrotinas suspensas: o programa termina já (como no backend
    /// `threads`), e as corrotinas são largadas noutra thread.
    #[test]
    fn green_main_termina_com_corrotinas_suspensas() {
        let t0 = std::time::Instant::now();
        let r = Scheduler::run_with(Backend::Green, |ctx| {
            let never = ctx.chan(0).leak();
            for _ in 0..50 {
                ctx.spawn(move |k| {
                    let _ = k.recv(never);
                })
                .expect("spawn de teste");
            }
            ctx.yield_now();
            7
        });
        assert_eq!(r, Ok(7));
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    }

    /// `main` é uma corrotina: trocar mensagens com uma tarefa não acorda nenhuma thread. As duas
    /// correm no mesmo driver, que não é a thread de quem chamou.
    #[test]
    fn green_main_e_as_tarefas_partilham_a_thread() {
        let here = std::thread::current().id();
        let (tx, rx) = std::sync::mpsc::channel();
        let r = Scheduler::run_procs(Backend::Green, 1, |ctx| {
            let c = ctx.chan(0).leak();
            let t = tx.clone();
            ctx.spawn(move |k| {
                for i in 0..100 {
                    let _ = t.send(std::thread::current().id());
                    k.send(c, OwnedValue::Int(i));
                }
            })
            .expect("spawn de teste");
            for i in 0..100 {
                assert_eq!(ctx.recv(c), Some(OwnedValue::Int(i)));
                let _ = tx.send(std::thread::current().id());
            }
        });
        assert!(r.is_ok());
        drop(tx);
        let ids: Vec<_> = rx.iter().collect();
        assert_eq!(ids.len(), 200);
        assert!(ids.iter().all(|i| *i == ids[0] && *i != here), "{ids:?}");
    }

    /// `main` termina enquanto outra tarefa prende o driver numa chamada bloqueante: o programa não
    /// espera por ela.
    #[test]
    fn green_main_termina_com_uma_tarefa_presa_no_driver() {
        for procs in [1, 4] {
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let t0 = std::time::Instant::now();
            let r = Scheduler::run_procs(Backend::Green, procs, |ctx| {
                let ready = ctx.chan(1).leak();
                ctx.spawn(move |k| {
                    k.send(ready, OwnedValue::Nil);
                    let _ = k.begin_external_wait();
                    let _ = blocked.recv_timeout(std::time::Duration::from_secs(60));
                    let _ = k.end_external_wait();
                })
                .expect("spawn de teste");
                ctx.recv(ready);
                ctx.sleep(std::time::Duration::from_millis(5)); // `main` também muda de thread
                7
            });
            assert_eq!(r.map(|(v, _)| v), Ok(7), "procs={procs}");
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "procs={procs}");
            drop(release);
        }
    }

    /// `main` pode ter referências e `Rc` de quem chama, o estado da thread de quem chama volta, e o
    /// pânico dela chega lá com a mesma mensagem.
    #[test]
    fn green_main_usa_e_devolve_valores_de_quem_chama() {
        let shared = std::rc::Rc::new(std::cell::Cell::new(1));
        let text = String::from("local");
        crate::task_ctx::with(|t| t.test_path.borrow_mut().push("fora".into()));
        let r = Scheduler::run_with(Backend::Green, |ctx| {
            assert_eq!(crate::task_ctx::with(|t| t.test_path.borrow().clone()), ["fora"]);
            ctx.yield_now();
            shared.set(2);
            (shared.clone(), text.as_str())
        });
        let (rc, s) = r.expect("main de teste");
        assert_eq!((rc.get(), s, std::rc::Rc::strong_count(&shared)), (2, "local", 2));
        assert_eq!(crate::task_ctx::with(|t| t.test_path.take()), ["fora"]);
        assert_eq!(crate::task_ctx::yielder(), 0);

        let p = std::panic::catch_unwind(|| Scheduler::run_with(Backend::Green, |_| panic!("bug simulado")));
        assert_eq!(p.err().and_then(|e| e.downcast_ref::<&str>().copied()), Some("bug simulado"));
    }

    /// O `shutdown` pode chegar a meio de `main` se suspender: ela tem de o ver sempre.
    #[test]
    fn green_deadlock_acorda_sempre_a_main() {
        for i in 0..500 {
            let r = Scheduler::run_procs(Backend::Green, 1 + i % 4, |ctx| {
                let c = ctx.chan(0).leak();
                for _ in 0..3 {
                    ctx.spawn(move |k| {
                        let _ = k.recv(c);
                    })
                    .expect("spawn de teste");
                }
                ctx.recv(c)
            });
            assert!(r.is_err_and(|e| e.contains("E0576")), "corrida {i}");
        }
    }

    /// Deadlock entre corrotinas: o detector é o mesmo (E0576 na `main`).
    /// Um programa corrido dentro de outro, na mesma thread, não lhe tira o estado: nem quando acaba bem,
    /// nem num deadlock, em que é a thread de quem espera que retoma a `main` de dentro.
    #[test]
    fn um_programa_dentro_de_outro_nao_lhe_tira_o_estado() {
        for backend in [Backend::Green, Backend::Threads] {
            for deadlock in [false, true] {
                Scheduler::run_with(backend, |_| {
                    crate::task_ctx::with(|t| t.yield_ticks.set(41));
                    let y = crate::task_ctx::yielder();
                    let dentro = Scheduler::run_with(backend, |ctx| {
                        let c = ctx.chan(0).leak();
                        ctx.spawn(move |k| assert!(k.send(c, OwnedValue::Nil))).expect("spawn");
                        ctx.recv(c);
                        if deadlock {
                            ctx.recv(c);
                        }
                    });
                    assert_eq!(dentro.is_err(), deadlock);
                    crate::task_ctx::with(|t| assert_eq!(t.yield_ticks.replace(0), 41, "{backend:?} {deadlock}"));
                    assert_eq!(crate::task_ctx::yielder(), y, "{backend:?} {deadlock}");
                })
                .unwrap();
            }
        }
    }

    #[test]
    fn green_deadlock_e_detectado() {
        let r = Scheduler::run_with(Backend::Green, |ctx| {
            let c = ctx.chan(0).leak();
            ctx.spawn(move |k| {
                let _ = k.recv(c);
            })
            .expect("spawn de teste");
            ctx.recv(c)
        });
        assert!(r.is_err(), "esperava deadlock, veio {:?}", r.map(|_| ()));
    }

    /// producer→consumer: 1000 inteiros por um canal, ordem FIFO.
    #[test]
    fn produtor_consumidor() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        Scheduler::run(move |ctx| {
            let ch = ctx.chan(1).leak();
            let done = ctx.chan(1).leak();
            ctx.spawn(move |c| {
                for i in 0..1000 {
                    c.send(ch, OwnedValue::Int(i));
                }
                c.close(ch);
            }).expect("spawn de teste");
            let o2 = o.clone();
            ctx.spawn(move |c| {
                while let Some(OwnedValue::Int(n)) = c.recv(ch) {
                    o2.lock().unwrap().push(n);
                }
                c.send(done, OwnedValue::Bool(true));
            }).expect("spawn de teste");
            ctx.recv(done);
        })
        .unwrap();
        let got = out.lock().unwrap().clone();
        assert_eq!(got, (0..1000).collect::<Vec<_>>());
    }

    /// fan-in com canal de capacidade 1 (força bloqueio/troca) — a ordem tem de
    /// ser IDÊNTICA em todas as execuções (determinismo do escalonador).
    fn fan_in_once() -> Vec<i64> {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        Scheduler::run(move |ctx| {
            let ch = ctx.chan(1).leak();
            let done = ctx.chan(1).leak();
            for p in 0..3i64 {
                ctx.spawn(move |c| {
                    for k in 0..5 {
                        c.send(ch, OwnedValue::Int(p * 100 + k));
                    }
                    c.send(done, OwnedValue::Int(p));
                }).expect("spawn de teste");
            }
            let o2 = o.clone();
            ctx.spawn(move |c| {
                for _ in 0..15 {
                    if let Some(OwnedValue::Int(n)) = c.recv(ch) {
                        o2.lock().unwrap().push(n);
                    }
                }
            }).expect("spawn de teste");
            for _ in 0..3 {
                ctx.recv(done);
            }
        })
        .unwrap();
        let v = out.lock().unwrap().clone();
        v
    }

    #[test]
    fn fan_in_determinista() {
        let baseline = fan_in_once();
        assert_eq!(baseline.len(), 15);
        for _ in 0..100 {
            assert_eq!(fan_in_once(), baseline, "escalonamento NAO determinista");
        }
    }

    #[test]
    fn deadlock_e_detectado() {
        let r = Scheduler::run(|ctx| {
            let ch = ctx.chan(1).leak();
            ctx.recv(ch);
        });
        assert!(r.is_err());
    }

    /// `begin_external_wait` liberta o token: a filha corre INTEIRA enquanto a main
    /// está em espera externa; `end_external_wait` só regressa depois (ordem [1, 2]).
    #[test]
    fn external_wait_liberta_o_token() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        Scheduler::run(move |ctx| {
            let o2 = o.clone();
            ctx.spawn(move |_c| {
                o2.lock().unwrap().push(1);
            }).expect("spawn de teste");
            assert_eq!(ctx.begin_external_wait(), ExternalWaitOutcome::Proceed);
            // (aqui uma tarefa real bloquearia no condvar da fila)
            assert_eq!(ctx.end_external_wait(), ExternalWaitOutcome::Proceed);
            o.lock().unwrap().push(2);
        })
        .unwrap();
        assert_eq!(*out.lock().unwrap(), vec![1, 2]);
    }

    /// Tarefa ÚNICA em espera externa: o token fica NOBODY e volta sem deadlock
    /// (o push externo é o único futuro possível — nunca shutdown).
    #[test]
    fn external_wait_sozinha_nao_e_deadlock() {
        let r = Scheduler::run(|ctx| {
            assert_eq!(ctx.begin_external_wait(), ExternalWaitOutcome::Proceed);
            assert_eq!(ctx.end_external_wait(), ExternalWaitOutcome::Proceed);
            7
        });
        assert_eq!(r.unwrap(), 7);
    }

    /// A regra None+External: main bloqueada num canal + filha em espera externa
    /// NÃO é deadlock — um "push externo" (OS-thread alheia ao escalonador) reanima
    /// a filha, que envia no canal e desbloqueia a main. Corrido 100× (timing real).
    #[test]
    fn chan_bloqueado_mais_external_nao_e_deadlock() {
        for _ in 0..100 {
            let gate: Arc<(Mutex<bool>, Condvar)> =
                Arc::new((Mutex::new(false), Condvar::new()));
            let g2 = gate.clone();
            let r = Scheduler::run(move |ctx| {
                let ch = ctx.chan(1).leak();
                let g3 = g2.clone();
                ctx.spawn(move |c| {
                    assert_eq!(c.begin_external_wait(), ExternalWaitOutcome::Proceed);
                    // bloqueia no "recurso externo" (0% CPU) até a thread alheia sinalizar
                    let (m, cv) = &*g3;
                    let mut ready = m.lock().unwrap();
                    while !*ready {
                        ready = cv.wait(ready).unwrap();
                    }
                    drop(ready);
                    assert_eq!(c.end_external_wait(), ExternalWaitOutcome::Proceed);
                    c.send(ch, OwnedValue::Int(99));
                }).expect("spawn de teste");
                let g4 = g2.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    let (m, cv) = &*g4;
                    *m.lock().unwrap() = true;
                    cv.notify_all();
                });
                // main bloqueia no canal com pick_next()==None e uma External viva:
                // sem a regra NOBODY isto seria (erradamente) E0576.
                match ctx.recv(ch) {
                    Some(OwnedValue::Int(n)) => n,
                    _ => -1,
                }
            });
            assert_eq!(r.unwrap(), 99);
        }
    }

    /// Regressão (auditoria 2026-12, t03): `select` com `default` num canal
    /// UNBUFFERED sem receptor depositava a mensagem e bloqueava no rendezvous →
    /// deadlock (E0576). Como no Go: sem receptor à espera, o send não está pronto.
    #[test]
    fn select_send_unbuffered_sem_receptor_corre_default() {
        let r = Scheduler::run(|ctx| {
            let c = ctx.chan(0).leak();
            let a = matches!(ctx.select(vec![SelOp::Send(c, OwnedValue::Int(1))], true), SelResult::Default);
            // e o canal continua vazio (nada ficou depositado)
            let b = matches!(ctx.select(vec![SelOp::Recv(c)], true), SelResult::Default);
            a && b
        });
        assert_eq!(r, Ok(true));
    }

    /// Com um receptor À ESPERA, o caso send do `select` (com ou sem `default`)
    /// está pronto e entrega ao receptor (rendezvous completo).
    #[test]
    fn select_send_unbuffered_com_receptor_a_espera() {
        let r = Scheduler::run(|ctx| {
            let c = ctx.chan(0).leak();
            let ready = ctx.chan(1).leak();
            let out = ctx.chan(2).leak();
            for _ in 0..2 {
                ctx.spawn(move |k| {
                    k.send(ready, OwnedValue::Bool(true));
                    let v = k.recv(c);
                    k.send(out, v.unwrap_or(OwnedValue::Nil));
                })
                .expect("spawn de teste");
            }
            // 1) espera o receptor estar bloqueado em `<- c`, depois select+default.
            ctx.recv(ready);
            let a = matches!(ctx.select(vec![SelOp::Send(c, OwnedValue::Int(7))], true), SelResult::Sent(0));
            // 2) select BLOQUEANTE: espera que o 2.º receptor chegue.
            let b = matches!(ctx.select(vec![SelOp::Send(c, OwnedValue::Int(8))], false), SelResult::Sent(0));
            let x = ctx.recv(out);
            let y = ctx.recv(out);
            (a, b, x, y)
        });
        assert_eq!(r, Ok((true, true, Some(OwnedValue::Int(7)), Some(OwnedValue::Int(8)))));
    }

    /// Dois `select` só de envio num canal unbuffered, sem receptor: deadlock
    /// detetado (não um hang, nem um envio "fantasma" para o buffer).
    #[test]
    fn select_send_unbuffered_sem_receptor_e_deadlock() {
        let r = Scheduler::run(|ctx| {
            let c = ctx.chan(0).leak();
            ctx.spawn(move |k| {
                k.select(vec![SelOp::Send(c, OwnedValue::Int(1))], false);
            })
            .expect("spawn de teste");
            ctx.select(vec![SelOp::Send(c, OwnedValue::Int(2))], false);
        });
        assert!(r.is_err());
    }

    /// Regressão (auditoria 2026-12, t09): quando `main` termina, o programa termina
    /// — mesmo com tarefas vivas (a ceder o token num laço, ou bloqueadas num canal).
    /// Antes, o escalonador fazia `join` de todas: um laço infinito pendurava tudo.
    #[test]
    fn main_termina_com_tarefas_vivas() {
        let t0 = std::time::Instant::now();
        let r = Scheduler::run(|ctx| {
            let c = ctx.chan(0).leak();
            ctx.spawn(move |k| while k.yield_now() {}).expect("spawn de teste");
            ctx.spawn(move |k| {
                k.recv(c);
            })
            .expect("spawn de teste");
            ctx.yield_now(); // deixa as filhas correr (uma fica a girar, outra bloqueia)
            ctx.yield_now();
            42
        });
        assert_eq!(r, Ok(42));
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    }

    /// Falhas (pânico) de tarefas que JÁ terminaram continuam a ser contadas, sem
    /// `join` (as threads ficam detached).
    #[test]
    fn panico_de_tarefa_terminada_e_contado() {
        let r = Scheduler::run_checked(|ctx| {
            let done = ctx.chan(1).leak();
            ctx.spawn(|_k| panic!("bug simulado")).expect("spawn de teste");
            ctx.spawn(move |k| {
                k.send(done, OwnedValue::Nil);
            })
            .expect("spawn de teste");
            ctx.recv(done);
        });
        assert_eq!(r.map(|(_, n)| n), Ok(1));
    }

    /// `yield_now` intercala de forma DETERMINISTA (round-robin por ordem de criação).
    #[test]
    fn yield_now_preempta_deterministicamente() {
        fn once() -> Vec<i64> {
            let out = Arc::new(Mutex::new(Vec::new()));
            let o = out.clone();
            Scheduler::run(move |ctx| {
                let done = ctx.chan(2).leak();
                for p in 0..2i64 {
                    let o2 = o.clone();
                    ctx.spawn(move |k| {
                        for i in 0..3 {
                            o2.lock().unwrap().push(p * 10 + i);
                            k.yield_now();
                        }
                        k.send(done, OwnedValue::Nil);
                    })
                    .expect("spawn de teste");
                }
                ctx.recv(done);
                ctx.recv(done);
            })
            .unwrap();
            let v = out.lock().unwrap().clone();
            v
        }
        let base = once();
        assert_eq!(base, vec![0, 10, 1, 11, 2, 12]);
        for _ in 0..50 {
            assert_eq!(once(), base);
        }
    }

    /// Regressão (auditoria 2026-12, t35): o estado por tarefa crescia para sempre
    /// (`pick_next` O(todas as tarefas que já existiram) → O(n²); threads nunca
    /// libertadas até ao fim). Agora as tarefas terminadas saem do escalonador.
    #[test]
    fn spawns_sequenciais_nao_acumulam_estado() {
        let r = Scheduler::run(|ctx| {
            let done = ctx.chan(1).leak();
            let mut max_live = 0;
            for i in 0..3000i64 {
                ctx.spawn(move |k| {
                    k.send(done, OwnedValue::Int(i));
                })
                .expect("spawn de teste");
                ctx.recv(done);
                max_live = max_live.max(ctx.sched.lock().tasks.len());
            }
            max_live
        });
        // main + no máximo a filha que acabou de enviar (ainda a sair).
        assert!(r.unwrap() <= 2);
    }

    /// Regressão (auditoria 2026-12, item aberto): os ids de canal nunca eram
    /// reutilizados — ~64 B por canal criado, para sempre. Com `ChanRef` contado, criar
    /// e largar 200k canais mantém o registo do tamanho do pico de canais VIVOS.
    #[test]
    fn canais_largados_reciclam_o_slot() {
        let r = Scheduler::run(|ctx| {
            let keep = ctx.chan(1); // um canal vivo durante todo o teste
            for i in 0..200_000i64 {
                let c = ctx.chan(2);
                ctx.send(c.id(), OwnedValue::Int(i));
                // às vezes com uma mensagem por ler, com OUTRO handle lá dentro
                if i % 3 == 0 {
                    let inner = ctx.chan(0);
                    ctx.send(c.id(), OwnedValue::Chan(inner));
                }
            }
            (ctx.sched.chan_slots(), keep.id())
        });
        let (slots, keep) = r.unwrap();
        assert_eq!(keep, 0);
        assert!(slots <= 4, "o registo cresceu para {slots} slots");
    }

    /// Um slot só é reciclado quando NÃO há handles: um canal referido por uma mensagem
    /// em voo (dentro de outro canal) continua vivo e com o seu estado (`closed`).
    #[test]
    fn slot_com_handle_vivo_nao_e_reciclado() {
        let r = Scheduler::run(|ctx| {
            let a = ctx.chan(1);
            let carrier = ctx.chan(1);
            let a_id = a.id();
            ctx.close(a_id);
            ctx.send(carrier.id(), OwnedValue::Chan(a)); // o único handle de `a` está em voo
            let b = ctx.chan(1); // NÃO pode herdar o slot de `a`
            let got = match ctx.recv(carrier.id()) {
                Some(OwnedValue::Chan(h)) => h,
                _ => panic!("esperava o handle"),
            };
            // o canal recebido continua o MESMO canal, fechado: `close` de novo falha.
            (b.id() != a_id, got.id() == a_id, ctx.close(got.id()))
        });
        assert_eq!(r, Ok((true, true, false)));
    }

    /// A reutilização é determinista: o menor slot livre primeiro.
    #[test]
    fn reutilizacao_de_ids_e_determinista() {
        let r = Scheduler::run(|ctx| {
            let a = ctx.chan(1);
            let b = ctx.chan(1);
            let c = ctx.chan(1);
            let ids = (a.id(), b.id(), c.id());
            drop(c);
            drop(a);
            let d = ctx.chan(1);
            let e = ctx.chan(1);
            let f = ctx.chan(1);
            (ids, d.id(), e.id(), f.id(), b.id())
        });
        assert_eq!(r, Ok(((0, 1, 2), 0, 2, 3, 1)));
    }
}
