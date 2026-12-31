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
            "sha256_hex", "sha256", "sha512_hex", "sha512", "sha3_256_hex", "sha3_256", "sha3_512_hex",
            "sha3_512", "blake3_hex", "blake3", "hmac_sha256_hex", "hmac_sha256",
        ],
        "crypto" => &[
            "rand_bytes", "rand_u64", "rand_below", "token_hex", "password_hash", "password_verify",
        ],
        "text" => &["nfc", "nfd", "nfkc", "nfkd", "levenshtein", "similarity", "wrap"],
        "uuid" => &["v4", "v7", "nil", "parse", "is_valid", "version"],
        "vec" => &["dot", "norm", "normalize", "cosine", "top_k"],
        "sample" => &[
            "argmax", "softmax", "top_k", "top_p", "multinomial", "repetition_penalty",
        ],
        "bytes" => &["from"],
        "opt" => &["unwrap_or", "ok_or"],
        _ => return false,
    };
    allowed.contains(&func)
}

/// `true` se `module.func` é uma função de MÓDULO que recebe um CALLBACK (uma closure) e o chama na
/// MESMA thread (síncrono) — AEP-0022 Fase 3 + Fase 4. Baixa para a ponte (`StdCall`); o callback
/// marshala como um `Value::NativeClosure` (trampolim). Verificado contra `modules.rs`: `retry.run(
/// attempts, base_ms, f)` chama `f()` (aridade 0) por tentativa via `eval::call`, na thread do
/// chamador. Fase 4 (efeitosos, mas com callback SÍNCRONO na thread do chamador): `http.dispatch(
/// handler, req)` chama `handler(req)` (aridade 1) sincronamente; `http.stream(url, opts, cb)` corre
/// o callback na MESMA thread; `http.serve(addr, handler)` com um handler NATIVO também (não há onde
/// criar tarefas para código compilado: uma ligação de cada vez, sem keep-alive — no interpretador,
/// com um `fn` `.az`, cada ligação tem a sua tarefa; ver `ayize-interp/src/http_serve.rs`). NÃO incluímos
/// `parallel.map`/`parallel.go` (correm o callback em threads-worker → o `to_send` recusa um callback
/// nativo, fallback honesto).
pub fn is_callback_fn(module: &str, func: &str) -> bool {
    matches!(
        (module, func),
        ("retry", "run")
            | ("opt", "map")
            | ("http", "dispatch")
            | ("http", "stream")
            | ("http", "serve")
    )
}

/// `true` se `module.func` é uma função de DADOS-PARALELOS que corre o seu callback em
/// THREADS-WORKER (AEP-0022). Distinta de `is_callback_fn` (callbacks síncronos same-thread): aqui o
/// callback atravessa para outra thread. É SEGURO porque (a) o callback nativo é *snapshotável* —
/// `fn_ptr` (`Send`) + capturas DEEP-COPIADAS — e cada worker reconstrói o ambiente nativo
/// THREAD-LOCAL (refcount não-atómico nunca partilhado; ver `ayize-rt-std::native_dispatch`); (b) o
/// flag de erro do runtime é thread-local; (c) a stdlib chamada em workers é a MESMA que o
/// `parallel.map` do interpretador já corre em workers (mesma concorrência, sem regressão). Closures
/// NÃO-snapshotáveis (capturam um Object) correm SERIAL em `par_map` (correto, não aborta o AOT).
/// Só `parallel.map` (o `parallel.go` devolve um handle de tarefa → fica em fallback honesto).
pub fn is_native_parallel_fn(module: &str, func: &str) -> bool {
    matches!((module, func), ("parallel", "map"))
}

