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
            eprintln!("erro a ler '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    // Análise estática primeiro: recusa correr se houver ERROS (avisos não bloqueiam).
    match analyse(&src) {
        Ok(diags) => {
            let erros: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
            if !erros.is_empty() {
                eprintln!("{path}: não corre — {} erro(s):", erros.len());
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
    match run_str(&src) {
        Ok(v) => {
            println!("{v:?}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("erro a correr '{path}': {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_check(path: &str) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("erro a ler '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    match analyse(&src) {
        Ok(diags) if diags.is_empty() => {
            println!("✓ {path}: sem problemas");
            ExitCode::SUCCESS
        }
        Ok(diags) => {
            let mut erros = 0;
            for d in &diags {
                let tag = if d.severity == Severity::Error { erros += 1; "erro" } else { "aviso" };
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
            eprintln!("erro a ler '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    match fmt::format_program(&src) {
        Ok(formatado) if check => {
            if formatado == src {
                ExitCode::SUCCESS
            } else {
                eprintln!("{path}: não está formatado (corre `ayeze fmt {path}`)");
                ExitCode::FAILURE
            }
        }
        Ok(formatado) => {
            if let Err(e) = std::fs::write(path, formatado) {
                eprintln!("erro a escrever '{path}': {e}");
                return ExitCode::FAILURE;
            }
            println!("formatado: {path}");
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
        eprintln!("não consegui criar o projecto '{nome}'");
        return ExitCode::FAILURE;
    }
    let manifest = format!("[package]\nname = \"{nome}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n");
    let main_az = "fn main() {\n    print(\"Olá, Ayeze!\")\n}\n";
    let _ = fs::write(format!("{nome}/Ayeze.toml"), manifest);
    let _ = fs::write(format!("{nome}/src/main.az"), main_az);
    println!("projecto '{nome}' criado");
    ExitCode::SUCCESS
}
