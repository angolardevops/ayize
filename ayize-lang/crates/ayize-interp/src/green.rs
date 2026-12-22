//! Green threads para `spawn` (AEP-0029, F2): cada tarefa é uma corrotina com stack
//! própria, e não uma OS-thread. Activam-se com `AYIZE_SCHED=green`; o backend por
//! omissão continua a ser `threads`.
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
//! **A tarefa `main`** não é uma corrotina: corre na thread do programa e espera pela vez
//! no seu `Condvar`, como no backend `threads`. Assim, quando `main` termina, o programa
//! termina já, mesmo com tarefas presas num `sleep`. O custo é que passar o token entre
//! `main` e uma tarefa acorda uma OS-thread; entre duas tarefas `spawn`, não.
//!
//! **`unsafe`.** Está todo neste módulo, e é o de [`SendCoroutine`]: uma corrotina que
//! muda de OS-thread. Ver a justificação lá.

use crate::sched::{Ctx, Sched, Scheduler};
use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult, Yielder};
use std::collections::HashMap;
use std::sync::Arc;

/// A corrotina de uma tarefa: não recebe nem produz valores, só se suspende e termina.
type TaskCoroutine = Coroutine<(), (), (), DefaultStack>;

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
///   `TaskState` (`task_ctx::take`/`install`). O acesso ao `TaskCtx` não é cacheado entre
///   uma suspensão e a retoma (ver `task_ctx::with`). Os restantes thread-locals do
///   workspace estão no `THREAD_LOCAL_ALLOWLIST`, com a prova de que nenhuma suspensão
///   acontece dentro do seu escopo.
pub(crate) struct SendCoroutine(TaskCoroutine);

// SAFETY: ver a documentação de `SendCoroutine`: só uma thread de cada vez toca na
// corrotina, a passagem entre threads é ordenada pelo mutex do escalonador, e os valores
// `!Send` da stack pertencem só a esta tarefa.
unsafe impl Send for SendCoroutine {}

/// Uma stack reciclada de uma tarefa terminada.
pub(crate) struct PooledStack(DefaultStack);

// SAFETY: uma `DefaultStack` é uma região de memória `mmap` sem dono partilhado; só é
// movida entre threads quando nenhuma corrotina a está a usar (a sua tarefa terminou).
unsafe impl Send for PooledStack {}

/// Quantas stacks de tarefas terminadas se guardam para reutilizar: `spawn` em ciclo não
/// faz `mmap`/`munmap` a cada tarefa. As páginas já tocadas de uma stack reciclada
/// continuam residentes (não há `madvise`), por isso o pool é pequeno.
const STACK_POOL: usize = 64;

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

/// O estado do backend `green` (vive dentro do `Sched`, sob o mesmo mutex).
#[derive(Default)]
pub(crate) struct GreenPool {
    /// Corrotinas suspensas, à espera de receberem o token. Uma corrotina a correr não
    /// está aqui (o driver que a corre tirou-a).
    pub(crate) parked: HashMap<usize, SendCoroutine>,
    /// Drivers parados em `driver_cv`, disponíveis.
    pub(crate) idle: usize,
    /// Drivers vivos.
    pub(crate) drivers: usize,
    stacks: Vec<PooledStack>,
}

impl GreenPool {
    /// Uma stack para uma tarefa nova: do pool, ou reservada agora.
    pub(crate) fn stack(&mut self) -> std::io::Result<DefaultStack> {
        match self.stacks.pop() {
            Some(PooledStack(s)) => Ok(s),
            None => DefaultStack::new(STACK_SIZE),
        }
    }

    fn recycle(&mut self, s: DefaultStack) {
        if self.stacks.len() < STACK_POOL {
            self.stacks.push(PooledStack(s));
        }
    }
}

