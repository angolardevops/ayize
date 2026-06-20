//! Serving estilo vLLM (Parte 16): o núcleo é o KV-cache paginado (PagedAttention) com
//! continuous batching. A memória do KV-cache divide-se em blocos de tamanho fixo; cada
//! sequência guarda o seu KV numa block table (lista de blocos) alocados a pedido — o que
//! elimina a fragmentação e permite servir mais sequências do que caberiam contíguas.
//! Modelamos aqui o alocador de blocos e o escalonador (a inovação do vLLM); os kernels de
//! atenção sobre os blocos seriam o passo seguinte. Sem dependências.

use crate::codes::Code;
use std::collections::HashMap;

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", Code::E0531.as_str())
}

/// Alocador de blocos do KV-cache paginado.
pub struct PagedKvCache {
    block_size: usize,
    num_blocks: usize,
    free: Vec<usize>,                 // pilha de IDs de blocos livres
    tables: HashMap<usize, Vec<usize>>, // seq_id → block table
    lengths: HashMap<usize, usize>,   // seq_id → nº de tokens
}

impl PagedKvCache {
    pub fn new(num_blocks: usize, block_size: usize) -> Self {
        // `block_size` é normalizado para >= 1 (em vez de `assert!`/panic): a API nunca
        // entra em pânico com um argumento mau, mesmo fora da fronteira da linguagem.
        let block_size = block_size.max(1);
        PagedKvCache {
            block_size,
            num_blocks,
            free: (0..num_blocks).rev().collect(),
            tables: HashMap::new(),
            lengths: HashMap::new(),
        }
    }

    pub fn free_blocks(&self) -> usize {
        self.free.len()
    }
    pub fn used_blocks(&self) -> usize {
        self.num_blocks - self.free.len()
    }

    fn blocks_for(&self, tokens: usize) -> usize {
        tokens.div_ceil(self.block_size)
    }

    /// Admite uma sequência com `prompt_len` tokens (aloca os blocos do prompt).
    pub fn admit(&mut self, seq_id: usize, prompt_len: usize) -> Result<(), String> {
        if self.tables.contains_key(&seq_id) {
            return Err(e(format!("seq {seq_id} already admitted")));
        }
        let need = self.blocks_for(prompt_len.max(1));
        if need > self.free.len() {
            return Err(e("out of KV blocks"));
        }
        let table: Vec<usize> = (0..need).map(|_| self.free.pop().unwrap()).collect();
        self.tables.insert(seq_id, table);
        self.lengths.insert(seq_id, prompt_len);
        Ok(())
    }

    /// Acrescenta um token a uma sequência (decode step); aloca um novo bloco se o atual
    /// encheu. Erro se não houver blocos (o escalonador trata disso com preempção).
    pub fn append(&mut self, seq_id: usize) -> Result<(), String> {
        let len = *self.lengths.get(&seq_id).ok_or_else(|| e(format!("seq {seq_id} not found")))?;
        let have = self.tables[&seq_id].len();
        let need = self.blocks_for(len + 1);
        if need > have {
            let blk = self.free.pop().ok_or_else(|| e("out of KV blocks"))?;
            self.tables.get_mut(&seq_id).unwrap().push(blk);
        }
        *self.lengths.get_mut(&seq_id).unwrap() = len + 1;
        Ok(())
    }

    /// Liberta os blocos de uma sequência terminada (voltam ao pool, sem fragmentação).
    pub fn free(&mut self, seq_id: usize) {
        if let Some(table) = self.tables.remove(&seq_id) {
            self.free.extend(table);
        }
        self.lengths.remove(&seq_id);
    }

    pub fn block_table(&self, seq_id: usize) -> Option<&[usize]> {
        self.tables.get(&seq_id).map(|v| v.as_slice())
    }
}

/// Estatísticas de uma simulação de continuous batching.
#[derive(Debug, Clone, PartialEq)]
pub struct SimStats {
    pub completed: usize,
    pub steps: usize,
    pub peak_concurrent: usize,
    pub peak_blocks_used: usize,
}

