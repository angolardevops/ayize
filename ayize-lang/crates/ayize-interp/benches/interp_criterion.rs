//! Criterion benchmark for the tree-walking interpreter: end-to-end execution of
//! small deterministic programs (parse + resolve + eval via the public `try_run`).
//! Run with:  cargo bench -p ayize-interp --bench interp_criterion
//! Smoke-compile only (CI gate): cargo bench --no-run

use criterion::{black_box, criterion_group, criterion_main, Criterion};

const FIB: &str = "fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\n\
                   fn main() -> int { return fib(22) }\n";

const LOOP_SUM: &str =
    "fn main() -> int { let mut s = 0  for i in 0..20000 { s = s + i }  return s }\n";

fn bench_interp(c: &mut Criterion) {
    let mut group = c.benchmark_group("interp");
    group.bench_function("fib22", |b| {
        b.iter(|| ayize_interp::try_run(black_box(FIB)).unwrap());
    });
    group.bench_function("loop_sum_20k", |b| {
        b.iter(|| ayize_interp::try_run(black_box(LOOP_SUM)).unwrap());
    });
    group.finish();
}

criterion_group!(benches, bench_interp);
criterion_main!(benches);
