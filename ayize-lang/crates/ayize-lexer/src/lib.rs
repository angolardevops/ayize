//! Lexer da Ayize — transforma código-fonte `.az` numa sequência de `(Token, Span)`.
//!
//! Código de referência completo da Parte 4 do Ayize Tutor.

mod token;
mod interp;

pub use token::{FloatLit, Token};
pub use interp::{StrPart, split_interpolation, split_interpolation_spanned};

use logos::Logos;

/// Intervalo de bytes `start..end` de um token no fonte.
pub type Span = std::ops::Range<usize>;

/// Erro de lexing: um caractere/sequência não reconhecido, com a sua posição.
#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub span: Span,
    pub text: String,
}

impl LexError {
    /// A mensagem para o utilizador.
    pub fn message(&self) -> String {
        let text = &self.text;
        if text.starts_with(|c: char| c.is_ascii_digit()) {
            let (base, digits) = match text.get(..2) {
                Some("0x") => (16, &text[2..]),
                Some("0o") => (8, &text[2..]),
                Some("0b") => (2, &text[2..]),
                _ => (10, text.as_str()),
            };
            let valid = |c: char| c == '_' || c.is_digit(base);
            return if digits.chars().all(valid) && digits.contains(|c: char| c != '_') {
                format!("the number {text} is too big: the largest integer is 18446744073709551615 (`u64`)")
            } else {
                format!("`{text}` is not a valid number in base {base}")
            };
        }
        if text.starts_with('\'') {
            return "a character literal is one character between single quotes (`'a'`); a string takes double quotes".into();
        }
        format!("unexpected character {text:?}")
    }
}

/// Transforma o código-fonte numa lista de `(token, span)`.
///
/// Pára no primeiro caractere não reconhecido e devolve `Err`. Os comentários normais
/// (`//`, `/* */`) são **trivia**: filtrados aqui, para que o parser e restantes
/// consumidores não os vejam (comportamento inalterado). Quem precisa deles (o
/// formatter) usa [`tokenize_with_comments`].
pub fn tokenize(src: &str) -> Result<Vec<(Token, Span)>, LexError> {
    let mut lex = Token::lexer(src);
    let mut out = Vec::new();
    // No logos 0.14 cada item é `Result<Token, ()>`: Ok = reconhecido, Err = lixo.
    while let Some(result) = lex.next() {
        match result {
            Ok(Token::LineComment(_)) | Ok(Token::BlockComment(_)) => {} // trivia: descartado
            Ok(tok) => out.push((tok, lex.span())),
            Err(()) => {
                if let Some(big) = Token::big(lex.slice()) {
                    out.push((big, lex.span()));
                    continue;
                }
                return Err(LexError {
                    span: lex.span(),
                    text: lex.slice().to_string(),
                })
            }
        }
    }
    Ok(out)
}

/// Como [`tokenize`], mas devolve TAMBÉM os comentários (trivia) com o seu `Span` e o
/// texto **canónico** (`// ...` ou `/* ... */`, sem espaços supérfluos). É a fundação
/// do formatter lossless: nenhum comentário se perde na reimpressão.
#[allow(clippy::type_complexity)]
pub fn tokenize_with_comments(
    src: &str,
) -> Result<(Vec<(Token, Span)>, Vec<(Span, String)>), LexError> {
    let mut lex = Token::lexer(src);
    let mut toks = Vec::new();
    let mut comments = Vec::new();
    while let Some(result) = lex.next() {
        match result {
            Ok(Token::LineComment(s)) => comments.push((lex.span(), canonical_line_comment(&s))),
            Ok(Token::BlockComment(s)) => comments.push((lex.span(), canonical_block_comment(&s))),
            Ok(tok) => toks.push((tok, lex.span())),
            Err(()) => {
                if let Some(big) = Token::big(lex.slice()) {
                    toks.push((big, lex.span()));
                    continue;
                }
                return Err(LexError {
                    span: lex.span(),
                    text: lex.slice().to_string(),
                })
            }
        }
    }
    Ok((toks, comments))
}

/// Forma canónica de um comentário de linha: `// {conteúdo trimado}` (ou `//` se vazio).
fn canonical_line_comment(raw: &str) -> String {
    let body = raw.trim_start_matches('/').trim();
    if body.is_empty() {
        "//".to_string()
    } else {
        format!("// {body}")
    }
}

