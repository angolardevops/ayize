//! CSV (`parse`, `parse_with_header` e a variante tolerante). Propriedade extra: o que
//! `parse` lê, `write` escreve e `parse` volta a ler igual.
#![no_main]
use ayize_stdlib::csv;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    if let Ok(rows) = csv::parse(src) {
        let out = csv::write(&rows);
        if let Ok(back) = csv::parse(&out) {
            assert_eq!(back, rows, "round-trip CSV alterou as linhas");
        }
    }
    let _ = csv::parse_with_header(src);
    let _ = csv::parse_with_header_lenient(src);
});
