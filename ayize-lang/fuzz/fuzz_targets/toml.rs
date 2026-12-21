//! TOML (`toml.parse`, e `to_string` do que for lido).
#![no_main]
use ayize_stdlib::toml;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    if let Ok(v) = toml::parse(src) {
        let _ = toml::to_string(&v);
    }
});
