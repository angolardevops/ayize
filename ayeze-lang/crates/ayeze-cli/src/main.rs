//! A toolchain `ayeze` — CLI estilo cargo (Parte 12).
//!
//! Comandos reais: `run`, `check`, `fmt`, `new`. Assenta no `ayeze-driver`.

mod fmt;

use ayeze_driver::{analyse, run_str};
use ayeze_sema::Severity;
use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "ayeze", version, about = "A toolchain da linguagem Ayeze")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Cria um novo projecto Ayeze.
    New { nome: String },
    /// Corre um ficheiro .az (chama main()).
    Run { ficheiro: String },
    /// Analisa um ficheiro .az (resolução de nomes, retornos) sem o correr.
    Check { ficheiro: String },
    /// Formata um ficheiro .az (canónico). Com --check, só verifica.
    Fmt {
        ficheiro: String,
        #[arg(long)]
        check: bool,
    },
}

fn main() -> ExitCode {
    // Hardening (H1): silencia o printer de panic do Rust para que NENHUM detalhe
    // interno (`crates/...:linha`) vaze para o utilizador. Os erros do programa
    // Ayeze chegam sempre por `RuntimeError` com código; um panic é um bug NOSSO
    // e é reportado de forma limpa (ver `cmd_run`).
    std::panic::set_hook(Box::new(|_| {}));
    match Cli::parse().cmd {
        Cmd::New { nome } => cmd_new(&nome),
        Cmd::Run { ficheiro } => cmd_run(&ficheiro),
        Cmd::Check { ficheiro } => cmd_check(&ficheiro),
        Cmd::Fmt { ficheiro, check } => cmd_fmt(&ficheiro, check),
    }
}

fn cmd_run(path: &str) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    // Análise estática primeiro: recusa correr se houver ERROS (avisos não bloqueiam).
    match analyse(&src) {
        Ok(diags) => {
            let erros: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
            if !erros.is_empty() {
                eprintln!("{path}: will not run — {} error(s):", erros.len());
                for d in erros {
                    eprintln!("  [{}] {}", d.code, d.msg);
                }
                return ExitCode::FAILURE;
            }
        }
        Err(e) => {
            eprintln!("{e:?}");
            return ExitCode::FAILURE;
        }
    }
    // Fronteira anti-panic: um panic interno vira um erro limpo, nunca o stack
    // trace do Rust. (O stack overflow aborta e não é apanhável — por isso o
    // interpretador tem um limite de profundidade, ver H2.)
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_str(&src))) {
        Ok(Ok(v)) => {
            println!("{v:?}");
            ExitCode::SUCCESS
        }
        Ok(Err(e)) => {
            eprintln!("error running '{path}': {e}");
            ExitCode::FAILURE
        }
        Err(_) => {
            eprintln!("error running '{path}': [E0500] internal interpreter error (this is a bug; please report)");
            ExitCode::FAILURE
        }
    }
}

fn cmd_check(path: &str) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    match analyse(&src) {
        Ok(diags) if diags.is_empty() => {
            println!("✓ {path}: no problems");
            ExitCode::SUCCESS
        }
        Ok(diags) => {
            let mut erros = 0;
            for d in &diags {
                let tag = if d.severity == Severity::Error { erros += 1; "error" } else { "warning" };
                println!("[{}] {}: {}", d.code, tag, d.msg);
            }
            if erros > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Err(e) => {
            eprintln!("{e:?}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_fmt(path: &str, check: bool) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    match fmt::format_program(&src) {
        Ok(formatado) if check => {
            if formatado == src {
                ExitCode::SUCCESS
            } else {
                eprintln!("{path}: not formatted (run `ayeze fmt {path}`)");
                ExitCode::FAILURE
            }
        }
        Ok(formatado) => {
            if let Err(e) = std::fs::write(path, formatado) {
                eprintln!("error writing '{path}': {e}");
                return ExitCode::FAILURE;
            }
            println!("formatted: {path}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_new(nome: &str) -> ExitCode {
    use std::fs;
    if fs::create_dir_all(format!("{nome}/src")).is_err() {
        eprintln!("could not create project '{nome}'");
        return ExitCode::FAILURE;
    }
    let manifest = format!("[package]\nname = \"{nome}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n");
    let main_az = "fn main() {\n    print(\"Olá, Ayeze!\")\n}\n";
    let _ = fs::write(format!("{nome}/Ayeze.toml"), manifest);
    let _ = fs::write(format!("{nome}/src/main.az"), main_az);
    println!("project '{nome}' created");
    ExitCode::SUCCESS
}
