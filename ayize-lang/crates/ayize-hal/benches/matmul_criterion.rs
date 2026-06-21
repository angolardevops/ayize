//! Criterion benchmark for the CPU matmul kernel (the HAL's guaranteed floor).
//! Benches the scalar `CpuDevice::matmul` on square matrices. Run with:
//!   cargo bench -p ayize-hal --bench matmul_criterion
//! Smoke-compile only (CI gate): cargo bench --no-run

use ayize_hal::{Caps, CpuDevice, Device};
use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};

fn bench_matmul(c: &mut Criterion) {
    let dev = CpuDevice::new(&Caps::default());
    let mut group = c.benchmark_group("matmul_cpu");
    for &n in &[64usize, 128] {
        let a = vec![1.0f32; n * n];
        let b = vec![2.0f32; n * n];
        // FLOPs for an n×n×n matmul: 2*n^3 (mul + add per inner-product term).
        group.throughput(Throughput::Elements((2 * n * n * n) as u64));
        group.bench_function(format!("{n}x{n}"), |bench| {
            bench.iter(|| dev.matmul(black_box(&a), black_box(&b), n, n, n));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_matmul);
criterion_main!(benches);
