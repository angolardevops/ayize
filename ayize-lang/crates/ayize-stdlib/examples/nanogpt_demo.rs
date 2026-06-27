//! nanoGPT end-to-end: tokenizer → treino → GERAÇÃO de texto (saída real).
//! Junta TODO o track de IA: autograd + atenção causal + embedding + cross-entropy
//! + Adam + tokenizer. Corre com: cargo run -p ayize-stdlib --example nanogpt_demo

use ayize_stdlib::gpt::{train_next_token, Gpt};
use ayize_stdlib::random::Rng;
use ayize_stdlib::tokenizer::CharTokenizer;

fn main() {
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms.";
    let tok = CharTokenizer::from_text(corpus);
    let ids = tok.encode(corpus);
    println!("corpus = {:?}  (vocab {} chars, {} tokens)", corpus, tok.vocab_size(), ids.len());

    let mut rng = Rng::new(7);
    let gpt = Gpt::new(tok.vocab_size(), 32, ids.len(), 64, 4, 1, &mut rng);

    let (first, last) = train_next_token(&gpt, &ids, 700, 0.02);
    println!("treino: loss {first:.4} -> {last:.4}");

    // geração GULOSA a partir de um prompt — deve continuar o padrão aprendido.
    let mut gen_rng = Rng::new(0);
    let prompt = tok.encode("ayize ");
    let out = gpt.generate(&prompt, 24, 0.0, &mut gen_rng);
    println!("prompt  = {:?}", "ayize ");
    println!("gerado  = {:?}", tok.decode(&out));
}
