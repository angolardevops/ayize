//! Filas (`queue`) nativas — gestão de filas ao estilo de uma fila de trabalhos
//! (job queue), com **prioridade**, *pop* **bloqueante** (espera por trabalho) e
//! consumidores em **paralelo**. Uma fila é um *handle* (id num registo global), tal
//! como um canal — por isso atravessa goroutines (`spawn`) **e** workers `parallel.map`
//! por valor, permitindo um padrão produtor/consumidor com paralelismo real.
//!
//! Itens são guardados como `SendValue` (subconjunto seguro, `Send`) — o mesmo snapshot
//! do `parallel`. Determinismo da ordem: maior prioridade primeiro; empate = FIFO (ordem
//! de inserção). Pop bloqueante acorda por `Condvar`; uma fila **fechada** e vazia
//! devolve "sem item" (sinal de fim para os consumidores).

use crate::parallel::SendValue;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::{Condvar, Mutex, OnceLock};

struct Item {
    priority: i64,
    seq: u64, // ordem de inserção (desempate FIFO)
    val: SendValue,
}
impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}
impl Eq for Item {}
impl Ord for Item {
    fn cmp(&self, other: &Self) -> Ordering {
        // max-heap: maior prioridade primeiro; depois MENOR seq (FIFO) → Reverse no seq.
        self.priority.cmp(&other.priority).then(other.seq.cmp(&self.seq))
    }
}
impl PartialOrd for Item {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct Q {
    heap: BinaryHeap<Item>,
    closed: bool,
}

struct Registry {
    queues: Vec<Q>,
    seq: u64,
}

fn reg() -> &'static (Mutex<Registry>, Condvar) {
    static R: OnceLock<(Mutex<Registry>, Condvar)> = OnceLock::new();
    R.get_or_init(|| (Mutex::new(Registry { queues: Vec::new(), seq: 0 }), Condvar::new()))
}

/// Recupera de um lock envenenado (uma thread entrou em pânico) — preferível a propagar
/// o pânico para todas as outras (pilar de robustez).
fn lock() -> std::sync::MutexGuard<'static, Registry> {
    reg().0.lock().unwrap_or_else(|p| p.into_inner())
}

/// Cria uma fila nova e devolve o seu id.
pub(crate) fn new_queue() -> usize {
    let mut r = lock();
    r.queues.push(Q { heap: BinaryHeap::new(), closed: false });
    r.queues.len() - 1
}

/// Enfileira `val` com `priority` (maior = sai primeiro; 0 = FIFO). `Err` se a fila não
/// existir ou estiver fechada.
pub(crate) fn push(id: usize, val: SendValue, priority: i64) -> Result<(), String> {
    {
        let mut r = lock();
        r.seq += 1;
        let seq = r.seq;
        let q = r.queues.get_mut(id).ok_or("queue: id inválido")?;
        if q.closed {
            return Err("queue: fila fechada".to_string());
        }
        q.heap.push(Item { priority, seq, val });
    }
    reg().1.notify_all(); // acorda consumidores bloqueados
    Ok(())
}

/// Retira sem bloquear: `Some` se houver item, `None` se vazia.
pub(crate) fn try_pop(id: usize) -> Option<SendValue> {
    let mut r = lock();
    r.queues.get_mut(id).and_then(|q| q.heap.pop()).map(|it| it.val)
}

/// Resultado de um [`try_pop_status`]: distingue "vazia mas aberta" (vale a pena
/// re-tentar) de "fechada e vazia" (fim de stream).
pub(crate) enum PopStatus {
    Item(SendValue),
    Empty,
    Closed,
}

/// Retira sem bloquear, distinguindo vazio-aberto de fechado — a base do recv
/// COOPERATIVO (`conc::queue_recv` dentro do escalonador, que não pode bloquear a
/// thread segurando o token).
pub(crate) fn try_pop_status(id: usize) -> PopStatus {
    let mut r = lock();
    match r.queues.get_mut(id) {
        None => PopStatus::Closed,
        Some(q) => match q.heap.pop() {
            Some(it) => PopStatus::Item(it.val),
            None if q.closed => PopStatus::Closed,
            None => PopStatus::Empty,
        },
    }
}

/// Retira **bloqueando** até haver item. `None` se a fila for fechada e ficar vazia
/// (sinal de fim para o consumidor).
pub(crate) fn pop_blocking(id: usize) -> Option<SendValue> {
    pop_until(id, None)
}

