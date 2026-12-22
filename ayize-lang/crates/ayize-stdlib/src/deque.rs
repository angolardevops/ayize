//! `deque` — fila de duas pontas (double-ended queue), genérica no elemento.
//!
//! PORQUÊ um módulo próprio: uma lista Ayize faz `push`/`pop` O(1) só no fim; tirar do
//! início custa O(n). Janelas deslizantes, BFS e históricos limitados ("as últimas N
//! linhas") precisam de O(1) nas DUAS pontas. O núcleo é um `VecDeque` (buffer
//! circular); este ficheiro só fixa a semântica da Ayize por cima dele:
//!
//! - **Capacidade máxima opcional** (`maxlen`), como o `collections.deque` do Python:
//!   empurrar numa deque cheia descarta a ponta OPOSTA. Ao contrário do Python, o item
//!   descartado é DEVOLVIDO por `push_*` — nada desaparece em silêncio (Graydon).
//! - **Leituras suaves**: `pop_*`/`front`/`back`/`get` numa posição que não existe dão
//!   `None` (o `nil` da ponte), a mesma regra das listas (`.pop()`/`.get(i)`).
//! - Índices negativos contam do fim, como `xs[-1]`.
//!
//! Sem `Value` aqui: o crate da stdlib não conhece o avaliador. A ponte
//! (`ayize-interp/src/modules.rs`) instancia `Deque<Value>`.

use std::collections::VecDeque;

/// Uma deque com capacidade máxima opcional.
#[derive(Debug, Clone, PartialEq)]
pub struct Deque<T> {
    items: VecDeque<T>,
    maxlen: Option<usize>,
}

impl<T> Default for Deque<T> {
    fn default() -> Self {
        Self::new(None)
    }
}

impl<T> Deque<T> {
    /// Deque vazia; `maxlen = Some(n)` limita-a a `n` elementos (`n` pode ser 0: tudo o
    /// que entra é descartado de imediato e devolvido).
    pub fn new(maxlen: Option<usize>) -> Self {
        Deque {
            items: VecDeque::new(),
            maxlen,
        }
    }

    /// A capacidade máxima, se houver.
    pub fn maxlen(&self) -> Option<usize> {
        self.maxlen
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Junta `x` atrás. Se a deque estava cheia, devolve o elemento descartado da FRENTE
    /// (ou o próprio `x`, quando `maxlen == 0`).
    pub fn push_back(&mut self, x: T) -> Option<T> {
        match self.maxlen {
            Some(0) => Some(x),
            Some(n) if self.items.len() >= n => {
                let evicted = self.items.pop_front();
                self.items.push_back(x);
                evicted
            }
            _ => {
                self.items.push_back(x);
                None
            }
        }
    }

    /// Junta `x` à frente. Se a deque estava cheia, devolve o elemento descartado de
    /// TRÁS (ou o próprio `x`, quando `maxlen == 0`).
    pub fn push_front(&mut self, x: T) -> Option<T> {
        match self.maxlen {
            Some(0) => Some(x),
            Some(n) if self.items.len() >= n => {
                let evicted = self.items.pop_back();
                self.items.push_front(x);
                evicted
            }
            _ => {
                self.items.push_front(x);
                None
            }
        }
    }

    pub fn pop_back(&mut self) -> Option<T> {
        self.items.pop_back()
    }

    pub fn pop_front(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn front(&self) -> Option<&T> {
        self.items.front()
    }

    pub fn back(&self) -> Option<&T> {
        self.items.back()
    }

    /// Elemento na posição `i` (negativos contam do fim); `None` fora dos limites.
    pub fn get(&self, i: i64) -> Option<&T> {
        self.items.get(norm_index(i, self.items.len())?)
    }

    /// Roda `n` passos para a DIREITA (o último passa a primeiro); `n < 0` roda para a
    /// esquerda. `n` é reduzido módulo `len`, por isso nunca falha.
    pub fn rotate(&mut self, n: i64) {
        let len = self.items.len();
        if len == 0 {
            return;
        }
        // `rem_euclid` dá sempre 0..len, mesmo para `n` negativo ou `i64::MIN`.
        let k = n.rem_euclid(len as i64) as usize;
        self.items.rotate_right(k);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }
}

/// Normaliza um índice possivelmente negativo para `0..len`; `None` se fora.
fn norm_index(i: i64, len: usize) -> Option<usize> {
    let len = i64::try_from(len).ok()?;
    let k = if i < 0 { i.checked_add(len)? } else { i };
    if (0..len).contains(&k) {
        usize::try_from(k).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(d: &Deque<i64>) -> Vec<i64> {
        d.iter().copied().collect()
    }

    #[test]
    fn ambas_as_pontas() {
        let mut d = Deque::new(None);
        d.push_back(2);
        d.push_back(3);
        d.push_front(1);
        assert_eq!(items(&d), vec![1, 2, 3]);
        assert_eq!(d.pop_front(), Some(1));
        assert_eq!(d.pop_back(), Some(3));
        assert_eq!(d.front(), Some(&2));
        assert_eq!(d.back(), Some(&2));
        assert_eq!(d.pop_back(), Some(2));
        assert_eq!(d.pop_back(), None);
        assert_eq!(d.pop_front(), None);
        assert!(d.is_empty());
    }

    #[test]
    fn maxlen_descarta_a_ponta_oposta_e_devolve_o_descartado() {
        let mut d = Deque::new(Some(2));
        assert_eq!(d.push_back(1), None);
        assert_eq!(d.push_back(2), None);
        assert_eq!(d.push_back(3), Some(1));
        assert_eq!(items(&d), vec![2, 3]);
        assert_eq!(d.push_front(0), Some(3));
        assert_eq!(items(&d), vec![0, 2]);
        let mut z = Deque::new(Some(0));
        assert_eq!(z.push_back(7), Some(7));
        assert_eq!(z.push_front(8), Some(8));
        assert!(z.is_empty());
    }

    #[test]
    fn rotate_e_get() {
        let mut d = Deque::new(None);
        for x in 1..=5 {
            d.push_back(x);
        }
        d.rotate(2);
        assert_eq!(items(&d), vec![4, 5, 1, 2, 3]);
        d.rotate(-2);
        assert_eq!(items(&d), vec![1, 2, 3, 4, 5]);
        d.rotate(12); // 12 mod 5 = 2
        assert_eq!(items(&d), vec![4, 5, 1, 2, 3]);
        d.rotate(i64::MIN); // não pode entrar em pânico
        assert_eq!(d.len(), 5);
        let mut e: Deque<i64> = Deque::default();
        e.rotate(3); // vazia: no-op
        assert_eq!(d.get(0).copied(), d.front().copied());
        assert_eq!(d.get(-1).copied(), d.back().copied());
        assert_eq!(d.get(5), None);
        assert_eq!(d.get(-6), None);
        assert_eq!(d.get(i64::MIN), None);
    }
}
