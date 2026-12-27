//! Green threads para `spawn` (AEP-0029, F2): cada tarefa é uma corrotina com stack
//! própria, e não uma OS-thread. É o backend por omissão; `AYIZE_SCHED=threads` escolhe o outro.
//!
//! **O que não muda.** O [`Sched`](crate::sched) continua a ser a única fonte de verdade:
//! quem tem o token (`current`), o round-robin (`pick_next`) e o detector de deadlock.
//! Este módulo só muda COMO uma tarefa espera pela vez: em vez de dormir num `Condvar`
//! na sua OS-thread, a corrotina suspende-se ([`suspend`]), e um *driver* retoma-a quando
//! o token lhe chega. A ordem de execução é exactamente a do backend `threads`.
//!
//! **Drivers (os carriers da AEP).** Um driver é uma OS-thread que corre [`drive`]:
//! retoma a corrotina que tem o token, e, quando ela se suspende depois de passar o token
//! a outra corrotina, retoma essa logo a seguir, em espaço de utilizador, sem syscall.
//! Há um driver novo por cada tarefa que fica presa numa chamada bloqueante
//! (`conc::blocking`): essa tarefa continua na thread do seu driver, e outro driver
//! continua o round-robin ([`ensure_driver`]). Os drivers parados esperam em `driver_cv`
//! e terminam com o `shutdown`.
//!
//! **A tarefa `main`** também é uma corrotina ([`run_main`]). A thread do programa não é um
//! driver: só espera que `main` termine. Se corresse tarefas, podia ficar presa no `sleep` de
//! uma delas, e o programa não terminava quando `main` termina.
//!
//! **`unsafe`.** Está todo neste módulo: uma corrotina que muda de OS-thread
//! ([`SendCoroutine`]), o corpo de `main`, que pode ter referências a quem chama
//! ([`run_main`]), e as stacks. A justificação está em cada um.

use crate::sched::{Ctx, Sched, Scheduler};
use crate::task_ctx::TaskCtx;
use corosensei::{Coroutine, CoroutineResult, Yielder};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// A corrotina de uma tarefa: não recebe nem produz valores, só se suspende e termina.
/// Devolve, ao terminar, a maior profundidade de chamadas que a tarefa atingiu.
type TaskCoroutine = Coroutine<(), (), usize, TaskStack>;

/// Uma corrotina que pode ser retomada por outra OS-thread.
///
/// A corosensei não implementa `Send` para `Coroutine`, porque a stack suspensa pode
/// conter valores `!Send`. A nossa contém: os `Rc` do env da tarefa. Mover a corrotina
/// entre drivers é sólido pelas mesmas razões que tornam sólido o backend `threads`:
/// - **exclusão:** só o driver que a tirou de `GreenPool::parked`, sob o mutex do
///   escalonador, a pode retomar, e uma corrotina nunca está em dois sítios;
/// - **happens-before:** o driver que a suspende devolve-a ao mapa sob esse mutex, e o
///   driver que a retoma tira-a de lá sob o mesmo mutex, por isso tudo o que a tarefa
///   escreveu é visível a quem a retoma;
/// - **isolamento:** os `Rc` da stack são só desta tarefa (cada tarefa tem o seu env e
///   os valores entram como `OwnedValue`), por isso nenhuma outra thread lhes toca, nem
///   em paralelo com uma chamada bloqueante que corra fora do token;
/// - **thread-locals:** o estado do avaliador que pertence à tarefa viaja com ela no
///   `TaskCtx` dela, que está na sua stack (`task_ctx::enter`). O acesso ao `TaskCtx` não é cacheado entre
///   uma suspensão e a retoma (ver `task_ctx::with`). Os restantes thread-locals do
///   workspace estão no `THREAD_LOCAL_ALLOWLIST`, com a prova de que nenhuma suspensão
///   acontece dentro do seu escopo.
pub(crate) struct SendCoroutine(TaskCoroutine);

// SAFETY: ver a documentação de `SendCoroutine`: só uma thread de cada vez toca na
// corrotina, a passagem entre threads é ordenada pelo mutex do escalonador, e os valores
// `!Send` da stack pertencem só a esta tarefa.
unsafe impl Send for SendCoroutine {}

/// Uma stack reciclada de uma tarefa terminada.
pub(crate) struct PooledStack(TaskStack);

