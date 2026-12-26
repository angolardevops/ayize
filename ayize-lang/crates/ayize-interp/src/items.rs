//! Os elementos de uma lista.
//!
//! É um `Vec` que também se pode encurtar pelo princípio sem mexer no resto (AEP-0057): `[x, ..r]` sobre
//! uma lista que ninguém mais vê avança o início, e percorrer uma lista assim é linear. Fora daqui
//! comporta-se como uma fatia.

use crate::value::Value;
use std::ops::{Deref, DerefMut};

#[derive(Default)]
pub struct Items {
    all: Vec<Value>,
    /// Quantos já saíram pelo princípio. Os lugares deles têm `nil`.
    start: usize,
}

impl Items {
    /// O vector inteiro, sem os lugares vazios do princípio.
    fn vec(&mut self) -> &mut Vec<Value> {
        if self.start > 0 {
            self.all.drain(..self.start);
            self.start = 0;
        }
        &mut self.all
    }

    pub fn push(&mut self, v: Value) {
        self.all.push(v);
    }

    pub fn pop(&mut self) -> Option<Value> {
        if self.is_empty() { None } else { self.all.pop() }
    }

    pub fn extend_from_slice(&mut self, xs: &[Value]) {
        self.all.extend_from_slice(xs);
    }

    pub fn insert(&mut self, i: usize, v: Value) {
        self.vec().insert(i, v);
    }

    pub fn remove(&mut self, i: usize) -> Value {
        self.vec().remove(i)
    }

    pub fn truncate(&mut self, n: usize) {
        self.vec().truncate(n);
    }

    pub fn clear(&mut self) {
        self.start = 0;
        self.all.clear();
    }

    /// Larga os primeiros `n`. O custo é o dos que saem: só se arruma o vector quando mais de metade dele
    /// está vazia.
    pub fn skip_front(&mut self, n: usize) {
        let n = n.min(self.len());
        self[..n].fill(Value::Nil);
        self.start += n;
        if self.start > 32 && self.start * 2 > self.all.len() {
            self.vec();
        }
    }
}

impl Deref for Items {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        self.all.get(self.start..).unwrap_or_default()
    }
}

impl DerefMut for Items {
    fn deref_mut(&mut self) -> &mut [Value] {
        self.all.get_mut(self.start..).unwrap_or_default()
    }
}

impl Clone for Items {
    fn clone(&self) -> Self {
        self.to_vec().into()
    }
}

impl PartialEq for Items {
    fn eq(&self, o: &Self) -> bool {
        **self == **o
    }
}

impl std::fmt::Debug for Items {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

impl From<Vec<Value>> for Items {
    fn from(all: Vec<Value>) -> Self {
        Items { all, start: 0 }
    }
}

impl From<Items> for Vec<Value> {
    fn from(mut xs: Items) -> Self {
        std::mem::take(xs.vec())
    }
}

impl Extend<Value> for Items {
    fn extend<T: IntoIterator<Item = Value>>(&mut self, it: T) {
        self.all.extend(it);
    }
}

impl IntoIterator for Items {
    type Item = Value;
    type IntoIter = std::vec::IntoIter<Value>;
    fn into_iter(self) -> Self::IntoIter {
        Vec::from(self).into_iter()
    }
}

impl<'a> IntoIterator for &'a Items {
    type Item = &'a Value;
    type IntoIter = std::slice::Iter<'a, Value>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(r: std::ops::Range<i64>) -> Items {
        r.map(Value::Int).collect::<Vec<_>>().into()
    }

    #[test]
    fn encurtar_pelo_principio_e_como_uma_copia_sem_eles() {
        for (n, cut) in [(0, 1), (3, 0), (3, 2), (3, 3), (3, 9), (100, 40), (100, 60)] {
            let mut xs = ints(0..n);
            xs.skip_front(cut as usize);
            assert_eq!(xs, ints(cut.min(n)..n), "{n} {cut}");
            assert_eq!(xs.clone(), xs);
            xs.push(Value::Int(7));
            xs.insert(0, Value::Int(8));
            assert_eq!((xs.len() as i64, &xs[0]), ((n - cut).max(0) + 2, &Value::Int(8)));
            assert_eq!(xs.pop(), Some(Value::Int(7)));
        }
        let mut xs = ints(0..3);
        (0..4).for_each(|_| xs.skip_front(1));
        assert_eq!((xs.pop(), xs.len()), (None, 0));
    }
}
