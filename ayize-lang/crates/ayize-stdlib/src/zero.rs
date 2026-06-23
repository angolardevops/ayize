//! Treino em escala estilo **DeepSpeed/ZeRO** (Parte 16): o *Zero Redundancy Optimizer*
//! reparte o estado do optimizador (e, em estágios superiores, os gradientes e os próprios
//! parâmetros) pelos N workers data-parallel, para que cada um guarde só 1/N — sem mudar o
//! resultado. Aqui implementamos o **particionamento** + um Adam **sharded** (ZeRO-1) que
//! produz exatamente os mesmos pesos que o Adam normal, e o **modelo de memória** dos
//! estágios 0–3. O transporte (scatter/gather entre nós) seria a integração; o algoritmo e
//! a sua correção/poupança são reais e testados. Sem dependências.

/// Reparte `n` parâmetros por `workers` *shards* contíguos e balanceados → `(início, len)`.
pub fn partition(n: usize, workers: usize) -> Vec<(usize, usize)> {
    let w = workers.max(1);
    let base = n / w;
    let rem = n % w;
    let mut out = Vec::with_capacity(w);
    let mut start = 0;
    for i in 0..w {
        let len = base + usize::from(i < rem); // os primeiros `rem` shards levam +1
        out.push((start, len));
        start += len;
    }
    out
}

/// Bytes de estado por worker, em modo data-parallel, para o estágio ZeRO `stage` (0–3).
/// Modelo de Rajbhandari et al.: por parâmetro, fp16 params=2 + grads=2 + optimizer
/// state (master fp32 + m + v)=12 bytes. O que cada estágio reparte:
/// - 0: nada (data-parallel padrão — tudo replicado);
/// - 1: o optimizer state; 2: + os gradientes; 3: + os parâmetros.
pub fn optimizer_memory(n_params: usize, workers: usize, stage: u8) -> usize {
    let w = workers.max(1);
    let (p, g, o) = (n_params * 2, n_params * 2, n_params * 12);
    match stage {
        0 => p + g + o,
        1 => p + g + o / w,
        2 => p + g / w + o / w,
        _ => p / w + g / w + o / w,
    }
}

/// Estado do Adam (por elemento) — usado pelo runner de referência e pelo sharded.
#[derive(Clone, Default)]
struct AdamState {
    m: f64,
    v: f64,
}

#[derive(Clone, Copy)]
pub struct AdamCfg {
    pub lr: f64,
    pub b1: f64,
    pub b2: f64,
    pub eps: f64,
}

impl Default for AdamCfg {
    fn default() -> Self {
        AdamCfg { lr: 0.01, b1: 0.9, b2: 0.999, eps: 1e-8 }
    }
}

fn adam_update(p: &mut f64, g: f64, st: &mut AdamState, c: &AdamCfg, t: i32) {
    st.m = c.b1 * st.m + (1.0 - c.b1) * g;
    st.v = c.b2 * st.v + (1.0 - c.b2) * g * g;
    let mhat = st.m / (1.0 - c.b1.powi(t));
    let vhat = st.v / (1.0 - c.b2.powi(t));
    *p -= c.lr * mhat / (vhat.sqrt() + c.eps);
}

/// Adam de referência (não-sharded): cada worker teria o estado completo.
pub fn adam_reference(params: &mut [f64], grads_per_step: &[Vec<f64>], c: &AdamCfg) {
    let mut st = vec![AdamState::default(); params.len()];
    for (k, grads) in grads_per_step.iter().enumerate() {
        let t = (k + 1) as i32;
        for i in 0..params.len() {
            adam_update(&mut params[i], grads[i], &mut st[i], c, t);
        }
    }
}

