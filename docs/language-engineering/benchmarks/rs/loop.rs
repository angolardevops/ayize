fn main() {
    let lim: i64 = 10_000_000 + std::env::args().count() as i64 - 1;
    let (mut acc, mut i) = (0i64, 0i64);
    while i < lim { acc = (acc + i * 7) % 1000003; i += 1; }
    println!("{}", acc);
}
