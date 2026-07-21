//! Escalonador cooperativo **determinista** + canais — núcleo do CSP da Ayize
//! (Sprint 0: spike/prova de conceito; Sprint 1 liga-o ao avaliador).
//!
//! Modelo: cada `spawn` corre numa OS-thread, mas um *token* (um `Mutex` com
//! `Condvar`) garante que **só uma tarefa corre de cada vez**. A escolha da
//! próxima tarefa é *round-robin* sobre os ids por ordem de criação → o
//! escalonamento é **reprodutível** (alinhado com o determinismo da Ayize).
//!
//! "Share by communicating" (Pike): pelos canais só viajam **valores próprios**
//! ([`OwnedValue`], que é `Send`), nunca `Rc` partilhado do interpretador.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Subconjunto transferível de `Value` (sem `Rc`): atravessa canais/`spawn`.
/// Tipos não-transferíveis (closures, objetos, tensores) ficam de fora na v1.
#[derive(Debug, Clone, PartialEq)]
pub enum OwnedValue {
    Nil,
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    List(Vec<OwnedValue>),
    Tuple(Vec<OwnedValue>),
    Map(Vec<(String, OwnedValue)>),
    /// Um canal viaja como o seu **id** — o `Scheduler` é partilhado por todas as
    /// tarefas, por isso o id continua válido na tarefa de destino.
    Chan(usize),
    /// Um recurso por handle (fila `Queue`, sockets `TcpStream`/`TcpListener`/`UdpSocket`):
    /// `(tag, id)`. O registo é global, por isso o id continua válido na tarefa de destino.
    Handle(String, usize),
}

/// Em que é que uma tarefa está bloqueada (para decidir se já é executável).
#[derive(Clone, PartialEq)]
enum Wait {
    None,
    Recv(usize),
    Send(usize),
    /// Enviou num canal **unbuffered** (cap 0) e espera que a mensagem seja recebida
    /// (rendezvous): executável quando o buffer voltar a esvaziar (ou fechar/shutdown).
    Rendezvous(usize),
    /// Bloqueada num `select`: executável se QUALQUER das operações estiver pronta.
    Select(Vec<SelWait>),
}

