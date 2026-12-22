// matmul ingénuo 512x512 (i-k-j), 1 thread, sem BLAS — referência assimétrica para az/tensor.az
fn main() {
    let n = 512usize; let a = vec![1.0f64; n * n]; let b = vec![1.0f64; n * n]; let mut c = vec![0.0f64; n * n];
    for i in 0..n { for k in 0..n { let aik = a[i * n + k]; for j in 0..n { c[i * n + j] += aik * b[k * n + j]; } } }
    println!("{:.1}", c[0]);
}
