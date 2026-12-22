//! Lexer + parser de código `.az` (o que o `ayize run` lê de um ficheiro do utilizador).
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    let _ = ayize_lexer::tokenize_with_comments(src);
    let Ok(toks) = ayize_lexer::tokenize(src) else { return };
    if let Err(e) = ayize_parser::Parser::new(toks).with_src(src).parse_script() {
        // O caminho de erro também formata contexto a partir do span — tem de ser seguro.
        let _ = ayize_lexer::fmt_source_context(src, e.span.start, e.span.end, "<fuzz>");
        let _ = ayize_lexer::improve_parse_msg(&e.msg);
    }
});