/// `true` se `module.func` é uma função EFEITOSA (io/fs/os/net/http/sql) chamável no nativo via a
/// ponte (AEP-0022 Fase 4). O binário nativo executa o MESMO efeito de SO que o interpretador, pois
/// ambos despacham pelo MESMO código Rust de `ayize-stdlib` (já ligado em `libayize_rt_std.a`); o
/// contrato AOT é "o MESMO efeito dado o MESMO ambiente". Cada entrada foi verificada em
/// `ayize-interp/src/modules.rs` a (a) receber só tipos de VALOR (Int/Float/Bool/Str/Nil/List/Map/
/// Result) — sem callbacks (os de callback estão em `is_callback_fn`) — e (b) devolver só tipos de
/// VALOR ou um `Result<Object>` (handle de conexão/socket — marshalado pela ponte de Objects da
/// Fase 2). Funções que devolvem (ou cujos métodos devolvem) um `Tuple` ficam de FORA enquanto o
/// `AyValue` não tiver tag de Tuple (ver a nota em baixo) → fallback honesto.
///
/// FORA por design (fallback honesto):
///   * métodos de socket que devolvem TUPLOS — `TcpListener.accept` → `(stream, peer)` e
///     `UdpSocket.recv` → `(bytes, from)`: o `AyValue` ainda não tem tag de Tuple, por isso a ponte
///     acende E0598 e cai em fallback (JIT) / aborta limpo (AOT). As FUNÇÕES de construção
///     (`net.dial`/`listen`/`udp_bind`) e os métodos sem-tuplo (`send`/`recv`-de-stream/`close`/…)
///     marshalam normalmente.
///   * nada de `os.exit` fica de fora — termina o processo (sem retorno), o que é idêntico nos dois.
pub fn is_effect_fn(module: &str, func: &str) -> bool {
    let allowed: &[&str] = match module {
        // ── io: leitura/escrita de ficheiros + stdin (valores → valores) ──────────
        "io" => &[
            "read_to_string",
            "write",
            "read_lines",
            "read_bytes",
            "write_bytes",
            "append",
            "read_line",
        ],
        "bytes" => &["read"],
        // ── ffi: `open` carrega uma biblioteca (AEP-0037); a autorização é verificada em runtime ──
        "ffi" => &["open"],
        // ── fs: metadados/listagem/manipulação do sistema de ficheiros ────────────
        "fs" => &[
            "exists",
            "is_dir",
            "is_file",
            "size",
            "read_dir",
            "create_dir_all",
            "remove_file",
            "remove_dir_all",
            "walk",
        ],
        // ── os: ambiente/argumentos/subprocessos ──────────────────────────────────
        // `exec` devolve um Map {code, stdout, stderr, ok}; `vars` um Map; `args`/`read` uma List;
        // `exit` não devolve (termina o processo); `env` um ?Str; `set_env`/`cwd` valores.
        "os" => &[
            "env", "set_env", "vars", "args", "cwd", "exec", "exit",
        ],
        // ── net: construtores de socket → `Result<Object>` (TcpStream/TcpListener/UdpSocket) ──
        // Os métodos sobre o Object despacham por `ayize_rt_method` (`call_method`) — EXCEPTO os
        // que devolvem tuplos (`accept`/`recv`-de-UDP/-listener), que ficam em fallback.
        "net" => &["dial", "listen", "udp_bind"],
        // ── http: cliente seguro (valores → Map {status, body, ok}) ───────────────
        // get/post/request/put/delete não tomam callback; stream/dispatch/serve estão em
        // `is_callback_fn` (callback síncrono na thread do chamador).
        "http" => &["get", "post", "request", "put", "delete"],
        // ── sql: SQLite (auto-contido, sem servidor) + Postgres/MySQL (Result<Object>) ───────
        // sqlite → Result<SqliteDb>; sqlite_exec/sqlite_exec_many → Result<Int>; sqlite_query →
        // Result<list[map]>;
        // sqlite_vacuum → Result<nil>; postgres/mysql → Result<Conn>. Os métodos das conexões
        // (`db.query`/`conn.exec`/…) só despacham por `StdMethod` se o receptor for ESTATICAMENTE um
        // Object; como os construtores devolvem `Result<Object>` (não um Object nu), o `?`/`unwrap`
        // não rastreia o kind → o método cai em fallback honesto. O caminho NATIVO determinístico
        // para SQLite é o das free functions `sqlite_exec`/`sqlite_query` (path-based, sem conexão).
        "sql" => &[
            "sqlite",
            "sqlite_exec",
            // carga em massa: uma instrução × uma lista de linhas de parâmetros, numa reescrita.
            "sqlite_exec_many",
            "sqlite_query",
            "sqlite_vacuum",
            "postgres",
            "mysql",
        ],
        _ => return false,
    };
    allowed.contains(&func)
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
        // Frame/Column a partir de VALORES (sem IO): `data.from_cols(map)`/`from_rows(list)`/
        // `frame()`/`column(list)`. Os construtores por IO (`from_csv`/`read_parquet`) ficam de fora
        // (Fase 4 IO). Devolvem um Object nu (falha → erro de runtime, não Result). AEP-0023 f3.
        "data" => &["from_rows", "from_cols", "concat", "frame", "column"],
        // o `BytesBuilder` (AEP-0041): push/extend/len/build.
        "bytes" => &["builder"],
        // memória que o C pode escrever (AEP-0037).
        "ffi" => &["buffer"],
        // o router HTTP (AEP-0050): um objecto que guarda os handlers; encaminhar é o
        // `http.dispatch`/`http.serve`, que já são callbacks síncronos.
        "http" => &["router"],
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
            | ("bytes", "builder")
            // data: from_rows/from_cols/frame/column devolvem um Frame/Column nu (falha → erro de
            // runtime, não Result) → marca Object p/ encadear `.group_by(...)`/`.select(...)`. AEP-0023 f3.
            | ("data", "from_rows" | "from_cols" | "concat" | "frame" | "column")
            | ("http", "router")
    )
}

