//! SentencePiece `tokenizer.model` (protobuf) + encode/decode com o vocabulário lido.
#![no_main]
use ayize_stdlib::spm::SpmTokenizer;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(t) = SpmTokenizer::from_model(data) {
        let ids = t.encode("Olá, mundo! 123 \u{2581}x");
        let _ = t.decode(&ids);
        let _ = t.decode(&[-1, 0, 1, i32::MAX]);
    }
});
