//! `data.loader` (AEP-0046 §1): janelas sobre um corpus de ids, agrupadas em lotes, com uma ordem
//! que só depende de `(seed, época)`.
//!
//! PORQUÊ aqui, e não no `gpt`: as janelas eram um detalhe escondido do `gpt.train` (o *bug* B1 do
//! AEP-0044 vinha daí). Agora são uma peça que o aluno vê e usa no seu próprio ciclo, e o
//! `gpt.train` usa as mesmas ([`window_starts`]), por isso os dois treinam com os mesmos exemplos.
//!
//! O loader guarda só os ids e os inícios das janelas: um lote copia os seus tokens quando é pedido.

use crate::random::Rng;

/// Os inícios das janelas de `seq_len + 1` tokens (`seq_len` entradas e o alvo seguinte) num
/// documento de `len` tokens: de `stride` em `stride`, a partir de 0. Se os alvos do fim ficarem de
/// fora, uma última janela alinhada ao fim apanha-os, por isso todos os tokens a partir do segundo
/// são alvo de alguma janela (com `stride <= seq_len`). Um documento com menos de `seq_len + 1`
/// tokens não tem janelas.
pub fn window_starts(len: usize, seq_len: usize, stride: usize) -> Vec<usize> {
    let w = seq_len + 1;
    if seq_len == 0 || stride == 0 || len < w {
        return Vec::new();
    }
    let mut out: Vec<usize> = (0..=len - w).step_by(stride).collect();
    if out.last().is_some_and(|&last| last + seq_len < len - 1) {
        out.push(len - w);
    }
    out
}

/// O loader: os documentos, as janelas de cada um e como se agrupam em lotes.
pub struct Loader {
    docs: Vec<Vec<i64>>,
    /// `(documento, início)` de cada exemplo, pela ordem do corpus.
    examples: Vec<(usize, usize)>,
    pub seq_len: usize,
    pub batch_size: usize,
    pub shuffle: bool,
    pub seed: i64,
    pub drop_last: bool,
}

/// Um exemplo: as entradas e os alvos, deslocados de um token.
pub type Example = (Vec<i64>, Vec<i64>);

impl Loader {
    /// Valida as opções e calcula as janelas. Um documento não atravessa a fronteira do seguinte.
    pub fn new(
        docs: Vec<Vec<i64>>,
        seq_len: i64,
        batch_size: i64,
        stride: Option<i64>,
        shuffle: bool,
        seed: i64,
        drop_last: bool,
    ) -> Result<Loader, String> {
        let positive = |name: &str, n: i64| {
            usize::try_from(n)
                .ok()
                .filter(|&n| n >= 1)
                .ok_or_else(|| format!("E0562: data.loader: `{name}` is at least 1, got {n}"))
        };
        let seq = positive("seq_len", seq_len)?;
        let batch = positive("batch_size", batch_size)?;
        let stride = positive("stride", stride.unwrap_or(seq_len))?;
        let examples: Vec<(usize, usize)> = docs
            .iter()
            .enumerate()
            .flat_map(|(d, ids)| window_starts(ids.len(), seq, stride).into_iter().map(move |s| (d, s)))
            .collect();
        if examples.is_empty() {
            let longest = docs.iter().map(Vec::len).max().unwrap_or(0);
            return Err(format!(
                "E0562: data.loader: a window of seq_len {seq} needs {} tokens, but the longest document has {longest}",
                seq + 1
            ));
        }
        Ok(Loader { docs, examples, seq_len: seq, batch_size: batch, shuffle, seed, drop_last })
    }

    /// Exemplos por época.
    pub fn examples(&self) -> usize {
        self.examples.len()
    }

    /// Lotes por época: o último incompleto conta, salvo com `drop_last`.
    pub fn len(&self) -> usize {
        let n = self.examples.len();
        if self.drop_last {
            n / self.batch_size
        } else {
            n.div_ceil(self.batch_size)
        }
    }