/// `true` se `module.func` é um construtor FALÍVEL que devolve `Result<Object>` — verificado contra
/// `modules.rs` (todos fazem `ok(obj(...))`). O lowering marca o resultado com `DynKind::ResultObject`;
/// o `?`/`unwrap` desempacota-o para um `Object` (marcado `DynKind::Object` nesse ponto), permitindo
/// que `let conn = ctor(...)?  conn.metodo(...)` despache `metodo` por `StdMethod` (a ponte →
/// `call_method`) em vez de cair em fallback. Conservador: só construtores cujo `Ok` é COMPROVADAMENTE
/// um Object — um método inexistente sobre o Object → E0542 (fallback/abort, igual ao interpretador),
/// nunca resultado errado. Desbloqueia `db.query(...)` sobre uma conexão SQL, `re.is_match(...)` sobre
/// `regex.new(p)?`, e (com `TAG_TUPLE`) `listener.accept()`/`socket.recv()`.
pub fn fn_returns_result_object(module: &str, func: &str) -> bool {
    matches!(
        (module, func),
        // conexões SQL: Db/PgConn/MyConn dentro de um Result.
        ("sql", "sqlite" | "postgres" | "mysql")
            // sockets: TcpStream/TcpListener/UdpSocket dentro de um Result.
            | ("net", "dial" | "listen" | "udp_bind")
            // uma biblioteca nativa: Result<FfiLib>.
            | ("ffi", "open")
            // regex compilado: Result<Regex>.
            | ("regex", "new")
            // matrizes densas falíveis: Result<Matrix>.
            | ("sci", "matrix" | "from_rows")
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

/// `true` se `method` é um método de STRING puro (sem efeitos) despachável no backend compilado pela
/// ponte `StdMethod` → `eval::dispatch_builtin_method` (a MESMA lógica do interpretador, AEP-0019
/// Fase 1). Allowlist explícita (≠ `is_object_method`): um nome fora desta lista cai em fallback
/// honesto, em vez de marshalar para um método que o `dispatch_builtin_method` de string não conhece.
/// Espelha os métodos de string do interpretador (`crates/ayize-interp/src/eval.rs`).
pub fn is_str_method(method: &str) -> bool {
    str_method_ret(method).is_some()
}

/// O tipo de retorno de um método de string (para desboxar o resultado `Dynamic` da ponte de volta
/// a um tipo NATIVO, permitindo encadear: `("a"+s.upper())`, `let n: int = s.len()`). `None` = não é
/// um método de string lowrável (→ fallback). `Some("dynamic")` = método de string mas o resultado
/// fica `Dynamic` (ex.: `to_int`/`to_float` devolvem `Result`). Espelha `str_method` do interpretador.
pub fn str_method_ret(method: &str) -> Option<&'static str> {
    Some(match method {
        // → string
        "upper" | "lower" | "trim" | "trim_start" | "trim_end" | "replace" | "repeat" | "slice"
        | "reverse" | "capitalize" | "pad_start" | "pad_end" => "str",
        // → int
        "len" | "index_of" | "rfind" | "count" => "int",
        // → bool
        "contains" | "starts_with" | "ends_with" | "is_empty" => "bool",
        // → list (elementos dinâmicos: strings/ints)
        "bytes" | "split" | "chars" | "lines" => "list",
        "to_bytes" => "bytes",
        // → Result (mantém-se Dynamic; o `?`/`unwrap`/`is_ok` trata-o)
        "to_int" | "to_float" => "dynamic",
        _ => return None,
    })
}

/// O tipo de retorno de um método de `bytes` (AEP-0041), com os nomes de [`str_method_ret`]. `None` = não
/// é um método de `bytes`. O `len` tem uma instrução própria (`BytesLen`).
pub fn bytes_method_ret(method: &str) -> Option<&'static str> {
    Some(match method {
        "slice" | "copy" => "bytes",
        "contains" | "starts_with" | "ends_with" | "is_empty" => "bool",
        "index_of" => "int",
        "to_list" => "list",
        "hex" | "base64" => "str",
        "to_str" => "dynamic", // Result<string>
        _ => return None,
    })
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
        "matmul" | "matmul_f16" | "matmul_bf16" | "add" | "sub" | "mul" | "div" | "scale" | "exp"
            | "log" | "sqrt" | "abs"
            | "sin" | "cos" | "neg" | "pow" | "reshape" | "permute" | "slice" | "bmm"
            | "transpose" | "relu" | "softmax"
            // Complex → Complex nu: scale/conj/exp/ln/sqrt/add/sub/mul/div/pow (sobrepõem-se acima).
            | "conj"
            // Var (autograd) → Tensor nu: value/grad.
            | "value" | "grad"
            // Frame (data) → Frame/Tensor/Column nu — encadeamento de pipelines no nativo (AEP-0023):
            // `df.filter(m).group_by(k).to_tensor()`. Só métodos que devolvem um Object (os que dão
            // valor — nrows/to_csv/sum/schema — NÃO entram, para não marcar um valor como Object). O
            // despacho é gated em `DynKind::Object`, por isso não colide com métodos de lista/string,
            // e estes nomes não pertencem a outro tipo de Object (sem falso-positivo entre objectos).
            | "head" | "select" | "shard" | "group_by" | "join" | "sort"
            | "fill_null" | "drop_null" | "with_column" | "rename" | "pivot" | "to_tensor"
            | "lazy" | "collect" | "describe" | "corr" | "sample" | "melt" | "drop" | "drop_duplicates"
            // (`filter` é também HOF de lista, mas essa via é `lower_list_bridge_method`, não este
            // caminho gated-em-Object; aqui só chega quando o receptor é COMPROVADAMENTE um Frame.)
            | "filter"
    )
}