// SAFETY: uma `TaskStack` é uma região de memória `mmap` sem dono partilhado; só é
// movida entre threads quando nenhuma corrotina a está a usar (a sua tarefa terminou).
unsafe impl Send for PooledStack {}

/// Quantas stacks de tarefas terminadas se guardam para reutilizar. Uma stack nova custa
/// um `mmap` e uma falta de página por página tocada (em macOS arm64, ~3,5 µs para as
/// duas de uma tarefa típica), e largá-la um `munmap` (µs, com páginas tocadas). O pool
/// cobre uma fatia inteira de `spawn` em ciclo (a `main` cede o token de
/// `conc::YIELD_EVERY` em `YIELD_EVERY` passos), para que, a partir da segunda, as
/// tarefas usem stacks recicladas.
///
/// As páginas tocadas de uma stack no pool continuam residentes (devolvê-las ao kernel
/// custa mais do que reservar uma stack nova: ~34 µs com `MADV_FREE_REUSABLE` em
/// macOS). Por isso só voltam ao pool as stacks de tarefas rasas (ver
/// [`POOL_MAX_DEPTH`]): ~8 KiB cada em Linux e ~32 KiB em macOS arm64, e o pool cheio
/// fica com uns 8 / 32 MiB.
const STACK_POOL: usize = 1024;

/// A profundidade de chamadas Ayize até à qual a stack de uma tarefa terminada volta ao
/// pool. Uma tarefa que desceu mais tocou mais páginas, que ficariam residentes no pool:
/// a sua stack larga-se. Uma função nativa que use muita stack numa tarefa rasa (não
/// conta como profundidade) fica com essas páginas residentes enquanto a stack estiver
/// no pool.
const POOL_MAX_DEPTH: usize = 8;

/// Tamanho reservado (virtual) da stack de cada corrotina. Tem de caber o
/// `MAX_CALL_DEPTH` (10 000 níveis) para manter a paridade de recursão com `main`:
/// ~7,5 KiB por nível em release (75 MiB) e ~60 KiB em debug (600 MiB, como o
/// `EVAL_STACK`). Só se paga a memória que a recursão tocar.
pub(crate) const STACK_SIZE: usize = if cfg!(debug_assertions) {
    crate::eval::EVAL_STACK
} else {
    128 * 1024 * 1024
};

/// Stack dos drivers. O driver só corre o seu ciclo e larga as corrotinas que terminam;
/// o avaliador corre na stack de cada corrotina.
const DRIVER_STACK: usize = 8 * 1024 * 1024;

/// As corrotinas suspensas, por id de tarefa.
pub(crate) type Parked = HashMap<usize, SendCoroutine, BuildHasherDefault<IdHasher>>;

/// O hash de um id de tarefa: uma multiplicação.
///
/// PORQUÊ não o SipHash por omissão: cada troca tira uma corrotina do mapa e põe outra, e o hash era 12 % do
/// tempo. A protecção que ele dá não faz falta: os ids são um contador, ninguém de fora os escolhe.
#[derive(Default)]
pub(crate) struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write_usize(&mut self, id: usize) {
        // O mapa usa os bits de baixo (o sítio) e os de cima (a etiqueta): a rotação mistura os dois.
        self.0 = (self.0 ^ id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(32);
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_usize(usize::from(*b));
        }
    }
}

/// O estado do backend `green` (vive dentro do `Sched`, sob o mesmo mutex).
#[derive(Default)]
pub(crate) struct GreenPool {
    /// Corrotinas suspensas, à espera de receberem o token. Uma corrotina a correr não
    /// está aqui (o driver que a corre tirou-a).
    pub(crate) parked: Parked,
    /// Drivers parados em `driver_cv`, disponíveis.
    pub(crate) idle: usize,
    /// Dos parados, os que já foram acordados e ainda não chegaram ao mutex (só com `procs > 1`).
    pub(crate) waking: usize,
    /// Drivers vivos.
    pub(crate) drivers: usize,
    /// Onde a thread do programa espera que `main` termine (ver [`run_main`]).
    pub(crate) main_cv: Arc<Condvar>,
    stacks: Vec<PooledStack>,
}

impl GreenPool {
    /// Uma stack reciclada para uma tarefa nova, se o pool tiver alguma (senão, quem
    /// chama reserva uma com [`new_stack`], fora do mutex).
    pub(crate) fn pooled_stack(&mut self) -> Option<TaskStack> {
        self.stacks.pop().map(|PooledStack(s)| s)
    }

