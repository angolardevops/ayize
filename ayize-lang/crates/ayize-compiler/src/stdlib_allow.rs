//! *Allow-list* de funções de módulo VALOR-PURO chamáveis no backend nativo (AEP-0022 Fase 1).
//!
//! Uma chamada `module.func(args)` só baixa para a ponte da stdlib (`Inst::StdCall`) se o par
//! `(module, func)` estiver NESTA lista — i.e. se for comprovadamente valor-puro: recebe e devolve
//! APENAS tipos de valor (Int/Float/Bool/Str/Nil/List/Map/Set/Result), sem `Object` (handles
//! opacos = Fase 2), sem closures/callbacks (Fase 3), sem efeitos de SO (Fase 4). Uma chamada FORA
//! da lista continua `Ty::Unsupported` (fallback no JIT / erro limpo no AOT) — NUNCA um resultado
//! errado. A lista foi verificada função-a-função contra `ayize-interp/src/modules.rs`.
//!
//! Cada entrada foi confirmada a NÃO devolver `Value::Object` nem a receber um callback:
//!   - `math`   — todas escalares (sqrt/pow/sin/… → Float/Int/Bool);
//!   - `stats`  — agregados numéricos sobre listas (mean/median/var/… → Float / Result);
//!   - `json`   — parse → Ok(map/list de valores); to_string/jq/repair → Str;
//!   - `toml`/`yaml` — parse → Ok(map/list); to_string → Str;
//!   - `csv`    — parse → Ok(list de listas); write → Str;
//!   - `encoding` — base64/hex/url (byte-list/str ↔ str / Ok(byte-list));
//!   - `hash`   — sha/hmac (byte-list → hex Str / byte-list);
//!   - `crypto` — rand_bytes/token_hex/… (count → byte-list / Str);
//!   - `text`   — nfc/levenshtein/wrap/… (str → str / int / list);
//!   - `uuid`   — v4/v7/nil/parse/is_valid/version (str/int/bool).
//!
//! `complex`/`sci`/`linalg`/`nn`/`time`/`regex`/`random` NÃO entram: devolvem `Object` (Complex/
//! Matrix/Tensor/Regex/Rng/…) ou recebem callbacks — são Fase 2/3.

/// `true` se `module.func` é uma função de módulo VALOR-PURO chamável no nativo (Fase 1).
pub fn is_value_pure_fn(module: &str, func: &str) -> bool {
    let allowed: &[&str] = match module {
        "math" => &[
            "sqrt", "exp", "ln", "log10", "log2", "log", "sin", "cos", "tan", "asin", "acos",
            "atan", "atan2", "sinh", "cosh", "tanh", "floor", "ceil", "round", "abs", "pow",
            "min", "max", "hypot", "cbrt", "signum", "clamp", "gcd", "lcm", "is_nan", "is_inf",
            "is_finite",
        ],
        "stats" => &[
            "sum", "mean", "median", "min", "max", "var", "std", "quantile", "corr", "mode",
            "normal_pdf", "normal_cdf",
        ],
        "json" => &["parse", "to_string", "jq", "repair"],
        "toml" => &["parse", "to_string"],
        "yaml" => &["parse", "to_string"],
        "csv" => &["parse", "parse_with_header", "write"],
        "encoding" => &[
            "base64_encode", "base64_decode", "hex_encode", "hex_decode", "url_encode",
            "url_decode",
        ],
        "hash" => &[
            "sha256_hex", "sha256", "sha512_hex", "sha512", "hmac_sha256_hex", "hmac_sha256",
        ],
        "crypto" => &["rand_bytes", "rand_u64", "rand_below", "token_hex"],
        "text" => &["nfc", "nfd", "nfkc", "nfkd", "levenshtein", "similarity", "wrap"],
        "uuid" => &["v4", "v7", "nil", "parse", "is_valid", "version"],
        _ => return false,
    };
    allowed.contains(&func)
}