    /// Nunca: um loader sem exemplos é recusado em [`Loader::new`].
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A ordem dos exemplos na época `epoch`: a do corpus, ou, com `shuffle`, uma permutação que só
    /// depende de `(seed, epoch)`.
    pub fn order(&self, epoch: i64) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.examples.len()).collect();
        if self.shuffle {
            let key = (self.seed as u64) ^ (epoch as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
            Rng::new(key).shuffle(&mut order);
        }
        order
    }

    /// O lote `b` de uma época, com os exemplos pela ordem `order`.
    pub fn batch(&self, order: &[usize], b: usize) -> Vec<Example> {
        let lo = b * self.batch_size;
        let hi = (lo + self.batch_size).min(order.len());
        order.get(lo..hi).unwrap_or(&[]).iter().map(|&i| self.example(i)).collect()
    }

    fn example(&self, i: usize) -> Example {
        let (d, s) = self.examples[i];
        let w = &self.docs[d][s..s + self.seq_len + 1];
        (w[..self.seq_len].to_vec(), w[1..].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus(n: i64) -> Vec<Vec<i64>> {
        vec![(0..n).collect()]
    }

    #[test]
    fn as_janelas_cobrem_todos_os_alvos() {
        for len in 2..40 {
            for seq in 1..8 {
                let starts = window_starts(len, seq, seq);
                if len < seq + 1 {
                    assert!(starts.is_empty());
                    continue;
                }
                let mut alvo = vec![false; len];
                for s in &starts {
                    alvo[s + 1..s + seq + 1].iter_mut().for_each(|a| *a = true);
                }
                assert!(alvo[1..].iter().all(|&a| a), "len {len} seq {seq}: {starts:?}");
            }
        }
        assert_eq!(window_starts(10, 4, 4), vec![0, 4, 5]);
        assert_eq!(window_starts(9, 4, 4), vec![0, 4]);
        assert_eq!(window_starts(10, 4, 2), vec![0, 2, 4, 5]);
    }

    #[test]
    fn um_exemplo_e_o_alvo_deslocado() {
        let l = Loader::new(corpus(10), 4, 2, None, false, 0, false).unwrap();
        assert_eq!(l.examples(), 3);
        assert_eq!(l.len(), 2);
        let order = l.order(0);
        let b = l.batch(&order, 0);
        assert_eq!(b[0], (vec![0, 1, 2, 3], vec![1, 2, 3, 4]));
        assert_eq!(b[1], (vec![4, 5, 6, 7], vec![5, 6, 7, 8]));
        assert_eq!(l.batch(&order, 1), vec![(vec![5, 6, 7, 8], vec![6, 7, 8, 9])]);
    }

    #[test]
    fn drop_last_descarta_o_lote_incompleto() {
        let l = Loader::new(corpus(10), 4, 2, None, false, 0, true).unwrap();
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn um_documento_nao_atravessa_o_seguinte() {
        let l = Loader::new(vec![vec![1, 2, 3], vec![7, 8, 9, 10], vec![5]], 2, 8, None, false, 0, false).unwrap();
        let b = l.batch(&l.order(0), 0);
        assert_eq!(b, vec![(vec![1, 2], vec![2, 3]), (vec![7, 8], vec![8, 9]), (vec![8, 9], vec![9, 10])]);
    }

    #[test]
    fn a_ordem_so_depende_da_semente_e_da_epoca() {
        let a = Loader::new(corpus(200), 4, 3, None, true, 7, false).unwrap();
        let b = Loader::new(corpus(200), 4, 3, None, true, 7, false).unwrap();
        assert_eq!(a.order(0), b.order(0));
        assert_eq!(a.order(3), b.order(3));
        assert_ne!(a.order(0), a.order(1));
        let c = Loader::new(corpus(200), 4, 3, None, true, 8, false).unwrap();
        assert_ne!(a.order(0), c.order(0));
        let mut sorted = a.order(2);
        sorted.sort_unstable();
        assert_eq!(sorted, (0..a.examples()).collect::<Vec<_>>());
    }

    #[test]
    fn opcoes_invalidas_dao_e0562() {
        for (seq, batch, stride) in [(0, 1, None), (4, 0, None), (4, 1, Some(0))] {
            let e = Loader::new(corpus(10), seq, batch, stride, false, 0, false).err().unwrap();
            assert!(e.starts_with("E0562"), "{e}");
        }
        let e = Loader::new(corpus(4), 4, 1, None, false, 0, false).err().unwrap();
        assert!(e.contains("needs 5 tokens, but the longest document has 4"), "{e}");
    }
}