    /// Guarda a stack de uma tarefa terminada, que chegou a `depth` chamadas aninhadas.
    /// Com o pool cheio, ou se a tarefa desceu fundo, devolve-a, para quem chama a largar
    /// (o `munmap`) depois de soltar o mutex.
    #[must_use]
    fn recycle(&mut self, s: TaskStack, depth: usize) -> Option<TaskStack> {
        if depth <= POOL_MAX_DEPTH && self.stacks.len() < STACK_POOL {
            self.stacks.push(PooledStack(s));
            return None;
        }
        Some(s)
    }
}

/// Reserva a stack de uma tarefa nova.
pub(crate) fn new_stack() -> std::io::Result<TaskStack> {
    TaskStack::new(STACK_SIZE)
}

#[cfg(not(unix))]
pub(crate) use corosensei::stack::DefaultStack as TaskStack;

/// A stack de uma corrotina (unix): um `mmap` com `STACK_SIZE` legível e gravável, mais
/// uma página de guarda por baixo.
///
/// PORQUÊ não a `DefaultStack` da corosensei: ela reserva a região sem permissões e depois
/// faz `mprotect` de toda a stack para leitura/escrita, e esse `mprotect` de 128 MiB era
/// mais de metade do custo de um `spawn` (perfil de 400 000 `spawn` em macOS: ~55% do
/// tempo da `main` em `__mprotect`). Aqui o `mmap` já é gravável e o `mprotect` é só o da
/// página de guarda. Como na `DefaultStack`, nenhuma página é tocada: o kernel só dá
/// memória real às que a tarefa usar.
///
/// Em Linux:
/// - `MAP_NORESERVE`: a reserva não conta para o limite de memória comprometida (no modo
///   heurístico do kernel); só as páginas tocadas contam;
/// - `MADV_NOHUGEPAGE`: com o THP em `always` (o valor por omissão de muitas
///   distribuições), o kernel promovia a *huge pages* de 2 MiB stacks que usam alguns
///   KiB (~2 KiB por tarefa em média com 100 000). Falhar o `madvise` não é erro: só se
///   perde a poupança.
#[cfg(unix)]
pub(crate) struct TaskStack {
    /// O endereço mais baixo do `mmap` (o início da página de guarda).
    start: usize,
    len: usize,
}

#[cfg(unix)]
impl TaskStack {
    fn new(size: usize) -> std::io::Result<Self> {
        // SAFETY: `sysconf` não tem pré-condições.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = usize::try_from(page).ok().filter(|p| p.is_power_of_two()).ok_or_else(|| {
            std::io::Error::other("the system page size is not a power of two")
        })?;
        let len = size
            .checked_add(2 * page - 1)
            .map(|l| l & !(page - 1))
            .ok_or_else(|| std::io::Error::other("stack size overflow"))?;
        #[cfg(target_os = "linux")]
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
        #[cfg(not(target_os = "linux"))]
        let flags = libc::MAP_PRIVATE | libc::MAP_ANON;
        // SAFETY: um `mmap` anónimo novo, sem endereço pedido: não toca em memória que
        // alguém já use. O resultado só se usa depois de verificado.
        let ptr = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0)
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        // A partir daqui o `Drop` faz o `munmap`, também se o `mprotect` falhar.
        let stack = TaskStack { start: ptr as usize, len };
        // SAFETY: a primeira página do `mmap` acabado de criar, que ninguém usa.
        if unsafe { libc::mprotect(ptr, page, libc::PROT_NONE) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        #[cfg(target_os = "linux")]
        // SAFETY: o `mmap` desta stack, ainda sem corrotina; o `madvise` só muda a
        // política de huge pages, não o conteúdo nem as permissões.
        unsafe {
            libc::madvise(ptr, len, libc::MADV_NOHUGEPAGE);
        }
        Ok(stack)
    }
}

#[cfg(unix)]
impl Drop for TaskStack {
    fn drop(&mut self) {
        // SAFETY: `[start, start + len)` é o `mmap` desta stack, e a corrotina que a usava
        // já terminou ou foi largada (a corrotina é dona da stack).
        unsafe {
            libc::munmap(self.start as *mut libc::c_void, self.len);
        }
    }
}

