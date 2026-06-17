//! Demonstra o tokenizer: char-level e BPE byte-level (saída real).
//! Corre com: cargo run -p ayize-stdlib --example tokenizer_demo

use ayize_stdlib::tokenizer::{Bpe, CharTokenizer};

fn main() {
    // char-level (nanoGPT pequeno)
    let ct = CharTokenizer::from_text("hello ayize");
    println!("char vocab = {}, encode('hello') = {:?}", ct.vocab_size(), ct.encode("hello"));
    println!("  decode -> {:?}", ct.decode(&ct.encode("hello")));

    // BPE byte-level (estilo GPT)
    let corpus = "the cat sat on the mat, the cat ran on the mat";
    let bpe = Bpe::train(corpus, 300);
    let text = "the cat on the mat";
    let ids = bpe.encode(text);
    println!(
        "\nBPE vocab = {}, '{}' → {} tokens (de {} bytes)",
        bpe.vocab_size(),
        text,
        ids.len(),
        text.len()
    );
    println!("  ids    = {ids:?}");
    println!("  decode = {:?}  (lossless = {})", bpe.decode(&ids), bpe.decode(&ids) == text);
    println!("  utf-8: {:?}", bpe.decode(&bpe.encode("café ☕")));
}
