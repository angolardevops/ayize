//! Driver da Ayeze — assembla o pipeline completo e corre ficheiros `.az`.
//!
//! É o "runner" que o bootstrap (stage1) usa: lexer → parser → análise semântica
//! → interpretador. Junta todos os crates reais das Partes 4–8 numa só porta.

use ayeze_parser::Parser;
use ayeze_sema::{check_function, Diagnostic, Resolver};

pub use ayeze_interp::Value;

#[derive(Debug)]
pub enum DriverError {
    Lex(String),
    Parse(String),
}

/// Faz a análise estática de um programa: resolução de nomes + retornos garantidos.
/// Devolve a lista de diagnósticos (vazia = programa limpo).
pub fn analyse(src: &str) -> Result<Vec<Diagnostic>, DriverError> {
    let toks = ayeze_lexer::tokenize(src).map_err(|e| DriverError::Lex(format!("{e:?}")))?;
    let fns = Parser::new(toks)
        .parse_program()
        .map_err(|e| DriverError::Parse(format!("{e:?}")))?;

    let mut resolver = Resolver::new();
    resolver.resolve_program(&fns);
    let mut diags = resolver.diags;
    for f in &fns {
        if let Some(d) = check_function(f) {
            diags.push(d);
        }
    }
    Ok(diags)
}

/// Corre um programa Ayeze (string), chamando `main()`. Erro legível (sem pânico).
pub fn run_str(src: &str) -> Result<Value, String> {
    ayeze_interp::try_run(src)
}

/// Corre um ficheiro `.az` do disco. Erro legível em caso de I/O, lexing ou parsing.
pub fn run_file(path: &str) -> Result<Value, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("não consegui ler '{path}': {e}"))?;
    ayeze_interp::try_run(&src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corre_fib_de_string() {
        let src = "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } fn main() { return fib(10) }";
        assert_eq!(run_str(src).unwrap(), Value::Int(55));
    }

    #[test]
    fn corre_ficheiro_fib() {
        // o caminho é relativo à raiz do crate (CARGO_MANIFEST_DIR aponta para crates/ayeze-driver)
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/fib.az");
        assert_eq!(run_file(path).unwrap(), Value::Int(55));
    }

    #[test]
    fn corre_ficheiro_factorial() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/factorial.az");
        assert_eq!(run_file(path).unwrap(), Value::Int(720));
    }

    #[test]
    fn programa_limpo_nao_tem_diagnosticos() {
        let src = "fn add(a, b) { return a + b } fn main() { return add(1, 2) }";
        assert!(analyse(src).unwrap().is_empty());
    }

    #[test]
    fn analise_apanha_nome_desconhecido() {
        let src = "fn main() { return desconhecido }";
        let diags = analyse(src).unwrap();
        assert!(diags.iter().any(|d| d.code == "E0425"));
    }

    #[test]
    fn analise_apanha_retorno_em_falta() {
        let src = "fn f() -> int { let x = 1 } fn main() { return 0 }";
        let diags = analyse(src).unwrap();
        assert!(diags.iter().any(|d| d.code == "E0317"));
    }
}
