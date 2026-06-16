//! Pós-processamento da interpolação de strings `"... ${expr} ..."`.
//!
//! A interpolação pode ser recursiva (`"${ f("${x}") }"`), o que está além das
//! expressões regulares. Por isso o lexer captura a string inteira como um único
//! `Token::Str`, e este módulo parte-a em fragmentos de texto + expressões.

/// Um pedaço de uma string interpolada.
#[derive(Debug, Clone, PartialEq)]
pub enum StrPart {
    /// Texto literal.
    Text(String),
    /// Código dentro de `${...}` — re-lexado/parseado mais tarde (Parte 5).
    Expr(String),
}

/// Parte `"olá ${nome}!"` em `[Text("olá "), Expr("nome"), Text("!")]`.
///
/// `raw` inclui as aspas exteriores (tal como sai do `Token::Str`).
pub fn split_interpolation(raw: &str) -> Vec<StrPart> {
    // Remove as aspas exteriores, se existirem.
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);

    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut chars = inner.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '$' && chars.peek() == Some(&'{') {
            chars.next(); // consome '{'
            if !buf.is_empty() {
                parts.push(StrPart::Text(std::mem::take(&mut buf)));
            }
            // Lê até à `}` correspondente, contando chavetas aninhadas.
            let mut expr = String::new();
            let mut depth = 1usize;
            for c in chars.by_ref() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                expr.push(c);
            }
            parts.push(StrPart::Expr(expr));
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        parts.push(StrPart::Text(buf));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_simples() {
        assert_eq!(split_interpolation("\"olá\""), vec![StrPart::Text("olá".into())]);
    }

    #[test]
    fn uma_interpolacao() {
        assert_eq!(
            split_interpolation("\"olá ${nome}!\""),
            vec![
                StrPart::Text("olá ".into()),
                StrPart::Expr("nome".into()),
                StrPart::Text("!".into()),
            ]
        );
    }

    #[test]
    fn interpolacao_aninhada() {
        // O ${x} interior fica DENTRO da Expr exterior (recursão tratada depois).
        assert_eq!(
            split_interpolation("\"a${ f(\"${x}\") }b\""),
            vec![
                StrPart::Text("a".into()),
                StrPart::Expr(" f(\"${x}\") ".into()),
                StrPart::Text("b".into()),
            ]
        );
    }
}