// SAFETY: `base` e `limit` delimitam um `mmap` desta stack, vivo enquanto ela viver;
// `limit` inclui a página de guarda, como o contrato da `Stack` pede. Ambos estão
// alinhados à página, que é múltipla do `STACK_ALIGNMENT`.
#[cfg(unix)]
unsafe impl corosensei::stack::Stack for TaskStack {
    fn base(&self) -> corosensei::stack::StackPointer {
        // `start` vem de um `mmap` bem-sucedido, nunca é 0.
        corosensei::stack::StackPointer::new(self.start + self.len).unwrap_or(corosensei::stack::StackPointer::MIN)
    }

    fn limit(&self) -> corosensei::stack::StackPointer {
        corosensei::stack::StackPointer::new(self.start).unwrap_or(corosensei::stack::StackPointer::MIN)
    }
}

/// Explica porque é que o sistema recusou a stack de uma tarefa `green`.
///
/// Em Linux, cada stack gasta dois mapeamentos (a stack e a página de guarda), e o kernel
/// limita os mapeamentos por processo a `vm.max_map_count` (65 530 em várias
/// distribuições, ~32 000 tarefas vivas). O `mmap` falha então com `ENOMEM`, que não se
/// distingue de falta de espaço de endereços: compara-se o número de mapeamentos do
/// processo com o limite.
pub(crate) fn stack_refused_msg(e: &std::io::Error) -> String {
    #[cfg(target_os = "linux")]
    if let Some(msg) = max_map_count_msg(e) {
        return msg;
    }
    format!(
        "not enough address space for its stack ({e}): each green task reserves {} MiB (virtual). Raise `ulimit -v`, or keep fewer tasks alive at the same time",
        STACK_SIZE / (1024 * 1024)
    )
}

#[cfg(target_os = "linux")]
fn max_map_count_msg(e: &std::io::Error) -> Option<String> {
    if e.raw_os_error() != Some(libc::ENOMEM) {
        return None;
    }
    let limit: usize = std::fs::read_to_string("/proc/sys/vm/max_map_count")
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?.lines().count();
    // Folga: o `mmap` falhado pode ter sido o primeiro de dois, e o glibc também mapeia.
    if maps + 64 < limit {
        return None;
    }
    Some(format!(
        "the kernel's limit on memory mappings was reached ({e}): the process has {maps} mappings and `vm.max_map_count` is {limit}; each green task uses 2, so at most ~{} tasks can be alive at the same time. Raise the limit (`sudo sysctl -w vm.max_map_count=262144`), or keep fewer tasks alive",
        limit / 2
    ))
}

/// Cria a corrotina da tarefa `id`. Só começa a correr quando um driver a retomar, o
/// que acontece quando o token lhe chegar (`current == id`).
pub(crate) fn new_task(
    stack: TaskStack,
    sched: Arc<Scheduler>,
    id: usize,
    f: Box<dyn FnOnce(Ctx) + Send>,
) -> SendCoroutine {
    let co = Coroutine::with_stack(stack, move |yielder: &Yielder<(), ()>, ()| {
        let state = TaskCtx::new();
        crate::task_ctx::enter(&state, || {
            crate::task_ctx::set_yielder(yielder as *const Yielder<(), ()> as usize);
            let _fin = crate::sched::FinishGuard::new(sched.clone(), id);
            f(Ctx { sched, id });
        });
        state.max_call_depth.get()
    });
    SendCoroutine(co)
}

/// Suspende a corrotina corrente (o seu `Yielder` é `y`, de `task_ctx::yielder`): volta ao driver que a
/// retomou. Devolve quando um driver a retomar, talvez outro, noutra OS-thread.
pub(crate) fn suspend(y: usize) {
    // SAFETY: `y` foi posto em `new_task` a partir do `&Yielder` que a corosensei dá à
    // corrotina, válido durante toda a vida dela; e só a própria corrotina o lê, de dentro
    // da sua stack, enquanto corre.
    let yielder = unsafe { &*(y as *const Yielder<(), ()>) };
    let state = crate::task_ctx::leave();
    yielder.suspend(());
    crate::task_ctx::resume(state);
}

/// Garante que há um driver para retomar a corrotina que acabou de receber o token,
/// quando quem o passou não vai voltar a um driver: uma tarefa que entra numa chamada
/// bloqueante, ou alguém de fora (um temporizador). Acorda um driver parado ou cria um.
pub(crate) fn ensure_driver(sched: &Arc<Scheduler>, g: &mut Sched) {
    if g.green.idle > g.green.waking {
        if g.procs > 1 {
            g.green.waking += 1;
        }
        g.driver_cv.notify_one();
        return;
    }
    if let Err(e) = start_driver(sched, g) {
        // Sem driver, a corrotina com o token nunca corre: é preferível parar já, com a
        // causa, a deixar o programa parado para sempre.
        eprintln!("error: [E0575] cannot create a green-thread driver thread: {e}");
        g.shut_down();
    }
}

