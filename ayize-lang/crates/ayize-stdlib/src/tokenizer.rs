//! Tokenização — a ponte entre texto e ids (a entrada/saída de um LM).
//!
//! - `CharTokenizer`: char-level (vocab = caracteres únicos do corpus) — o que o
//!   nanoGPT usa no exemplo pequeno; simples e lossless sobre o corpus.
//! - `Bpe`: byte-pair encoding byte-level (estilo *minbpe* do Karpathy) — o
//!   tokenizer real do GPT-2/3. Treina fundindo o par adjacente mais frequente,
//!   é **lossless** (descodifica sempre o original) e comprime texto repetido.

use std::collections::{BTreeSet, HashMap};

// ── Char-level ─────────────────────────────────────────────────────────────

/// Tokenizer ao nível do caractere: o vocabulário são os caracteres únicos do
/// corpus, por ordem determinística.
pub struct CharTokenizer {
    chars: Vec<char>,
    index: HashMap<char, usize>,
}

impl CharTokenizer {
    pub fn from_text(text: &str) -> Self {
        let set: BTreeSet<char> = text.chars().collect();
        let chars: Vec<char> = set.into_iter().collect();
        let index = chars.iter().enumerate().map(|(i, c)| (*c, i)).collect();
        CharTokenizer { chars, index }
    }

    pub fn vocab_size(&self) -> usize {
        self.chars.len()
    }

    /// Codifica texto em ids. Caracteres fora do vocabulário são ignorados.
    pub fn encode(&self, text: &str) -> Vec<usize> {
        text.chars().filter_map(|c| self.index.get(&c).copied()).collect()
    }

    pub fn decode(&self, ids: &[usize]) -> String {
        ids.iter().filter_map(|&i| self.chars.get(i)).collect()
    }
}

// ── BPE byte-level (minbpe) ────────────────────────────────────────────────

/// Byte-pair encoding: começa nos 256 bytes e funde pares frequentes.
pub struct Bpe {
    /// Pares fundidos por ordem de treino: `(par) -> novo_id`.
    merges: Vec<((u32, u32), u32)>,
    rank: HashMap<(u32, u32), usize>, // par -> posição em `merges`
    vocab: HashMap<u32, Vec<u8>>,     // id -> bytes (para descodificar)
}

fn merge(ids: &[u32], pair: (u32, u32), new_id: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(ids.len());
    let mut i = 0;
    while i < ids.len() {
        if i + 1 < ids.len() && ids[i] == pair.0 && ids[i + 1] == pair.1 {
            out.push(new_id);
            i += 2;
        } else {
            out.push(ids[i]);
            i += 1;
        }
    }
    out
}

impl Bpe {
    /// Treina um BPE até `vocab_size` (≥ 256). Funde o par adjacente mais
    /// frequente em cada passo (para se aparecer ≥ 2 vezes).
    pub fn train(text: &str, vocab_size: usize) -> Self {
        let mut ids: Vec<u32> = text.bytes().map(|b| b as u32).collect();
        let mut vocab: HashMap<u32, Vec<u8>> = (0..256u32).map(|i| (i, vec![i as u8])).collect();
        let mut merges = Vec::new();
        let mut rank = HashMap::new();
        let num_merges = vocab_size.saturating_sub(256);

        for m in 0..num_merges {
            let mut counts: HashMap<(u32, u32), usize> = HashMap::new();
            for w in ids.windows(2) {
                *counts.entry((w[0], w[1])).or_insert(0) += 1;
            }
            // par mais frequente (desempate determinístico pelo próprio par)
            let best = counts
                .iter()
                .filter(|(_, &c)| c >= 2)
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)));
            let Some((&pair, _)) = best else { break };

            let new_id = 256 + m as u32;
            ids = merge(&ids, pair, new_id);
            let mut bytes = vocab[&pair.0].clone();
            bytes.extend_from_slice(&vocab[&pair.1]);
            vocab.insert(new_id, bytes);
            rank.insert(pair, merges.len());
            merges.push((pair, new_id));
        }
        Bpe { merges, rank, vocab }
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    /// Codifica texto em ids, aplicando sempre a fusão de menor rank disponível.
    pub fn encode(&self, text: &str) -> Vec<u32> {
        let mut ids: Vec<u32> = text.bytes().map(|b| b as u32).collect();
        loop {
            let mut best_rank = usize::MAX;
            let mut best_pair = None;
            for w in ids.windows(2) {
                if let Some(&r) = self.rank.get(&(w[0], w[1])) {
                    if r < best_rank {
                        best_rank = r;
                        best_pair = Some((w[0], w[1]));
                    }
                }
            }
            match best_pair {
                Some(p) => ids = merge(&ids, p, self.merges[best_rank].1),
                None => break,
            }
        }
        ids
    }

    /// Descodifica ids de volta para texto (lossless sobre o que foi codificado).
    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for id in ids {
            if let Some(b) = self.vocab.get(id) {
                bytes.extend_from_slice(b);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_round_trip() {
        let tok = CharTokenizer::from_text("hello ayize");
        let ids = tok.encode("hello");
        assert_eq!(tok.decode(&ids), "hello");
        // vocab são os caracteres únicos: " aehiloyz" → 9
        assert_eq!(tok.vocab_size(), 9);
    }

    #[test]
    fn bpe_round_trip_e_lossless() {
        let corpus = "the cat sat on the mat, the cat ran";
        let bpe = Bpe::train(corpus, 300); // 256 + 44 merges (limitado pelo corpus)
        for s in ["the cat", "ayize", "the mat on the mat"] {
            assert_eq!(bpe.decode(&bpe.encode(s)), s, "round-trip falhou para {s:?}");
        }
    }

    #[test]
    fn bpe_comprime_texto_repetido() {
        let corpus = "abcabcabcabcabcabc";
        let bpe = Bpe::train(corpus, 270);
        let ids = bpe.encode(corpus);
        // com merges, a codificação é bem mais curta que os bytes crus.
        assert!(ids.len() < corpus.len(), "{} >= {}", ids.len(), corpus.len());
        assert_eq!(bpe.decode(&ids), corpus); // continua lossless
        assert!(bpe.vocab_size() > 256); // aprendeu merges
    }

    #[test]
    fn bpe_lida_com_bytes_nunca_vistos() {
        // treinado só com ascii; codifica utf-8 multibyte → bytes garantem round-trip.
        let bpe = Bpe::train("hello", 260);
        assert_eq!(bpe.decode(&bpe.encode("café ☕")), "café ☕");
    }
}
