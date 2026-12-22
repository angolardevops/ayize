//! Limpeza/validação de texto com regex — o companheiro do `csv` num pipeline de
//! dados. Mostra is_match (validação), find (extração) e replace_all (limpeza),
//! e que NÃO há backtracking catastrófico. Corre com:
//!   cargo run -p ayize-stdlib --example regex_demo

use ayize_stdlib::regex::Regex;

fn main() {
    // Validação: um email simples (ancorado).
    let email = Regex::new(r"^[a-z0-9.]+@[a-z0-9]+\.[a-z]+$").unwrap();
    for addr in ["ana@kaeso.co", "invalido@@x", "sem-arroba.com"] {
        println!("{addr:>18}  válido? {}", email.is_match(addr).unwrap());
    }

    // Extração: o primeiro número de uma linha de log.
    let num = Regex::new("[0-9]+").unwrap();
    println!("\nfind('status 404 em 12ms') = {:?}", num.find("status 404 em 12ms").unwrap());

    // Limpeza: colapsar dígitos e mascarar.
    let masked = Regex::new("[0-9]+").unwrap().replace_all("cartão 1234 5678", "####").unwrap();
    println!("replace_all → {masked:?}");

    // Robustez: o padrão que paralisa motores de backtracking corre num instante.
    let evil = Regex::new("(a+)+$").unwrap();
    let bomb = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!";
    println!("\n'(a+)+$' em 36×'a'+'!'  → {}  (sem backtracking catastrófico)", evil.is_match(bomb).unwrap());
}