/// `true` se `method`, sobre uma `Column` ou `LazyColumn`, dá outra coluna (AEP-0072).
pub fn column_method_returns_column(method: &str) -> bool {
    matches!(
        method,
        "is_null" | "fill_null" | "cast" | "contains" | "lower" | "upper" | "trim" | "replace" | "split_get" | "map" | "unique"
            | "capitalize" | "trim_start" | "trim_end" | "starts_with" | "ends_with" | "slice" | "pad_start" | "pad_end"
            | "year" | "month" | "day" | "hour" | "minute" | "second" | "weekday" | "trunc" | "format" | "unix_nanos"
    )
}

/// `true` se `method` (sobre um `Object`) devolve `Result<Object>`: só o `lib.handle` do `ffi`.
pub fn method_returns_result_object(method: &str) -> bool {
    method == "handle"
}

/// Os métodos do `ffi` que se despacham mesmo sem saber que o receptor é um `Object` (uma biblioteca
/// devolvida por uma função, um ponteiro recebido num parâmetro). Nenhuma colecção os tem, por isso
/// não há o risco de os chamar sobre a cópia de uma. Os do buffer (`get`, `set`, `len`, `bytes`) têm
/// esse risco e ficam de fora.
pub fn is_ffi_method(method: &str) -> bool {
    matches!(method, "fn" | "handle" | "close")
}

/// `true` se `method` é uma função de ordem superior de LISTA que recebe um callback (uma closure)
/// — AEP-0022 Fase 3. Estas baixam para a ponte (`StdMethod` → `eval::dispatch_builtin_method`), que
/// corre a lógica do interpretador (`map`/`filter`/… chamam o callback por elemento) com o callback
/// marshalado como um `Value::NativeClosure` (trampolim). Verificado contra `eval.rs::list_method`:
/// estes são exactamente os métodos de lista que chamam `call(f, …)`. Todos chamam o callback na
/// MESMA thread (síncronos) — seguro para o trampolim de refcount não-atómico. (`any`/`all` têm o
/// callback opcional e estão em `is_list_value_method`; a ponte é a mesma.)
pub fn is_list_hof(method: &str) -> bool {
    matches!(
        method,
        "map" | "filter" | "reduce" | "find" | "position" | "sort_by" | "flat_map" | "try_map"
            | "group_by" | "partition"
    )
}

