//! Demonstra o módulo `io`: escrever, ler e ler linhas. Corre com:
//!   cargo run -p ayeze-stdlib --example io_demo

use ayeze_stdlib::io;

fn main() {
    let path = {
        let mut p = std::env::temp_dir();
        p.push("ayeze_io_demo.txt");
        p.to_string_lossy().to_string()
    };

    io::write(&path, "linha 1\nlinha 2\nlinha 3").expect("escrever");
    println!("escrito em {path}");

    let conteudo = io::read_to_string(&path).expect("ler");
    println!("\nconteúdo:\n{conteudo}");

    let linhas = io::read_lines(&path).expect("ler linhas");
    println!("\n{} linhas:", linhas.len());
    for (i, l) in linhas.iter().enumerate() {
        println!("  {}: {l}", i + 1);
    }

    let _ = std::fs::remove_file(&path);
}
