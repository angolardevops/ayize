//! Demonstra o módulo `flags`: parsing de argumentos. Corre com:
//!   cargo run -p ayize-stdlib --example flags_demo -- run app.az --target=linux/amd64 --release

use ayize_stdlib::flags;

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = flags::parse(&argv);

    println!("posicionais: {:?}", args.positionals);
    println!("target:      {:?}", args.get("target"));
    println!("release?     {}", args.has("release"));

    // exemplo de uso típico numa toolchain
    match args.positionals.first().map(|s| s.as_str()) {
        Some("run") => println!("\n→ correr {:?}", args.positionals.get(1)),
        Some("build") => println!("\n→ compilar (release={})", args.has("release")),
        _ => println!("\nuso: <comando> [ficheiro] [--target=...] [--release]"),
    }
}
