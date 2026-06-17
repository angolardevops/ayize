//! Demonstra o `serve`: a resposta OpenAI e o streaming SSE (determinístico, sem
//! abrir porta). Corre com: cargo run -p ayize-stdlib --example serve_demo
//!
//! Para o servidor a sério (com curl), ver `serve_run.rs`.

use ayize_stdlib::{json, serve};

fn main() {
    let body = r#"{"model":"ayize","messages":[{"role":"user","content":"olá mundo"}]}"#;

    println!("== POST /v1/chat/completions → resposta (formato OpenAI) ==");
    println!("{}", json::jq(&serve::chat_completion(body), 2));

    println!("\n== streaming SSE (token-a-token) ==");
    for chunk in serve::chat_stream_chunks(body) {
        print!("{chunk}");
    }
}