/// Forma canónica de um comentário de bloco: `/* {conteúdo trimado} */`. O conteúdo
/// interior é preservado tal-e-qual (pode ter várias linhas), só sem espaços nas pontas.
fn canonical_block_comment(raw: &str) -> String {
    let inner = raw
        .strip_prefix("/*")
        .and_then(|s| s.strip_suffix("*/"))
        .unwrap_or(raw)
        .trim();
    format!("/* {inner} */")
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

/// Formata um erro com contexto de código-fonte ao estilo Python:
///
/// ```text
///   File "src/op.az", line 7
///     let comp 3 <= x && x < 100
///              ^
/// ```
///
/// `file` é o caminho do ficheiro (para exibição). `span_start`/`span_end` são
/// offsets de byte no `src`. Se `span_end == span_start`, usa pelo menos `^`.
pub fn fmt_source_context(src: &str, span_start: usize, span_end: usize, file: &str) -> String {
    let (line_num, col) = line_col(src, span_start);
    let line_text = src.lines().nth(line_num.saturating_sub(1)).unwrap_or("");
    let chars: Vec<char> = line_text.chars().collect();
    let col0 = col.saturating_sub(1).min(chars.len());
    // Mostra só uma JANELA da linha à volta da coluna. Antes ecoava a linha inteira por
    // diagnóstico: um ficheiro com uma linha de 50k caracteres e milhares de erros
    // escreveu 57 GB no stderr (auditoria 2026-12).
    let from = col0.saturating_sub(CONTEXT_WINDOW / 2);
    let to = (from + CONTEXT_WINDOW).min(chars.len());
    let head = if from > 0 { "…" } else { "" };
    let tail = if to < chars.len() { "…" } else { "" };
    let shown: String = chars[from..to].iter().collect();
    let mark_len = span_end
        .saturating_sub(span_start)
        .max(1)
        .min(to.saturating_sub(col0).max(1));
    let indent = " ".repeat(col0 - from + head.chars().count());
    let carets = "^".repeat(mark_len);
    format!("  File \"{file}\", line {line_num}\n    {head}{shown}{tail}\n    {indent}{carets}")
}

/// Largura máxima (em caracteres) do excerto de linha num diagnóstico.
pub const CONTEXT_WINDOW: usize = 120;

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn contexto_de_linha_enorme_e_limitado() {
        let src = format!("{}@{}", "a".repeat(50_000), "b".repeat(50_000));
        let out = fmt_source_context(&src, 50_000, 50_001, "x.az");
        assert!(out.len() < 600, "{} bytes", out.len());
        let lines: Vec<&str> = out.lines().collect();
        // o `^` fica por baixo do `@`
        let at = lines[1].chars().position(|c| c == '@').unwrap();
        let caret = lines[2].chars().position(|c| c == '^').unwrap();
        assert_eq!(at, caret);
    }

    #[test]
    fn mensagem_com_parenteses_fica_intacta() {
        // regressão (auditoria 2026-12): o fallback apagava TODOS os `)`.
        assert_eq!(strip_token_debug("limit (i64::MIN) reached (see docs)"), "limit (i64::MIN) reached (see docs)");
        assert_eq!(strip_token_debug("found Some(Token::Ident)"), "found Ident");
        assert_eq!(strip_token_debug("found Some(Int(5)) here (x)"), "found Int(5) here (x)");
        assert_eq!(improve_parse_msg_en("a value (got x)"), "a value (got x)");
    }

    #[test]
    fn contexto_curto_fica_igual() {
        let out = fmt_source_context("let x = 1 +\n", 10, 11, "f.az");
        assert_eq!(out, "  File \"f.az\", line 1\n    let x = 1 +\n              ^");
    }
}

