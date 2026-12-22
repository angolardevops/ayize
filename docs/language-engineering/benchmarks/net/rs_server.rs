// Servidor "hello" só com a std do Rust: uma OS-thread por ligação, keep-alive suportado.
// NÃO é o tecto do Rust (tokio/hyper); é a referência sem dependências. Ver METHODOLOGY.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;
fn main() {
    let addr = std::env::args().nth(1).unwrap();
    let l = TcpListener::bind(addr).unwrap();
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        thread::spawn(move || {
            let mut w = s.try_clone().unwrap();
            let mut r = BufReader::new(s);
            loop {
                let mut close = false; let mut line = String::new(); let mut first = true;
                loop {
                    line.clear();
                    if r.read_line(&mut line).unwrap_or(0) == 0 { return; }
                    if first { first = false; }
                    if line.to_ascii_lowercase().starts_with("connection: close") { close = true; }
                    if line == "\r\n" { break; }
                }
                let _ = w.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello");
                if close { return; }
            }
        });
    }
}
