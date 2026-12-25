//! Quem pode correr a seguir, com vários lugares (`AYIZE_PROCS` > 1, AEP-0031 F1).
//!
//! PORQUÊ não percorrer as tarefas: com vários lugares, a pergunta faz-se em cada mensagem e não só em cada
//! bloqueio. 4 000 tarefas paradas tornavam um programa de trocas quase 5 vezes mais lento. PORQUÊ não o
//! índice de um só lugar ([`crate::turn`]): esse serve a ordem de criação, que aqui não se promete.
//!
//! Uma fila FIFO com duas espécies de entradas: tarefas que podem correr já, e canais que mudaram e podem
//! ter desbloqueado alguém. Cada canal sabe quem espera nele, por ordem de chegada, por isso tirar uma
//! entrada da fila custa o mesmo haja uma tarefa à espera ou milhares.
//!
//! **Invariante:** se uma tarefa bloqueada num canal pode avançar, o canal está na fila. Por isso toda a
//! mudança de um canal chama [`Ready::touch`]. Os builds de debug verificam-no (`Sched::dispatch`), e o
//! detector de deadlock volta a procurar em todas antes de abortar o programa.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Entry {
    Task(usize),
    Chan(usize),
}

/// O que uma tarefa acordada vai fazer ao canal.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Claim {
    Recv,
    Send,
}

/// Como uma tarefa espera num canal.
#[derive(Clone, Copy)]
pub(crate) enum Role {
    Recv,
    Send,
    /// Caso *send* de um `select`: num canal sem buffer, depende de haver um receptor.
    SelectSend,
    /// À espera de que o canal tenha entregado tantas mensagens.
    Delivered(u64),
}

/// Quem espera num canal. As chaves começam pelo que decide a ordem: a chegada, ou o nº de mensagens.
#[derive(Default)]
pub(crate) struct Waiters {
    pub(crate) recv: BTreeSet<(u64, usize)>,
    pub(crate) send: BTreeSet<(u64, usize)>,
    pub(crate) select_send: BTreeSet<(u64, usize)>,
    pub(crate) delivered: BTreeSet<(u64, usize)>,
    /// Tarefas já acordadas que ainda não receberam (ou enviaram): a mensagem (ou o espaço) é delas, e
    /// acordar outra para o mesmo era em vão.
    pub(crate) claimed_recv: usize,
    pub(crate) claimed_send: usize,
}

impl Waiters {
    pub(crate) fn nobody(&self) -> bool {
        self.recv.is_empty() && self.send.is_empty() && self.select_send.is_empty() && self.delivered.is_empty()
    }
}

#[derive(Default)]
pub(crate) struct Ready {
    queue: VecDeque<Entry>,
    /// O que está em `queue`, para nada lá estar duas vezes.
    tasks: HashSet<usize>,
    chans: HashSet<usize>,
    waiters: BTreeMap<usize, Waiters>,
    /// Onde espera cada tarefa, com as chaves para a retirar.
    waiting: BTreeMap<usize, Vec<(usize, Role)>>,
    arrivals: BTreeMap<usize, u64>,
    next_arrival: u64,
    claims: BTreeMap<usize, (usize, Claim)>,
}

impl Ready {
    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub(crate) fn no_claims(&self) -> bool {
        self.claims.is_empty()
    }

    pub(crate) fn pop(&mut self) -> Option<Entry> {
        let e = self.queue.pop_front()?;
        match e {
            Entry::Task(t) => self.tasks.remove(&t),
            Entry::Chan(c) => self.chans.remove(&c),
        };
        Some(e)
    }

    /// A tarefa `t` pode correr.
    pub(crate) fn push(&mut self, t: usize) {
        if self.tasks.insert(t) {
            self.queue.push_back(Entry::Task(t));
        }
    }

    /// O canal `ch` mudou.
    pub(crate) fn touch(&mut self, ch: usize) {
        if self.waiters.get(&ch).is_some_and(|w| !w.nobody()) && self.chans.insert(ch) {
            self.queue.push_back(Entry::Chan(ch));
        }
    }

    pub(crate) fn waiters(&self, ch: usize) -> Option<&Waiters> {
        self.waiters.get(&ch)
    }

    /// A tarefa `t` vai esperar em todos os `on`.
    pub(crate) fn wait(&mut self, t: usize, on: Vec<(usize, Role)>) {
        let n = self.next_arrival;
        self.next_arrival += 1;
        for &(ch, role) in &on {
            let w = self.waiters.entry(ch).or_default();
            match role {
                Role::Recv => w.recv.insert((n, t)),
                Role::Send => w.send.insert((n, t)),
                Role::SelectSend => w.select_send.insert((n, t)),
                Role::Delivered(k) => w.delivered.insert((k, t)),
            };
            // Chegou um receptor: um `select` a enviar para este canal pode ter ficado pronto.
            if matches!(role, Role::Recv) && !w.select_send.is_empty() {
                self.touch(ch);
            }
        }
        self.arrivals.insert(t, n);
        self.waiting.insert(t, on);
    }

    /// A tarefa `t` já não espera em canal nenhum, e o que lhe estava reservado fica para outra.
    pub(crate) fn forget(&mut self, t: usize) {
        self.unwait(t);
        if let Some((ch, what)) = self.claims.remove(&t) {
            if let Some(w) = self.waiters.get_mut(&ch) {
                match what {
                    Claim::Recv => w.claimed_recv -= 1,
                    Claim::Send => w.claimed_send -= 1,
                }
            }
            self.touch(ch);
            self.tidy(ch);
        }
    }

    /// A tarefa `t` vai ser acordada: sai das listas de espera, com `what` do canal `ch` reservado.
    pub(crate) fn wake(&mut self, t: usize, ch: usize, what: Option<Claim>) {
        self.unwait(t);
        if let Some(what) = what {
            let w = self.waiters.entry(ch).or_default();
            match what {
                Claim::Recv => w.claimed_recv += 1,
                Claim::Send => w.claimed_send += 1,
            }
            self.claims.insert(t, (ch, what));
        }
        self.touch(ch); // pode haver mais quem possa avançar
    }

    fn unwait(&mut self, t: usize) {
        let Some(on) = self.waiting.remove(&t) else { return };
        let n = self.arrivals.remove(&t).unwrap_or_default();
        for (ch, role) in on {
            if let Some(w) = self.waiters.get_mut(&ch) {
                match role {
                    Role::Recv => w.recv.remove(&(n, t)),
                    Role::Send => w.send.remove(&(n, t)),
                    Role::SelectSend => w.select_send.remove(&(n, t)),
                    Role::Delivered(k) => w.delivered.remove(&(k, t)),
                };
            }
            self.tidy(ch);
        }
    }

    fn tidy(&mut self, ch: usize) {
        if self.waiters.get(&ch).is_some_and(|w| w.nobody() && w.claimed_recv + w.claimed_send == 0) {
            self.waiters.remove(&ch);
        }
    }
}