/// Tira o ruído do `Debug` de um token de uma mensagem do parser: `Some(Token::Ident)` → `Ident`.
/// Só remove o invólucro `Some(…)` e o SEU `)`. Antes apagava todos os `)` da mensagem, o que
/// corrompia qualquer texto com parênteses (`… (i64::MIN)` aparecia como `… (i64::MIN`).
fn strip_token_debug(raw: &str) -> String {
    let s = raw.replace("Token::", "");
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(i) = rest.find("Some(") {
        out.push_str(&rest[..i]);
        let inner = &rest[i + "Some(".len()..];
        // fecha no `)` que equilibra este `Some(` (o token pode ter parênteses: `Int(5)`).
        let mut depth = 1usize;
        let mut end = None;
        for (j, c) in inner.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
        }
        match end {
            Some(j) => {
                out.push_str(&inner[..j]);
                rest = &inner[j + 1..];
            }
            None => {
                out.push_str(inner);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Converte mensagens técnicas do parser em frases humanas.
/// A língua é determinada pela variável de ambiente `AYIZE_LANG` (pt | en).
/// Por omissão: inglês (pesquisável globalmente; pt disponível como opt-in).
pub fn improve_parse_msg(raw: &str) -> String {
    let use_pt = std::env::var("AYIZE_LANG").map(|v| v == "pt").unwrap_or(false);
    if use_pt {
        improve_parse_msg_pt(raw)
    } else {
        improve_parse_msg_en(raw)
    }
}

fn improve_parse_msg_en(raw: &str) -> String {
    if raw == "expected Fn" {
        return "unexpected top-level statement — in script mode write statements directly;\
                \n  for an explicit function: `fn name(...) { ... }`".into();
    }
    if raw == "expected Eq" || raw.starts_with("expected Eq") {
        return "missing `=` — in a `let name = value` declaration or `name = value` assignment".into();
    }
    if raw.starts_with("expected an expression") {
        if let Some(found) = raw.split(", found ").nth(1) {
            let tok = strip_token_debug(found)
                .replace("RBrace", "`}`").replace("RParen", "`)`")
                .replace("Comma", "`,`").replace("Colon", "`:`");
            return format!("unexpected token {tok} — missing a value or expression before this symbol");
        }
        return "expected an expression (value, variable or operation) here".into();
    }
    if raw.starts_with("expected LBrace") { return "missing `{` to open a block".into(); }
    if raw.starts_with("expected RBrace") {
        return "missing `}` to close the block — check that every `{` has a matching `}`".into();
    }
    if raw.starts_with("expected LParen") {
        return "missing `(` — in a call `fn(args)` or declaration `fn name(`.".into();
    }
    if raw.starts_with("expected RParen") {
        return "missing `)` — close the argument list or declaration".into();
    }
    if raw.starts_with("expected ") {
        let what = raw.trim_start_matches("expected ").split(',').next().unwrap_or(raw);
        return format!("expected `{what}` here");
    }
    strip_token_debug(raw)
}

fn improve_parse_msg_pt(raw: &str) -> String {
    if raw == "expected Fn" {
        return "statement de topo inesperado — em modo script escreve directamente;\
                \n  para função explícita: `fn nome(...) { ... }`".into();
    }
    if raw == "expected Eq" || raw.starts_with("expected Eq") {
        return "falta `=` — numa declaração `let nome = valor` ou atribuição `nome = valor`".into();
    }
    if raw.starts_with("expected an expression") {
        if let Some(found) = raw.split(", found ").nth(1) {
            let tok = strip_token_debug(found)
                .replace("RBrace", "`}`").replace("RParen", "`)`")
                .replace("Comma", "`,`").replace("Colon", "`:`");
            return format!("token inesperado {tok} — falta um valor ou expressão antes deste símbolo");
        }
        return "esperava uma expressão (valor, variável ou operação) aqui".into();
    }
    if raw.starts_with("expected LBrace") { return "falta `{` para abrir um bloco".into(); }
    if raw.starts_with("expected RBrace") {
        return "falta `}` para fechar o bloco — verifica se todos os `{` têm o `}` correspondente".into();
    }
    if raw.starts_with("expected LParen") {
        return "falta `(` — numa chamada `funcao(args)` ou parâmetros `fn nome(`.".into();
    }
    if raw.starts_with("expected RParen") {
        return "falta `)` — fecha os argumentos da chamada ou da declaração".into();
    }
    if raw.starts_with("expected ") {
        let what = raw.trim_start_matches("expected ").split(',').next().unwrap_or(raw);
        return format!("esperava `{what}` aqui");
    }
    strip_token_debug(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_com_notacao_cientifica() {
        // `lr: 2e-4` é o idioma normal de ML — a doc usava-o e não parseava.
        let toks = tokenize("2e-4 1.5E+10 3e8 2.5e-3").unwrap();
        let floats: Vec<f64> = toks.iter().filter_map(|(t, _)| match t {
            Token::Float(f) => Some(f.value),
            _ => None,
        }).collect();
        assert_eq!(floats, vec![2e-4, 1.5E+10, 3e8, 2.5e-3]);
        // e um int simples continua int (o `e` não engole `7`)
        let toks = tokenize("7 e").unwrap();
        assert!(matches!(toks[0].0, Token::Int(7)));
    }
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
        assert!(matches!(&t[0], Float(f) if f.value == 3.14 && &*f.text == "3.14"));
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
        // o caractere `#` não pertence ao léxico da Ayize.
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
