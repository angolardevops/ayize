//! Demonstra o módulo `log`: texto vs JSON (saída real, determinística).
//! Corre com: cargo run -p ayeze-stdlib --example log_demo

use ayeze_stdlib::log::{self, Level, Record};

fn main() {
    let r = Record::new(
        Level::Info,
        "request",
        &[("path", "/v1/chat/completions"), ("status", "200"), ("ms", "42")],
        1718000000,
    );
    println!("texto: {}", log::format_text(&r));
    println!("json:  {}", log::format_json(&r));

    // emissão real para o stderr, carimbando a hora:
    log::warn("slow upstream", &[("ms", "1300")]);
    log::error("inference failed", &[("model", "gpt"), ("reason", "OOM")]);
}
