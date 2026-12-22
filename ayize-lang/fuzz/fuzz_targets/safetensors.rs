//! safetensors (header JSON + offsets/dtypes/shapes dos tensores).
#![no_main]
use ayize_stdlib::safetensors;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(ts) = safetensors::load(data) {
        // Re-gravar o que se leu tem de dar um ficheiro que volta a ler-se.
        let out = safetensors::save(&ts);
        safetensors::load(&out).expect("save produziu safetensors ilegível");
    }
});
