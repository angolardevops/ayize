//! Runtime da Ayize — executor paralelo (Parte 10).
//!
//! Aqui implementamos um executor paralelo simplificado (divide o trabalho por
//! threads do SO com `std::thread::scope`). O scheduler M:N com *work-stealing*
//! (sobre `crossbeam::deque`) é o design de produção mostrado no tutor — esta
//! versão std-only é sempre compilável/testável e prova o paralelismo.

use std::thread;

/// Número de workers recomendado (cores disponíveis).
pub fn num_workers() -> usize {
    thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// Aplica `f` a cada item em paralelo, preservando a ordem dos resultados.
/// Divide os items em blocos contíguos, um por worker.
pub fn parallel_map<T, R, F>(items: &[T], workers: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send + Default + Clone,
    F: Fn(&T) -> R + Sync,
{
    let n = items.len();
    let mut out: Vec<R> = vec![R::default(); n];
    if n == 0 {
        return out;
    }
    let workers = workers.clamp(1, n);
    let chunk = n.div_ceil(workers);
    let f = &f;
    thread::scope(|s| {
        for (out_c, in_c) in out.chunks_mut(chunk).zip(items.chunks(chunk)) {
            s.spawn(move || {
                for (o, it) in out_c.iter_mut().zip(in_c) {
                    *o = f(it);
                }
            });
        }
    });
    out
}

/// Soma em paralelo (reduce) — cada worker soma o seu bloco, depois junta-se.
pub fn parallel_sum(items: &[i64], workers: usize) -> i64 {
    if items.is_empty() {
        return 0;
    }
    let workers = workers.clamp(1, items.len());
    let chunk = items.len().div_ceil(workers);
    let mut parciais: Vec<i64> = vec![0; items.chunks(chunk).count()];
    thread::scope(|s| {
        for (slot, blk) in parciais.iter_mut().zip(items.chunks(chunk)) {
            s.spawn(move || {
                *slot = blk.iter().sum();
            });
        }
    });
    parciais.iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ayize_hal::{best_device, CpuDevice, Caps, Device};

    #[test]
    fn parallel_map_iguala_o_sequencial() {
        let xs: Vec<i64> = (0..1000).collect();
        let par = parallel_map(&xs, 4, |x| x * x);
        let seq: Vec<i64> = xs.iter().map(|x| x * x).collect();
        assert_eq!(par, seq);
    }

    #[test]
    fn parallel_map_preserva_ordem() {
        let xs: Vec<i64> = (0..17).collect(); // tamanho não-múltiplo dos workers
        let par = parallel_map(&xs, 4, |x| x + 100);
        assert_eq!(par[0], 100);
        assert_eq!(par[16], 116);
    }

    #[test]
    fn parallel_sum_correcta() {
        let xs: Vec<i64> = (1..=1000).collect();
        assert_eq!(parallel_sum(&xs, num_workers()), 500_500);
    }

    #[test]
    fn parallel_sum_lista_vazia() {
        assert_eq!(parallel_sum(&[], 4), 0);
    }

    #[test]
    fn runtime_corre_matmul_da_hal() {
        // o runtime orquestra; a HAL faz a conta. Integração real entre crates.
        let dev: Box<dyn Device> = best_device();
        let r = dev.matmul(&[1.0, 2.0, 3.0, 4.0], &[5.0, 6.0, 7.0, 8.0], 2, 2, 2).unwrap();
        assert_eq!(r, vec![19.0, 22.0, 43.0, 50.0]);
    }

    #[test]
    fn varias_matmuls_em_paralelo() {
        let a = vec![1.0f32, 2.0, 3.0, 4.0];
        let lotes: Vec<u32> = (0..8).collect();
        let dev = CpuDevice::new(&Caps::default());
        // cada "lote" multiplica a por a — testa paralelismo + HAL juntos
        let res = parallel_map(&lotes, 4, |_| dev.matmul(&a, &a, 2, 2, 2).unwrap());
        assert_eq!(res.len(), 8);
        assert_eq!(res[0], vec![7.0, 10.0, 15.0, 22.0]); // [[1,2],[3,4]]^2
    }
}
