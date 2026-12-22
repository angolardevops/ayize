//! `heap` — fila de prioridade (binary heap) determinística e ESTÁVEL.
//!
//! PORQUÊ não usar o `std::collections::BinaryHeap` directamente: com prioridades
//! iguais, a ordem de saída do `BinaryHeap` depende da forma interna da árvore (não é
//! especificada). Um escalonador de tarefas, um Dijkstra ou um top-k que corre duas
//! vezes com os mesmos dados tem de dar a mesma resposta (invariante de determinismo).
//! Por isso cada entrada leva um número de sequência de inserção, e a ordem é
//! `(chave, seq)`: nos empates sai primeiro quem entrou primeiro (FIFO), tanto na
//! heap mínima como na máxima — o `max` inverte só a chave, nunca a sequência.
//!
//! A ordem das chaves é a do `K: Ord` (total). A ponte (`ayize-interp`) é quem garante
//! que as chaves `.az` têm uma ordem total (rejeita `NaN` e tipos misturados) antes de
//! as pôr aqui.

use std::cmp::Ordering;

#[derive(Debug, Clone)]
struct Entry<K, T> {
    key: K,
    seq: u64,
    item: T,
}

/// Heap de prioridade com desempate por ordem de inserção.
#[derive(Debug, Clone)]
pub struct Heap<K, T> {
    data: Vec<Entry<K, T>>,
    next_seq: u64,
    max: bool,
}

impl<K: Ord, T> Heap<K, T> {
    /// Heap mínima (sai a MENOR chave primeiro).
    pub fn min() -> Self {
        Heap {
            data: Vec::new(),
            next_seq: 0,
            max: false,
        }
    }

    /// Heap máxima (sai a MAIOR chave primeiro; empates continuam FIFO).
    pub fn max() -> Self {
        Heap {
            data: Vec::new(),
            next_seq: 0,
            max: true,
        }
    }

    pub fn is_max(&self) -> bool {
        self.max
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// `true` se `a` deve sair antes de `b`.
    fn before(&self, a: &Entry<K, T>, b: &Entry<K, T>) -> bool {
        let by_key = if self.max {
            b.key.cmp(&a.key)
        } else {
            a.key.cmp(&b.key)
        };
        match by_key {
            Ordering::Less => true,
            Ordering::Greater => false,
            Ordering::Equal => a.seq < b.seq,
        }
    }

    pub fn push(&mut self, key: K, item: T) {
        let seq = self.next_seq;
        // 2^64 inserções não acontecem na prática; `wrapping_add` evita um pânico teórico.
        self.next_seq = self.next_seq.wrapping_add(1);
        self.data.push(Entry { key, seq, item });
        self.sift_up(self.data.len() - 1);
    }

    /// Retira o elemento de maior prioridade: `(chave, item)`.
    pub fn pop(&mut self) -> Option<(K, T)> {
        if self.data.is_empty() {
            return None;
        }
        let last = self.data.len() - 1;
        self.data.swap(0, last);
        let top = self.data.pop()?;
        if !self.data.is_empty() {
            self.sift_down(0);
        }
        Some((top.key, top.item))
    }

    /// O elemento de maior prioridade, sem o retirar.
    pub fn peek(&self) -> Option<(&K, &T)> {
        self.data.first().map(|e| (&e.key, &e.item))
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }

    /// Os itens por uma ordem qualquer (a do armazenamento), sem copiar — para quem tem de os
    /// visitar todos (o colector de ciclos do interpretador).
    pub fn items(&self) -> impl Iterator<Item = &T> {
        self.data.iter().map(|e| &e.item)
    }

    /// Todos os `(chave, item)` pela ordem em que `pop` os daria, sem alterar a heap.
    pub fn sorted(&self) -> Vec<(&K, &T)> {
        let mut refs: Vec<&Entry<K, T>> = self.data.iter().collect();
        refs.sort_by(|a, b| {
            if self.before(a, b) {
                Ordering::Less
            } else if self.before(b, a) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        });
        refs.into_iter().map(|e| (&e.key, &e.item)).collect()
    }

    fn sift_up(&mut self, mut i: usize) {
        while i > 0 {
            let parent = (i - 1) / 2;
            if self.before(&self.data[i], &self.data[parent]) {
                self.data.swap(i, parent);
                i = parent;
            } else {
                break;
            }
        }
    }

    fn sift_down(&mut self, mut i: usize) {
        let n = self.data.len();
        loop {
            let l = 2 * i + 1;
            let r = l + 1;
            let mut best = i;
            if l < n && self.before(&self.data[l], &self.data[best]) {
                best = l;
            }
            if r < n && self.before(&self.data[r], &self.data[best]) {
                best = r;
            }
            if best == i {
                break;
            }
            self.data.swap(i, best);
            i = best;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain<K: Ord, T>(h: &mut Heap<K, T>) -> Vec<T> {
        let mut out = Vec::new();
        while let Some((_, x)) = h.pop() {
            out.push(x);
        }
        out
    }

    #[test]
    fn min_e_max() {
        let mut h = Heap::min();
        for k in [5, 1, 4, 2, 3] {
            h.push(k, k * 10);
        }
        assert_eq!(h.peek(), Some((&1, &10)));
        assert_eq!(drain(&mut h), vec![10, 20, 30, 40, 50]);
        assert_eq!(h.pop(), None);
        let mut m = Heap::max();
        for k in [5, 1, 4, 2, 3] {
            m.push(k, k);
        }
        assert_eq!(drain(&mut m), vec![5, 4, 3, 2, 1]);
    }

    #[test]
    fn empates_saem_por_ordem_de_insercao_em_min_e_em_max() {
        let mut h = Heap::min();
        let mut m = Heap::max();
        for (i, k) in [1, 0, 1, 0, 1, 0, 1].into_iter().enumerate() {
            h.push(k, i);
            m.push(k, i);
        }
        assert_eq!(drain(&mut h), vec![1, 3, 5, 0, 2, 4, 6]);
        assert_eq!(drain(&mut m), vec![0, 2, 4, 6, 1, 3, 5]);
    }

    #[test]
    fn sorted_nao_altera_e_bate_com_pop() {
        let mut h = Heap::min();
        for (i, k) in [3, 1, 3, 2, 1].into_iter().enumerate() {
            h.push(k, i);
        }
        let s: Vec<usize> = h.sorted().into_iter().map(|(_, x)| *x).collect();
        assert_eq!(h.len(), 5);
        assert_eq!(s, drain(&mut h));
    }

    /// Propriedade: para muitas sequências pseudo-aleatórias (seed fixa), `pop` dá
    /// exactamente um sort ESTÁVEL por chave.
    #[test]
    fn equivale_a_sort_estavel() {
        let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..200 {
            let n = (s % 40) as usize;
            let mut h = Heap::min();
            let mut v = Vec::new();
            for i in 0..n {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let k = (s % 6) as i64;
                h.push(k, i);
                v.push((k, i));
            }
            v.sort_by_key(|p| p.0); // estável
            let want: Vec<usize> = v.into_iter().map(|p| p.1).collect();
            assert_eq!(drain(&mut h), want);
        }
    }
}
