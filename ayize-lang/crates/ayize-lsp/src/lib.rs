//! Motor de análise do Language Server da Ayize (Parte 13).
//!
//! Funções puras e testáveis que reaproveitam o front-end (lexer/parser/sema).
//! O servidor LSP (tower-lsp, JSON-RPC sobre stdio) é uma camada fina que chama
//! estas funções e converte os resultados para os tipos do protocolo LSP.

use ayize_parser::Parser;

/// Um diagnóstico no formato que o LSP consome (posição 1-based + severidade).
#[derive(Debug, Clone, PartialEq)]
pub struct LspDiag {
    pub line: usize,
    pub col: usize,
    pub severity: &'static str, // "error" | "warning"
    pub code: String,
    pub message: String,
}

/// Calcula os diagnósticos de um documento `.az` (erros de lexing/parsing com
/// posição exacta; avisos/erros semânticos com código e mensagem).
pub fn diagnostics(src: &str) -> Vec<LspDiag> {
    // 1) Lexing — erro com posição exacta (o lexer carrega spans).
    let toks = match ayize_lexer::tokenize(src) {
        Ok(t) => t,
        Err(e) => {
            let (line, col) = ayize_lexer::line_col(src, e.span.start);
            return vec![LspDiag {
                line,
                col,
                severity: "error",
                code: "LEX".into(),
                message: format!("caractere inesperado: {:?}", e.text),
            }];
        }
    };

    // 2) Parsing — erro com posição exacta (ParseError carrega span).
    let prog = match Parser::new(toks).parse_program() {
        Ok(f) => f,
        Err(e) => {
            let (line, col) = ayize_lexer::line_col(src, e.span.start);
            return vec![LspDiag {
                line,
                col,
                severity: "error",
                code: "PARSE".into(),
                message: e.msg,
            }];
        }
    };

    // 3) Semântica — códigos/mensagens (posição precisa fica para quando a AST
    //    carregar spans; por agora reportamos na linha 1, ver Parte 7).
    let mut out = Vec::new();
    let mut resolver = ayize_sema::Resolver::new();
    resolver.resolve_program(&prog);
    for d in &resolver.diags {
        out.push(LspDiag {
            line: 1,
            col: 1,
            severity: if d.is_error() { "error" } else { "warning" },
            code: d.code.to_string(),
            message: d.msg.clone(),
        });
    }
    for f in &prog.functions {
        if let Some(d) = ayize_sema::check_function(f) {
            out.push(LspDiag {
                line: 1,
                col: 1,
                severity: "error",
                code: d.code.to_string(),
                message: d.msg,
            });
        }
    }
    out
}

/// Sugestões de autocomplete: palavras-chave + nomes de funções do documento.
pub fn completions(src: &str) -> Vec<String> {
    let mut items: Vec<String> = [
        "fn", "let", "mut", "if", "else", "for", "in", "while", "loop", "break",
        "continue", "return", "match", "defer", "spawn", "select", "contract",
        "type", "import", "with", "true", "false", "tensor", "chan", "dyn",
        "list", "set", "dict",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    if let Ok(toks) = ayize_lexer::tokenize(src) {
        if let Ok(prog) = Parser::new(toks).parse_program() {
            for f in prog.functions {
                items.push(f.name);
            }
            for t in prog.types {
                items.push(t.name); // tipos também são completáveis
            }
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programa_limpo_sem_diagnosticos() {
        assert!(diagnostics("fn add(a, b) { return a + b } fn main() { return add(1, 2) }").is_empty());
    }

    #[test]
    fn erro_de_lexing_com_posicao() {
        let d = diagnostics("let x = #");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "LEX");
        assert_eq!((d[0].line, d[0].col), (1, 9));
    }

    #[test]
    fn erro_de_parsing_com_posicao() {
        // falta o corpo da função → erro de parsing posicionado
        let d = diagnostics("fn f()");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "PARSE");
        assert_eq!(d[0].line, 1);
    }

    #[test]
    fn erro_de_variavel_local_nao_usada() {
        // Estilo Go: uma ligação local não usada é um ERRO de compilação (E0431).
        let d = diagnostics("fn main() { let tmp = 1 return 0 }");
        assert!(d.iter().any(|x| x.code == "E0431" && x.severity == "error"));
    }

    #[test]
    fn erro_de_nome_desconhecido() {
        let d = diagnostics("fn main() { return foo }");
        assert!(d.iter().any(|x| x.code == "E0425" && x.severity == "error"));
    }

    #[test]
    fn completions_tem_keywords_e_funcoes() {
        let items = completions("fn somar(a, b) { return a + b } fn main() { return 0 }");
        assert!(items.contains(&"fn".to_string()));
        assert!(items.contains(&"return".to_string()));
        assert!(items.contains(&"somar".to_string())); // nome de função do documento
    }
}
