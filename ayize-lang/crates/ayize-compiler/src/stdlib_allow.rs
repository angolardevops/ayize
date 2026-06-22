//! *Allow-list* de funções/métodos da stdlib chamáveis no backend nativo (AEP-0022).
//!
//! Uma chamada `module.func(args)` / `recv.method(args)` só baixa para a ponte da stdlib
//! (`Inst::StdCall`/`Inst::StdMethod`) se estiver NESTA lista — i.e. se for comprovadamente
//! marshalável na fronteira nativa: recebe e devolve APENAS tipos de VALOR (Int/Float/Bool/Str/
//! Nil/List/Map/Set/Result) e, desde a Fase 2, handles OPACOS (`Object`: Tensor/Var/Frame/Regex/
//! Rng/Complex/Matrix/…). NUNCA closures/callbacks (Fase 3) nem efeitos de SO (io/fs/net/http/sql
//! — Fase 4). Uma chamada FORA da lista continua `Ty::Unsupported` (fallback no JIT / erro limpo no
//! AOT) — NUNCA um resultado errado. A lista foi verificada função-a-função contra
//! `ayize-interp/src/modules.rs`.
//!
//! ## Fase 1 (valor-puro) — `is_value_pure_fn`
//! Funções que só lidam com tipos de valor (sem `Object`). Ver os comentários inline.
//!
//! ## Fase 2 (handles de objecto) — `is_object_fn` + `is_object_method`
//! Agora que os Objects marshalam (a ponte boxa um `Box<Value>` refcontado; ver `ayize-rt-std`),
//! adicionamos os módulos/métodos ML/dados/regex/random que lidam em valores+objectos SEM callbacks
//! nem efeitos. Cada entrada foi confirmada a (a) receber só valores+objectos (sem
//! `Value::Closure`/`Native` nos argumentos), (b) não fazer IO/efeitos de SO
//! (sem io/fs/net/http/sql/os/print), e (c) devolver só valores+objectos (incl. tuplos/listas/
//! results de objectos — a ponte marshala Objects DENTRO de colecções recursivamente).
//!
//! Deliberadamente FORA (fallback honesto): `tensor.matmul_parallel` (usa threads — efeito de
//! runtime, fronteira de concorrência = Fase 3+); `gpt`/`llama`/`nn`/`model`/`gguf`/`onnx`/
//! `safetensors`/`tokenizer`/`dataset` (construtores tomam caminhos de ficheiro / fazem IO, ou
//! tomam callbacks de treino — Fase 4/3); `parallel`/`retry` (callbacks — Fase 3); `optim`
//! (`Sgd`/`Adam` ligam-se a `Var`s por referência partilhada — ficam para uma fatia futura).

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
        "vec" => &["dot", "norm", "normalize", "cosine", "top_k"],
        "sample" => &[
            "argmax", "softmax", "top_k", "top_p", "multinomial", "repetition_penalty",
        ],
        _ => return false,
    };
    allowed.contains(&func)
}

/// `true` se `module.func` é uma função de MÓDULO que recebe um CALLBACK (uma closure) e o chama na
/// MESMA thread (síncrono) — AEP-0022 Fase 3. Baixa para a ponte (`StdCall`); o callback marshala
/// como um `Value::NativeClosure` (trampolim). Verificado contra `modules.rs`: `retry.run(attempts,
/// base_ms, f)` chama `f()` (aridade 0) por tentativa via `eval::call`, na thread do chamador. NÃO
/// incluímos `parallel.map`/`parallel.go` (correm o callback em threads-worker → o `to_send` recusa
/// um callback nativo, fallback honesto) nem os efeitosos `http.stream`/`http.dispatch` (Fase 4).
pub fn is_callback_fn(module: &str, func: &str) -> bool {
    matches!((module, func), ("retry", "run"))
}

/// `true` se `module.func` é uma função de módulo que lida em VALORES+OBJECTOS (handles opacos),
/// chamável no nativo via a ponte (Fase 2). Verificada a não tomar callbacks nem fazer IO. Os
/// construtores aqui devolvem (ou podem devolver) um `Object` — o lowering marca o resultado como
/// `Object` (ver `fn_returns_object`) para o despacho de métodos seguinte.
pub fn is_object_fn(module: &str, func: &str) -> bool {
    let allowed: &[&str] = match module {
        // tensores n-d (sem IO; `randn` usa PRNG interno — determinístico/sem efeito de SO).
        "linalg" => &[
            "matrix", "vector", "zeros", "ones", "full", "arange", "randn", "num_threads",
        ],
        // matrizes densas f64 (computação científica) — construtores puros.
        "sci" => &["matrix", "identity", "zeros", "from_rows"],
        // números complexos + DFT/FFT (devolvem Complex / listas de Complex).
        "complex" => &["new", "i", "dft", "idft", "fft", "ifft"],
        // expressões regulares (compilação a partir de um padrão string).
        "regex" => &["new"],
        // PRNG com estado (objecto mutável partilhado — aliasing via a célula refcontada).
        "random" => &["Rng"],
        _ => return false,
    };
    allowed.contains(&func)
}

