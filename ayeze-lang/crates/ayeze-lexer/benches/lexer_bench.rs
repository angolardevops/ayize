//! Benchmark de throughput do lexer — sem dependências externas (std::time).
//! Corre com:  cargo bench -p ayeze-lexer
//!
//! Mede quantos MB/s e tokens/s o lexer processa, repetindo sobre um fonte
//! sintético grande. Inclui aquecimento para a medição ser justa.

use ayeze_lexer::tokenize;
use std::time::Instant;

fn fonte_grande(repeticoes: usize) -> String {
    let unidade = r#"
fn soma_quadrados(nums: list<int>) -> int {
    let mut total = 0
    for n in nums { total = total + n ** 2 }
    return total
}
async fn fetch(url: string) -> Result<string, error> {
    defer io.print("done")
    let r = await http.get(url)?
    return Ok(r.body)
}
let m = a @ b |> normalize() |> softmax()
"#;
    unidade.repeat(repeticoes)
}

fn main() {
    let src = fonte_grande(2000);
    let bytes = src.len();

    // Aquecimento (caches frias não devem contar).
    let _ = tokenize(&src).unwrap();

    const N: u32 = 50;
    let inicio = Instant::now();
    let mut n_tokens = 0usize;
    for _ in 0..N {
        n_tokens = tokenize(&src).unwrap().len();
    }
    let decorrido = inicio.elapsed();

    let por_iter = decorrido / N;
    let mbps = (bytes as f64) / por_iter.as_secs_f64() / 1_000_000.0;
    let tokps = (n_tokens as f64) / por_iter.as_secs_f64() / 1_000_000.0;

    println!("== ayeze-lexer benchmark ==");
    println!("fonte:        {} bytes, {} tokens", bytes, n_tokens);
    println!("por iteração: {:?}", por_iter);
    println!("throughput:   {:.1} MB/s · {:.1} M tokens/s", mbps, tokps);
}
