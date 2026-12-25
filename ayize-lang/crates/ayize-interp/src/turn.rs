//! De quem é a vez a seguir, com um só lugar (`AYIZE_PROCS` = 1): o round-robin por ordem de criação.
//!
//! PORQUÊ não perguntar a cada tarefa se pode correr: cada bloqueio custava o número de tarefas VIVAS, e
//! 2 000 tarefas paradas tornavam uma troca de mensagens mais de dez vezes mais lenta.
//!
//! Guardam-se as *candidatas*, por ordem de criação. Quando um canal muda, todas as que esperam nele da mesma
//! maneira podem avançar ou nenhuma pode, por isso basta ser candidata a próxima delas a partir de quem tem
//! a vez: com milhares à espera do mesmo canal, cada mensagem mexe numa.
//!
//! **Invariante:** a primeira tarefa que pode correr, a contar de quem tem a vez, é candidata. Uma
//! candidata pode já não poder correr, e isso vê-se quando chega a vez dela. Os builds de debug comparam
//! cada escolha com a procura em todas (`Sched::pick_next`), e o detector de deadlock volta a procurar em
//! todas antes de abortar o programa.

use std::collections::BTreeSet;
use std::ops::Bound::{Excluded, Unbounded};

/// Até quantos ids um [`Ids`] é uma lista.
const FEW: usize = 32;

/// Um conjunto de tarefas por ordem de criação.
///
/// PORQUÊ não só o `BTreeSet`: quase sempre há zero ou uma, e cada bloqueio alocava e largava um nó. A lista
/// guarda a memória; a árvore é para as milhares.
pub(crate) enum Ids {
    Few(Vec<usize>),
    Many(BTreeSet<usize>),
}

impl Default for Ids {
    fn default() -> Self {
        Ids::Few(Vec::new())
    }
}

impl Ids {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Ids::Few(v) => v.is_empty(),
            Ids::Many(s) => s.is_empty(),
        }
    }

    #[inline]
    pub(crate) fn insert(&mut self, t: usize) {
        match self {
            Ids::Few(v) => {
                let Err(at) = v.binary_search(&t) else { return };
                if v.len() < FEW {
                    v.insert(at, t);
                } else {
                    let mut many: BTreeSet<usize> = v.iter().copied().collect();
                    many.insert(t);
                    *self = Ids::Many(many);
                }
            }
            Ids::Many(s) => {
                s.insert(t);
            }
        }
    }

    #[inline]
    pub(crate) fn remove(&mut self, t: usize) {
        match self {
            Ids::Few(v) => {
                if let Ok(at) = v.binary_search(&t) {
                    v.remove(at);
                }
            }
            Ids::Many(s) => {
                s.remove(&t);
                if s.is_empty() {
                    *self = Ids::default();
                }
            }
        }
    }

    #[inline]
    pub(crate) fn first(&self) -> Option<usize> {
        match self {
            Ids::Few(v) => v.first().copied(),
            Ids::Many(s) => s.first().copied(),
        }
    }

    /// A primeira criada depois de `me`.
    #[inline]
    pub(crate) fn after(&self, me: usize) -> Option<usize> {
        match self {
            Ids::Few(v) => v.get(v.partition_point(|t| *t <= me)).copied(),
            Ids::Many(s) => s.range((Excluded(me), Unbounded)).next().copied(),
        }
    }

    /// Como [`Self::after`], dando a volta; a própria `me` fica para o fim.
    #[inline]
    pub(crate) fn next(&self, me: usize) -> Option<usize> {
        self.after(me).or_else(|| self.first())
    }
}

/// Quem espera num canal, pelo que lhe falta para avançar.
#[derive(Default)]
pub(crate) struct Waiting {
    pub(crate) recv: Ids,
    pub(crate) send: Ids,
    /// Casos *send* de um `select`: num canal sem buffer, dependem de haver um receptor.
    pub(crate) select_send: Ids,
    /// Quem espera que o canal tenha entregado tantas mensagens. Tem no máximo uma: um canal sem buffer
    /// só aceita a mensagem seguinte depois de entregar esta.
    pub(crate) delivered: Vec<(u64, usize)>,
}

impl Waiting {
    #[inline]
    pub(crate) fn nobody(&self) -> bool {
        self.recv.is_empty() && self.send.is_empty() && self.select_send.is_empty() && self.delivered.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lista e a árvore respondem o mesmo que um `BTreeSet`, também ao passar de uma para a outra.
    #[test]
    fn ids_e_um_conjunto_ordenado() {
        let (mut ids, mut certo) = (Ids::default(), BTreeSet::new());
        let (mut x, mut arvores) = (7u64, 0);
        for i in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let t = (x >> 20) as usize % 100;
            // enche e esvazia por fases, para atravessar o limite nos dois sentidos
            if (x >> 50) % 16 < if (i / 1000) % 2 == 0 { 12 } else { 0 } {
                ids.insert(t);
                certo.insert(t);
            } else {
                ids.remove(t);
                certo.remove(&t);
            }
            arvores += usize::from(matches!(ids, Ids::Many(_)));
            assert_eq!(ids.is_empty(), certo.is_empty());
            assert_eq!(ids.first(), certo.first().copied());
            assert_eq!(ids.after(t), certo.range(t + 1..).next().copied());
            assert_eq!(ids.next(t), certo.range(t + 1..).next().or(certo.first()).copied());
        }
        assert!((1_000..19_000).contains(&arvores), "{arvores}");
    }
}
