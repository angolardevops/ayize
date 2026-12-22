fn main() {
    let n = 120usize; let (mut a, mut b) = (Vec::new(), Vec::new());
    for i in 0..n * n { a.push((i % 13) as f64); b.push((i % 7) as f64); }
    let mut c = vec![0.0f64; n * n];
    for i in 0..n { for k in 0..n { let aik = a[i * n + k]; for j in 0..n { c[i * n + j] += aik * b[k * n + j]; } } }
    println!("{:.1}", c.iter().sum::<f64>());
}