/// A "forma" de uma operação de `select`, para avaliar prontidão (sem o valor).
#[derive(Clone, PartialEq)]
enum SelWait {
    Recv(usize),
    Send(usize),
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

struct Channel {
    buf: VecDeque<OwnedValue>,
    cap: usize, // capacidade do buffer; 0 = unbuffered (rendezvous)
    closed: bool,
}

impl Channel {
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
}

struct Sched {
    current: usize,      // id da tarefa que detém o token
    waiting: Vec<Wait>,  // estado de bloqueio por tarefa
    finished: Vec<bool>, // tarefas terminadas
    chans: Vec<Channel>, // canais (id = índice)
    shutdown: bool,      // aborta tudo (ex.: deadlock)
}

/// O escalonador partilhado (via `Arc`) por todas as tarefas.
pub struct Scheduler {
    inner: Mutex<Sched>,
    cv: Condvar,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

/// Liberta o token no fim de uma tarefa — mesmo em caso de pânico (via `Drop`).
struct FinishGuard {
    sched: Arc<Scheduler>,
    id: usize,
}
impl Drop for FinishGuard {
    fn drop(&mut self) {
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
    pub fn chan(&self, cap: usize) -> usize {
        self.sched.new_chan(cap)
    }
    pub fn send(&self, ch: usize, v: OwnedValue) -> bool {
        self.sched.send(self.id, ch, v)
    }
    pub fn recv(&self, ch: usize) -> Option<OwnedValue> {
        self.sched.recv(self.id, ch)
    }
    pub fn close(&self, ch: usize) {
        self.sched.close(ch)
    }
    /// `true` se o escalonador abortou (deadlock) — distingue um `send`/`recv` que
    /// falhou por deadlock de um que falhou por o canal estar fechado.
    pub fn is_shutdown(&self) -> bool {
        self.sched.lock().shutdown
    }
    pub fn select(&self, ops: Vec<SelOp>, has_default: bool) -> SelResult {
        self.sched.do_select(self.id, ops, has_default)
    }
    /// Cede o token a outra tarefa executável, mantendo ESTA executável — para
    /// esperas em recursos EXTERNOS ao escalonador (ex.: uma `queue` M:N). Ver
    /// [`Scheduler::yield_for_external`].
    pub fn yield_for_external(&self) -> ExternalYield {
        self.sched.yield_for_external(self.id)
    }
    pub fn spawn<F>(&self, f: F) -> Result<(), String>
    where
        F: FnOnce(Ctx) + Send + 'static,
    {
        Scheduler::spawn(&self.sched, f)
    }
}

/// Resultado de um yield por espera num recurso EXTERNO ao escalonador.
#[derive(PartialEq, Eq)]
pub enum ExternalYield {
    /// Outra tarefa correu e o token voltou — re-testar o recurso.
    Ran,
    /// Nenhuma outra tarefa cooperativa está executável — bloquear a thread no
    /// recurso externo é seguro (nada mais pode progredir entretanto).
    Idle,
    /// O escalonador abortou (deadlock/shutdown).
    Shutdown,
}

impl Scheduler {
    /// Corre `main` como tarefa 0 **na thread atual** (por isso `main` não precisa
    /// de ser `Send` e pode devolver um valor com `Rc`). Conduz as tarefas filhas
    /// até ao fim. `Err` apenas se a **própria `main`** deadlockou.
    pub fn run<F, R>(main: F) -> Result<R, String>
    where
        F: FnOnce(Ctx) -> R,
    {
        let sched = Arc::new(Scheduler {
            inner: Mutex::new(Sched {
                current: 0,
                waiting: vec![Wait::None],
                finished: vec![false],
                chans: Vec::new(),
                shutdown: false,
            }),
            cv: Condvar::new(),
            handles: Mutex::new(Vec::new()),
        });

        // A tarefa 0 já detém o token (current == 0): corre já.
        let r = main(Ctx { sched: sched.clone(), id: 0 });
        // deadlock que afetou a própria main (vs. limpeza das filhas após main sair)
        let main_deadlocked = sched.lock().shutdown;
        sched.finish(0);

        // join de todas as filhas (incl. netas, em vagas sucessivas).
        loop {
            let hs = std::mem::take(&mut *sched.handles.lock().unwrap_or_else(|e| e.into_inner()));
            if hs.is_empty() {
                break;
            }
            for h in hs {
                let _ = h.join();
            }
        }

        if main_deadlocked {
            Err(crate::codes::err(
                crate::codes::Code::E0576,
                "the main task is blocked with no progress",
            ))
        } else {
            Ok(r)
        }
    }

    /// Adquire o lock do estado, **recuperando** se estiver envenenado por um pânico
    /// de outra tarefa. Uma tarefa em pânico não deve abortar o processo inteiro: o
    /// cleanup (`FinishGuard`) tem de conseguir libertar o token na mesma.
    fn lock(&self) -> MutexGuard<'_, Sched> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_chan(&self, cap: usize) -> usize {
        let mut g = self.lock();
        // cap 0 = unbuffered (rendezvous); >0 = buffer dessa dimensão.
        g.chans.push(Channel { buf: VecDeque::new(), cap, closed: false });
        g.chans.len() - 1
    }