/// [`pop_blocking`] que desiste quando `stop()` for verdade. Consulta-o em fatias, como o I/O com
/// `Context`: o condvar é o das filas todas, e quem pede para parar não o conhece.
pub(crate) fn pop_until(id: usize, stop: Option<&dyn Fn() -> bool>) -> Option<SendValue> {
    let (m, cv) = reg();
    let mut r = m.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        match r.queues.get_mut(id) {
            None => return None,
            Some(q) => {
                if let Some(it) = q.heap.pop() {
                    return Some(it.val);
                }
                if q.closed {
                    return None;
                }
            }
        }
        r = match stop {
            None => cv.wait(r).unwrap_or_else(|p| p.into_inner()),
            Some(stop) if stop() => return None,
            Some(_) => cv.wait_timeout(r, STOP_SLICE).unwrap_or_else(|p| p.into_inner()).0,
        };
    }
}

/// De quanto em quanto tempo uma espera numa fila vê se a tarefa foi cancelada.
const STOP_SLICE: std::time::Duration = std::time::Duration::from_millis(20);

/// Nº de itens na fila (0 se não existir).
pub(crate) fn len(id: usize) -> usize {
    lock().queues.get(id).map(|q| q.heap.len()).unwrap_or(0)
}

/// Espreita o próximo item sem o retirar (clone).
pub(crate) fn peek(id: usize) -> Option<SendValue> {
    lock().queues.get(id).and_then(|q| q.heap.peek()).map(|it| it.val.clone())
}

/// Fecha a fila: novos `push` falham; os consumidores bloqueados acordam e, ao esvaziar,
/// recebem `None` (fim).
pub(crate) fn close(id: usize) {
    {
        let mut r = lock();
        if let Some(q) = r.queues.get_mut(id) {
            q.closed = true;
        }
    }
    reg().1.notify_all();
}

pub(crate) fn is_closed(id: usize) -> bool {
    lock().queues.get(id).map(|q| q.closed).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_e_prioridade() {
        let q = new_queue();
        push(q, SendValue::Int(1), 0).unwrap();
        push(q, SendValue::Int(2), 0).unwrap();
        push(q, SendValue::Int(9), 5).unwrap(); // prioridade alta → sai primeiro
        let pop_int = |q| match try_pop(q) {
            Some(SendValue::Int(n)) => n,
            _ => panic!("esperado int"),
        };
        assert_eq!(pop_int(q), 9); // prioridade 5
        assert_eq!(pop_int(q), 1); // FIFO entre prioridade 0
        assert_eq!(pop_int(q), 2);
        assert_eq!(len(q), 0);
        assert!(try_pop(q).is_none());
    }

    #[test]
    fn fechada_recusa_push_e_termina_consumidor() {
        let q = new_queue();
        push(q, SendValue::Int(7), 0).unwrap();
        close(q);
        assert!(push(q, SendValue::Int(8), 0).is_err()); // fechada → erro
        assert!(matches!(pop_blocking(q), Some(SendValue::Int(7)))); // ainda drena o que lá estava
        assert!(pop_blocking(q).is_none()); // vazia + fechada → fim
        assert!(is_closed(q));
    }

    #[test]
    fn pop_bloqueante_acorda_com_push_de_outra_thread() {
        let q = new_queue();
        let h = std::thread::spawn(move || pop_blocking(q)); // bloqueia (fila vazia)
        std::thread::sleep(std::time::Duration::from_millis(20));
        push(q, SendValue::Str("oi".into()), 0).unwrap(); // produtor noutra thread
        assert!(matches!(h.join().unwrap(), Some(SendValue::Str(s)) if s == "oi"));
    }

    #[test]
    fn produtor_consumidores_paralelos_nao_perdem_itens() {
        // 1 produtor, vários consumidores em threads reais: cada item é entregue uma vez.
        let q = new_queue();
        let n = 500;
        for i in 0..n {
            push(q, SendValue::Int(i), 0).unwrap();
        }
        close(q);
        let mut handles = Vec::new();
        for _ in 0..8 {
            handles.push(std::thread::spawn(move || {
                let mut got = Vec::new();
                while let Some(SendValue::Int(v)) = pop_blocking(q) {
                    got.push(v);
                }
                got
            }));
        }
        let mut all: Vec<i64> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
        all.sort();
        assert_eq!(all, (0..n).collect::<Vec<_>>(), "cada item entregue exatamente uma vez");
    }
}
