//! O `parallel.map` tem de compensar em código que aloca muito.
//!
//! PORQUÊ: na v0.53.0, o alocador que conta os bytes vivos somava num só contador, disputado por
//! todas as threads, e um `parallel.map` destes demorava tanto como o mesmo trabalho em sequência
//! (#522, corrigido na #552). Nenhum teste o viu, porque os resultados estavam certos.
//!
//! Compara dois tempos da MESMA máquina, e não um tempo com um valor fixo, e usa o melhor de cada
//! lado para aguentar uma máquina ocupada. Só corre em release (`cargo test --release`; no CI, no job
//! `bench-train`): em debug o interpretador é tão lento que a disputa não se vê, e o teste passava
//! com e sem o defeito.

use std::process::Command;
use std::time::{Duration, Instant};

const WORK: &str = "fn work(n) {
    let mut total = 0
    let mut i = 0
    while i < 50000 {
        let xs = [i, n, i + n]
        let s = \"k${i}\"
        total = total + len(xs) + len(s)
        i = i + 1
    }
    return total
}
";

/// Num Apple M5 Pro: ≈ 0,3× sem disputa e ≈ 1,3× com o contador disputado. São 8 workers porque, com
/// 2 a 4, o alocador do macOS já come boa parte do ganho, com ou sem o contador.
const MAX_RATIO: f64 = 0.7;

fn time(tag: &str, main: &str) -> Duration {
    let f = std::env::temp_dir().join(format!("ayize-scaling-{tag}-{}.az", std::process::id()));
    std::fs::write(&f, format!("{WORK}{main}")).unwrap();
    let start = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("run")
        .arg(&f)
        .env_remove("AYIZE_MEMLIMIT")
        .output()
        .unwrap();
    let took = start.elapsed();
    let _ = std::fs::remove_file(&f);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    // Por volta: 3 da lista, 1 do `k` e os algarismos de `i`.
    let total: usize = (0..50_000).map(|i: usize| 4 + i.to_string().len()).sum();
    assert_eq!(
        stdout,
        format!("[{}]\n", [total.to_string().as_str(); 8].join(", ")),
        "{stderr}"
    );
    took
}

#[test]
#[cfg_attr(debug_assertions, ignore = "só mede alguma coisa em release")]
fn parallel_map_compensa_em_codigo_que_aloca() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    if cores < 4 {
        eprintln!("ignorado: precisa de 4 núcleos, há {cores}");
        return;
    }
    let seq = || {
        time(
            "seq",
            "fn main() { print([1, 2, 3, 4, 5, 6, 7, 8].map(work)) }\n",
        )
        .as_secs_f64()
    };
    let par = || {
        time(
            "par",
            "import parallel\nfn main() { print(parallel.map([1, 2, 3, 4, 5, 6, 7, 8], work)) }\n",
        )
        .as_secs_f64()
    };
    // A primeira execução do binário é mais lenta (o sistema verifica-o): não conta.
    seq();
    let (mut best_seq, mut best_par) = (f64::INFINITY, f64::INFINITY);
    for round in 1..=10 {
        best_seq = best_seq.min(seq());
        best_par = best_par.min(par());
        if round >= 3 && best_par <= MAX_RATIO * best_seq {
            break;
        }
    }
    let ratio = best_par / best_seq;
    println!("parallel.map com 8 workers: {ratio:.2}× o tempo sequencial ({cores} núcleos)");
    assert!(ratio <= MAX_RATIO, "parallel.map demorou {ratio:.2}× o sequencial (máximo {MAX_RATIO}×): as threads disputam alguma coisa");
}
