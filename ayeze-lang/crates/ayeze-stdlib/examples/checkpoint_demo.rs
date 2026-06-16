//! Interop: treinar um nanoGPT → gravar os pesos em safetensors → carregar num
//! modelo novo → gerar texto idêntico. Corre com:
//! cargo run -p ayeze-stdlib --example checkpoint_demo

use ayeze_stdlib::checkpoint;
use ayeze_stdlib::gpt::{train_next_token, Gpt};
use ayeze_stdlib::hash;
use ayeze_stdlib::random::Rng;
use ayeze_stdlib::tokenizer::CharTokenizer;

fn main() {
    let corpus = "ayeze treina llms. ayeze treina llms. ayeze treina llms.";
    let tok = CharTokenizer::from_text(corpus);
    let ids = tok.encode(corpus);

    // 1) treinar
    let mut rng = Rng::new(7);
    let trained = Gpt::new(tok.vocab_size(), 32, ids.len(), 64, 4, &mut rng);
    train_next_token(&trained, &ids, 700, 0.02);

    // 2) gravar os pesos no formato safetensors (Hugging Face)
    let bytes = checkpoint::save_state(&trained.state());
    println!("pesos gravados: {} bytes safetensors", bytes.len());
    println!("sha256: {}", hash::sha256_hex(&bytes));

    // 3) modelo NOVO + carregar os pesos
    let mut rng2 = Rng::new(123);
    let restored = Gpt::new(tok.vocab_size(), 32, ids.len(), 64, 4, &mut rng2);
    restored.load_state(&checkpoint::load_state(&bytes).unwrap());

    // 4) gerar de ambos — texto idêntico
    let prompt = tok.encode("ayeze ");
    let g1 = tok.decode(&trained.generate(&prompt, 20, 0.0, &mut Rng::new(0)));
    let g2 = tok.decode(&restored.generate(&prompt, 20, 0.0, &mut Rng::new(0)));
    println!("\ntreinado:  {g1:?}");
    println!("recarregado: {g2:?}");
    println!("idêntico: {}", g1 == g2);
    assert_eq!(g1, g2);
}