/// Adam **ZeRO-1**: cada worker guarda o estado (`m`,`v`) só do seu *shard* e atualiza só
/// esses parâmetros; depois os parâmetros são reunidos (all-gather). Como o Adam é
/// elemento-a-elemento, o resultado é IDÊNTICO ao de referência — com 1/N da memória de
/// estado por worker.
pub fn adam_zero1(params: &mut [f64], grads_per_step: &[Vec<f64>], workers: usize, c: &AdamCfg) {
    let shards = partition(params.len(), workers);
    // cada worker só aloca estado para o seu shard.
    let mut states: Vec<Vec<AdamState>> =
        shards.iter().map(|&(_, len)| vec![AdamState::default(); len]).collect();
    for (k, grads) in grads_per_step.iter().enumerate() {
        let t = (k + 1) as i32;
        for (wi, &(start, len)) in shards.iter().enumerate() {
            for j in 0..len {
                adam_update(&mut params[start + j], grads[start + j], &mut states[wi][j], c, t);
            }
        }
        // (aqui faria-se o all-gather dos params atualizados entre os workers)
    }
}

/// Memória de estado do optimizador (m+v) por worker no ZeRO-1, em nº de floats.
pub fn zero1_state_floats(n_params: usize, workers: usize) -> usize {
    partition(n_params, workers).iter().map(|&(_, len)| len * 2).max().unwrap_or(0)
}

