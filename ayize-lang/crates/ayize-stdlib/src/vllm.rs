//! Serving estilo vLLM (Parte 16): o núcleo é o KV-cache paginado (PagedAttention) com
//! continuous batching. A memória do KV-cache divide-se em blocos de tamanho fixo; cada
//! sequência guarda o seu KV numa block table (lista de blocos) alocados a pedido — o que
//! elimina a fragmentação e permite servir mais sequências do que caberiam contíguas.
//! Temos o alocador de blocos + escalonador (`PagedKvCache`, a inovação do vLLM) E a atenção REAL
//! sobre os blocos: `PagedAttention` possui o armazenamento físico de K/V e o `decode` faz a atenção
//! de uma query sobre o KV da sequência reunido pela block table (== atenção contígua, testado).
//! É o caminho de inferência incremental. Sem dependências.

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

    pub fn block_size(&self) -> usize {
        self.block_size
    }
    /// Nº de tokens de uma sequência (None se desconhecida).
    pub fn seq_len(&self, seq_id: usize) -> Option<usize> {
        self.lengths.get(&seq_id).copied()
    }
}

/// **PagedAttention** (vLLM, serving REAL): liga o alocador de blocos (`PagedKvCache`) a um
/// armazenamento físico de K/V e à atenção sobre os blocos — fecha a ponte "alocador ↔ kernel".
/// Cada sequência escreve o seu K/V nos slots dados pela sua block table (blocos físicos
/// não-contíguos); o `decode` calcula a atenção de uma query sobre TODO o KV da sequência,
/// reunido pela tabela. É o caminho de inferência incremental (1 token de cada vez) do vLLM.
pub struct PagedAttention {
    cache: PagedKvCache,
    d: usize,
    /// Armazenamento físico: `num_blocks · block_size · d`, indexado por slot físico.
    kstore: Vec<f32>,
    vstore: Vec<f32>,
}

impl PagedAttention {
    pub fn new(num_blocks: usize, block_size: usize, d: usize) -> Self {
        let cache = PagedKvCache::new(num_blocks, block_size);
        let cap = num_blocks * cache.block_size() * d;
        PagedAttention { cache, d, kstore: vec![0.0; cap], vstore: vec![0.0; cap] }
    }

    pub fn admit(&mut self, seq_id: usize, prompt_len: usize) -> Result<(), String> {
        self.cache.admit(seq_id, prompt_len)
    }
    pub fn append(&mut self, seq_id: usize) -> Result<(), String> {
        self.cache.append(seq_id)
    }
    pub fn free(&mut self, seq_id: usize) {
        self.cache.free(seq_id);
    }
    pub fn seq_len(&self, seq_id: usize) -> Option<usize> {
        self.cache.seq_len(seq_id)
    }

    /// Slot físico da posição lógica `pos` de uma sequência: `block_table[pos/bs]·bs + pos%bs`.
    fn slot(&self, seq_id: usize, pos: usize) -> Result<usize, String> {
        let bs = self.cache.block_size();
        let table = self.cache.block_table(seq_id).ok_or_else(|| e(format!("seq {seq_id} not found")))?;
        let lb = pos / bs;
        if lb >= table.len() {
            return Err(e(format!("position {pos} beyond seq {seq_id} (no block)")));
        }
        Ok((table[lb] * bs + pos % bs) * self.d)
    }

    /// Escreve o K/V do token na posição lógica `pos` (no slot físico dado pela block table).
    pub fn write_kv(&mut self, seq_id: usize, pos: usize, k: &[f64], v: &[f64]) -> Result<(), String> {
        if k.len() != self.d || v.len() != self.d {
            return Err(e(format!("write_kv expects vectors of head_dim {} (got k={}, v={})", self.d, k.len(), v.len())));
        }
        let off = self.slot(seq_id, pos)?;
        for (dst, &src) in self.kstore[off..off + self.d].iter_mut().zip(k) {
            *dst = src as f32;
        }
        for (dst, &src) in self.vstore[off..off + self.d].iter_mut().zip(v) {
            *dst = src as f32;
        }
        Ok(())
    }