/// Os drivers criados desde [`keep_drivers`]; `None` fora dos testes que medem memória.
static KEPT: Mutex<Option<Vec<std::thread::JoinHandle<()>>>> = Mutex::new(None);

fn kept_drivers() -> MutexGuard<'static, Option<Vec<std::thread::JoinHandle<()>>>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Para os testes que medem memória: a partir daqui, [`join_drivers`] sabe por quem esperar.
///
/// Um programa devolve o resultado sem esperar pelos seus drivers, porque um pode estar preso numa chamada
/// bloqueante que nunca acaba. Mas é o último driver a sair que larga o escalonador, e quem medir antes disso conta
/// memória que já ninguém usa.
#[doc(hidden)]
pub fn keep_drivers() {
    kept_drivers().get_or_insert_with(Vec::new);
}

/// Espera que terminem as threads dos drivers criados desde [`keep_drivers`], ou desde a última espera.
#[doc(hidden)]
pub fn join_drivers() {
    // Fora do mutex: um driver que ainda corra pode criar outro.
    loop {
        let handles = kept_drivers().as_mut().map(std::mem::take).unwrap_or_default();
        if handles.is_empty() {
            return;
        }
        for h in handles {
            let _ = h.join();
        }
    }
}

/// Cria um driver.
fn start_driver(sched: &Arc<Scheduler>, g: &mut Sched) -> std::io::Result<()> {
    let s = sched.clone();
    let handle = std::thread::Builder::new()
        .name("ayize-green".into())
        .stack_size(DRIVER_STACK)
        .spawn(move || drive(s))?;
    if let Some(kept) = kept_drivers().as_mut() {
        kept.push(handle);
    }
    // O driver novo espera pelo mutex, que é de quem chama: só vê as contagens já feitas.
    g.green.drivers += 1;
    if g.procs > 1 {
        g.green.waking += 1; // conta como a caminho até entrar no ciclo
    }
    Ok(())
}

/// O ciclo de um driver: retoma a corrotina que tem o token, enquanto houver; espera em
/// `driver_cv` quando o token está com alguém que não é uma corrotina suspensa (uma tarefa
/// presa numa chamada bloqueante, ou ninguém); termina com o `shutdown`.
fn drive(sched: Arc<Scheduler>) {
    let mut g = sched.lock();
    g.green.waking = g.green.waking.saturating_sub(1);
    loop {
        if g.shutdown {
            g.green.drivers -= 1;
            return;
        }
        let cur = if g.procs > 1 {
            g.running.iter().find(|t| g.green.parked.contains_key(t)).copied()
        } else {
            Some(g.current)
        };
        if let Some((id, co)) = cur.and_then(|t| g.green.parked.remove(&t).map(|co| (t, co))) {
            if g.procs > 1 {
                // Uma corrotina que voltou a ter lugar antes de se suspender não tinha driver.
                sched.wake_drivers(&mut g, 0);
            }
            drop(g);
            g = resume(&sched, id, co);
            continue;
        }
        g.green.idle += 1;
        let cv = g.driver_cv.clone();
        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
        g.green.idle -= 1;
        g.green.waking = g.green.waking.saturating_sub(1);
    }
}

/// Retoma a corrotina da tarefa `id` até ela se suspender (volta a `parked`) ou terminar. Devolve o mutex
/// trancado: quem chama vai logo procurar a seguinte, e largá-lo para o voltar a trancar custava em cada troca.
fn resume(sched: &Scheduler, id: usize, mut co: SendCoroutine) -> MutexGuard<'_, Sched> {
    // Um pânico dentro da corrotina (um bug do interpretador) já foi contado pelo
    // `FinishGuard` da tarefa; o driver só tem de sobreviver e largar a corrotina.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| co.0.resume(())));
    match r {
        Ok(CoroutineResult::Yield(())) => {
            let mut g = sched.lock();
            g.green.parked.insert(id, co);
            if id == 0 && g.shutdown {
                // O `shutdown` veio enquanto `main` se suspendia: a thread do programa não a
                // encontrou em `parked`, e os drivers já não a retomam.
                g.green.main_cv.notify_one();
            }
            g
        }
        Ok(CoroutineResult::Return(depth)) => {
            let stack = co.0.into_stack();
            let mut g = sched.lock();
            match g.green.recycle(stack, depth) {
                None => g,
                // O `munmap` (pool cheio, ou stack funda) fora do mutex: com páginas
                // tocadas, custa µs.
                Some(excess) => {
                    drop(g);
                    drop(excess);
                    sched.lock()
                }
            }
        }
        Err(_) => {
            drop(co);
            let g = sched.lock();
            if id == 0 {
                g.green.main_cv.notify_one(); // ver `run_main`
            }
            g
        }
    }
}

