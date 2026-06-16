//! Lexer da Ayeze — transforma código-fonte `.az` numa sequência de `(Token, Span)`.
//!
//! Código de referência completo da Parte 4 do Ayeze Tutor.

mod token;
mod interp;

pub use token::Token;
pub use interp::{StrPart, split_interpolation};

use logos::Logos;

/// Intervalo de bytes `start..end` de um token no fonte.
pub type Span = std::ops::Range<usize>;

/// Erro de lexing: um caractere/sequência não reconhecido, com a sua posição.
#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub span: Span,
    pub text: String,
}

/// Transforma o código-fonte numa lista de `(token, span)`.
///
/// Pára no primeiro caractere não reconhecido e devolve `Err`.
pub fn tokenize(src: &str) -> Result<Vec<(Token, Span)>, LexError> {
    let mut lex = Token::lexer(src);
    let mut out = Vec::new();
    // No logos 0.14 cada item é `Result<Token, ()>`: Ok = reconhecido, Err = lixo.
    while let Some(result) = lex.next() {
        match result {
            Ok(tok) => out.push((tok, lex.span())),
            Err(()) => {
                return Err(LexError {
                    span: lex.span(),
                    text: lex.slice().to_string(),
                })
            }
        }
    }
    Ok(out)
}

/// Converte um offset de byte em `(linha, coluna)` 1-based — para mensagens humanas.
pub fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for (i, ch) in src.char_indices() {
        if i >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Token::*;

    fn toks(src: &str) -> Vec<Token> {
        tokenize(src).unwrap().into_iter().map(|(t, _)| t).collect()
    }

    #[test]
    fn lexa_uma_atribuicao() {
        assert_eq!(
            toks("let x = 5 @ y"),
            vec![Let, Ident("x".into()), Eq, Int(5), At, Ident("y".into())]
        );
    }

    #[test]
    fn doc_comment_e_token_mas_comentario_normal_e_descartado() {
        // `///` vira DocComment (conteúdo sem o `///`, trimado); `//` é descartado.
        assert_eq!(
            toks("/// soma dois\n// nota interna\nfn"),
            vec![DocComment("soma dois".into()), Fn]
        );
    }

    #[test]
    fn maximal_munch_dos_operadores() {
        assert_eq!(
            toks("a -> b <- c ..= d |> e"),
            vec![
                Ident("a".into()), Arrow, Ident("b".into()), ChanOp,
                Ident("c".into()), DotDotEq, Ident("d".into()), PipeOp, Ident("e".into()),
            ]
        );
    }

    #[test]
    fn potencia_vs_estrela() {
        assert_eq!(toks("2 ** 3"), vec![Int(2), Power, Int(3)]);
        assert_eq!(toks("2 * 3"), vec![Int(2), Star, Int(3)]);
    }

    #[test]
    #[allow(clippy::approx_constant)] // 3.14 é apenas um literal de teste, não π
    fn distingue_float_de_int() {
        let t = toks("3.14 e 42");
        assert_eq!(t[0], Float(3.14));
        assert_eq!(t[1], Ident("e".into()));
        assert_eq!(t[2], Int(42));
    }

    #[test]
    fn keywords_antes_de_ident() {
        // "fn" é a keyword Fn, não Ident("fn"); "fnx" é um Ident.
        assert_eq!(toks("fn fnx"), vec![Fn, Ident("fnx".into())]);
    }

    #[test]
    fn ignora_espacos_e_comentarios() {
        assert_eq!(toks("  let // isto é ignorado\n x"), vec![Let, Ident("x".into())]);
    }

    #[test]
    fn erro_aponta_a_posicao() {
        // o caractere `#` não pertence ao léxico da Ayeze.
        let err = tokenize("let x = #").unwrap_err();
        assert_eq!(err.text, "#");
        let (l, c) = line_col("let x = #", err.span.start);
        assert_eq!((l, c), (1, 9));
    }

    #[test]
    fn span_correcto() {
        let v = tokenize("let x").unwrap();
        assert_eq!(v[0].1, 0..3); // "let"
        assert_eq!(v[1].1, 4..5); // "x"
    }
}