/// `true` se `method` é um método de `Result` que recebe um callback e que só o `Result` tem (o `map`
/// está em `is_list_hof`). Vai pela mesma ponte.
pub fn is_result_hof(method: &str) -> bool {
    matches!(method, "and_then" | "map_err")
}

/// `true` se `method` é um método de lista de **valor-puro SEM callback** (não-mutante): devolve um
/// novo valor/lista sem tocar no receptor. Baixa pela MESMA ponte dos HOFs (`StdMethod` →
/// `dispatch_builtin_method`), com o receptor marshalado. Verificado contra `eval.rs::list_method`:
/// SÓ os métodos PUROS — os que mutam (`push`/`pop`) ficam de fora (a ponte opera sobre uma cópia
/// marshalada, a mutação não persistiria → divergência); `len` tem caminho nativo dedicado.
/// Completa a superfície de lista no backend nativo (antes só HOFs + `len`/`push`) — painel Pike.
pub fn is_list_value_method(method: &str) -> bool {
    matches!(
        method,
        "sum" | "reverse" | "sort" | "sort_desc" | "unique" | "flatten" | "contains" | "any"
            | "all" | "is_empty" | "min" | "max" | "mean" | "index_of" | "count" | "join"
            | "first" | "last" | "get"
    )
}

/// O tipo NATIVO de retorno de um método de lista baixado pela ponte (HOF **ou** valor-puro), para
/// desboxar o resultado `Dynamic` ao tipo concreto e permitir encadear/fluir em contexto tipado
/// (`xs.filter(f).sum()`, `xs.reverse().len()`, `if xs.contains(v)`). `None` = fica `Dynamic`
/// (escalar/elemento: `reduce`/`find`/`sum`/`min`/`max`/`mean`/`first`/`last`/`get`). Unifica o que
/// eram tabelas separadas (`hof_returns_list` + retornos dos métodos de valor) — painel Pike.
pub fn list_bridge_ret(method: &str) -> Option<&'static str> {
    Some(match method {
        // → lista<dynamic> (encadeável): só os HOFs, cujo resultado é genuinamente dinâmico (o
        // callback pode devolver qualquer tipo) e marshala como lista-dinâmica. Os métodos de valor
        // que PRESERVAM o tipo do elemento (reverse/sort/unique/flatten) ficam `Dynamic` — a
        // desboxagem para `list<dynamic>` não casa o tipo concreto do receptor; correm em contexto
        // dinâmico (print/passagem) e caem em fallback honesto se um tipo concreto for exigido.
        "map" | "filter" | "flat_map" | "sort_by" => "list",
        // → bool (tipo fixo, desboxa limpo)
        "contains" | "any" | "all" | "is_empty" => "bool",
        // → int (tipo fixo)
        "index_of" | "count" | "position" => "int",
        // → string (tipo fixo)
        "join" => "str",
        // sum/min/max/mean/first/last/get/reverse/sort/sort_desc/unique/flatten → Dynamic
        _ => return None,
    })
}

/// Um tipo de chave do `crypto` (AEP-0063). Ao contrário dos outros handles, o lowering sabe QUAL é: um
/// parâmetro ou um retorno `SealKey` confere-se ao compilar, onde o interpretador o confere ao correr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyTy {
    Seal,
    KemPublic,
    KemSecret,
    Shared,
    Sign,
    Verify,
}

impl KeyTy {
    pub fn parse(name: &str) -> Option<KeyTy> {
        Some(match name {
            "SealKey" => KeyTy::Seal,
            "KemPublic" => KeyTy::KemPublic,
            "KemSecret" => KeyTy::KemSecret,
            "SharedSecret" => KeyTy::Shared,
            "SignSecret" => KeyTy::Sign,
            "VerifyKey" => KeyTy::Verify,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            KeyTy::Seal => "SealKey",
            KeyTy::KemPublic => "KemPublic",
            KeyTy::KemSecret => "KemSecret",
            KeyTy::Shared => "SharedSecret",
            KeyTy::Sign => "SignSecret",
            KeyTy::Verify => "VerifyKey",
        }
    }
}

/// O que uma função do `crypto` com chaves, ou um método de uma chave, devolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOut {
    Bool,
    Str,
    Bytes,
    Key(KeyTy),
    ResultBytes,
    ResultKey(KeyTy),
    ResultPair(KeyPart, KeyPart),
}