/// Cria a corrotina da tarefa `id`. Só começa a correr quando um driver a retomar, o
/// que acontece quando o token lhe chegar (`current == id`).
pub(crate) fn new_task(
    stack: DefaultStack,
    sched: Arc<Scheduler>,
    id: usize,
    f: Box<dyn FnOnce(Ctx) + Send>,
) -> SendCoroutine {
    let co = Coroutine::with_stack(stack, move |yielder: &Yielder<(), ()>, ()| {
        // A thread do driver tem o estado de uma tarefa nova; a partir daqui é desta.
        crate::task_ctx::set_yielder(yielder as *const Yielder<(), ()> as usize);
        {
            let _fin = crate::sched::FinishGuard::new(sched.clone(), id);
            f(Ctx { sched, id });
        }
        // O estado da tarefa larga-se aqui, na stack dela, e não no driver.
        drop(crate::task_ctx::take());
    });
    SendCoroutine(co)
}

/// Suspende a corrotina corrente (o seu `Yielder` é `y`, lido com
/// `task_ctx::yielder` ANTES de o estado da tarefa sair da thread): volta ao driver que a
/// retomou. Devolve quando um driver a retomar, talvez outro, noutra OS-thread.
pub(crate) fn suspend(y: usize) {
    // SAFETY: `y` foi posto em `new_task` a partir do `&Yielder` que a corosensei dá à
    // corrotina, válido durante toda a vida dela; e só a própria corrotina o lê, de dentro
    // da sua stack, enquanto corre.
    let yielder = unsafe { &*(y as *const Yielder<(), ()>) };
    yielder.suspend(());
}

/// Garante que há um driver para retomar a corrotina que acabou de receber o token,
/// quando quem o passou não vai voltar a um driver: `main`, ou uma tarefa que entra numa
/// chamada bloqueante. Acorda um driver parado ou cria um.
pub(crate) fn ensure_driver(sched: &Arc<Scheduler>, g: &mut Sched) {
    if g.green.idle > 0 {
        g.driver_cv.notify_one();
        return;
    }
    g.green.drivers += 1;
    let s = sched.clone();
    let spawned = std::thread::Builder::new()
        .name("ayize-green".into())
        .stack_size(DRIVER_STACK)
        .spawn(move || drive(s));
    if let Err(e) = spawned {
        g.green.drivers -= 1;
        // Sem driver, a corrotina com o token nunca corre: é preferível parar já, com a
        // causa, a deixar o programa parado para sempre.
        eprintln!("error: [E0575] cannot create a green-thread driver thread: {e}");
        g.shut_down();
    }
}

/// O ciclo de um driver: retoma a corrotina que tem o token, enquanto houver; espera em
/// `driver_cv` quando o token está com alguém que não é uma corrotina suspensa (`main`,
/// uma tarefa presa numa chamada bloqueante, ou ninguém); termina com o `shutdown`.
fn drive(sched: Arc<Scheduler>) {
    loop {
        let (id, mut co) = {
            let mut g = sched.lock();
            loop {
                if g.shutdown {
                    g.green.drivers -= 1;
                    return;
                }
                let cur = g.current;
                if let Some(co) = g.green.parked.remove(&cur) {
                    break (cur, co);
                }
                g.green.idle += 1;
                let cv = g.driver_cv.clone();
                g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                g.green.idle -= 1;
            }
        };
        // Um pânico dentro da corrotina (um bug do interpretador) já foi contado pelo
        // `FinishGuard` da tarefa; o driver só tem de sobreviver e largar a corrotina.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| co.0.resume(())));
        match r {
            Ok(CoroutineResult::Yield(())) => {
                sched.lock().green.parked.insert(id, co);
            }
            Ok(CoroutineResult::Return(())) => {
                let stack = co.0.into_stack();
                sched.lock().green.recycle(stack);
            }
            Err(_) => {
                // A corrotina terminou em pânico: o estado dela ficou na thread do
                // driver; larga-o para o driver continuar limpo.
                drop(crate::task_ctx::take());
                drop(co);
            }
        }
    }
}

/// Larga, numa thread à parte, as corrotinas que ficaram suspensas quando `main`
/// terminou. Largar uma corrotina suspensa desenrola a sua stack (`force_unwind`), o que
/// corre os destrutores da tarefa. Fazê-lo noutra thread não atrasa a saída do programa
/// e não suja o `TaskCtx` da thread de `main`.
pub(crate) fn reap(parked: HashMap<usize, SendCoroutine>) {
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
