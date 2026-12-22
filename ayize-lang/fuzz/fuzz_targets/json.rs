//! JSON (`json.parse` + `json.repair` de saída de LLM). Propriedade extra: o que se
//! consegue ler, re-serializa-se e volta a ler-se igual (round-trip).
#![no_main]
use ayize_stdlib::json;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    if let Ok(v) = json::parse(src) {
        let out = json::to_string(&v);
        let back = json::parse(&out).expect("to_string produziu JSON ilegível");
        assert_eq!(json::to_string(&back), out, "round-trip JSON não é estável");
        let _ = json::jq(&v, 2);
    }
    if let Ok(fixed) = json::repair(src) {
        let _ = json::parse(&fixed);
    }
});