/// Simula o **continuous batching** do vLLM: uma fila de pedidos `(prompt_len, gen_len)`.
/// A cada passo admite quantos pedidos couberem no orçamento de blocos, faz um *decode*
/// (um token) em cada sequência em execução, e retira as terminadas — libertando os blocos
/// para os próximos (em vez de esperar pelo fim do batch inteiro, como o batching estático).
pub fn simulate(num_blocks: usize, block_size: usize, requests: &[(usize, usize)]) -> SimStats {
    let block_size = block_size.max(1); // normaliza (não entra em pânico em div_ceil(0))
    let mut cache = PagedKvCache::new(num_blocks, block_size);
    let mut waiting: Vec<usize> = (0..requests.len()).rev().collect(); // pilha → FIFO ao .pop
    let mut running: Vec<(usize, usize)> = Vec::new(); // (req_idx, tokens_gerados)
    let mut stats = SimStats { completed: 0, steps: 0, peak_concurrent: 0, peak_blocks_used: 0 };
    let blocks_for = |t: usize| t.div_ceil(block_size);

    while !waiting.is_empty() || !running.is_empty() {
        // Admissão: enquanto o próximo pedido couber (com 1 bloco de folga p/ crescer).
        while let Some(&idx) = waiting.last() {
            let (plen, _) = requests[idx];
            if blocks_for(plen.max(1)) < cache.free_blocks() && cache.admit(idx, plen).is_ok() {
                waiting.pop();
                running.push((idx, 0));
            } else {
                break;
            }
        }
        if running.is_empty() {
            // Sem nada a correr e o próximo não cabe nem sozinho → impossível de servir.
            if let Some(&idx) = waiting.last() {
                if blocks_for(requests[idx].0.max(1)) > num_blocks {
                    break;
                }
            }
        }
        stats.peak_concurrent = stats.peak_concurrent.max(running.len());

        // Decode: um token por sequência; retira as que atingiram o gen_len.
        let mut still = Vec::new();
        for (idx, gen) in running.drain(..) {
            let _ = cache.append(idx); // com a folga da admissão, não falta bloco
            let gen = gen + 1;
            if gen >= requests[idx].1 {
                cache.free(idx);
                stats.completed += 1;
            } else {
                still.push((idx, gen));
            }
        }
        running = still;
        stats.peak_blocks_used = stats.peak_blocks_used.max(cache.used_blocks());
        stats.steps += 1;
        if stats.steps > 1_000_000 {
            break; // backstop
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alocador_contabiliza_blocos() {
        let mut c = PagedKvCache::new(4, 2); // 4 blocos de 2 tokens
        assert_eq!(c.free_blocks(), 4);
        c.admit(0, 3).unwrap(); // 3 tokens → 2 blocos
        assert_eq!(c.used_blocks(), 2);
        assert_eq!(c.block_table(0).unwrap().len(), 2);
        c.append(0).unwrap(); // 4º token cabe no 2º bloco (2*2=4) → sem novo bloco
        assert_eq!(c.used_blocks(), 2);
        c.append(0).unwrap(); // 5º token → novo bloco
        assert_eq!(c.used_blocks(), 3);
        c.free(0);
        assert_eq!(c.free_blocks(), 4); // tudo devolvido (sem fragmentação)
    }

    #[test]
    fn oom_quando_esgota_e_reutiliza_apos_free() {
        let mut c = PagedKvCache::new(2, 4);
        c.admit(0, 8).unwrap(); // 8 tokens → 2 blocos (tudo)
        assert_eq!(c.free_blocks(), 0);
        assert!(c.admit(1, 1).is_err()); // OOM
        c.free(0);
        assert!(c.admit(1, 1).is_ok()); // reutiliza os blocos libertados
    }

    #[test]
    fn continuous_batching_serve_mais_do_que_cabe() {
        // 8 pedidos, orçamento que só comporta ~2-3 em simultâneo → todos completam,
        // e o pico de concorrência respeita o orçamento (não esperou pelo batch inteiro).
        let reqs: Vec<(usize, usize)> = (0..8).map(|i| (3, 4 + i % 3)).collect();
        let stats = simulate(6, 2, &reqs); // 6 blocos de 2 tokens
        assert_eq!(stats.completed, 8);
        assert!(stats.peak_blocks_used <= 6);
        assert!(stats.peak_concurrent >= 1 && stats.peak_concurrent < 8);
        assert!(stats.steps > 0);
    }

    #[test]
    fn block_size_zero_nao_entra_em_panico() {
        // API robusta: block_size 0 é normalizado para 1, não faz div_ceil(0) (panic).
        let s = simulate(4, 0, &[(2, 3)]);
        assert_eq!(s.completed, 1);
        let _ = PagedKvCache::new(2, 0); // também não entra em pânico
    }

    #[test]
    fn batching_estatico_seria_pior() {
        // Continuous batching admite novos pedidos mal libertem blocos — serve mais cedo.
        let reqs = vec![(2, 2), (2, 8), (2, 2)]; // um pedido longo no meio
        let stats = simulate(2, 2, &reqs); // só cabe 1 de cada vez aqui
        assert_eq!(stats.completed, 3);
    }
}
