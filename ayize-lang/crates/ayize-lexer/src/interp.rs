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
    split_interpolation_spanned(raw).into_iter().map(|(p, _)| p).collect()
}

/// Como [`split_interpolation`], mas cada pedaço vem com o OFFSET (bytes) do seu início
/// dentro de `raw`. Para um `Expr`, é o byte logo a seguir ao `${` — o parser soma-o ao
/// início do `Token::Str` para dar às sub-expressões spans ABSOLUTOS na fonte. Sem isto,
/// um nome dentro de `"${...}"` tinha um span relativo ao trecho, e o diagnóstico (ex.:
/// E0425) apontava à linha 1, coluna 0 do ficheiro.
pub fn split_interpolation_spanned(raw: &str) -> Vec<(StrPart, usize)> {
    // Remove as aspas exteriores, se existirem (e lembra-se de quantos bytes saltou).
    let (inner, base) = match raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(s) => (s, 1),
        None => (raw, 0),
    };

    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut buf_start = base;
    let mut chars = inner.char_indices().peekable();

    while let Some((i, c)) = chars.next() {
        if c == '$' && chars.peek().map(|&(_, n)| n) == Some('{') {
            chars.next(); // consome '{'
            if !buf.is_empty() {
                parts.push((StrPart::Text(std::mem::take(&mut buf)), buf_start));
            }
            // A expressão começa logo a seguir ao `${` (2 bytes ASCII).
            let expr_start = base + i + 2;
            // Lê até à `}` correspondente, contando chavetas aninhadas.
            let mut expr = String::new();
            let mut depth = 1usize;
            for (_, c) in chars.by_ref() {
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
            parts.push((StrPart::Expr(expr), expr_start));
            buf_start = chars.peek().map(|&(k, _)| base + k).unwrap_or(base + inner.len());
        } else {
            if buf.is_empty() {
                buf_start = base + i;
            }
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        parts.push((StrPart::Text(buf), buf_start));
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

    #[test]
    fn spanned_da_o_offset_em_bytes_de_cada_pedaco() {
        // `raw` com aspas: o `${` de `nome` está no byte 6 ("\"olá " = 1 + 4 + 1, `á` tem
        // 2 bytes), logo a expressão começa no byte 8. Offsets em BYTES, não em chars.
        let raw = "\"olá ${nome}!\"";
        let parts = split_interpolation_spanned(raw);
        assert_eq!(
            parts,
            vec![
                (StrPart::Text("olá ".into()), 1),
                (StrPart::Expr("nome".into()), 8),
                (StrPart::Text("!".into()), 13),
            ]
        );
        // o offset do Expr aponta mesmo ao texto da expressão.
        assert_eq!(&raw[8..12], "nome");
    }

    #[test]
    fn spanned_com_duas_interpolacoes_e_aninhada() {
        let raw = "\"${a} e ${f(\"${b}\")}\"";
        let parts = split_interpolation_spanned(raw);
        let exprs: Vec<_> = parts.iter().filter(|(p, _)| matches!(p, StrPart::Expr(_))).collect();
        assert_eq!(exprs.len(), 2);
        assert_eq!(&raw[exprs[0].1..exprs[0].1 + 1], "a");
        assert_eq!(&raw[exprs[1].1..exprs[1].1 + 1], "f");
        // o wrapper antigo devolve os mesmos pedaços, sem offsets.
        let plain: Vec<_> = parts.into_iter().map(|(p, _)| p).collect();
        assert_eq!(split_interpolation(raw), plain);
    }
}