/// `true` se o resultado de `module.func` (uma `is_object_fn`) é (sempre) um `Object` — para o
/// lowering marcar o `ValueId` como `Object` e despachar `.metodo()` seguinte por `StdMethod`.
/// Construtores falíveis (`sci.matrix` → `Result<Matrix>`) devolvem um `Result` (NÃO um Object
/// directo) → NÃO se marcam (o `.unwrap()`/`?` desempacota para um Object, marcado nesse ponto se
/// aplicável). `linalg.num_threads` devolve um Int. Conservador: só marca os que devolvem um Object
/// nu, garantindo que o receptor de um `StdMethod` é COMPROVADAMENTE um Object (sem regressão AOT).
pub fn fn_returns_object(module: &str, func: &str) -> bool {
    matches!(
        (module, func),
        // tensores: todos devolvem um Tensor nu (infalíveis no construtor).
        ("linalg", "matrix" | "vector" | "zeros" | "ones" | "full" | "arange" | "randn")
            // matrizes infalíveis (identity/zeros devolvem Matrix nu; matrix/from_rows → Result).
            | ("sci", "identity" | "zeros")
            // complex.new/i devolvem um Complex nu; dft/idft/fft/ifft devolvem listas.
            | ("complex", "new" | "i")
            // regex.new → Result<Regex>; random.Rng → Rng nu.
            | ("random", "Rng")
    )
}

/// `true` se `method` (sobre um receptor COMPROVADAMENTE `Object`) é despachável por `StdMethod`.
/// Como o lowering só emite `StdMethod` quando o receptor é estaticamente um `Object` (rastreado por
/// `DynKind::Object`), o despacho de runtime (`call_method`) é sempre correcto para QUALQUER método
/// do objecto; um método inexistente → E0542 (fallback/abort, igual ao interpretador). Por isso esta
/// lista é PERMISSIVA por design — qualquer nome de método é encaminhado. (Mantemo-la como função
/// para um futuro aperto, e para documentar a fronteira.) Métodos que recebem callbacks NÃO existem
/// nos tipos cobertos (Tensor/Matrix/Complex/Var/Regex/Rng) — verificado em `modules.rs`.
pub fn is_object_method(_method: &str) -> bool {
    true
}

/// `true` se `method` (sobre um `Object`) DEVOLVE um `Object` — para o lowering marcar o resultado
/// como `Object` e permitir encadear (`a.reshape([2,2]).matmul(b)`). Verificado contra os
/// `*_method` em `modules.rs`: estes nomes devolvem um Object NU (não um Result/valor). Os que
/// devolvem valores (`shape`/`sum`/`to_list`/`is_match`/`find`/…) ou Results (`inv`/`matmul` da
/// `Matrix`) NÃO se marcam — o resultado fica `Dynamic` simples (e um método sobre ele cairia em
/// fallback, como deve). Um falso-negativo só perde uma oportunidade de encadear (fallback honesto);
/// um falso-positivo marcaria um não-Object como Object → o `StdMethod` seguinte erraria em runtime
/// e cairia em fallback (JIT)/abortaria (AOT). Por isso a lista é CONSERVADORA (só Objects nus).
pub fn method_returns_object(method: &str) -> bool {
    matches!(
        method,
        // Tensor (linalg) → Tensor nu:
        "matmul" | "add" | "sub" | "mul" | "div" | "scale" | "exp" | "log" | "sqrt" | "abs"
            | "sin" | "cos" | "neg" | "pow" | "reshape" | "permute" | "slice" | "bmm"
            | "transpose" | "relu" | "softmax"
            // Complex → Complex nu: scale/conj/exp/ln/sqrt/add/sub/mul/div/pow (sobrepõem-se acima).
            | "conj"
            // Var (autograd) → Tensor nu: value/grad.
            | "value" | "grad"
    )
}

/// `true` se `method` é uma função de ordem superior de LISTA que recebe um callback (uma closure)
/// — AEP-0022 Fase 3. Estas baixam para a ponte (`StdMethod` → `eval::dispatch_builtin_method`), que
/// corre a lógica do interpretador (`map`/`filter`/… chamam o callback por elemento) com o callback
/// marshalado como um `Value::NativeClosure` (trampolim). Verificado contra `eval.rs::list_method`:
/// estes são exactamente os métodos de lista que chamam `call(f, …)`. Todos chamam o callback na
/// MESMA thread (síncronos) — seguro para o trampolim de refcount não-atómico. (`any`/`all` operam
/// sobre listas de bools sem callback, por isso NÃO entram aqui.)
pub fn is_list_hof(method: &str) -> bool {
    matches!(
        method,
        "map" | "filter" | "reduce" | "find" | "position" | "sort_by" | "flat_map"
    )
}
