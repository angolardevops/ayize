//! Arranca o servidor compatível com a OpenAI (loop). Corre com:
//!   cargo run -p ayize-stdlib --example serve_run
//! Depois, noutro terminal:
//!   curl -s localhost:8787/v1/chat/completions -d '{"messages":[{"role":"user","content":"olá"}]}'

use ayize_stdlib::serve;

fn main() {
    let addr = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:8787".to_string());
    println!("a servir API compatível com a OpenAI em http://{addr}");
    serve::openai_server().serve(&addr).unwrap();
}