    /// Cria uma tarefa (OS-thread que espera pelo token antes de correr).
    pub fn spawn<F>(sched: &Arc<Scheduler>, f: F) -> Result<(), String>
    where
        F: FnOnce(Ctx) + Send + 'static,
    {
        let id = {
            let mut g = sched.lock();
            g.waiting.push(Wait::None);
            g.finished.push(false);
            g.waiting.len() - 1
        };
        let s = sched.clone();
        // Stack GRANDE (como as workers do parallel.rs): a tarefa corre o avaliador
        // completo, e o MAX_CALL_DEPTH (10.000) está calibrado para uma stack larga —
        // com a stack default de ~2MiB, recursão legal em main() ABORTAVA o processo
        // dentro de um spawn (o E0522 nunca disparava; stack overflow não faz unwind).
        // É reserva virtual (commit preguiçoso) — o custo real é o que a recursão usar.
        const TASK_STACK: usize = 512 * 1024 * 1024;
        let spawned = std::thread::Builder::new()
            .stack_size(TASK_STACK)
            .spawn(move || {
                {
                    let mut g = s.lock();
                    while g.current != id && !g.shutdown {
                        g = s.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    if g.shutdown {
                        return;
                    }
                }
                // Garante `finish(id)` mesmo se `f` entrar em pânico (um bug do
                // interpretador não pode deixar o token preso → evita um hang).
                let _fin = FinishGuard { sched: s.clone(), id };
                f(Ctx { sched: s.clone(), id });
            });
        match spawned {
            Ok(handle) => {
                sched.handles.lock().unwrap_or_else(|e| e.into_inner()).push(handle);
                Ok(())
            }
            Err(e) => {
                // Falha do SO (ulimit -v, exaustão de threads): ERRO com a causa
                // raiz — antes era um `.expect` que se apresentava como
                // "[E0500] internal interpreter error", uma mentira sobre um
                // limite de ambiente. Liberta o slot reservado (senão o
                // escalonador esperaria para sempre por uma tarefa que não existe).
                sched.finish(id);
                Err(format!(
                    "{}: cannot create task thread: {e} — each spawn reserves {}MiB of stack (virtual); raise `ulimit -v` or reduce concurrent tasks",
                    crate::codes::Code::E0575.as_str(),
                    TASK_STACK / (1024 * 1024)
                ))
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
        loop {
            if g.shutdown || g.chans[ch].closed {
                return false;
            }
            if g.chans[ch].buf.len() < g.chans[ch].accept_cap() {
                g.chans[ch].buf.push_back(v);
                self.cv.notify_all();
                // Canal **unbuffered** (rendezvous): o `send` só conclui quando a
                // mensagem é recebida — espera que o buffer esvazie (ou feche/aborte).
                if g.chans[ch].cap == 0 {
                    let (_g, ok) = self.rendezvous_wait(g, me, ch);
                    return ok;
                }
                return true;
            }
            g.waiting[me] = Wait::Send(ch);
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
        loop {
            if g.shutdown {
                return None;
            }
            if let Some(v) = g.chans[ch].buf.pop_front() {
                self.cv.notify_all();
                return Some(v);
            }
            if g.chans[ch].closed {
                return None;
            }
            g.waiting[me] = Wait::Recv(ch);
            let (ng, ok) = self.switch(g, me);
            g = ng;
            if !ok {
                return None;
            }
        }
    }

    fn close(&self, ch: usize) {
        let mut g = self.lock();
        if ch >= g.chans.len() {
            return; // canal inválido → no-op (defensivo, ver `send`)
        }
        g.chans[ch].closed = true;
        self.cv.notify_all();
    }

    fn finish(&self, me: usize) {
        let mut g = self.lock();
        g.finished[me] = true;
        match Self::pick_next(&g, me) {
            Some(n) => g.current = n,
            None => {
                // nenhuma executável: se restam tarefas por terminar, é deadlock.
                if g.finished.iter().any(|f| !f) {
                    g.shutdown = true;
                }
                g.current = usize::MAX;
            }
        }
        self.cv.notify_all();
    }

    /// Após depositar numa fila **unbuffered** (cap 0), completa o rendezvous:
    /// bloqueia em `Wait::Rendezvous(ch)` até a mensagem ser recebida (buffer vazio)
    /// ou o canal fechar. `false` se o escalonador abortou (deadlock/shutdown).
    /// Fonte única de verdade partilhada por `send` e por `do_select` (sem divergência).
    fn rendezvous_wait<'a>(
        &'a self,
        mut g: MutexGuard<'a, Sched>,
        me: usize,
        ch: usize,
    ) -> (MutexGuard<'a, Sched>, bool) {
        loop {
            if g.shutdown {
                return (g, false);
            }
            if g.chans[ch].buf.is_empty() || g.chans[ch].closed {
                return (g, true);
            }
            g.waiting[me] = Wait::Rendezvous(ch);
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
        match Self::pick_next(&g, me) {
            Some(n) => g.current = n,
            None => {
                g.shutdown = true;
                self.cv.notify_all();
                return (g, false);
            }
        }
        self.cv.notify_all();
        while g.current != me && !g.shutdown {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        if g.shutdown {
            return (g, false);
        }
        g.waiting[me] = Wait::None;
        (g, true)
    }

    /// Cede o token a outra tarefa executável SEM bloquear esta (fica `Wait::None`,
    /// logo executável — o token volta pelo round-robin). É a primitiva do recv
    /// cooperativo de recursos externos (`queue`): bloquear a thread do SO segurando
    /// o token deixaria um produtor cooperativo sem nunca correr — um hang eterno
    /// invisível ao detector de deadlock (que só vê waits de canal).
    pub fn yield_for_external(&self, me: usize) -> ExternalYield {
        let g = self.lock();
        if g.shutdown {
            return ExternalYield::Shutdown;
        }
        // `pick_next` nunca devolve `me` — se não há mais ninguém executável, o
        // chamador pode bloquear a thread com segurança (nada mais progride).
        if Self::pick_next(&g, me).is_none() {
            return ExternalYield::Idle;
        }
        let (g, ok) = self.switch(g, me);
        drop(g);
        if ok { ExternalYield::Ran } else { ExternalYield::Shutdown }
    }

    /// Próxima tarefa executável a partir de `me+1` (round-robin determinista).
    fn pick_next(g: &Sched, me: usize) -> Option<usize> {
        let n = g.finished.len();
        for step in 1..=n {
            let t = (me + step) % n;
            if t == me || g.finished[t] {
                continue;
            }
            if Self::runnable(g, t) {
                return Some(t);
            }
        }
        None
    }

    fn runnable(g: &Sched, t: usize) -> bool {
        // Prontidão de recv/send está centralizada em `Channel::recv_ready`/`send_ready`
        // (uma só verdade, partilhada com `do_select`).
        match &g.waiting[t] {
            Wait::None => true,
            Wait::Recv(ch) => g.chans[*ch].recv_ready(),
            Wait::Send(ch) => g.chans[*ch].send_ready(),
            // Rendezvous: executável quando a mensagem foi recebida (buf vazio) ou fechou.
            Wait::Rendezvous(ch) => g.chans[*ch].buf.is_empty() || g.chans[*ch].closed,
            Wait::Select(ops) => ops.iter().any(|o| match o {
                SelWait::Recv(ch) => g.chans[*ch].recv_ready(),
                SelWait::Send(ch) => g.chans[*ch].send_ready(),
            }),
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
        loop {
            if g.shutdown {
                return SelResult::Aborted;
            }
            for (i, op) in ops.iter().enumerate() {
                match op {
                    SelOp::Recv(ch) => {
                        if let Some(v) = g.chans[*ch].buf.pop_front() {
                            self.cv.notify_all();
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
                        if g.chans[*ch].buf.len() < g.chans[*ch].accept_cap() {
                            g.chans[*ch].buf.push_back(v.clone());
                            self.cv.notify_all();
                            // Canal unbuffered: completa o **rendezvous** também dentro
                            // do `select` (espera a receção), igual ao `c <- v` — mesma
                            // função (`rendezvous_wait`), sem assimetria de semântica.
                            if g.chans[*ch].cap == 0 {
                                let (_g, ok) = self.rendezvous_wait(g, me, *ch);
                                return if ok { SelResult::Sent(i) } else { SelResult::Aborted };
                            }
                            return SelResult::Sent(i);
                        }
                    }
                }
            }
            if has_default {
                return SelResult::Default;
            }
            g.waiting[me] = Wait::Select(
                ops.iter()
                    .map(|o| match o {
                        SelOp::Recv(ch) => SelWait::Recv(*ch),
                        SelOp::Send(ch, _) => SelWait::Send(*ch),
                    })
                    .collect(),
            );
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

    /// producer→consumer: 1000 inteiros por um canal, ordem FIFO.
    #[test]
    fn produtor_consumidor() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        Scheduler::run(move |ctx| {
            let ch = ctx.chan(1);
            let done = ctx.chan(1);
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
            let ch = ctx.chan(1);
            let done = ctx.chan(1);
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
            let ch = ctx.chan(1);
            ctx.recv(ch);
        });
        assert!(r.is_err());
    }
}