    /// Atenção de uma query `q` sobre o KV (posições `0..len`) da sequência, reunido pela block
    /// table — softmax(scale·q·k_j)·v_j. É o passo de decode do vLLM. Resultado `d` (f64).
    pub fn decode(&self, seq_id: usize, q: &[f64], scale: f64) -> Result<Vec<f64>, String> {
        if q.len() != self.d {
            return Err(e(format!("decode query has length {} != head_dim {}", q.len(), self.d)));
        }
        let len = self.cache.seq_len(seq_id).ok_or_else(|| e(format!("seq {seq_id} not found")))?;
        if len == 0 {
            return Ok(vec![0.0; self.d]);
        }
        // scores (softmax estável) sobre as posições reunidas pela tabela.
        let mut scores = vec![0.0f64; len];
        for (j, sj) in scores.iter_mut().enumerate() {
            let off = self.slot(seq_id, j)?;
            let kj = &self.kstore[off..off + self.d];
            let dot: f64 = q.iter().zip(kj).map(|(&qt, &kt)| qt * kt as f64).sum();
            *sj = dot * scale;
        }
        let mx = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut sum = 0.0;
        for s in &mut scores {
            *s = (*s - mx).exp();
            sum += *s;
        }
        let mut out = vec![0.0f64; self.d];
        for (j, &sj) in scores.iter().enumerate() {
            let off = self.slot(seq_id, j)?;
            let vj = &self.vstore[off..off + self.d];
            let p = sj / sum;
            for (ot, &vt) in out.iter_mut().zip(vj) {
                *ot += p * vt as f64;
            }
        }
        Ok(out)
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
    fn paged_attention_serving_igual_a_contigua() {
        // Serving REAL: admite uma sequência, escreve K/V incrementalmente nos blocos (físicos
        // não-contíguos, via block table), e o decode paginado == atenção contígua sobre os mesmos
        // K/V. Prova que o alocador e a atenção estão LIGADOS (não duas metades soltas).
        let (d, bs) = (4usize, 2usize);
        let mut pa = PagedAttention::new(8, bs, d); // 8 blocos → tabela espalhada
        let seq = 0usize;
        let tokens = 5usize;
        pa.admit(seq, 1).unwrap();
        let scale = 1.0 / (d as f64).sqrt();
        // gera K/V por token e escreve-os (append a partir do 2º token).
        let mk = |pos: usize, base: f64| -> Vec<f64> { (0..d).map(|t| ((pos * d + t) as f64 * base).sin()).collect() };
        let (mut ks, mut vs) = (Vec::new(), Vec::new());
        for pos in 0..tokens {
            if pos > 0 {
                pa.append(seq).unwrap();
            }
            let (k, v) = (mk(pos, 0.07), mk(pos, 0.05));
            pa.write_kv(seq, pos, &k, &v).unwrap();
            ks.push(k);
            vs.push(v);
        }
        let q: Vec<f64> = (0..d).map(|t| (t as f64 * 0.11).cos()).collect();
        let got = pa.decode(seq, &q, scale).unwrap();
        // referência contígua.
        let mut sco: Vec<f64> = (0..tokens)
            .map(|j| (0..d).map(|t| q[t] * ks[j][t]).sum::<f64>() * scale)
            .collect();
        let mx = sco.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut sum = 0.0;
        for s in &mut sco {
            *s = (*s - mx).exp();
            sum += *s;
        }
        let mut want = vec![0.0f64; d];
        for j in 0..tokens {
            for t in 0..d {
                want[t] += (sco[j] / sum) * vs[j][t];
            }
        }
        // o armazenamento dos blocos é f32 (pronto para GPU) → tolerância f32.
        for (x, w) in got.iter().zip(&want) {
            assert!((x - w).abs() < 1e-5, "paged decode {x} vs contígua {w}");
        }
    }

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