/// Corre `main` (a tarefa 0) numa corrotina e espera, na thread de quem chama, que ela termine.
/// `Err` se não houver memória virtual para a stack ou uma thread para o driver.
///
/// Depois de um `shutdown` os drivers terminam sem retomar ninguém. `main` é a excepção: tem de
/// ver que foi abortada (um deadlock) e devolver o erro. É a thread que espera por ela que a retoma.
pub(crate) fn run_main<F, R>(sched: &Arc<Scheduler>, main: F) -> Result<R, String>
where
    F: FnOnce(Ctx) -> R,
{
    let refused = |e: &std::io::Error, what: &str| {
        format!("{}: cannot start `main`: {what}{e}", crate::codes::Code::E0575.as_str())
    };
    // A mesma stack que `main` tem no backend `threads`.
    let stack = TaskStack::new(crate::eval::EVAL_STACK).map_err(|e| refused(&e, "no virtual memory for its stack: "))?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    // `main` continua com o estado que esta thread já tinha.
    let state = crate::task_ctx::with(std::ptr::from_ref::<TaskCtx>);
    let s = sched.clone();
    let body = move |yielder: &Yielder<(), ()>, ()| {
        // SAFETY: o estado é o de quem chama, que está parado até receber o resultado.
        let r = crate::task_ctx::enter(unsafe { &*state }, || {
            // Quem chama também pode ser uma corrotina (um programa dentro de outro): volta no fim.
            let outer = crate::task_ctx::yielder();
            crate::task_ctx::set_yielder(yielder as *const Yielder<(), ()> as usize);
            let ctx = Ctx { sched: s.clone(), id: 0 };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| main(ctx)));
            crate::task_ctx::set_yielder(outer);
            r
        });
        let _ = tx.send(r);
        s.lock().green.main_cv.notify_one(); // sob o mutex: quem espera não o perde
        usize::MAX // esta stack é maior do que as das tarefas: não vai para o pool
    };
    // SAFETY: `body` pode ter referências que só vivem enquanto esta função corre, e pode ter
    // valores `!Send` (os `Rc` de quem chama).
    // - Tempo de vida: esta função só devolve `Ok` (ou propaga o pânico) depois de receber o
    //   resultado, e nessa altura `main` já foi consumida e o resultado já saiu da corrotina. O que
    //   falta correr só usa `s` e `tx`, que não têm referências de quem chama. Nos dois `return Err`,
    //   a corrotina já foi largada: ou não chegou a começar, ou entrou em pânico.
    // - Threads: esta thread está parada enquanto `main` corre noutra, e a passagem nos dois
    //   sentidos é ordenada pelo mutex do escalonador, como em `SendCoroutine`.
    let co = SendCoroutine(unsafe { Coroutine::with_stack_unchecked(stack, body) });
    let mut g = sched.lock();
    g.green.parked.insert(0, co);
    if let Err(e) = start_driver(sched, &mut g) {
        let unstarted = g.green.parked.remove(&0);
        drop(g);
        drop(unstarted);
        return Err(refused(&e, "no thread for its driver: "));
    }
    let r = loop {
        match rx.try_recv() {
            Ok(done) => break done,
            Err(TryRecvError::Empty) => {}
            // O pânico de `main` vem no resultado. Este foi à volta dela, e a corrotina já foi largada.
            Err(TryRecvError::Disconnected) => {
                return Err("[E0500] internal interpreter error (this is a bug; please report)".into())
            }
        }
        if g.shutdown {
            if let Some(co) = g.green.parked.remove(&0) {
                drop(g);
                // `main` retoma e acaba aqui: o estado desta thread volta depois (pode ser o de outro
                // programa, à espera deste).
                let mine = crate::task_ctx::leave();
                g = resume(sched, 0, co);
                crate::task_ctx::resume(mine);
                continue;
            }
        }
        let cv = g.green.main_cv.clone();
        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
    };
    drop(g);
    r.map_err(|p| std::panic::resume_unwind(p))
}

