//! `proto <b|c> <ficheiro.az>`: corre um programa num dos motores do protótipo do LE-016.
use ayize_interp::proto::{run, Engine};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let engine = match a.get(1).map(String::as_str) {
        Some("b") => Engine::Bytecode,
        Some("c") => Engine::Closures,
        _ => panic!("uso: proto <b|c> <ficheiro.az>"),
    };
    let src = std::fs::read_to_string(&a[2]).expect("ler o programa");
    if let Err(e) = run(&src, engine) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
