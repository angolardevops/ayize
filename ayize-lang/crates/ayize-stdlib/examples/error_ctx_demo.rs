//! error (wrapping/causa raiz) + context (cancelamento/deadline) — saída real.
//! Corre com: cargo run -p ayize-stdlib --example error_ctx_demo

use ayize_stdlib::context::Context;
use ayize_stdlib::error::Error;
use ayize_stdlib::time::Duration;

fn main() {
    // error: empilhar contexto preservando a causa raiz
    let root = Error::new("connection refused");
    let e = Error::wrap("fetch model", Error::wrap("dial 127.0.0.1:8080", root));
    println!("erro: {e}");
    println!("  causa raiz: {:?}", e.root().msg);
    println!("  is('refused')? {}", e.is("refused"));

    // context: cancelamento propaga para cópias
    let ctx = Context::background();
    let trabalho = ctx.clone();
    ctx.cancel();
    println!("\ncontext cancelado → trabalho.is_done() = {}  ({:?})", trabalho.is_done(), trabalho.err());

    // context: deadline
    let prazo = Context::with_timeout(Duration::from_millis(0));
    println!("context com prazo 0 → {:?}", prazo.err());
}
