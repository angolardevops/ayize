//! `crypto.password_verify` com um resumo de fora. Propriedade extra: o que passa dos limites é recusado antes
//! de gastar a memória, por isso nenhum input demora.
//!
//! Os custos altos mas permitidos cortam-se aqui: 256 MiB por input não deixavam correr nada.
#![no_main]
use ayize_stdlib::password::{verify, MAX_MEMORY_KIB, MAX_PASSES};
use libfuzzer_sys::fuzz_target;

/// O maior número que aparece a seguir a `name=`.
fn asked(stored: &str, name: &str) -> u64 {
    let digits = |s: &str| s.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0);
    stored.split(name).skip(1).map(digits).max().unwrap_or(0)
}

fuzz_target!(|data: &[u8]| {
    let Ok(stored) = std::str::from_utf8(data) else { return };
    let (memory, passes) = (asked(stored, "m="), asked(stored, "t="));
    if memory > u64::from(MAX_MEMORY_KIB) || passes > u64::from(MAX_PASSES) {
        assert!(verify("password", stored).is_err());
    } else if memory <= 1024 {
        let _ = verify("password", stored);
    }
});
