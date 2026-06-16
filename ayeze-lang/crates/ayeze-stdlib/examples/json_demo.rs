//! Demonstra o módulo `json`: parse, acesso a campos, serializar e o formatador
//! `jq` (elegante e colorido). Corre com:
//!   cargo run -p ayeze-stdlib --example json_demo

use ayeze_stdlib::json::{self, Json};

fn main() {
    let fonte = r#"{"nome":"ayeze","versao":1,"llm":true,"tags":["fast","safe",null]}"#;

    // 1) parse → árvore Json
    let v = json::parse(fonte).expect("JSON válido");

    // 2) acesso a campos
    if let Some(Json::Str(n)) = v.get("nome") {
        println!("nome = {n}");
    }

    // 3) serializar compacto (para ficheiros/rede)
    println!("\ncompacto:\n{}", json::to_string(&v));

    // 4) jq — pretty-print elegante (indent = 2)
    println!("\njq (indent 2):\n{}", json::jq(&v, 2));

    // 5) jq colorido — saída elegante e colorida no terminal (estilo `jq`)
    println!("\njq colorido:\n{}", json::jq_color(&v, 2));
}
