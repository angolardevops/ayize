// canal síncrono (rendezvous) entre duas OS-threads
use std::sync::mpsc::sync_channel; use std::thread;
fn main() {
    let (tx, rx) = sync_channel::<i64>(0);
    let h = thread::spawn(move || { for i in 0..100000 { tx.send(i).unwrap(); } });
    let mut s = 0i64; for v in rx { s += v; } h.join().unwrap(); println!("{}", s);
}
