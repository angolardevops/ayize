//! YAML (`yaml.parse`, e `to_string` do que for lido).
#![no_main]
use ayize_stdlib::yaml;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    if let Ok(v) = yaml::parse(src) {
        let _ = yaml::to_string(&v);
    }
});
