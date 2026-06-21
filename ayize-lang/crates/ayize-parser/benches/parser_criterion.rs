//! Criterion benchmark for the parser (tokenize + parse to AST). Run with:
//!   cargo bench -p ayize-parser --bench parser_criterion
//! Smoke-compile only (CI gate): cargo bench --no-run

use ayize_lexer::tokenize;
use ayize_parser::Parser;
use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};

fn corpus(repeats: usize) -> String {
    let unit = r#"
fn sum_squares(nums: list<int>) -> int {
    let mut total = 0
    for n in nums { total = total + n ** 2 }
    return total
}

type Point { x: int  y: int
    fn norm(self) -> int { return self.x * self.x + self.y * self.y }
}

fn classify(n: int) -> string {
    return match n {
        0 => "zero",
        _ => if n > 0 { "pos" } else { "neg" },
    }
}
"#;
    unit.repeat(repeats)
}

fn bench_parse(c: &mut Criterion) {
    let src = corpus(100);
    let mut group = c.benchmark_group("parser");
    group.throughput(Throughput::Bytes(src.len() as u64));
    group.bench_function("tokenize_and_parse", |b| {
        b.iter(|| {
            let toks = tokenize(black_box(&src)).unwrap();
            Parser::new(toks).with_src(&src).parse_program().unwrap()
        });
    });
    group.finish();
}

criterion_group!(benches, bench_parse);
criterion_main!(benches);