/// Larga, numa thread à parte, as corrotinas que ficaram suspensas quando `main`
/// terminou. Largar uma corrotina suspensa desenrola a sua stack (`force_unwind`), o que
/// corre os destrutores da tarefa. Fazê-lo noutra thread não atrasa a saída do programa
/// e não suja o `TaskCtx` da thread de `main`.
pub(crate) fn reap(parked: Parked) {
    if parked.is_empty() {
        return;
    }
    let reaped = std::thread::Builder::new()
        .name("ayize-green-reaper".into())
        .stack_size(DRIVER_STACK)
        .spawn(move || {
            for (_, co) in parked {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(co)));
            }
        });
    // Sem thread, as corrotinas ficam por largar: a memória volta ao SO quando o processo
    // sair, que é o que está a acontecer.
    drop(reaped);
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn stack_recusada_sem_limite_de_mapeamentos_fala_de_espaco_de_enderecos() {
        // Longe do `vm.max_map_count`, um ENOMEM é falta de espaço de endereços.
        let e = std::io::Error::from_raw_os_error(libc::ENOMEM);
        assert!(stack_refused_msg(&e).contains("address space"), "{}", stack_refused_msg(&e));
        let e = std::io::Error::from_raw_os_error(libc::EAGAIN);
        assert!(stack_refused_msg(&e).contains("address space"));
    }

    #[test]
    fn stacks_sem_huge_pages() {
        use corosensei::stack::Stack;
        let s = new_stack().expect("stack");
        let start = s.limit().get();
        let maps = std::fs::read_to_string("/proc/self/smaps").expect("smaps");
        let mut in_stack = false;
        let mut seen = false;
        for l in maps.lines() {
            if let Some((range, _)) = l.split_once(' ') {
                if let Some((a, _)) = range.split_once('-') {
                    if let Ok(a) = usize::from_str_radix(a, 16) {
                        in_stack = a == start || a == start + 4096;
                        continue;
                    }
                }
            }
            if in_stack && l.starts_with("VmFlags:") {
                assert!(l.contains(" nh"), "stack sem `nh` (MADV_NOHUGEPAGE): {l}");
                seen = true;
            }
        }
        assert!(seen, "stack não encontrada em /proc/self/smaps");
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn stack_de_tarefa_funda_nao_volta_ao_pool() {
        // As páginas de uma stack no pool ficam residentes: a de uma tarefa que desceu
        // fundo larga-se, e com o pool cheio a stack volta a quem a largou (fora do mutex).
        let mut pool = GreenPool::default();
        assert!(pool.recycle(new_stack().expect("stack"), POOL_MAX_DEPTH + 1).is_some());
        assert!(pool.pooled_stack().is_none());
        assert!(pool.recycle(new_stack().expect("stack"), POOL_MAX_DEPTH).is_none());
        assert!(pool.pooled_stack().is_some());
        for _ in 0..STACK_POOL {
            assert!(pool.recycle(new_stack().expect("stack"), 1).is_none());
        }
        assert!(pool.recycle(new_stack().expect("stack"), 1).is_some(), "pool cheio");
    }

    #[cfg(unix)]
    #[test]
    fn stack_de_tarefa_tem_a_guarda_por_baixo_e_o_resto_gravavel() {
        use corosensei::stack::{Stack, STACK_ALIGNMENT};
        let s = new_stack().expect("stack");
        let (base, limit) = (s.base().get(), s.limit().get());
        assert_eq!(base % STACK_ALIGNMENT, 0);
        assert_eq!(limit % STACK_ALIGNMENT, 0);
        // SAFETY: `sysconf` não tem pré-condições.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).expect("page");
        assert!(base - limit >= STACK_SIZE + page);
        // A última palavra da stack e a primeira acima da guarda são graváveis.
        // SAFETY: ambos os endereços estão dentro do `mmap` desta stack, fora da guarda.
        unsafe {
            std::ptr::write_volatile((base - 8) as *mut u64, 7);
            std::ptr::write_volatile((limit + page) as *mut u64, 7);
        }
    }
}
