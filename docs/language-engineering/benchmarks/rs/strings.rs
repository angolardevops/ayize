fn main() {
    let mut parts: Vec<String> = Vec::new(); for i in 0..100000 { parts.push(format!("ab{}", i % 10)); }
    let s = parts.join(","); println!("{}\n{}", s.len(), s.split(',').count());
}
