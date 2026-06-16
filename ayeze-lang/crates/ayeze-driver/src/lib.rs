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
    let prog = Parser::new(toks)
        .parse_program()
        .map_err(|e| DriverError::Parse(format!("{e:?}")))?;

    let mut resolver = Resolver::new();
    resolver.resolve_program(&prog);
    let mut diags = resolver.diags;
    for f in &prog.functions {
        if let Some(d) = check_function(f) {
            diags.push(d);
        }
    }
    // Conformâncias declaradas (`type T : Contract`): contrato existe + é satisfeito.
    diags.extend(ayeze_sema::check_contracts(&prog));
    Ok(diags)
}

/// Para cada `type`, lista os contratos que satisfaz **estruturalmente** (mesmo sem
/// os declarar) — introspeção estilo Go ("que interfaces este tipo satisfaz?").
pub fn conformances(src: &str) -> Result<Vec<(String, Vec<String>)>, DriverError> {
    let toks = ayeze_lexer::tokenize(src).map_err(|e| DriverError::Lex(format!("{e:?}")))?;
    let prog = Parser::new(toks)
        .parse_program()
        .map_err(|e| DriverError::Parse(format!("{e:?}")))?;
    Ok(prog
        .types
        .iter()
        .map(|ty| {
            let sat: Vec<String> = prog
                .contracts
                .iter()
                .filter(|c| ayeze_sema::satisfies(ty, c))
                .map(|c| c.name.clone())
                .collect();
            (ty.name.clone(), sat)
        })
        .collect())
}

/// Uma entrada no *outline* de um programa: assinatura + doc-comment.
#[derive(Debug, Clone, PartialEq)]
pub struct DocEntry {
    pub name: String,
    pub params: Vec<String>,
    pub doc: Option<String>,
}

/// Extrai o *outline* documentado de um programa — nome, parâmetros e `///` de cada
/// função. É a base de introspeção para o LSP (hover), o `ayeze doc`, e para agentes
/// LLM que leem/escrevem código Ayeze (o diferencial "linguagem de IA").
pub fn docs(src: &str) -> Result<Vec<DocEntry>, DriverError> {
    let toks = ayeze_lexer::tokenize(src).map_err(|e| DriverError::Lex(format!("{e:?}")))?;
    let prog = Parser::new(toks)
        .parse_program()
        .map_err(|e| DriverError::Parse(format!("{e:?}")))?;
    Ok(prog
        .functions
        .into_iter()
        .map(|f| DocEntry {
            name: f.name,
            params: f.params.into_iter().map(|p| p.name).collect(),
            doc: f.doc,
        })
        .collect())
}

/// Corre um programa Ayeze (string), chamando `main()`. Erro legível (sem pânico).
pub fn run_str(src: &str) -> Result<Value, String> {
    ayeze_interp::try_run(src)
}

/// Corre um ficheiro `.az` do disco. Erro legível em caso de I/O, lexing ou parsing.
pub fn run_file(path: &str) -> Result<Value, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read '{path}': {e}"))?;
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
    fn analyse_apanha_conformancia_em_falta() {
        let src = "contract Stringer { fn to_string(self) -> string } type Bad : Stringer { x: int }";
        let diags = analyse(src).unwrap();
        assert!(diags.iter().any(|d| d.code == "E0560"), "diags: {diags:?}");
    }

    #[test]
    fn conformances_lista_satisfacao_implicita() {
        let src = "contract Stringer { fn to_string(self) -> string } \
                   type User { name: string  fn to_string(self) -> string { return self.name } }";
        let conf = conformances(src).unwrap();
        assert_eq!(conf.len(), 1);
        assert_eq!(conf[0].0, "User");
        assert_eq!(conf[0].1, vec!["Stringer"]); // satisfaz mesmo sem o declarar
    }

    #[test]
    fn docs_extrai_outline_com_doc_comments() {
        let src = "/// Soma a e b.\nfn add(a, b) { return a + b }\nfn main() { return 0 }";
        let outline = docs(src).unwrap();
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].name, "add");
        assert_eq!(outline[0].params, vec!["a", "b"]);
        assert_eq!(outline[0].doc.as_deref(), Some("Soma a e b."));
        assert_eq!(outline[1].name, "main");
        assert_eq!(outline[1].doc, None); // sem doc-comment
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