/// Adam **ZeRO-1 DISTRIBUÍDO** (AEP-21) — o de verdade, sobre um `Transport` real (ex.: TCP). Cada
/// rank guarda o estado do Adam (`m`,`v`) SÓ do seu *shard* (1/N da memória de optimizador) e
/// atualiza só esses parâmetros; depois um **all-gather** reconstrói o vetor completo em todos os
/// ranks. Como os *shards* de `partition` são contíguos e por ordem de rank, o all-gather (que
/// concatena por ordem de rank) reconstrói EXACTAMENTE `params[0..n]`. O `grads_per_step` é o
/// gradiente GLOBAL (já reduzido entre os ranks — `all_reduce` data-parallel, ver `dist`/exemplos);
/// como o Adam é elemento-a-elemento e cada parâmetro é actualizado por UM só rank, o resultado é
/// idêntico ao `adam_reference` não-sharded. Cada rank passa o MESMO `params` inicial e a MESMA
/// sequência de gradientes; no fim, todos têm os mesmos `params` finais.
///
/// `t` é o transporte deste rank; `params` (entra inicial, sai final) tem de ter o mesmo
/// comprimento em todos os ranks.
pub fn adam_zero1_distributed<T: crate::transport::Transport>(
    t: &mut T,
    params: &mut [f64],
    grads_per_step: &[Vec<f64>],
    c: &AdamCfg,
) -> Result<(), String> {
    let n = params.len();
    let shards = partition(n, t.world_size());
    let (start, len) = shards[t.rank()];
    // este rank só aloca estado para o SEU shard (1/N da memória).
    let mut st = vec![AdamState::default(); len];
    for (k, grads) in grads_per_step.iter().enumerate() {
        if grads.len() != n {
            return Err(format!(
                "{}: zero1: gradient length {} != params {n}",
                crate::codes::Code::E0531.as_str(),
                grads.len()
            ));
        }
        let step = (k + 1) as i32;
        // actualiza só o shard local.
        for j in 0..len {
            adam_update(&mut params[start + j], grads[start + j], &mut st[j], c, step);
        }
        // all-gather dos shards actualizados → params completos em TODOS os ranks (ordem de rank ==
        // ordem dos shards de `partition`).
        let full = t.all_gather(&params[start..start + len])?;
        if full.len() != n {
            return Err(format!(
                "{}: zero1: all_gather returned {} != params {n}",
                crate::codes::Code::E0531.as_str(),
                full.len()
            ));
        }
        params.copy_from_slice(&full);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn particao_balanceada_e_completa() {
        let p = partition(10, 3);
        assert_eq!(p, vec![(0, 4), (4, 3), (7, 3)]); // 4+3+3 = 10
        assert_eq!(p.iter().map(|&(_, l)| l).sum::<usize>(), 10);
        // cobre [0,10) sem buracos nem sobreposição
        let mut cursor = 0;
        for (s, l) in p {
            assert_eq!(s, cursor);
            cursor += l;
        }
    }

    #[test]
    fn zero1_da_o_mesmo_que_adam_de_referencia() {
        // grads deterministas ao longo de 30 passos.
        let n = 10;
        let grads: Vec<Vec<f64>> =
            (0..30).map(|k| (0..n).map(|i| ((i + k) as f64 * 0.13).sin() * 0.5).collect()).collect();
        let cfg = AdamCfg::default();

        let mut p_ref = vec![0.0f64; n];
        adam_reference(&mut p_ref, &grads, &cfg);

        for workers in [1usize, 2, 3, 4, 7] {
            let mut p_z = vec![0.0f64; n];
            adam_zero1(&mut p_z, &grads, workers, &cfg);
            for i in 0..n {
                assert!((p_ref[i] - p_z[i]).abs() < 1e-6, "ZeRO-1 (w={workers}) divergiu em {i}");
            }
        }
    }

    #[test]
    fn zero1_distribuido_sobre_tcp_da_o_mesmo_que_referencia() {
        use crate::transport::TcpTransport;
        // serializa com os outros testes de rede (evita contenção de sockets sob a suite inteira).
        let _net = crate::transport::NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // grads deterministas (gradiente GLOBAL, igual em todos os ranks), 30 passos.
        let n = 10usize;
        let grads: std::sync::Arc<Vec<Vec<f64>>> = std::sync::Arc::new(
            (0..30).map(|k| (0..n).map(|i| ((i + k) as f64 * 0.13).sin() * 0.5).collect()).collect(),
        );
        let cfg = AdamCfg::default();

        let mut p_ref = vec![0.0f64; n];
        adam_reference(&mut p_ref, &grads, &cfg);

        for (wi, &world) in [1usize, 2, 3, 4].iter().enumerate() {
            let port = 17840 + wi as u16;
            let addr = format!("127.0.0.1:{port}");
            let grads = grads.clone();
            // cada rank: o SEU TcpTransport, params próprios, ZeRO-1 distribuído → params finais.
            let finals: Vec<Vec<f64>> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..world)
                    .map(|rank| {
                        let addr = addr.clone();
                        let grads = grads.clone();
                        s.spawn(move || {
                            let mut t = TcpTransport::connect(rank, world, &addr).unwrap();
                            let mut p = vec![0.0f64; n];
                            adam_zero1_distributed(&mut t, &mut p, &grads, &cfg).unwrap();
                            p
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            // todos os ranks têm os mesmos params finais, == referência (1/N do estado por rank).
            for (rank, p) in finals.iter().enumerate() {
                for i in 0..n {
                    assert!(
                        (p_ref[i] - p[i]).abs() < 1e-9,
                        "ZeRO-1 dist (world={world}, rank={rank}) divergiu em {i}: {} vs {}",
                        p_ref[i],
                        p[i]
                    );
                }
            }
        }
    }

    #[test]
    fn memoria_decresce_com_os_estagios() {
        let n = 1_000_000;
        let w = 8;
        let m0 = optimizer_memory(n, w, 0);
        let m1 = optimizer_memory(n, w, 1);
        let m2 = optimizer_memory(n, w, 2);
        let m3 = optimizer_memory(n, w, 3);
        assert!(m0 > m1 && m1 > m2 && m2 > m3);
        // estágio 0 = 16 bytes/param; estágio 3 ≈ 16/w bytes/param.
        assert_eq!(m0, n * 16);
        assert_eq!(m3, n * 16 / w);
        // ZeRO-1 guarda só 1/w do estado do optimizador (m+v) por worker (n divisível por w).
        assert_eq!(zero1_state_floats(n, w), (n / w) * 2);
    }
}
