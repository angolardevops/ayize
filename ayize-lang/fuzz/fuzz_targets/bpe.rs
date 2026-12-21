//! BPE byte-level HuggingFace (`tokenizer.json`) + encode/decode com o vocabulário lido.
#![no_main]
use ayize_stdlib::bpe::Bpe;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    if let Ok(t) = Bpe::from_json(src) {
        if let Ok(ids) = t.encode("Olá, mundo! 123 <|endoftext|>") {
            let _ = t.decode(&ids);
        }
        let _ = t.encode_ordinary("abc def");
        let _ = t.decode(&[0, 1, u32::MAX]);
    }
});