/// Um elemento de um par devolvido pelo `crypto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPart {
    Bytes,
    Key(KeyTy),
}

/// As funções do `crypto` com chaves ou `bytes` (AEP-0063). As que só têm texto estão em
/// [`is_value_pure_fn`].
pub fn crypto_fn(func: &str) -> Option<KeyOut> {
    use KeyPart::Key as Part;
    Some(match func {
        "seal_key" => KeyOut::ResultKey(KeyTy::Seal),
        "seal" | "open" => KeyOut::ResultBytes,
        "kdf" => KeyOut::Bytes,
        "equal" => KeyOut::Bool,
        "kem_keypair" => KeyOut::ResultPair(Part(KeyTy::KemPublic), Part(KeyTy::KemSecret)),
        "kem_public" => KeyOut::ResultKey(KeyTy::KemPublic),
        "kem_secret" => KeyOut::ResultKey(KeyTy::KemSecret),
        "derive" => KeyOut::Key(KeyTy::Seal),
        "sign_keypair" => KeyOut::ResultPair(Part(KeyTy::Verify), Part(KeyTy::Sign)),
        "verify_key" => KeyOut::ResultKey(KeyTy::Verify),
        "sign_secret" => KeyOut::ResultKey(KeyTy::Sign),
        _ => return None,
    })
}

/// Os métodos de cada chave. `None`: não existe, e o interpretador dá o E0542.
pub fn key_method(key: KeyTy, method: &str) -> Option<KeyOut> {
    Some(match (key, method) {
        (KeyTy::Seal | KeyTy::KemSecret | KeyTy::Shared | KeyTy::Sign, "export_secret") => KeyOut::Bytes,
        (KeyTy::KemPublic | KeyTy::Verify, "to_bytes") => KeyOut::Bytes,
        (KeyTy::KemPublic | KeyTy::Verify, "fingerprint") => KeyOut::Str,
        (KeyTy::KemPublic, "encapsulate") => KeyOut::ResultPair(KeyPart::Bytes, KeyPart::Key(KeyTy::Shared)),
        (KeyTy::KemSecret, "decapsulate") => KeyOut::ResultKey(KeyTy::Shared),
        (KeyTy::Sign, "sign") => KeyOut::ResultBytes,
        (KeyTy::Verify, "verify") => KeyOut::Bool,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As tabelas das chaves dizem o mesmo que as assinaturas da stdlib: um tipo errado aqui era código errado.
    #[test]
    fn as_chaves_batem_com_as_assinaturas() {
        let ret = |s: &ayize_parser::stdlib::Sig| s.text.rsplit("-> ").next().unwrap().to_string();
        let part = |p| match p {
            KeyPart::Bytes => "bytes",
            KeyPart::Key(k) => k.name(),
        };
        let written = |out| match out {
            KeyOut::Bool => "bool".to_string(),
            KeyOut::Str => "string".into(),
            KeyOut::Bytes => "bytes".into(),
            KeyOut::Key(k) => k.name().into(),
            KeyOut::ResultBytes => "Result<bytes, string>".into(),
            KeyOut::ResultKey(k) => format!("Result<{}, string>", k.name()),
            KeyOut::ResultPair(a, b) => format!("Result<({}, {}), string>", part(a), part(b)),
        };
        let lib = ayize_parser::stdlib::stdlib();
        for (name, sigs) in &lib.modules["crypto"].fns {
            match crypto_fn(name) {
                Some(out) => assert_eq!(ret(&sigs[0]), written(out), "crypto.{name}"),
                None => assert!(is_value_pure_fn("crypto", name), "crypto.{name} não corre no nativo"),
            }
        }
        for key in ["SealKey", "KemPublic", "KemSecret", "SharedSecret", "SignSecret", "VerifyKey"] {
            for (name, sigs) in &lib.types[key].fns {
                let out = key_method(KeyTy::parse(key).unwrap(), name).unwrap_or_else(|| panic!("{key}.{name}"));
                assert_eq!(ret(&sigs[0]), written(out), "{key}.{name}");
            }
        }
    }
}
