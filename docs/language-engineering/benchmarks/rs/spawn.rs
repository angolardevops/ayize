// A std do Rust não tem tarefas verdes: 10k OS-threads (diferença semântica documentada)
use std::sync::mpsc::channel; use std::thread;
fn main() {
    let n = 10000i64; let (tx, rx) = channel::<i64>(); let mut hs = Vec::new();
    for i in 0..n { let tx = tx.clone(); hs.push(thread::spawn(move || { tx.send(i * 2).unwrap(); })); }
    drop(tx); let mut s = 0i64; for _ in 0..n { s += rx.recv().unwrap(); }
    for h in hs { h.join().unwrap(); } println!("{}", s);
}
