//! GGUF (cabeçalho + leitura/dequant de cada tensor, incl. quants e K-quants).
#![no_main]
use ayize_stdlib::gguf;
use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

fuzz_target!(|data: &[u8]| {
    let mut c = Cursor::new(data);
    if let Ok(h) = gguf::read_header(&mut c) {
        for t in h.tensors.iter().take(64) {
            let _ = gguf::read_tensor_f32(&mut c, &h, &t.name);
        }
    }
});
