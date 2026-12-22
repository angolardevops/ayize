use std::collections::HashMap;
fn main() {
    let n: i64 = 200000; let mut m: HashMap<String, i64> = HashMap::new();
    for i in 0..n { m.insert(format!("k{}", i), i); }
    let mut s = 0i64; for i in 0..n { s += m[&format!("k{}", i)]; }
    let mut xs: Vec<i64> = Vec::new(); for i in 0..n { xs.push((i * 7919) % n); }
    let mut ys = xs.clone(); ys.sort();
    println!("{}\n{}", s, ys[(n - 1) as usize]);
}
