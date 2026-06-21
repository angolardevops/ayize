//! Criterion benchmark for the lexer (statistical, with warm-up and outlier
//! analysis). Complements the dependency-free `lexer_bench.rs`. Run with:
//!   cargo bench -p ayize-lexer --bench lexer_criterion
//! Smoke-compile only (CI gate): cargo bench --no-run

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};

fn corpus(repeats: usize) -> String {
    let unit = r#"
fn sum_squares(nums: list<int>) -> int {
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
    unit.repeat(repeats)
}

fn bench_tokenize(c: &mut Criterion) {
    let src = corpus(200);
    let mut group = c.benchmark_group("lexer");
    group.throughput(Throughput::Bytes(src.len() as u64));
    group.bench_function("tokenize", |b| {
        b.iter(|| ayize_lexer::tokenize(black_box(&src)).unwrap());
    });
    group.finish();
}

criterion_group!(benches, bench_tokenize);
criterion_main!(benches);
