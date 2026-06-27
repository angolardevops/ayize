//! Ponte final "construir → treinar → SERVIR": treina um nanoGPT e responde a um
//! pedido no formato da API da OpenAI, com texto GERADO pelo modelo.
//! Corre com: cargo run -p ayize-stdlib --example serve_gpt_demo

use ayize_stdlib::gpt::{chat_reply, train_next_token, Gpt};
use ayize_stdlib::json;
use ayize_stdlib::random::Rng;
use ayize_stdlib::serve::chat_completion_with;
use ayize_stdlib::tokenizer::CharTokenizer;

fn main() {
    // 1) treinar o nanoGPT
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms.";
    let tok = CharTokenizer::from_text(corpus);
    let ids = tok.encode(corpus);
    let mut rng = Rng::new(7);
    let gpt = Gpt::new(tok.vocab_size(), 32, ids.len(), 64, 4, 1, &mut rng);
    let (first, last) = train_next_token(&gpt, &ids, 700, 0.02);
    println!("nanoGPT treinado: loss {first:.3} -> {last:.3}\n");

    // 2) um pedido OpenAI-compatível chega ao endpoint
    let request = r#"{"model":"ayize","messages":[{"role":"user","content":"ayize "}]}"#;
    println!("POST /v1/chat/completions");
    println!("{request}\n");

    // 3) o serve gera com o nanoGPT real e devolve a resposta OpenAI
    let resp = chat_completion_with(request, |prompt| chat_reply(&gpt, &tok, prompt, 22));
    println!("resposta (gerada pelo nanoGPT):");
    println!("{}", json::jq(&resp, 2));
}
