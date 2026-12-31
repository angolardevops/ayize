//! Lê contas do stdin e escreve as respostas: é o que o `tools/oraculo.py` compara com o Python.
use std::io::{read_to_string, stdin, stdout, Write};

fn main() -> std::io::Result<()> {
    let out: String = read_to_string(stdin())?.lines().map(|l| ayize_decimal::oracle(l) + "\n").collect();
    stdout().write_all(out.as_bytes())
}
