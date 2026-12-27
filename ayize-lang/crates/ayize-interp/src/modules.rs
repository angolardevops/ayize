//! A ponte stdlib → `.az`: expõe módulos da `ayize-stdlib` (escritos em Rust) como
//! valores `Module` chamáveis do interpretador. `import log` em `.az` resolve aqui.
//!
//! Cada função nativa converte os `Value` do interpretador para os tipos Rust da
//! stdlib, chama a implementação real e testada, e converte o resultado de volta.
//! É o mecanismo que fará a superfície migrar de Rust para `.az` ao longo do tempo.
use crate::codes::Code;

use crate::value::Value;
use std::collections::HashMap;
use std::rc::Rc;
use ayize_parser::ast::{BinOp, UnOp};
use ayize_stdlib::column;
use ayize_stdlib::plot::Plot;

/// Uma função nativa de módulo: recebe os args avaliados, devolve um valor ou erro.
type NativeFnPtr = fn(&[Value]) -> Result<Value, String>;

/// Os nomes de todos os módulos *builtin* da stdlib (a base de `ayize doc`).
/// Mantido em sincronia com os ramos de `load_module`.
pub const MODULE_NAMES: &[&str] = &[
    "bpe", "bytes", "chat", "checkpoint", "collections", "complex", "context", "crypto", "csv",
    "data", "dataset", "deque", "dist", "dlpack", "encoding", "error", "ffi", "flags", "fs", "func",
    "gguf", "gpt", "hash", "heap", "http", "image", "io", "iter", "json", "kvcache", "linalg", "llama",
    "log", "math", "metrics", "net", "nn", "objstore", "onnx", "opt", "os", "parallel", "path", "plot", "quant",
    "queue", "rag", "random", "regex", "retry", "runtime", "sample", "sci", "spm", "sql",
    "stats", "text", "time", "tokenizer", "toml", "trace", "uuid", "vec", "vllm", "yaml", "zero",
    "agent", "task",
    // Test framework
    "test", "fuzz", "e2e",
];

/// Porque é que um módulo que já existiu deixou de existir, e o que usar em vez dele. Só se consulta
/// quando o import não encontra nada: um `serve.az` do utilizador é um módulo como outro qualquer.
pub fn removed_module(name: &str) -> Option<&'static str> {
    match name {
        "serve" => Some(
            "it only described a server and never opened a socket\n  \
             hint: serve the model with `http.serve` (see `ayize serve doc`, page http)",
        ),
        "deploy" => Some(
            "it only described a package and a server, and never wrote or served anything\n  \
             hint: save the model with `checkpoint.save` and serve it with `http.serve`",
        ),
        _ => None,
    }
}

/// Carrega um módulo da stdlib pelo nome (de um `import`). `None` se não existir.
/// Se `name` é um módulo da stdlib deste binário (o `load_module` devolve-o). A resposta
/// fica guardada por nome: as tarefas `spawn` perguntam-no a cada import, e construir o
/// módulo só para saber é o custo que o import preguiçoso evita (ver `env::global_lazy`).
pub(crate) fn is_stdlib_module(name: &str) -> bool {
    use std::sync::{Mutex, OnceLock};
    static KNOWN: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let known = KNOWN.get_or_init(|| Mutex::new(HashMap::new()));
    let mut known = known.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(&b) = known.get(name) {
        return b;
    }
    let b = load_module(name).is_some();
    known.insert(name.to_string(), b);
    b
}

pub fn load_module(name: &str) -> Option<Value> {
    match name {
        "log" => Some(module("log", &[("info", log_info), ("warn", log_warn), ("error", log_error)])),
        // O colector de ciclos (AEP-0032) e as métricas do processo (AEP-0033).
        "runtime" => Some(module(
            "runtime",
            &[("gc", runtime_gc), ("prometheus", runtime_prometheus), ("stats", runtime_stats)],
        )),
        "trace" => Some(module("trace", &[("span", trace_span)])),
        // O formato de `"${x:.2f}"` no executável nativo (a ponte chama-o pelo nome; não é
        // para importar).
        "__fmt" => Some(module("__fmt", &[("format", fmt_format)])),
        "error" => Some(module("error", &[("new", error_new), ("wrap", error_wrap)])),
        "task" => Some(module("task", &[("guard", task_guard), ("scope", task_scope)])),
        "context" => Some(module(
            "context",
            &[("background", ctx_background), ("with_timeout", ctx_with_timeout), ("with_signal", ctx_with_signal)],
        )),
        "net" => Some(module(
            "net",
            &[
                ("dial", net_dial),
                ("listen", net_listen),
                ("udp_bind", net_udp_bind),
            ],
        )),
        "crypto" => Some(module(
            "crypto",
            &[
                ("rand_bytes", crypto_rand_bytes),
                ("rand_u64", crypto_rand_u64),
                ("rand_below", crypto_rand_below),
                ("token_hex", crypto_token_hex),
            ],
        )),
        "hash" => Some(module(
            "hash",
            &[
                ("sha256_hex", hash_sha256_hex),
                ("sha256", hash_sha256),
                ("sha512_hex", hash_sha512_hex),
                ("sha512", hash_sha512),
                ("hmac_sha256_hex", hash_hmac_sha256_hex),
                ("hmac_sha256", hash_hmac_sha256),
            ],
        )),
        "parallel" => Some(module(
            "parallel",
            &[("map", crate::parallel::par_map), ("go", parallel_go)],
        )),
        "encoding" => Some(module(
            "encoding",
            &[
                ("base64_encode", enc_b64_encode),
                ("base64_decode", enc_b64_decode),
                ("hex_encode", enc_hex_encode),
                ("hex_decode", enc_hex_decode),
                ("url_encode", enc_url_encode),
                ("url_decode", enc_url_decode),
            ],
        )),
        "path" => Some(module(
            "path",
            &[
                ("join", path_join),
                ("parent", path_parent),
                ("basename", path_basename),
                ("ext", path_ext),
                ("stem", path_stem),
                ("is_absolute", path_is_absolute),
            ],
        )),
        "time" => Some(time_module()),
        "regex" => Some(module("regex", &[("new", regex_new)])),
        "flags" => Some(module("flags", &[("parse", flags_parse)])),
        "complex" => Some(module(
            "complex",
            &[
                ("new", complex_new),
                ("i", complex_i),
                ("dft", complex_dft),
                ("idft", complex_idft),
                ("fft", complex_fft),
                ("ifft", complex_ifft),
            ],
        )),
        "sci" => Some(module(
            "sci",
            &[
                ("matrix", sci_matrix),
                ("identity", sci_identity),
                ("zeros", sci_zeros),
                ("from_rows", sci_from_rows),
            ],
        )),
        "quant" => Some(module(
            "quant",
            &[
                ("quantize", quant_quantize),
                ("dequantize", quant_dequantize),
                ("quantize_q4", quant_quantize_q4),
                ("dequantize_q4", quant_dequantize_q4),
                ("qmatmul", quant_qmatmul),
                ("q4matmul", quant_q4matmul),
            ],
        )),
        "plot" => Some(module(
            "plot",
            &[
                ("line", plot_line),
                ("bar", plot_bar),
                ("scatter", plot_scatter),
                ("hist", plot_hist),
                ("box", plot_box),
                ("heatmap", plot_heatmap),
            ],
        )),
        "image" => Some(module("image", &[("new", image_new), ("from_ppm", image_from_ppm)])),
        "kvcache" => Some(module("kvcache", &[("KvAttention", kvcache_new)])),
        "random" => Some(module("random", &[("Rng", rng_new)])),
        "math" => Some(math_module()),
        "csv" => Some(module(
            "csv",
            &[("parse", csv_parse), ("parse_with_header", csv_parse_with_header), ("write", csv_write)],
        )),
        // Escondido (não se importa): a ponte das fatias de listas e strings no nativo (AEP-0048 §3).
        "__slice" => Some(module("__slice", &[("range", slice_range)])),
        "json" => Some(module(
            "json",
            &[
                ("parse", json_parse),
                ("parse_list", json_parse_list),
                ("to_string", json_to_string),
                ("jq", json_jq),
                ("repair", json_repair),
            ],
        )),
        "toml" => Some(module(
            "toml",
            &[
                ("parse", toml_parse),
                ("to_string", toml_to_string),
                ("read", toml_read),
                ("write", toml_write),
            ],
        )),
        "yaml" => Some(module(
            "yaml",
            &[
                ("parse", yaml_parse),
                ("to_string", yaml_to_string),
                ("read", yaml_read),
                ("write", yaml_write),
            ],
        )),
        "fs" => Some(module(
            "fs",
            &[
                ("exists", fs_exists),
                ("is_dir", fs_is_dir),
                ("is_file", fs_is_file),
                ("size", fs_size),
                ("read_dir", fs_read_dir),
                ("create_dir_all", fs_create_dir_all),
                ("remove_file", fs_remove_file),
                ("remove_dir_all", fs_remove_dir_all),
                ("walk", fs_walk),
            ],
        )),
        "io" => Some(module(
            "io",
            &[
                ("read_to_string", io_read_to_string),
                ("write", io_write),
                ("read_lines", io_read_lines),
                ("read_bytes", io_read_bytes),
                ("write_bytes", io_write_bytes),
                ("append", io_append),
                ("read_line", io_read_line),
            ],
        )),
        "os" => Some(module(
            "os",
            &[
                ("env", os_env),
                ("set_env", os_set_env),
                ("vars", os_vars),
                ("args", os_args),
                ("cwd", os_cwd),
                ("exec", os_exec),
                ("exit", os_exit),
                ("signal", os_signal),
            ],
        )),
        "linalg" => Some(module(
            "linalg",
            &[
                ("matrix", la_matrix),
                ("vector", la_vector),
                ("zeros", la_zeros),
                ("ones", la_ones),
                ("full", la_full),
                ("arange", la_arange),
                ("randn", la_randn),
                ("num_threads", la_num_threads),
                ("device", la_device),
                ("gpu_threshold", la_gpu_threshold),
                ("set_gpu_threshold", la_set_gpu_threshold),
                ("cat", la_cat),
                ("stack", la_stack),
                ("tril", la_tril),
                ("triu", la_triu),
            ],
        )),
        "data" => Some(module(
            "data",
            &[
                ("read_csv", data_read_csv),
                ("from_csv", data_from_csv),
                ("from_rows", data_from_rows),
                ("from_cols", data_from_cols),
                ("concat", data_concat),
                ("frame", data_frame),
                ("column", data_column),
                ("read_parquet", data_read_parquet),
                ("scan_parquet", data_scan_parquet),
                ("scan_ipc",     data_scan_ipc),
                ("scan_csv",     data_scan_csv),
                ("sink_parquet", data_sink_parquet),
                ("sink_csv",     data_sink_csv),
                ("json",       data_json),
                ("csv",        data_csv_shortcut),
                ("parquet",    data_parquet_shortcut),
                ("stream",     data_stream_jsonl),
                ("from_jsonl", data_stream_jsonl),
                ("dataset",    data_dataset),
                ("loader",     data_loader),
                ("example",    data_example),
            ],
        )),
        "gguf" => Some(module("gguf", &[("info", gguf_info), ("load", gguf_tensor)])),
        "dlpack" => Some(module(
            "dlpack",
            &[("capsule", dlpack_capsule), ("from_capsule", dlpack_from_capsule), ("describe", dlpack_describe)],
        )),
        "onnx" => Some(module("onnx", &[("info", onnx_info), ("load", onnx_load), ("run", onnx_run)])),
        "vllm" => Some(module("vllm", &[("simulate", vllm_simulate)])),
        "zero" => Some(module("zero", &[("partition", zero_partition), ("memory", zero_memory)])),
        "dist" => Some(module(
            "dist",
            &[
                ("all_reduce", dist_all_reduce),
                ("all_gather", dist_all_gather),
                ("broadcast", dist_broadcast),
                ("tcp", dist_tcp),
                ("tcp_ring", dist_tcp_ring),
                ("mpi", dist_mpi),
            ],
        )),
        "dataset" => Some(module(
            "dataset",
            &[
                ("text", ds_text),
                ("lines", ds_lines),
                ("jsonl", ds_jsonl),
                ("split", ds_split),
                ("shard", ds_shard),
            ],
        )),
        "stats" => Some(module(
            "stats",
            &[
                ("sum", heavy_stats::st_sum),
                ("mean", heavy_stats::st_mean),
                ("median", heavy_stats::st_median),
                ("min", heavy_stats::st_min),
                ("max", heavy_stats::st_max),
                ("var", heavy_stats::st_var),
                ("std", heavy_stats::st_std),
                ("quantile", heavy_stats::st_quantile),
                ("corr", heavy_stats::st_corr),
                ("mode", heavy_stats::st_mode),
                ("normal_pdf", st_normal_pdf),
                ("normal_cdf", st_normal_cdf),
            ],
        )),
        "http" => Some(module(
            "http",
            &[
                ("get", http_get),
                ("post", http_post),
                ("request", http_request),
                ("put", http_put),
                ("delete", http_delete),
                ("stream", http_stream),
                ("dispatch", http_dispatch),
                ("serve", http_serve),
                ("router", crate::router::new_router),
            ],
        )),
        "tokenizer" => Some(module("tokenizer", &[("char", tok_char), ("bpe", tok_bpe)])),
        "gpt" => Some(module("gpt", &[
            ("new", gpt_new),
            ("model", gpt_model_new),
            ("classifier", gpt_classifier_new),
            ("load", gpt_load_file),
            ("lora", gpt_lora_config),
            ("full", gpt_full_config),
            ("prompt", gpt_prompt_new),
        ])),
        "metrics" => Some(module("metrics", &[
            ("accuracy",   metrics_accuracy),
            ("precision",  metrics_precision),
            ("recall",     metrics_recall),
            ("f1",         metrics_f1),
            ("perplexity", metrics_perplexity),
            ("confusion",  metrics_confusion),
        ])),
        "checkpoint" => Some(module("checkpoint", &[
            ("save", checkpoint_save),
            ("load", checkpoint_load),
            ("info", checkpoint_info),
        ])),
        "rag" => Some(module("rag", &[
            ("index",  rag_index),
            ("search", rag_search),
            ("chat",   rag_chat_fn),
        ])),
        "agent" => Some(module("agent", &[
            ("tool",   agent_tool_fn),
            ("create", agent_create),
        ])),

        // ── Test framework (Ayize Test Suite 2.0) ──────────────────────────────
        "test" => Some(module("test", &[
            ("describe",    test_describe),
            ("it",          test_it),
            ("before_each", test_before_each),
            ("after_each",  test_after_each),
            ("expect",      test_expect),
            ("skip",        test_skip),
            ("todo",        test_todo),
        ])),
        "fuzz" => Some(module("fuzz", &[
            ("run",     fuzz_run),
            // Gen.* — geradores de dados aleatórios
            ("int",     gen_int),
            ("float",   gen_float),
            ("bool",    gen_bool),
            ("str",     gen_str),
            ("list",    gen_list),
            ("one_of",  gen_one_of),
            ("tuple2",  gen_tuple2),
        ])),
        "e2e" => Some(module("e2e", &[
            ("shell",   e2e_shell),
            ("spawn",   e2e_spawn),
            ("it",      e2e_it),
        ])),

        "llama" => Some(module("llama", &[("new", llama_new)])),
        "bpe" => Some(module("bpe", &[("from_file", hf_bpe_from_file)])),
        "spm" => Some(module("spm", &[("from_file", spm_from_file)])),
        "text" => Some(module(
            "text",
            &[
                ("nfc", text_nfc),
                ("nfd", text_nfd),
                ("nfkc", text_nfkc),
                ("nfkd", text_nfkd),
                ("levenshtein", text_levenshtein),
                ("similarity", text_similarity),
                ("wrap", text_wrap),
            ],
        )),
        "chat" => Some(module("chat", &[("render", chat_render)])),
        "retry" => Some(module("retry", &[("run", retry_run)])),
        "collections" => Some(module(
            "collections",
            &[("counter", coll_counter), ("most_common", coll_most_common)],
        )),
        "queue" => Some(module("queue", &[("new", queue_new)])),
        "bytes" => Some(module(
            "bytes",
            &[
                ("from", crate::bytes::bytes_from),
                ("read", crate::bytes::bytes_read),
                ("builder", crate::bytes::bytes_builder),
                ("reader", crate::bytes::bytes_reader),
            ],
        )),
        "deque" => Some(module("deque", &[("new", crate::ds::deque_new)])),
        "objstore" => Some(module(
            "objstore",
            &[("list", objstore_list), ("get", objstore_get), ("put", objstore_put), ("download", objstore_download), ("upload", objstore_upload)],
        )),
        "iter" => Some(module(
            "iter",
            &[
                ("from", crate::fp::iter_from),
                ("count", crate::fp::iter_count),
                ("range", crate::fp::iter_range),
                ("repeat", crate::fp::iter_repeat),
                ("iterate", crate::fp::iter_iterate),
            ],
        )),
        "func" => Some(module("func", &[("compose", crate::fp::func_compose), ("partial", crate::fp::func_partial)])),
        "opt" => Some(module(
            "opt",
            &[
                ("map", crate::fp::opt_map),
                ("unwrap_or", crate::fp::opt_unwrap_or),
                ("ok_or", crate::fp::opt_ok_or),
            ],
        )),
        "heap" => Some(module("heap", &[("min", crate::ds::heap_min), ("max", crate::ds::heap_max)])),
        // O módulo `sql` só existe quando o crate é compilado com a feature `sql`.
        // Sem ela, o `load_module` devolve `None` para `"sql"`, mas o interpretador
        // dá um erro dedicado e legível em vez do genérico "unknown module" — ver
        // `feature_gated_module` e o seu uso em `define_program_into`.
        #[cfg(feature = "sql")]
        "sql" => Some(module(
            "sql",
            &[
                ("sqlite", sql_sqlite),
                ("sqlite_exec", sql_sqlite_exec),
                ("sqlite_exec_many", sql_sqlite_exec_many),
                ("sqlite_query", sql_sqlite_query),
                ("sqlite_vacuum", sql_sqlite_vacuum),
                ("postgres", sql_postgres),
                ("mysql", sql_mysql),
            ],
        )),
        "vec" => Some(module(
            "vec",
            &[
                ("dot", vec_dot),
                ("norm", vec_norm),
                ("normalize", vec_normalize),
                ("cosine", vec_cosine),
                ("top_k", vec_top_k),
            ],
        )),
        "sample" => Some(module(
            "sample",
            &[
                ("argmax", sample_argmax),
                ("softmax", sample_softmax),
                ("top_k", sample_top_k),
                ("top_p", sample_top_p),
                ("multinomial", sample_multinomial),
                ("repetition_penalty", sample_rep_penalty),
            ],
        )),
        "ffi" => Some(crate::ffi::module()),
        "uuid" => Some(module(
            "uuid",
            &[
                ("v4", uuid_v4),
                ("v7", uuid_v7),
                ("nil", uuid_nil),
                ("parse", uuid_parse),
                ("is_valid", uuid_is_valid),
                ("version", uuid_version),
            ],
        )),
        "nn" => Some(module(
            "nn",
            &[
                ("param", nn_param),
                ("stack", nn_stack),
                ("sum", heavy_nn::nn_sum),
                ("matmul", nn_matmul),
                ("add", heavy_nn::nn_add),
                ("sub", heavy_nn::nn_sub),
                ("div", heavy_nn::nn_div),
                ("add_bias", heavy_nn::nn_add_bias),
                ("relu", heavy_nn::nn_relu),
                ("gelu", heavy_nn::nn_gelu),
                ("silu", heavy_nn::nn_silu),
                ("mul", heavy_nn::nn_mul),
                ("reshape", heavy_nn::nn_reshape),
                ("permute", heavy_nn::nn_permute),
                ("transpose", heavy_nn::nn_transpose),
                ("rms_norm", heavy_nn::nn_rms_norm),
                ("rope", heavy_nn::nn_rope),
                ("softmax_rows", heavy_nn::nn_softmax_rows),
                ("mse", heavy_nn::nn_mse),
                ("cross_entropy", heavy_nn::nn_cross_entropy),
                ("seq_logprob", heavy_nn::nn_seq_logprob),
                ("dpo_loss", heavy_nn::nn_dpo_loss),
                ("backward", nn_backward),
                ("sgd", nn_sgd),
                ("adam", nn_adam),
                // AEP-0045 F1: as camadas de um transformer, que já existiam no autograd
                ("embedding", heavy_nn::nn_embedding),
                ("layernorm", heavy_nn::nn_layernorm),
                ("attention", heavy_nn::nn_attention),
                ("attention_masked", heavy_nn::nn_attention_masked),
                ("dropout", nn_dropout),
                ("cat", heavy_nn::nn_cat),
                ("slice", nn_slice),
                ("params", crate::params::nn_params),
                ("named_params", crate::params::nn_named_params),
                ("state", crate::params::nn_state),
                ("load_params", crate::params::nn_load_params),
                ("scale", nn_scale),
            ],
        )),
        _ => None,
    }
}

/// Um módulo da stdlib que **existe** mas foi excluído por uma Cargo feature
/// desligada neste build. Devolve `Some(feature)` com o nome da feature em falta,
/// para o interpretador dar um erro dedicado ("built without the '<feature>'
/// feature") em vez do genérico `unknown module`. `None` para módulos que existem
/// sempre ou que nunca existiram.
pub fn feature_gated_module(name: &str) -> Option<&'static str> {
    match name {
        // `sql` (drivers SQLite/Postgres/MySQL) está atrás da feature `sql`.
        "sql" if cfg!(not(feature = "sql")) => Some("sql"),
        _ => None,
    }
}

/// Despacha um método de instância de um objeto opaco da stdlib. `None` se o tipo
/// não for reconhecido (o interpretador devolve então E0542).
/// Como [`call_method`], mas devolve `None` também quando o TIPO é conhecido e só o
/// MÉTODO não existe — o que permite ao chamador tentar o candidato seguinte (é o
/// mecanismo de fallback do `infer`/`embed`: predict→generate, embed→features).
/// Um `Some(Err)` significa "o método existe e falhou" e deve ser propagado, nunca
/// engolido. A deteção usa o sufixo padronizado ``has no method `<m>` `` que todos os
/// despachos de método emitem no ramo de fallthrough.
pub fn call_method_opt(
    type_name: &str,
    method: &str,
    data: &Rc<dyn std::any::Any>,
    args: &[Value],
) -> Option<Result<Value, String>> {
    let unknown = format!("has no method `{method}`");
    match call_method(type_name, method, data, args) {
        Some(Err(msg)) if msg.contains(&unknown) => None,
        other => other,
    }
}

/// Objectos de dados cujos métodos seguem a regra GERAL ([`crate::conc::native`]): sobre
/// argumentos grandes (p.ex. `re.find_all(texto)`, `bpe.encode(texto)`), e sem callbacks,
/// correm fora do token do escalonador. Nenhum destes métodos chama código `.az`.
const NATIVE_DATA_TYPES: &[&str] = &[
    "Regex", "Complex", "Matrix", "QTensor", "Q4Tensor", "Image", "KvAttention", "CharTokenizer",
    "Bpe", "HfBpe", "Spm",
];

/// Métodos dos modelos que fazem muito cálculo com argumentos PEQUENOS (um prompt): correm
/// sempre fora do token (como `gpt.train`), excepto se os argumentos puderem chamar `.az`.
const MODEL_HEAVY_METHODS: &[&str] = &["generate", "generate_text", "chat", "features"];

/// Colector de ciclos (AEP-0032): um `deque`/`heap` acabou de guardar um contentor.
fn gc_note_object(track: bool, type_name: &str, data: &Rc<dyn std::any::Any>) {
    if track {
        crate::gc::note_container(&Value::Object { type_name: Rc::new(type_name.to_string()), data: data.clone() });
    }
}

pub fn call_method(
    type_name: &str,
    method: &str,
    data: &Rc<dyn std::any::Any>,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if let Some(r) = operator_method(type_name, method, data, args) {
        return Some(r);
    }
    if NATIVE_DATA_TYPES.contains(&type_name) {
        let inputs: Vec<&Value> = args.iter().collect();
        return crate::conc::native(&inputs, || call_method_inner(type_name, method, data, args));
    }
    if matches!(type_name, "Gpt" | "Llama")
        && MODEL_HEAVY_METHODS.contains(&method)
        && !crate::conc::may_call_back(args)
    {
        return crate::conc::computing(|| call_method_inner(type_name, method, data, args));
    }
    call_method_inner(type_name, method, data, args)
}

fn call_method_inner(
    type_name: &str,
    method: &str,
    data: &Rc<dyn std::any::Any>,
    args: &[Value],
) -> Option<Result<Value, String>> {
    use ayize_stdlib::time::{Duration, Instant, Stopwatch};
    match type_name {
        "Duration" => data.downcast_ref::<Duration>().map(|d| duration_method(d, method, args)),
        "Timestamp" => data.downcast_ref::<Timestamp>().map(|t| timestamp_method(*t, method, args)),
        "Stopwatch" => data.downcast_ref::<Stopwatch>().map(|s| stopwatch_method(s, method, args)),
        "Instant" => data.downcast_ref::<Instant>().map(|i| instant_method(i, method, args)),
        crate::ffi::LIB => data.downcast_ref::<ayize_ffi::Lib>().map(|l| crate::ffi::lib_method(l, method, args)),
        crate::ffi::BUFFER => {
            data.downcast_ref::<ayize_ffi::Buffer>().map(|b| crate::ffi::buffer_method(b, method, args))
        }
        crate::ffi::PTR => data.downcast_ref::<ayize_ffi::Ptr>().map(|p| crate::ffi::ptr_method(p, method, args)),
        "Regex" => data
            .downcast_ref::<ayize_stdlib::regex::Regex>()
            .map(|re| regex_method(re, method, args)),
        "Args" => data.downcast_ref::<ayize_stdlib::flags::Args>().map(|a| args_method(a, method, args)),
        "Complex" => {
            data.downcast_ref::<ayize_stdlib::complex::Complex>().map(|c| complex_method(c, method, args))
        }
        "Matrix" => {
            data.downcast_ref::<ayize_stdlib::sci::Matrix>().map(|m| sci_method(m, method, args))
        }
        "Error" => data.downcast_ref::<ayize_stdlib::error::Error>().map(|e| error_method(e, method, args)),
        "Context" => data.downcast_ref::<ayize_stdlib::context::Context>().map(|c| ctx_method(c, method, args)),
        "TcpStream" => sock_ref(data).map(|s| tcp_method(s.id(), method, args)),
        "TcpListener" => sock_ref(data).map(|s| tcp_listener_method(s.id(), method, args)),
        "UdpSocket" => sock_ref(data).map(|s| udp_method(s.id(), method, args)),
        "QTensor" => data
            .downcast_ref::<ayize_stdlib::quant::QTensor>()
            .map(|q| match method {
                "bytes" => Ok(Value::Int(q.bytes() as i64)),
                other => Err(crate::codes::err(Code::E0542, format!("QTensor has no method `{other}` (try bytes)"))),
            }),
        "Q4Tensor" => data
            .downcast_ref::<ayize_stdlib::quant::Q4Tensor>()
            .map(|q| match method {
                "bytes" => Ok(Value::Int(q.bytes() as i64)),
                other => Err(crate::codes::err(Code::E0542, format!("Q4Tensor has no method `{other}` (try bytes)"))),
            }),
        "Image" => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::image::Image>>()
            .map(|im| image_method(im, method, args)),
        "KvAttention" => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::kvcache::KvAttention>>()
            .map(|kv| kvcache_method(kv, method, args)),
        crate::router::TYPE => data.downcast_ref::<crate::router::RouterCell>().map(|cell| {
            let me = Value::Object { type_name: Rc::new(type_name.to_string()), data: data.clone() };
            crate::router::method(&me, cell, method, args)
        }),
        "Rng" => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::random::Rng>>()
            .map(|cell| rng_method(cell, method, args)),
        "TcpTransport" => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::transport::TcpTransport>>()
            .map(|cell| transport_method(cell, method, args)),
        #[cfg(feature = "mpi")]
        "MpiTransport" => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::mpi_transport::MpiTransport>>()
            .map(|cell| transport_method(cell, method, args)),
        "Tensor" => data
            .downcast_ref::<ayize_stdlib::linalg::Tensor>()
            .map(|t| tensor_method(t, method, args)),
        "Var" => data.downcast_ref::<ayize_stdlib::autograd::Var>().map(|v| var_method(v, method, args)),
        "Sgd" => data.downcast_ref::<ayize_stdlib::optim::Sgd>().map(|o| sgd_method(o, method, args)),
        "Adam" => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::optim::Adam>>()
            .map(|cell| adam_method(cell, method, args)),
        "CharTokenizer" => data
            .downcast_ref::<ayize_stdlib::tokenizer::CharTokenizer>()
            .map(|t| char_tok_method(t, method, args)),
        "Bpe" => data.downcast_ref::<ayize_stdlib::tokenizer::Bpe>().map(|t| bpe_method(t, method, args)),
        "Frame" => {
            data.downcast_ref::<ayize_stdlib::frame::Frame>().map(|f| frame_method(f, method, args))
        }
        "Column" => column_cells(data).map(|c| column_method(data, c, method, args)),
        "LazyColumn" => data.downcast_ref::<column::Expr>().map(|e| lazy_column_method(e, method, args)),
        "Lazy" => {
            data.downcast_ref::<ayize_stdlib::frame::Lazy>().map(|l| lazy_method(l, method, args))
        }
        "Gpt" => data.downcast_ref::<ayize_stdlib::gpt::Gpt>().map(|g| gpt_method(g, method, args)),
        "Llama" => data.downcast_ref::<ayize_stdlib::gpt::Llama>().map(|m| llama_method(m, method, args)),
        "HfBpe" => data.downcast_ref::<ayize_stdlib::bpe::Bpe>().map(|t| hf_bpe_method(t, method, args)),
        "Queue" => data.downcast_ref::<usize>().map(|id| queue_method(*id, method, args)),
        "BytesBuilder" => {
            data.downcast_ref::<crate::bytes::BuilderCell>().map(|b| crate::bytes::builder_method(b, method, args))
        }
        "BytesReader" => {
            data.downcast_ref::<crate::bytes::Reader>().map(|r| crate::bytes::reader_method(r, method, args))
        }
        "Iter" => Some(crate::fp::iter_method(data, method, args)),
        "Plot" => data.downcast_ref::<Plot>().map(|p| plot_method(p, method, args)),
        "Loader" => data.clone().downcast::<ayize_stdlib::loader::Loader>().ok().map(|l| loader_method(&l, method, args)),
        "Deque" => data.downcast_ref::<crate::ds::DequeCell>().map(|d| {
            let track = (method.starts_with("push") || method.starts_with("extend"))
                && args.iter().any(|a| crate::gc::tracks_in(data, a));
            let r = crate::ds::deque_method(d, method, args);
            gc_note_object(track, type_name, data);
            r
        }),
        "Heap" => data.downcast_ref::<crate::ds::HeapCell>().map(|h| {
            let track = method == "push" && args.iter().any(|a| crate::gc::tracks_in(data, a));
            let r = crate::ds::heap_method(h, method, args);
            gc_note_object(track, type_name, data);
            r
        }),
        // A mesma `Task` para o `spawn` (cooperativo) e o `spawn go` (thread do SO).
        "Task" => match data.downcast_ref::<crate::conc::SpawnTask>() {
            Some(t) => Some(t.method(method, args)),
            None => data.downcast_ref::<usize>().map(|id| task_method(*id, method, args)),
        },
        "Scope" => data.downcast_ref::<crate::conc::ScopeHandle>().map(|s| s.method(method, args)),
        #[cfg(feature = "sql")]
        "SqliteDb" => data.downcast_ref::<ayize_stdlib::sqlite::Db>().map(|db| sqlite_method(db, method, args)),
        #[cfg(feature = "sql")]
        "PgConn" => data.downcast_ref::<ayize_stdlib::postgres::Conn>().map(|c| pgconn_method(c, method, args)),
        #[cfg(feature = "sql")]
        "MyConn" => data.downcast_ref::<ayize_stdlib::mysql::Conn>().map(|c| myconn_method(c, method, args)),
        "Spm" => data.downcast_ref::<ayize_stdlib::spm::SpmTokenizer>().map(|t| spm_method(t, method, args)),
        "Classifier" => {
            data.downcast_ref::<ayize_stdlib::gpt::Classifier>().map(|c| classifier_method(c, method, args))
        }
        "Dataset" => data.downcast_ref::<AyizeDataset>().map(|d| dataset_method(d, method, args)),
        "Prompt" => data.downcast_ref::<AyizePrompt>().map(|p| prompt_method(p, method, args)),
        "ChatSession" => data
            .downcast_ref::<ayize_stdlib::gpt::ChatSession>()
            .map(|s| chat_session_method(s, method, args)),
        "KnowledgeBase" => data.downcast_ref::<AyizeKnowledgeBase>().map(|kb| kb_method(kb, method, args)),
        "RagChat" => data.downcast_ref::<AyizeRagChat>().map(|c| rag_chat_method(c, method, args)),
        "Agent" => data.downcast_ref::<AyizeAgent>().map(|a| agent_method(a, method, args)),
        "AgentTool"    => data.downcast_ref::<AgentTool>().map(|t| agent_tool_get(t, method)),
        // Test framework — Expectation chain e2e ProcessHandle
        "Expectation"    => data.downcast_ref::<AyizeExpectation>().map(|e| expect_method(e, method, args)),
        "Gen"            => data.downcast_ref::<AyizeGen>().map(|g| gen_method(g, method, args)),
        "ProcessHandle"  => data.downcast_ref::<AyizeProcess>().map(|p| process_method(p, method, args)),
        _ => None,
    }
}

/// Operadores sobre tensores: `a @ b` (matmul) e `a + b` (soma elemento-a-elemento).
/// Usado pelo `apply_binop` do interpretador. Devolve `Err` legível em mismatch de
/// forma (a tipagem gradual de shapes apanha-o em compile time quando anotado; aqui
/// é a rede de segurança em runtime).
/// O símbolo legível de um operador de tensor (para mensagens de erro).
fn tensor_op_sym(op: &ayize_parser::ast::BinOp) -> &'static str {
    use ayize_parser::ast::BinOp;
    match op {
        BinOp::MatMul => "@",
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        _ => "?",
    }
}

/// Operadores binários sobre tensores: `@` (matmul, n-d com difusão de lote) e
/// `+`/`-`/`*`/`/` (elemento-a-elemento com broadcasting NumPy). `Var` despacha
/// para o autograd (diferenciável, via `try_*` — shape incompatível é Err E0562,
/// nunca pânico); `Tensor` para o linalg. Antes deste alargamento só `@` e `+`
/// existiam — `t1 - t2` passava no typeck e morria com E0510 em runtime.
/// Trabalho de uma operação elemento-a-elemento (para [`crate::conc::heavy`]): o nº de elementos
/// do MAIOR operando (= o da saída, com broadcasting). Saturado: nunca dá a volta.
fn ewise_work(a: &[usize], b: &[usize]) -> usize {
    let n = |s: &[usize]| s.iter().fold(1usize, |acc, &d| acc.saturating_mul(d));
    n(a).max(n(b))
}

pub fn tensor_binop(op: &ayize_parser::ast::BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    use ayize_parser::ast::BinOp;
    use ayize_stdlib::{autograd as ag, linalg};
    let (Value::Object { data: ld, type_name: lt }, Value::Object { data: rd, type_name: rt }) = (l, r)
    else {
        return Err(format!("{}: tensor operator needs two tensors or Var, got {} and {}", Code::E0510.as_str(),
            crate::value::type_name(l),
            crate::value::type_name(r)
        ));
    };
    // `Var ⊗ Var` — autograd (diferenciável). `Var ⊗ Tensor` (qualquer ordem):
    // o Tensor sobe a folha CONSTANTE (`ag::Var::new` — ninguém a retém, sem
    // estado treinável residual) e segue o mesmo caminho `try_*` — é o que faz
    // `pred - target` funcionar sem exigir que o alvo seja um parâmetro.
    if lt.as_str() == "Var" || rt.as_str() == "Var" {
        let as_var = |name: &str, d: &std::rc::Rc<dyn std::any::Any>| -> Result<ag::Var, String> {
            match name {
                "Var" => d.downcast_ref::<ag::Var>().cloned().ok_or_else(|| {
                    crate::codes::err(Code::E0510, "corrupted Var object")
                }),
                "Tensor" => d
                    .downcast_ref::<linalg::Tensor>()
                    .map(|t| ag::Var::new(t.clone()))
                    .ok_or_else(|| crate::codes::err(Code::E0510, "corrupted Tensor object")),
                other => Err(crate::codes::err(Code::E0510,
                    format!("`{}` operator: expected Var or Tensor, got `{other}`", tensor_op_sym(op)))),
            }
        };
        let a = as_var(lt.as_str(), ld)?;
        let b = as_var(rt.as_str(), rd)?;
        let out = match op {
            BinOp::MatMul => {
                let work = matmul_macs(&a.shape(), &b.shape());
                crate::conc::heavy(work, || ag::try_matmul(&a, &b))?
            }
            // elemento-a-elemento: trabalho ≈ nº de elementos da saída (o maior operando, com
            // broadcasting); um tensor enorme também sai do token (`conc::heavy`).
            BinOp::Add => crate::conc::heavy(ewise_work(&a.shape(), &b.shape()), || ag::try_add(&a, &b))?,
            BinOp::Sub => crate::conc::heavy(ewise_work(&a.shape(), &b.shape()), || ag::try_sub(&a, &b))?,
            BinOp::Mul => crate::conc::heavy(ewise_work(&a.shape(), &b.shape()), || ag::try_mul(&a, &b))?,
            BinOp::Div => crate::conc::heavy(ewise_work(&a.shape(), &b.shape()), || ag::try_div(&a, &b))?,
            other => {
                return Err(crate::codes::err(Code::E0510,
                    format!("operator `{}` is not defined for Var tensors", tensor_op_sym(other))))
            }
        };
        return Ok(obj("Var", out));
    }
    // `Tensor ⊗ Tensor` — caminho linalg (não diferenciável).
    let (Some(a), Some(b)) =
        (ld.downcast_ref::<linalg::Tensor>(), rd.downcast_ref::<linalg::Tensor>())
    else {
        return Err(crate::codes::err(Code::E0510, "tensor operator needs two tensors or Var"));
    };
    let out = match op {
        BinOp::MatMul => crate::conc::heavy(matmul_macs(&a.shape, &b.shape), || linalg::matmul(a, b)),
        BinOp::Add => crate::conc::heavy(ewise_work(&a.shape, &b.shape), || linalg::ewise(a, b, |x, y| x + y)),
        BinOp::Sub => crate::conc::heavy(ewise_work(&a.shape, &b.shape), || linalg::ewise(a, b, |x, y| x - y)),
        BinOp::Mul => crate::conc::heavy(ewise_work(&a.shape, &b.shape), || linalg::ewise(a, b, |x, y| x * y)),
        // Divisão elemento-a-elemento segue IEEE-754 (x/0 → ±inf/NaN, semântica
        // NumPy): num tensor a divisão é DADOS, não controlo de fluxo — ao
        // contrário da divisão escalar int, que continua E0501. Ver doc/index.html.
        BinOp::Div => crate::conc::heavy(ewise_work(&a.shape, &b.shape), || linalg::ewise(a, b, |x, y| x / y)),
        other => {
            return Err(crate::codes::err(Code::E0510,
                format!("operator `{}` is not defined for tensors", tensor_op_sym(other))))
        }
    };
    out.map(|t| obj("Tensor", t))
}

/// Trabalho estimado (MACs) de `a @ b` com estas formas — só para decidir se o matmul
/// corre fora do token do escalonador ([`crate::conc::heavy`]). `[m,k] @ [k,n]` = m·k·n;
/// n-d: o maior dos dois lados (o lote difunde). Saturante: formas absurdas não
/// fazem overflow (a validação das formas é do próprio matmul).
fn matmul_macs(sa: &[usize], sb: &[usize]) -> usize {
    let numel = |s: &[usize]| s.iter().fold(1usize, |acc, &d| acc.saturating_mul(d));
    let n = sb.last().copied().unwrap_or(1);
    let m = if sa.len() >= 2 { sa[sa.len() - 2] } else { 1 };
    numel(sa).saturating_mul(n).max(numel(sb).saturating_mul(m))
}

/// Promoção escalar ⊗ tensor: o escalar (`Int`/`Float`) torna-se um tensor rank-0
/// e difunde pelas regras NumPy (a maquinaria de broadcast do `ewise`/`try_*` já
/// trata o rank-0). A ORDEM importa para `-` e `/` — ambos os lados são explícitos.
/// Para `Var`, o escalar entra como folha constante (ninguém a retém → sem estado
/// treinável residual).
pub fn tensor_scalar_binop(op: &ayize_parser::ast::BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    use ayize_parser::ast::BinOp;
    use ayize_stdlib::{autograd as ag, linalg};
    if matches!(op, BinOp::MatMul) {
        return Err(crate::codes::err(Code::E0510, "`@` needs two tensors (a scalar cannot matmul)"));
    }
    let (scalar, tv, scalar_left) = match (l, r) {
        (Value::Int(n), t @ Value::Object { .. }) => (*n as f64, t, true),
        (Value::Float(x), t @ Value::Object { .. }) => (*x, t, true),
        (t @ Value::Object { .. }, Value::Int(n)) => (*n as f64, t, false),
        (t @ Value::Object { .. }, Value::Float(x)) => (*x, t, false),
        _ => {
            return Err(crate::codes::err(Code::E0510,
                format!("operator `{}` needs a tensor and a number", tensor_op_sym(op))))
        }
    };
    let Value::Object { type_name, data } = tv else { unreachable!("guarded above") };
    let s_t = linalg::Tensor { shape: vec![], data: vec![scalar] };
    match type_name.as_str() {
        "Tensor" => {
            let Some(t) = data.downcast_ref::<linalg::Tensor>() else {
                return Err(crate::codes::err(Code::E0510, "corrupted Tensor object"));
            };
            let (a, b) = if scalar_left { (&s_t, t) } else { (t, &s_t) };
            let out = match op {
                BinOp::Add => crate::conc::heavy(t.data.len(), || linalg::ewise(a, b, |x, y| x + y)),
                BinOp::Sub => crate::conc::heavy(t.data.len(), || linalg::ewise(a, b, |x, y| x - y)),
                BinOp::Mul => crate::conc::heavy(t.data.len(), || linalg::ewise(a, b, |x, y| x * y)),
                BinOp::Div => crate::conc::heavy(t.data.len(), || linalg::ewise(a, b, |x, y| x / y)),
                other => {
                    return Err(crate::codes::err(Code::E0510,
                        format!("operator `{}` is not defined for tensors", tensor_op_sym(other))))
                }
            };
            out.map(|t| obj("Tensor", t))
        }
        "Var" => {
            let Some(v) = data.downcast_ref::<ag::Var>() else {
                return Err(crate::codes::err(Code::E0510, "corrupted Var object"));
            };
            let s_v = ag::Var::new(s_t);
            let (a, b) = if scalar_left { (&s_v, v) } else { (v, &s_v) };
            let out = match op {
                BinOp::Add => crate::conc::heavy(ewise_work(&v.shape(), &[]), || ag::try_add(a, b))?,
                BinOp::Sub => crate::conc::heavy(ewise_work(&v.shape(), &[]), || ag::try_sub(a, b))?,
                BinOp::Mul => crate::conc::heavy(ewise_work(&v.shape(), &[]), || ag::try_mul(a, b))?,
                BinOp::Div => crate::conc::heavy(ewise_work(&v.shape(), &[]), || ag::try_div(a, b))?,
                other => {
                    return Err(crate::codes::err(Code::E0510,
                        format!("operator `{}` is not defined for Var tensors", tensor_op_sym(other))))
                }
            };
            Ok(obj("Var", out))
        }
        other => Err(crate::codes::err(Code::E0510,
            format!("operator `{}` needs a tensor and a number, got `{other}`", tensor_op_sym(op)))),
    }
}

/// Negação unária de um tensor/Var: `-t` = `map_unary(t, -x)`; para `Var`,
/// `scale(v, -1)` (diferenciável). Antes, `-t` passava no typeck e caía em E0511.
pub fn tensor_neg(v: &Value) -> Result<Value, String> {
    use ayize_stdlib::{autograd as ag, linalg};
    let Value::Object { type_name, data } = v else {
        return Err(crate::codes::err(Code::E0511, "cannot negate: not a tensor"));
    };
    match type_name.as_str() {
        "Tensor" => match data.downcast_ref::<linalg::Tensor>() {
            Some(t) => Ok(obj("Tensor", linalg::map_unary(t, |x| -x))),
            None => Err(crate::codes::err(Code::E0511, "corrupted Tensor object")),
        },
        "Var" => match data.downcast_ref::<ag::Var>() {
            Some(v) => Ok(obj("Var", ag::scale(v, -1.0))),
            None => Err(crate::codes::err(Code::E0511, "corrupted Var object")),
        },
        other => Err(crate::codes::err(Code::E0511,
            format!("cannot negate (`-`) a value of type `{other}`"))),
    }
}

/// Embrulha um valor Rust opaco (ex.: `Duration`) num `Value::Object`.
fn obj<T: std::any::Any>(type_name: &str, value: T) -> Value {
    Value::Object { type_name: Rc::new(type_name.to_string()), data: Rc::new(value) }
}

/// Constrói um `Value::Module` a partir de pares (nome, função nativa falível).
/// `runtime.gc()` — recolhe agora os ciclos inalcançáveis desta tarefa; devolve quantos
/// contentores libertou (AEP-0032). Com `AYIZE_GC=0` não há candidatos e devolve 0.
fn runtime_gc(args: &[Value]) -> Result<Value, String> {
    if !args.is_empty() {
        return Err(crate::codes::err(Code::E0546, "`runtime.gc` takes no arguments"));
    }
    Ok(Value::Int(crate::gc::collect() as i64))
}

/// `runtime.stats()` — as métricas do processo num mapa (`stats.rs` define-as).
fn runtime_stats(args: &[Value]) -> Result<Value, String> {
    if !args.is_empty() {
        return Err(crate::codes::err(Code::E0546, "`runtime.stats` takes no arguments"));
    }
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(crate::stats::map()))))
}

/// `runtime.prometheus()` — as mesmas métricas no formato de texto do Prometheus.
fn runtime_prometheus(args: &[Value]) -> Result<Value, String> {
    if !args.is_empty() {
        return Err(crate::codes::err(Code::E0546, "`runtime.prometheus` takes no arguments"));
    }
    Ok(Value::Str(Rc::new(crate::stats::prometheus())))
}

fn module(name: &str, items: &[(&str, NativeFnPtr)]) -> Value {
    let map: HashMap<String, Value> =
        items.iter().map(|(k, f)| (k.to_string(), Value::NativeFn(*f))).collect();
    Value::Module { name: Rc::new(name.to_string()), items: Rc::new(map) }
}

// ── Helpers de conversão Value → Rust ───────────────────────────────────────

fn as_str<'a>(v: &'a Value, what: &str) -> Result<&'a str, String> {
    match v {
        Value::Str(s) => Ok(s.as_str()),
        other => Err(format!("{}: expected a string for {what}, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
    }
}

fn as_int(v: &Value, what: &str) -> Result<i64, String> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(format!("{}: expected an integer for {what}, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
    }
}

/// Um argumento inteiro que tem de ser **≥ 0** (contagem/índice): erra (E0534) em vez de
/// silenciar um negativo com `.max(0)`.
fn req_count(args: &[Value], i: usize, what: &str) -> Result<usize, String> {
    let v = args.get(i).ok_or_else(|| crate::codes::err(Code::E0533, format!("missing {what}")))?;
    let n = as_int(v, what)?;
    if n < 0 {
        return Err(crate::codes::err(Code::E0534, format!("{what} must be >= 0")));
    }
    Ok(n as usize)
}

/// Aceita `Int` ou `Float` como `f64` (conveniência para args numéricos).
fn as_float(args: &[Value], i: usize, what: &str) -> Result<f64, String> {
    match args.get(i) {
        Some(Value::Float(x)) => Ok(*x),
        Some(Value::Int(n)) => Ok(*n as f64),
        Some(other) => Err(format!("{}: expected a number for {what}, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
        None => Err(format!("{}: {what} is missing an argument", Code::E0533.as_str())),
    }
}

// ── Helpers de named arguments (v0.2/v0.3 AI-native) ─────────────────────────

/// Separa os argumentos posicionais do envelope de kwargs (`Value::KwArgs`) que o
/// interpretador sintetiza para chamadas com argumentos nomeados (`f(a, x: 1)`).
pub(crate) fn extract_kwargs(args: &[Value]) -> (&[Value], std::collections::HashMap<String, Value>) {
    match args.last() {
        Some(Value::KwArgs(kw)) => {
            let map: std::collections::HashMap<String, Value> =
                kw.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            (&args[..args.len() - 1], map)
        }
        _ => (args, std::collections::HashMap::new()),
    }
}

/// Valida que os named args recebidos estão TODOS em `allowed` — o par nativo do
/// E0581 das closures: sem isto, um typo num kwarg OPCIONAL (`sede:` por `seed:`)
/// era aceite em silêncio e a função corria com o default.
fn kw_check(
    kw: &std::collections::HashMap<String, Value>,
    allowed: &[&str],
    what: &str,
) -> Result<(), String> {
    for k in kw.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "{}: `{what}` has no parameter `{k}` (parameters: {})",
                Code::E0581.as_str(),
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

/// Lê um inteiro **> 0** dos kwargs (`key:`) ou, em falta, da posição posicional `pos`.
fn kw_int(
    kw: &std::collections::HashMap<String, Value>,
    key: &str,
    args: &[Value],
    pos: usize,
    ctx: &str,
) -> Result<usize, String> {
    let v = if let Some(v) = kw.get(key) {
        v.clone()
    } else if let Some(v) = args.get(pos) {
        v.clone()
    } else {
        return Err(crate::codes::err(Code::E0533, format!("{ctx}: missing `{key}`")));
    };
    let n = as_int(&v, key)?;
    if n <= 0 {
        return Err(crate::codes::err(Code::E0534, format!("{ctx}: `{key}` must be > 0, got {n}")));
    }
    Ok(n as usize)
}

/// Lê um número (Int ou Float) dos kwargs (`key:`) ou da posição `pos`, com `default`
/// opcional. Falha (E0531) se o valor existir mas não for numérico.
fn kw_float(
    kw: &std::collections::HashMap<String, Value>,
    key: &str,
    args: &[Value],
    pos: usize,
    default: Option<f64>,
    ctx: &str,
) -> Result<f64, String> {
    if let Some(v) = kw.get(key) {
        return Ok(match v {
            Value::Float(f) => *f,
            Value::Int(n) => *n as f64,
            _ => return Err(crate::codes::err(Code::E0531, format!("{ctx}: `{key}` must be a number"))),
        });
    }
    if let Some(v) = args.get(pos) {
        return Ok(match v {
            Value::Float(f) => *f,
            Value::Int(n) => *n as f64,
            _ => return Err(crate::codes::err(Code::E0531, format!("{ctx}: `{key}` must be a number"))),
        });
    }
    default.ok_or_else(|| crate::codes::err(Code::E0533, format!("{ctx}: missing `{key}`")))
}

/// A taxa de aprendizagem de um treino na forma posicional: finita e > 0.
fn train_lr(lr: f64, ctx: &str) -> Result<f64, String> {
    ayize_parser::train::check_lr(lr).map_err(|e| crate::codes::err(Code::E0534, format!("{ctx}: {e}")))?;
    Ok(lr)
}

/// Os passos de um treino na forma posicional: >= 1. Com 0 passos devolvia loss 0.0 sem treinar.
fn train_steps(args: &[Value], i: usize, ctx: &str) -> Result<usize, String> {
    match req_count(args, i, "steps")? {
        0 => Err(crate::codes::err(Code::E0534, format!("{ctx}: `steps` must be > 0, got 0"))),
        n => Ok(n),
    }
}

/// O corpus de um treino next-token: ids do vocabulário, e pelo menos dois (um token e o seguinte,
/// que é o alvo). Com menos não há nada a prever, e o treino devolvia loss 0.0 sem treinar.
fn check_corpus(ids: &[usize], vocab: usize, ctx: &str) -> Result<(), String> {
    if ids.len() < 2 {
        return Err(crate::codes::err(Code::E0534, format!(
            "{ctx}: `data` needs at least 2 token ids (a token and the next one to predict), got {}: \
             pass a longer sequence",
            ids.len()
        )));
    }
    check_vocab(ids, vocab, ctx)
}

/// Constrói um `Value::Struct` com `type_name` e os campos dados (resultados tipados:
/// `TrainResult`, `GenerationResult`, `LoRAConfig`, ...).
pub(crate) fn make_struct(type_name: &str, fields: Vec<(&str, Value)>) -> Value {
    let mut map = std::collections::HashMap::new();
    for (k, v) in fields {
        map.insert(k.to_string(), v);
    }
    Value::Struct {
        type_name: Rc::new(type_name.to_string()),
        fields: Rc::new(std::cell::RefCell::new(map)),
    }
}

/// Embrulha um valor num `Ok(...)` da Ayize (para o `?` no `.az`).
fn ok(v: Value) -> Value {
    Value::Result(true, Rc::new(v))
}
/// Embrulha uma mensagem num `Err(...)` da Ayize (erro recuperável, ex.: I/O).
fn err(msg: impl Into<String>) -> Value {
    Value::Result(false, Rc::new(Value::Str(Rc::new(msg.into()))))
}
/// Converte um `Result<Value, String>` interno num `Value::Result` da Ayize (`?`-ável).
/// Usado nos loaders/savers de pesos externos (checkpoint/gguf/onnx/gpt.load): uma
/// falha de I/O ou um ficheiro incompatível é um erro-como-valor, não um raise.
fn as_result(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => ok(v),
        Err(e) => err(e),
    }
}

/// Extrai uma lista de campos `[(k, v), ...]` (tuplos de duas strings).
fn as_fields(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let Some(v) = v else { return Ok(Vec::new()) };
    match v {
        Value::List(xs) => {
            let mut out = Vec::new();
            for item in xs.borrow().iter() {
                match item {
                    Value::Tuple(t) if t.len() == 2 => {
                        out.push((as_str(&t[0], "field key")?.to_string(), as_str(&t[1], "field value")?.to_string()));
                    }
                    _ => return Err(crate::codes::err(Code::E0531, "log fields must be a list of (key, value) string tuples")),
                }
            }
            Ok(out)
        }
        other => Err(format!("{}: log fields must be a list, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
    }
}

// ── log ─────────────────────────────────────────────────────────────────────

fn emit(level: ayize_stdlib::log::Level, args: &[Value]) -> Result<Value, String> {
    if args.is_empty() {
        return Err(crate::codes::err(Code::E0533, "log expects a message"));
    }
    let msg = as_str(&args[0], "log message")?;
    let fields = as_fields(args.get(1))?;
    let refs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    ayize_stdlib::log::log(level, msg, &refs);
    Ok(Value::Nil)
}

/// `__fmt.format(v, spec)`: o `"${v:spec}"` compilado (AEP-0048, §1).
fn fmt_format(args: &[Value]) -> Result<Value, String> {
    let [v, Value::Str(raw)] = args else {
        return Err(crate::codes::err(Code::E0533, "__fmt.format(value, spec)"));
    };
    let spec = ayize_parser::fmtspec::parse(raw)
        .map_err(|(_, why)| crate::codes::err(Code::E0562, format!("invalid format `{raw}`: {why}")))?;
    crate::value::format_with(v, &spec).map(|s| Value::Str(Rc::new(s))).map_err(|m| crate::codes::err(Code::E0531, m))
}

fn log_info(args: &[Value]) -> Result<Value, String> {
    emit(ayize_stdlib::log::Level::Info, args)
}
fn log_warn(args: &[Value]) -> Result<Value, String> {
    emit(ayize_stdlib::log::Level::Warn, args)
}
fn log_error(args: &[Value]) -> Result<Value, String> {
    emit(ayize_stdlib::log::Level::Error, args)
}

// ── crypto (CSPRNG do SO) — funções falíveis → devolvem Ok/Err da Ayize ──────

fn need_count(args: &[Value], what: &str) -> Result<usize, String> {
    let n = as_int(args.first().ok_or_else(|| format!("{}: {what} expects a count", Code::E0533.as_str()))?, what)?;
    if n < 0 {
        return Err(format!("{}: {what} count must be non-negative", Code::E0534.as_str()));
    }
    Ok(n as usize)
}

fn crypto_rand_bytes(args: &[Value]) -> Result<Value, String> {
    let n = need_count(args, "rand_bytes")?;
    Ok(match ayize_stdlib::crypto::rand_bytes(n) {
        Ok(bytes) => ok(Value::list(
            bytes.into_iter().map(|b| Value::Int(b as i64)).collect(),
        )),
        Err(e) => err(format!("crypto.rand_bytes failed: {e}")),
    })
}

fn crypto_rand_u64(_args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::crypto::rand_u64() {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(format!("crypto.rand_u64 failed: {e}")),
    })
}

fn crypto_rand_below(args: &[Value]) -> Result<Value, String> {
    let max = need_count(args, "rand_below")?;
    if max == 0 {
        return Ok(err("crypto.rand_below: bound must be > 0"));
    }
    Ok(match ayize_stdlib::crypto::rand_below(max as u64) {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(format!("crypto.rand_below failed: {e}")),
    })
}

fn crypto_token_hex(args: &[Value]) -> Result<Value, String> {
    let n = need_count(args, "token_hex")?;
    Ok(match ayize_stdlib::crypto::token_hex(n) {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("crypto.token_hex failed: {e}")),
    })
}

// ── hash (SHA-256) ───────────────────────────────────────────────────────────

/// Um argumento de bytes: `bytes` (emprestado, sem cópia) ou uma lista de inteiros `0..=255`.
pub(crate) fn as_bytes(v: Option<&Value>) -> Result<std::borrow::Cow<'_, [u8]>, String> {
    match v {
        Some(Value::Bytes(b)) => Ok(std::borrow::Cow::Borrowed(b)),
        Some(Value::List(xs)) => {
            let mut out = Vec::with_capacity(xs.borrow().len());
            for item in xs.borrow().iter() {
                let n = as_int(item, "byte")?;
                if !(0..=255).contains(&n) {
                    return Err(format!("{}: byte out of range (0..=255): {n}", Code::E0534.as_str()));
                }
                out.push(n as u8);
            }
            Ok(out.into())
        }
        Some(other) => Err(format!("{}: expected bytes or a list of ints 0..=255, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
        None => Err(crate::codes::err(Code::E0531, "expected a bytes argument")),
    }
}

fn hash_sha256_hex(args: &[Value]) -> Result<Value, String> {
    let bytes = as_bytes(args.first())?;
    Ok(Value::Str(Rc::new(ayize_stdlib::hash::sha256_hex(&bytes))))
}

fn hash_sha256(args: &[Value]) -> Result<Value, String> {
    let bytes = as_bytes(args.first())?;
    Ok(byte_array_value(&ayize_stdlib::hash::sha256(&bytes)))
}
fn hash_sha512_hex(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::hash::sha512_hex(&as_bytes(args.first())?))))
}
fn hash_sha512(args: &[Value]) -> Result<Value, String> {
    Ok(byte_array_value(&ayize_stdlib::hash::sha512(&as_bytes(args.first())?)))
}
fn hash_hmac_sha256_hex(args: &[Value]) -> Result<Value, String> {
    let key = as_bytes(args.first())?;
    let msg = as_bytes(args.get(1))?;
    Ok(Value::Str(Rc::new(ayize_stdlib::hash::hmac_sha256_hex(&key, &msg))))
}
fn hash_hmac_sha256(args: &[Value]) -> Result<Value, String> {
    let key = as_bytes(args.first())?;
    let msg = as_bytes(args.get(1))?;
    Ok(byte_array_value(&ayize_stdlib::hash::hmac_sha256(&key, &msg)))
}
fn byte_array_value(b: &[u8]) -> Value {
    Value::list(b.iter().map(|x| Value::Int(*x as i64)).collect())
}

// ── encoding (base64/hex/url) ────────────────────────────────────────────────
fn enc_b64_encode(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::encoding::base64_encode(&as_bytes(args.first())?))))
}
fn enc_b64_decode(args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::encoding::base64_decode(arg_str(args, 0, "base64_decode")?.as_str()) {
        Ok(b) => ok(byte_array_value(&b)),
        Err(e) => err(e),
    })
}
fn enc_hex_encode(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::encoding::hex_encode(&as_bytes(args.first())?))))
}
fn enc_hex_decode(args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::encoding::hex_decode(arg_str(args, 0, "hex_decode")?.as_str()) {
        Ok(b) => ok(byte_array_value(&b)),
        Err(e) => err(e),
    })
}
fn enc_url_encode(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::encoding::url_encode(arg_str(args, 0, "url_encode")?.as_str()))))
}
fn enc_url_decode(args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::encoding::url_decode(arg_str(args, 0, "url_decode")?.as_str()) {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(e),
    })
}

// ── path (manipulação de caminhos, puro) ─────────────────────────────────────

fn arg_str(args: &[Value], i: usize, method: &str) -> Result<String, String> {
    Ok(as_str(args.get(i).ok_or_else(|| format!("{}: {method} is missing an argument", Code::E0533.as_str()))?, method)?.to_string())
}

/// `Option<String>` da stdlib → `Str` ou `nil` na Ayize.
fn opt_str(o: Option<String>) -> Value {
    match o {
        Some(s) => Value::Str(Rc::new(s)),
        None => Value::Nil,
    }
}

/// Recusa os argumentos que SOBRAM numa função de módulo: `path.join("a", "b", "c")` dava `a/b` sem
/// dizer que ignorou o `c`. Os que faltam já dão erro ao serem lidos.
fn at_most(args: &[Value], max: usize, what: &str) -> Result<(), String> {
    if args.len() > max {
        let s = if max == 1 { "" } else { "s" };
        return Err(crate::codes::err(Code::E0581, format!("{what} takes {max} argument{s}, got {}", args.len())));
    }
    Ok(())
}

fn path_join(args: &[Value]) -> Result<Value, String> {
    at_most(args, 2, "path.join")?;
    Ok(Value::Str(Rc::new(ayize_stdlib::path::join(&arg_str(args, 0, "join")?, &arg_str(args, 1, "join")?))))
}
fn path_parent(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "path.parent")?;
    Ok(opt_str(ayize_stdlib::path::parent(&arg_str(args, 0, "parent")?)))
}
fn path_basename(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "path.basename")?;
    Ok(opt_str(ayize_stdlib::path::basename(&arg_str(args, 0, "basename")?)))
}
fn path_ext(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "path.ext")?;
    Ok(opt_str(ayize_stdlib::path::ext(&arg_str(args, 0, "ext")?)))
}
fn path_stem(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "path.stem")?;
    Ok(opt_str(ayize_stdlib::path::stem(&arg_str(args, 0, "stem")?)))
}
fn path_is_absolute(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "path.is_absolute")?;
    Ok(Value::Bool(ayize_stdlib::path::is_absolute(&arg_str(args, 0, "is_absolute")?)))
}

// ── time (durações, cronómetro, hora UNIX) — com objetos opacos ──────────────

/// Constrói o módulo `time` com sub-namespaces `Duration`/`Stopwatch`/`Instant`.
fn time_module() -> Value {
    let mut items: HashMap<String, Value> = HashMap::new();
    items.insert("unix_secs".to_string(), Value::NativeFn(time_unix_secs));
    items.insert("unix_millis".to_string(), Value::NativeFn(time_unix_millis));
    items.insert("sleep".to_string(), Value::NativeFn(time_sleep));
    items.insert("after".to_string(), Value::NativeFn(time_after));
    items.insert("tick".to_string(), Value::NativeFn(time_tick));
    items.insert("civil".to_string(), Value::NativeFn(time_civil));
    items.insert("timestamp".to_string(), Value::NativeFn(time_timestamp));
    items.insert("iso8601".to_string(), Value::NativeFn(time_iso8601));
    items.insert("parse".to_string(), Value::NativeFn(time_parse));
    items.insert(
        "Duration".to_string(),
        module(
            "Duration",
            &[
                ("from_secs", dur_from_secs),
                ("from_millis", dur_from_millis),
                ("from_micros", dur_from_micros),
                ("from_nanos", dur_from_nanos),
            ],
        ),
    );
    items.insert("Stopwatch".to_string(), module("Stopwatch", &[("start", sw_start)]));
    items.insert("Instant".to_string(), module("Instant", &[("now", inst_now)]));
    Value::Module { name: Rc::new("time".to_string()), items: Rc::new(items) }
}

fn time_unix_secs(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Int(ayize_stdlib::time::unix_secs() as i64))
}
fn time_unix_millis(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Int(ayize_stdlib::time::unix_millis() as i64))
}
fn time_sleep(args: &[Value]) -> Result<Value, String> {
    let secs = as_float(args, 0, "sleep")?;
    crate::conc::sleep(ayize_stdlib::time::sleep_duration(secs)?)?;
    Ok(Value::Nil)
}
/// `time.after(secs)` → canal que recebe, uma vez, os segundos que passaram (ver
/// [`crate::conc::time_after`]). `secs` é um número >= 0 (como no `time.sleep`) ou um `Duration`.
fn time_after(args: &[Value]) -> Result<Value, String> {
    crate::conc::time_after(timer_secs(args, "after")?)
}
/// `time.tick(secs)` → canal que recebe de `secs` em `secs` (ver [`crate::conc::time_tick`]).
fn time_tick(args: &[Value]) -> Result<Value, String> {
    let every = timer_secs(args, "tick")?;
    // Zero ocupava a thread dos temporizadores sem parar.
    if every < std::time::Duration::from_millis(1) {
        return Err(crate::codes::err(Code::E0534, "time.tick: the interval must be at least 1 ms"));
    }
    crate::conc::time_tick(every)
}
/// O intervalo de um temporizador: segundos >= 0, ou um `Duration`.
fn timer_secs(args: &[Value], who: &str) -> Result<std::time::Duration, String> {
    Ok(match args.first() {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Duration" => {
            data.downcast_ref::<ayize_stdlib::time::Duration>().map(|d| d.as_std()).ok_or_else(|| crate::codes::err(Code::E0531, format!("time.{who}: corrupt Duration")))?
        }
        _ => {
            let secs = as_float(args, 0, who)?;
            if !secs.is_finite() || secs < 0.0 {
                return Err(crate::codes::err(Code::E0534, format!("time.{who}: seconds must be a finite number >= 0, got {secs}")));
            }
            std::time::Duration::from_secs_f64(secs.min(1e9))
        }
    })
}
fn time_civil(args: &[Value]) -> Result<Value, String> {
    let unix = as_int(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "civil expects a unix timestamp"))?, "civil")?;
    let (y, mo, d, h, mi, s, wd) = ayize_stdlib::time::civil(unix);
    let entries = vec![
        ("year".to_string(), Value::Int(y)),
        ("month".to_string(), Value::Int(mo as i64)),
        ("day".to_string(), Value::Int(d as i64)),
        ("hour".to_string(), Value::Int(h as i64)),
        ("minute".to_string(), Value::Int(mi as i64)),
        ("second".to_string(), Value::Int(s as i64)),
        ("weekday".to_string(), Value::Int(wd as i64)),
    ];
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(entries.into()))))
}
fn time_timestamp(args: &[Value]) -> Result<Value, String> {
    let g = |i: usize, what: &str| -> Result<i64, String> {
        as_int(args.get(i).ok_or_else(|| crate::codes::err(Code::E0533, format!("timestamp expects {what}")))?, what)
    };
    // validado: antes os campos eram convertidos com `as u32` (um `-1` virava 4294967295).
    let ts = ayize_stdlib::time::try_timestamp(
        g(0, "year")?, g(1, "month")?, g(2, "day")?,
        args.get(3).map(|_| g(3, "hour")).transpose()?.unwrap_or(0),
        args.get(4).map(|_| g(4, "minute")).transpose()?.unwrap_or(0),
        args.get(5).map(|_| g(5, "second")).transpose()?.unwrap_or(0),
    )
    .map_err(|e| crate::codes::err(Code::E0534, e))?;
    Ok(Value::Int(ts))
}
fn time_iso8601(args: &[Value]) -> Result<Value, String> {
    let unix = as_int(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "iso8601 expects a unix timestamp"))?, "iso8601")?;
    Ok(Value::Str(Rc::new(ayize_stdlib::time::iso8601(unix))))
}

/// `time.parse(s, layout?)`: um texto que não é uma data é um `Err`; um formato inválido é um erro.
fn time_parse(args: &[Value]) -> Result<Value, String> {
    let s = arg_str(args, 0, "parse")?;
    let r = time_layout(args, 1, "parse")?.parse(&s);
    let r = r.map(|t| obj("Timestamp", Timestamp(t))).map_err(|why| {
        let hint = if args.len() < 2 && why.contains("expected") { "\n  hint: say how it is written: time.parse(s, \"%d/%m/%Y\")" } else { "" };
        Value::Str(Rc::new(crate::codes::err(Code::E0563, format!("time.parse: `{s}` is not a date in this format: {why}{hint}"))))
    });
    Ok(match r {
        Ok(v) => Value::Result(true, Rc::new(v)),
        Err(e) => Value::Result(false, Rc::new(e)),
    })
}

/// O formato opcional no argumento `i`.
fn time_layout(args: &[Value], i: usize, what: &str) -> Result<Layout, String> {
    if args.len() <= i {
        return Ok(Layout::Rfc3339);
    }
    Layout::new(&arg_str(args, i, what)?)
}

/// O `Timestamp` de um valor, se o for.
pub(crate) fn timestamp(v: &Value) -> Option<Timestamp> {
    match v {
        Value::Object { data, .. } => data.downcast_ref::<Timestamp>().copied(),
        _ => None,
    }
}

fn timestamp_method(t: Timestamp, method: &str, args: &[Value]) -> Result<Value, String> {
    use ayize_stdlib::time::Duration;
    match method {
        "format" => Ok(Value::Str(Rc::new(time_layout(args, 0, "format")?.format(t.0)))),
        "unix_nanos" => Ok(Value::Int(t.0)),
        "civil" => {
            let Value::Map(m) = time_civil(&[Value::Int(t.0.div_euclid(1_000_000_000))])? else {
                return Err(crate::codes::err(Code::E0531, "civil: expected a map"));
            };
            m.borrow_mut().push(("nanos".to_string(), Value::Int(t.0.rem_euclid(1_000_000_000))));
            Ok(Value::Map(m))
        }
        "add" => {
            let sum = i64::try_from(arg_duration(args, 0, "add")?.nanos()).ok().and_then(|d| t.0.checked_add(d));
            let sum = sum.ok_or_else(|| crate::codes::err(Code::E0534, "add: the result is after 2262-04-11, the last date a Timestamp holds"))?;
            Ok(obj("Timestamp", Timestamp(sum)))
        }
        // Um `Duration` não tem sinal.
        "sub" => {
            let o = args.first().and_then(timestamp).ok_or_else(|| crate::codes::err(Code::E0531, "`sub` expects a Timestamp"))?;
            let d = u64::try_from(t.0 as i128 - o.0 as i128).map_err(|_| {
                crate::codes::err(Code::E0534, "sub: the other Timestamp is later, and a Duration cannot be negative\n  hint: swap them, or subtract their .unix_nanos()")
            })?;
            Ok(obj("Duration", Duration::from_nanos(d)))
        }
        _ => Err(crate::codes::err(Code::E0542, format!("Timestamp has no method `{method}`"))),
    }
}

fn dur_from_secs(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Duration", ayize_stdlib::time::Duration::from_secs(need_count(args, "from_secs")? as u64)))
}
fn dur_from_millis(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Duration", ayize_stdlib::time::Duration::from_millis(need_count(args, "from_millis")? as u64)))
}
fn dur_from_micros(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Duration", ayize_stdlib::time::Duration::from_micros(need_count(args, "from_micros")? as u64)))
}
fn dur_from_nanos(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Duration", ayize_stdlib::time::Duration::from_nanos(need_count(args, "from_nanos")? as u64)))
}
fn sw_start(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Stopwatch", ayize_stdlib::time::Stopwatch::start()))
}
fn inst_now(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Instant", ayize_stdlib::time::now()))
}

/// Extrai um `Duration` de um argumento `Value::Object`.
fn arg_duration(args: &[Value], i: usize, method: &str) -> Result<ayize_stdlib::time::Duration, String> {
    match args.get(i) {
        Some(Value::Object { data, .. }) => data
            .downcast_ref::<ayize_stdlib::time::Duration>()
            .copied()
            .ok_or_else(|| format!("{}: `{method}` expects a Duration", Code::E0531.as_str())),
        _ => Err(format!("{}: `{method}` expects a Duration argument", Code::E0531.as_str())),
    }
}

fn duration_method(d: &ayize_stdlib::time::Duration, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "millis" => Ok(Value::Int(d.millis() as i64)),
        "micros" => Ok(Value::Int(d.micros() as i64)),
        "nanos" => Ok(Value::Int(d.nanos() as i64)),
        "secs_f64" => Ok(Value::Float(d.secs_f64())),
        "add" => Ok(obj("Duration", d.add(arg_duration(args, 0, "add")?))),
        _ => Err(format!("Duration has no method `{method}`")),
    }
}

fn stopwatch_method(sw: &ayize_stdlib::time::Stopwatch, method: &str, _args: &[Value]) -> Result<Value, String> {
    match method {
        "elapsed" => Ok(obj("Duration", sw.elapsed())),
        _ => Err(format!("Stopwatch has no method `{method}`")),
    }
}

fn instant_method(i: &ayize_stdlib::time::Instant, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "elapsed" => Ok(obj("Duration", i.elapsed())),
        "since" => match args.first() {
            Some(Value::Object { data, .. }) => data
                .downcast_ref::<ayize_stdlib::time::Instant>()
                .map(|earlier| obj("Duration", i.since(*earlier)))
                .ok_or_else(|| crate::codes::err(Code::E0531, "`since` expects an Instant")),
            _ => Err(crate::codes::err(Code::E0531, "`since` expects an Instant argument")),
        },
        _ => Err(format!("Instant has no method `{method}`")),
    }
}

// ── regex (motor estilo Thompson, objeto opaco) ──────────────────────────────

/// `regex.new(pat)` — compila um padrão; devolve `Ok(Regex)` ou `Err(msg)`.
// ── complex: números complexos + DFT (Parte 15) ─────────────────────────────
use ayize_stdlib::complex::Complex;

fn complex_new(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Complex", Complex::new(as_float(args, 0, "re")?, as_float(args, 1, "im")?)))
}
fn complex_i(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Complex", Complex::i()))
}
fn arg_complex_list(args: &[Value], what: &str) -> Result<Vec<Complex>, String> {
    match args.first() {
        Some(Value::List(xs)) => xs
            .borrow()
            .iter()
            .map(|v| match v {
                Value::Object { type_name, data } if type_name.as_str() == "Complex" => data
                    .downcast_ref::<Complex>()
                    .copied()
                    .ok_or_else(|| crate::codes::err(Code::E0531, "corrupt Complex")),
                _ => Err(crate::codes::err(Code::E0533, format!("{what} expects a list of Complex"))),
            })
            .collect(),
        _ => Err(crate::codes::err(Code::E0533, format!("{what} expects a list of Complex"))),
    }
}
fn complex_list_value(xs: Vec<Complex>) -> Value {
    Value::list(xs.into_iter().map(|c| obj("Complex", c)).collect())
}
fn complex_dft(args: &[Value]) -> Result<Value, String> {
    Ok(complex_list_value(ayize_stdlib::complex::dft(&arg_complex_list(args, "dft")?)))
}
fn complex_idft(args: &[Value]) -> Result<Value, String> {
    Ok(complex_list_value(ayize_stdlib::complex::idft(&arg_complex_list(args, "idft")?)))
}
fn complex_fft(args: &[Value]) -> Result<Value, String> {
    Ok(complex_list_value(ayize_stdlib::complex::fft(&arg_complex_list(args, "fft")?)))
}
fn complex_ifft(args: &[Value]) -> Result<Value, String> {
    Ok(complex_list_value(ayize_stdlib::complex::ifft(&arg_complex_list(args, "ifft")?)))
}
/// Métodos de `Complex`: re/im/abs → float; scale(s)/conj/exp → Complex.
fn complex_method(c: &Complex, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "re" => Ok(Value::Float(c.re)),
        "im" => Ok(Value::Float(c.im)),
        "abs" => Ok(Value::Float(c.abs())),
        "scale" => Ok(obj("Complex", c.scale(as_float(args, 0, "scale")?))),
        "conj" => Ok(obj("Complex", c.conj())),
        "exp" => Ok(obj("Complex", c.exp())),
        "arg" => Ok(Value::Float(c.arg())),
        "ln" => Ok(obj("Complex", c.ln())),
        "sqrt" => Ok(obj("Complex", c.sqrt())),
        "add" | "mul" | "sub" | "div" | "pow" => {
            let o = match args.first() {
                Some(Value::Object { type_name, data }) if type_name.as_str() == "Complex" => {
                    *data.downcast_ref::<Complex>().ok_or_else(|| crate::codes::err(Code::E0531, "corrupt Complex"))?
                }
                _ => return Err(crate::codes::err(Code::E0533, format!("{method} expects a Complex argument"))),
            };
            Ok(obj("Complex", match method {
                "add" => c.add(o),
                "sub" => c.sub(o),
                "mul" => c.mul(o),
                "div" => c.div(o),
                _ => c.pow(o),
            }))
        }
        other => Err(crate::codes::err(Code::E0542, format!("Complex has no method `{other}` (try re/im/abs/arg/scale/conj/exp/ln/sqrt/add/sub/mul/div/pow)"))),
    }
}

// ── sci: álgebra linear densa f64 (computação científica) ────────────────────
use ayize_stdlib::sci::Matrix;

/// Lista `Vec<f64>` → `Value::List` de floats.
fn f64_list_value(xs: Vec<f64>) -> Value {
    Value::list(xs.into_iter().map(Value::Float).collect())
}
/// `Result<Matrix>` → `Result` da Ayize (`ok`/`err`), para o `?` no `.az`.
fn mat_result(r: Result<Matrix, String>) -> Value {
    match r {
        Ok(m) => ok(obj("Matrix", m)),
        Err(e) => err(e),
    }
}
/// Extrai uma `&Matrix` do argumento `i`.
fn arg_matrix<'a>(args: &'a [Value], i: usize, what: &str) -> Result<&'a Matrix, String> {
    match args.get(i) {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Matrix" => {
            data.downcast_ref::<Matrix>().ok_or_else(|| crate::codes::err(Code::E0531, "corrupt Matrix"))
        }
        _ => Err(crate::codes::err(Code::E0533, format!("{what} expects a Matrix"))),
    }
}

fn sci_matrix(args: &[Value]) -> Result<Value, String> {
    let rows = req_count(args, 0, "rows")?;
    let cols = req_count(args, 1, "cols")?;
    let data = as_f64_list(args.get(2), "matrix data")?;
    Ok(mat_result(Matrix::new(rows, cols, data)))
}
fn sci_identity(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Matrix", Matrix::identity(req_count(args, 0, "n")?)))
}
fn sci_zeros(args: &[Value]) -> Result<Value, String> {
    let rows = req_count(args, 0, "rows")?;
    let cols = req_count(args, 1, "cols")?;
    Ok(obj("Matrix", Matrix::zeros(rows, cols)))
}
fn sci_from_rows(args: &[Value]) -> Result<Value, String> {
    let rows = match args.first() {
        Some(Value::List(xs)) => {
            let mut out = Vec::with_capacity(xs.borrow().len());
            for r in xs.borrow().iter() {
                out.push(as_f64_list(Some(r), "from_rows row")?);
            }
            out
        }
        _ => return Err(crate::codes::err(Code::E0533, "from_rows expects a list of rows")),
    };
    Ok(mat_result(Matrix::from_rows(&rows)))
}

/// Métodos de `Matrix`. Operações infalíveis devolvem o valor direto; as que podem
/// falhar (forma, singular, não-SPD) devolvem um `Result` da Ayize (usa `?`).
fn sci_method(m: &Matrix, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "rows" => Ok(Value::Int(m.rows as i64)),
        "cols" => Ok(Value::Int(m.cols as i64)),
        "norm" => Ok(Value::Float(m.frobenius())),
        "transpose" => Ok(obj("Matrix", m.transpose())),
        "get" => {
            let i = req_count(args, 0, "i")?;
            let j = req_count(args, 1, "j")?;
            if i >= m.rows || j >= m.cols {
                return Ok(err(format!("get: index ({i},{j}) out of bounds for {}x{}", m.rows, m.cols)));
            }
            Ok(Value::Float(m.at(i, j)))
        }
        "to_rows" => {
            let rows: Vec<Value> = (0..m.rows)
                .map(|i| f64_list_value((0..m.cols).map(|j| m.at(i, j)).collect()))
                .collect();
            Ok(Value::list(rows))
        }
        "matmul" => {
            let o = arg_matrix(args, 0, "matmul")?;
            let work = matmul_macs(&[m.rows, m.cols], &[o.rows, o.cols]);
            Ok(mat_result(crate::conc::heavy(work, || m.matmul(o))))
        }
        "matvec" => Ok(match m.matvec(&as_f64_list(args.first(), "matvec x")?) {
            Ok(v) => ok(f64_list_value(v)),
            Err(e) => err(e),
        }),
        "det" => Ok(match m.det() {
            Ok(d) => ok(Value::Float(d)),
            Err(e) => err(e),
        }),
        "solve" => Ok(match m.solve(&as_f64_list(args.first(), "solve b")?) {
            Ok(v) => ok(f64_list_value(v)),
            Err(e) => err(e),
        }),
        "inv" => Ok(mat_result(m.inv())),
        "cholesky" => Ok(mat_result(m.cholesky())),
        "lu" => Ok(match m.lu() {
            Ok((l, u, p)) => {
                ok(Value::Tuple(Rc::new(vec![obj("Matrix", l), obj("Matrix", u), obj("Matrix", p)])))
            }
            Err(e) => err(e),
        }),
        "qr" => Ok(match m.qr() {
            Ok((q, r)) => ok(Value::Tuple(Rc::new(vec![obj("Matrix", q), obj("Matrix", r)]))),
            Err(e) => err(e),
        }),
        "eig_symmetric" => Ok(match m.eig_symmetric() {
            Ok((vals, v)) => ok(Value::Tuple(Rc::new(vec![f64_list_value(vals), obj("Matrix", v)]))),
            Err(e) => err(e),
        }),
        "svd" => Ok(match m.svd() {
            Ok((u, s, v)) => ok(Value::Tuple(Rc::new(vec![
                obj("Matrix", u),
                f64_list_value(s),
                obj("Matrix", v),
            ]))),
            Err(e) => err(e),
        }),
        // breadth numérica (AEP-3): normas, traço, diagonal, rank, cond, pinv, lstsq
        "trace" => Ok(Value::Float(m.trace())),
        "diagonal" => Ok(f64_list_value(m.diagonal())),
        "norm1" => Ok(Value::Float(m.norm1())),
        "norm_inf" => Ok(Value::Float(m.norm_inf())),
        "norm2" => Ok(match m.norm2() {
            Ok(v) => ok(Value::Float(v)),
            Err(e) => err(e),
        }),
        "rank" => Ok(match m.rank() {
            Ok(r) => ok(Value::Int(r as i64)),
            Err(e) => err(e),
        }),
        "cond" => Ok(match m.cond() {
            Ok(c) => ok(Value::Float(c)),
            Err(e) => err(e),
        }),
        "pinv" => Ok(mat_result(m.pinv())),
        "lstsq" => Ok(match m.lstsq(&as_f64_list(args.first(), "lstsq b")?) {
            Ok(x) => ok(f64_list_value(x)),
            Err(e) => err(e),
        }),
        other => Err(crate::codes::err(
            Code::E0542,
            format!("Matrix has no method `{other}` (try rows/cols/get/to_rows/transpose/norm/norm1/norm_inf/norm2/trace/diagonal/matmul/matvec/det/solve/lstsq/inv/pinv/rank/cond/lu/qr/cholesky/eig_symmetric/svd)"),
        )),
    }
}

// ── error: erros encadeáveis (wrap/chain/root/is) ────────────────────────────
use ayize_stdlib::context::Context as AzCtx;
use ayize_stdlib::error::Error as AzError;

fn error_new(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Error", AzError::new(arg_str(args, 0, "new")?)))
}
fn error_wrap(args: &[Value]) -> Result<Value, String> {
    let msg = arg_str(args, 0, "wrap")?;
    let cause = match args.get(1) {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Error" => data
            .downcast_ref::<AzError>()
            .cloned()
            .ok_or_else(|| crate::codes::err(Code::E0531, "corrupt Error"))?,
        _ => return Err(crate::codes::err(Code::E0533, "wrap expects (message, Error)")),
    };
    Ok(obj("Error", AzError::wrap(msg, cause)))
}
fn error_method(e: &AzError, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "message" => Ok(Value::Str(Rc::new(e.msg.clone()))),
        "chain" => Ok(Value::list(
            e.chain().into_iter().map(|s| Value::Str(Rc::new(s.to_string()))).collect(),
        )),
        "root" => Ok(obj("Error", e.root().clone())),
        "is" => Ok(Value::Bool(e.is(&arg_str(args, 0, "is")?))),
        "cause" => Ok(match &e.cause {
            Some(c) => obj("Error", (**c).clone()),
            None => Value::Nil,
        }),
        "to_string" => Ok(Value::Str(Rc::new(e.to_string()))),
        other => Err(crate::codes::err(Code::E0542, format!("Error has no method `{other}` (try message/chain/root/is/cause/to_string)"))),
    }
}

// ── task: concorrência estruturada (AEP-0030) ────────────────────────────────
fn task_scope(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["timeout"], "task.scope")?;
    let [f @ Value::Closure { .. }] = pos else {
        return Err(crate::codes::err(Code::E0533, "task.scope expects one function, e.g. `task.scope(fn(s) { .. })`"));
    };
    let timeout = match kw.get("timeout") {
        None => None,
        Some(v) => {
            let secs = as_float(std::slice::from_ref(v), 0, "task.scope timeout")?;
            if !secs.is_finite() || secs < 0.0 {
                return Err(crate::codes::err(Code::E0534, format!("task.scope: `timeout` must be a finite number of seconds >= 0, got {secs}")));
            }
            Some(std::time::Duration::from_secs_f64(secs.min(1e9)))
        }
    };
    crate::conc::task_scope(f.clone(), timeout)
}

fn task_guard(args: &[Value]) -> Result<Value, String> {
    let [Value::Closure(f)] = args else {
        return Err(crate::codes::err(Code::E0533, "task.guard expects one function, e.g. `task.guard(fn() { .. })`"));
    };
    // Verificado aqui: dentro de `f`, o erro de quem chama ficava contido como se fosse do código dela.
    if !f.params.is_empty() {
        let who = if f.name.is_empty() { "<lambda>" } else { &*f.name };
        return Err(crate::codes::err(
            Code::E0581,
            format!("task.guard calls its function with no arguments, but `{who}` expects {}: wrap it, `task.guard(fn() => ..)`", f.params.len()),
        ));
    }
    crate::conc::task_guard(args[0].clone())
}

// ── context: cancelamento + prazo (estilo Go) ────────────────────────────────
fn ctx_background(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Context", AzCtx::background()))
}
fn ctx_with_timeout(args: &[Value]) -> Result<Value, String> {
    let secs = as_float(args, 0, "with_timeout")?;
    if secs < 0.0 {
        return Err(crate::codes::err(Code::E0534, "with_timeout: seconds must be >= 0"));
    }
    let dur = ayize_stdlib::time::Duration::from_millis((secs * 1000.0) as u64);
    Ok(obj("Context", AzCtx::with_timeout(dur)))
}
/// Os nomes de sinais de `os.signal`/`context.with_signal`: strings soltas (`"INT", "TERM"`)
/// ou uma lista delas. Outra coisa é um erro com o que se esperava.
fn signal_names(args: &[Value], what: &str) -> Result<Vec<String>, String> {
    let items: Vec<Value> = match args {
        [Value::List(l)] => l.borrow().to_vec(),
        _ => args.to_vec(),
    };
    items
        .iter()
        .map(|v| match v {
            Value::Str(s) => Ok(s.to_string()),
            other => Err(crate::codes::err(
                Code::E0531,
                format!("{what}: signal names are strings (\"INT\", \"TERM\", \"HUP\"), got {}", crate::value::type_name(other)),
            )),
        })
        .collect()
}
fn os_signal(args: &[Value]) -> Result<Value, String> {
    crate::conc::os_signal(&signal_names(args, "os.signal")?)
}
fn ctx_with_signal(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Context", crate::conc::context_with_signal(&signal_names(args, "context.with_signal")?)?))
}
fn ctx_method(c: &AzCtx, method: &str, _args: &[Value]) -> Result<Value, String> {
    match method {
        "cancel" => {
            c.cancel();
            Ok(Value::Nil)
        }
        "is_done" => Ok(Value::Bool(c.is_done())),
        "err" => Ok(c.err().map(|s| Value::Str(Rc::new(s.to_string()))).unwrap_or(Value::Nil)),
        "done" => crate::conc::ctx_done(c),
        other => Err(crate::codes::err(Code::E0542, format!("Context has no method `{other}` (try cancel/is_done/err/done)"))),
    }
}

// ── net: sockets TCP/UDP (a camada sob http) ─────────────────────────────────
// NOTA de segurança: sockets crus NÃO passam pela guarda anti-SSRF do `http` —
// é uma capacidade de sistemas deliberada (como em qualquer linguagem).
fn bytes_list(b: Vec<u8>) -> Value {
    Value::list(b.into_iter().map(|x| Value::Int(x as i64)).collect())
}
/// Um argumento opcional `ctx`: `nil`/ausente → `None`; um `Context` → `Some`. Outra coisa é
/// um erro (um número no lugar do contexto não pode ser ignorado em silêncio).
pub(crate) fn ctx_arg(v: Option<&Value>, what: &str) -> Result<Option<AzCtx>, String> {
    match v {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Context" => data
            .downcast_ref::<AzCtx>()
            .cloned()
            .map(Some)
            .ok_or_else(|| crate::codes::err(Code::E0531, format!("{what}: corrupt Context"))),
        Some(other) => Err(crate::codes::err(
            Code::E0531,
            format!("{what}: expected a Context (from `context.background()`/`with_timeout`), got {}", crate::value::type_name(other)),
        )),
    }
}

use ayize_stdlib::net::{Sock, SockKind};

/// Um socket do registo como `Value`: o objecto é dono dele e fecha-o no `Drop` do último clone
/// (AEP-0032 F3), também quando o clone foi para outra tarefa.
fn sock_obj(kind: SockKind, id: usize) -> Value {
    obj(kind.type_name(), Sock::own(kind, id))
}

/// O dono por trás de um objecto socket.
fn sock_ref(data: &Rc<dyn std::any::Any>) -> Option<&std::sync::Arc<Sock>> {
    data.downcast_ref::<std::sync::Arc<Sock>>()
}

fn net_dial(args: &[Value]) -> Result<Value, String> {
    let addr = arg_str(args, 0, "dial")?;
    let ctx = ctx_arg(args.get(1), "net.dial")?;
    Ok(match crate::conc::blocking(|| ayize_stdlib::net::dial_ctx(&addr, ctx.as_ref())) {
        Ok(id) => ok(sock_obj(SockKind::Stream, id)),
        Err(e) => err(format!("dial: {e}")),
    })
}
fn net_listen(args: &[Value]) -> Result<Value, String> {
    let addr = arg_str(args, 0, "listen")?;
    Ok(match ayize_stdlib::net::listen(&addr) {
        Ok(id) => ok(sock_obj(SockKind::Listener, id)),
        Err(e) => err(format!("listen: {e}")),
    })
}
fn net_udp_bind(args: &[Value]) -> Result<Value, String> {
    let addr = arg_str(args, 0, "udp_bind")?;
    Ok(match ayize_stdlib::net::udp_bind(&addr) {
        Ok(id) => ok(sock_obj(SockKind::Udp, id)),
        Err(e) => err(format!("udp_bind: {e}")),
    })
}
/// O que chegou, na forma que o método promete.
fn received(method: &str, b: Vec<u8>) -> Value {
    if method == "recv_bytes" {
        crate::bytes::value(b)
    } else {
        bytes_list(b)
    }
}
fn tcp_method(id: usize, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "send" => {
            let data = as_bytes(args.first())?;
            let ctx = ctx_arg(args.get(1), "TcpStream.send")?;
            Ok(match crate::conc::blocking(|| ayize_stdlib::net::send_ctx(id, &data, ctx.as_ref())) {
                Ok(()) => ok(Value::Nil),
                Err(e) => err(format!("send: {e}")),
            })
        }
        // `recv` devolve uma lista de inteiros; `recv_bytes`, o tipo `bytes` (AEP-0041 F2).
        "recv" | "recv_bytes" => {
            let max = req_count(args, 0, "max")?;
            let ctx = ctx_arg(args.get(1), &format!("TcpStream.{method}"))?;
            Ok(match crate::conc::blocking(|| ayize_stdlib::net::recv_ctx(id, max, ctx.as_ref())) {
                Ok(b) => ok(received(method, b)),
                Err(e) => err(format!("{method}: {e}")),
            })
        }
        "local_addr" => Ok(match ayize_stdlib::net::stream_local_addr(id) {
            Ok(a) => ok(Value::Str(Rc::new(a))),
            Err(e) => err(format!("local_addr: {e}")),
        }),
        "peer_addr" => Ok(match ayize_stdlib::net::peer_addr(id) {
            Ok(a) => ok(Value::Str(Rc::new(a))),
            Err(e) => err(format!("peer_addr: {e}")),
        }),
        "set_nodelay" => {
            let on = matches!(args.first(), Some(Value::Bool(true)) | None);
            Ok(match ayize_stdlib::net::set_nodelay(id, on) {
                Ok(()) => ok(Value::Nil),
                Err(e) => err(format!("set_nodelay: {e}")),
            })
        }
        "set_timeout" => {
            let ms = req_count(args, 0, "set_timeout ms")? as u64;
            Ok(match ayize_stdlib::net::set_read_timeout(id, ms) {
                Ok(()) => ok(Value::Nil),
                Err(e) => err(format!("set_timeout: {e}")),
            })
        }
        "close" => {
            ayize_stdlib::net::close_stream(id);
            Ok(Value::Nil)
        }
        other => Err(crate::codes::err(Code::E0542, format!("TcpStream has no method `{other}` (try send/recv/recv_bytes/local_addr/peer_addr/set_nodelay/set_timeout/close)"))),
    }
}
fn tcp_listener_method(id: usize, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // accept → (stream, endereço_do_par)
        "accept" => {
            let ctx = ctx_arg(args.first(), "TcpListener.accept")?;
            Ok(match crate::conc::blocking(|| ayize_stdlib::net::accept_handle_ctx(id, ctx.as_ref())) {
            Ok((sid, peer)) => ok(Value::Tuple(Rc::new(vec![sock_obj(SockKind::Stream, sid), Value::Str(Rc::new(peer))]))),
            Err(e) => err(format!("accept: {e}")),
        })
        }
        "local_addr" => Ok(match ayize_stdlib::net::listener_local_addr(id) {
            Ok(a) => ok(Value::Str(Rc::new(a))),
            Err(e) => err(format!("local_addr: {e}")),
        }),
        "close" => {
            ayize_stdlib::net::close_listener(id);
            Ok(Value::Nil)
        }
        other => Err(crate::codes::err(Code::E0542, format!("TcpListener has no method `{other}` (try accept/local_addr/close)"))),
    }
}
fn udp_method(id: usize, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "send_to" => {
            let data = as_bytes(args.first())?;
            let addr = arg_str(args, 1, "send_to")?;
            Ok(match crate::conc::blocking(|| ayize_stdlib::net::udp_send_to(id, &data, &addr)) {
                Ok(n) => ok(Value::Int(n as i64)),
                Err(e) => err(format!("send_to: {e}")),
            })
        }
        "recv" | "recv_bytes" => {
            let max = req_count(args, 0, "max")?;
            let ctx = ctx_arg(args.get(1), &format!("UdpSocket.{method}"))?;
            Ok(match crate::conc::blocking(|| ayize_stdlib::net::udp_recv_ctx(id, max, ctx.as_ref())) {
                Ok((b, from)) => ok(Value::Tuple(Rc::new(vec![received(method, b), Value::Str(Rc::new(from))]))),
                Err(e) => err(format!("{method}: {e}")),
            })
        }
        "local_addr" => Ok(match ayize_stdlib::net::udp_local_addr(id) {
            Ok(a) => ok(Value::Str(Rc::new(a))),
            Err(e) => err(format!("local_addr: {e}")),
        }),
        "set_timeout" => {
            let ms = req_count(args, 0, "set_timeout ms")? as u64;
            Ok(match ayize_stdlib::net::udp_set_read_timeout(id, ms) {
                Ok(()) => ok(Value::Nil),
                Err(e) => err(format!("set_timeout: {e}")),
            })
        }
        "close" => {
            ayize_stdlib::net::close_udp(id);
            Ok(Value::Nil)
        }
        other => Err(crate::codes::err(Code::E0542, format!("UdpSocket has no method `{other}` (try send_to/recv/recv_bytes/local_addr/set_timeout/close)"))),
    }
}

// ── quant: quantização Q8/Q4 de pesos (Parte 16) ─────────────────────────────
fn arg_qtensor(args: &[Value], i: usize) -> Result<&ayize_stdlib::quant::QTensor, String> {
    match args.get(i) {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "QTensor" => {
            data.downcast_ref().ok_or_else(|| crate::codes::err(Code::E0531, "corrupt QTensor"))
        }
        _ => Err(crate::codes::err(Code::E0533, "expected a QTensor")),
    }
}
fn arg_q4tensor(args: &[Value], i: usize) -> Result<&ayize_stdlib::quant::Q4Tensor, String> {
    match args.get(i) {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Q4Tensor" => {
            data.downcast_ref().ok_or_else(|| crate::codes::err(Code::E0531, "corrupt Q4Tensor"))
        }
        _ => Err(crate::codes::err(Code::E0533, "expected a Q4Tensor")),
    }
}
fn quant_quantize(args: &[Value]) -> Result<Value, String> {
    Ok(obj("QTensor", ayize_stdlib::quant::quantize(arg_tensor(args, 0, "quantize")?)?))
}
fn quant_dequantize(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Tensor", ayize_stdlib::quant::dequantize(arg_qtensor(args, 0)?)))
}
fn quant_quantize_q4(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Q4Tensor", ayize_stdlib::quant::quantize_q4(arg_tensor(args, 0, "quantize_q4")?)?))
}
fn quant_dequantize_q4(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Tensor", ayize_stdlib::quant::dequantize_q4(arg_q4tensor(args, 0)?)))
}
fn quant_qmatmul(args: &[Value]) -> Result<Value, String> {
    let a = arg_tensor(args, 0, "qmatmul")?.clone();
    Ok(obj("Tensor", ayize_stdlib::quant::qmatmul(&a, arg_qtensor(args, 1)?)?))
}
fn quant_q4matmul(args: &[Value]) -> Result<Value, String> {
    let a = arg_tensor(args, 0, "q4matmul")?.clone();
    Ok(obj("Tensor", ayize_stdlib::quant::q4matmul(&a, arg_q4tensor(args, 1)?)?))
}

// ── kvcache: atenção causal com KV-cache incremental (Parte 16) ──────────────
fn kvcache_new(args: &[Value]) -> Result<Value, String> {
    let wq = arg_tensor(args, 0, "KvAttention")?.clone();
    let wk = arg_tensor(args, 1, "KvAttention")?.clone();
    let wv = arg_tensor(args, 2, "KvAttention")?.clone();
    Ok(obj("KvAttention", std::cell::RefCell::new(ayize_stdlib::kvcache::KvAttention::new(wq, wk, wv)?)))
}
fn kvcache_method(
    kv: &std::cell::RefCell<ayize_stdlib::kvcache::KvAttention>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    match method {
        "step" => {
            let x = as_f64_list(args.first(), "step")?;
            let out = kv.borrow_mut().step(&x)?;
            Ok(Value::list(
                out.into_iter().map(Value::Float).collect(),
            ))
        }
        "cache_len" => Ok(Value::Int(kv.borrow().cache_len() as i64)),
        other => Err(crate::codes::err(Code::E0542, format!("KvAttention has no method `{other}` (try step/cache_len)"))),
    }
}

// ── image: canvas + I/O (PPM/PNG) (Parte 15) ─────────────────────────────────
fn bytes_to_value(b: Vec<u8>) -> Value {
    Value::list(b.into_iter().map(|x| Value::Int(x as i64)).collect())
}
fn image_new(args: &[Value]) -> Result<Value, String> {
    let w = req_count(args, 0, "width")?;
    let h = req_count(args, 1, "height")?;
    let im = ayize_stdlib::image::Image::try_new(w, h)?;
    Ok(obj("Image", std::cell::RefCell::new(im)))
}
fn image_from_ppm(args: &[Value]) -> Result<Value, String> {
    let im = ayize_stdlib::image::Image::from_ppm(&as_bytes(args.first())?)?;
    Ok(obj("Image", std::cell::RefCell::new(im)))
}
fn image_method(
    im: &std::cell::RefCell<ayize_stdlib::image::Image>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    let oimg = |i: ayize_stdlib::image::Image| obj("Image", std::cell::RefCell::new(i));
    // limites verificados (try_*): antes get/set/crop fora da imagem e resize de uma
    // imagem 0×0 entravam em pânico (E0500). A mensagem já traz o código (E0602).
    match method {
        "set" => {
            let (x, y) = (req_count(args, 0, "x")?, req_count(args, 1, "y")?);
            let rgb = as_bytes(args.get(2))?;
            if rgb.len() != 3 {
                return Err(crate::codes::err(Code::E0534, "set expects an [r, g, b] colour"));
            }
            im.borrow_mut().try_set(x, y, [rgb[0], rgb[1], rgb[2]])?;
            Ok(Value::Nil)
        }
        "get" => {
            let p = im.borrow().try_get(req_count(args, 0, "x")?, req_count(args, 1, "y")?)?;
            Ok(bytes_to_value(p.to_vec()))
        }
        "to_grayscale" => Ok(oimg(im.borrow().to_grayscale())),
        "resize_nearest" => {
            Ok(oimg(im.borrow().try_resize_nearest(req_count(args, 0, "w")?, req_count(args, 1, "h")?)?))
        }
        "crop" => Ok(oimg(
            im.borrow()
                .try_crop(req_count(args, 0, "x")?, req_count(args, 1, "y")?, req_count(args, 2, "w")?, req_count(args, 3, "h")?)
                ?,
        )),
        "to_tensor" => Ok(Value::list(
            im.borrow().to_tensor().into_iter().map(|f| Value::Float(f as f64)).collect(),
        )),
        "to_ppm" => Ok(bytes_to_value(im.borrow().to_ppm())),
        "to_png" => Ok(bytes_to_value(im.borrow().to_png())),
        other => Err(crate::codes::err(
            Code::E0542,
            format!("Image has no method `{other}` (try set/get/to_grayscale/resize_nearest/crop/to_tensor/to_ppm/to_png)"),
        )),
    }
}

/// `flags.parse(argv)` → `Args` (argumentos de linha de comando: `--chave=valor`, `--flag`).
fn flags_parse(args: &[Value]) -> Result<Value, String> {
    let argv: Vec<String> = match args.first() {
        Some(Value::List(xs)) => xs
            .borrow()
            .iter()
            .map(|v| match v {
                Value::Str(s) => (**s).clone(),
                other => crate::value::display(other),
            })
            .collect(),
        _ => return Err(crate::codes::err(Code::E0533, "parse expects a list of strings (argv)")),
    };
    Ok(obj("Args", ayize_stdlib::flags::parse(&argv)))
}

/// Métodos de `Args`: `get(chave)` → ?string, `has(chave)` → bool.
fn args_method(a: &ayize_stdlib::flags::Args, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "get" => Ok(a
            .get(&arg_str(args, 0, "get")?)
            .map(|s| Value::Str(Rc::new(s.to_string())))
            .unwrap_or(Value::Nil)),
        "has" | "contains" => Ok(Value::Bool(a.has(&arg_str(args, 0, method)?))),
        "positionals" => Ok(list_v(a.positionals.iter().map(|s| str_v(s)).collect())),
        other => Err(crate::codes::err(Code::E0542, format!("Args has no method `{other}` (try get/has/positionals)"))),
    }
}

fn regex_new(args: &[Value]) -> Result<Value, String> {
    let pat = arg_str(args, 0, "new")?;
    Ok(match ayize_stdlib::regex::Regex::new(&pat) {
        Ok(re) => ok(obj("Regex", re)),
        Err(e) => err(e),
    })
}

fn regex_method(re: &ayize_stdlib::regex::Regex, method: &str, args: &[Value]) -> Result<Value, String> {
    // Cada operação devolve `Err(E0588)` se esgotar o orçamento global de passos do motor
    // (um padrão que re-varre o texto quadraticamente): o `?` propaga-o como erro de
    // runtime com código — nunca um resultado truncado.
    match method {
        "is_match" => Ok(Value::Bool(re.is_match(&arg_str(args, 0, "is_match")?)?)),
        "find" => Ok(opt_str(re.find(&arg_str(args, 0, "find")?)?.map(|s| s.to_string()))),
        "replace_all" => {
            Ok(Value::Str(Rc::new(re.replace_all(&arg_str(args, 0, "replace_all")?, &arg_str(args, 1, "replace_all")?)?)))
        }
        // `captures(s)` → lista dos grupos (0 = match inteiro), `nil` se não casar;
        // um grupo opcional não-correspondido é `nil` dentro da lista.
        "captures" => Ok(match re.captures(&arg_str(args, 0, "captures")?)? {
            Some(groups) => Value::list(
                groups.into_iter().map(|g| g.map(|s| Value::Str(Rc::new(s))).unwrap_or(Value::Nil)).collect(),
            ),
            None => Value::Nil,
        }),
        "find_all" => Ok(str_list(
            re.find_all(&arg_str(args, 0, "find_all")?)?.into_iter().map(|s| s.to_string()).collect(),
        )),
        "split" => Ok(str_list(
            re.split(&arg_str(args, 0, "split")?)?.into_iter().map(|s| s.to_string()).collect(),
        )),
        other => Err(crate::codes::err(Code::E0542, format!("Regex has no method `{other}` (try is_match/find/find_all/captures/replace_all/split)"))),
    }
}

// ── random (PRNG xoshiro com estado — objeto opaco mutável) ──────────────────

/// `random.Rng(seed)` — cria um gerador com seed determinística (reprodutível).
fn rng_new(args: &[Value]) -> Result<Value, String> {
    let seed = as_int(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "Rng expects a seed"))?, "Rng")? as u64;
    Ok(obj("Rng", std::cell::RefCell::new(ayize_stdlib::random::Rng::new(seed))))
}

fn rng_method(
    cell: &std::cell::RefCell<ayize_stdlib::random::Rng>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    let mut r = cell.borrow_mut();
    match method {
        "next_u64" => Ok(Value::Int(r.next_u64() as i64)),
        "next_f64" => Ok(Value::Float(r.next_f64())),
        "uniform" => Ok(Value::Float(r.uniform(as_float(args, 0, "uniform")?, as_float(args, 1, "uniform")?))),
        "normal" => Ok(Value::Float(r.normal(as_float(args, 0, "normal")?, as_float(args, 1, "normal")?))),
        "range" => {
            let lo = as_int(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "range expects lo"))?, "range")?;
            let hi = as_int(args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "range expects hi"))?, "range")?;
            // validado AQUI: `Rng::range` faz `assert!(hi > lo)` (pânico → E0500) e
            // `hi - lo` transbordaria para intervalos maiores que i64.
            if hi <= lo {
                return Err(crate::codes::err(Code::E0534, format!("range({lo}, {hi}): hi must be greater than lo")));
            }
            if hi.checked_sub(lo).is_none() {
                return Err(crate::codes::err(Code::E0534, format!("range({lo}, {hi}): the span does not fit in a 64-bit integer")));
            }
            Ok(Value::Int(r.range(lo, hi)))
        }
        "shuffle" => match args.first() {
            Some(Value::List(xs)) => {
                r.shuffle(&mut xs.borrow_mut());
                Ok(Value::Nil)
            }
            _ => Err(crate::codes::err(Code::E0533, "shuffle expects a list")),
        },
        // `choice(list)` → um elemento aleatório, ou nil se a lista for vazia.
        "choice" => match args.first() {
            Some(Value::List(xs)) => {
                let b = xs.borrow();
                if b.is_empty() {
                    Ok(Value::Nil)
                } else {
                    Ok(b[r.range(0, b.len() as i64) as usize].clone())
                }
            }
            _ => Err(crate::codes::err(Code::E0533, "choice expects a list")),
        },
        _ => Err(crate::codes::err(Code::E0542, format!("Rng has no method `{method}` (try next_u64/next_f64/uniform/normal/range/shuffle/choice)"))),
    }
}

// ── csv (ingestão de datasets — usa listas e mapas) ──────────────────────────

/// `Vec<Vec<String>>` → lista de listas de strings.
fn rows_to_value(rows: Vec<Vec<String>>) -> Value {
    let list: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            Value::list(
                row.into_iter().map(|s| Value::Str(Rc::new(s))).collect(),
            )
        })
        .collect();
    Value::list(list)
}

/// Lista de listas de strings → `Vec<Vec<String>>` (para `csv.write`).
fn value_to_rows(v: Option<&Value>) -> Result<Vec<Vec<String>>, String> {
    let Some(Value::List(rows)) = v else {
        return Err(crate::codes::err(Code::E0533, "write expects a list of rows"));
    };
    let mut out = Vec::new();
    for row in rows.borrow().iter() {
        let Value::List(cells) = row else {
            return Err(crate::codes::err(Code::E0531, "each row must be a list of strings"));
        };
        let mut r = Vec::new();
        for cell in cells.borrow().iter() {
            r.push(as_str(cell, "write cell")?.to_string());
        }
        out.push(r);
    }
    Ok(out)
}

fn csv_parse(args: &[Value]) -> Result<Value, String> {
    let text = arg_str(args, 0, "parse")?;
    Ok(match ayize_stdlib::csv::parse(&text) {
        Ok(rows) => ok(rows_to_value(rows)),
        Err(e) => err(e),
    })
}

fn csv_parse_with_header(args: &[Value]) -> Result<Value, String> {
    // estrito por omissão (nº de campos ≠ cabeçalho é Err); `"lenient"` é o opt-out.
    let lenient = csv_mode(args, "parse_with_header")?;
    let text = arg_str(args, 0, "parse_with_header")?;
    let parsed = if lenient {
        ayize_stdlib::csv::parse_with_header_lenient(&text)
    } else {
        ayize_stdlib::csv::parse_with_header(&text)
    };
    Ok(match parsed {
        Ok((_header, records)) => {
            // cada registo (Vec<(String,String)>) vira um mapa {coluna: valor}
            let list: Vec<Value> = records
                .into_iter()
                .map(|rec| {
                    let pairs: Vec<(String, Value)> =
                        rec.into_iter().map(|(k, v)| (k, Value::Str(Rc::new(v)))).collect();
                    Value::Map(Rc::new(std::cell::RefCell::new(pairs.into())))
                })
                .collect();
            ok(Value::list(list))
        }
        Err(e) => err(e),
    })
}

fn csv_write(args: &[Value]) -> Result<Value, String> {
    let rows = value_to_rows(args.first())?;
    Ok(Value::Str(Rc::new(ayize_stdlib::csv::write(&rows))))
}

// ── json (parse/serialize — usa mapas e listas) ──────────────────────────────

use ayize_stdlib::json::Json;

/// Converte uma árvore `Json` num `Value` do interpretador (Object→Map, Array→List).
pub(crate) fn json_to_value(j: Json) -> Value {
    match j {
        Json::Null => Value::Nil,
        Json::Bool(b) => Value::Bool(b),
        Json::Int(n) => Value::Int(n), // inteiro exacto, sem adivinhar
        Json::Num(n) => Value::Float(n),
        Json::Str(s) => Value::Str(Rc::new(s)),
        Json::Array(items) => Value::list(
            items.into_iter().map(json_to_value).collect(),
        ),
        Json::Object(pairs) => Value::Map(Rc::new(std::cell::RefCell::new(
            pairs.into_iter().map(|(k, v)| (k, json_to_value(v))).collect(),
        ))),
    }
}

/// Converte um `Value` numa árvore `Json` (List/Tuple→Array, Map→Object). `Err` para valores sem
/// representação JSON: structs, funções, objetos opacos, dados que se contêm a si próprios, e mais níveis
/// do que o `json.parse` lê de volta. Sem os dois últimos, a recursão esgotava a stack e o processo morria.
pub(crate) fn value_to_json(v: &Value) -> Result<Json, String> {
    value_to_json_guarded(v, &mut Vec::new())
}

/// Como [`value_to_json`], para escrever texto JSON: o JSON não tem infinito nem NaN, e um
/// `null` no lugar deles perdia o valor sem ninguém dar por isso. O TOML e o YAML, que partem
/// da mesma árvore, têm-nos.
pub(crate) fn value_to_json_text(v: &Value) -> Result<Json, String> {
    fn check(j: &Json) -> Result<(), String> {
        match j {
            Json::Num(n) if !n.is_finite() => Err(crate::codes::err(
                Code::E0535,
                format!("{} cannot be serialized to JSON, which has no infinity or NaN", crate::value::display(&Value::Float(*n))),
            )),
            Json::Array(xs) => xs.iter().try_for_each(check),
            Json::Object(kv) => kv.iter().try_for_each(|(_, x)| check(x)),
            _ => Ok(()),
        }
    }
    let j = value_to_json(v)?;
    check(&j)?;
    Ok(j)
}

/// `seen`: os contentores que estão a ser convertidos, de fora para dentro.
fn value_to_json_guarded(v: &Value, seen: &mut Vec<*const ()>) -> Result<Json, String> {
    let container = match v {
        Value::List(xs) => Rc::as_ptr(xs) as *const (),
        Value::Set(xs) => Rc::as_ptr(xs) as *const (),
        Value::Tuple(xs) => Rc::as_ptr(xs) as *const (),
        Value::Map(m) => Rc::as_ptr(m) as *const (),
        // AEP-0050: um struct é um objecto com os campos pela ordem da declaração; uma
        // variante de enum é `"Nome"`, `{"Nome": v}` ou `{"Nome": [a, b]}`.
        Value::Struct { fields, .. } => Rc::as_ptr(fields) as *const (),
        Value::Enum { payload, .. } => Rc::as_ptr(payload) as *const (),
        Value::Nil => return Ok(Json::Null),
        Value::Bool(b) => return Ok(Json::Bool(*b)),
        Value::Int(n) => return Ok(Json::Int(*n)),
        Value::Float(x) => return Ok(Json::Num(*x)),
        Value::Num(ayize_parser::num::NumKind::F32, bits) => return Ok(Json::Num(crate::num::shortest(f32::from_bits(*bits as u32)))),
        Value::Num(..) => {
            return match crate::num::as_int(v).map(i64::try_from) {
                Some(Ok(n)) => Ok(Json::Int(n)),
                _ => Err(crate::codes::err(
                    Code::E0535,
                    format!("{} does not fit in a JSON integer (64 bits, signed): send it as a string", crate::value::display(v)),
                )),
            }
        }
        Value::Str(s) => return Ok(Json::Str((**s).clone())),
        Value::Bytes(_) => {
            return Err(crate::codes::err(
                Code::E0535,
                "bytes cannot be serialized to JSON (convert them first: b.base64(), b.hex() or b.to_str()?)",
            ))
        }
        Value::Object { .. } if timestamp(v).is_some() => return Ok(Json::Str(crate::value::display(v))),
        other => return Err(format!("{}: {} cannot be serialized to JSON", Code::E0535.as_str(), crate::value::type_name(other))),
    };
    if seen.contains(&container) {
        return Err(crate::codes::err(Code::E0535, format!("a {} that contains itself cannot be serialized to JSON", crate::value::type_name(v))));
    }
    if seen.len() >= ayize_stdlib::json::MAX_JSON_DEPTH {
        return Err(crate::codes::err(
            Code::E0535,
            format!("the value is nested deeper than {} levels, more than JSON parsing accepts", ayize_stdlib::json::MAX_JSON_DEPTH),
        ));
    }
    seen.push(container);
    let mut array = |xs: &mut dyn Iterator<Item = &Value>| {
        xs.map(|x| value_to_json_guarded(x, seen)).collect::<Result<_, _>>().map(Json::Array)
    };
    let r = match v {
        Value::List(xs) => array(&mut xs.borrow().iter()),
        Value::Set(xs) => array(&mut xs.borrow().iter()),
        Value::Tuple(xs) => array(&mut xs.iter()),
        Value::Map(m) => m
            .borrow()
            .iter()
            .map(|(k, v)| Ok((k.clone(), value_to_json_guarded(v, seen)?)))
            .collect::<Result<_, String>>()
            .map(Json::Object),
        Value::Struct { type_name, fields } => {
            let ordered = crate::typed_json::struct_fields_in_order(type_name, &fields.borrow());
            ordered.and_then(|fs| {
                fs.iter()
                    .map(|(k, v)| Ok((k.clone(), value_to_json_guarded(v, seen)?)))
                    .collect::<Result<_, String>>()
                    .map(Json::Object)
            })
        }
        Value::Enum { variant, payload, .. } => match payload.as_slice() {
            [] => Ok(Json::Str(variant.to_string())),
            [one] => value_to_json_guarded(one, seen).map(|j| Json::Object(vec![(variant.to_string(), j)])),
            many => array(&mut many.iter()).map(|a| Json::Object(vec![(variant.to_string(), a)])),
        },
        _ => Ok(Json::Null), // só contentores chegam aqui
    };
    seen.pop();
    r
}

/// `json.parse(texto)` → o valor dinâmico; `json.parse(texto, T, strict: false)` → um `T`
/// (struct ou enum declarado), com as regras do AEP-0050. Os dois devolvem `Result`: um
/// texto que não é JSON, ou que não é um `T`, é `Err` com o caminho do erro.
fn json_parse(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["strict"], "json.parse")?;
    let text = arg_str(pos, 0, "parse")?;
    let target = match pos.get(1) {
        None => {
            if kw.contains_key("strict") {
                return Err(crate::codes::err(Code::E0531, "json.parse: `strict` needs a type: json.parse(text, User, strict: true)"));
            }
            None
        }
        Some(t) => Some(crate::typed_json::Target::from_value(t, "json.parse")?),
    };
    let strict = json_strict(&kw, "json.parse")?;
    let j = match ayize_stdlib::json::parse(&text) {
        Ok(j) => j,
        Err(e) => return Ok(err(e)),
    };
    Ok(match target {
        None => ok(json_to_value(j)),
        Some(t) => match crate::typed_json::decode(&j, &t.shape(), &mut "$".to_string(), strict) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        },
    })
}

/// O `strict:` de `json.parse`/`parse_list` (omisso: `false`).
fn json_strict(kw: &std::collections::HashMap<String, Value>, what: &str) -> Result<bool, String> {
    match kw.get("strict") {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(crate::codes::err(
            Code::E0531,
            format!("{what}: `strict` must be a bool, got {}", crate::value::type_name(other)),
        )),
    }
}

/// `json.parse_list(texto, T, strict: false)` → `Result<list<T>>`: um array JSON de `T`.
fn json_parse_list(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["strict"], "json.parse_list")?;
    let text = arg_str(pos, 0, "parse_list")?;
    let t = crate::typed_json::Target::from_value(
        pos.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "json.parse_list expects a type: json.parse_list(text, User)"))?,
        "json.parse_list",
    )?;
    let strict = json_strict(&kw, "json.parse_list")?;
    let j = match ayize_stdlib::json::parse(&text) {
        Ok(j) => j,
        Err(e) => return Ok(err(e)),
    };
    let shape = crate::typing::Shape::List(Box::new(t.shape()));
    Ok(match crate::typed_json::decode(&j, &shape, &mut "$".to_string(), strict) {
        Ok(v) => ok(v),
        Err(e) => err(e),
    })
}

// ── set: conjunto nativo first-class (`Value::Set`), literal `set{...}` ───────
fn make_set(items: Vec<Value>) -> Value {
    Value::Set(Rc::new(std::cell::RefCell::new(items.into())))
}

/// Extrai os elementos de um argumento que tem de ser um conjunto.
fn arg_set_elems(args: &[Value], i: usize, method: &str) -> Result<Vec<Value>, String> {
    match args.get(i) {
        Some(Value::Set(s)) => Ok(s.borrow().to_vec()),
        _ => Err(crate::codes::err(Code::E0533, format!("{method} expects a set argument"))),
    }
}

/// Métodos do conjunto: add/contains/remove/clear/len/is_empty/to_list e as operações
/// union/inter/diff. Pertença/igualdade usam a igualdade de valores.
pub(crate) fn set_method(cell: &std::cell::RefCell<crate::value::OrderedSet>, method: &str, args: &[Value]) -> Result<Value, String> {
    let need = |m: &str| -> Result<Value, String> {
        args.first().cloned().ok_or_else(|| crate::codes::err(Code::E0546, format!("`{m}` is missing an argument")))
    };
    match method {
        // muta o próprio conjunto:
        // Nota: o teste de pertença corre ANTES do `borrow_mut` — a igualdade de valores
        // pode precisar de `borrow()` desta mesma célula (ex.: `s.add(s)`, um conjunto
        // cíclico), o que com o borrow exclusivo ativo seria um BorrowError (pânico).
        "add" => {
            let v = need("add")?;
            let exists = cell.borrow().contains(&v);
            if exists {
                Ok(Value::Bool(false))
            } else {
                cell.borrow_mut().push_absent(v);
                Ok(Value::Bool(true))
            }
        }
        "remove" => {
            let v = need(method)?;
            let pos = cell.borrow().position(&v);
            if let Some(i) = pos {
                cell.borrow_mut().remove(i);
                Ok(Value::Bool(true))
            } else {
                Ok(Value::Bool(false))
            }
        }
        "clear" => {
            cell.borrow_mut().clear();
            Ok(Value::Nil)
        }
        // consultas:
        "contains" => {
            let v = need(method)?;
            Ok(Value::Bool(cell.borrow().contains(&v)))
        }
        // `len` é tratado pelo builtin partilhado (como List/Map), não aqui.
        "is_empty" => Ok(Value::Bool(cell.borrow().is_empty())),
        "to_list" => Ok(Value::list(cell.borrow().to_vec())),
        // operações de conjunto (devolvem um NOVO conjunto):
        "with" | "without" => {
            let v = need(method)?;
            let mut out = cell.borrow().clone();
            if method == "with" {
                out.insert(v);
            } else if let Some(i) = out.position(&v) {
                out.remove(i);
            }
            Ok(Value::Set(Rc::new(std::cell::RefCell::new(out))))
        }
        "union" => {
            let mut out = cell.borrow().clone();
            for v in arg_set_elems(args, 0, "union")? {
                out.insert(v);
            }
            Ok(Value::Set(Rc::new(std::cell::RefCell::new(out))))
        }
        "inter" => {
            let other: crate::value::OrderedSet = arg_set_elems(args, 0, method)?.into();
            let out: Vec<Value> = cell.borrow().iter().filter(|e| other.contains(e)).cloned().collect();
            Ok(make_set(out))
        }
        "diff" => {
            let other: crate::value::OrderedSet = arg_set_elems(args, 0, method)?.into();
            let out: Vec<Value> = cell.borrow().iter().filter(|e| !other.contains(e)).cloned().collect();
            Ok(make_set(out))
        }
        other => Err(crate::codes::err(
            Code::E0542,
            format!("set has no method `{other}` (try add/remove/clear/contains/len/is_empty/to_list/union/inter/diff)"),
        )),
    }
}

// ── gguf: ler pesos no formato do llama.cpp (Parte 16, interop) ──────────────
fn gval_to_value(g: &ayize_stdlib::gguf::GVal) -> Value {
    use ayize_stdlib::gguf::GVal;
    match g {
        GVal::U64(n) => Value::Int(*n as i64),
        GVal::I64(n) => Value::Int(*n),
        GVal::F64(f) => Value::Float(*f),
        GVal::Bool(b) => Value::Bool(*b),
        GVal::Str(s) => Value::Str(Rc::new(s.clone())),
        GVal::Arr(xs) => {
            Value::list(xs.iter().map(gval_to_value).collect())
        }
    }
}

fn open_gguf(path: &str) -> Result<std::io::BufReader<std::fs::File>, String> {
    std::fs::File::open(path)
        .map(std::io::BufReader::new)
        .map_err(|e| crate::codes::err(Code::E0536, format!("could not read '{path}': {e}")))
}

/// `gguf.info(path)` → `{version, metadata: {…}, tensors: [{name, shape, dtype}, …]}`.
fn gguf_info(args: &[Value]) -> Result<Value, String> {
  Ok(as_result((|| -> Result<Value, String> {
    let path = arg_str(args, 0, "info")?;
    let mut r = open_gguf(&path)?;
    let h = ayize_stdlib::gguf::read_header(&mut r)?;
    let meta: Vec<(String, Value)> =
        h.metadata.iter().map(|(k, v)| (k.clone(), gval_to_value(v))).collect();
    let tensors: Vec<Value> = h
        .tensors
        .iter()
        .map(|t| {
            let shape = t.shape.iter().map(|d| Value::Int(*d as i64)).collect::<Vec<_>>();
            let pairs = vec![
                ("name".to_string(), Value::Str(Rc::new(t.name.clone()))),
                ("shape".to_string(), Value::list(shape)),
                ("dtype".to_string(), Value::Str(Rc::new(ayize_stdlib::gguf::dtype_name(t.dtype)))),
            ];
            Value::Map(Rc::new(std::cell::RefCell::new(pairs.into())))
        })
        .collect();
    let out = vec![
        ("version".to_string(), Value::Int(h.version as i64)),
        ("metadata".to_string(), Value::Map(Rc::new(std::cell::RefCell::new(meta.into())))),
        ("tensors".to_string(), Value::list(tensors)),
    ];
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(out.into()))))
  })()))
}

/// `gguf.tensor(path, name)` → o tensor (F32/F16) como `Tensor`.
fn gguf_tensor(args: &[Value]) -> Result<Value, String> {
    Ok(as_result((|| -> Result<Value, String> {
        let path = arg_str(args, 0, "load")?;
        let name = arg_str(args, 1, "load")?;
        let mut r = open_gguf(&path)?;
        let h = ayize_stdlib::gguf::read_header(&mut r)?;
        let (shape, data) =
            ayize_stdlib::gguf::read_tensor_f32(&mut r, &h, &name)?;
        // GGUF guarda F32/F16 em disco; o Tensor da Ayize é f64 → amplia (sem perda).
        let data: Vec<f64> = data.into_iter().map(|x| x as f64).collect();
        Ok(obj("Tensor", ayize_stdlib::linalg::Tensor { shape, data }))
    })()))
}

// ── zero: sharding do optimizador estilo DeepSpeed/ZeRO (Parte 16) ───────────
/// `zero.partition(n, workers)` → `[[start, len], …]` (os shards balanceados).
fn zero_partition(args: &[Value]) -> Result<Value, String> {
    let n = req_count(args, 0, "n")?;
    let w = req_count(args, 1, "workers")?;
    if w == 0 {
        return Err(crate::codes::err(Code::E0534, "workers must be >= 1"));
    }
    let shards = ayize_stdlib::zero::partition(n, w)
        .into_iter()
        .map(|(s, l)| list_v(vec![Value::Int(s as i64), Value::Int(l as i64)]))
        .collect();
    Ok(list_v(shards))
}

/// `zero.memory(n_params, workers, stage)` → bytes de estado por worker (estágio 0–3).
fn zero_memory(args: &[Value]) -> Result<Value, String> {
    let n = req_count(args, 0, "n_params")?;
    let w = req_count(args, 1, "workers")?;
    if w == 0 {
        return Err(crate::codes::err(Code::E0534, "workers must be >= 1"));
    }
    let stage = as_int(args.get(2).unwrap_or(&Value::Int(0)), "stage")?;
    if !(0..=3).contains(&stage) {
        return Err(crate::codes::err(Code::E0534, "ZeRO stage must be 0, 1, 2 or 3"));
    }
    Ok(Value::Int(ayize_stdlib::zero::optimizer_memory(n, w, stage as u8) as i64))
}

// ── vllm: KV-cache paginado + continuous batching (Parte 16) ─────────────────
fn pair_ints(row: &Value) -> Result<(usize, usize), String> {
    let items: Vec<Value> = match row {
        Value::List(xs) => xs.borrow().to_vec(),
        Value::Tuple(xs) => (**xs).clone(),
        _ => return Err(crate::codes::err(Code::E0533, "each request must be [prompt_len, gen_len]")),
    };
    if items.len() != 2 {
        return Err(crate::codes::err(Code::E0534, "each request must be exactly [prompt_len, gen_len]"));
    }
    let plen = req_count(&items, 0, "prompt_len")?;
    let glen = as_int(&items[1], "gen_len")?;
    if glen < 1 {
        return Err(crate::codes::err(Code::E0534, "gen_len must be >= 1"));
    }
    Ok((plen, glen as usize))
}

/// `vllm.simulate(num_blocks, block_size, requests)` — `requests` = lista de
/// `[prompt_len, gen_len]` → `{completed, steps, peak_concurrent, peak_blocks_used}`.
fn vllm_simulate(args: &[Value]) -> Result<Value, String> {
    let num_blocks = req_count(args, 0, "num_blocks")?;
    let block_size = req_count(args, 1, "block_size")?;
    if block_size == 0 {
        return Err(crate::codes::err(Code::E0534, "block_size must be >= 1"));
    }
    let reqs: Vec<(usize, usize)> = match args.get(2) {
        Some(Value::List(outer)) => {
            outer.borrow().iter().map(pair_ints).collect::<Result<Vec<_>, String>>()?
        }
        _ => return Err(crate::codes::err(Code::E0533, "simulate expects a list of [prompt_len, gen_len]")),
    };
    let s = ayize_stdlib::vllm::simulate(num_blocks, block_size, &reqs);
    Ok(map_v(vec![
        ("completed".into(), Value::Int(s.completed as i64)),
        ("steps".into(), Value::Int(s.steps as i64)),
        ("peak_concurrent".into(), Value::Int(s.peak_concurrent as i64)),
        ("peak_blocks_used".into(), Value::Int(s.peak_blocks_used as i64)),
    ]))
}

// ── dist: colectivas de treino distribuído (Parte 16) ────────────────────────
/// Extrai uma lista-de-listas de números (os shards) de um argumento.
fn arg_shards(args: &[Value], what: &str) -> Result<Vec<Vec<f64>>, String> {
    match args.first() {
        Some(Value::List(outer)) => outer
            .borrow()
            .iter()
            .map(|row| as_f64_list(Some(row), what))
            .collect::<Result<Vec<_>, _>>(),
        _ => Err(crate::codes::err(Code::E0531, format!("{what} expects a list of lists"))),
    }
}

/// `dist.all_reduce(shards, op)` → o buffer reduzido (op = sum/mean/max/min).
fn dist_all_reduce(args: &[Value]) -> Result<Value, String> {
    let shards = arg_shards(args, "all_reduce")?;
    let op = ayize_stdlib::dist::Op::parse(&arg_str(args, 1, "all_reduce")?)?;
    Ok(f64_list_value(ayize_stdlib::dist::all_reduce(&shards, op)?))
}

/// `dist.all_gather(shards)` → a concatenação de todos os buffers.
fn dist_all_gather(args: &[Value]) -> Result<Value, String> {
    Ok(f64_list_value(ayize_stdlib::dist::all_gather(&arg_shards(args, "all_gather")?)))
}

/// `dist.broadcast(shards, root)` → o buffer do `root`, para todos.
fn dist_broadcast(args: &[Value]) -> Result<Value, String> {
    let shards = arg_shards(args, "broadcast")?;
    let root = req_count(args, 1, "root")?; // negativo → erro (não shard 0)
    Ok(f64_list_value(ayize_stdlib::dist::broadcast(&shards, root)?))
}

/// `dist.tcp(rank, world, addr)` → um transporte distribuído REAL por sockets TCP (AEP-21). O rank 0
/// escuta em `addr`; os outros ligam-se a ele. Bloqueia até a malha de `world` ranks estar completa.
/// Devolve um Object `TcpTransport` com métodos `all_reduce`/`all_gather`/`broadcast`/`barrier`/
/// `rank`/`world_size` — cada rank opera só sobre o SEU buffer; o resultado é bit-idêntico ao
/// `dist.all_reduce` in-process (o coordenador reduz por ordem de rank com a MESMA função).
fn dist_tcp(args: &[Value]) -> Result<Value, String> {
    let rank = req_count(args, 0, "tcp rank")?;
    let world = req_count(args, 1, "tcp world")?;
    let addr = arg_str(args, 2, "tcp addr")?;
    // A malha bloqueia até todos os ranks ligarem: fora do token do escalonador.
    let t = crate::conc::blocking(|| ayize_stdlib::transport::TcpTransport::connect(rank, world, &addr))?;
    Ok(obj("TcpTransport", std::cell::RefCell::new(t)))
}

/// `dist.tcp_ring(rank, world, addr)` → transporte TCP com all_reduce em ANEL (bandwidth-optimal,
/// sem o gargalo do coordenador) — AEP-21. Mesmo-host (loopback); multi-host → usar `dist.mpi`. Os
/// outros colectivos continuam pelo coordenador.
fn dist_tcp_ring(args: &[Value]) -> Result<Value, String> {
    let rank = req_count(args, 0, "tcp_ring rank")?;
    let world = req_count(args, 1, "tcp_ring world")?;
    let addr = arg_str(args, 2, "tcp_ring addr")?;
    let t = crate::conc::blocking(|| ayize_stdlib::transport::TcpTransport::connect_ring(rank, world, &addr))?;
    Ok(obj("TcpTransport", std::cell::RefCell::new(t)))
}

/// Métodos de um transporte distribuído (AEP-21) — genérico sobre QUALQUER backend `Transport`
/// (`TcpTransport`, `MpiTransport`). Cada colectiva opera sobre o buffer local (lista de floats) e
/// comunica com os outros ranks.
fn transport_method<T: ayize_stdlib::transport::Transport>(
    cell: &std::cell::RefCell<T>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    match method {
        "all_reduce" => {
            let mut buf = as_f64_list(args.first(), "all_reduce buffer")?;
            let op = ayize_stdlib::dist::Op::parse(&arg_str(args, 1, "all_reduce op")?)?;
            // Colectivas = rede bloqueante (recv dos outros ranks): fora do token.
            crate::conc::blocking(|| cell.borrow_mut().all_reduce(&mut buf, op))?;
            Ok(f64_list_value(buf))
        }
        "all_gather" => {
            let local = as_f64_list(args.first(), "all_gather buffer")?;
            Ok(f64_list_value(crate::conc::blocking(|| cell.borrow_mut().all_gather(&local))?))
        }
        "broadcast" => {
            let mut buf = as_f64_list(args.first(), "broadcast buffer")?;
            let root = req_count(args, 1, "broadcast root")?;
            crate::conc::blocking(|| cell.borrow_mut().broadcast(&mut buf, root))?;
            Ok(f64_list_value(buf))
        }
        "barrier" => {
            crate::conc::blocking(|| cell.borrow_mut().barrier())?;
            Ok(Value::Nil)
        }
        "rank" => Ok(Value::Int(cell.borrow().rank() as i64)),
        "world_size" => Ok(Value::Int(cell.borrow().world_size() as i64)),
        other => Err(format!("{}: transport has no method `{other}`", Code::E0542.as_str())),
    }
}

/// `dist.mpi()` → um transporte distribuído MPI (AEP-21, feature `mpi`). O rank/size vêm de
/// `MPI_COMM_WORLD` (o processo tem de ser lançado por `mpirun -np N`). Sem a feature, erro limpo.
#[cfg(feature = "mpi")]
fn dist_mpi(_args: &[Value]) -> Result<Value, String> {
    let t = ayize_stdlib::mpi_transport::MpiTransport::init()?;
    Ok(obj("MpiTransport", std::cell::RefCell::new(t)))
}

#[cfg(not(feature = "mpi"))]
fn dist_mpi(_args: &[Value]) -> Result<Value, String> {
    Err(format!(
        "{}: dist.mpi requires the `mpi` feature (rebuild with --features mpi and run under mpirun)",
        Code::E0531.as_str()
    ))
}

// ── onnx: ler modelos (grafo + pesos) — Parte 16, interop ────────────────────
fn str_v(s: &str) -> Value {
    Value::Str(Rc::new(s.to_string()))
}
fn list_v(xs: Vec<Value>) -> Value {
    Value::list(xs)
}
fn map_v(pairs: Vec<(String, Value)>) -> Value {
    Value::Map(Rc::new(std::cell::RefCell::new(pairs.into())))
}

/// `onnx.info(path)` → `{ir_version, producer, nodes:[…], initializers:[…]}`.
fn onnx_info(args: &[Value]) -> Result<Value, String> {
    let bytes = std::fs::read(arg_str(args, 0, "info")?)
        .map_err(|e| crate::codes::err(Code::E0536, format!("could not read: {e}")))?;
    let m = ayize_stdlib::onnx::parse(&bytes)?;
    let nodes = m
        .nodes
        .iter()
        .map(|n| {
            map_v(vec![
                ("op_type".into(), str_v(&n.op_type)),
                ("name".into(), str_v(&n.name)),
                ("inputs".into(), list_v(n.inputs.iter().map(|s| str_v(s)).collect())),
                ("outputs".into(), list_v(n.outputs.iter().map(|s| str_v(s)).collect())),
            ])
        })
        .collect();
    let inits = m
        .initializers
        .iter()
        .map(|t| {
            // `external` deixa explícito que os pesos estão fora-de-linha (.onnx_data).
            let external = matches!(t.data, ayize_stdlib::onnx::TensorData::External);
            map_v(vec![
                ("name".into(), str_v(&t.name)),
                ("shape".into(), list_v(t.dims.iter().map(|d| Value::Int(*d as i64)).collect())),
                ("dtype".into(), Value::Int(t.data_type as i64)),
                ("external".into(), Value::Bool(external)),
            ])
        })
        .collect();
    Ok(map_v(vec![
        ("ir_version".into(), Value::Int(m.ir_version)),
        ("opset_version".into(), Value::Int(m.opset_version)),
        ("producer".into(), str_v(&m.producer)),
        ("inputs".into(), list_v(m.inputs.iter().map(|s| str_v(s)).collect())),
        ("outputs".into(), list_v(m.outputs.iter().map(|s| str_v(s)).collect())),
        ("nodes".into(), list_v(nodes)),
        ("initializers".into(), list_v(inits)),
    ]))
}

/// `onnx.load(path, name)` → o initializer FLOAT como `Tensor`.
fn onnx_load(args: &[Value]) -> Result<Value, String> {
  Ok(as_result((|| -> Result<Value, String> {
    let bytes = std::fs::read(arg_str(args, 0, "load")?)
        .map_err(|e| crate::codes::err(Code::E0536, format!("could not read: {e}")))?;
    let name = arg_str(args, 1, "load")?;
    let m = ayize_stdlib::onnx::parse(&bytes)?;
    let t = m
        .initializer(&name)
        .ok_or_else(|| crate::codes::err(Code::E0563, format!("initializer `{name}` not found")))?;
    use ayize_stdlib::onnx::TensorData;
    match &t.data {
        // FLOAT → Tensor; INT64 → lista de inteiros (exata). Nada cai em silêncio.
        TensorData::Float(d) => {
            // ONNX FLOAT é f32 em disco; o Tensor da Ayize é f64 → amplia (sem perda).
            let data: Vec<f64> = d.iter().map(|&x| x as f64).collect();
            Ok(obj("Tensor", ayize_stdlib::linalg::Tensor { shape: t.dims.clone(), data }))
        }
        TensorData::Int(d) => Ok(list_v(d.iter().map(|&n| Value::Int(n)).collect())),
        TensorData::External => Err(crate::codes::err(
            Code::E0563,
            format!("initializer `{name}` is stored externally (.onnx_data) — not loadable from the model alone"),
        )),
        TensorData::Unsupported => Err(crate::codes::err(
            Code::E0563,
            format!("initializer `{name}` has unsupported dtype {} (only FLOAT/INT64 are decoded)", t.data_type),
        )),
    }
  })()))
}

/// `onnx.run(path, inputs)` — executa o grafo (AEP-10 Fase-1). `inputs` é um mapa
/// nome→Tensor para cada input do grafo; devolve um mapa nome→Tensor com os outputs.
fn onnx_run(args: &[Value]) -> Result<Value, String> {
    use std::collections::HashMap;
    let bytes = std::fs::read(arg_str(args, 0, "run")?)
        .map_err(|e| crate::codes::err(Code::E0536, format!("could not read: {e}")))?;
    let m = ayize_stdlib::onnx::parse(&bytes)?;
    let inputs_map = match args.get(1) {
        Some(Value::Map(m)) => m.clone(),
        _ => return Err(crate::codes::err(Code::E0531, "onnx.run: the 2nd argument must be a map of name -> Tensor")),
    };
    let mut inputs: HashMap<String, ayize_stdlib::linalg::Tensor> = HashMap::new();
    for (name, v) in inputs_map.borrow().iter() {
        let t = match v {
            Value::Object { type_name, data } if type_name.as_str() == "Tensor" => data
                .downcast_ref::<ayize_stdlib::linalg::Tensor>()
                .ok_or_else(|| crate::codes::err(Code::E0531, "onnx.run: Tensor corrompido"))?,
            other => return Err(crate::codes::err(Code::E0531, format!("onnx.run: input `{name}` must be a Tensor, got {}", crate::value::type_name(other)))),
        };
        inputs.insert(name.clone(), t.clone());
    }
    let out = ayize_stdlib::onnx::run(&m, &inputs)?;
    let pairs: Vec<(String, Value)> = out.into_iter().map(|(k, t)| (k, obj("Tensor", t))).collect();
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(pairs.into()))))
}

// ── dataset: carregar dados para treino (Parte 16) ───────────────────────────
fn read_file(path: &str, what: &str) -> Result<String, String> {
    crate::conc::blocking(|| ayize_stdlib::io::read_to_string(path))
        .map_err(|e| crate::codes::err(Code::E0536, format!("{what}: could not read '{path}': {e}")))
}

/// `dataset.text(path)` → `Result` com o conteúdo do ficheiro (para tokenizar e treinar).
fn ds_text(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "dataset.text")?;
    let path = arg_str(args, 0, "dataset.text")?;
    Ok(as_result(read_file(&path, "dataset.text").map(|t| Value::Str(Rc::new(t)))))
}

/// `dataset.lines(path)` → `Result` com a lista de linhas (sem o `\n`).
fn ds_lines(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "dataset.lines")?;
    let path = arg_str(args, 0, "dataset.lines")?;
    let lines = |t: String| list_v(t.lines().map(|l| Value::Str(Rc::new(l.to_string()))).collect());
    Ok(as_result(read_file(&path, "dataset.lines").map(lines)))
}

/// `dataset.jsonl(path)` → `Result` com a lista de valores (uma linha JSON por registo; ignora vazias).
fn ds_jsonl(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "dataset.jsonl")?;
    let path = arg_str(args, 0, "dataset.jsonl")?;
    Ok(as_result(read_file(&path, "dataset.jsonl").and_then(|text| {
        let rows = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
        let rows = rows.map(|(i, line)| {
            ayize_stdlib::json::parse(line).map(json_to_value).map_err(|e| {
                // O erro do parser já traz o código: não se repete a meio da frase.
                let e = e.to_string();
                let cause = e.strip_prefix("E0563: ").unwrap_or(&e);
                crate::codes::err(Code::E0563, format!("dataset.jsonl: '{path}', line {}: {cause}", i + 1))
            })
        });
        Ok(list_v(rows.collect::<Result<Vec<_>, String>>()?))
    })))
}

/// Um `seed` opcional: um valor de outro tipo é erro, e não «sem seed».
fn opt_seed(v: Option<&Value>, what: &str) -> Result<Option<u64>, String> {
    match v {
        None => Ok(None),
        Some(Value::Int(s)) => Ok(Some(*s as u64)),
        Some(v) => Err(crate::codes::err(
            Code::E0531,
            format!("{what}: `seed` must be an integer, got {}", crate::value::type_name(v)),
        )),
    }
}

/// `dataset.split(list, frac, [seed])` → `(treino, validação)`: as primeiras `frac` (0..1)
/// para treino, o resto para validação. Sem `seed`, o corte é determinista e **não baralha**
/// (cuidado com dados ordenados!); com `seed`, baralha de forma reprodutível antes de cortar.
fn ds_split(args: &[Value]) -> Result<Value, String> {
    at_most(args, 3, "dataset.split")?;
    let mut items: Vec<Value> = match args.first() {
        Some(Value::List(xs)) => xs.borrow().to_vec(),
        _ => return Err(crate::codes::err(Code::E0533, "split expects a list")),
    };
    let frac = as_float(args, 1, "split frac")?;
    if !(0.0..=1.0).contains(&frac) {
        return Err(crate::codes::err(Code::E0534, "split frac must be in [0, 1]"));
    }
    // `seed` opcional: baralha de forma reprodutível ANTES de cortar — recomendado para
    // dados ordenados (por classe/tempo), senão treino e validação ficam com distribuições
    // disjuntas (o erro clássico do split contíguo).
    if let Some(seed) = opt_seed(args.get(2), "dataset.split")? {
        ayize_stdlib::random::Rng::new(seed).shuffle(&mut items);
    }
    let cut = (items.len() as f64 * frac).round() as usize;
    let cut = cut.min(items.len());
    let (train, val) = items.split_at(cut);
    let list = |s: &[Value]| Value::list(s.to_vec());
    Ok(Value::Tuple(Rc::new(vec![list(train), list(val)])))
}

/// `dataset.shard(items, rank, world)` → a fatia DETERMINÍSTICA do rank (mesma partição do `zero`).
/// O par de dados-paralelo: cada rank treina sobre `shard(dados, rank, world)` e os gradientes são
/// reduzidos (`dist.all_reduce`). Partição contígua quase-igual (resto distribuído pelos primeiros).
fn ds_shard(args: &[Value]) -> Result<Value, String> {
    at_most(args, 3, "dataset.shard")?;
    let items: Vec<Value> = match args.first() {
        Some(Value::List(xs)) => xs.borrow().to_vec(),
        _ => return Err(crate::codes::err(Code::E0533, "shard expects a list")),
    };
    let int = |i: usize, what: &str| {
        as_int(args.get(i).ok_or_else(|| crate::codes::err(Code::E0533, format!("shard expects {what}")))?, what)
    };
    let (rank, world) = (int(1, "rank")?, int(2, "world")?);
    // Antes de converter para `usize`: um `world` negativo passava a um número enorme.
    if world < 1 || rank < 0 || rank >= world {
        return Err(crate::codes::err(Code::E0534, format!(
            "shard: requires world >= 1 and 0 <= rank < world, got rank {rank}, world {world}"
        )));
    }
    // Com mais ranks do que itens, cada um dos primeiros leva um item e os outros nenhum: não se cria
    // uma partição com `world` entradas.
    let rank = rank as usize;
    if rank >= items.len() {
        return Ok(list_v(Vec::new()));
    }
    let world = (world as usize).min(items.len());
    let parts = ayize_stdlib::zero::partition(items.len(), world);
    let (start, len) = parts[rank];
    Ok(Value::list(items[start..start + len].to_vec()))
}

fn json_to_string(args: &[Value]) -> Result<Value, String> {
    let j = value_to_json_text(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "to_string expects a value"))?)?;
    Ok(Value::Str(Rc::new(ayize_stdlib::json::to_string(&j))))
}

// ── toml: configuração (Parte 15) — reutiliza a árvore Json ──────────────────
/// `toml.parse(str)` → `Result<map>` (Ok com a tabela, Err com a mensagem).
fn toml_parse(args: &[Value]) -> Result<Value, String> {
    let text = arg_str(args, 0, "parse")?;
    Ok(match ayize_stdlib::toml::parse(&text) {
        Ok(j) => ok(json_to_value(j)),
        Err(e) => err(e),
    })
}

/// `toml.read(path)` → `Result<map>` (lê o ficheiro e parseia).
fn toml_read(args: &[Value]) -> Result<Value, String> {
    let text = read_file(&arg_str(args, 0, "read")?, "read")?;
    Ok(match ayize_stdlib::toml::parse(&text) {
        Ok(j) => ok(json_to_value(j)),
        Err(e) => err(e),
    })
}

/// `toml.to_string(map)` → texto TOML.
fn toml_to_string(args: &[Value]) -> Result<Value, String> {
    let j = value_to_json(
        args.first().ok_or_else(|| crate::codes::err(Code::E0533, "to_string expects a table"))?,
    )?;
    Ok(Value::Str(Rc::new(ayize_stdlib::toml::to_string(&j)?)))
}

/// `toml.write(path, map)` → escreve o TOML no ficheiro. Devolve nil.
fn toml_write(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "write")?;
    let j = value_to_json(
        args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "write expects (path, table)"))?,
    )?;
    let s = ayize_stdlib::toml::to_string(&j)?;
    crate::conc::blocking(|| ayize_stdlib::io::write(&path, &s))
        .map_err(|e| crate::codes::err(Code::E0536, format!("could not write '{path}': {e}")))?;
    Ok(Value::Nil)
}

// ── yaml: configuração (Parte 15) — reutiliza a árvore Json ──────────────────
/// `yaml.parse(str)` → `Result<valor>`.
fn yaml_parse(args: &[Value]) -> Result<Value, String> {
    let text = arg_str(args, 0, "parse")?;
    Ok(match ayize_stdlib::yaml::parse(&text) {
        Ok(j) => ok(json_to_value(j)),
        Err(e) => err(e),
    })
}

/// `yaml.read(path)` → `Result<valor>`.
fn yaml_read(args: &[Value]) -> Result<Value, String> {
    let text = read_file(&arg_str(args, 0, "read")?, "read")?;
    Ok(match ayize_stdlib::yaml::parse(&text) {
        Ok(j) => ok(json_to_value(j)),
        Err(e) => err(e),
    })
}

/// `yaml.to_string(value)` → texto YAML.
fn yaml_to_string(args: &[Value]) -> Result<Value, String> {
    let j = value_to_json(
        args.first().ok_or_else(|| crate::codes::err(Code::E0533, "to_string expects a value"))?,
    )?;
    Ok(Value::Str(Rc::new(ayize_stdlib::yaml::to_string(&j)?)))
}

/// `yaml.write(path, value)` → escreve o YAML no ficheiro. Devolve nil.
fn yaml_write(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "write")?;
    let j = value_to_json(
        args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "write expects (path, value)"))?,
    )?;
    let s = ayize_stdlib::yaml::to_string(&j)?;
    crate::conc::blocking(|| ayize_stdlib::io::write(&path, &s))
        .map_err(|e| crate::codes::err(Code::E0536, format!("could not write '{path}': {e}")))?;
    Ok(Value::Nil)
}

/// `__slice.range(base, início, fim, modo)`: `base[início..fim]` para o nativo, pelas regras do
/// interpretador. O `modo` diz em bits o que o programa escreveu: 1 = um início, 2 = um fim, 4 = `..=`.
fn slice_range(args: &[Value]) -> Result<Value, String> {
    let [b, Value::Int(lo), Value::Int(hi), Value::Int(mode)] = args else {
        return Err(crate::codes::err(Code::E0533, "__slice.range expects (base, start, end, mode)"));
    };
    let lo = (mode & 1 != 0).then_some(*lo);
    let hi = (mode & 2 != 0).then_some(*hi);
    crate::eval::slice_of(b, lo, hi, mode & 4 != 0).map_err(|(code, m)| crate::codes::err(code, m))
}

fn json_repair(args: &[Value]) -> Result<Value, String> {
    let src = arg_str(args, 0, "repair")?;
    Ok(match ayize_stdlib::json::repair(&src) {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("json.repair: {e}")),
    })
}

fn json_jq(args: &[Value]) -> Result<Value, String> {
    let j = value_to_json_text(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "jq expects a value"))?)?;
    let indent = match args.get(1) {
        Some(Value::Int(n)) if *n >= 0 => *n as usize,
        None => 2,
        _ => return Err(crate::codes::err(Code::E0534, "jq indent must be a non-negative integer")),
    };
    Ok(Value::Str(Rc::new(ayize_stdlib::json::jq(&j, indent))))
}

// ── fs + io (sistema de ficheiros, I/O real) ─────────────────────────────────

/// `Vec<String>` → lista de `Str` da Ayize.
fn str_list(items: Vec<String>) -> Value {
    Value::list(items.into_iter().map(|s| Value::Str(Rc::new(s))).collect())
}

/// `std::io::Result<()>` → `Ok(nil)`/`Err(msg)` da Ayize.
fn unit_result(r: std::io::Result<()>, what: &str) -> Value {
    match r {
        Ok(()) => ok(Value::Nil),
        Err(e) => err(format!("{what} failed: {e}")),
    }
}

fn fs_exists(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.exists")?;
    Ok(Value::Bool(ayize_stdlib::fs::exists(&arg_str(args, 0, "exists")?)))
}
fn fs_is_dir(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.is_dir")?;
    Ok(Value::Bool(ayize_stdlib::fs::is_dir(&arg_str(args, 0, "is_dir")?)))
}
fn fs_is_file(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.is_file")?;
    Ok(Value::Bool(ayize_stdlib::fs::is_file(&arg_str(args, 0, "is_file")?)))
}
fn fs_size(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.size")?;
    Ok(match ayize_stdlib::fs::size(&arg_str(args, 0, "size")?) {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(format!("size failed: {e}")),
    })
}
fn fs_read_dir(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.read_dir")?;
    Ok(match ayize_stdlib::fs::read_dir(&arg_str(args, 0, "read_dir")?) {
        Ok(entries) => ok(str_list(entries)),
        Err(e) => err(format!("read_dir failed: {e}")),
    })
}
fn fs_create_dir_all(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.create_dir_all")?;
    Ok(unit_result(ayize_stdlib::fs::create_dir_all(&arg_str(args, 0, "create_dir_all")?), "create_dir_all"))
}
fn fs_remove_file(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.remove_file")?;
    Ok(unit_result(ayize_stdlib::fs::remove_file(&arg_str(args, 0, "remove_file")?), "remove_file"))
}
fn fs_remove_dir_all(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "fs.remove_dir_all")?;
    Ok(unit_result(ayize_stdlib::fs::remove_dir_all(&arg_str(args, 0, "remove_dir_all")?), "remove_dir_all"))
}
fn fs_walk(args: &[Value]) -> Result<Value, String> {
    // por omissão NÃO segue symlinks; `follow_links: true` segue-os com deteção de ciclos.
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["follow_links"], "walk")?;
    if matches!(pos, [_, Value::Bool(_)]) {
        return Err(crate::codes::err(Code::E0581, "fs.walk takes `follow_links` by name: fs.walk(path, follow_links: true)"));
    }
    at_most(pos, 1, "fs.walk")?;
    let follow = match kw.get("follow_links") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(crate::codes::err(Code::E0531, "walk: `follow_links` must be a bool")),
    };
    let root = arg_str(args, 0, "walk")?;
    let res = if follow { ayize_stdlib::fs::walk_follow(&root) } else { ayize_stdlib::fs::walk(&root) };
    Ok(match res {
        Ok(paths) => ok(str_list(paths)),
        Err(e) => err(format!("walk failed: {e}")),
    })
}

fn io_read_to_string(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "read_to_string")?;
    Ok(match crate::conc::blocking(|| ayize_stdlib::io::read_to_string(&path)) {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("read_to_string failed: {e}")),
    })
}
fn io_write(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "write")?;
    let content = arg_str(args, 1, "write")?;
    Ok(unit_result(crate::conc::blocking(|| ayize_stdlib::io::write(&path, &content)), "write"))
}
fn io_read_lines(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "read_lines")?;
    Ok(match crate::conc::blocking(|| ayize_stdlib::io::read_lines(&path)) {
        Ok(lines) => ok(str_list(lines)),
        Err(e) => err(format!("read_lines failed: {e}")),
    })
}
fn io_read_bytes(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "read_bytes")?;
    Ok(match crate::conc::blocking(|| ayize_stdlib::io::read_bytes(&path)) {
        Ok(b) => ok(byte_array_value(&b)),
        Err(e) => err(format!("read_bytes failed: {e}")),
    })
}
fn io_write_bytes(args: &[Value]) -> Result<Value, String> {
    let data = as_bytes(args.get(1))?;
    let path = arg_str(args, 0, "write_bytes")?;
    Ok(match crate::conc::blocking(|| ayize_stdlib::io::write_bytes(&path, &data)) {
        Ok(()) => ok(Value::Nil),
        Err(e) => err(format!("write_bytes failed: {e}")),
    })
}
fn io_append(args: &[Value]) -> Result<Value, String> {
    let (path, text) = (arg_str(args, 0, "append")?, arg_str(args, 1, "append")?);
    Ok(match crate::conc::blocking(|| ayize_stdlib::io::append(&path, &text)) {
        Ok(()) => ok(Value::Nil),
        Err(e) => err(format!("append failed: {e}")),
    })
}
fn io_read_line(_args: &[Value]) -> Result<Value, String> {
    Ok(match crate::conc::blocking(ayize_stdlib::io::read_line) {
        Ok(Some(line)) => ok(Value::Str(Rc::new(line))),
        Ok(None) => ok(Value::Nil), // EOF
        Err(e) => err(format!("read_line failed: {e}")),
    })
}

// ── os (ambiente, argumentos, subprocessos) ──────────────────────────────────

fn os_env(args: &[Value]) -> Result<Value, String> {
    Ok(opt_str(ayize_stdlib::os::env(&arg_str(args, 0, "env")?)))
}
fn os_set_env(args: &[Value]) -> Result<Value, String> {
    ayize_stdlib::os::set_env(&arg_str(args, 0, "set_env")?, &arg_str(args, 1, "set_env")?);
    Ok(Value::Nil)
}
fn os_vars(_args: &[Value]) -> Result<Value, String> {
    // {chave: valor} preservando a ordem
    let pairs = ayize_stdlib::os::vars().into_iter().map(|(k, v)| (k, Value::Str(Rc::new(v)))).collect();
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(pairs))))
}
fn os_args(_args: &[Value]) -> Result<Value, String> {
    Ok(str_list(ayize_stdlib::os::args()))
}
fn os_cwd(_args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::os::cwd() {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("cwd failed: {e}")),
    })
}

/// `os.exec(cmd, [args])` → `Ok({code, stdout, stderr, ok})` / `Err` se nem arrancou.
fn os_exec(args: &[Value]) -> Result<Value, String> {
    let cmd = arg_str(args, 0, "exec")?;
    // argumentos: lista de strings (opcional)
    let argv: Vec<String> = match args.get(1) {
        None => Vec::new(),
        Some(Value::List(xs)) => {
            let mut v = Vec::new();
            for item in xs.borrow().iter() {
                v.push(as_str(item, "exec arg")?.to_string());
            }
            v
        }
        Some(other) => return Err(format!("{}: exec args must be a list, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
    };
    let refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
    // 3.º argumento opcional: timeout em segundos (mata o processo se exceder).
    let timeout = match args.get(2) {
        None => None,
        Some(Value::Float(f)) => Some(*f),
        Some(Value::Int(n)) => Some(*n as f64),
        Some(other) => return Err(format!("{}: exec timeout must be a number of seconds, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
    };
    let result = match timeout {
        Some(t) => crate::conc::blocking(|| ayize_stdlib::os::exec_timeout(&cmd, &refs, t)),
        None => crate::conc::blocking(|| ayize_stdlib::os::exec(&cmd, &refs)),
    };
    Ok(match result {
        Ok(out) => {
            let map = vec![
                ("code".to_string(), Value::Int(out.code as i64)),
                ("stdout".to_string(), Value::Str(Rc::new(out.stdout))),
                ("stderr".to_string(), Value::Str(Rc::new(out.stderr))),
                ("ok".to_string(), Value::Bool(out.code == 0)),
            ];
            ok(Value::Map(Rc::new(std::cell::RefCell::new(map.into()))))
        }
        Err(e) => err(format!("exec failed to launch `{cmd}`: {e}")),
    })
}

/// Escreve o perfil e o traço, se estiverem ligados, e diz onde ficaram. `false` se uma escrita falhou.
pub fn report_measurements() -> bool {
    let mut ok = true;
    // Primeiro: escrever o perfil e o traço não é tempo do programa.
    if let Some(report) = crate::timing::finish() {
        eprintln!("{report}");
    }
    if let Some(profile) = crate::profile::finish() {
        match profile {
            Ok(s) => {
                eprintln!("profile: {} samples at {} Hz → {}", s.samples, s.hz, s.path.display());
                for (f, line, n) in s.copies {
                    eprintln!("copied: {n} bytes in {f}, line {line}");
                }
            }
            Err(e) => {
                eprintln!("error writing the profile: {e}");
                ok = false;
            }
        }
    }
    if let Some(trace) = crate::trace::finish() {
        match trace {
            Ok(s) => {
                let dropped = if s.dropped > 0 { format!(" ({} more did not fit)", s.dropped) } else { String::new() };
                eprintln!("trace: {} events{dropped} → {}", s.events, s.path.display());
            }
            Err(e) => {
                eprintln!("error writing the trace: {e}");
                ok = false;
            }
        }
    }
    ok
}

/// `os.exit(code)` — termina o processo com o código de saída dado (0 = sucesso).
fn os_exit(args: &[Value]) -> Result<Value, String> {
    let code = match args.first() {
        None => 0,
        Some(Value::Int(n)) => *n as i32,
        Some(other) => return Err(format!("{}: exit expects an integer code, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
    };
    crate::testrun::exiting(code);
    // Quem escreve o perfil e o traço é o CLI, depois da `main`; daqui o processo não volta lá.
    report_measurements();
    std::process::exit(code);
}

// ── http (cliente seguro por omissão — anti-SSRF + timeouts + limites) ───────

/// Opções de um pedido do cliente HTTP.
struct HttpOpts {
    headers: Vec<(String, String)>,
    /// `body` (texto) ou `bytes` (lista 0–255): os dois chegam ao fio como bytes.
    body: Option<Vec<u8>>,
    limits: ayize_stdlib::netsec::Limits,
    /// `raw: true`: o corpo da resposta vem em `raw`, do tipo `bytes`.
    raw: bool,
}

const HTTP_OPT_KEYS: &str = "headers, body, bytes, timeout_ms, allow_hosts, ctx, raw";

/// Lê o mapa `opts` do cliente: `{headers: map, body: string, bytes: [int],
/// timeout_ms: int, allow_hosts: [string]}`, todos opcionais. Estrito: uma chave
/// desconhecida (`"timout_ms"`) ou um tipo errado é um erro com a causa — antes eram
/// ignorados em silêncio, e um timeout mal escrito simplesmente não se aplicava.
fn http_opts(opt: Option<&Value>, fname: &str) -> Result<HttpOpts, String> {
    use crate::codes::err as cerr;
    let mut o = HttpOpts { headers: Vec::new(), body: None, limits: ayize_stdlib::netsec::Limits::default(), raw: false };
    let m = match opt {
        None | Some(Value::Nil) => return Ok(o),
        Some(Value::Map(m)) => m.borrow(),
        Some(other) => {
            return Err(cerr(Code::E0531, format!("http.{fname}: opts must be a map ({HTTP_OPT_KEYS}), got {}", crate::value::type_name(other))))
        }
    };
    let mut text_body = false;
    for (k, v) in m.iter() {
        match k.as_str() {
            "headers" => match v {
                Value::Map(h) => {
                    for (hk, hv) in h.borrow().iter() {
                        match hv {
                            Value::Str(s) => o.headers.push((hk.clone(), (**s).clone())),
                            other => {
                                return Err(cerr(
                                    Code::E0531,
                                    format!("http.{fname}: opts.headers.{hk} must be a string, got {}", crate::value::type_name(other)),
                                ))
                            }
                        }
                    }
                }
                other => return Err(cerr(Code::E0531, format!("http.{fname}: opts.headers must be a map, got {}", crate::value::type_name(other)))),
            },
            "body" => match v {
                Value::Str(b) => {
                    o.body = Some(b.as_bytes().to_vec());
                    text_body = true;
                }
                other => {
                    return Err(cerr(
                        Code::E0531,
                        format!("http.{fname}: opts.body must be a string (use opts.bytes for binary), got {}", crate::value::type_name(other)),
                    ))
                }
            },
            "bytes" => o.body = Some(as_bytes(Some(v)).map_err(|e| format!("http.{fname}: opts.bytes: {e}"))?.into_owned()),
            "timeout_ms" => match v {
                Value::Int(ms) if *ms >= 1 => {
                    o.limits.connect_timeout_ms = *ms as u64;
                    o.limits.read_timeout_ms = *ms as u64;
                }
                _ => return Err(cerr(Code::E0534, format!("http.{fname}: opts.timeout_ms must be an integer >= 1"))),
            },
            "allow_hosts" => match v {
                Value::List(xs) => {
                    for x in xs.borrow().iter() {
                        let Value::Str(e) = x else {
                            return Err(cerr(
                                Code::E0531,
                                format!("http.{fname}: opts.allow_hosts must be a list of host strings, got a {}", crate::value::type_name(x)),
                            ));
                        };
                        let h = ayize_stdlib::netsec::parse_allow_host(e).map_err(|m| cerr(Code::E0534, format!("http.{fname}: {m}")))?;
                        o.limits.allow_hosts.push(h);
                    }
                }
                other => {
                    return Err(cerr(Code::E0531, format!("http.{fname}: opts.allow_hosts must be a list, got {}", crate::value::type_name(other))))
                }
            },
            "raw" => o.raw = raw_opt(v, &format!("http.{fname}"))?,
            "ctx" => o.limits.ctx = ctx_arg(Some(v), &format!("http.{fname}: opts.ctx"))?,
            other => return Err(cerr(Code::E0534, format!("http.{fname}: unknown option `{other}` (valid: {HTTP_OPT_KEYS})"))),
        }
    }
    if text_body && m.contains_key("bytes") {
        return Err(cerr(Code::E0534, format!("http.{fname}: give opts.body (text) or opts.bytes (binary), not both")));
    }
    Ok(o)
}

/// `opts.raw` (cliente e servidor): um booleano.
pub(crate) fn raw_opt(v: &Value, what: &str) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        other => Err(crate::codes::err(
            Code::E0531,
            format!("{what}: opts.raw must be a bool, got {}", crate::value::type_name(other)),
        )),
    }
}

/// As entradas `body` e `bytes` de um pedido ou resposta HTTP, e `raw` se foi pedida. Com `raw` só
/// essa vem preenchida: as outras duas eram uma segunda cópia do corpo (≈ 54 B por byte, na lista).
pub(crate) fn body_entries(body: Vec<u8>, raw: bool) -> Vec<(String, Value)> {
    let (text, list, raw) = if raw {
        (Value::Nil, Value::Nil, Some(crate::bytes::value(body)))
    } else {
        match String::from_utf8(body) {
            Ok(t) => (Value::Str(Rc::new(t)), Value::Nil, None),
            Err(e) => (Value::Nil, bytes_list(e.into_bytes()), None),
        }
    };
    let mut out = vec![("body".to_string(), text), ("bytes".to_string(), list)];
    out.extend(raw.map(|r| ("raw".to_string(), r)));
    out
}

/// Resposta → `{status, headers, body, bytes, ok}`. Como no pedido do `http.serve`: um
/// corpo UTF-8 vem em `body` (e `bytes` é `nil`); um corpo binário vem em `bytes` (lista
/// 0–255) e `body` é `nil` — nunca uma conversão com perdas. Com `opts.raw` vem em `raw`.
fn http_response_full(status: u16, headers: Vec<(String, String)>, body: Vec<u8>, raw: bool) -> Value {
    let hmap: Vec<(String, Value)> = headers.into_iter().map(|(k, v)| (k, Value::Str(Rc::new(v)))).collect();
    let mut map = vec![
        ("status".to_string(), Value::Int(status as i64)),
        ("headers".to_string(), Value::Map(Rc::new(std::cell::RefCell::new(hmap.into())))),
    ];
    map.extend(body_entries(body, raw));
    map.push(("ok".to_string(), Value::Bool((200..300).contains(&status))));
    Value::Map(Rc::new(std::cell::RefCell::new(map.into())))
}

/// O caminho comum de todos os pedidos do cliente: fora do token, com SSRF-guard.
fn http_send(fname: &str, method: &str, url: &str, o: &HttpOpts) -> Value {
    match crate::conc::blocking(|| ayize_stdlib::http::request_full(method, url, &o.headers, o.body.as_deref(), &o.limits)) {
        Ok((s, h, b)) => ok(http_response_full(s, h, b, o.raw)),
        Err(e) => err(format!("http.{fname} failed: {e}")),
    }
}

/// Recusa `opts.body`/`opts.bytes` onde o corpo é um argumento (`post`, `put`) ou não
/// existe (`get`): antes um deles era ignorado sem aviso.
fn http_no_opts_body(o: &HttpOpts, fname: &str, why: &str) -> Result<(), String> {
    if o.body.is_some() {
        return Err(crate::codes::err(Code::E0534, format!("http.{fname}: {why}")));
    }
    Ok(())
}

fn with_content_type(o: &mut HttpOpts, ct: &str) {
    if !o.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        o.headers.push(("Content-Type".to_string(), ct.to_string()));
    }
}

/// `http.get(url, opts?)` → `{status, headers, body, bytes, ok}`.
fn http_get(args: &[Value]) -> Result<Value, String> {
    let url = arg_str(args, 0, "get")?;
    let o = http_opts(args.get(1), "get")?;
    http_no_opts_body(&o, "get", "a GET has no body (use http.request to send one)")?;
    Ok(http_send("get", "GET", &url, &o))
}

/// `http.post(url, body, opts?)`: `body` é texto (JSON por omissão) ou bytes.
fn http_post(args: &[Value]) -> Result<Value, String> {
    let url = arg_str(args, 0, "post")?;
    let mut o = http_opts(args.get(2), "post")?;
    http_no_opts_body(&o, "post", "the body is post's 2nd argument, not opts.body/opts.bytes")?;
    match args.get(1) {
        Some(Value::Str(b)) => {
            o.body = Some(b.as_bytes().to_vec());
            with_content_type(&mut o, "application/json");
        }
        Some(Value::List(_) | Value::Bytes(_)) => {
            o.body = Some(as_bytes(args.get(1)).map_err(|e| format!("http.post: {e}"))?.into_owned());
            with_content_type(&mut o, "application/octet-stream");
        }
        _ => return Err(crate::codes::err(Code::E0531, "http.post expects (url, body: string or bytes, opts?)")),
    }
    Ok(http_send("post", "POST", &url, &o))
}

/// `http.request(method, url, opts?)` → `{status, headers, body, bytes, ok}`. Método
/// arbitrário, cabeçalhos personalizados, corpo, timeout e `allow_hosts` via `opts`.
fn http_request(args: &[Value]) -> Result<Value, String> {
    let method = arg_str(args, 0, "request")?;
    let url = arg_str(args, 1, "request")?;
    let o = http_opts(args.get(2), "request")?;
    Ok(http_send("request", &method, &url, &o))
}

fn http_put(args: &[Value]) -> Result<Value, String> {
    let url = arg_str(args, 0, "put")?;
    let mut o = http_opts(args.get(2), "put")?;
    http_no_opts_body(&o, "put", "the body is put's 2nd argument, not opts.body/opts.bytes")?;
    match args.get(1) {
        Some(Value::Str(b)) => {
            o.body = Some(b.as_bytes().to_vec());
            with_content_type(&mut o, "application/json");
        }
        Some(Value::List(_) | Value::Bytes(_)) => {
            o.body = Some(as_bytes(args.get(1)).map_err(|e| format!("http.put: {e}"))?.into_owned());
            with_content_type(&mut o, "application/octet-stream");
        }
        _ => return Err(crate::codes::err(Code::E0531, "http.put expects (url, body: string or bytes, opts?)")),
    }
    Ok(http_send("put", "PUT", &url, &o))
}

fn http_delete(args: &[Value]) -> Result<Value, String> {
    let url = arg_str(args, 0, "delete")?;
    let o = http_opts(args.get(1), "delete")?;
    Ok(http_send("delete", "DELETE", &url, &o))
}

/// `http.stream(url, opts, callback)` → streaming SSE: chama `callback(evento)` por cada
/// evento. Se o callback devolver `false`, pára. Devolve o status (Result).
fn http_stream(args: &[Value]) -> Result<Value, String> {
    let url = arg_str(args, 0, "stream")?;
    let HttpOpts { headers, body, limits, raw } = http_opts(args.get(1), "stream")?;
    if raw {
        return Err(crate::codes::err(Code::E0534, "http.stream: opts.raw does not apply (events are text)"));
    }
    let callback = args.get(2).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "stream expects a callback"))?;
    if !matches!(callback, Value::Closure { .. } | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_)) {
        return Err(crate::codes::err(Code::E0531, "stream callback must be a function"));
    }
    let method = if body.is_some() { "POST" } else { "GET" };
    let mut cb_err: Option<String> = None;
    let mut on_event = |ev: &str| -> Result<bool, String> {
        // callback `.az`: devolve Bool(false) para parar; qualquer outra coisa continua.
        match crate::eval::call(callback.clone(), vec![Value::Str(Rc::new(ev.to_string()))]) {
            Ok(Value::Bool(false)) => Ok(false),
            Ok(_) => Ok(true),
            Err(c) => {
                cb_err = Some(c.into_message());
                Ok(false)
            }
        }
    };
    let res = ayize_stdlib::http::stream_sse(method, &url, &headers, body.as_deref(), &limits, &mut on_event);
    if let Some(e) = cb_err {
        return Err(e);
    }
    Ok(match res {
        Ok(status) => ok(Value::Int(status as i64)),
        Err(e) => err(format!("http.stream failed: {e}")),
    })
}

/// Constrói o mapa de pedido `{method, path, body}` e chama o handler `.az`.
/// Aceita qualquer forma chamável: uma closure `.az` (`Value::Closure`), uma função nomeada/nativa
/// (`Value::Native`/`NativeFn`) ou uma `Value::NativeClosure` — esta última é o trampolim de um
/// callback vindo do backend nativo (AEP-0022 Fase 3/4), por isso aceitá-la deixa `http.dispatch`/
/// `http.serve` compilar para nativo (o handler corre na MESMA thread, igual ao interpretador).
fn call_handler(handler: &Value, req: Value) -> Result<Value, String> {
    if !matches!(
        handler,
        Value::Closure { .. } | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_)
    ) && !crate::router::is_router(handler)
    {
        return Err(crate::codes::err(Code::E0531, "handler must be a function or a Router"));
    }
    // callback nativo → interpretador: corre a closure `.az` (ou o router) com o pedido.
    crate::router::call(handler, vec![req])
}

/// `http.dispatch(handler, req)` — corre o handler `.az` sobre um mapa de pedido e
/// devolve a resposta. É a lógica pura de um servidor (request → response),
/// testável sem sockets; o `http.serve` é o mesmo sobre TCP real.
fn http_dispatch(args: &[Value]) -> Result<Value, String> {
    let handler = args.first().ok_or_else(|| crate::codes::err(Code::E0533, "dispatch expects (handler, request)"))?;
    let req = args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "dispatch expects a request map"))?.clone();
    call_handler(handler, req)
}

/// `http.serve(addr | listener, handler, opts?)` — servidor HTTP/1.1 real. Ver
/// [`crate::http_serve`]: uma tarefa do escalonador por ligação, keep-alive, pedido e resposta
/// completos.
fn http_serve(args: &[Value]) -> Result<Value, String> {
    crate::http_serve::serve(args)
}

// ── linalg (tensores como objetos de 1ª classe — o coração do track de IA) ───

/// Lista de números (`Int`/`Float`) → `Vec<f64>` (tensores ML, stats, sci, dist).
fn as_f64_list(v: Option<&Value>, what: &str) -> Result<Vec<f64>, String> {
    match v {
        Some(Value::List(xs)) => {
            let mut out = Vec::with_capacity(xs.borrow().len());
            for item in xs.borrow().iter() {
                out.push(match item {
                    Value::Int(n) => *n as f64,
                    Value::Float(x) => *x,
                    other => {
                        return Err(crate::codes::err(Code::E0531, format!("{what} must be numbers, got {}", crate::value::type_name(other))))
                    }
                });
            }
            Ok(out)
        }
        _ => Err(crate::codes::err(Code::E0533, format!("{what} expects a list of numbers"))),
    }
}

/// `Option<f64>` de uma estatística → `Float`, ou `nil` se vazio/indefinido.
fn stat_val(o: Option<f64>) -> Value {
    o.map(Value::Float).unwrap_or(Value::Nil)
}

/// Versões das funções `stats.*` que, sobre uma lista grande (≥ 2^21 elementos), correm fora do
/// token do escalonador ([`crate::conc::heavy`]) — a conversão para `f64` e o cálculo (a mediana
/// e os quantis ordenam). Só tocam na lista desta tarefa, sem callbacks. Abaixo nada muda.
mod heavy_stats {
    use super::Value;
    /// Maior comprimento entre as listas dos argumentos (`corr` recebe duas).
    fn work(args: &[Value]) -> usize {
        args.iter()
            .filter_map(|a| match a {
                Value::List(xs) => Some(xs.borrow().len()),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }
    macro_rules! heavy {
        ($($f:ident),* $(,)?) => {$(
            pub(super) fn $f(args: &[Value]) -> Result<Value, String> {
                crate::conc::heavy(work(args), || super::$f(args))
            }
        )*};
    }
    heavy!(st_sum, st_mean, st_median, st_min, st_max, st_var, st_std, st_quantile, st_corr, st_mode);
}

fn st_sum(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Float(ayize_stdlib::stats::sum(&as_f64_list(args.first(), "sum")?)))
}
fn st_mean(args: &[Value]) -> Result<Value, String> {
    Ok(stat_val(ayize_stdlib::stats::mean(&as_f64_list(args.first(), "mean")?)))
}
fn st_median(args: &[Value]) -> Result<Value, String> {
    Ok(stat_val(ayize_stdlib::stats::median(&as_f64_list(args.first(), "median")?)))
}
fn st_min(args: &[Value]) -> Result<Value, String> {
    Ok(stat_val(ayize_stdlib::stats::min(&as_f64_list(args.first(), "min")?)))
}
fn st_max(args: &[Value]) -> Result<Value, String> {
    Ok(stat_val(ayize_stdlib::stats::max(&as_f64_list(args.first(), "max")?)))
}
fn st_var(args: &[Value]) -> Result<Value, String> {
    let sample = matches!(args.get(1), Some(Value::Bool(true)));
    Ok(stat_val(ayize_stdlib::stats::variance(&as_f64_list(args.first(), "var")?, sample)))
}
fn st_std(args: &[Value]) -> Result<Value, String> {
    let sample = matches!(args.get(1), Some(Value::Bool(true)));
    Ok(stat_val(ayize_stdlib::stats::std(&as_f64_list(args.first(), "std")?, sample)))
}
fn st_quantile(args: &[Value]) -> Result<Value, String> {
    let q = as_float(args, 1, "quantile q")?;
    Ok(stat_val(ayize_stdlib::stats::quantile(&as_f64_list(args.first(), "quantile")?, q)))
}
fn st_corr(args: &[Value]) -> Result<Value, String> {
    let xs = as_f64_list(args.first(), "corr xs")?;
    let ys = as_f64_list(args.get(1), "corr ys")?;
    Ok(stat_val(ayize_stdlib::stats::correlation(&xs, &ys)))
}
/// `stats.mode(xs)` → o valor mais frequente (o primeiro, em empate), ou nil se vazio.
fn st_mode(args: &[Value]) -> Result<Value, String> {
    let xs = as_f64_list(args.first(), "mode")?;
    if xs.is_empty() {
        return Ok(Value::Nil);
    }
    let mut best = xs[0];
    let mut best_n = 0usize;
    for &v in &xs {
        let n = xs.iter().filter(|&&w| w == v).count();
        if n > best_n {
            best_n = n;
            best = v;
        }
    }
    Ok(Value::Float(best))
}
/// `stats.normal_pdf(x, mean, std)` — densidade da normal; `std > 0`.
fn st_normal_pdf(args: &[Value]) -> Result<Value, String> {
    let (x, mu, sd) = (as_float(args, 0, "normal_pdf")?, as_float(args, 1, "normal_pdf")?, as_float(args, 2, "normal_pdf")?);
    if sd <= 0.0 {
        return Err(crate::codes::err(Code::E0534, "normal_pdf: std must be > 0"));
    }
    let z = (x - mu) / sd;
    Ok(Value::Float((-0.5 * z * z).exp() / (sd * (2.0 * std::f64::consts::PI).sqrt())))
}
/// `stats.normal_cdf(x, mean, std)` — função de distribuição acumulada (via erf).
fn st_normal_cdf(args: &[Value]) -> Result<Value, String> {
    let (x, mu, sd) = (as_float(args, 0, "normal_cdf")?, as_float(args, 1, "normal_cdf")?, as_float(args, 2, "normal_cdf")?);
    if sd <= 0.0 {
        return Err(crate::codes::err(Code::E0534, "normal_cdf: std must be > 0"));
    }
    Ok(Value::Float(0.5 * (1.0 + erf((x - mu) / (sd * std::f64::consts::SQRT_2)))))
}
/// erf por aproximação de Abramowitz & Stegun 7.1.26 (|erro| < 1.5e-7).
fn erf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * (-x * x).exp();
    sign * y
}

fn la_matrix(args: &[Value]) -> Result<Value, String> {
    let rows = need_count(args, "matrix")?;
    // `cols` negativo era convertido com `as usize` (−1 → usize::MAX): recusado antes do cast.
    let cols = req_count(args, 1, "cols")?;
    let data = as_f64_list(args.get(2), "matrix data")?;
    Ok(match ayize_stdlib::linalg::Tensor::matrix(rows, cols, data) {
        Ok(t) => ok(obj("Tensor", t)),
        Err(e) => err(e),
    })
}

fn la_vector(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Tensor", ayize_stdlib::linalg::Tensor::vector(as_f64_list(args.first(), "vector data")?)))
}

/// `linalg.num_threads()` — nº de workers que o paralelismo do runtime usa.
fn la_num_threads(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Int(ayize_stdlib::linalg::num_threads() as i64))
}

/// `linalg.device()` → nome do device de cálculo activo ("gpu-cuda(...)"/"gpu-wgpu(...)"/"cpu").
/// Torna a presença da GPU um facto consultável, não uma troca de modo silenciosa.
fn la_device(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(ayize_stdlib::linalg::device_name().into()))
}

/// `linalg.gpu_threshold() -> int`: limiar activo (`m·n·k`) de despacho para a GPU.
fn la_gpu_threshold(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Int(i64::try_from(ayize_stdlib::linalg::gpu_threshold()).unwrap_or(i64::MAX)))
}

/// `linalg.set_gpu_threshold(n: int) -> int`: fixa o limiar e devolve o anterior. `n < 0` → E0534.
fn la_set_gpu_threshold(args: &[Value]) -> Result<Value, String> {
    let n = need_count(args, "set_gpu_threshold")?;
    let prev = ayize_stdlib::linalg::set_gpu_threshold(n);
    Ok(Value::Int(i64::try_from(prev).unwrap_or(i64::MAX)))
}

// ── math: funções numéricas (aceitam int ou float; devolvem float, exceto floor/ceil/
// round/abs que preservam inteiros úteis para indexar) ──────────────────────────────────
fn math_sqrt(a: &[Value]) -> Result<Value, String> { math_arity(a, "sqrt", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "sqrt")?.sqrt()))
}
fn math_exp(a: &[Value]) -> Result<Value, String> { math_arity(a, "exp", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "exp")?.exp()))
}
fn math_ln(a: &[Value]) -> Result<Value, String> { math_arity(a, "ln", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "ln")?.ln()))
}
fn math_log10(a: &[Value]) -> Result<Value, String> { math_arity(a, "log10", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "log10")?.log10()))
}
fn math_sin(a: &[Value]) -> Result<Value, String> { math_arity(a, "sin", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "sin")?.sin()))
}
fn math_cos(a: &[Value]) -> Result<Value, String> { math_arity(a, "cos", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "cos")?.cos()))
}
fn math_tan(a: &[Value]) -> Result<Value, String> { math_arity(a, "tan", 1, 1)?;
    Ok(Value::Float(as_float(a, 0, "tan")?.tan()))
}
fn math_floor(a: &[Value]) -> Result<Value, String> { math_arity(a, "floor", 1, 1)?;
    Ok(Value::Int(as_float(a, 0, "floor")?.floor() as i64))
}
fn math_ceil(a: &[Value]) -> Result<Value, String> { math_arity(a, "ceil", 1, 1)?;
    Ok(Value::Int(as_float(a, 0, "ceil")?.ceil() as i64))
}
/// `math.round(x)` → `int`, a metade para longe de zero (`2.5 → 3`). `math.round(x, casas)` →
/// `float` com `casas` (0 a 22) casas decimais, com a MESMA regra sobre o valor exacto do `double`
/// (`0.125 → 0.13`; `2.675`, que é `2.67499999…`, dá `2.67`). Antes, o segundo argumento era
/// ignorado em silêncio e `math.round(3.14159, 2)` dava `3`. Um `int` com casas fica igual.
fn math_round(a: &[Value]) -> Result<Value, String> { math_arity(a, "round", 1, 2)?;
    let Some(d) = a.get(1) else {
        return Ok(Value::Int(as_float(a, 0, "round")?.round() as i64));
    };
    let d = as_int(d, "round digits")?;
    if !(0..=22).contains(&d) {
        return Err(crate::codes::err(Code::E0534, format!("round: digits must be between 0 and 22, got {d}")));
    }
    if let Some(Value::Int(n)) = a.first() {
        return Ok(Value::Int(*n));
    }
    Ok(Value::Float(round_digits(as_float(a, 0, "round")?, d as u32)))
}

/// Arredonda `x` a `d` casas decimais (`d <= 22`), a metade para longe de zero, sobre o valor
/// EXACTO de `x` (`m·2^e`): `x·10^d = m·10^d / 2^s` em inteiros (`m < 2^53`, `10^22 < 2^74`, cabe
/// em `u128`), e o resultado lê-se de `"{q}e-{d}"`, que o `parse` arredonda correctamente.
fn round_digits(x: f64, d: u32) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let bits = x.abs().to_bits();
    let (exp, frac) = (((bits >> 52) & 0x7ff) as i32, bits & ((1u64 << 52) - 1));
    // subnormal: expoente efectivo 1, sem o 1 implícito
    let (m, e) = if exp == 0 { (frac, 1 - 1075) } else { (frac | (1u64 << 52), exp - 1075) };
    if e >= 0 {
        return x; // já é inteiro
    }
    let s = (-e) as u32;
    let n = (m as u128) * 10u128.pow(d);
    let q = if s >= 128 {
        0 // |x·10^d| < 2^127 / 2^128 < 0.5
    } else {
        let (q, r) = (n >> s, n & ((1u128 << s) - 1));
        if r >= (1u128 << (s - 1)) { q + 1 } else { q }
    };
    let v: f64 = format!("{q}e-{d}").parse().unwrap_or(0.0);
    v.copysign(x)
}
fn math_pow(a: &[Value]) -> Result<Value, String> { math_arity(a, "pow", 2, 2)?;
    Ok(Value::Float(as_float(a, 0, "pow")?.powf(as_float(a, 1, "pow")?)))
}
/// `abs` preserva o tipo: int → int, float → float.
fn math_abs(a: &[Value]) -> Result<Value, String> { math_arity(a, "abs", 1, 1)?;
    match a.first() {
        Some(Value::Int(n)) => n.checked_abs().map(Value::Int).ok_or_else(|| int_overflow(&format!("abs({n})"))),
        Some(Value::Float(x)) => Ok(Value::Float(x.abs())),
        Some(v @ Value::Num(k, bits)) => {
            let negative = crate::num::as_f64(v).is_some_and(|x| x.is_sign_negative());
            if negative { crate::num::neg(*k, *bits).map_err(|e| e.into_message()) } else { Ok(v.clone()) }
        }
        Some(other) => Err(format!("{}: abs expects a number, got {}", Code::E0531.as_str(), crate::value::type_name(other))),
        None => Err(crate::codes::err(Code::E0533, "abs is missing an argument")),
    }
}
/// `min`/`max` comparam numericamente e devolvem o valor vencedor (tipo preservado).
fn math_min(a: &[Value]) -> Result<Value, String> { math_arity(a, "min", 2, 2)?;
    let (x, y) = (as_float(a, 0, "min")?, as_float(a, 1, "min")?);
    Ok(if x <= y { a[0].clone() } else { a[1].clone() })
}
fn math_max(a: &[Value]) -> Result<Value, String> { math_arity(a, "max", 2, 2)?;
    let (x, y) = (as_float(a, 0, "max")?, as_float(a, 1, "max")?);
    Ok(if x >= y { a[0].clone() } else { a[1].clone() })
}

// novas funções escalares (trig inversa/hiperbólica, logs, utilitários, testes IEEE)
fn math_asin(a: &[Value]) -> Result<Value, String> { math_arity(a, "asin", 1, 1)?; Ok(Value::Float(as_float(a, 0, "asin")?.asin())) }
fn math_acos(a: &[Value]) -> Result<Value, String> { math_arity(a, "acos", 1, 1)?; Ok(Value::Float(as_float(a, 0, "acos")?.acos())) }
fn math_atan(a: &[Value]) -> Result<Value, String> { math_arity(a, "atan", 1, 1)?; Ok(Value::Float(as_float(a, 0, "atan")?.atan())) }
fn math_atan2(a: &[Value]) -> Result<Value, String> { math_arity(a, "atan2", 2, 2)?;
    Ok(Value::Float(as_float(a, 0, "atan2")?.atan2(as_float(a, 1, "atan2")?)))
}
fn math_sinh(a: &[Value]) -> Result<Value, String> { math_arity(a, "sinh", 1, 1)?; Ok(Value::Float(as_float(a, 0, "sinh")?.sinh())) }
fn math_cosh(a: &[Value]) -> Result<Value, String> { math_arity(a, "cosh", 1, 1)?; Ok(Value::Float(as_float(a, 0, "cosh")?.cosh())) }
fn math_tanh(a: &[Value]) -> Result<Value, String> { math_arity(a, "tanh", 1, 1)?; Ok(Value::Float(as_float(a, 0, "tanh")?.tanh())) }
fn math_log2(a: &[Value]) -> Result<Value, String> { math_arity(a, "log2", 1, 1)?; Ok(Value::Float(as_float(a, 0, "log2")?.log2())) }
fn math_log(a: &[Value]) -> Result<Value, String> { math_arity(a, "log", 2, 2)?;
    Ok(Value::Float(as_float(a, 0, "log")?.log(as_float(a, 1, "log")?)))
}
fn math_hypot(a: &[Value]) -> Result<Value, String> { math_arity(a, "hypot", 2, 2)?;
    Ok(Value::Float(as_float(a, 0, "hypot")?.hypot(as_float(a, 1, "hypot")?)))
}
fn math_cbrt(a: &[Value]) -> Result<Value, String> { math_arity(a, "cbrt", 1, 1)?; Ok(Value::Float(as_float(a, 0, "cbrt")?.cbrt())) }
fn math_signum(a: &[Value]) -> Result<Value, String> { math_arity(a, "signum", 1, 1)?;
    // preserva int/float (signum de int → int)
    Ok(match a.first() {
        Some(Value::Int(n)) => Value::Int(n.signum()),
        _ => Value::Float(as_float(a, 0, "signum")?.signum()),
    })
}
fn math_clamp(a: &[Value]) -> Result<Value, String> { math_arity(a, "clamp", 3, 3)?;
    let (x, lo, hi) = (as_float(a, 0, "clamp")?, as_float(a, 1, "clamp")?, as_float(a, 2, "clamp")?);
    if lo > hi {
        return Err(crate::codes::err(Code::E0534, "clamp: lo must be <= hi"));
    }
    Ok(Value::Float(x.clamp(lo, hi)))
}
/// Um resultado inteiro que não cabe em `int`: E0521, como em `a + b`.
#[cold]
fn int_overflow(what: &str) -> String {
    crate::codes::err(Code::E0521, format!("integer overflow: math.{what} does not fit in int"))
}
/// Os dois inteiros de `gcd`/`lcm` e o seu maior divisor comum. Sem sinal, porque `|int mínimo|` não
/// cabe em `i64`.
fn two_ints_gcd(a: &[Value], what: &str) -> Result<(i64, i64, u64), String> {
    math_arity(a, what, 2, 2)?;
    let int = |i: usize| {
        as_int(a.get(i).ok_or_else(|| crate::codes::err(Code::E0533, format!("{what} needs two integers")))?, what)
    };
    let (x, y) = (int(0)?, int(1)?);
    let (mut g, mut r) = (x.unsigned_abs(), y.unsigned_abs());
    while r != 0 {
        (g, r) = (r, g % r);
    }
    Ok((x, y, g))
}
fn math_gcd(a: &[Value]) -> Result<Value, String> {
    let (x, y, g) = two_ints_gcd(a, "gcd")?;
    i64::try_from(g).map(Value::Int).map_err(|_| int_overflow(&format!("gcd({x}, {y})")))
}
fn math_lcm(a: &[Value]) -> Result<Value, String> {
    let (x, y, g) = two_ints_gcd(a, "lcm")?;
    if x == 0 || y == 0 {
        return Ok(Value::Int(0));
    }
    (x.unsigned_abs() / g)
        .checked_mul(y.unsigned_abs())
        .and_then(|m| i64::try_from(m).ok())
        .map(Value::Int)
        .ok_or_else(|| int_overflow(&format!("lcm({x}, {y})")))
}
fn math_is_nan(a: &[Value]) -> Result<Value, String> { math_arity(a, "is_nan", 1, 1)?; Ok(Value::Bool(as_float(a, 0, "is_nan")?.is_nan())) }
fn math_is_inf(a: &[Value]) -> Result<Value, String> { math_arity(a, "is_inf", 1, 1)?; Ok(Value::Bool(as_float(a, 0, "is_inf")?.is_infinite())) }
fn math_is_finite(a: &[Value]) -> Result<Value, String> { math_arity(a, "is_finite", 1, 1)?; Ok(Value::Bool(as_float(a, 0, "is_finite")?.is_finite())) }

/// Quantos argumentos uma função do `math` aceita. Sem isto, um argumento a mais era ignorado em
/// silêncio (`math.sqrt(4.0, 9)` dava `2.0`, `math.round(x, 2)` dava um inteiro).
fn math_arity(a: &[Value], name: &str, min: usize, max: usize) -> Result<(), String> {
    if a.len() > max || a.len() < min {
        let want = if min == max { format!("{min}") } else { format!("{min} or {max}") };
        let s = if max == 1 { "" } else { "s" };
        return Err(crate::codes::err(Code::E0533, format!("math.{name} takes {want} argument{s}, got {}", a.len())));
    }
    Ok(())
}

/// O módulo `math`: funções escalares + constantes (`pi`/`e`/`tau`/`inf`/`nan`).
fn math_module() -> Value {
    let fns: &[(&str, NativeFnPtr)] = &[
        ("sqrt", math_sqrt), ("exp", math_exp), ("ln", math_ln), ("log10", math_log10),
        ("log2", math_log2), ("log", math_log), ("sin", math_sin), ("cos", math_cos),
        ("tan", math_tan), ("asin", math_asin), ("acos", math_acos), ("atan", math_atan),
        ("atan2", math_atan2), ("sinh", math_sinh), ("cosh", math_cosh), ("tanh", math_tanh),
        ("floor", math_floor), ("ceil", math_ceil), ("round", math_round), ("abs", math_abs),
        ("pow", math_pow), ("min", math_min), ("max", math_max), ("hypot", math_hypot),
        ("cbrt", math_cbrt), ("signum", math_signum), ("clamp", math_clamp), ("gcd", math_gcd),
        ("lcm", math_lcm), ("is_nan", math_is_nan), ("is_inf", math_is_inf),
        ("is_finite", math_is_finite),
    ];
    let mut items: HashMap<String, Value> =
        fns.iter().map(|(k, f)| (k.to_string(), Value::NativeFn(*f))).collect();
    items.insert("pi".to_string(), Value::Float(std::f64::consts::PI));
    items.insert("e".to_string(), Value::Float(std::f64::consts::E));
    items.insert("tau".to_string(), Value::Float(std::f64::consts::TAU));
    items.insert("inf".to_string(), Value::Float(f64::INFINITY));
    items.insert("nan".to_string(), Value::Float(f64::NAN));
    Value::Module { name: Rc::new("math".to_string()), items: Rc::new(items) }
}

/// `linalg.randn(rows, cols, seed)` — tensor `rows×cols` com entradas ~N(0, 1/√cols)
/// (init estável p/ matmul), **determinístico** pela `seed` (pilar: mesma seed → mesmos pesos).
fn la_randn(args: &[Value]) -> Result<Value, String> {
    let rows = req_count(args, 0, "randn rows")?;
    let cols = req_count(args, 1, "randn cols")?;
    let numel = check_numel(&[rows, cols], "randn")?;
    let seed = as_int(args.get(2).ok_or_else(|| crate::codes::err(Code::E0533, "randn expects a seed"))?, "randn")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    let std = 1.0 / (cols.max(1) as f64).sqrt();
    let data: Vec<f64> = (0..numel).map(|_| rng.normal(0.0, std)).collect();
    Ok(obj("Tensor", ayize_stdlib::linalg::Tensor { shape: vec![rows, cols], data }))
}

fn la_zeros(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Tensor", ayize_stdlib::linalg::Tensor::zeros(alloc_shape(args, "zeros")?)))
}

/// O nº de elementos de uma forma; E0534 se um tensor assim não se pode endereçar (o `vec!` abortava
/// com «capacity overflow», que chegava ao `.az` como E0500).
fn check_numel(shape: &[usize], what: &str) -> Result<usize, String> {
    shape
        .iter()
        .try_fold(1usize, |n, &d| n.checked_mul(d))
        .filter(|&n| n <= isize::MAX as usize / std::mem::size_of::<f64>())
        .ok_or_else(|| crate::codes::err(Code::E0534, format!("{what}: a tensor of shape {shape:?} does not fit in memory")))
}

/// A forma (1.º argumento) de um tensor a criar.
fn alloc_shape(args: &[Value], what: &str) -> Result<Vec<usize>, String> {
    let shape = arg_shape(args.first(), what)?;
    check_numel(&shape, what)?;
    Ok(shape)
}

/// Lê uma forma (lista de inteiros >= 0) de um argumento.
fn arg_shape(v: Option<&Value>, what: &str) -> Result<Vec<usize>, String> {
    match v {
        Some(Value::List(xs)) => {
            let mut s = Vec::new();
            for item in xs.borrow().iter() {
                let n = as_int(item, what)?;
                if n < 0 {
                    return Err(format!("{}: {what} dims must be non-negative", Code::E0534.as_str()));
                }
                s.push(n as usize);
            }
            Ok(s)
        }
        _ => Err(format!("{}: {what} expects a shape list", Code::E0533.as_str())),
    }
}

fn la_ones(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Tensor", ayize_stdlib::linalg::full(alloc_shape(args, "ones")?, 1.0)))
}

fn la_full(args: &[Value]) -> Result<Value, String> {
    let shape = alloc_shape(args, "full")?;
    let v = as_float(args, 1, "full value")?;
    Ok(obj("Tensor", ayize_stdlib::linalg::full(shape, v)))
}

fn la_arange(args: &[Value]) -> Result<Value, String> {
    let n = need_count(args, "arange")?;
    check_numel(&[n], "arange")?;
    let start = args.get(1).map(|_| as_float(args, 1, "arange start")).transpose()?.unwrap_or(0.0);
    let step = args.get(2).map(|_| as_float(args, 2, "arange step")).transpose()?.unwrap_or(1.0);
    Ok(obj("Tensor", ayize_stdlib::linalg::arange(n, start, step)))
}

/// Extrai um `&Tensor` de um argumento `Value::Object`.
// ── dlpack: interop zero-copy de tensores (Parte 15) ─────────────────────────
/// `dlpack.capsule(tensor)` → um capsule DLPack opaco (o handle de interop FFI).
fn dlpack_capsule(args: &[Value]) -> Result<Value, String> {
    let t = arg_tensor(args, 0, "capsule")?;
    Ok(obj("DlCapsule", ayize_stdlib::dlpack::Capsule::from_tensor(t)))
}

/// `dlpack.from_capsule(capsule)` → reimporta o capsule para um `Tensor` (valida
/// dtype/device/contiguidade; erra se não for f64/CPU/contíguo).
fn dlpack_from_capsule(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "DlCapsule" => {
            let cap = data
                .downcast_ref::<ayize_stdlib::dlpack::Capsule>()
                .ok_or_else(|| crate::codes::err(Code::E0531, "from_capsule: corrupt capsule"))?;
            Ok(obj("Tensor", cap.to_tensor()?))
        }
        _ => Err(crate::codes::err(Code::E0531, "from_capsule expects a DLPack capsule")),
    }
}

/// `dlpack.describe(tensor)` → `{shape, dtype, device}` (a vista DLPack, sem copiar dados).
fn dlpack_describe(args: &[Value]) -> Result<Value, String> {
    let t = arg_tensor(args, 0, "describe")?;
    let (shape, dtype, device) = ayize_stdlib::dlpack::Capsule::from_tensor(t).describe();
    Ok(map_v(vec![
        ("shape".into(), list_v(shape.into_iter().map(|d| Value::Int(d as i64)).collect())),
        ("dtype".into(), str_v(&dtype)),
        ("device".into(), str_v(&device)),
    ]))
}

fn arg_tensor<'a>(args: &'a [Value], i: usize, method: &str) -> Result<&'a ayize_stdlib::linalg::Tensor, String> {
    match args.get(i) {
        Some(Value::Object { data, .. }) => data
            .downcast_ref::<ayize_stdlib::linalg::Tensor>()
            .ok_or_else(|| format!("{}: `{method}` expects a tensor argument", Code::E0531.as_str())),
        _ => Err(format!("{}: `{method}` expects a tensor argument", Code::E0531.as_str())),
    }
}

/// Métodos de `Tensor` O(n) (ou mais) que só tocam nos dados do tensor e em argumentos
/// numéricos/tensores — NUNCA chamam código `.az` — e por isso podem correr fora do token do
/// escalonador num tensor grande ([`crate::conc::heavy`]). Os `matmul*`/`bmm` já tratam do seu
/// trabalho (m·k·n) por dentro.
const TENSOR_HEAVY_METHODS: &[&str] = &[
    "add", "sub", "mul", "div", "scale", "exp", "log", "sqrt", "abs", "sin", "cos", "neg", "pow",
    "sum", "mean", "max", "min", "var", "std", "relu", "softmax", "argmax", "is_finite", "dot",
    "transpose", "permute", "slice", "reshape",
];

/// Maior nº de elementos entre os `Tensor`/`Var` de `args` (0 se não houver) — o trabalho de uma
/// operação elemento-a-elemento sobre eles. Saturado.
fn tensor_args_numel(args: &[Value]) -> usize {
    let n = |s: &[usize]| s.iter().fold(1usize, |acc, &d| acc.saturating_mul(d));
    args.iter()
        .filter_map(|a| match a {
            Value::Object { data, .. } => data
                .downcast_ref::<ayize_stdlib::linalg::Tensor>()
                .map(|t| t.data.len())
                .or_else(|| data.downcast_ref::<ayize_stdlib::autograd::Var>().map(|v| n(&v.shape()))),
            Value::List(xs) => Some(
                xs.borrow()
                    .iter()
                    .filter_map(|x| match x {
                        Value::Object { data, .. } => {
                            data.downcast_ref::<ayize_stdlib::autograd::Var>().map(|v| n(&v.shape()))
                        }
                        _ => None,
                    })
                    .fold(0usize, usize::saturating_add),
            ),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

fn tensor_method(t: &ayize_stdlib::linalg::Tensor, method: &str, args: &[Value]) -> Result<Value, String> {
    crate::arity::check_object("Tensor", method, args)?;
    // Um método elemento-a-elemento/redução num tensor enorme não segura o escalonador (como o
    // `@` e os operadores — auditoria 2026-12). Abaixo do limiar nada muda.
    if TENSOR_HEAVY_METHODS.contains(&method) {
        let work = t.data.len().max(tensor_args_numel(args));
        return crate::conc::heavy(work, || tensor_method_inner(t, method, args));
    }
    tensor_method_inner(t, method, args)
}

fn tensor_method_inner(t: &ayize_stdlib::linalg::Tensor, method: &str, args: &[Value]) -> Result<Value, String> {
    use ayize_stdlib::linalg;
    let tensor = |r: Result<linalg::Tensor, String>| r.map(|t| obj("Tensor", t));
    match method {
        "shape" => Ok(str_or_int_list(&t.shape)),
        "to_list" => {
            Ok(Value::list(t.data.iter().map(|x| Value::Float(*x)).collect()))
        }
        // Matmuls grandes correm fora do token do escalonador (`conc::heavy`).
        "matmul" => {
            let o = arg_tensor(args, 0, "matmul")?;
            tensor(crate::conc::heavy(matmul_macs(&t.shape, &o.shape), || linalg::matmul(t, o)))
        }
        // GEMM de precisão mista (AEP-0024): f16/bf16 na GPU (CUDA), arredondado no CPU sem GPU.
        "matmul_f16" => {
            let o = arg_tensor(args, 0, "matmul_f16")?;
            tensor(crate::conc::heavy(matmul_macs(&t.shape, &o.shape), || linalg::matmul_f16(t, o)))
        }
        "matmul_bf16" => {
            let o = arg_tensor(args, 0, "matmul_bf16")?;
            tensor(crate::conc::heavy(matmul_macs(&t.shape, &o.shape), || linalg::matmul_bf16(t, o)))
        }
        // Ponte de volta ao mundo tabular: Tensor 2-D → Frame com os nomes de coluna dados.
        "to_frame" => {
            let names = arg_str_list(args, 0, "to_frame")?;
            ayize_stdlib::frame::Frame::from_tensor(t, &names).map(|fr| obj("Frame", fr))
        }
        // matmul PARALELO: divide as linhas por workers (std::thread) no runtime —
        // o paralelismo "real" do modelo Ayize (orquestra no .az, paraleliza no runtime).
        "matmul_parallel" => {
            let other = arg_tensor(args, 0, "matmul_parallel")?;
            let threads = match args.get(1) {
                Some(Value::Int(n)) if *n >= 1 => *n as usize,
                None => linalg::num_threads(),
                _ => return Err(crate::codes::err(Code::E0534, "matmul_parallel threads must be a positive integer")),
            };
            tensor(crate::conc::heavy(matmul_macs(&t.shape, &other.shape), || {
                linalg::matmul_parallel(t, other, threads)
            }))
        }
        // Elemento-a-elemento COM broadcasting (n-d) — `add`/`sub`/`mul`/`div`.
        "add" => tensor(linalg::ewise(t, arg_tensor(args, 0, "add")?, |x, y| x + y)),
        "sub" => tensor(linalg::ewise(t, arg_tensor(args, 0, "sub")?, |x, y| x - y)),
        "mul" => tensor(linalg::ewise(t, arg_tensor(args, 0, "mul")?, |x, y| x * y)),
        "div" => tensor(linalg::ewise(t, arg_tensor(args, 0, "div")?, |x, y| x / y)),
        "scale" => Ok(obj("Tensor", linalg::scale(t, as_float(args, 0, "scale")?))),
        // Ufuncs (n-d, mantêm a forma).
        "exp" => Ok(obj("Tensor", linalg::map_unary(t, |x| x.exp()))),
        "log" => Ok(obj("Tensor", linalg::map_unary(t, |x| x.ln()))),
        "sqrt" => Ok(obj("Tensor", linalg::map_unary(t, |x| x.sqrt()))),
        "abs" => Ok(obj("Tensor", linalg::map_unary(t, |x| x.abs()))),
        "sin" => Ok(obj("Tensor", linalg::map_unary(t, |x| x.sin()))),
        "cos" => Ok(obj("Tensor", linalg::map_unary(t, |x| x.cos()))),
        "neg" => Ok(obj("Tensor", linalg::map_unary(t, |x| -x))),
        "pow" => {
            let p = as_float(args, 0, "pow")?;
            Ok(obj("Tensor", linalg::map_unary(t, |x| x.powf(p))))
        }
        // Reduções por eixo (sem argumento = reduz tudo → escalar).
        "sum" => reduce_method(t, args, 0.0, |a, b| a + b, false),
        "mean" => reduce_method(t, args, 0.0, |a, b| a + b, true),
        "max" => reduce_method(t, args, f64::NEG_INFINITY, f64::max, false),
        "min" => reduce_method(t, args, f64::INFINITY, f64::min, false),
        // Forma (n-d): reshape e permute (generaliza transpose).
        "reshape" => tensor(linalg::reshape(t, arg_shape(args.first(), "reshape")?)),
        "permute" => {
            let axes = arg_shape(args.first(), "permute")?;
            tensor(linalg::permute(t, &axes))
        }
        // Slice `[start, end)` ao longo de um eixo; batched matmul; var/std globais.
        "slice" => {
            let axis = as_int(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "slice expects an axis"))?, "slice axis")?;
            let start = as_int(args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "slice expects start"))?, "slice start")?;
            let end = as_int(args.get(2).ok_or_else(|| crate::codes::err(Code::E0533, "slice expects end"))?, "slice end")?;
            if axis < 0 || start < 0 || end < 0 {
                return Err(crate::codes::err(Code::E0534, "slice axis/start/end must be non-negative"));
            }
            tensor(linalg::slice(t, axis as usize, start as usize, end as usize))
        }
        "bmm" => {
            let o = arg_tensor(args, 0, "bmm")?;
            tensor(crate::conc::heavy(matmul_macs(&t.shape, &o.shape), || linalg::bmm(t, o)))
        }
        "var" => Ok(Value::Float(linalg::var_all(t) as f64)),
        "std" => Ok(Value::Float(linalg::var_all(t).sqrt() as f64)),
        "ndim" => Ok(Value::Int(t.shape.len() as i64)),
        "transpose" => tensor(linalg::transpose(t)),
        "dot" => linalg::dot(t, arg_tensor(args, 0, "dot")?).map(Value::Float),
        "relu" => Ok(obj("Tensor", linalg::relu(t))),
        "softmax" => Ok(obj("Tensor", linalg::softmax(t))),
        "argmax" => Ok(Value::Int(linalg::argmax(t) as i64)),
        "is_finite" => Ok(Value::Bool(t.data.iter().all(|x| x.is_finite()))),
        // AEP-0047: o triângulo de um tensor 2-D, e o tipo dos elementos (hoje, sempre f64).
        "tril" => tensor(linalg::tri_keep(t, tri_k(args, "tril")?, true)),
        "triu" => tensor(linalg::tri_keep(t, tri_k(args, "triu")?, false)),
        "dtype" => Ok(Value::Str(Rc::new("f64".to_string()))),
        _ => Err(format!("Tensor has no method `{method}`")),
    }
}

/// Redução por eixo: sem argumento reduz tudo e devolve um `Float`; com um eixo
/// (`Int >= 0`) devolve um `Tensor` com esse eixo removido.
fn reduce_method(
    t: &ayize_stdlib::linalg::Tensor,
    args: &[Value],
    init: f64,
    f: impl Fn(f64, f64) -> f64,
    mean: bool,
) -> Result<Value, String> {
    let axis = match args.first() {
        None => None,
        Some(Value::Int(n)) if *n >= 0 => Some(*n as usize),
        _ => return Err(crate::codes::err(Code::E0534, "axis must be a non-negative integer")),
    };
    let r = ayize_stdlib::linalg::reduce(t, axis, false, init, f, mean)?;
    if axis.is_none() {
        Ok(Value::Float(r.data[0] as f64))
    } else {
        Ok(obj("Tensor", r))
    }
}

// ── Frame colunar (R7) — mini-DataFrame ─────────────────────────────────────

use ayize_stdlib::datetime::{Field, Layout, Timestamp, Unit};
use ayize_stdlib::frame::{self, Cell, Frame};

fn cell_to_value(c: &Cell) -> Value {
    match c {
        Cell::Null => Value::Nil,
        Cell::Int(i) => Value::Int(*i),
        Cell::Float(f) => Value::Float(*f),
        Cell::Str(s) => Value::Str(Rc::new(s.clone())),
        Cell::Bool(b) => Value::Bool(*b),
        Cell::Time(t) => obj("Timestamp", Timestamp(*t)),
    }
}

/// Conversão ESTRITA Value→Cell: um valor não-escalar (lista/mapa/objecto/closure)
/// é ERRO com o tipo e o contexto — a variante leniente (abaixo) coagia-o a Null em
/// silêncio, e uma coluna inteira podia desaparecer em nils sem diagnóstico.
fn value_to_cell_strict(v: &Value, what: &str) -> Result<Cell, String> {
    match v {
        Value::Nil => Ok(Cell::Null),
        Value::Int(i) => Ok(Cell::Int(*i)),
        Value::Float(f) => Ok(Cell::Float(*f)),
        Value::Str(s) => Ok(Cell::Str((**s).clone())),
        Value::Bool(b) => Ok(Cell::Bool(*b)),
        Value::Object { .. } if timestamp(v).is_some() => Ok(timestamp(v).map_or(Cell::Null, |t| Cell::Time(t.0))),
        other => Err(crate::codes::err(Code::E0531,
            format!("{what}: expected a scalar cell value (int/float/string/bool/Timestamp/nil), got {}",
                crate::value::type_name(other)))),
    }
}

/// As células de uma lista de valores. Um valor não-escalar é erro, com o índice.
fn list_to_cells(xs: &[Value], what: &str) -> Result<Vec<Cell>, String> {
    xs.iter().enumerate().map(|(i, v)| value_to_cell_strict(v, &format!("{what}[{i}]"))).collect()
}

fn cells_list(col: &[Cell]) -> Value {
    Value::list(col.iter().map(cell_to_value).collect())
}

/// Lê o modo CSV opcional (2º posicional string OU `mode:` kwarg): "strict" (default)
/// → `false`; "lenient" → `true`. Modo desconhecido → E0534 nomeando o opt-out.
fn csv_mode(args: &[Value], what: &str) -> Result<bool, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["mode", "infer", "dtype", "na"], what)?;
    let mode = match kw.get("mode").or_else(|| pos.get(1)) {
        None => None,
        Some(Value::Str(s)) => Some((**s).clone()),
        Some(_) => {
            return Err(crate::codes::err(
                Code::E0531,
                format!("{what}: `mode` must be a string (\"strict\" or \"lenient\")"),
            ))
        }
    };
    match mode.as_deref() {
        None | Some("strict") => Ok(false),
        Some("lenient") => Ok(true),
        Some(m) => Err(crate::codes::err(
            Code::E0534,
            format!(
                "{what}: unknown csv mode `{m}` (use \"strict\" or \"lenient\", \
                 e.g. {what}(…, \"lenient\") to pad/truncate ragged rows)"
            ),
        )),
    }
}

/// Opções CSV→Frame: `mode:` (ver `csv_mode`), `infer: false` (todas as colunas
/// string), `dtype: {"col": "int"|"float"|"string"|"bool"|"datetime"}` (tipo explícito por coluna)
/// e `na: ["NA", …]` (tokens extra de "em falta"; por omissão só o campo vazio).
fn csv_opts(args: &[Value], what: &str) -> Result<ayize_stdlib::frame::CsvOptions, String> {
    let lenient = csv_mode(args, what)?;
    let (_, kw) = extract_kwargs(args);
    let mut o = ayize_stdlib::frame::CsvOptions { lenient, ..Default::default() };
    match kw.get("infer") {
        None => {}
        Some(Value::Bool(b)) => o.no_infer = !*b,
        Some(_) => return Err(crate::codes::err(Code::E0531, format!("{what}: `infer` must be a bool"))),
    }
    match kw.get("dtype") {
        None => {}
        Some(Value::Map(m)) => {
            for (k, v) in m.borrow().iter() {
                match v {
                    Value::Str(d) => o.dtypes.push((k.clone(), (**d).clone())),
                    _ => {
                        return Err(crate::codes::err(
                            Code::E0531,
                            format!("{what}: dtype for column `{k}` must be a string (int/float/string/bool/datetime)"),
                        ))
                    }
                }
            }
        }
        Some(_) => {
            return Err(crate::codes::err(Code::E0531, format!("{what}: `dtype` must be a map of column → type name")))
        }
    }
    match kw.get("na") {
        None => {}
        Some(Value::List(xs)) => {
            for v in xs.borrow().iter() {
                match v {
                    Value::Str(t) => o.na.push((**t).clone()),
                    _ => return Err(crate::codes::err(Code::E0531, format!("{what}: `na` must be a list of strings"))),
                }
            }
        }
        Some(_) => return Err(crate::codes::err(Code::E0531, format!("{what}: `na` must be a list of strings"))),
    }
    Ok(o)
}

/// Materializa linhas CSV num Frame respeitando as opções (estrito por default).
fn csv_rows_to_frame(rows: Vec<Vec<String>>, opts: &ayize_stdlib::frame::CsvOptions) -> Result<Value, String> {
    Ok(obj("Frame", Frame::from_csv_rows_opts(rows, opts)?))
}

fn data_read_csv(args: &[Value]) -> Result<Value, String> {
    let opts = csv_opts(args, "read_csv")?;
    let path = arg_str(args, 0, "read_csv")?;
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
    let rows = ayize_stdlib::csv::parse(&text)?;
    csv_rows_to_frame(rows, &opts)
}

fn data_from_csv(args: &[Value]) -> Result<Value, String> {
    let opts = csv_opts(args, "from_csv")?;
    let text = arg_str(args, 0, "from_csv")?;
    let rows = ayize_stdlib::csv::parse(&text)?;
    csv_rows_to_frame(rows, &opts)
}

/// `data.from_rows(rows)` onde `rows` é `list[map]` (cada mapa = uma linha,
/// nome→valor já tipado) → Frame. É a ponte SQL→Frame: o `list[map]` que os clientes
/// SQL devolvem materializa-se num Frame colunar (união de chaves, falta → null,
/// tipos preservados/promovidos).
fn data_from_rows(args: &[Value]) -> Result<Value, String> {
    let rows = match args.first() {
        Some(Value::List(xs)) => xs
            .borrow()
            .iter()
            .enumerate()
            .map(|(r, row)| match row {
                Value::Map(m) => m
                    .borrow()
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), value_to_cell_strict(v, &format!("from_rows: row {r}, column `{k}`"))?)))
                    .collect::<Result<Vec<_>, String>>(),
                _ => Err(crate::codes::err(Code::E0531, "from_rows expects a list of maps (one map per row)")),
            })
            .collect::<Result<Vec<_>, String>>()?,
        _ => return Err(crate::codes::err(Code::E0533, "from_rows expects a list of maps")),
    };
    Ok(obj("Frame", Frame::from_rows(rows)))
}

/// `data.from_cols(cols)` onde `cols` é `map[string -> list]` (nome→valores) → Frame.
/// Todas as listas têm de ter o mesmo comprimento (erro claro se não).
fn data_from_cols(args: &[Value]) -> Result<Value, String> {
    let cols = match args.first() {
        Some(Value::Map(m)) => m
            .borrow()
            .iter()
            .map(|(name, v)| match v {
                Value::List(xs) => {
                    Ok((name.clone(), list_to_cells(&xs.borrow(), &format!("from_cols: {name}"))?))
                }
                _ => Err(crate::codes::err(Code::E0531, "from_cols expects a map of name -> list")),
            })
            .collect::<Result<Vec<_>, String>>()?,
        _ => return Err(crate::codes::err(Code::E0533, "from_cols expects a map of name -> list")),
    };
    Ok(obj("Frame", Frame::from_cols(cols)?))
}

/// `data.concat([a, b])` → as linhas de todos os `Frame`s, por ordem.
fn data_concat(args: &[Value]) -> Result<Value, String> {
    let Some(Value::List(xs)) = args.first() else {
        return Err(crate::codes::err(Code::E0533, "concat expects a list of Frames, like data.concat([a, b])"));
    };
    let held: Vec<_> =
        xs.borrow().iter().enumerate().map(|(i, v)| sink_frame(v, "concat", i + 1)).collect::<Result<_, _>>()?;
    let frames: Vec<&Frame> = held.iter().filter_map(|d| d.downcast_ref()).collect();
    crate::conc::heavy(frames.iter().map(|f| frame_cells(f)).sum(), || Frame::concat(&frames)).map(|f| obj("Frame", f))
}

// ── plot (AEP-0076): gráficos de um Frame ──────────────────────────────────────────────────────

/// Os argumentos de uma função do `plot`: a tabela, e o resto pelo nome.
struct PlotArgs<'a> {
    what: &'a str,
    data: Rc<dyn std::any::Any>,
    kw: HashMap<String, Value>,
}

impl<'a> PlotArgs<'a> {
    /// `own` são os nomes desta função; os do título e dos eixos valem em todas.
    fn new(args: &[Value], what: &'a str, own: &[&str]) -> Result<PlotArgs<'a>, String> {
        let (pos, kw) = extract_kwargs(args);
        let allowed: Vec<&str> = own.iter().copied().chain(["title", "x_label", "y_label", "x_unit", "y_unit"]).collect();
        kw_check(&kw, &allowed, what)?;
        match pos {
            [Value::Object { type_name, data }] if type_name.as_str() == "Frame" => Ok(PlotArgs { what, data: data.clone(), kw }),
            [Value::Object { type_name, .. }] if type_name.as_str() == "Lazy" => {
                Err(crate::codes::err(Code::E0531, format!("{what} needs the data, but this is a Lazy\n  hint: run it first, with `collect()`")))
            }
            [other] => Err(crate::codes::err(Code::E0531, format!("{what} expects a Frame, got {}", crate::value::type_name(other)))),
            [] => Err(crate::codes::err(Code::E0533, format!("{what} is missing the Frame"))),
            _ => Err(crate::codes::err(Code::E0533, format!("{what} takes the Frame by position, and the rest by name, as in `title: \"Sales\"`"))),
        }
    }

    fn text(&self, name: &str) -> Result<Option<String>, String> {
        match self.kw.get(name) {
            None => Ok(None),
            Some(Value::Str(s)) => Ok(Some(s.to_string())),
            Some(v) => Err(crate::codes::err(
                Code::E0531,
                format!("{}: `{name}` is a string, got {}", self.what, crate::value::type_name(v)),
            )),
        }
    }

    fn column(&self, name: &str) -> Result<String, String> {
        self.text(name)?.ok_or_else(|| {
            crate::codes::err(Code::E0533, format!("{} needs the column of `{name}`, as in `{name}: \"price\"`", self.what))
        })
    }

    /// Desenha com a tabela e as opções comuns.
    fn draw(&self, f: impl FnOnce(&Frame, &ayize_stdlib::plot::Options) -> Result<Plot, String>) -> Result<Value, String> {
        let opts = ayize_stdlib::plot::Options {
            title: self.text("title")?,
            x_label: self.text("x_label")?,
            y_label: self.text("y_label")?,
            x_unit: self.text("x_unit")?,
            y_unit: self.text("y_unit")?,
        };
        let frame = self.data.downcast_ref::<Frame>().ok_or_else(|| crate::codes::err(Code::E0531, "bad Frame"))?;
        crate::conc::heavy(frame_cells(frame), || f(frame, &opts)).map(|p| obj("Plot", p))
    }
}

type PairPlot = fn(&Frame, &str, &str, Option<&str>, &ayize_stdlib::plot::Options) -> Result<Plot, String>;

/// `line`, `bar` e `scatter` recebem o mesmo.
fn plot_pairs(args: &[Value], what: &str, f: PairPlot) -> Result<Value, String> {
    let a = PlotArgs::new(args, what, &["x", "y", "by"])?;
    let (x, y, by) = (a.column("x")?, a.column("y")?, a.text("by")?);
    a.draw(|t, o| f(t, &x, &y, by.as_deref(), o))
}

fn plot_line(args: &[Value]) -> Result<Value, String> {
    plot_pairs(args, "plot.line", ayize_stdlib::plot::line)
}

fn plot_bar(args: &[Value]) -> Result<Value, String> {
    plot_pairs(args, "plot.bar", ayize_stdlib::plot::bar)
}

fn plot_scatter(args: &[Value]) -> Result<Value, String> {
    plot_pairs(args, "plot.scatter", ayize_stdlib::plot::scatter)
}

fn plot_hist(args: &[Value]) -> Result<Value, String> {
    let a = PlotArgs::new(args, "plot.hist", &["x", "bins"])?;
    let x = a.column("x")?;
    let bins = match a.kw.get("bins") {
        None => None,
        Some(Value::Int(n)) => Some(*n),
        Some(v) => {
            return Err(crate::codes::err(Code::E0531, format!("plot.hist: `bins` is an int, got {}", crate::value::type_name(v))))
        }
    };
    a.draw(|t, o| ayize_stdlib::plot::hist(t, &x, bins, o))
}

fn plot_box(args: &[Value]) -> Result<Value, String> {
    let a = PlotArgs::new(args, "plot.box", &["y", "x"])?;
    let (y, x) = (a.column("y")?, a.text("x")?);
    a.draw(|t, o| ayize_stdlib::plot::boxes(t, &y, x.as_deref(), o))
}

fn plot_heatmap(args: &[Value]) -> Result<Value, String> {
    PlotArgs::new(args, "plot.heatmap", &[])?.draw(ayize_stdlib::plot::heatmap)
}

fn plot_method(p: &Plot, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "save" => {
            at_most(args, 1, "Plot.save")?;
            let path = arg_str(args, 0, "Plot.save")?;
            crate::conc::blocking(|| p.save(&path)).map(|()| Value::Nil)
        }
        "to_svg" => {
            at_most(args, 0, "Plot.to_svg")?;
            Ok(Value::Str(Rc::new(p.to_svg())))
        }
        "to_html" => {
            at_most(args, 0, "Plot.to_html")?;
            Ok(Value::Str(Rc::new(p.to_html())))
        }
        other => Err(crate::codes::err(Code::E0542, format!("Plot has no method `{other}` (try save/to_svg/to_html)"))),
    }
}

/// `data.frame()` → Frame vazio (zero colunas, zero linhas).
fn data_frame(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Frame", Frame::empty()))
}

/// `data.column(list)` → uma Column (série tipada) a partir de uma lista de valores.
/// É o mesmo tipo `Column` que `df["coluna"]` devolve.
fn data_column(args: &[Value]) -> Result<Value, String> {
    match args.first() {
        Some(Value::List(xs)) => {
            let col: Vec<Cell> = frame::coerce_column(list_to_cells(&xs.borrow(), "column: values")?);
            Ok(column_obj(col, None))
        }
        _ => Err(crate::codes::err(Code::E0533, "column expects a list of values")),
    }
}

// ── data.scan_* / data.sink_* (AEP-0035): tabelas em lotes ─────────────────────────────────────

/// Os argumentos comuns dos `scan_*`: o caminho (ficheiro ou glob), `columns:` e `batch_rows:`.
/// `where:` só existe no `scan_parquet` (os outros formatos não guardam estatísticas por bloco):
/// nos outros é um erro que o diz, em vez de ser ignorado.
fn scan_common(
    args: &[Value],
    what: &str,
    extra: &[&str],
) -> Result<(String, Option<Vec<String>>, usize), String> {
    let (pos, kw) = extract_kwargs(args);
    if kw.contains_key("where") && !extra.contains(&"where") {
        return Err(crate::codes::err(
            Code::E0534,
            format!("{what}: `where:` only works in scan_parquet (it skips row groups by their min/max statistics, which CSV and IPC files do not have) — filter each batch with df.filter"),
        ));
    }
    let mut allowed = vec!["columns", "batch_rows"];
    allowed.extend_from_slice(extra);
    kw_check(&kw, &allowed, what)?;
    let path = arg_str(pos, 0, what)?;
    let columns = match kw.get("columns") {
        None => None,
        Some(v) => Some(arg_str_list(std::slice::from_ref(v), 0, &format!("{what} columns:"))?),
    };
    let batch_rows = if kw.contains_key("batch_rows") {
        kw_int(&kw, "batch_rows", pos, usize::MAX, what)?
    } else {
        ayize_stdlib::scan::DEFAULT_BATCH_ROWS
    };
    Ok((path, columns, batch_rows))
}

/// Um `Iter` de `Frame`s sobre uma fonte de lotes. O ficheiro só é lido quando um terminal pede
/// o próximo lote.
fn frames_iter(mut src: impl ayize_stdlib::scan::FrameSource + 'static) -> Value {
    crate::fp::iter_source(move || {
        // Ler um lote pode esperar pelo disco ou pela rede: as outras tarefas continuam a correr.
        let f = crate::conc::blocking(|| src.next_frame())?;
        Ok(f.map(|f| obj("Frame", f)))
    })
}

/// Abre um scan (o primeiro ficheiro abre já), fora do token do escalonador.
fn open_scan(
    path: &str,
    open: impl FnMut(&ayize_stdlib::scan::Loc) -> Result<Box<dyn ayize_stdlib::scan::FrameSource>, String> + 'static,
) -> Result<Value, String> {
    let src = crate::conc::blocking(|| ayize_stdlib::scan::MultiFile::new(path, Box::new(open)))?;
    Ok(frames_iter(src))
}

/// O `where:` do `scan_parquet`: `{"col": [op, valor]}` ou `{"col": [[op, valor], …]}`, com
/// `op` em `>`, `>=`, `<`, `<=`, `==`, `!=`. Todos os termos têm de valer (um E).
fn scan_where(v: Option<&Value>) -> Result<Vec<ayize_stdlib::scan::Pred>, String> {
    use ayize_stdlib::scan::{Bound, Op, Pred};
    let shape = "scan_parquet where: expected a map like {\"col\": [\">\", 0]} or {\"col\": [[\">=\", 0], [\"<\", 10]]}";
    let bad = |m: String| crate::codes::err(Code::E0562, m);
    let Some(v) = v else { return Ok(Vec::new()) };
    let Value::Map(m) = v else { return Err(bad(shape.to_string())) };
    let term = |col: &str, t: &Value| -> Result<Pred, String> {
        let Value::List(xs) = t else { return Err(bad(format!("{shape}; `{col}` has {}", crate::value::type_name(t)))) };
        let xs = xs.borrow();
        let (Some(Value::Str(op)), Some(val), 2) = (xs.first(), xs.get(1), xs.len()) else {
            return Err(bad(format!("{shape}; `{col}` is not [op, value]")));
        };
        let op = Op::parse(op).ok_or_else(|| {
            bad(format!("scan_parquet where: `{col}` has the operator {op:?}; use >, >=, <, <=, == or !="))
        })?;
        let value = match val {
            Value::Int(i) => Bound::Int(*i),
            Value::Float(f) if f.is_nan() => return Err(bad(format!("scan_parquet where: `{col}` is compared with NaN, which matches nothing"))),
            Value::Float(f) => Bound::Float(*f),
            Value::Str(s) => Bound::Str((**s).clone()),
            Value::Bool(b) => Bound::Bool(*b),
            other => {
                return Err(bad(format!(
                    "scan_parquet where: `{col}` is compared with {}; use an int, float, string or bool",
                    crate::value::type_name(other)
                )))
            }
        };
        Ok(Pred { column: col.to_string(), op, value })
    };
    let mut out = Vec::new();
    for (col, t) in m.borrow().iter() {
        let nested = matches!(t, Value::List(xs) if matches!(xs.borrow().first(), Some(Value::List(_))));
        if nested {
            let Value::List(xs) = t else { unreachable!() };
            for x in xs.borrow().iter() {
                out.push(term(col, x)?);
            }
        } else {
            out.push(term(col, t)?);
        }
    }
    Ok(out)
}

#[cfg(feature = "parquet")]
fn arrow_scan(
    args: &[Value],
    what: &'static str,
    extra: &[&str],
    open: impl Fn(&ayize_stdlib::scan::Loc, Option<Vec<String>>, usize) -> Result<ayize_stdlib::arrow_io::ArrowScan, String>
        + 'static,
) -> Result<Value, String> {
    let (path, columns, batch_rows) = scan_common(args, what, extra)?;
    open_scan(&path, move |p| Ok(Box::new(open(p, columns.clone(), batch_rows)?)))
}

#[cfg(not(feature = "parquet"))]
fn no_parquet(what: &str) -> Result<Value, String> {
    Err(crate::codes::err(
        Code::E0610,
        format!("{what}: parquet/arrow not compiled in (rebuild with `--features parquet`)"),
    ))
}

/// `data.scan_parquet(path, columns:, where:, batch_rows:)` → `Iter` de `Frame`s com no máximo
/// `batch_rows` linhas (por omissão 65 536). `path` aceita um glob no nome (`dir/*.parquet`).
/// `where:` salta os row groups em que nenhuma linha pode casar; não filtra linhas.
fn data_scan_parquet(args: &[Value]) -> Result<Value, String> {
    let preds = scan_where(extract_kwargs(args).1.get("where"))?;
    #[cfg(feature = "parquet")]
    {
        arrow_scan(args, "scan_parquet", &["where"], move |p, cols, n| {
            ayize_stdlib::arrow_io::open_parquet_scan(p, cols, n, &preds)
        })
    }
    #[cfg(not(feature = "parquet"))]
    {
        let _ = preds;
        scan_common(args, "scan_parquet", &["where"])?;
        no_parquet("scan_parquet")
    }
}

/// `data.scan_ipc(path, columns:, batch_rows:)` → `Iter` de `Frame`s de um Arrow IPC (*file*).
fn data_scan_ipc(args: &[Value]) -> Result<Value, String> {
    #[cfg(feature = "parquet")]
    {
        arrow_scan(args, "scan_ipc", &[], |p, cols, n| ayize_stdlib::arrow_io::open_ipc_scan(p, cols, n))
    }
    #[cfg(not(feature = "parquet"))]
    {
        scan_common(args, "scan_ipc", &[])?;
        no_parquet("scan_ipc")
    }
}

/// `data.scan_csv(path, columns:, batch_rows:, mode:, infer:, dtype:, na:)` → `Iter` de `Frame`s.
/// As opções de CSV são as do `read_csv`; os tipos inferem-se por lote (usa `dtype:` para os
/// fixar).
fn data_scan_csv(args: &[Value]) -> Result<Value, String> {
    let (path, columns, batch_rows) = scan_common(args, "scan_csv", &["mode", "infer", "dtype", "na"])?;
    // `csv_opts` só conhece as opções de CSV: passa-lhe os kwargs sem os do scan.
    let (pos, kw) = extract_kwargs(args);
    let csv_kw: Vec<(String, Value)> = kw
        .into_iter()
        .filter(|(k, _)| k != "columns" && k != "batch_rows")
        .collect();
    let mut csv_args: Vec<Value> = pos.iter().take(1).cloned().collect();
    csv_args.push(Value::KwArgs(Rc::new(csv_kw)));
    let opts = csv_opts(&csv_args, "scan_csv")?;
    open_scan(&path, move |p| {
        Ok(Box::new(ayize_stdlib::scan::CsvScan::open(p, opts.clone(), columns.clone(), batch_rows)?))
    })
}

/// O `Frame` de um elemento de uma lista ou de um iterador, ou um erro que diz o que veio.
fn sink_frame(v: &Value, what: &str, n: usize) -> Result<Rc<dyn std::any::Any>, String> {
    match v {
        Value::Object { type_name, data } if type_name.as_str() == "Frame" => Ok(data.clone()),
        other => {
            let got = match other {
                Value::Object { type_name, .. } => type_name.as_str(),
                _ => crate::value::type_name(other),
            };
            Err(crate::codes::err(Code::E0531, format!("{what}: element {n} is {got}, expected a Frame")))
        }
    }
}

/// `data.sink_parquet(it, path, row_group_rows:)` → int (linhas escritas). Consome um iterador
/// (ou uma lista) de `Frame`s com as mesmas colunas e escreve-os à medida que chegam. O ficheiro
/// só aparece no fim; um erro a meio deixa o destino como estava.
fn data_sink_parquet(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["row_group_rows"], "sink_parquet")?;
    let src = pos
        .first()
        .ok_or_else(|| crate::codes::err(Code::E0533, "sink_parquet is missing the iterator of frames"))?;
    let path = arg_str(pos, 1, "sink_parquet")?;
    let rg = if kw.contains_key("row_group_rows") {
        kw_int(&kw, "row_group_rows", pos, usize::MAX, "sink_parquet")?
    } else {
        1 << 20
    };
    #[cfg(feature = "parquet")]
    {
        let mut sink = ayize_stdlib::arrow_io::ParquetSink::create(&path, rg)?;
        let mut n = 0;
        crate::fp::drain(src, "sink_parquet", |v| {
            n += 1;
            let data = sink_frame(&v, "sink_parquet", n)?;
            let f = data.downcast_ref::<Frame>().ok_or_else(|| crate::codes::err(Code::E0531, "bad Frame"))?;
            sink.write(f)
        })?;
        Ok(Value::Int(crate::conc::blocking(|| sink.finish())? as i64))
    }
    #[cfg(not(feature = "parquet"))]
    {
        let _ = (src, path, rg);
        no_parquet("sink_parquet")
    }
}

/// `data.sink_csv(it, path)` → int (linhas escritas). Como o `sink_parquet`, em CSV.
fn data_sink_csv(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &[], "sink_csv")?;
    let src = pos
        .first()
        .ok_or_else(|| crate::codes::err(Code::E0533, "sink_csv is missing the iterator of frames"))?;
    let path = arg_str(pos, 1, "sink_csv")?;
    let mut sink = ayize_stdlib::scan::CsvSink::create(&path)?;
    let mut n = 0;
    crate::fp::drain(src, "sink_csv", |v| {
        n += 1;
        let data = sink_frame(&v, "sink_csv", n)?;
        let f = data.downcast_ref::<Frame>().ok_or_else(|| crate::codes::err(Code::E0531, "bad Frame"))?;
        sink.write(f)
    })?;
    Ok(Value::Int(crate::conc::blocking(|| sink.finish())? as i64))
}

// ── objstore (AEP-0035 F4): objectos em `s3://` ────────────────────────────────────────────────

/// Corre `f` com o cliente e o URL já lido, fora do escalonador. Um URL inválido, credenciais em
/// falta, a rede e o servidor dão `Err`, que o programa trata com `?` ou `retry.run`; só um argumento
/// a mais, a menos ou do tipo errado é erro de quem chama.
fn s3_call<T>(
    url: &str,
    f: impl FnOnce(&ayize_stdlib::s3::Client, &ayize_stdlib::s3::S3Url) -> Result<T, String>,
    wrap: impl FnOnce(T) -> Value,
) -> Value {
    let r = ayize_stdlib::s3::parse_url(url)
        .and_then(|u| crate::conc::blocking(|| f(&ayize_stdlib::s3::Client::from_env()?, &u)));
    as_result(r.map(wrap))
}

fn objstore_args(args: &[Value], n: usize, what: &str) -> Result<(), String> {
    if args.len() != n {
        return Err(crate::codes::err(Code::E0581, format!("{what} expects {n} argument(s), got {}", args.len())));
    }
    Ok(())
}

/// `objstore.list("s3://bucket/prefixo")` → `Result` com a lista de `{url, key, size}`, por ordem de chave.
fn objstore_list(args: &[Value]) -> Result<Value, String> {
    objstore_args(args, 1, "objstore.list")?;
    let url = arg_str(args, 0, "objstore.list")?;
    Ok(s3_call(
        &url,
        |c, u| Ok((c.list(u)?, u.bucket.clone())),
        |(objs, bucket)| {
            let items = objs.into_iter().map(|o| {
                let mut m = crate::value::OrderedMap::new();
                m.insert("url".into(), Value::Str(Rc::new(format!("s3://{bucket}/{}", o.key))));
                m.insert("key".into(), Value::Str(Rc::new(o.key)));
                m.insert("size".into(), Value::Int(o.size as i64));
                Value::Map(Rc::new(std::cell::RefCell::new(m)))
            });
            list_v(items.collect())
        },
    ))
}

/// `objstore.get("s3://bucket/chave")` → `Result<bytes>`, o objecto inteiro.
fn objstore_get(args: &[Value]) -> Result<Value, String> {
    objstore_args(args, 1, "objstore.get")?;
    Ok(s3_call(&arg_str(args, 0, "objstore.get")?, |c, u| c.get(u), crate::bytes::value))
}

/// `objstore.put("s3://bucket/chave", dados)` → `Result` com os bytes enviados. `dados`: `bytes`, uma
/// string (UTF-8) ou uma lista de inteiros 0..=255.
fn objstore_put(args: &[Value]) -> Result<Value, String> {
    objstore_args(args, 2, "objstore.put")?;
    let url = arg_str(args, 0, "objstore.put")?;
    let data = crate::bytes::from_value(&args[1], "objstore.put")?;
    Ok(s3_call(&url, |c, u| c.put(u, &data), |_| Value::Int(data.len() as i64)))
}

/// `objstore.download("s3://bucket/chave", caminho)` → `Result` com os bytes escritos (aos pedaços; o
/// destino só aparece no fim).
fn objstore_download(args: &[Value]) -> Result<Value, String> {
    objstore_args(args, 2, "objstore.download")?;
    let (url, path) = (arg_str(args, 0, "objstore.download")?, arg_str(args, 1, "objstore.download")?);
    Ok(s3_call(&url, |c, u| c.download(u, &path), |n| Value::Int(n as i64)))
}

/// `objstore.upload(caminho, "s3://bucket/chave")` → `Result` com os bytes enviados (um `PUT`, até 5 GB).
fn objstore_upload(args: &[Value]) -> Result<Value, String> {
    objstore_args(args, 2, "objstore.upload")?;
    let (path, url) = (arg_str(args, 0, "objstore.upload")?, arg_str(args, 1, "objstore.upload")?);
    Ok(s3_call(&url, |c, u| c.upload(std::path::Path::new(&path), u), |n| Value::Int(n as i64)))
}

/// `data.read_parquet(path)` → Frame. Requer a feature `parquet` (Arrow); sem ela,
/// erro claro a dizer como recompilar.
fn data_read_parquet(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "read_parquet")?;
    // `return` é preciso: sem a feature, a cauda é o bloco `not(parquet)` a seguir.
    #[allow(clippy::needless_return)]
    #[cfg(feature = "parquet")]
    {
        return Ok(obj("Frame", ayize_stdlib::arrow_io::read_parquet(&path)?));
    }
    #[cfg(not(feature = "parquet"))]
    {
        let _ = path;
        Err(crate::codes::err(
            Code::E0610,
            "parquet not compiled in (rebuild with `--features parquet`)",
        ))
    }
}

/// Lê uma lista de strings de um argumento `List`.
fn arg_str_list(args: &[Value], i: usize, what: &str) -> Result<Vec<String>, String> {
    match args.get(i) {
        Some(Value::List(xs)) => xs
            .borrow()
            .iter()
            .map(|v| match v {
                Value::Str(s) => Ok((**s).clone()),
                _ => Err(format!("{}: {what} expects a list of strings", Code::E0531.as_str())),
            })
            .collect(),
        _ => Err(format!("{}: {what} expects a list of column names", Code::E0533.as_str())),
    }
}

/// Trabalho de uma operação sobre um frame (para [`crate::conc::heavy`]): o nº de células,
/// linhas × colunas. Saturado.
fn frame_cells(f: &Frame) -> usize {
    f.nrows().saturating_mul(f.ncols().max(1))
}

/// Um método de `Frame` num frame grande (≥ 2^21 células) corre fora do token do escalonador,
/// como o `@` (auditoria 2026-12): `sort`, `group_by`, `join`, `filter`, `pivot`, agregados,
/// escrita… Nenhum chama código `.az` (o único método com callback é `Column.map`, que fica
/// no token — ver `column_method`), por isso é seguro pela regra de `conc::blocking`. O trabalho
/// conta também o frame do outro lado de um `join`.
/// Os métodos de `Frame` que falam com os outros ranks (AEP-0036). `None` se `method` não é um deles.
fn frame_dist_method(f: &Frame, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
    let params: &[&str] = match method {
        "shuffle" => &["by", "transport"],
        "all_gather" => &["transport"],
        "gather" => &["root", "transport"],
        "group_by_dist" => &["keys", "aggs", "transport"],
        "join_dist" => &["other", "on", "how", "transport"],
        _ => return None,
    };
    Some((|| {
        let (pos, kw) = extract_kwargs(args);
        kw_check(&kw, params, method)?;
        if pos.len() > params.len() {
            return Err(crate::codes::err(Code::E0533, format!("{method} expects ({})", params.join(", "))));
        }
        let mut full = Vec::with_capacity(params.len());
        for (i, p) in params.iter().enumerate() {
            full.push(match (pos.get(i), kw.get(*p)) {
                (Some(_), Some(_)) => {
                    return Err(crate::codes::err(Code::E0581, format!("{method}: `{p}` given twice")))
                }
                (Some(v), None) | (None, Some(v)) => v.clone(),
                (None, None) => {
                    return Err(crate::codes::err(Code::E0533, format!("{method} is missing `{p}` (parameters: {})", params.join(", "))))
                }
            });
        }
        match full.last() {
            Some(Value::Object { data, .. }) => {
                if let Some(c) = data.downcast_ref::<std::cell::RefCell<ayize_stdlib::transport::TcpTransport>>() {
                    return frame_dist_on(f, method, &full, c);
                }
                #[cfg(feature = "mpi")]
                if let Some(c) = data.downcast_ref::<std::cell::RefCell<ayize_stdlib::mpi_transport::MpiTransport>>() {
                    return frame_dist_on(f, method, &full, c);
                }
                Err(crate::codes::err(Code::E0531, format!("{method}: `transport` must come from dist.tcp, dist.tcp_ring or dist.mpi")))
            }
            _ => Err(crate::codes::err(Code::E0531, format!("{method}: `transport` must come from dist.tcp, dist.tcp_ring or dist.mpi"))),
        }
    })())
}

fn frame_dist_on<T: ayize_stdlib::transport::Transport>(
    f: &Frame,
    method: &str,
    args: &[Value],
    cell: &std::cell::RefCell<T>,
) -> Result<Value, String> {
    // A rede e a repartição correm fora do token, como as outras colectivas.
    let run = |op: &dyn Fn(&mut T) -> Result<Frame, String>| {
        crate::conc::blocking(|| op(&mut *cell.borrow_mut())).map(|fr| obj("Frame", fr))
    };
    match method {
        "shuffle" => {
            let by = keys_from(args.first())?;
            run(&|t| f.shuffle(&by, t))
        }
        "all_gather" => run(&|t| f.all_gather(t)),
        "gather" => {
            let root = req_count(args, 0, "gather root")?;
            let got = crate::conc::blocking(|| f.gather(root, &mut *cell.borrow_mut()))?;
            Ok(got.map_or(Value::Nil, |fr| obj("Frame", fr)))
        }
        "group_by_dist" => {
            let (keys, aggs) = (keys_from(args.first())?, aggs_from(args.get(1))?);
            run(&|t| f.group_by_dist(&keys, &aggs, t))
        }
        _ => {
            let other = arg_frame(args, 0, "join_dist")?;
            let (on, how) = (arg_str(args, 1, "join_dist")?, arg_str(args, 2, "join_dist")?);
            run(&|t| f.join_dist(other, &on, &how, t))
        }
    }
}

fn frame_method(f: &Frame, method: &str, args: &[Value]) -> Result<Value, String> {
    if let Some(r) = frame_dist_method(f, method, args) {
        return r;
    }
    let other = args
        .iter()
        .filter_map(|a| match a {
            Value::Object { data, .. } => data.downcast_ref::<Frame>().map(frame_cells),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    crate::conc::heavy(frame_cells(f).max(other), || frame_method_inner(f, method, args))
}

fn frame_method_inner(f: &Frame, method: &str, args: &[Value]) -> Result<Value, String> {
    let frame_val = |fr: Frame| obj("Frame", fr);
    match method {
        "shape" => Ok(Value::list(vec![
            Value::Int(f.nrows() as i64),
            Value::Int(f.ncols() as i64),
        ])),
        "nrows" => Ok(Value::Int(f.nrows() as i64)),
        "ncols" => Ok(Value::Int(f.ncols() as i64)),
        "columns" => Ok(Value::list(
            f.names.iter().map(|n| Value::Str(Rc::new(n.clone()))).collect(),
        )),
        "schema" => {
            let pairs: Vec<(String, Value)> =
                f.schema().into_iter().map(|(n, t)| (n, Value::Str(Rc::new(t)))).collect();
            Ok(Value::Map(Rc::new(std::cell::RefCell::new(pairs.into()))))
        }
        "head" => Ok(frame_val(f.head(head_count(args)?))),
        "describe" => Ok(frame_val(f.describe())),
        "corr" => f.corr().map(frame_val),
        "sample" => {
            let n = match args.first() {
                Some(Value::Int(n)) if *n >= 0 => *n as usize,
                _ => return Err(crate::codes::err(Code::E0534, "sample expects a non-negative count")),
            };
            let seed = opt_seed(args.get(1), "sample")?.ok_or_else(|| {
                crate::codes::err(Code::E0533, "sample: missing `seed`\n  hint: a fixed seed, as in .sample(100, seed: 42), makes the result repeatable")
            })?;
            f.sample(n, seed).map(frame_val)
        }
        // `df.shard(rank, world)` — partição por linhas para data-parallel (AEP-0023).
        "shard" => {
            let nat = |i: usize| match args.get(i) {
                Some(Value::Int(n)) if *n >= 0 => Ok(*n as usize),
                _ => Err(crate::codes::err(Code::E0534, "shard expects (rank, world) as non-negative integers")),
            };
            f.shard(nat(0)?, nat(1)?).map(frame_val)
        }
        "select" => f.select(&arg_str_list(args, 0, "select")?).map(frame_val),
        "to_tensor" => {
            // df.to_tensor()  → todas as colunas numéricas; df.to_tensor([cols]) → as escolhidas.
            let cols = match args.first() {
                None => Vec::new(),
                Some(_) => arg_str_list(args, 0, "to_tensor")?,
            };
            f.to_tensor(&cols).map(|t| obj("Tensor", t))
        }
        "filter" => {
            let mask = mask_from(args.first())?;
            f.filter(&mask).map(frame_val)
        }
        "group_by" => {
            let keys = keys_from(args.first())?;
            let aggs = aggs_from(args.get(1))?;
            f.group_by(&keys, &aggs).map(frame_val)
        }
        "join" => {
            let other = arg_frame(args, 0, "join")?;
            let on = arg_str(args, 1, "join")?;
            let how = match args.get(2) {
                None => "inner".to_string(),
                Some(Value::Str(s)) => (**s).clone(),
                _ => {
                    return Err(
                        crate::codes::err(Code::E0531, "join `how` must be a string (inner/left/right/outer)")
                    )
                }
            };
            f.join(other, &on, &how).map(frame_val)
        }
        "sort" => {
            let (by, desc) = sort_args(args)?;
            f.sort(&by, desc).map(frame_val)
        }
        "fill_null" => f.fill_null(&fill_cell(args)?).map(frame_val),
        "drop_null" => Ok(frame_val(f.drop_null())),
        "write_parquet" => {
            let path = arg_str(args, 0, "write_parquet")?;
            // `return` é preciso: sem a feature, a cauda é o bloco `not(parquet)` a seguir.
            #[allow(clippy::needless_return)]
            #[cfg(feature = "parquet")]
            {
                ayize_stdlib::arrow_io::write_parquet(f, &path)?;
                return Ok(Value::Nil);
            }
            #[cfg(not(feature = "parquet"))]
            {
                let _ = path;
                Err(crate::codes::err(
                    Code::E0610,
                    "parquet not compiled in (rebuild with `--features parquet`)",
                ))
            }
        }
        "with_column" => {
            let name = arg_str(args, 0, "with_column")?;
            let (col, dtype_hint) = match args.get(1) {
                Some(Value::Object { type_name, data }) if type_name.as_str() == "Column" => (
                    column_cells(data).ok_or_else(|| crate::codes::err(Code::E0531, "bad Column"))?.clone(),
                    column_dtype(data), // preserva a intenção do cast/df["x"]
                ),
                Some(Value::List(xs)) => (list_to_cells(&xs.borrow(), &format!("with_column: {name}"))?, None),
                Some(v) if is_lazy_column(v) => return Err(crate::codes::err(Code::E0531, LAZY_IN_FRAME)),
                _ => return Err(crate::codes::err(Code::E0533, "with_column expects (name, Column|list)")),
            };
            f.with_column_typed(&name, col, dtype_hint).map(frame_val)
        }
        "rename" => {
            f.rename(&arg_str(args, 0, "rename")?, &arg_str(args, 1, "rename")?).map(frame_val)
        }
        "pivot" => {
            let index = arg_str(args, 0, "pivot")?;
            let columns = arg_str(args, 1, "pivot")?;
            let values = arg_str(args, 2, "pivot")?;
            let agg = match args.get(3) {
                None => "sum".to_string(),
                Some(Value::Str(s)) => (**s).clone(),
                _ => return Err(crate::codes::err(Code::E0531, "pivot agg must be a string")),
            };
            f.pivot(&index, &columns, &values, &agg).map(frame_val)
        }
        "melt" => {
            let (keep, names, values) = melt_args(args)?;
            f.melt(&keep, &names, &values).map(frame_val)
        }
        "drop" => f.drop(&arg_str_list(args, 0, "drop")?).map(frame_val),
        "drop_duplicates" => f.drop_duplicates(dup_args(args)?.as_deref()).map(frame_val),
        "sum" | "mean" | "min" | "max" | "count" | "median" | "std" | "var" => {
            let col = f.column(&arg_str(args, 0, method)?)?;
            Ok(cell_to_value(&frame::agg_column(col, method)?))
        }
        "lazy" => Ok(obj("Lazy", frame::Lazy::new(f.clone()))),
        "to_rows" => {
            let n = f.nrows();
            let mut rows = Vec::with_capacity(n);
            for r in 0..n {
                let pairs: Vec<(String, Value)> = f
                    .names
                    .iter()
                    .enumerate()
                    .map(|(c, name)| (name.clone(), cell_to_value(&f.cols[c][r])))
                    .collect();
                rows.push(Value::Map(Rc::new(std::cell::RefCell::new(pairs.into()))));
            }
            Ok(Value::list(rows))
        }
        "to_csv" => Ok(Value::Str(Rc::new(f.to_csv()))),
        "to_json" => Ok(Value::Str(Rc::new(f.to_json()))),
        _ => Err(format!("Frame has no method `{method}`")),
    }
}

/// Extrai um `&Frame` de um argumento.
fn arg_frame<'a>(args: &'a [Value], i: usize, method: &str) -> Result<&'a Frame, String> {
    match args.get(i) {
        Some(Value::Object { data, .. }) => data
            .downcast_ref::<Frame>()
            .ok_or_else(|| format!("{}: {method} expects a Frame argument", Code::E0531.as_str())),
        _ => Err(format!("{}: {method} expects a Frame argument", Code::E0533.as_str())),
    }
}

/// Máscara booleana a partir de uma `Column` (de Bool) ou de uma `List` de Bool.
fn mask_from(v: Option<&Value>) -> Result<Vec<bool>, String> {
    match v {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Column" => {
            let col = column_cells(data).ok_or_else(|| crate::codes::err(Code::E0531, "bad Column"))?;
            frame::col_mask(col)
        }
        Some(Value::List(xs)) => frame::col_mask(&list_to_cells(&xs.borrow(), "filter: mask")?),
        Some(v) if is_lazy_column(v) => Err(crate::codes::err(Code::E0531, LAZY_IN_FRAME)),
        _ => Err(crate::codes::err(Code::E0533, "filter expects a boolean Column or list")),
    }
}

/// Chaves de group_by: aceita uma string (1 coluna) ou uma lista de strings (várias).
fn keys_from(v: Option<&Value>) -> Result<Vec<String>, String> {
    match v {
        Some(Value::Str(s)) => Ok(vec![(**s).clone()]),
        Some(Value::List(xs)) => xs
            .borrow()
            .iter()
            .map(|v| match v {
                Value::Str(s) => Ok((**s).clone()),
                _ => Err(crate::codes::err(Code::E0531, "group_by keys must be strings")),
            })
            .collect(),
        _ => Err(crate::codes::err(Code::E0533, "group_by expects a key column (or a list of them)")),
    }
}

/// Agregações: `{coluna: operação}` ou `{coluna: [operação, …]}`, pela ordem escrita.
fn aggs_from(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    const EXPECTS: &str = "group_by expects {column: op} or {column: [op, …]}, with ops from sum/mean/min/max/count/median/std/var";
    let bad = || crate::codes::err(Code::E0531, EXPECTS);
    let Some(Value::Map(m)) = v else { return Err(crate::codes::err(Code::E0533, EXPECTS)) };
    let mut out: Vec<(String, String)> = Vec::new();
    for (col, ops) in m.borrow().iter() {
        let ops = match ops {
            Value::Str(op) => vec![(**op).clone()],
            Value::List(xs) if !xs.borrow().is_empty() => {
                xs.borrow().iter().map(|x| if let Value::Str(op) = x { Ok((**op).clone()) } else { Err(bad()) }).collect::<Result<_, _>>()?
            }
            _ => return Err(bad()),
        };
        for op in ops {
            let agg = (col.clone(), op);
            if out.contains(&agg) {
                return Err(crate::codes::err(Code::E0534, format!("group_by: `{}` of `{col}` appears twice", agg.1)));
            }
            out.push(agg);
        }
    }
    Ok(out)
}

/// Métodos de um `Lazy`: cada transformação acrescenta uma operação adiada e devolve
/// um novo `Lazy`; `collect()` materializa o `Frame`.
/// `Lazy`: só o `collect()` (e as saídas que o forçam) faz trabalho real — sobre o frame fonte;
/// num frame grande corre fora do token do escalonador (ver [`frame_method`]). Construir o plano
/// (`select`, `filter`, …) é O(1) e fica no token.
fn lazy_method(l: &frame::Lazy, method: &str, args: &[Value]) -> Result<Value, String> {
    if matches!(method, "collect" | "to_rows" | "to_csv" | "to_json" | "to_list") {
        return crate::conc::heavy(frame_cells(&l.frame), || lazy_method_inner(l, method, args));
    }
    lazy_method_inner(l, method, args)
}

fn lazy_method_inner(l: &frame::Lazy, method: &str, args: &[Value]) -> Result<Value, String> {
    use frame::LazyOp;
    let lz = |op: LazyOp| obj("Lazy", l.with(op));
    match method {
        "select" => Ok(lz(LazyOp::Select(arg_str_list(args, 0, "select")?))),
        // `lz.filter(lz["qtd"] > 5)`: a expressão avalia-se no `collect()`, contra o frame desse passo.
        "filter" => Ok(lz(LazyOp::Filter(arg_expr(args, 0, "filter")?))),
        "group_by" => Ok(lz(LazyOp::GroupBy(keys_from(args.first())?, aggs_from(args.get(1))?))),
        "sort" => {
            let (by, desc) = sort_args(args)?;
            Ok(lz(LazyOp::Sort(by, desc)))
        }
        "head" => Ok(lz(LazyOp::Head(head_count(args)?))),
        "drop_null" => Ok(lz(LazyOp::DropNull)),
        "fill_null" => Ok(lz(LazyOp::FillNull(fill_cell(args)?))),
        "rename" => {
            Ok(lz(LazyOp::Rename(arg_str(args, 0, "rename")?, arg_str(args, 1, "rename")?)))
        }
        "with_column" => {
            Ok(lz(LazyOp::WithColumn(arg_str(args, 0, "with_column")?, arg_expr(args, 1, "with_column")?)))
        }
        "melt" => {
            let (keep, names, values) = melt_args(args)?;
            Ok(lz(LazyOp::Melt { keep, names, values }))
        }
        "drop" => Ok(lz(LazyOp::Drop(arg_str_list(args, 0, "drop")?))),
        "drop_duplicates" => Ok(lz(LazyOp::DropDuplicates(dup_args(args)?))),
        "collect" => Ok(obj("Frame", l.collect()?)),
        _ => Err(crate::codes::err(Code::E0542, format!("Lazy has no method `{method}`"))),
    }
}

/// `melt(keep, names, values)`.
fn melt_args(args: &[Value]) -> Result<(Vec<String>, String, String), String> {
    Ok((arg_str_list(args, 0, "melt")?, arg_str(args, 1, "melt")?, arg_str(args, 2, "melt")?))
}

/// As colunas de `drop_duplicates(columns?)`; `None` compara a linha inteira.
fn dup_args(args: &[Value]) -> Result<Option<Vec<String>>, String> {
    if args.is_empty() { Ok(None) } else { arg_str_list(args, 0, "drop_duplicates").map(Some) }
}

/// O argumento `i` como célula. Em falta é E0533: contava como `nil`.
fn arg_cell(args: &[Value], i: usize, what: &str) -> Result<Cell, String> {
    let v = args.get(i).ok_or_else(|| crate::codes::err(Code::E0533, format!("{what}: missing argument {}", i + 1)))?;
    value_to_cell_strict(v, what)
}

/// O valor de um `fill_null`. `nil` não preenche nada.
fn fill_cell(args: &[Value]) -> Result<Cell, String> {
    match arg_cell(args, 0, "fill_null")? {
        Cell::Null => Err(crate::codes::err(Code::E0531, "fill_null: the fill value cannot be nil")),
        c => Ok(c),
    }
}

/// `sort(by, desc?)`, com `desc` por posição ou por nome. Partilhado por `Frame` e `Lazy`.
fn sort_args(args: &[Value]) -> Result<(String, bool), String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["desc"], "sort")?;
    let desc = match kw.get("desc").or_else(|| pos.get(1)) {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(v) => {
            return Err(crate::codes::err(Code::E0531,
                format!("sort: `desc` must be a bool, got {}", crate::value::type_name(v))))
        }
    };
    Ok((arg_str(pos, 0, "sort")?, desc))
}

/// Conta para `head` (sem argumento → 5). Partilhado por `frame_method`/`lazy_method`.
fn head_count(args: &[Value]) -> Result<usize, String> {
    match args.first() {
        None => Ok(5),
        Some(Value::Int(k)) if *k >= 0 => Ok(*k as usize),
        _ => Err(crate::codes::err(Code::E0534, "head expects a non-negative count")),
    }
}

/// A tabela de um `Frame` ou de uma `Column` (o `print`); `None` para outro objecto.
pub(crate) fn table_text(data: &std::rc::Rc<dyn std::any::Any>) -> Option<String> {
    if let Some(f) = data.downcast_ref::<Frame>() {
        return Some(ayize_stdlib::table::frame(f));
    }
    column_cells(data).map(|c| ayize_stdlib::table::column(c, column_dtype(data)))
}

/// O mesmo numa linha, para dentro de listas e mapas: `Frame[1000 × 4]`, `Column[1000]`.
pub(crate) fn table_summary(data: &std::rc::Rc<dyn std::any::Any>) -> Option<String> {
    if let Some(f) = data.downcast_ref::<Frame>() {
        return Some(format!("Frame[{} × {}]", f.nrows(), f.ncols()));
    }
    if let Some(p) = data.downcast_ref::<Plot>() {
        return Some(p.summary().to_string());
    }
    column_cells(data).map(|c| format!("Column[{}]", c.len()))
}

type ColumnPayload = (Vec<ayize_stdlib::frame::Cell>, Option<ayize_stdlib::frame::ColDtype>);

/// Constrói um valor `Column` com um dtype OPCIONAL carregado (de `cast`/`df["x"]`;
/// `None` = a inferir do conteúdo quando consumido por `with_column`).
fn column_obj(cells: Vec<ayize_stdlib::frame::Cell>, dtype: Option<ayize_stdlib::frame::ColDtype>) -> Value {
    obj("Column", (cells, dtype))
}

/// Extrai as células de um `Value::Object("Column")` (aceita o payload novo com
/// dtype; devolve `None` se não for um Column).
fn column_cells(data: &std::rc::Rc<dyn std::any::Any>) -> Option<&Vec<ayize_stdlib::frame::Cell>> {
    data.downcast_ref::<ColumnPayload>().map(|(c, _)| c)
}

/// Extrai o dtype carregado de um `Column` (`None` se ausente ou não for Column).
fn column_dtype(data: &std::rc::Rc<dyn std::any::Any>) -> Option<ayize_stdlib::frame::ColDtype> {
    data.downcast_ref::<ColumnPayload>().and_then(|(_, d)| *d)
}

/// Métodos de `Column` numa coluna grande correm fora do token (ver [`frame_method`]), EXCEPTO
/// `map`, que chama uma closure `.az` por célula — o interpretador nunca corre fora do token.
fn column_method(data: &std::rc::Rc<dyn std::any::Any>, c: &[Cell], method: &str, args: &[Value]) -> Result<Value, String> {
    let dtype = column_dtype(data);
    if method == "map" {
        return column_method_inner(c, dtype, method, args);
    }
    crate::conc::heavy(c.len(), || column_method_inner(c, dtype, method, args))
}

const LAZY_IN_FRAME: &str =
    "a LazyColumn (from a Lazy) has no data yet\n  hint: use it with the Lazy it came from, or call .collect() and index the Frame";

/// Uma `Column` ou uma `LazyColumn`.
pub(crate) fn is_column(v: &Value) -> bool {
    matches!(v, Value::Object { data, .. } if data.is::<ColumnPayload>() || data.is::<column::Expr>())
}

fn is_lazy_column(v: &Value) -> bool {
    lazy_column(v).is_some()
}

/// A expressão de uma `LazyColumn`.
fn lazy_column(v: &Value) -> Option<&column::Expr> {
    match v {
        Value::Object { data, .. } => data.downcast_ref::<column::Expr>(),
        _ => None,
    }
}

/// O argumento `i` de um método do `Lazy`: uma expressão feita com `lz["coluna"]`.
fn arg_expr(args: &[Value], i: usize, what: &str) -> Result<column::Expr, String> {
    args.get(i).and_then(lazy_column).cloned().ok_or_else(|| {
        crate::codes::err(Code::E0533, format!("{what} on a Lazy expects an expression built from its columns, like lz[\"qty\"] > 5"))
    })
}

/// `df["qtd"]` e `lz["qtd"]`. `None`: `b` não é uma tabela nem uma coluna.
pub(crate) fn table_index(b: &Value, i: &Value) -> Option<Result<Value, String>> {
    let Value::Object { data, .. } = b else { return None };
    let bad = |m: String| Some(Err(crate::codes::err(Code::E0503, m)));
    let frame = data.downcast_ref::<Frame>();
    if frame.is_none() && !data.is::<frame::Lazy>() {
        if column_cells(data).is_some() || is_lazy_column(b) {
            return bad("a Column cannot be indexed\n  hint: use .to_list() to reach one value, or .filter(…) on the Frame to choose rows".into());
        }
        return None;
    }
    let Value::Str(name) = i else {
        let hint = match i {
            Value::List(_) => "use .select([…]) for several columns",
            Value::Object { .. } => "use .filter(…) to choose rows",
            _ => "use .head(n) for the first rows, or .to_rows() to reach one row",
        };
        return bad(format!("a table is indexed by a column name, but the index is {}\n  hint: {hint}", crate::value::type_name(i)));
    };
    Some(match frame {
        Some(f) => f.column(name).map(|c| column_obj(c.clone(), f.dtype_of(name))),
        None => Ok(obj("LazyColumn", column::Expr::col(name))),
    })
}

/// Um operador com uma coluna ([`is_column`]) de pelo menos um dos lados (AEP-0072).
pub(crate) fn column_binop(op: &BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    let cells = |v: &Value| match v {
        Value::Object { data, .. } => column_cells(data).map(|c| c.len()),
        _ => None,
    };
    let sym = crate::eval::op_sym(op);
    let invalid = |hint: &str| {
        let (a, b) = (crate::value::kind_name(l), crate::value::kind_name(r));
        crate::codes::err(Code::E0510, format!("invalid operation `{sym}` between {a} and {b}{hint}"))
    };
    let Some(op) = column_op(op) else {
        return Err(invalid(match op {
            BinOp::And => "\n  hint: use `&` to combine columns, with each comparison in parentheses",
            BinOp::Or => "\n  hint: use `|` to combine columns, with each comparison in parentheses",
            _ => "",
        }));
    };
    // Um operando que não é uma coluna tem de ser um valor que caiba numa célula.
    let scalar = |v: &Value| value_to_cell_strict(v, sym).map_err(|_| invalid(""));
    if is_lazy_column(l) || is_lazy_column(r) {
        let side = |v: &Value| match lazy_column(v) {
            Some(e) => Ok(column::Arg::Expr(e.clone())),
            None if cells(v).is_some() => Err(invalid("\n  hint: a Lazy only sees its own columns: add this one with .with_column(…) before .lazy()")),
            None => scalar(v).map(column::Arg::Scalar),
        };
        return column::Expr::bin(op, side(l)?, side(r)?).map(|e| obj("LazyColumn", e));
    }
    let own = |v: &Value| if cells(v).is_some() { Ok(Cell::Null) } else { scalar(v) };
    let (a, b) = (own(l)?, own(r)?);
    fn side<'a>(v: &'a Value, scalar: &'a Cell) -> column::Side<'a> {
        if let Value::Object { data, .. } = v {
            if let Some(c) = column_cells(data) {
                return column::Side::Col(c, column_dtype(data));
            }
        }
        column::Side::Scalar(scalar)
    }
    let run = || column::binop(op, side(l, &a), side(r, &b)).map(|(c, dt)| column_obj(c, dt));
    crate::conc::heavy(cells(l).max(cells(r)).unwrap_or(0), run)
}

fn column_op(op: &BinOp) -> Option<column::Op> {
    use column::Op;
    Some(match op {
        BinOp::Add => Op::Add,
        BinOp::Sub => Op::Sub,
        BinOp::Mul => Op::Mul,
        BinOp::Div => Op::Div,
        BinOp::Gt => Op::Gt,
        BinOp::Lt => Op::Lt,
        BinOp::Ge => Op::Ge,
        BinOp::Le => Op::Le,
        BinOp::Eq => Op::Eq,
        BinOp::Ne => Op::Ne,
        BinOp::BitAnd => Op::And,
        BinOp::BitOr => Op::Or,
        _ => return None,
    })
}

/// Um operador vindo do backend nativo como um método que nenhum programa pode escrever: `[]`, `!`,
/// `-x`, `>`, ou `>r` quando a coluna está à direita (`5 > c`). `None`: `method` não é um deles.
fn operator_method(type_name: &str, method: &str, data: &Rc<dyn std::any::Any>, args: &[Value]) -> Option<Result<Value, String>> {
    if method.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let recv = Value::Object { type_name: Rc::new(type_name.to_string()), data: data.clone() };
    let done = |r: Result<Value, crate::eval::Control>| r.map_err(crate::eval::Control::into_message);
    let unary = match method {
        "!" => Some(UnOp::Not),
        "-x" => Some(UnOp::Neg),
        _ => None,
    };
    if let Some(op) = unary {
        return Some(done(crate::eval::apply_unop(&op, recv)));
    }
    let other = args.first()?.clone();
    if method == "[]" {
        return Some(done(crate::eval::index_value(&recv, &other)));
    }
    let (sym, right) = method.strip_suffix('r').map_or((method, false), |m| (m, true));
    let op = COLUMN_OPS.iter().find(|op| crate::eval::op_sym(op) == sym)?;
    Some(done(if right { crate::eval::apply_binop(op, other, recv) } else { crate::eval::apply_binop(op, recv, other) }))
}

const COLUMN_OPS: [BinOp; 12] = [
    BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Gt, BinOp::Lt, BinOp::Ge, BinOp::Le, BinOp::Eq, BinOp::Ne,
    BinOp::BitAnd, BinOp::BitOr,
];

/// `!v` (se `not`) ou `-v`, com `v` uma coluna ([`is_column`]).
pub(crate) fn column_unop(not: bool, v: &Value) -> Result<Value, String> {
    if let Some(e) = lazy_column(v) {
        return if not { e.negated() } else { e.minus() }.map(|e| obj("LazyColumn", e));
    }
    let Value::Object { data, .. } = v else { return Err(crate::codes::err(Code::E0531, "expected a Column")) };
    let c = column_cells(data).ok_or_else(|| crate::codes::err(Code::E0531, "expected a Column"))?;
    let run = || if not { column::not(c) } else { column::neg(c, column_dtype(data)) };
    crate::conc::heavy(c.len(), run).map(|(c, dt)| column_obj(c, dt))
}

/// Os métodos que `Column` e `LazyColumn` têm em comum. `None`: não é um deles.
fn column_func(method: &str, args: &[Value]) -> Result<Option<column::Func>, String> {
    use column::Func;
    Ok(Some(match method {
        "is_null" => Func::IsNull,
        "fill_null" => Func::FillNull(fill_cell(args)?),
        // `cast(dtype)` estrito, ou `cast(dtype, strict: false)`: o que não se converte passa a nulo.
        "cast" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["strict", "format"], "cast")?;
            let strict = match kw.get("strict").or_else(|| pos.get(1)) {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(other) => {
                    return Err(crate::codes::err(Code::E0531,
                        format!("cast: `strict` must be a bool, got {}", crate::value::type_name(other))))
                }
            };
            let format = match kw.get("format") {
                None if pos.len() > 2 => Some(arg_str(pos, 2, "cast")?),
                None => None,
                Some(v) => Some(arg_str(std::slice::from_ref(v), 0, "cast: `format`")?),
            };
            Func::Cast { dtype: arg_str(pos, 0, "cast")?, strict, format }
        }
        // Texto, com os nomes dos métodos de `string` (o nulo propaga; outro tipo é erro).
        "contains" => Func::Contains(arg_str(args, 0, "contains")?),
        "lower" => Func::Lower,
        "upper" => Func::Upper,
        "trim" => Func::Trim,
        "replace" => Func::Replace(arg_str(args, 0, "replace")?, arg_str(args, 1, "replace")?),
        "split_get" => {
            let i = match args.get(1) {
                Some(Value::Int(n)) => usize::try_from(*n).ok(),
                _ => None,
            };
            let i = i.ok_or_else(|| crate::codes::err(Code::E0534, "split_get expects (separator, non-negative index)"))?;
            Func::SplitGet(arg_str(args, 0, "split_get")?, i)
        }
        "year" | "month" | "day" | "hour" | "minute" | "second" | "weekday" => match Field::from_name(method) {
            Some(f) => Func::TimeField(f),
            None => return Ok(None),
        },
        "trunc" => Func::Trunc(Unit::new(&arg_str(args, 0, "trunc")?)?),
        "format" => Func::Format(time_layout(args, 0, "format")?),
        "unix_nanos" => Func::UnixNanos,
        _ => return Ok(None),
    }))
}

fn lazy_column_method(e: &column::Expr, method: &str, args: &[Value]) -> Result<Value, String> {
    match column_func(method, args)? {
        Some(f) => e.with(f).map(|e| obj("LazyColumn", e)),
        None => Err(crate::codes::err(Code::E0542,
            format!("LazyColumn has no method `{method}`\n  hint: call .collect() on the Lazy, and use the column of the Frame"))),
    }
}

fn column_method_inner(
    c: &[Cell],
    dtype: Option<frame::ColDtype>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    if let Some(f) = column_func(method, args)? {
        return f.apply(c, dtype).map(|(c, dt)| column_obj(c, dt));
    }
    match method {
        "to_list" => Ok(cells_list(c)),
        "len" => Ok(Value::Int(c.len() as i64)),
        "unique" => Ok(column_obj(ayize_stdlib::explore::unique(c), dtype)),
        "value_counts" => {
            let dtype = dtype.unwrap_or_else(|| frame::ColDtype::from_cells(c));
            Ok(obj("Frame", ayize_stdlib::explore::value_counts(c, dtype)))
        }
        // `map(fn)` — aplica uma closure célula-a-célula; a coluna resultante é
        // re-coagida (int+float → float; mistura → string). Erro da closure → Err
        // com a linha (nunca meia-coluna em silêncio).
        "map" => {
            let f = args
                .first()
                .ok_or_else(|| crate::codes::err(Code::E0533, "map expects a function"))?;
            let mut out = Vec::with_capacity(c.len());
            for (r, cell) in c.iter().enumerate() {
                let v = call_value(f, &[cell_to_value(cell)])
                    .map_err(|e| format!("map: row {r}: {e}"))?;
                out.push(value_to_cell_strict(&v, &format!("map: row {r}"))?);
            }
            Ok(column_obj(frame::coerce_column(out), None))
        }
        "sum" | "mean" | "min" | "max" | "count" => Ok(cell_to_value(&frame::agg_column(c, method)?)),
        // Estatísticas skip-Null (kernels de `stats`); zero células numéricas → nil.
        "median" => {
            frame::check_numeric(c, "median")?;
            Ok(frame::col_median(c).map(Value::Float).unwrap_or(Value::Nil))
        }
        "std" | "var" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["sample"], method)?;
            let sample = match kw.get("sample").or_else(|| pos.first()) {
                None => true, // default AMOSTRAL (÷N-1) — o mesmo de group_by std/var
                Some(Value::Bool(b)) => *b,
                Some(_) => {
                    return Err(crate::codes::err(
                        Code::E0531,
                        format!("{method}: `sample` must be a bool"),
                    ))
                }
            };
            frame::check_numeric(c, method)?;
            let r = if method == "std" { frame::col_std(c, sample) } else { frame::col_var(c, sample) };
            Ok(r.map(Value::Float).unwrap_or(Value::Nil))
        }
        "quantile" => {
            let q = as_float(args, 0, "quantile")?;
            Ok(frame::col_quantile(c, q)?.map(Value::Float).unwrap_or(Value::Nil))
        }
        _ => Err(format!("Column has no method `{method}`")),
    }
}

/// `Vec<usize>` → lista de `Int` (para `.shape`).
fn str_or_int_list(dims: &[usize]) -> Value {
    Value::list(dims.iter().map(|d| Value::Int(*d as i64)).collect())
}

// ── tokenizer (texto ↔ ids — a porta para treinar sobre texto) ───────────────

fn tok_char(args: &[Value]) -> Result<Value, String> {
    let text = arg_str(args, 0, "char")?;
    Ok(obj("CharTokenizer", ayize_stdlib::tokenizer::CharTokenizer::from_text(&text)))
}

fn tok_bpe(args: &[Value]) -> Result<Value, String> {
    let text = arg_str(args, 0, "bpe")?;
    let vocab = as_int(args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "bpe expects (text, vocab_size)"))?, "bpe vocab")?;
    if vocab < 256 {
        return Err(crate::codes::err(Code::E0534, "bpe vocab_size must be >= 256"));
    }
    Ok(obj("Bpe", ayize_stdlib::tokenizer::Bpe::train(&text, vocab as usize)))
}

/// Extrai uma lista de ids (`Int` >= 0) como `Vec<usize>`.
fn arg_ids(args: &[Value], i: usize, method: &str) -> Result<Vec<usize>, String> {
    match args.get(i) {
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for item in xs.borrow().iter() {
                let n = as_int(item, "id")?;
                if n < 0 {
                    return Err(format!("{}: `{method}` ids must be >= 0", Code::E0534.as_str()));
                }
                out.push(n as usize);
            }
            Ok(out)
        }
        _ => Err(format!("{}: `{method}` expects a list of ids", Code::E0533.as_str())),
    }
}

/// Valida que todos os ids cabem no vocabulário do modelo. Um id fora do vocabulário
/// indexaria o embedding fora dos limites (pânico do interpretador); aqui é um erro
/// com a causa raiz apontada.
fn check_vocab(ids: &[usize], vocab: usize, what: &str) -> Result<(), String> {
    if let Some(&bad) = ids.iter().find(|&&i| i >= vocab) {
        return Err(format!(
            "{}: {what}: token id {bad} is out of vocabulary (vocab_size = {vocab})",
            Code::E0534.as_str()
        ));
    }
    Ok(())
}

/// Um LOTE de sequências de ids (lista de listas de ints) — para o treino data-parallel.
fn arg_id_batch(args: &[Value], i: usize, method: &str) -> Result<Vec<Vec<usize>>, String> {
    match args.get(i) {
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for item in xs.borrow().iter() {
                match item {
                    Value::List(seq) => {
                        let mut s = Vec::new();
                        for tok in seq.borrow().iter() {
                            let n = as_int(tok, "id")?;
                            if n < 0 {
                                return Err(format!("{}: `{method}` ids must be >= 0", Code::E0534.as_str()));
                            }
                            s.push(n as usize);
                        }
                        out.push(s);
                    }
                    _ => {
                        return Err(format!(
                            "{}: `{method}` expects a list of sequences (lists of ids)",
                            Code::E0533.as_str()
                        ))
                    }
                }
            }
            Ok(out)
        }
        _ => Err(format!("{}: `{method}` expects a batch (list of sequences)", Code::E0533.as_str())),
    }
}

fn char_tok_method(t: &ayize_stdlib::tokenizer::CharTokenizer, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "vocab_size" => Ok(Value::Int(t.vocab_size() as i64)),
        "encode" => Ok(Value::list(
            t.encode(&arg_str(args, 0, "encode")?).into_iter().map(|n| Value::Int(n as i64)).collect(),
        )),
        "decode" => Ok(Value::Str(Rc::new(t.decode(&arg_ids(args, 0, "decode")?)))),
        _ => Err(format!("CharTokenizer has no method `{method}`")),
    }
}

fn bpe_method(t: &ayize_stdlib::tokenizer::Bpe, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "vocab_size" => Ok(Value::Int(t.vocab_size() as i64)),
        "encode" => Ok(Value::list(
            t.encode(&arg_str(args, 0, "encode")?).into_iter().map(|n| Value::Int(n as i64)).collect(),
        )),
        "decode" => {
            let ids: Vec<u32> = arg_ids(args, 0, "decode")?.into_iter().map(|n| n as u32).collect();
            Ok(Value::Str(Rc::new(t.decode(&ids))))
        }
        _ => Err(format!("Bpe has no method `{method}`")),
    }
}

// ── gpt (nanoGPT: treina e GERA texto de dentro do .az — o clímax do track IA) ─

/// Cada cabeça vê `d / heads` dimensões. Sem isto o modelo criava-se e rebentava no 1.º `forward`.
fn check_heads(d: usize, heads: usize, ctx: &str, d_name: &str) -> Result<(), String> {
    if d.is_multiple_of(heads) {
        return Ok(());
    }
    Err(crate::codes::err(Code::E0562, format!("{ctx}: {d_name} ({d}) must be divisible by heads ({heads})")))
}

fn gpt_new(args: &[Value]) -> Result<Value, String> {
    let dim = |i: usize, what: &str| -> Result<usize, String> {
        let n = as_int(args.get(i).ok_or_else(|| format!("{}: gpt.new missing {what}", Code::E0533.as_str()))?, what)?;
        if n <= 0 {
            return Err(format!("{}: gpt.new {what} must be > 0", Code::E0534.as_str()));
        }
        Ok(n as usize)
    };
    let (vocab, d, block, hidden, heads) =
        (dim(0, "vocab")?, dim(1, "d")?, dim(2, "block_size")?, dim(3, "hidden")?, dim(4, "heads")?);
    check_heads(d, heads, "gpt.new", "d")?;
    // Aridade explícita: 6 args = (…, heads, seed) com n_layers=1 (a forma de
    // BUILD-AN-LLM); 7 args = (…, heads, n_layers, seed) — permite construir um
    // transformer com PROFUNDIDADE real (o `Gpt::new` empilha N blocos; o forward
    // itera sobre todos). Antes o 7.º arg era lido como seed e n_layers ficava preso
    // em 1 — a doc anunciava um knob que o binding ignorava em silêncio.
    let (n_layers, seed) = match args.len() {
        6 => (1usize, as_int(&args[5], "seed")? as u64),
        7 => (dim(5, "n_layers")?, as_int(&args[6], "seed")? as u64),
        n => return Err(format!("{}: gpt.new expects 6 (vocab, d, block_size, hidden, heads, seed) \
             or 7 (…, heads, n_layers, seed) arguments, got {n}", Code::E0533.as_str())),
    };
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(obj("Gpt", ayize_stdlib::gpt::Gpt::new(vocab, d, block, hidden, heads, n_layers, &mut rng)))
}

/// `bpe.from_file(path)` → carrega um tokenizer BPE byte-level de um `tokenizer.json`
/// (HuggingFace: pré-tokenizador do GPT-2 ou do Llama-3). Devolve `Result<Bpe>`; o `Bpe` tem
/// `.encode`/`.encode_ordinary`/`.decode`/`.vocab_size`.
/// `spm.from_file(path)` → carrega um tokenizer SentencePiece de um `tokenizer.model`
/// (Llama-1/2, Mistral). Devolve `Result<Spm>`; o `Spm` tem `.encode`/`.decode`/`.vocab_size`.
// ── text (normalização Unicode, UAX #15) ─────────────────────────────────────
fn text_nfc(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::text::nfc(arg_str(args, 0, "nfc")?.as_ref()))))
}
fn text_nfd(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::text::nfd(arg_str(args, 0, "nfd")?.as_ref()))))
}
fn text_nfkc(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::text::nfkc(arg_str(args, 0, "nfkc")?.as_ref()))))
}
fn text_nfkd(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::text::nfkd(arg_str(args, 0, "nfkd")?.as_ref()))))
}

fn text_levenshtein(args: &[Value]) -> Result<Value, String> {
    let a = arg_str(args, 0, "levenshtein")?;
    let b = arg_str(args, 1, "levenshtein")?;
    Ok(Value::Int(ayize_stdlib::text::levenshtein(&a, &b) as i64))
}
fn text_similarity(args: &[Value]) -> Result<Value, String> {
    let a = arg_str(args, 0, "similarity")?;
    let b = arg_str(args, 1, "similarity")?;
    Ok(Value::Float(ayize_stdlib::text::similarity(&a, &b)))
}
fn text_wrap(args: &[Value]) -> Result<Value, String> {
    let s = arg_str(args, 0, "wrap")?;
    let width = req_count(args, 1, "wrap width")?;
    Ok(Value::Str(Rc::new(ayize_stdlib::text::wrap(&s, width))))
}

// ── parallel.go: tarefas M:N paralelas (estilo Go), isoladas ─────────────────
fn parallel_go(args: &[Value]) -> Result<Value, String> {
    let f = args.first().ok_or_else(|| crate::codes::err(Code::E0533, "go expects a function"))?;
    match crate::parallel::go(f) {
        Ok(id) => Ok(obj("Task", id)),
        // Um erro já com código (ex.: E0558, mutação de captura) mantém-no.
        Err(e) if e.split_once(": ").is_some_and(|(c, _)| Code::from_code(c).is_some()) => Err(e),
        Err(e) => Err(format!("{}: {e}", Code::E0531.as_str())),
    }
}

fn task_method(id: usize, method: &str, _args: &[Value]) -> Result<Value, String> {
    match method {
        // .wait() → espera e devolve o resultado (ou propaga o erro da tarefa).
        "wait" => crate::parallel::wait(id).map_err(|e| format!("{}: {e}", Code::E0531.as_str())),
        // .done() → true se já terminou (não bloqueia).
        "done" => Ok(Value::Bool(crate::parallel::done(id))),
        other => Err(format!("{}: Task has no method `{other}` (try wait/done)", Code::E0542.as_str())),
    }
}

// ── queue (filas nativas com prioridade + pop bloqueante + paralelismo) ──────
fn queue_new(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Queue", crate::queue::new_queue()))
}

fn queue_method(id: usize, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .push(item, [priority=0]) → Result (Err se fechada). item tem de ser Send-safe.
        "push" => {
            let item = args.first().ok_or_else(|| crate::codes::err(Code::E0533, "push expects an item"))?;
            let prio = match args.get(1) {
                Some(Value::Int(p)) => *p,
                None => 0,
                Some(_) => return Err(crate::codes::err(Code::E0531, "queue.push: priority must be an integer")),
            };
            let sv = crate::parallel::to_send(item).map_err(|e| format!("{}: queue.push: the item {e}", Code::E0571.as_str()))?;
            Ok(match crate::queue::push(id, sv, prio) {
                Ok(()) => ok(Value::Nil),
                Err(e) => err(e),
            })
        }
        // .pop() → item (BLOQUEIA até haver), ou nil se a fila for fechada e ficar
        // vazia. Recv COOPERATIVO: dentro do escalonador cede o token enquanto espera
        // (senão um produtor `spawn` cooperativo nunca correria — hang eterno).
        "pop" => Ok(crate::conc::queue_recv(id)?.unwrap_or(Value::Nil)),
        // .try_pop() → item ou nil (não bloqueia).
        "try_pop" => Ok(crate::queue::try_pop(id).map(|sv| crate::parallel::from_send(&sv)).unwrap_or(Value::Nil)),
        // .peek() → próximo item sem retirar, ou nil.
        "peek" => Ok(crate::queue::peek(id).map(|sv| crate::parallel::from_send(&sv)).unwrap_or(Value::Nil)),
        "len" => Ok(Value::Int(crate::queue::len(id) as i64)),
        "close" => {
            crate::queue::close(id);
            Ok(Value::Nil)
        }
        "is_closed" => Ok(Value::Bool(crate::queue::is_closed(id))),
        other => Err(format!("{}: Queue has no method `{other}` (try push/pop/try_pop/peek/len/close/is_closed)", Code::E0542.as_str())),
    }
}

// ── sql (SQLite reader + writer, sem driver externo) ─────────────────────────
// Todo o bloco SQL (SQLite/Postgres/MySQL) vive atrás da feature `sql`. Sem ela, o
// crate compila sem os ~11k LOC dos drivers e `import sql` dá um erro limpo (ver
// `load_module`). O `use super::*` traz os helpers do scope-pai (Value, ok, err, …);
// o `use self::sql_bindings::*` reexpõe estas funções no scope-pai para os call sites
// (`load_module`, `call_method`) ficarem inalterados.
#[cfg(feature = "sql")]
use self::sql_bindings::*;
#[cfg(feature = "sql")]
mod sql_bindings {
    use super::*;

pub(super) fn sql_sqlite(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "sqlite")?;
    // Mesma regra do escritor/`query`: um `-wal` NÃO-vazio tem commits que o ficheiro
    // principal ainda não contém — ler só este devolveria dados desactualizados em
    // silêncio (auditoria 2026-12). Erro como valor, a pedir um checkpoint.
    if let Ok(m) = std::fs::metadata(format!("{path}-wal")) {
        if m.len() > 0 {
            return Ok(err(format!(
                "{}: sql.sqlite: '{path}-wal' is not empty — the database has WAL commits this reader cannot see; \
                 checkpoint it first (e.g. `sqlite3 {path} 'PRAGMA wal_checkpoint(TRUNCATE)'`)",
                Code::E0536.as_str()
            )));
        }
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
    Ok(match ayize_stdlib::sqlite::Db::open(bytes) {
        Ok(db) => ok(obj("SqliteDb", db.with_path(path))),
        Err(e) => err(e),
    })
}

/// `sql.sqlite_exec(path, sql [, params]) -> Result<int>` — escreve (CREATE/INSERT/UPDATE/
/// DELETE/DROP) num ficheiro SQLite, criando-o se não existir. Os `?` no SQL são ligados de
/// forma segura a partir de `params`. Devolve as linhas afetadas.
pub(super) fn sql_sqlite_exec(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "sqlite_exec")?;
    let sql = arg_str(args, 1, "sqlite_exec")?;
    // params opcionais em args[2] (ligados aos `?` de forma segura).
    let params = sqlite_free_params_arg(args, 2)?;
    Ok(match ayize_stdlib::sqlite_write::exec_params(&path, &sql, &params) {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(e),
    })
}

/// `sql.sqlite_exec_many(path, sql, rows) -> Result<int>` — `executemany`: o mesmo
/// statement uma vez por lista de parâmetros, numa só transação e numa só reescrita do
/// ficheiro (N `sqlite_exec` custam N reescritas completas).
pub(super) fn sql_sqlite_exec_many(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "sqlite_exec_many")?;
    let sql = arg_str(args, 1, "sqlite_exec_many")?;
    let rows: Vec<Vec<ayize_stdlib::sqlite::Cell>> = match args.get(2) {
        Some(Value::List(xs)) => {
            let xs = xs.borrow();
            let mut out = Vec::with_capacity(xs.len());
            for (i, r) in xs.iter().enumerate() {
                match r {
                    Value::List(_) => out.push(sqlite_free_params_arg(std::slice::from_ref(r), 0)?),
                    other => {
                        return Err(format!(
                            "{}: sqlite_exec_many row {i} must be a list of parameters, got {}",
                            Code::E0531.as_str(),
                            crate::value::type_name(other)
                        ))
                    }
                }
            }
            out
        }
        _ => return Err(crate::codes::err(Code::E0533, "sqlite_exec_many expects (path, sql, rows: list of lists)")),
    };
    Ok(match ayize_stdlib::sqlite_write::exec_many(&path, &sql, &rows) {
        Ok(n) => ok(Value::Int(n as i64)),
        Err(e) => err(e),
    })
}

/// Lê o argumento opcional de parâmetros (uma lista) em `args[i]` → vetor de `Cell` (para
/// as free functions `sqlite_query`/`sqlite_exec`, onde os params vêm depois de path+sql).
pub(super) fn sqlite_free_params_arg(args: &[Value], i: usize) -> Result<Vec<ayize_stdlib::sqlite::Cell>, String> {
    match args.get(i) {
        None | Some(Value::Nil) => Ok(Vec::new()),
        Some(Value::List(xs)) => xs.borrow().iter().map(sqlite_value_to_cell).collect(),
        Some(other) => Err(format!(
            "{}: sqlite params must be a list, got {}",
            Code::E0531.as_str(),
            crate::value::type_name(other)
        )),
    }
}

/// `sql.sqlite_vacuum(path) -> Result<nil>` — compacta/desfragmenta um ficheiro SQLite.
pub(super) fn sql_sqlite_vacuum(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "sqlite_vacuum")?;
    Ok(match ayize_stdlib::sqlite_write::vacuum(&path) {
        Ok(()) => ok(Value::Nil),
        Err(e) => err(e),
    })
}

/// `sql.sqlite_query(path, sql [, params]) -> Result<list[map]>` — corre um `SELECT ...
/// [WHERE] [ORDER BY] [LIMIT]` sobre um ficheiro SQLite (em memória) e devolve linhas como
/// mapas `{coluna: valor}`. Os `?` no SQL são ligados de forma segura a partir de `params`.
pub(super) fn sql_sqlite_query(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "sqlite_query")?;
    let sql = arg_str(args, 1, "sqlite_query")?;
    let params = sqlite_free_params_arg(args, 2)?;
    Ok(match ayize_stdlib::sqlite_write::query_params(&path, &sql, &params) {
        Ok((cols, rows)) => result_v(sqlite_rows_to_maps(&cols, &rows)),
        Err(e) => err(e),
    })
}

/// `Result` do Rust → `Result` da Ayize (`Ok(valor)` / `Err(mensagem)`).
fn result_v(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => ok(v),
        Err(e) => err(e),
    }
}

/// Um mapa guarda um só valor por chave: com duas colunas do mesmo nome, uma perdia-se sem
/// aviso. A verificação olha só para os nomes, por isso a mesma query falha sempre, mesmo
/// quando não devolve linhas. Compara com maiúsculas e minúsculas distintas, como as chaves
/// do mapa: `id` e `ID` cabem as duas.
fn check_unique_columns(columns: &[String]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::with_capacity(columns.len());
    match columns.iter().find(|c| !seen.insert(c.as_str())) {
        None => Ok(()),
        Some(c) => Err(format!(
            "{}: the query returns more than one column named `{c}`, and a map keeps only one; \
             name each one with `AS`, or read the columns by position with `rows`",
            Code::E0534.as_str()
        )),
    }
}

/// Linhas → `list[map]`, com `cell` a converter cada célula. Partilhado pelos três clientes
/// SQL; colunas repetidas são `Err` (ver `check_unique_columns`).
fn rows_to_maps<C>(columns: &[String], rows: &[Vec<C>], cell: fn(&C) -> Value) -> Result<Value, String> {
    check_unique_columns(columns)?;
    Ok(list_v(
        rows.iter()
            .map(|r| map_v(columns.iter().zip(r).map(|(c, v)| (c.clone(), cell(v))).collect()))
            .collect(),
    ))
}

/// Constrói uma `list[map]` a partir de colunas + linhas (partilhado por query/read_table).
pub(super) fn sqlite_rows_to_maps(
    cols: &[String],
    rows: &[Vec<ayize_stdlib::sqlite::Cell>],
) -> Result<Value, String> {
    rows_to_maps(cols, rows, sqlite_cell_to_value)
}

pub(super) fn sqlite_cell_to_value(c: &ayize_stdlib::sqlite::Cell) -> Value {
    use ayize_stdlib::sqlite::Cell;
    match c {
        Cell::Null => Value::Nil,
        Cell::Int(n) => Value::Int(*n),
        Cell::Float(f) => Value::Float(*f),
        Cell::Text(s) => Value::Str(Rc::new(s.clone())),
        Cell::Blob(b) => list_v(b.iter().map(|&x| Value::Int(x as i64)).collect()),
    }
}

/// Converte um `Value` da Ayize numa `Cell` da SQLite (para um `?` ligado). Escalares:
/// int/float/string/bool/nil. Uma lista de inteiros 0..=255 vira um BLOB (espelha
/// `sqlite_cell_to_value`, que mapeia `Cell::Blob` → lista de inteiros).
pub(super) fn sqlite_value_to_cell(v: &Value) -> Result<ayize_stdlib::sqlite::Cell, String> {
    use ayize_stdlib::sqlite::Cell;
    Ok(match v {
        Value::Nil => Cell::Null,
        Value::Bool(b) => Cell::Int(if *b { 1 } else { 0 }),
        Value::Int(n) => Cell::Int(*n),
        Value::Float(f) => Cell::Float(*f),
        Value::Str(s) => Cell::Text((**s).clone()),
        Value::Bytes(b) => Cell::Blob(b.to_vec()),
        Value::List(xs) => {
            let mut bytes = Vec::new();
            for item in xs.borrow().iter() {
                match item {
                    Value::Int(n) if (0..=255).contains(n) => bytes.push(*n as u8),
                    Value::Num(ayize_parser::num::NumKind::U8, n) => bytes.push(*n as u8),
                    _ => {
                        return Err(format!(
                            "{}: sqlite blob bind parameter must be a list of bytes (ints 0..=255)",
                            Code::E0531.as_str()
                        ))
                    }
                }
            }
            Cell::Blob(bytes)
        }
        other => {
            return Err(format!(
                "{}: sqlite bind parameter must be a scalar (int/float/bool/string/nil), bytes or a byte list, got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
    })
}

/// Lê o argumento opcional de parâmetros (uma lista) em `args[1]` → vetor de `Cell`. `None`
/// se ausente; erro se não for uma lista.
pub(super) fn sqlite_params_arg(args: &[Value]) -> Result<Vec<ayize_stdlib::sqlite::Cell>, String> {
    match args.get(1) {
        None | Some(Value::Nil) => Ok(Vec::new()),
        Some(Value::List(xs)) => xs.borrow().iter().map(sqlite_value_to_cell).collect(),
        Some(other) => Err(format!(
            "{}: sqlite params must be a list, got {}",
            Code::E0531.as_str(),
            crate::value::type_name(other)
        )),
    }
}

/// O caminho de ficheiro associado a uma `SqliteDb`, ou um erro pronto a devolver se a BD
/// foi aberta a partir de bytes (sem caminho).
pub(super) fn sqlite_db_path(db: &ayize_stdlib::sqlite::Db, op: &str) -> Result<String, Value> {
    match db.path() {
        Some(p) => Ok(p.to_string()),
        None => Err(err(format!("sqlite {op}: this SqliteDb has no file path (opened from bytes)"))),
    }
}

/// Reabre a BD a partir do seu ficheiro (se tiver caminho) para que a leitura reflita
/// escritas feitas por `exec` (que reescreve o ficheiro). Sem caminho (aberta de bytes),
/// usa o snapshot `db` tal-e-qual. `f` recebe a BD a usar.
pub(super) fn with_fresh_sqlite<T>(
    db: &ayize_stdlib::sqlite::Db,
    f: impl FnOnce(&ayize_stdlib::sqlite::Db) -> Result<T, String>,
) -> Result<T, String> {
    match db.path() {
        Some(p) => {
            let bytes = std::fs::read(p).map_err(|e| format!("sqlite: could not read '{p}': {e}"))?;
            let fresh = ayize_stdlib::sqlite::Db::open(bytes)?;
            f(&fresh)
        }
        None => f(db),
    }
}

pub(super) fn sqlite_method(db: &ayize_stdlib::sqlite::Db, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // ── introspeção (relê do ficheiro p/ refletir escritas) ───────────────────
        "tables" => Ok(match with_fresh_sqlite(db, |d| d.tables()) {
            Ok(ts) => ok(list_v(ts.into_iter().map(|t| Value::Str(Rc::new(t))).collect())),
            Err(e) => err(e),
        }),
        "columns" => {
            let t = arg_str(args, 0, "columns")?;
            Ok(match with_fresh_sqlite(db, |d| d.columns(&t)) {
                Ok(cs) => ok(list_v(cs.into_iter().map(|c| Value::Str(Rc::new(c))).collect())),
                Err(e) => err(e),
            })
        }
        // ── despejo de tabela inteira (era a antiga `.query(table)`) ───────────────
        // .read_table(name) → lista de mapas {coluna: valor} de TODA a tabela.
        "read_table" => {
            let t = arg_str(args, 0, "read_table")?;
            Ok(match with_fresh_sqlite(db, |d| Ok((d.columns(&t)?, d.rows(&t)?))) {
                Ok((cols, rows)) => result_v(sqlite_rows_to_maps(&cols, &rows)),
                Err(e) => err(e),
            })
        }
        // ── verbos unificados: RUN SQL (iguais a postgres/mysql) ───────────────────
        // .query(sql [, params]) → list[map] {coluna: valor}.
        "query" => {
            let sql = arg_str(args, 0, "query")?;
            let params = sqlite_params_arg(args)?;
            let path = match sqlite_db_path(db, "query") {
                Ok(p) => p,
                Err(e) => return Ok(e),
            };
            Ok(match ayize_stdlib::sqlite_write::query_params(&path, &sql, &params) {
                Ok((cols, rows)) => result_v(sqlite_rows_to_maps(&cols, &rows)),
                Err(e) => err(e),
            })
        }
        // .rows(sql [, params]) → list[list] (linhas posicionais).
        "rows" => {
            let sql = arg_str(args, 0, "rows")?;
            let params = sqlite_params_arg(args)?;
            let path = match sqlite_db_path(db, "query") {
                Ok(p) => p,
                Err(e) => return Ok(e),
            };
            Ok(match ayize_stdlib::sqlite_write::query_params(&path, &sql, &params) {
                Ok((_cols, rows)) => {
                    ok(list_v(rows.iter().map(|r| list_v(r.iter().map(sqlite_cell_to_value).collect())).collect()))
                }
                Err(e) => err(e),
            })
        }
        // .exec(sql [, params]) → nº de linhas afetadas (CREATE/INSERT/UPDATE/DELETE/DROP).
        "exec" => {
            let sql = arg_str(args, 0, "exec")?;
            let params = sqlite_params_arg(args)?;
            let path = match sqlite_db_path(db, "write") {
                Ok(p) => p,
                Err(e) => return Ok(e),
            };
            Ok(match ayize_stdlib::sqlite_write::exec_params(&path, &sql, &params) {
                Ok(n) => ok(Value::Int(n as i64)),
                Err(e) => err(e),
            })
        }
        // .vacuum() → compacta/desfragmenta o ficheiro.
        "vacuum" => {
            let path = match sqlite_db_path(db, "vacuum") {
                Ok(p) => p,
                Err(e) => return Ok(e),
            };
            Ok(match ayize_stdlib::sqlite_write::vacuum(&path) {
                Ok(()) => ok(Value::Nil),
                Err(e) => err(e),
            })
        }
        // .close() → liberta a referência (sem estado persistente; presente p/ simetria com PG/MySQL).
        "close" => Ok(Value::Nil),
        other => Err(format!(
            "{}: SqliteDb has no method `{other}` (try query/rows/exec/close/read_table/tables/columns/vacuum)",
            Code::E0542.as_str()
        )),
    }
}

// ── sql.postgres (cliente PostgreSQL wire protocol, sem driver externo) ───────

/// Opções de ligação resolvidas: host, port, user, database, password, timeouts, sslmode.
pub(super) type PgOpts = (String, u16, String, String, Option<String>, u64, u64, String);

/// Lê as opções de `sql.postgres(...)`: ou uma URL `postgres://user:pass@host:port/db`,
/// ou um mapa `{host, port, user, database, password, connect_timeout_ms, read_timeout_ms}`.
pub(super) fn parse_pg_opts(args: &[Value]) -> Result<PgOpts, String> {
    let first = args.first().ok_or_else(|| {
        format!("{}: postgres expects a URL string or an options map", Code::E0533.as_str())
    })?;
    match first {
        Value::Str(s) => parse_pg_url(s),
        Value::Map(m) => {
            let m = m.borrow();
            let get = |k: &str| m.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
            let as_s = |v: &Value| match v {
                Value::Str(s) => Some((**s).clone()),
                _ => None,
            };
            let host = get("host").and_then(|v| as_s(&v)).unwrap_or_else(|| "localhost".to_string());
            let port = match get("port") {
                Some(Value::Int(n)) => n as u16,
                Some(Value::Str(s)) => s.parse().unwrap_or(5432),
                _ => 5432,
            };
            let user = get("user").and_then(|v| as_s(&v)).unwrap_or_else(|| "postgres".to_string());
            let database = get("database").and_then(|v| as_s(&v)).unwrap_or_else(|| user.clone());
            let password = get("password").and_then(|v| as_s(&v));
            let to = |k: &str| match get(k) {
                Some(Value::Int(n)) if n >= 0 => n as u64,
                _ => 0,
            };
            let sslmode = get("sslmode").and_then(|v| as_s(&v)).unwrap_or_else(|| "prefer".to_string());
            Ok((
                host,
                port,
                user,
                database,
                password,
                to("connect_timeout_ms"),
                to("read_timeout_ms"),
                sslmode,
            ))
        }
        _ => Err(format!(
            "{}: postgres expects a URL string or an options map, got {}",
            Code::E0533.as_str(),
            crate::value::type_name(first)
        )),
    }
}

/// Parser mínimo de URL `postgres://[user[:pass]@]host[:port][/db]`.
pub(super) fn parse_pg_url(url: &str) -> Result<PgOpts, String> {
    let rest = url
        .strip_prefix("postgres://")
        .or_else(|| url.strip_prefix("postgresql://"))
        .ok_or_else(|| format!("{}: postgres URL must start with postgres://", Code::E0533.as_str()))?;
    // Separa a query-string (?sslmode=...) — lê o `sslmode` se vier.
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (rest, None),
    };
    let sslmode = query
        .and_then(|q| {
            q.split('&').find_map(|kv| kv.strip_prefix("sslmode=").map(|v| v.to_string()))
        })
        .unwrap_or_else(|| "prefer".to_string());
    // [userinfo@]hostport[/db]
    let (authority, database) = match rest.split_once('/') {
        Some((a, db)) => (a, db.to_string()),
        None => (rest, String::new()),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        Some(ui) => match ui.split_once(':') {
            Some((u, p)) => (u.to_string(), Some(p.to_string())),
            None => (ui.to_string(), None),
        },
        None => ("postgres".to_string(), None),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().unwrap_or(5432)),
        None => (hostport.to_string(), 5432u16),
    };
    let host = if host.is_empty() { "localhost".to_string() } else { host };
    let database = if database.is_empty() { user.clone() } else { database };
    Ok((host, port, user, database, password, 0, 0, sslmode))
}

/// `sql.postgres(url_ou_opts) -> Result<PgConn>` — liga-se a um servidor PostgreSQL.
pub(super) fn sql_postgres(args: &[Value]) -> Result<Value, String> {
    let (host, port, user, database, password, conn_to, read_to, sslmode) = parse_pg_opts(args)?;
    let sslmode = match ayize_stdlib::postgres::SslMode::parse(&sslmode) {
        Ok(m) => m,
        Err(e) => return Ok(err(format!("{}: {e}", Code::E0533.as_str()))),
    };
    // Ligação de rede (DNS/TCP/TLS/auth) fora do token do escalonador.
    Ok(
        match crate::conc::blocking(|| ayize_stdlib::postgres::Conn::connect(
            &host,
            port,
            &user,
            &database,
            password.as_deref(),
            conn_to,
            read_to,
            sslmode,
        )) {
            Ok(c) => ok(obj("PgConn", c)),
            Err(e) => err(format!("{}: postgres connect failed: {e}", Code::E0536.as_str())),
        },
    )
}

/// Converte uma `Cell` (tipo partilhado pelos clientes SQL) para um `Value` da Ayize.
pub(super) fn sql_cell_to_value(c: &ayize_stdlib::sql_wire::Cell) -> Value {
    use ayize_stdlib::sql_wire::Cell;
    match c {
        Cell::Null => Value::Nil,
        Cell::Int(n) => Value::Int(*n),
        Cell::Float(f) => Value::Float(*f),
        Cell::Bool(b) => Value::Bool(*b),
        Cell::Text(s) => Value::Str(Rc::new(s.clone())),
        Cell::Bytes(b) => list_v(b.iter().map(|&x| Value::Int(x as i64)).collect()),
    }
}

/// Linhas → lista de mapas `{coluna: valor}` (ergonómico, como `sqlite.query`).
/// Partilhado por todos os clientes SQL (Postgres/MySQL).
pub(super) fn sql_result_maps(
    columns: &[String],
    rows: &[Vec<ayize_stdlib::sql_wire::Cell>],
) -> Result<Value, String> {
    rows_to_maps(columns, rows, sql_cell_to_value)
}

/// Linhas → lista de listas posicionais. Partilhado por todos os clientes SQL.
pub(super) fn sql_result_rows(rows: &[Vec<ayize_stdlib::sql_wire::Cell>]) -> Value {
    list_v(rows.iter().map(|r| list_v(r.iter().map(sql_cell_to_value).collect())).collect())
}

/// Converte um valor Ayize para um parâmetro de bind (formato texto; `None` = NULL).
/// Só tipos escalares atravessam — listas/mapas/objetos → erro explícito.
pub(super) fn pg_value_to_param(v: &Value) -> Result<Option<String>, String> {
    Ok(match v {
        Value::Nil => None,
        Value::Bool(b) => Some(if *b { "t".to_string() } else { "f".to_string() }),
        Value::Int(n) => Some(n.to_string()),
        Value::Float(f) => Some(if f.is_infinite() {
            if *f > 0.0 { "Infinity".to_string() } else { "-Infinity".to_string() }
        } else if f.is_nan() {
            "NaN".to_string()
        } else {
            f.to_string()
        }),
        Value::Str(s) => Some((**s).clone()),
        other => {
            return Err(format!(
                "{}: postgres bind parameter must be a scalar (int/float/bool/string/nil), got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
    })
}

/// Lê o argumento de parâmetros (uma lista) → vetor de parâmetros de bind.
pub(super) fn pg_params_arg(args: &[Value]) -> Result<Option<Vec<Option<String>>>, String> {
    match args.get(1) {
        None => Ok(None),
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for v in xs.borrow().iter() {
                out.push(pg_value_to_param(v)?);
            }
            Ok(Some(out))
        }
        Some(other) => Err(format!(
            "{}: postgres params must be a list, got {}",
            Code::E0531.as_str(),
            crate::value::type_name(other)
        )),
    }
}

/// Converte o argumento `rows` (uma lista de listas de escalares) num vetor de linhas
/// de células de texto/NULL, reutilizando `cell_fn` (pg/my) para cada valor. Erro
/// explícito se a forma não for uma lista-de-listas de escalares.
pub(super) fn copy_rows_arg(
    args: &[Value],
    i: usize,
    cell_fn: fn(&Value) -> Result<Option<String>, String>,
) -> Result<Vec<Vec<Option<String>>>, String> {
    let outer = match args.get(i) {
        Some(Value::List(xs)) => xs,
        Some(other) => {
            return Err(format!(
                "{}: copy rows must be a list of rows, got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
        None => return Err(format!("{}: copy rows argument is missing", Code::E0533.as_str())),
    };
    let mut rows = Vec::new();
    for row in outer.borrow().iter() {
        let cells = match row {
            Value::List(xs) => {
                let mut cells = Vec::new();
                for v in xs.borrow().iter() {
                    cells.push(cell_fn(v)?);
                }
                cells
            }
            other => {
                return Err(format!(
                    "{}: each copy row must be a list of scalars, got {}",
                    Code::E0531.as_str(),
                    crate::value::type_name(other)
                ))
            }
        };
        rows.push(cells);
    }
    Ok(rows)
}

/// `Vec<Vec<Option<String>>>` (texto/NULL do COPY out) → lista de listas de valores
/// Ayize (string ou nil). Mantém a convenção NULL→nil dos outros clientes SQL.
pub(super) fn copy_out_to_value(rows: Vec<Vec<Option<String>>>) -> Value {
    list_v(
        rows.into_iter()
            .map(|row| {
                list_v(
                    row.into_iter()
                        .map(|cell| match cell {
                            None => Value::Nil,
                            Some(s) => Value::Str(Rc::new(s)),
                        })
                        .collect(),
                )
            })
            .collect(),
    )
}

/// Verdade se o SQL do COPY pede o formato binário (`WITH (FORMAT binary)`), de forma
/// case-insensitive e tolerante a espaços.
pub(super) fn copy_sql_is_binary(sql: &str) -> bool {
    let low = sql.to_ascii_lowercase();
    // Procura "format" seguido (com espaços/iguais opcionais) de "binary". O COPY text
    // não menciona "format binary", por isso esta deteção é suficiente e segura.
    if let Some(i) = low.find("format") {
        let rest = low[i + "format".len()..].trim_start_matches([' ', '\t', '=']);
        return rest.starts_with("binary");
    }
    false
}

/// OIDs comuns do Postgres (espelham `postgres::oid`, que é privado).
mod pg_oid {
    pub const BOOL: i32 = 16;
    pub const BYTEA: i32 = 17;
    pub const INT8: i32 = 20;
    pub const FLOAT8: i32 = 701;
    pub const TEXT: i32 = 25;
}

/// Converte um valor Ayize numa `Cell` tipada (para o COPY binário). `nil` → `Cell::Null`.
/// Listas de inteiros (0..=255) viram `Cell::Bytes` (bytea); o resto escalar mapeia
/// diretamente. Tipos não suportados → erro explícito.
pub(super) fn pg_value_to_cell(v: &Value) -> Result<ayize_stdlib::sql_wire::Cell, String> {
    use ayize_stdlib::sql_wire::Cell;
    Ok(match v {
        Value::Nil => Cell::Null,
        Value::Bool(b) => Cell::Bool(*b),
        Value::Int(n) => Cell::Int(*n),
        Value::Float(f) => Cell::Float(*f),
        Value::Str(s) => Cell::Text((**s).clone()),
        Value::Bytes(b) => Cell::Bytes(b.to_vec()),
        Value::List(xs) => {
            let mut bytes = Vec::with_capacity(xs.borrow().len());
            for item in xs.borrow().iter() {
                match item {
                    Value::Int(n) if (0..=255).contains(n) => bytes.push(*n as u8),
                    Value::Num(ayize_parser::num::NumKind::U8, n) => bytes.push(*n as u8),
                    _ => {
                        return Err(format!(
                            "{}: binary COPY bytea column must be a list of bytes (0..255)",
                            Code::E0531.as_str()
                        ))
                    }
                }
            }
            Cell::Bytes(bytes)
        }
        other => {
            return Err(format!(
                "{}: binary COPY value must be a scalar or byte-list, got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
    })
}

/// Infere o OID de uma coluna a partir do tipo da `Cell` (para o COPY binário, quando o
/// chamador não dá OIDs explícitos). Int→int8, Float→float8, Bool→bool, Bytes→bytea,
/// Text→text. `Null` não informa o tipo (caller usa o 1º valor não-nulo da coluna).
pub(super) fn pg_cell_to_oid(cell: &ayize_stdlib::sql_wire::Cell) -> Option<i32> {
    use ayize_stdlib::sql_wire::Cell;
    match cell {
        Cell::Null => None,
        Cell::Int(_) => Some(pg_oid::INT8),
        Cell::Float(_) => Some(pg_oid::FLOAT8),
        Cell::Bool(_) => Some(pg_oid::BOOL),
        Cell::Bytes(_) => Some(pg_oid::BYTEA),
        Cell::Text(_) => Some(pg_oid::TEXT),
    }
}

/// Constrói as linhas tipadas + os OIDs por coluna a partir do argumento `rows` de
/// `copy_in` binário. Os OIDs são inferidos do 1º valor não-nulo de cada coluna
/// (coluna toda-nula → `text`, neutro). Erro se as linhas tiverem larguras diferentes.
pub(super) fn pg_binary_rows_and_oids(
    args: &[Value],
    i: usize,
) -> Result<(Vec<Vec<ayize_stdlib::sql_wire::Cell>>, Vec<i32>), String> {
    let outer = match args.get(i) {
        Some(Value::List(xs)) => xs,
        Some(other) => {
            return Err(format!(
                "{}: copy rows must be a list of rows, got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
        None => return Err(format!("{}: copy rows argument is missing", Code::E0533.as_str())),
    };
    let mut rows: Vec<Vec<ayize_stdlib::sql_wire::Cell>> = Vec::new();
    let mut oids: Vec<Option<i32>> = Vec::new();
    for row in outer.borrow().iter() {
        let cells = match row {
            Value::List(xs) => {
                let mut cells = Vec::new();
                for v in xs.borrow().iter() {
                    cells.push(pg_value_to_cell(v)?);
                }
                cells
            }
            other => {
                return Err(format!(
                    "{}: each copy row must be a list of scalars, got {}",
                    Code::E0531.as_str(),
                    crate::value::type_name(other)
                ))
            }
        };
        if oids.is_empty() {
            oids = vec![None; cells.len()];
        } else if cells.len() != oids.len() {
            return Err(format!(
                "{}: all binary COPY rows must have the same number of columns",
                Code::E0531.as_str()
            ));
        }
        for (idx, cell) in cells.iter().enumerate() {
            if oids[idx].is_none() {
                oids[idx] = pg_cell_to_oid(cell);
            }
        }
        rows.push(cells);
    }
    // Colunas só-nulas → text (neutro; o servidor aceita NULL em qualquer tipo).
    let oids: Vec<i32> = oids.into_iter().map(|o| o.unwrap_or(pg_oid::TEXT)).collect();
    Ok((rows, oids))
}

/// Lê o argumento opcional de OIDs de `copy_out` binário (lista de inteiros). Ausente
/// → `None` (sem OIDs → cada campo binário é devolvido como texto cru).
pub(super) fn pg_oids_arg(args: &[Value], i: usize) -> Result<Vec<i32>, String> {
    match args.get(i) {
        None | Some(Value::Nil) => Ok(Vec::new()),
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for v in xs.borrow().iter() {
                match v {
                    Value::Int(n) => out.push(*n as i32),
                    other => {
                        return Err(format!(
                            "{}: copy_out binary type-oids must be integers, got {}",
                            Code::E0531.as_str(),
                            crate::value::type_name(other)
                        ))
                    }
                }
            }
            Ok(out)
        }
        Some(other) => Err(format!(
            "{}: copy_out binary type-oids must be a list of integers, got {}",
            Code::E0531.as_str(),
            crate::value::type_name(other)
        )),
    }
}

/// `Vec<Vec<Cell>>` (COPY binário) → lista de listas de valores Ayize (NULL→nil).
pub(super) fn copy_out_cells_to_value(rows: Vec<Vec<ayize_stdlib::sql_wire::Cell>>) -> Value {
    list_v(rows.iter().map(|r| list_v(r.iter().map(sql_cell_to_value).collect())).collect())
}

/// Um statement de pipeline: o SQL + os parâmetros de bind (texto; `None` = NULL).
pub(super) type PipelineStatement = (String, Vec<Option<String>>);

/// Lê o argumento de `pipeline`: uma lista de `[sql, params]` → vetor de (sql, params).
pub(super) fn pg_pipeline_arg(args: &[Value]) -> Result<Vec<PipelineStatement>, String> {
    let outer = match args.first() {
        Some(Value::List(xs)) => xs,
        Some(other) => {
            return Err(format!(
                "{}: pipeline expects a list of [sql, params] pairs, got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
        None => {
            return Err(format!("{}: pipeline statements argument is missing", Code::E0533.as_str()))
        }
    };
    let mut out = Vec::new();
    for item in outer.borrow().iter() {
        match item {
            // Aceita [sql] ou [sql, params].
            Value::List(pair) => {
                let pair = pair.borrow();
                let sql = match pair.first() {
                    Some(Value::Str(s)) => (**s).clone(),
                    _ => {
                        return Err(format!(
                            "{}: each pipeline statement must start with a SQL string",
                            Code::E0531.as_str()
                        ))
                    }
                };
                let params = match pair.get(1) {
                    None | Some(Value::Nil) => Vec::new(),
                    Some(Value::List(ps)) => {
                        let mut v = Vec::new();
                        for p in ps.borrow().iter() {
                            v.push(pg_value_to_param(p)?);
                        }
                        v
                    }
                    Some(other) => {
                        return Err(format!(
                            "{}: pipeline statement params must be a list, got {}",
                            Code::E0531.as_str(),
                            crate::value::type_name(other)
                        ))
                    }
                };
                out.push((sql, params));
            }
            // Aceita também só uma string (sem params).
            Value::Str(s) => out.push(((**s).clone(), Vec::new())),
            other => {
                return Err(format!(
                    "{}: each pipeline statement must be a [sql, params] list or a SQL string, got {}",
                    Code::E0531.as_str(),
                    crate::value::type_name(other)
                ))
            }
        }
    }
    Ok(out)
}

/// Converte os resultados de um pipeline em uma lista (um por statement). Cada elemento
/// é um mapa: `{ok: bool, command_tag, affected, rows}` — `rows` é a lista de mapas
/// `{coluna: valor}` (como `.query`). Um statement falhado tem `ok=false` e a mensagem
/// no `command_tag`; um saltado tem `ok=false` e `command_tag` a começar por "SKIPPED".
/// Um statement com colunas repetidas também tem `ok=false` e `rows` vazio, mas o servidor
/// executou-o: a mensagem di-lo, e `affected` e os outros resultados mantêm-se.
pub(super) fn pipeline_results_to_value(results: &[ayize_stdlib::postgres::QueryResult]) -> Value {
    list_v(
        results
            .iter()
            .map(|r| {
                let ran = !(r.command_tag.starts_with("ERROR")
                    || r.command_tag.starts_with("SKIPPED"));
                let (ok_flag, tag, rows) = match sql_result_maps(&r.columns, &r.rows) {
                    Ok(rows) => (ran, r.command_tag.clone(), rows),
                    Err(e) => (
                        false,
                        format!("ERROR: {e} (the server did run this statement: {})", r.command_tag),
                        list_v(Vec::new()),
                    ),
                };
                map_v(vec![
                    ("ok".to_string(), Value::Bool(ok_flag)),
                    ("command_tag".to_string(), Value::Str(Rc::new(tag))),
                    ("affected".to_string(), Value::Int(r.affected)),
                    ("rows".to_string(), rows),
                ])
            })
            .collect(),
    )
}

/// Num SQL com vários statements (`SELECT …; SELECT …`), só um pode devolver linhas: juntas,
/// ficavam todas com os nomes de coluna do último. `SET …; SELECT …` tem um só resultado e
/// passa; `exec` não lê linhas e aceita qualquer script.
pub(super) fn check_single_result(res: &ayize_stdlib::postgres::QueryResult) -> Result<(), String> {
    if res.result_sets <= 1 {
        return Ok(());
    }
    Err(format!(
        "{}: {} statements in this SQL return a result, and only one can be read; send each in its own \
         call, or use `pipeline` (the server did run all the statements)",
        Code::E0534.as_str(),
        res.result_sets
    ))
}

pub(super) fn pgconn_method(c: &ayize_stdlib::postgres::Conn, method: &str, args: &[Value]) -> Result<Value, String> {
    let io_err = |e: std::io::Error| err(format!("{}: {e}", Code::E0536.as_str()));
    // Executa `sql` com `params` (extended query) ou sem (simple query).
    // Os params são extraídos ANTES (tocam em `Value`s); só a ida à rede corre fora do
    // token do escalonador (`conc::blocking`) — as outras tarefas não congelam.
    let run = |sql: &str| -> std::io::Result<ayize_stdlib::postgres::QueryResult> {
        let params = pg_params_arg(args).ok().flatten(); // erro de params tratado abaixo
        crate::conc::blocking(|| match &params {
            Some(params) => c.query_params(sql, params),
            None => c.simple_query(sql),
        })
    };
    match method {
        // .query(sql [, params]) → lista de mapas {coluna: valor}. Com params usa
        // prepared statement (defesa contra injeção).
        "query" => {
            let sql = arg_str(args, 0, "query")?;
            pg_params_arg(args)?; // valida os params cedo (erro claro)
            Ok(match run(&sql) {
                Ok(res) => result_v(check_single_result(&res).and_then(|()| sql_result_maps(&res.columns, &res.rows))),
                Err(e) => io_err(e),
            })
        }
        // .rows(sql [, params]) → lista de linhas posicionais (lista de listas).
        "rows" => {
            let sql = arg_str(args, 0, "rows")?;
            pg_params_arg(args)?;
            Ok(match run(&sql) {
                Ok(res) => result_v(check_single_result(&res).map(|()| sql_result_rows(&res.rows))),
                Err(e) => io_err(e),
            })
        }
        // .exec(sql [, params]) → nº de linhas afetadas (INSERT/UPDATE/DELETE/DDL).
        "exec" => {
            let sql = arg_str(args, 0, "exec")?;
            pg_params_arg(args)?;
            Ok(match run(&sql) {
                Ok(res) => ok(Value::Int(res.affected)),
                Err(e) => io_err(e),
            })
        }
        // .param(chave) → valor de um parâmetro do servidor (ex.: server_version) ou nil.
        "param" => {
            let k = arg_str(args, 0, "param")?;
            Ok(c.param(&k).map(|v| Value::Str(Rc::new(v))).unwrap_or(Value::Nil))
        }
        // .copy_in(sql, rows) → bulk insert via COPY FROM STDIN. `rows` é uma lista de
        // listas de escalares; devolve o nº de linhas carregadas. Auto-usa o formato
        // **binário** quando o SQL contém `WITH (FORMAT binary)` (mais rápido e exato
        // para numerics/timestamps): os OIDs são inferidos dos valores de cada coluna.
        "copy_in" => {
            let sql = arg_str(args, 0, "copy_in")?;
            if copy_sql_is_binary(&sql) {
                let (rows, inferred) = pg_binary_rows_and_oids(args, 1)?;
                // OIDs explícitos (3º arg) têm prioridade — necessários quando as colunas
                // não são int8/float8/text (ex.: int4, numeric, timestamp), porque o COPY
                // binário exige que o formato on-wire bata **exatamente** com o tipo da
                // coluna. Sem 3º arg, infere-se a partir dos valores (Int→int8, etc.).
                let explicit = pg_oids_arg(args, 2)?;
                let oids = if explicit.is_empty() { inferred } else { explicit };
                Ok(match crate::conc::blocking(|| c.copy_in_binary(&sql, &rows, &oids)) {
                    Ok(n) => ok(Value::Int(n as i64)),
                    Err(e) => io_err(e),
                })
            } else {
                let rows = copy_rows_arg(args, 1, pg_value_to_param)?;
                Ok(match crate::conc::blocking(|| c.copy_in(&sql, &rows)) {
                    Ok(n) => ok(Value::Int(n as i64)),
                    Err(e) => io_err(e),
                })
            }
        }
        // .copy_out(sql [, type_oids]) → bulk export via COPY TO STDOUT → lista de listas
        // (NULL→nil). Auto-usa o formato **binário** quando o SQL contém
        // `WITH (FORMAT binary)`; nesse caso `type_oids` (lista de inteiros, uma por
        // coluna) permite descodificar por tipo (sem ela, cada campo vem como texto cru).
        "copy_out" => {
            let sql = arg_str(args, 0, "copy_out")?;
            if copy_sql_is_binary(&sql) {
                let oids = pg_oids_arg(args, 1)?;
                Ok(match crate::conc::blocking(|| c.copy_out_binary(&sql, &oids)) {
                    Ok(rows) => ok(copy_out_cells_to_value(rows)),
                    Err(e) => io_err(e),
                })
            } else {
                Ok(match crate::conc::blocking(|| c.copy_out(&sql)) {
                    Ok(rows) => ok(copy_out_to_value(rows)),
                    Err(e) => io_err(e),
                })
            }
        }
        // .pipeline(statements) → envia vários extended queries de uma vez (um Sync) e
        // devolve uma lista de resultados (um por statement), na ordem. `statements` é
        // uma lista de [sql, params] (ou só uma string). Cada resultado é um mapa
        // {ok, command_tag, affected, rows}.
        "pipeline" => {
            let stmts = pg_pipeline_arg(args)?;
            Ok(match crate::conc::blocking(|| c.pipeline(&stmts)) {
                Ok(results) => ok(pipeline_results_to_value(&results)),
                Err(e) => io_err(e),
            })
        }
        // .close() → fecha a ligação.
        "close" => {
            c.close();
            Ok(Value::Nil)
        }
        other => Err(format!(
            "{}: PgConn has no method `{other}` (try query/rows/exec/param/copy_in/copy_out/pipeline/close)",
            Code::E0542.as_str()
        )),
    }
}

// ── sql.mysql (cliente MySQL/MariaDB wire protocol, sem driver externo) ───────

/// Opções de ligação MySQL resolvidas: host, port, user, database, password, timeouts, sslmode.
pub(super) type MyOpts = (String, u16, String, String, String, u64, u64, String);

pub(super) fn parse_my_opts(args: &[Value]) -> Result<MyOpts, String> {
    let first = args.first().ok_or_else(|| {
        format!("{}: mysql expects a URL string or an options map", Code::E0533.as_str())
    })?;
    match first {
        Value::Str(s) => parse_my_url(s),
        Value::Map(m) => {
            let m = m.borrow();
            let get = |k: &str| m.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
            let as_s = |v: &Value| match v {
                Value::Str(s) => Some((**s).clone()),
                _ => None,
            };
            let host = get("host").and_then(|v| as_s(&v)).unwrap_or_else(|| "localhost".to_string());
            let port = match get("port") {
                Some(Value::Int(n)) => n as u16,
                Some(Value::Str(s)) => s.parse().unwrap_or(3306),
                _ => 3306,
            };
            let user = get("user").and_then(|v| as_s(&v)).unwrap_or_else(|| "root".to_string());
            let database = get("database").and_then(|v| as_s(&v)).unwrap_or_default();
            let password = get("password").and_then(|v| as_s(&v)).unwrap_or_default();
            let to = |k: &str| match get(k) {
                Some(Value::Int(n)) if n >= 0 => n as u64,
                _ => 0,
            };
            let sslmode =
                get("sslmode").and_then(|v| as_s(&v)).unwrap_or_else(|| "preferred".to_string());
            Ok((
                host,
                port,
                user,
                database,
                password,
                to("connect_timeout_ms"),
                to("read_timeout_ms"),
                sslmode,
            ))
        }
        _ => Err(format!(
            "{}: mysql expects a URL string or an options map, got {}",
            Code::E0533.as_str(),
            crate::value::type_name(first)
        )),
    }
}

/// Parser mínimo de URL `mysql://[user[:pass]@]host[:port][/db]`.
pub(super) fn parse_my_url(url: &str) -> Result<MyOpts, String> {
    let rest = url
        .strip_prefix("mysql://")
        .or_else(|| url.strip_prefix("mariadb://"))
        .ok_or_else(|| format!("{}: mysql URL must start with mysql://", Code::E0533.as_str()))?;
    // Separa a query-string (?sslmode=...) — lê o `sslmode` se vier.
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (rest, None),
    };
    let sslmode = query
        .and_then(|q| {
            q.split('&').find_map(|kv| kv.strip_prefix("sslmode=").map(|v| v.to_string()))
        })
        .unwrap_or_else(|| "preferred".to_string());
    let (authority, database) = match rest.split_once('/') {
        Some((a, db)) => (a, db.to_string()),
        None => (rest, String::new()),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        Some(ui) => match ui.split_once(':') {
            Some((u, p)) => (u.to_string(), p.to_string()),
            None => (ui.to_string(), String::new()),
        },
        None => ("root".to_string(), String::new()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().unwrap_or(3306)),
        None => (hostport.to_string(), 3306u16),
    };
    let host = if host.is_empty() { "localhost".to_string() } else { host };
    Ok((host, port, user, database, password, 0, 0, sslmode))
}

/// `sql.mysql(url_ou_opts) -> Result<MyConn>` — liga-se a um servidor MySQL/MariaDB.
pub(super) fn sql_mysql(args: &[Value]) -> Result<Value, String> {
    let (host, port, user, database, password, conn_to, read_to, sslmode) = parse_my_opts(args)?;
    let sslmode = match ayize_stdlib::mysql::SslMode::parse(&sslmode) {
        Ok(m) => m,
        Err(e) => return Ok(err(format!("{}: {e}", Code::E0533.as_str()))),
    };
    Ok(
        // Ligação de rede fora do token do escalonador.
        match crate::conc::blocking(|| ayize_stdlib::mysql::Conn::connect(
            &host, port, &user, &database, &password, conn_to, read_to, sslmode,
        )) {
            Ok(c) => ok(obj("MyConn", c)),
            Err(e) => err(format!("{}: mysql connect failed: {e}", Code::E0536.as_str())),
        },
    )
}


/// Converte um valor Ayize para um parâmetro de bind **MySQL**. Igual ao do Postgres,
/// exceto o bool: o MySQL converte strings não-numéricas para 0, por isso `true`/`false`
/// têm de ser `"1"`/`"0"` (`"t"`/`"f"` dariam 0 em ambos os casos → corrupção silenciosa).
pub(super) fn my_value_to_param(v: &Value) -> Result<Option<String>, String> {
    match v {
        Value::Bool(b) => Ok(Some(if *b { "1".to_string() } else { "0".to_string() })),
        _ => pg_value_to_param(v),
    }
}

/// Lê o argumento de parâmetros (uma lista) → vetor de binds MySQL.
pub(super) fn my_params_arg(args: &[Value]) -> Result<Option<Vec<Option<String>>>, String> {
    match args.get(1) {
        None => Ok(None),
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for v in xs.borrow().iter() {
                out.push(my_value_to_param(v)?);
            }
            Ok(Some(out))
        }
        Some(other) => Err(format!(
            "{}: mysql params must be a list, got {}",
            Code::E0531.as_str(),
            crate::value::type_name(other)
        )),
    }
}

/// Lê o 3º argumento opcional do `load_data` — um mapa de opções — para um
/// `LoadDataOpts`. Chaves aceites (todas opcionais): `field_term`/`escape`/`line_term`
/// (strings) e `columns` (lista de strings). `escape` tem de ser um único caráter.
pub(super) fn my_load_opts_arg(args: &[Value], i: usize) -> Result<ayize_stdlib::mysql::LoadDataOpts, String> {
    let mut opts = ayize_stdlib::mysql::LoadDataOpts::default();
    match args.get(i) {
        None | Some(Value::Nil) => return Ok(opts),
        Some(Value::Map(m)) => {
            for (k, v) in m.borrow().iter() {
                match k.as_str() {
                    "field_term" => opts.field_term = as_str(v, "field_term")?.to_string(),
                    "line_term" => opts.line_term = as_str(v, "line_term")?.to_string(),
                    "escape" => {
                        let s = as_str(v, "escape")?;
                        let mut chars = s.chars();
                        match (chars.next(), chars.next()) {
                            (Some(c), None) => opts.escape = c,
                            _ => {
                                return Err(format!(
                                    "{}: load_data escape must be a single character",
                                    Code::E0531.as_str()
                                ))
                            }
                        }
                    }
                    "columns" => {
                        if let Value::List(xs) = v {
                            let mut cols = Vec::new();
                            for c in xs.borrow().iter() {
                                cols.push(as_str(c, "column name")?.to_string());
                            }
                            opts.columns = cols;
                        } else {
                            return Err(format!(
                                "{}: load_data columns must be a list of strings",
                                Code::E0531.as_str()
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(other) => {
            return Err(format!(
                "{}: load_data options must be a map, got {}",
                Code::E0531.as_str(),
                crate::value::type_name(other)
            ))
        }
    }
    if opts.field_term.is_empty() || opts.line_term.is_empty() {
        return Err(format!(
            "{}: load_data field_term and line_term must be non-empty",
            Code::E0534.as_str()
        ));
    }
    Ok(opts)
}

pub(super) fn myconn_method(c: &ayize_stdlib::mysql::Conn, method: &str, args: &[Value]) -> Result<Value, String> {
    let io_err = |e: std::io::Error| err(format!("{}: {e}", Code::E0536.as_str()));

    // .load_data(table, rows [, opts]) → bulk load via LOAD DATA LOCAL INFILE; devolve o
    // nº de linhas carregadas. `rows` é uma lista de listas de escalares (NULL→nil);
    // `opts` (opcional) é um mapa com field_term/escape/line_term/columns. Tratado antes
    // do parse de `params` (args[1] aqui é uma lista de listas, não de escalares).
    if method == "load_data" {
        let table = arg_str(args, 0, "load_data")?;
        let rows = copy_rows_arg(args, 1, my_value_to_param)?;
        let opts = my_load_opts_arg(args, 2)?;
        return Ok(match crate::conc::blocking(|| c.load_data(&table, &rows, &opts)) {
            Ok(n) => ok(Value::Int(n)),
            Err(e) => io_err(e),
        });
    }

    // Parseia os params UMA vez (erro de params surge cedo). Com lista → prepared
    // statement (defesa contra injeção); sem → COM_QUERY.
    let params = my_params_arg(args)?;
    // Só a ida à rede corre fora do token do escalonador (`conc::blocking`).
    let run = |sql: &str| -> std::io::Result<ayize_stdlib::mysql::QueryResult> {
        crate::conc::blocking(|| match &params {
            Some(p) => c.query_params(sql, p),
            None => c.query(sql),
        })
    };
    match method {
        // .query(sql [, params]) → lista de mapas {coluna: valor}.
        "query" => {
            let sql = arg_str(args, 0, "query")?;
            Ok(match run(&sql) {
                Ok(res) => result_v(sql_result_maps(&res.columns, &res.rows)),
                Err(e) => io_err(e),
            })
        }
        // .rows(sql [, params]) → lista de linhas posicionais (lista de listas).
        "rows" => {
            let sql = arg_str(args, 0, "rows")?;
            Ok(match run(&sql) {
                Ok(res) => ok(sql_result_rows(&res.rows)),
                Err(e) => io_err(e),
            })
        }
        // .exec(sql [, params]) → nº de linhas afetadas (INSERT/UPDATE/DELETE/DDL).
        "exec" => {
            let sql = arg_str(args, 0, "exec")?;
            Ok(match run(&sql) {
                Ok(res) => ok(Value::Int(res.affected)),
                Err(e) => io_err(e),
            })
        }
        // .insert(sql [, params]) → último AUTO_INCREMENT (após INSERT); string se não couber
        // num `int`, como na leitura da coluna.
        "insert" => {
            let sql = arg_str(args, 0, "insert")?;
            Ok(match run(&sql) {
                Ok(res) => ok(sql_cell_to_value(&res.last_insert_id)),
                Err(e) => io_err(e),
            })
        }
        // .query_cursor(sql, params, batch) → lista de mapas {coluna: valor}, mas obtida
        // via cursor server-side read-only (COM_STMT_FETCH em lotes de `batch` linhas),
        // para baixar o pico de memória do servidor em result-sets grandes. `params` é
        // uma lista (pode ser vazia); `batch` é um inteiro > 0.
        "query_cursor" => {
            let sql = arg_str(args, 0, "query_cursor")?;
            let p = params.clone().unwrap_or_default();
            let batch = req_count(args, 2, "query_cursor batch")?;
            if batch == 0 {
                return Err(format!(
                    "{}: query_cursor batch must be > 0",
                    Code::E0534.as_str()
                ));
            }
            let batch = batch.min(u32::MAX as usize) as u32;
            Ok(match crate::conc::blocking(|| c.query_cursor(&sql, &p, batch)) {
                Ok(res) => result_v(sql_result_maps(&res.columns, &res.rows)),
                Err(e) => io_err(e),
            })
        }
        // .server_version() → versão do servidor.
        "server_version" => Ok(Value::Str(Rc::new(c.server_version().to_string()))),
        "close" => {
            c.close();
            Ok(Value::Nil)
        }
        other => Err(format!(
            "{}: MyConn has no method `{other}` (try query/rows/exec/insert/load_data/query_cursor/server_version/close)",
            Code::E0542.as_str()
        )),
    }
}
} // mod sql_bindings (feature = "sql")

// ── collections (Counter / frequências) ──────────────────────────────────────
/// Conta as ocorrências dos elementos de uma lista, com a chave = representação textual
/// do elemento (ordem de inserção preservada).
fn counts_of(args: &[Value], what: &str) -> Result<Vec<(String, i64)>, String> {
    let xs = match args.first() {
        Some(Value::List(xs)) => xs,
        _ => return Err(format!("{}: collections.{what}: the 1st argument must be a list", Code::E0531.as_str())),
    };
    let mut counts: Vec<(String, i64)> = Vec::new();
    for v in xs.borrow().iter() {
        let key = crate::value::display(v);
        match counts.iter_mut().find(|(k, _)| *k == key) {
            Some((_, c)) => *c += 1,
            None => counts.push((key, 1)),
        }
    }
    Ok(counts)
}

fn coll_counter(args: &[Value]) -> Result<Value, String> {
    let counts = counts_of(args, "counter")?;
    let pairs: Vec<(String, Value)> = counts.into_iter().map(|(k, c)| (k, Value::Int(c))).collect();
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(pairs.into()))))
}

fn coll_most_common(args: &[Value]) -> Result<Value, String> {
    let mut counts = counts_of(args, "most_common")?;
    // ordena por contagem desc; empate → chave asc (determinístico).
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if let Some(n) = args.get(1) {
        let n = as_int(n, "most_common n")?.max(0) as usize;
        counts.truncate(n);
    }
    let out: Vec<Value> = counts.into_iter().map(|(k, c)| Value::Tuple(Rc::new(vec![Value::Str(Rc::new(k)), Value::Int(c)]))).collect();
    Ok(list_v(out))
}

// ── chat (templates de conversa) ─────────────────────────────────────────────
fn chat_render(args: &[Value]) -> Result<Value, String> {
    // messages: lista de mapas {role, content}.
    let msgs = match args.first() {
        Some(Value::List(xs)) => {
            let mut v = Vec::new();
            for m in xs.borrow().iter() {
                let map = match m {
                    Value::Map(mm) => mm.borrow(),
                    _ => return Err(format!("{}: chat.render: each message must be a map {{role, content}}", Code::E0531.as_str())),
                };
                let get = |k: &str| -> Result<String, String> {
                    map.iter().find(|(kk, _)| kk == k).map(|(_, v)| as_str(v, k).map(|s| s.to_string()))
                        .unwrap_or_else(|| Err(format!("{}: chat.render: message without `{k}`", Code::E0533.as_str())))
                };
                v.push(ayize_stdlib::chat::Msg { role: get("role")?, content: get("content")? });
            }
            v
        }
        _ => return Err(format!("{}: chat.render: the 1st argument must be a list of messages", Code::E0531.as_str())),
    };
    let format = arg_str(args, 1, "render")?;
    // 3.º arg opcional: add_generation_prompt (bool, default true).
    let gen = match args.get(2) {
        Some(Value::Bool(b)) => *b,
        None => true,
        Some(_) => return Err(format!("{}: chat.render: `add_generation_prompt` must be a bool", Code::E0531.as_str())),
    };
    ayize_stdlib::chat::render(&msgs, &format, gen)
        .map(|s| Value::Str(Rc::new(s)))
        .map_err(|e| format!("{}: {e}", Code::E0531.as_str()))
}

// ── retry (repetição com backoff exponencial) ────────────────────────────────
fn retry_run(args: &[Value]) -> Result<Value, String> {
    let attempts = req_count(args, 0, "retry attempts")?.max(1);
    let base_ms = as_int(args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "retry expects base_ms"))?, "base_ms")?.max(0) as u64;
    let f = args.get(2).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "retry expects a function"))?;
    if !matches!(f, Value::Closure { .. } | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_)) {
        return Err(crate::codes::err(Code::E0531, "retry.run: the 3rd argument must be a function"));
    }
    let mut last = Value::Nil;
    for i in 0..attempts {
        let r = crate::eval::call(f.clone(), vec![]).map_err(|c| c.into_message())?;
        match r {
            // Err Result → repete (com backoff), guardando o último.
            Value::Result(false, _) => {
                last = r;
                if i + 1 < attempts && base_ms > 0 {
                    // backoff exponencial determinístico, com tecto de 60s.
                    let delay = base_ms.saturating_mul(1u64 << i.min(20)).min(60_000);
                    crate::conc::blocking(|| std::thread::sleep(std::time::Duration::from_millis(delay)));
                }
            }
            // Ok ou valor não-Result → sucesso, devolve imediatamente.
            other => return Ok(other),
        }
    }
    Ok(last) // esgotou as tentativas: devolve o último Err
}

/// `trace.span(name, f, attrs: {..}?)` — corre `f` e devolve o que ela devolver. Com `ayize run --trace`,
/// o intervalo fica no traço; sem ele, só chama `f`.
fn trace_span(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["attrs"], "trace.span")?;
    let (name, f) = match pos {
        [Value::Str(name), f] => (name, f),
        [other, _] => {
            return Err(crate::codes::err(Code::E0531, format!("trace.span: the name must be a string, got {}", crate::value::type_name(other))))
        }
        _ => return Err(crate::codes::err(Code::E0533, "trace.span expects a name and a function")),
    };
    if !matches!(f, Value::Closure { .. } | Value::Native(_) | Value::NativeFn(_) | Value::NativeClosure(_)) {
        return Err(crate::codes::err(Code::E0531, format!("trace.span: the second argument must be a function, got {}", crate::value::type_name(f))));
    }
    // Validado também sem traço: um programa não pode falhar só quando se liga o `--trace`.
    let attrs = match kw.get("attrs") {
        None => None,
        Some(m @ Value::Map(_)) => Some(value_to_json(m)?),
        Some(other) => {
            return Err(crate::codes::err(Code::E0531, format!("trace.span: `attrs` must be a map, got {}", crate::value::type_name(other))))
        }
    };
    let span = crate::trace::span_start(crate::conc::scheduled_task(), name, attrs);
    let r = crate::eval::call(f.clone(), vec![]).map_err(|c| c.into_message());
    if let Some(span) = span {
        crate::trace::span_end(span, matches!(r, Err(_) | Ok(Value::Result(false, _))));
    }
    r
}

// ── vec (operações de embeddings / RAG) ──────────────────────────────────────
fn vec_dot(args: &[Value]) -> Result<Value, String> {
    let a = as_f64_list(args.first(), "dot a")?;
    let b = as_f64_list(args.get(1), "dot b")?;
    ayize_stdlib::vec::dot(&a, &b).map(Value::Float).map_err(|e| format!("{}: {e}", Code::E0562.as_str()))
}
fn vec_norm(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Float(ayize_stdlib::vec::norm(&as_f64_list(args.first(), "norm")?)))
}
fn vec_normalize(args: &[Value]) -> Result<Value, String> {
    let a = as_f64_list(args.first(), "normalize")?;
    Ok(list_v(ayize_stdlib::vec::normalize(&a).into_iter().map(Value::Float).collect()))
}
fn vec_cosine(args: &[Value]) -> Result<Value, String> {
    let a = as_f64_list(args.first(), "cosine a")?;
    let b = as_f64_list(args.get(1), "cosine b")?;
    ayize_stdlib::vec::cosine(&a, &b).map(Value::Float).map_err(|e| format!("{}: {e}", Code::E0562.as_str()))
}
fn vec_top_k(args: &[Value]) -> Result<Value, String> {
    let query = as_f64_list(args.first(), "top_k query")?;
    // matriz: lista de vetores (lista de lista[float]).
    let rows: Vec<Vec<f64>> = match args.get(1) {
        Some(Value::List(xs)) => {
            let mut v = Vec::new();
            for row in xs.borrow().iter() {
                v.push(as_f64_list(Some(row), "top_k matrix row")?);
            }
            v
        }
        _ => return Err(format!("{}: vec.top_k: the matrix must be a list of vectors", Code::E0531.as_str())),
    };
    let k = req_count(args, 2, "top_k k")?;
    let out = ayize_stdlib::vec::top_k(&query, &rows, k).map_err(|e| format!("{}: {e}", Code::E0562.as_str()))?;
    // devolve lista de tuplos (índice, score).
    Ok(list_v(out.into_iter().map(|(i, s)| Value::Tuple(Rc::new(vec![Value::Int(i as i64), Value::Float(s)]))).collect()))
}

// ── sample (estratégias de descodificação de LLMs) ───────────────────────────
/// O 1.º argumento, uma lista não vazia: sem elementos não há índice para escolher (o `multinomial`
/// devolvia 0, e o `top_k`/`top_p` entravam em pânico).
fn non_empty_f64s(args: &[Value], func: &str, what: &str) -> Result<Vec<f64>, String> {
    let xs = as_f64_list(args.first(), &format!("{func} {what}"))?;
    if xs.is_empty() {
        return Err(crate::codes::err(Code::E0534, format!("sample.{func}: `{what}` must not be empty")));
    }
    Ok(xs)
}
fn sample_argmax(args: &[Value]) -> Result<Value, String> {
    let logits = non_empty_f64s(args, "argmax", "logits")?;
    Ok(Value::Int(ayize_stdlib::sample::argmax(&logits) as i64))
}
fn sample_softmax(args: &[Value]) -> Result<Value, String> {
    let logits = as_f64_list(args.first(), "softmax logits")?;
    let temp = match args.get(1) {
        Some(_) => as_float(args, 1, "softmax temperature")?,
        None => 1.0,
    };
    Ok(list_v(ayize_stdlib::sample::softmax(&logits, temp).into_iter().map(Value::Float).collect()))
}
fn sample_top_k(args: &[Value]) -> Result<Value, String> {
    let logits = non_empty_f64s(args, "top_k", "logits")?;
    let k = req_count(args, 1, "top_k k")?;
    let temp = as_float(args, 2, "top_k temperature")?;
    let seed = as_int(args.get(3).ok_or_else(|| crate::codes::err(Code::E0533, "top_k expects a seed"))?, "seed")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(Value::Int(ayize_stdlib::sample::top_k(&logits, k, temp, &mut rng) as i64))
}
fn sample_top_p(args: &[Value]) -> Result<Value, String> {
    let logits = non_empty_f64s(args, "top_p", "logits")?;
    let p = as_float(args, 1, "top_p p")?;
    let temp = as_float(args, 2, "top_p temperature")?;
    let seed = as_int(args.get(3).ok_or_else(|| crate::codes::err(Code::E0533, "top_p expects a seed"))?, "seed")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(Value::Int(ayize_stdlib::sample::top_p(&logits, p, temp, &mut rng) as i64))
}
fn sample_multinomial(args: &[Value]) -> Result<Value, String> {
    let probs = non_empty_f64s(args, "multinomial", "probs")?;
    let seed = as_int(args.get(1).ok_or_else(|| crate::codes::err(Code::E0533, "multinomial expects a seed"))?, "seed")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(Value::Int(ayize_stdlib::sample::multinomial(&probs, &mut rng) as i64))
}
fn sample_rep_penalty(args: &[Value]) -> Result<Value, String> {
    let logits = as_f64_list(args.first(), "repetition_penalty logits")?;
    let prev = arg_ids(args, 1, "repetition_penalty")?;
    let penalty = as_float(args, 2, "repetition_penalty")?;
    Ok(list_v(ayize_stdlib::sample::repetition_penalty(&logits, &prev, penalty).into_iter().map(Value::Float).collect()))
}

// ── uuid (RFC 9562, inspirado no google/uuid do Go) ──────────────────────────
fn uuid_v4(_args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::uuid::v4() {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("uuid.v4 failed: {e}")),
    })
}
fn uuid_v7(_args: &[Value]) -> Result<Value, String> {
    Ok(match ayize_stdlib::uuid::v7() {
        Ok(s) => ok(Value::Str(Rc::new(s))),
        Err(e) => err(format!("uuid.v7 failed: {e}")),
    })
}
fn uuid_nil(_args: &[Value]) -> Result<Value, String> {
    Ok(Value::Str(Rc::new(ayize_stdlib::uuid::nil())))
}
fn uuid_parse(args: &[Value]) -> Result<Value, String> {
    let s = arg_str(args, 0, "parse")?;
    // devolve um Result da linguagem (Ok(canónico) / Err(motivo)).
    Ok(match ayize_stdlib::uuid::parse(&s) {
        Ok(c) => ok(Value::Str(Rc::new(c))),
        Err(e) => err(e),
    })
}
fn uuid_is_valid(args: &[Value]) -> Result<Value, String> {
    Ok(Value::Bool(ayize_stdlib::uuid::is_valid(&arg_str(args, 0, "is_valid")?)))
}
fn uuid_version(args: &[Value]) -> Result<Value, String> {
    let s = arg_str(args, 0, "version")?;
    Ok(match ayize_stdlib::uuid::version(&s) {
        Ok(v) => ok(Value::Int(v)),
        Err(e) => err(e),
    })
}

/// `spm.from_file(path) -> Result<Spm>`: um ficheiro em falta ou inválido é um `Err` que o
/// programa trata com `?`/`unwrap_or`, não um erro que o termina. Só um argumento que não é
/// string continua a ser um erro de chamada.
fn spm_from_file(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "from_file")?;
    Ok(as_result((|| {
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
        let tok = ayize_stdlib::spm::SpmTokenizer::from_model(&bytes).map_err(|e| format!("{}: {e}", Code::E0563.as_str()))?;
        Ok(obj("Spm", tok))
    })()))
}

fn spm_method(t: &ayize_stdlib::spm::SpmTokenizer, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "encode" => {
            let text = arg_str(args, 0, "encode")?;
            let ids = t.encode(&text);
            Ok(Value::list(ids.into_iter().map(|n| Value::Int(n as i64)).collect()))
        }
        "decode" => {
            let ids = arg_ids(args, 0, "decode")?;
            let ids32: Vec<i32> = ids.iter().map(|&n| n as i32).collect();
            let s = t.decode(&ids32).map_err(|e| format!("{}: {e}", Code::E0563.as_str()))?;
            Ok(Value::Str(Rc::new(s)))
        }
        "vocab_size" => Ok(Value::Int(t.vocab_size() as i64)),
        other => Err(format!("{}: Spm has no method `{other}` (try encode/decode/vocab_size)", Code::E0542.as_str())),
    }
}

/// `bpe.from_file(path) -> Result<Bpe>`: como o [`spm_from_file`].
fn hf_bpe_from_file(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "from_file")?;
    Ok(as_result((|| {
        let src = std::fs::read_to_string(&path)
            .map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
        let tok = ayize_stdlib::bpe::Bpe::from_json(&src).map_err(|e| format!("{}: {e}", Code::E0563.as_str()))?;
        Ok(obj("HfBpe", tok))
    })()))
}

fn hf_bpe_method(t: &ayize_stdlib::bpe::Bpe, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .encode(text) → list[int] (ids do tokenizer; os tokens especiais do ficheiro contam)
        // .encode_ordinary(text) → idem, mas `<|endoftext|>` & c. são texto comum
        "encode" | "encode_ordinary" => {
            let text = arg_str(args, 0, method)?;
            let ids = if method == "encode" { t.encode(&text) } else { t.encode_ordinary(&text) }
                .map_err(|e| format!("{}: {e}", Code::E0563.as_str()))?;
            Ok(Value::list(ids.into_iter().map(|n| Value::Int(n as i64)).collect()))
        }
        // .decode(ids) → string
        "decode" => {
            let ids = arg_ids(args, 0, "decode")?;
            let ids32: Vec<u32> = ids.iter().map(|&n| n as u32).collect();
            let s = t.decode(&ids32).map_err(|e| format!("{}: {e}", Code::E0563.as_str()))?;
            Ok(Value::Str(Rc::new(s)))
        }
        "vocab_size" => Ok(Value::Int(t.vocab_size() as i64)),
        other => Err(format!("{}: Bpe has no method `{other}` (try encode/encode_ordinary/decode/vocab_size)", Code::E0542.as_str())),
    }
}

use ayize_stdlib::gpt::train::Learner;

fn llama_new(args: &[Value]) -> Result<Value, String> {
    let dim = |i: usize, what: &str| -> Result<usize, String> {
        let n = as_int(args.get(i).ok_or_else(|| format!("{}: llama.new missing {what}", Code::E0533.as_str()))?, what)?;
        if n <= 0 {
            return Err(format!("{}: llama.new {what} must be > 0", Code::E0534.as_str()));
        }
        Ok(n as usize)
    };
    let (vocab, d, block, hidden, n_heads, n_kv_heads, n_layers) = (
        dim(0, "vocab")?, dim(1, "d")?, dim(2, "block_size")?, dim(3, "hidden")?,
        dim(4, "n_heads")?, dim(5, "n_kv_heads")?, dim(6, "n_layers")?,
    );
    if !d.is_multiple_of(n_heads) {
        return Err(format!("{}: llama.new d ({d}) must be divisible by n_heads ({n_heads})", Code::E0562.as_str()));
    }
    if !n_heads.is_multiple_of(n_kv_heads) {
        return Err(format!("{}: llama.new n_heads ({n_heads}) must be a multiple of n_kv_heads ({n_kv_heads})", Code::E0562.as_str()));
    }
    let seed = as_int(args.get(7).ok_or_else(|| crate::codes::err(Code::E0533, "llama.new expects a seed"))?, "seed")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(obj("Llama", ayize_stdlib::gpt::Llama::new(vocab, d, block, hidden, n_heads, n_kv_heads, n_layers, &mut rng)))
}

fn llama_method(m: &ayize_stdlib::gpt::Llama, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .train(data: ..., ...) → TrainResult, como o bloco `train m { ... }`
        "train" if crate::train::is_named(args) => crate::train::train(Learner::Llama(m), args, "llama.train"),
        // .train(ids, steps, lr) → {first, last}
        "train" => {
            let ids = arg_ids(args, 0, "train")?;
            check_corpus(&ids, m.vocab, "llama.train")?;
            let steps = train_steps(args, 1, "llama.train")?;
            let lr = train_lr(as_float(args, 2, "train")?, "llama.train")?;
            // Treino: sempre fora do token do escalonador (puro Rust, sem callbacks).
            let (first, last) = crate::conc::blocking(|| ayize_stdlib::gpt::train_next_token_llama(m, &ids, steps, lr));
            Ok(Value::Map(Rc::new(std::cell::RefCell::new(vec![
                ("first".to_string(), Value::Float(first)),
                ("last".to_string(), Value::Float(last)),
            ].into()))))
        }
        // .generate(prompt_ids, n_new, temperature, seed) → ids (prompt + gerados)
        "generate" => {
            let prompt = arg_ids(args, 0, "generate")?;
            if prompt.is_empty() {
                return Ok(err("generate: prompt must have at least one token id"));
            }
            check_vocab(&prompt, m.vocab, "generate")?;
            let n_new = req_count(args, 1, "n_new")?;
            let temp = as_float(args, 2, "generate")?;
            let seed = as_int(args.get(3).ok_or_else(|| crate::codes::err(Code::E0533, "generate expects a seed"))?, "seed")? as u64;
            let mut rng = ayize_stdlib::random::Rng::new(seed);
            let out = m.generate(&prompt, n_new, temp, &mut rng);
            Ok(Value::list(out.into_iter().map(|n| Value::Int(n as i64)).collect()))
        }
        // .save(path) → grava os pesos em safetensors. Devolve nil.
        "save" => Ok(as_result((|| -> Result<Value, String> {
            let path = arg_str(args, 0, "save")?;
            let bytes = ayize_stdlib::checkpoint::save_state(&m.state());
            ayize_stdlib::io::atomic_write(std::path::Path::new(&path), &bytes) // atómico: um crash não deixa um checkpoint truncado
                .map_err(|e| format!("{}: could not write '{path}': {e}", Code::E0536.as_str()))?;
            Ok(Value::Nil)
        })())),
        // .load(path) → carrega pesos safetensors PARA ESTE modelo (valida shapes).
        "load" => Ok(as_result((|| -> Result<Value, String> {
            let path = arg_str(args, 0, "load")?;
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
            let map = ayize_stdlib::checkpoint::load_state(&bytes).map_err(ckpt_err)?;
            for (name, expected) in m.state() {
                match map.get(&name) {
                    Some(loaded) if loaded.shape != expected.shape => {
                        return Err(format!("{}: shape mismatch for `{name}`: file has {:?}, model expects {:?}", Code::E0562.as_str(), loaded.shape, expected.shape));
                    }
                    Some(_) => {}
                    None => return Err(format!("{}: weights file is missing tensor `{name}`", Code::E0562.as_str())),
                }
            }
            m.load_state(&map);
            Ok(Value::Nil)
        })())),
        // .load_hf(path) → carrega um checkpoint Llama do HuggingFace (safetensors):
        // mapeia nomes HF, transpõe as Linear e converte o RoPE (rotate_half→interleaved).
        "load_hf" => Ok(as_result((|| -> Result<Value, String> {
            let path = arg_str(args, 0, "load_hf")?;
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
            m.load_hf(&bytes).map_err(|e| format!("{}: {e}", Code::E0563.as_str()))?;
            Ok(Value::Nil)
        })())),
        "block_size" => Ok(Value::Int(m.block_size as i64)),
        "vocab" => Ok(Value::Int(m.vocab as i64)),
        other => Err(format!("{}: Llama has no method `{other}` (try train/generate/save/load/load_hf/block_size/vocab)", Code::E0542.as_str())),
    }
}

fn gpt_method(g: &ayize_stdlib::gpt::Gpt, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .lora(rank, [alpha=rank], [seed=0]) → ativa PEFT/LoRA: congela a base e passa
        // a treinar SÓ os adaptadores. Daqui em diante, `.train(...)` afina só os
        // adaptadores. Devolve `true` (LoRA ativo).
        "lora" => {
            // Aceita posicional `.lora(rank, [alpha], [seed])` E nomeado
            // `.lora(rank: 4, alpha: 8)` — a forma que a doc ensina. Um LoRA já activo com outra
            // configuração é E0534: trocar os adaptadores deitava fora o treino.
            let spec = lora_args(args, &["rank", "alpha", "seed"], "lora")?;
            g.apply_lora(&spec, "lora")?;
            Ok(Value::Bool(g.lora_active()))
        }
        // .train(...) — duas formas:
        //  (a) nomeada, `.train(data: ids, epochs: n, ...)` → TrainResult, como `train g { ... }`
        //  (b) posicional, `.train(ids, steps, lr)` → {first, last} (compat. v0.1)
        // `.finetune(data: ..., ...)` é o mesmo treino que (a).
        "train" if crate::train::is_named(args) => crate::train::train(Learner::Gpt(g), args, "gpt.train"),
        "finetune" => crate::train::train(Learner::Gpt(g), args, "gpt.finetune"),
        "train" => {
            let ids = arg_ids(args, 0, "train")?;
            check_corpus(&ids, g.vocab, "gpt.train")?;
            let steps = train_steps(args, 1, "gpt.train")?;
            let lr = train_lr(as_float(args, 2, "train")?, "gpt.train")?;
            let (first, last) = crate::conc::blocking(|| ayize_stdlib::gpt::train_next_token(g, &ids, steps, lr));
            Ok(loss_map(first, last))
        }
        // .features(ids) → vetor de embedding (média das features do modelo) — List[Float]
        "features" => {
            let ids = arg_ids(args, 0, "features")?;
            if ids.is_empty() {
                return Err(crate::codes::err(Code::E0533, "features expects a non-empty list of ids"));
            }
            check_vocab(&ids, g.vocab, "features")?;
            let feats = g.features(&ids);
            Ok(Value::list(
                feats.into_iter().map(Value::Float).collect(),
            ))
        }
        // .train_distributed(batch, steps, lr, transport) → treino DATA-PARALLEL sobre o Transport
        // (AEP-21): cada rank treina o seu sub-lote e all-reduce(média) dos gradientes por passo.
        "train_distributed" => {
            let batch = arg_id_batch(args, 0, "train_distributed")?;
            let steps = req_count(args, 1, "steps")?;
            let lr = as_float(args, 2, "train_distributed")?;
            // o 4º arg é um transporte distribuído de QUALQUER backend (dist.tcp / dist.mpi).
            let (first, last) = match args.get(3) {
                Some(Value::Object { type_name, data }) if type_name.as_str() == "TcpTransport" => {
                    let cell = data
                        .downcast_ref::<std::cell::RefCell<ayize_stdlib::transport::TcpTransport>>()
                        .ok_or_else(|| format!("{}: bad TcpTransport", Code::E0531.as_str()))?;
                    // Fora do token: o treino e a rede (all-reduce) não seguram o escalonador.
                    crate::conc::blocking(|| {
                        ayize_stdlib::gpt::train_batch_distributed(g, &batch, steps, lr, &mut *cell.borrow_mut())
                    })?
                }
                #[cfg(feature = "mpi")]
                Some(Value::Object { type_name, data }) if type_name.as_str() == "MpiTransport" => {
                    let cell = data
                        .downcast_ref::<std::cell::RefCell<ayize_stdlib::mpi_transport::MpiTransport>>()
                        .ok_or_else(|| format!("{}: bad MpiTransport", Code::E0531.as_str()))?;
                    // Fora do token: o treino e a rede (all-reduce) não seguram o escalonador.
                    crate::conc::blocking(|| {
                        ayize_stdlib::gpt::train_batch_distributed(g, &batch, steps, lr, &mut *cell.borrow_mut())
                    })?
                }
                _ => {
                    return Err(format!(
                        "{}: train_distributed: 4th arg must be a transport (dist.tcp / dist.mpi)",
                        Code::E0533.as_str()
                    ))
                }
            };
            let map = vec![
                ("first".to_string(), Value::Float(first)),
                ("last".to_string(), Value::Float(last)),
            ];
            Ok(Value::Map(Rc::new(std::cell::RefCell::new(map.into()))))
        }
        // .generate(...) — duas formas:
        //  (a) posicional `.generate(prompt_ids, n_new, temperature, seed)` → ids (List[int])
        //  (b) nomeada    `.generate(prompt: ids, max_tokens: n, temperature: t, seed: s)`
        //                  → GenerationResult tipado (.tokens, .length)
        "generate" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["prompt", "max_tokens", "temperature", "seed"], "gpt.generate")?;
            let named = !kw.is_empty();
            if named {
                let prompt = match kw.get("prompt").or_else(|| pos.first()) {
                    Some(v) => ids_of(v, "generate prompt")?,
                    None => return Err(crate::codes::err(Code::E0533, "gpt.generate: missing `prompt`")),
                };
                if prompt.is_empty() {
                    return Err(crate::codes::err(Code::E0534, "generate: prompt must have at least one token id"));
                }
                check_vocab(&prompt, g.vocab, "generate")?;
                let n_new = kw_int(&kw, "max_tokens", pos, 1, "gpt.generate")?;
                let temp = kw_float(&kw, "temperature", pos, 2, Some(1.0), "gpt.generate")?;
                let seed = kw_float(&kw, "seed", pos, 3, Some(0.0), "gpt.generate")? as u64;
                let mut rng = ayize_stdlib::random::Rng::new(seed);
                let out = g.generate(&prompt, n_new, temp, &mut rng);
                let len = out.len();
                let tokens = Value::list(
                    out.into_iter().map(|n| Value::Int(n as i64)).collect(),
                );
                Ok(make_struct("GenerationResult", vec![
                    ("tokens", tokens),
                    ("length", Value::Int(len as i64)),
                ]))
            } else {
                let prompt = arg_ids(pos, 0, "generate")?;
                if prompt.is_empty() {
                    return Ok(err("generate: prompt must have at least one token id"));
                }
                check_vocab(&prompt, g.vocab, "generate")?;
                let n_new = req_count(pos, 1, "n_new")?;
                let temp = as_float(pos, 2, "generate")?;
                let seed = as_int(pos.get(3).ok_or_else(|| crate::codes::err(Code::E0533, "generate expects a seed"))?, "seed")? as u64;
                let mut rng = ayize_stdlib::random::Rng::new(seed);
                let out = g.generate(&prompt, n_new, temp, &mut rng);
                Ok(Value::list(out.into_iter().map(|n| Value::Int(n as i64)).collect()))
            }
        }
        // .save(path) → grava os pesos no formato safetensors (HF). Devolve nil.
        "save" => Ok(as_result((|| -> Result<Value, String> {
            save_gpt(g, &arg_str(args, 0, "save")?)
        })())),
        // .load(path) → carrega pesos safetensors PARA ESTE modelo ([`load_gpt`]).
        "load" => Ok(as_result((|| -> Result<Value, String> {
            load_gpt(g, &arg_str(args, 0, "load")?)
        })())),
        // .finetune_instructions([(prompt_ids, response_ids), ...], steps, lr) → {first, last}
        // Instruction-tuning (passo 9): treina só os tokens da resposta (loss mascarada).
        "finetune_instructions" => {
            let examples = instruction_examples(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "finetune_instructions expects examples"))?)?;
            let steps = train_steps(args, 1, "finetune_instructions")?;
            let lr = train_lr(as_float(args, 2, "finetune_instructions")?, "finetune_instructions")?;
            let (first, last) = ayize_stdlib::gpt::finetune_instruction(g, &examples, steps, lr)?;
            Ok(loss_map(first, last))
        }
        // .generate_text(text, max_tokens, [temperature], [seed]) → string (text-in/text-out)
        // Constrói um tokenizer char-level a partir do próprio prompt (best-effort, sem
        // tokenizer persistido no modelo) e gera a continuação.
        "generate_text" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["prompt", "max_tokens", "temperature", "seed"], "gpt.generate_text")?;
            let text = match kw.get("prompt").or_else(|| pos.first()) {
                Some(Value::Str(s)) => s.as_str().to_string(),
                _ => return Err(crate::codes::err(Code::E0533, "generate_text expects a prompt string")),
            };
            let n_new = kw_int(&kw, "max_tokens", pos, 1, "gpt.generate_text")?;
            let temp = kw_float(&kw, "temperature", pos, 2, Some(1.0), "gpt.generate_text")?;
            let seed = kw_float(&kw, "seed", pos, 3, Some(0.0), "gpt.generate_text")? as u64;
            let tok = ayize_stdlib::tokenizer::CharTokenizer::from_text(&text);
            let ids: Vec<usize> = tok.encode(&text).into_iter().filter(|&i| i < g.vocab).collect();
            if ids.is_empty() {
                return Err(crate::codes::err(Code::E0534, "generate_text: prompt produced no in-vocab tokens"));
            }
            let mut rng = ayize_stdlib::random::Rng::new(seed);
            let out = g.generate(&ids, n_new, temp, &mut rng);
            let new_ids = &out[ids.len().min(out.len())..];
            Ok(Value::Str(Rc::new(tok.decode(new_ids))))
        }
        // .chat([system], [max_reply]) → ChatSession (sessão conversacional com contexto)
        "chat" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["system", "max_reply"], "gpt.chat")?;
            let system = match kw.get("system").or_else(|| pos.first()) {
                Some(Value::Str(s)) => s.as_str().to_string(),
                None => String::new(),
                _ => return Err(crate::codes::err(Code::E0531, "chat: `system` must be a string")),
            };
            let max_reply = match kw.get("max_reply").or_else(|| pos.get(1)) {
                Some(_) => kw_int(&kw, "max_reply", pos, 1, "gpt.chat")?,
                None => 64,
            };
            let copy = copy_gpt(g)?;
            let tok = ayize_stdlib::tokenizer::CharTokenizer::from_text(&system);
            let session = ayize_stdlib::gpt::ChatSession::new(Rc::new(copy), tok, system, max_reply);
            Ok(obj("ChatSession", session))
        }
        // .classifier([num_classes]) → Classifier a partir deste backbone (named ou posicional)
        "classifier" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["num_classes"], "gpt.classifier")?;
            let nc = kw_int(&kw, "num_classes", pos, 0, "gpt.classifier")?;
            let mut rng = ayize_stdlib::random::Rng::new(0);
            Ok(obj("Classifier", ayize_stdlib::gpt::Classifier::from_gpt(g, nc, &mut rng)?))
        }
        // .generator() / .embedder() → novo Gpt com os mesmos pesos (cabeça de tarefa distinta).
        "generator" | "embedder" => Ok(obj("Gpt", copy_gpt(g)?)),
        // Acessores de arquitetura → Int
        "vocab" => Ok(Value::Int(g.vocab as i64)),
        "heads" => Ok(Value::Int(g.heads as i64)),
        "embedding_dim" | "d" => Ok(Value::Int(g.d as i64)),
        "hidden" => Ok(Value::Int(g.hidden() as i64)),
        "block_size" | "seq_len" => Ok(Value::Int(g.block_size as i64)),
        "n_layers" | "layers" => Ok(Value::Int(g.n_layers as i64)),
        _ => Err(format!("Gpt has no method `{method}`")),
    }
}

/// Cria um novo `Gpt` com a MESMA arquitetura e pesos de `g` (deep-copy via state()).
fn copy_gpt(g: &ayize_stdlib::gpt::Gpt) -> Result<ayize_stdlib::gpt::Gpt, String> {
    let mut rng = ayize_stdlib::random::Rng::new(0);
    let copy = if g.is_tied() {
        ayize_stdlib::gpt::Gpt::new_tied(g.vocab, g.d, g.block_size, g.hidden(), g.heads, g.n_layers, &mut rng)
    } else {
        ayize_stdlib::gpt::Gpt::new(g.vocab, g.d, g.block_size, g.hidden(), g.heads, g.n_layers, &mut rng)
    };
    // Com LoRA ativo, a cópia leva os adaptadores — `.generator()`/`.chat()` de um
    // modelo finetunado devolviam a base pré-finetune em silêncio.
    copy.copy_weights(g).map_err(|e| format!("{}: copy_gpt: {e}", Code::E0562.as_str()))?;
    Ok(copy)
}

/// `{first, last}` — a loss inicial e final de um treino (formato comum).
fn loss_map(first: f64, last: f64) -> Value {
    Value::Map(Rc::new(std::cell::RefCell::new(vec![
        ("first".to_string(), Value::Float(first)),
        ("last".to_string(), Value::Float(last)),
    ].into())))
}

/// Extrai uma lista de ids (`[Int, ...]`) de um único `Value`.
fn ids_of(v: &Value, what: &str) -> Result<Vec<usize>, String> {
    match v {
        Value::List(xs) => {
            let mut out = Vec::new();
            for it in xs.borrow().iter() {
                let n = as_int(it, what)?;
                if n < 0 {
                    return Err(format!("{}: {what} ids must be >= 0", Code::E0534.as_str()));
                }
                out.push(n as usize);
            }
            Ok(out)
        }
        _ => Err(format!("{}: {what} expects a list of ids", Code::E0533.as_str())),
    }
}

/// Exemplos de classificação: `(ids, rótulo)`.
type LabeledExamples = Vec<(Vec<usize>, usize)>;
/// Exemplos de instrução: `(prompt_ids, response_ids)`.
type InstructionPairs = Vec<(Vec<usize>, Vec<usize>)>;

/// Lê uma lista de exemplos `[(ids, label), ...]` para a classificação.
fn classifier_examples(v: &Value) -> Result<LabeledExamples, String> {
    let outer = match v {
        Value::List(xs) => xs,
        _ => return Err(crate::codes::err(Code::E0533, "finetune expects a list of (ids, label) tuples")),
    };
    let mut out = Vec::new();
    for item in outer.borrow().iter() {
        let pair = match item {
            Value::Tuple(t) if t.len() == 2 => t,
            _ => return Err(crate::codes::err(Code::E0531, "each classification example must be a (ids, label) tuple")),
        };
        let ids = ids_of(&pair[0], "example")?;
        if ids.is_empty() {
            return Err(crate::codes::err(Code::E0534, "example ids must not be empty"));
        }
        let label = as_int(&pair[1], "label")?;
        if label < 0 {
            return Err(crate::codes::err(Code::E0534, "label must be >= 0"));
        }
        out.push((ids, label as usize));
    }
    if out.is_empty() {
        return Err(crate::codes::err(Code::E0534, "classification set must not be empty"));
    }
    Ok(out)
}

/// Lê uma lista de exemplos `[(prompt_ids, response_ids), ...]` para instrução.
fn instruction_examples(v: &Value) -> Result<InstructionPairs, String> {
    let outer = match v {
        Value::List(xs) => xs,
        _ => return Err(crate::codes::err(Code::E0533, "finetune_instructions expects a list of (prompt, response) tuples")),
    };
    let mut out = Vec::new();
    for item in outer.borrow().iter() {
        let pair = match item {
            Value::Tuple(t) if t.len() == 2 => t,
            _ => return Err(crate::codes::err(Code::E0531, "each instruction example must be a (prompt, response) tuple")),
        };
        let prompt = ids_of(&pair[0], "prompt")?;
        let response = ids_of(&pair[1], "response")?;
        if prompt.is_empty() || response.is_empty() {
            return Err(crate::codes::err(Code::E0534, "prompt and response must not be empty"));
        }
        out.push((prompt, response));
    }
    if out.is_empty() {
        return Err(crate::codes::err(Code::E0534, "instruction set must not be empty"));
    }
    Ok(out)
}

/// `gpt.classifier(vocab, d, block_size, hidden, heads, num_classes, seed)` — um
/// classificador (modelo-base + cabeça linear) para finetuning supervisionado.
fn gpt_classifier_new(args: &[Value]) -> Result<Value, String> {
    let dim = |i: usize, what: &str| -> Result<usize, String> {
        let n = as_int(args.get(i).ok_or_else(|| format!("{}: gpt.classifier missing {what}", Code::E0533.as_str()))?, what)?;
        if n <= 0 {
            return Err(format!("{}: gpt.classifier {what} must be > 0", Code::E0534.as_str()));
        }
        Ok(n as usize)
    };
    let (vocab, d, block, hidden, heads, nc) = (
        dim(0, "vocab")?,
        dim(1, "d")?,
        dim(2, "block_size")?,
        dim(3, "hidden")?,
        dim(4, "heads")?,
        dim(5, "num_classes")?,
    );
    check_heads(d, heads, "gpt.classifier", "d")?;
    let seed = as_int(args.get(6).ok_or_else(|| crate::codes::err(Code::E0533, "gpt.classifier expects a seed"))?, "seed")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(obj("Classifier", ayize_stdlib::gpt::Classifier::new(vocab, d, block, hidden, heads, nc, &mut rng)))
}

fn classifier_method(clf: &ayize_stdlib::gpt::Classifier, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .finetune([(ids, label), ...], steps, lr) → {first, last, accuracy} (API posicional)
        "finetune" if !crate::train::is_named(args) => {
            let examples = classifier_examples(args.first().ok_or_else(|| crate::codes::err(Code::E0533, "finetune expects examples"))?)?;
            let steps = train_steps(args, 1, "classifier.finetune")?;
            let lr = train_lr(as_float(args, 2, "finetune")?, "classifier.finetune")?;
            let (first, last, acc) = ayize_stdlib::gpt::finetune_classifier(clf, &examples, steps, lr)?;
            Ok(Value::Map(Rc::new(std::cell::RefCell::new(vec![
                ("first".to_string(), Value::Float(first)),
                ("last".to_string(), Value::Float(last)),
                ("accuracy".to_string(), Value::Float(acc)),
            ].into()))))
        }
        // .train(data: ds|list, epochs: n, ...) → TrainResult, como `train clf { ... }`.
        // `.finetune(data: ..., ...)` é o mesmo treino.
        "train" => crate::train::train(Learner::Classifier(clf), args, "classifier.train"),
        "finetune" => crate::train::train(Learner::Classifier(clf), args, "classifier.finetune"),
        // .predict(ids) → classe prevista (Int)
        "predict" => {
            let ids = arg_ids(args, 0, "predict")?;
            if ids.is_empty() {
                return Err(crate::codes::err(Code::E0533, "predict expects a non-empty list of ids"));
            }
            check_vocab(&ids, clf.vocab(), "predict")?;
            Ok(Value::Int(clf.predict(&ids) as i64))
        }
        _ => Err(format!("Classifier has no method `{method}`")),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// v0.2/v0.3 — AI-native: gpt.model/load/lora/prompt, Dataset, RAG, Agent, metrics,
// checkpoint. Camada semântica em cima das primitivas testadas.
// ─────────────────────────────────────────────────────────────────────────────

/// `gpt.model(vocab_size:, seq_len:, embedding_dim:, hidden_dim:, heads:, layers:)`
/// — construtor com args nomeados (legível como SQL). Defaults sensatos para os
/// campos omitidos; `seed` opcional (default 0, determinístico).
fn gpt_model_new(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["vocab_size", "seq_len", "embedding_dim", "hidden_dim", "heads", "layers", "seed"], "gpt.model")?;
    let vocab = kw_int(&kw, "vocab_size", pos, 0, "gpt.model")?;
    let block = kw_int(&kw, "seq_len", pos, 1, "gpt.model")?;
    let d = kw_int(&kw, "embedding_dim", pos, 2, "gpt.model")?;
    let hidden = kw_int(&kw, "hidden_dim", pos, 3, "gpt.model")?;
    let heads = kw_int(&kw, "heads", pos, 4, "gpt.model")?;
    let layers = kw_int(&kw, "layers", pos, 5, "gpt.model")?;
    check_heads(d, heads, "gpt.model", "embedding_dim")?;
    let seed = kw_float(&kw, "seed", pos, 6, Some(0.0), "gpt.model")? as u64;
    let mut rng = ayize_stdlib::random::Rng::new(seed);
    Ok(obj("Gpt", ayize_stdlib::gpt::Gpt::new(vocab, d, block, hidden, heads, layers, &mut rng)))
}

/// `gpt.load(path, vocab_size:, seq_len:, embedding_dim:, hidden_dim:, heads:, layers:)`
/// — cria um modelo com a arquitetura dada e carrega os pesos safetensors de `path`.
fn gpt_load_file(args: &[Value]) -> Result<Value, String> {
  Ok(as_result((|| -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["path", "vocab_size", "seq_len", "embedding_dim", "hidden_dim", "heads", "layers"], "gpt.load")?;
    let path = match kw.get("path").or_else(|| pos.first()) {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => return Err(crate::codes::err(Code::E0533, "gpt.load expects a path string")),
    };
    let vocab = kw_int(&kw, "vocab_size", pos, 1, "gpt.load")?;
    let block = kw_int(&kw, "seq_len", pos, 2, "gpt.load")?;
    let d = kw_int(&kw, "embedding_dim", pos, 3, "gpt.load")?;
    let hidden = kw_int(&kw, "hidden_dim", pos, 4, "gpt.load")?;
    let heads = kw_int(&kw, "heads", pos, 5, "gpt.load")?;
    let layers = kw_int(&kw, "layers", pos, 6, "gpt.load")?;
    check_heads(d, heads, "gpt.load", "embedding_dim")?;
    let mut rng = ayize_stdlib::random::Rng::new(0);
    let model = ayize_stdlib::gpt::Gpt::new(vocab, d, block, hidden, heads, layers, &mut rng);
    load_gpt(&model, &path)?;
    Ok(obj("Gpt", model))
  })()))
}

/// Lê uma configuração de LoRA, posicional pela ordem de `order` ou com nomes.
fn lora_args(args: &[Value], order: &[&str], ctx: &str) -> Result<ayize_stdlib::gpt::LoraSpec, String> {
    let (pos, mut kw) = extract_kwargs(args);
    kw_check(&kw, order, ctx)?;
    if pos.len() > order.len() {
        return Err(crate::codes::err(Code::E0533, format!("{ctx}: takes at most {} arguments ({})", order.len(), order.join(", "))));
    }
    for (key, v) in order.iter().zip(pos) {
        if kw.insert(key.to_string(), v.clone()).is_some() {
            return Err(crate::codes::err(Code::E0581, format!("{ctx}: `{key}` is given twice: keep only one")));
        }
    }
    crate::train::lora_spec(&kw, ctx)
}

/// `gpt.lora(rank:, alpha:, dropout:, seed:)` → struct LoRAConfig, para o `method:` do `train`.
/// `seed` semeia a inicialização dos adaptadores.
fn gpt_lora_config(args: &[Value]) -> Result<Value, String> {
    let spec = lora_args(args, &["rank", "alpha", "dropout", "seed"], "gpt.lora")?;
    Ok(make_struct("LoRAConfig", vec![
        ("rank", Value::Int(spec.rank as i64)),
        ("alpha", Value::Float(spec.alpha)),
        ("dropout", Value::Float(spec.dropout)),
        ("seed", Value::Int(spec.seed as i64)),
    ]))
}

/// `gpt.full()` → struct FullConfig: o `method:` que treina todos os pesos.
fn gpt_full_config(args: &[Value]) -> Result<Value, String> {
    if !args.is_empty() {
        return Err(crate::codes::err(Code::E0533, "gpt.full takes no arguments"));
    }
    Ok(make_struct("FullConfig", vec![]))
}

// ── Prompt templates ─────────────────────────────────────────────────────────

/// Um template de prompt com placeholders `{{var}}`.
struct AyizePrompt {
    template: String,
}

/// `gpt.prompt("template {{var}}")` → Prompt (preenchível com `.fill(var: "val")`).
fn gpt_prompt_new(args: &[Value]) -> Result<Value, String> {
    let template = match args.first() {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => return Err(crate::codes::err(Code::E0533, "gpt.prompt expects a template string")),
    };
    Ok(obj("Prompt", AyizePrompt { template }))
}

/// Troca cada `{{nome}}` pelo valor de `nome`, numa só passagem: o texto que entra não volta a ser
/// lido. Trocar uma variável de cada vez, pela ordem de um `HashMap`, dava resultados diferentes de
/// corrida para corrida quando um valor continha `{{outra}}`. Um nome sem valor fica como está.
fn fill_template(template: &str, vars: &std::collections::HashMap<String, Value>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let var = rest[2..].find("}}").and_then(|end| Some((vars.get(&rest[2..2 + end])?, 2 + end + 2)));
        match var {
            Some((v, len)) => {
                out.push_str(&crate::value::display(v));
                rest = &rest[len..];
            }
            // Só uma chaveta: em `{{{a}}` a variável começa na segunda.
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn prompt_method(p: &AyizePrompt, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .fill(var: "val", ...) → string com os placeholders {{var}} substituídos.
        "fill" => {
            let (pos, kw) = extract_kwargs(args);
            if !pos.is_empty() {
                return Err(crate::codes::err(Code::E0581, "Prompt.fill takes the variables by name, e.g. fill(name: value)"));
            }
            Ok(Value::Str(Rc::new(fill_template(&p.template, &kw))))
        }
        "template" => Ok(Value::Str(Rc::new(p.template.clone()))),
        other => Err(format!("{}: Prompt has no method `{other}` (try fill/template)", Code::E0542.as_str())),
    }
}

// ── Dataset ──────────────────────────────────────────────────────────────────

/// Um dataset AI-native: uma lista de itens (cada item um `Value`, tipicamente um
/// struct/map com `input`/`label`). Mutações devolvem novos Datasets (imutável).
struct AyizeDataset {
    items: std::cell::RefCell<Vec<Value>>,
}

/// Invoca um `Value` chamável (closure `.az` ou callback nativo) com `args`, mapeando
/// o erro do avaliador para `String` (a convenção das funções nativas de módulo).
fn call_value(f: &Value, args: &[Value]) -> Result<Value, String> {
    crate::eval::call(f.clone(), args.to_vec()).map_err(|c| c.into_message())
}

/// Constrói um `Value::Object("Dataset")` a partir de uma lista de itens.
fn dataset_from_values(items: Vec<Value>) -> Value {
    obj("Dataset", AyizeDataset { items: std::cell::RefCell::new(items) })
}

/// Os itens de um Dataset ou de uma lista; `None` para qualquer outro valor.
pub(crate) fn dataset_items(v: &Value) -> Option<Vec<Value>> {
    extract_dataset_items(v).ok()
}

/// Extrai os itens de um Dataset OU de uma List (para interop transparente).
fn extract_dataset_items(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Object { type_name, data } if type_name.as_str() == "Dataset" => {
            let d = data.downcast_ref::<AyizeDataset>()
                .ok_or_else(|| crate::codes::err(Code::E0531, "bad Dataset"))?;
            Ok(d.items.borrow().clone())
        }
        Value::List(xs) => Ok(xs.borrow().to_vec()),
        _ => Err(crate::codes::err(Code::E0531, "expected a Dataset or a list")),
    }
}

/// Um item de um Dataset como linha de um Frame: os pares de um mapa, os campos de um struct (por
/// ordem alfabética, porque o struct não guarda a ordem deles), ou um escalar na coluna `value`. Uma
/// lista ou outro objecto não cabe numa célula: é E0531, e não o texto de debug do valor.
fn dataset_row(item: &Value, i: usize) -> Result<Vec<(String, Cell)>, String> {
    let cell = |k: &str, v: &Value| -> Result<(String, Cell), String> {
        Ok((k.to_string(), value_to_cell_strict(v, &format!("to_frame: item {i}, column `{k}`"))?))
    };
    match item {
        Value::Map(m) => m.borrow().iter().map(|(k, v)| cell(k, v)).collect(),
        Value::Struct { fields, .. } => {
            let fields = fields.borrow();
            let mut names: Vec<&String> = fields.keys().collect();
            names.sort();
            names.into_iter().map(|k| cell(k, &fields[k])).collect()
        }
        v => Ok(vec![cell("value", v)?]),
    }
}

fn dataset_method(d: &AyizeDataset, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "len" | "items" | "first" | "to_frame" => at_most(args, 0, &format!("Dataset.{method}"))?,
        "take" | "map" | "filter" | "batch" => at_most(args, 1, &format!("Dataset.{method}"))?,
        _ => {} // `shuffle` e `split` também aceitam nomes, e verificam-se adiante
    }
    let items = d.items.borrow();
    match method {
        "len" => Ok(Value::Int(items.len() as i64)),
        "items" => Ok(Value::list(items.clone())),
        "first" => Ok(items.first().cloned().unwrap_or(Value::Nil)),
        // .take(n) → novo Dataset com os primeiros n itens.
        "take" => {
            let n = req_count(args, 0, "take")?;
            Ok(dataset_from_values(items.iter().take(n).cloned().collect()))
        }
        // .map(f) → novo Dataset com f aplicado a cada item.
        "map" => {
            let f = args.first().ok_or_else(|| crate::codes::err(Code::E0533, "map expects a function"))?;
            let mut out = Vec::with_capacity(items.len());
            for it in items.iter() {
                out.push(call_value(f, std::slice::from_ref(it))?);
            }
            Ok(dataset_from_values(out))
        }
        // .filter(pred) → novo Dataset com os itens onde pred(item) é true.
        "filter" => {
            let f = args.first().ok_or_else(|| crate::codes::err(Code::E0533, "filter expects a function"))?;
            let mut out = Vec::new();
            for it in items.iter() {
                if matches!(call_value(f, std::slice::from_ref(it))?, Value::Bool(true)) {
                    out.push(it.clone());
                }
            }
            Ok(dataset_from_values(out))
        }
        // .shuffle([seed]) → novo Dataset baralhado deterministicamente.
        "shuffle" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["seed"], "Dataset.shuffle")?;
            at_most(pos, 1, "Dataset.shuffle")?;
            let seed = opt_seed(kw.get("seed").or_else(|| pos.first()), "Dataset.shuffle")?.unwrap_or(0);
            let mut rng = ayize_stdlib::random::Rng::new(seed);
            let mut v = items.clone();
            // Fisher-Yates com o Rng da stdlib.
            for i in (1..v.len()).rev() {
                let j = (rng.next_u64() % (i as u64 + 1)) as usize;
                v.swap(i, j);
            }
            Ok(dataset_from_values(v))
        }
        // .split(frac) → (train_ds, test_ds) — tuplo de dois Datasets.
        // .split(frac, shuffle?: bool, seed?: int) → (train_ds, valid_ds)
        // shuffle=true por defeito: evita o erro ML mais comum (split enviesado por ordem).
        "split" => {
            let (pos, kw) = extract_kwargs(args);
            kw_check(&kw, &["frac", "shuffle", "seed"], "dataset.split")?;
            let frac = kw_float(&kw, "frac", pos, 0, None, "split")?;
            if !(0.0..=1.0).contains(&frac) {
                return Err(crate::codes::err(Code::E0534, "split fraction must be in [0, 1]"));
            }
            at_most(pos, 3, "Dataset.split")?;
            let do_shuffle = match kw.get("shuffle").or_else(|| pos.get(1)) {
                None => true, // por omissão baralha: evita divisões enviesadas
                Some(Value::Bool(b)) => *b,
                Some(v) => return Err(crate::codes::err(Code::E0531, format!(
                    "Dataset.split: `shuffle` must be a bool, got {}",
                    crate::value::type_name(v)
                ))),
            };
            let seed = opt_seed(kw.get("seed").or_else(|| pos.get(2)), "Dataset.split")?.unwrap_or(42);
            let mut work = items.clone();
            if do_shuffle {
                let mut rng = ayize_stdlib::random::Rng::new(seed);
                for i in (1..work.len()).rev() {
                    let j = (rng.next_u64() as usize) % (i + 1);
                    work.swap(i, j);
                }
            }
            let cut = ((work.len() as f64) * frac).round() as usize;
            let cut = cut.min(work.len());
            let train: Vec<Value> = work[..cut].to_vec();
            let valid: Vec<Value> = work[cut..].to_vec();
            Ok(Value::Tuple(Rc::new(vec![dataset_from_values(train), dataset_from_values(valid)])))
        }
        // .to_frame() → um Frame com uma linha por item ([`dataset_row`]) e a união das colunas.
        "to_frame" => {
            let rows = items.iter().enumerate().map(|(i, it)| dataset_row(it, i)).collect::<Result<Vec<_>, String>>()?;
            Ok(obj("Frame", Frame::from_rows(rows)))
        }
        // .batch(n) → Dataset de Datasets (lotes de tamanho n).
        "batch" => {
            let n = req_count(args, 0, "batch")?;
            if n == 0 {
                return Err(crate::codes::err(Code::E0534, "batch size must be > 0"));
            }
            let batches: Vec<Value> = items
                .chunks(n)
                .map(|c| dataset_from_values(c.to_vec()))
                .collect();
            Ok(dataset_from_values(batches))
        }
        other => Err(format!("{}: Dataset has no method `{other}` (try map/filter/shuffle/split/batch/take/len/items/first)", Code::E0542.as_str())),
    }
}


/// `data.loader(fonte, seq_len, batch_size:, stride:, shuffle:, seed:, drop_last:)` (AEP-0046 §1).
/// A fonte é uma `list<int>` (um corpus) ou os documentos, numa lista ou num `Iter` de `list<int>`.
fn data_loader(args: &[Value]) -> Result<Value, String> {
    use crate::value::type_name;
    const WHAT: &str = "data.loader";
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["seq_len", "batch_size", "stride", "shuffle", "seed", "drop_last"], WHAT)?;
    if pos.len() > 2 {
        return Err(crate::codes::err(
            Code::E0533,
            format!("{WHAT} takes the source and seq_len by position, and the rest by name, as in {WHAT}(ids, 64, batch_size: 8)"),
        ));
    }
    let source = pos.first().ok_or_else(|| {
        crate::codes::err(Code::E0533, format!("{WHAT} expects a source and a seq_len, as in {WHAT}(ids, seq_len: 64)"))
    })?;
    let int_of = |name: &str, v: &Value| match v {
        Value::Int(n) => Ok(*n),
        other => Err(crate::codes::err(Code::E0531, format!("{WHAT}: `{name}` is an int, got {}", type_name(other)))),
    };
    let bool_of = |name: &str| match kw.get(name) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(crate::codes::err(Code::E0531, format!("{WHAT}: `{name}` is a bool, got {}", type_name(other)))),
    };
    let seq_len = match (pos.get(1), kw.get("seq_len")) {
        (Some(_), Some(_)) => return Err(crate::codes::err(Code::E0533, format!("{WHAT}: `seq_len` is given twice"))),
        (Some(v), None) | (None, Some(v)) => int_of("seq_len", v)?,
        (None, None) => {
            return Err(crate::codes::err(Code::E0533, format!("{WHAT} needs a seq_len, as in {WHAT}(ids, seq_len: 64)")))
        }
    };
    let batch_size = kw.get("batch_size").map(|v| int_of("batch_size", v)).transpose()?.unwrap_or(1);
    let stride = match kw.get("stride") {
        None | Some(Value::Nil) => None,
        Some(v) => Some(int_of("stride", v)?),
    };
    let seed = kw.get("seed").map(|v| int_of("seed", v)).transpose()?.unwrap_or(0);
    let ids = |v: &Value, at: &str| -> Result<Vec<i64>, String> {
        let Value::List(xs) = v else {
            return Err(crate::codes::err(Code::E0531, format!("{WHAT}: {at} is a list<int>, got {}", type_name(v))));
        };
        xs.borrow()
            .iter()
            .map(|x| match x {
                Value::Int(n) => Ok(*n),
                other => Err(crate::codes::err(
                    Code::E0531,
                    format!("{WHAT}: {at} holds token ids (int), got {}", type_name(other)),
                )),
            })
            .collect()
    };
    let docs: Vec<Vec<i64>> = match source {
        // Um corpus: uma lista de ids, ou de documentos (listas de ids).
        Value::List(xs) if xs.borrow().first().is_some_and(|x| matches!(x, Value::List(_))) => {
            let xs = xs.borrow().clone();
            xs.iter().enumerate().map(|(i, d)| ids(d, &format!("document {i}"))).collect::<Result<_, _>>()?
        }
        Value::List(_) => vec![ids(source, "the source")?],
        Value::Object { type_name: t, .. } if t.as_str() == "Iter" => {
            let mut docs = Vec::new();
            crate::fp::drain(source, WHAT, |d| {
                let at = format!("document {}", docs.len());
                docs.push(ids(&d, &at)?);
                Ok(())
            })?;
            docs
        }
        other => {
            return Err(crate::codes::err(
                Code::E0531,
                format!("{WHAT}: the source is a list<int>, or documents in a list or an Iter, got {}", type_name(other)),
            ))
        }
    };
    let l = ayize_stdlib::loader::Loader::new(
        docs,
        seq_len,
        batch_size,
        stride,
        bool_of("shuffle")?,
        seed,
        bool_of("drop_last")?,
    )?;
    Ok(obj("Loader", l))
}

/// Um lote: a lista dos pares `(x, y)`.
fn loader_batch(l: &ayize_stdlib::loader::Loader, order: &[usize], b: usize) -> Value {
    let ints = |xs: Vec<i64>| Value::list(xs.into_iter().map(Value::Int).collect::<Vec<_>>());
    let pairs: Vec<Value> =
        l.batch(order, b).into_iter().map(|(x, y)| Value::Tuple(Rc::new(vec![ints(x), ints(y)]))).collect();
    Value::list(pairs)
}

/// Os lotes de uma época, pela ordem dessa época.
pub(crate) fn loader_epoch_batches(l: &ayize_stdlib::loader::Loader, epoch: i64) -> Vec<Value> {
    let order = l.order(epoch);
    (0..l.len()).map(|b| loader_batch(l, &order, b)).collect()
}

/// `l.epoch(e)`, `l.len()`, `l.examples()`, e os campos de configuração.
fn loader_method(l: &Rc<ayize_stdlib::loader::Loader>, method: &str, args: &[Value]) -> Result<Value, String> {
    let none = |m: &str| {
        if args.is_empty() {
            Ok(())
        } else {
            Err(crate::codes::err(Code::E0533, format!("Loader.{m}() takes no arguments, got {}", args.len())))
        }
    };
    let int = |n: usize| Value::Int(i64::try_from(n).unwrap_or(i64::MAX));
    match method {
        "epoch" => {
            let e = match args {
                [Value::Int(e)] if *e >= 0 => *e,
                [Value::Int(e)] => {
                    return Err(crate::codes::err(Code::E0562, format!("Loader.epoch: the epoch is >= 0, got {e}")))
                }
                [other] => {
                    return Err(crate::codes::err(
                        Code::E0531,
                        format!("Loader.epoch: the epoch is an int, got {}", crate::value::type_name(other)),
                    ))
                }
                _ => {
                    return Err(crate::codes::err(
                        Code::E0533,
                        format!("Loader.epoch takes 1 argument (the epoch), got {}", args.len()),
                    ))
                }
            };
            // Os lotes copiam-se só quando o ciclo os pede.
            let l = l.clone();
            let order = l.order(e);
            let mut b = 0;
            Ok(crate::fp::iter_source(move || {
                if b >= l.len() {
                    return Ok(None);
                }
                b += 1;
                Ok(Some(loader_batch(&l, &order, b - 1)))
            }))
        }
        "len" => none("len").map(|_| int(l.len())),
        "examples" => none("examples").map(|_| int(l.examples())),
        "seq_len" => none("seq_len").map(|_| int(l.seq_len)),
        "batch_size" => none("batch_size").map(|_| int(l.batch_size)),
        other => Err(crate::codes::err(
            Code::E0542,
            format!("Loader has no method `{other}` (try epoch/len/examples/seq_len/batch_size)"),
        )),
    }
}

/// `data.example(input: [...], label: n)` → um exemplo (struct com `input`/`label`).
fn data_example(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["input", "label"], "data.example")?;
    let input = kw.get("input").or_else(|| pos.first()).cloned()
        .ok_or_else(|| crate::codes::err(Code::E0533, "data.example: missing `input`"))?;
    let label = kw.get("label").or_else(|| pos.get(1)).cloned()
        .unwrap_or(Value::Nil);
    Ok(make_struct("Example", vec![("input", input), ("label", label)]))
}

/// `data.dataset([...])` → Dataset a partir de uma lista de exemplos.
fn data_dataset(args: &[Value]) -> Result<Value, String> {
    let items = match args.first() {
        Some(v) => extract_dataset_items(v)?,
        None => Vec::new(),
    };
    Ok(dataset_from_values(items))
}

/// `data.json(path)` → valor JSON parseado do ficheiro.
fn data_json(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "data.json")?;
    let src = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
    json_parse(&[Value::Str(Rc::new(src))])
}

/// `data.csv(path)` → Frame (atalho para `data.read_csv`).
fn data_csv_shortcut(args: &[Value]) -> Result<Value, String> {
    data_read_csv(args)
}

/// `data.parquet(path)` → Frame (atalho para `data.read_parquet`).
fn data_parquet_shortcut(args: &[Value]) -> Result<Value, String> {
    data_read_parquet(args)
}

/// `data.stream(path)` / `data.from_jsonl(path)` → Dataset a partir de JSONL
/// (uma linha = um objeto JSON = um exemplo).
fn data_stream_jsonl(args: &[Value]) -> Result<Value, String> {
    let path = arg_str(args, 0, "data.stream")?;
    let src = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
    let mut items = Vec::new();
    for line in src.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        items.push(json_parse(&[Value::Str(Rc::new(line.to_string()))])?);
    }
    Ok(dataset_from_values(items))
}

// ── ChatSession ──────────────────────────────────────────────────────────────

fn chat_session_method(s: &ayize_stdlib::gpt::ChatSession, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .ask(text) → resposta do assistente (string), actualizando o contexto.
        "ask" => {
            let text = arg_str(args, 0, "ask")?;
            Ok(Value::Str(Rc::new(s.ask(&text)?)))
        }
        "system" => Ok(Value::Str(Rc::new(s.system.clone()))),
        other => Err(format!("{}: ChatSession has no method `{other}` (try ask/system)", Code::E0542.as_str())),
    }
}

// ── RAG: KnowledgeBase + RagChat ─────────────────────────────────────────────

/// Uma base de conhecimento: documentos + os seus embeddings (bag-of-chars simples,
/// sem dependência de modelo — determinístico e testável).
struct AyizeKnowledgeBase {
    docs: Vec<String>,
    embeddings: Vec<Vec<f64>>,
}

/// Embedding determinístico bag-of-bytes normalizado (256-dim). Sem modelo: serve de
/// representação estável para recuperação por similaridade de cosseno.
fn bow_embedding(text: &str) -> Vec<f64> {
    let mut v = vec![0.0f64; 256];
    for b in text.bytes() {
        v[b as usize] += 1.0;
    }
    let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm > 0.0 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// `rag.index([doc, ...])` → KnowledgeBase.
fn rag_index(args: &[Value]) -> Result<Value, String> {
    let docs = arg_str_list(args, 0, "rag.index")?;
    let embeddings = docs.iter().map(|d| bow_embedding(d)).collect();
    Ok(obj("KnowledgeBase", AyizeKnowledgeBase { docs, embeddings }))
}

fn kb_search(kb: &AyizeKnowledgeBase, query: &str, k: usize) -> Vec<String> {
    let q = bow_embedding(query);
    let mut scored: Vec<(f64, usize)> = kb
        .embeddings
        .iter()
        .enumerate()
        .map(|(i, e)| (cosine(&q, e), i))
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.iter().take(k).map(|&(_, i)| kb.docs[i].clone()).collect()
}

fn kb_method(kb: &AyizeKnowledgeBase, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .search(query, [k]) → List[string] dos k documentos mais semelhantes.
        "search" => {
            let query = arg_str(args, 0, "search")?;
            let k = match args.get(1) {
                Some(_) => req_count(args, 1, "k")?,
                None => 3,
            };
            let hits = kb_search(kb, &query, k);
            Ok(Value::list(
                hits.into_iter().map(|d| Value::Str(Rc::new(d))).collect(),
            ))
        }
        "len" => Ok(Value::Int(kb.docs.len() as i64)),
        other => Err(format!("{}: KnowledgeBase has no method `{other}` (try search/len)", Code::E0542.as_str())),
    }
}

/// `rag.search(kb, query, [k])` → List[string].
fn rag_search(args: &[Value]) -> Result<Value, String> {
    let kb = match args.first() {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "KnowledgeBase" => data
            .downcast_ref::<AyizeKnowledgeBase>()
            .ok_or_else(|| crate::codes::err(Code::E0531, "bad KnowledgeBase"))?,
        _ => return Err(crate::codes::err(Code::E0533, "rag.search expects a KnowledgeBase")),
    };
    let query = arg_str(args, 1, "rag.search")?;
    let k = match args.get(2) {
        Some(_) => req_count(args, 2, "k")?,
        None => 3,
    };
    let hits = kb_search(kb, &query, k);
    Ok(Value::list(
        hits.into_iter().map(|d| Value::Str(Rc::new(d))).collect(),
    ))
}

/// Um chat RAG: uma KnowledgeBase + um prompt de sistema.
struct AyizeRagChat {
    kb: AyizeKnowledgeBase,
    system: String,
}

/// `rag.chat(kb, [system])` → RagChat.
fn rag_chat_fn(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["system"], "rag.chat")?;
    let kb = match pos.first() {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "KnowledgeBase" => data
            .downcast_ref::<AyizeKnowledgeBase>()
            .ok_or_else(|| crate::codes::err(Code::E0531, "bad KnowledgeBase"))?,
        _ => return Err(crate::codes::err(Code::E0533, "rag.chat expects a KnowledgeBase")),
    };
    let system = match kw.get("system").or_else(|| pos.get(1)) {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => "You are a helpful assistant.".to_string(),
    };
    let copy = AyizeKnowledgeBase { docs: kb.docs.clone(), embeddings: kb.embeddings.clone() };
    Ok(obj("RagChat", AyizeRagChat { kb: copy, system }))
}

fn rag_chat_method(c: &AyizeRagChat, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .ask(query) → resposta extractiva: o contexto recuperado + a pergunta.
        // Sem chamada a um LLM externo: devolve os documentos de apoio (honesto:
        // a recuperação é real; a "geração" é a concatenação do contexto).
        "ask" => {
            let query = arg_str(args, 0, "ask")?;
            let hits = kb_search(&c.kb, &query, 3);
            let context = hits.join("\n");
            let answer = format!("{}\n\nContext:\n{}\n\nQuestion: {}", c.system, context, query);
            Ok(Value::Str(Rc::new(answer)))
        }
        other => Err(format!("{}: RagChat has no method `{other}` (try ask)", Code::E0542.as_str())),
    }
}

// ── Agents + Tools ───────────────────────────────────────────────────────────

/// Uma ferramenta de agente: nome, descrição e a função chamável.
struct AgentTool {
    name: String,
    description: String,
    func: Value,
}

/// Os objectos deste módulo que guardam `Value`s, para o colector de ciclos: uma ferramenta de
/// agente prende a closure do utilizador, tal como um `let f = fn…`. Nenhum muda depois de
/// construído, por isso contam como arestas mas nunca fecham um ciclo sozinhos.
pub(crate) fn gc_holds_values(d: &dyn std::any::Any) -> bool {
    d.is::<AgentTool>() || d.is::<AyizeAgent>() || d.is::<AyizeDataset>() || d.is::<AyizeGen>()
}

/// Visita os `Value`s de um objecto [`gc_holds_values`]. `false` se não se pode ler agora.
pub(crate) fn gc_visit(d: &dyn std::any::Any, f: &mut dyn FnMut(&Value)) -> bool {
    if let Some(t) = d.downcast_ref::<AgentTool>() {
        f(&t.func);
    } else if let Some(a) = d.downcast_ref::<AyizeAgent>() {
        a.tools.iter().for_each(f);
    } else if let Some(ds) = d.downcast_ref::<AyizeDataset>() {
        let Ok(items) = ds.items.try_borrow() else { return false };
        items.iter().for_each(f);
    } else if let Some(gen) = d.downcast_ref::<AyizeGen>() {
        gen.choices.iter().for_each(&mut *f);
        gen.inner.iter().chain(&gen.inner2).for_each(|v| f(v));
    } else {
        return false;
    }
    true
}

/// Um agente: prompt de sistema + ferramentas registadas.
struct AyizeAgent {
    system: String,
    tools: Vec<Value>, // cada um um Value::Object("AgentTool")
}

/// `agent.tool(name, description, func)` → AgentTool.
fn agent_tool_fn(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["name", "description", "func"], "agent.tool")?;
    let name = match kw.get("name").or_else(|| pos.first()) {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => return Err(crate::codes::err(Code::E0533, "agent.tool: missing `name`")),
    };
    let description = match kw.get("description").or_else(|| pos.get(1)) {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => String::new(),
    };
    let func = kw.get("func").or_else(|| pos.get(2)).cloned()
        .unwrap_or(Value::Nil);
    Ok(obj("AgentTool", AgentTool { name, description, func }))
}

fn agent_tool_get(t: &AgentTool, field: &str) -> Result<Value, String> {
    match field {
        "name" => Ok(Value::Str(Rc::new(t.name.clone()))),
        "description" => Ok(Value::Str(Rc::new(t.description.clone()))),
        "func" => Ok(t.func.clone()),
        other => Err(format!("{}: AgentTool has no field `{other}` (try name/description/func)", Code::E0542.as_str())),
    }
}

/// `agent.create(system:, tools:)` → Agent.
fn agent_create(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["system", "tools"], "agent.create")?;
    let system = match kw.get("system").or_else(|| pos.first()) {
        Some(Value::Str(s)) => s.as_str().to_string(),
        _ => "You are a helpful agent.".to_string(),
    };
    let tools = match kw.get("tools").or_else(|| pos.get(1)) {
        Some(Value::List(xs)) => xs.borrow().to_vec(),
        _ => Vec::new(),
    };
    Ok(obj("Agent", AyizeAgent { system, tools }))
}

fn agent_method(a: &AyizeAgent, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        // .run(input) → invoca a 1ª ferramenta cujo nome aparece no input (despacho
        // simples por correspondência de nome), com `input` como argumento.
        "run" => {
            let input = arg_str(args, 0, "run")?;
            for tool_val in &a.tools {
                if let Value::Object { type_name, data } = tool_val {
                    if type_name.as_str() == "AgentTool" {
                        if let Some(t) = data.downcast_ref::<AgentTool>() {
                            if input.contains(&t.name) {
                                return call_value(&t.func, &[Value::Str(Rc::new(input))]);
                            }
                        }
                    }
                }
            }
            // Sem ferramenta correspondente: ecoa o prompt de sistema + input.
            Ok(Value::Str(Rc::new(format!("{}\n{}", a.system, input))))
        }
        "tools" => Ok(Value::list(a.tools.clone())),
        "system" => Ok(Value::Str(Rc::new(a.system.clone()))),
        other => Err(format!("{}: Agent has no method `{other}` (try run/tools/system)", Code::E0542.as_str())),
    }
}

// ── Métricas ─────────────────────────────────────────────────────────────────

/// Extrai dois vetores de inteiros `(y_true, y_pred)` dos dois primeiros args.
fn metric_pair(args: &[Value]) -> Result<(Vec<i64>, Vec<i64>), String> {
    let to_ints = |v: Option<&Value>, what: &str| -> Result<Vec<i64>, String> {
        match v {
            Some(Value::List(xs)) => {
                let mut out = Vec::new();
                for it in xs.borrow().iter() {
                    out.push(as_int(it, what)?);
                }
                Ok(out)
            }
            _ => Err(crate::codes::err(Code::E0533, format!("{what} expects a list of integer labels"))),
        }
    };
    let y_true = to_ints(args.first(), "metrics y_true")?;
    let y_pred = to_ints(args.get(1), "metrics y_pred")?;
    if y_true.len() != y_pred.len() {
        return Err(crate::codes::err(Code::E0534, "metrics: y_true and y_pred must have the same length"));
    }
    if y_true.is_empty() {
        return Err(crate::codes::err(Code::E0534, "metrics: empty label list"));
    }
    Ok((y_true, y_pred))
}

fn metrics_accuracy(args: &[Value]) -> Result<Value, String> {
    at_most(args, 2, "metrics.accuracy")?;
    let (t, p) = metric_pair(args)?;
    let correct = t.iter().zip(&p).filter(|(a, b)| a == b).count();
    Ok(Value::Float(correct as f64 / t.len() as f64))
}

/// Precisão para a classe positiva `pos` (default 1): TP / (TP + FP).
fn metrics_precision(args: &[Value]) -> Result<Value, String> {
    at_most(args, 3, "metrics.precision")?;
    let (t, p) = metric_pair(args)?;
    let pos = match args.get(2) {
        Some(v) => as_int(v, "positive class")?,
        None => 1,
    };
    let tp = t.iter().zip(&p).filter(|(a, b)| **a == pos && **b == pos).count();
    let fp = t.iter().zip(&p).filter(|(a, b)| **a != pos && **b == pos).count();
    let denom = tp + fp;
    Ok(Value::Float(if denom == 0 { 0.0 } else { tp as f64 / denom as f64 }))
}

/// Recall para a classe positiva `pos` (default 1): TP / (TP + FN).
fn metrics_recall(args: &[Value]) -> Result<Value, String> {
    at_most(args, 3, "metrics.recall")?;
    let (t, p) = metric_pair(args)?;
    let pos = match args.get(2) {
        Some(v) => as_int(v, "positive class")?,
        None => 1,
    };
    let tp = t.iter().zip(&p).filter(|(a, b)| **a == pos && **b == pos).count();
    let fn_ = t.iter().zip(&p).filter(|(a, b)| **a == pos && **b != pos).count();
    let denom = tp + fn_;
    Ok(Value::Float(if denom == 0 { 0.0 } else { tp as f64 / denom as f64 }))
}

fn metrics_f1(args: &[Value]) -> Result<Value, String> {
    at_most(args, 3, "metrics.f1")?;
    let prec = match metrics_precision(args)? { Value::Float(x) => x, _ => 0.0 };
    let rec = match metrics_recall(args)? { Value::Float(x) => x, _ => 0.0 };
    let denom = prec + rec;
    Ok(Value::Float(if denom == 0.0 { 0.0 } else { 2.0 * prec * rec / denom }))
}

/// `metrics.perplexity(loss)` → exp(loss) (perplexidade a partir da cross-entropy média).
fn metrics_perplexity(args: &[Value]) -> Result<Value, String> {
    at_most(args, 1, "metrics.perplexity")?;
    let loss = as_float(args, 0, "perplexity")?;
    Ok(Value::Float(loss.exp()))
}

/// A matriz é densa: um rótulo que é um id (e não um índice de classe) pedia gigabytes.
const MAX_CONFUSION_CLASSES: i64 = 10_000;

/// `metrics.confusion(y_true, y_pred)` → matriz de confusão como List[List[int]]
/// (indexada por classe; tamanho = max label + 1).
fn metrics_confusion(args: &[Value]) -> Result<Value, String> {
    at_most(args, 2, "metrics.confusion")?;
    let (t, p) = metric_pair(args)?;
    // As classes são índices da matriz. Um rótulo negativo (o -1 de «sem classe») era saltado, e a
    // matriz somava menos do que os exemplos.
    if let Some(bad) = t.iter().chain(&p).find(|&&c| c < 0) {
        return Err(crate::codes::err(Code::E0534, format!(
            "metrics.confusion: labels must be >= 0, got {bad}: filter those examples out, or map the label to a class index"
        )));
    }
    let max = t.iter().chain(&p).copied().max().unwrap_or(0);
    if max >= MAX_CONFUSION_CLASSES {
        return Err(crate::codes::err(Code::E0534, format!(
            "metrics.confusion: label {max} needs a {n}x{n} matrix (limit {MAX_CONFUSION_CLASSES} classes): \
             map the labels to 0..num_classes",
            n = max as i128 + 1
        )));
    }
    let n = max as usize + 1;
    let mut m = vec![vec![0i64; n]; n];
    for (a, b) in t.iter().zip(&p) {
        m[*a as usize][*b as usize] += 1;
    }
    let rows: Vec<Value> = m
        .into_iter()
        .map(|row| Value::list(row.into_iter().map(Value::Int).collect()))
        .collect();
    Ok(Value::list(rows))
}

// ── Checkpoint ───────────────────────────────────────────────────────────────

/// Extrai um `&Gpt` de um arg `Value::Object("Gpt")`.
fn arg_gpt<'a>(args: &'a [Value], i: usize, what: &str) -> Result<&'a ayize_stdlib::gpt::Gpt, String> {
    match args.get(i) {
        Some(Value::Object { type_name, data }) if type_name.as_str() == "Gpt" => data
            .downcast_ref::<ayize_stdlib::gpt::Gpt>()
            .ok_or_else(|| crate::codes::err(Code::E0531, format!("{what}: bad Gpt"))),
        _ => Err(crate::codes::err(Code::E0533, format!("{what} expects a Gpt model"))),
    }
}

/// `checkpoint.save(model, path)` → grava os pesos safetensors. Devolve nil.
/// Erro de leitura de checkpoint com o código E0563 UMA vez: os erros do `safetensors`
/// já trazem `E0563:` (antes saía `E0563: E0563: …`).
fn ckpt_err(e: String) -> String {
    if e.starts_with("E0") {
        e
    } else {
        format!("{}: {e}", Code::E0563.as_str())
    }
}

/// Grava os pesos de `g`, e os adaptadores se houver LoRA activo: só com a base, perdia-se o ajuste
/// fino inteiro em silêncio. Atómico: um crash não deixa um checkpoint truncado.
fn save_gpt(g: &ayize_stdlib::gpt::Gpt, path: &str) -> Result<Value, String> {
    let mut state = g.state();
    state.extend(g.lora_state());
    let bytes = ayize_stdlib::checkpoint::save_state(&state);
    ayize_stdlib::io::atomic_write(std::path::Path::new(path), &bytes)
        .map_err(|e| format!("{}: could not write '{path}': {e}", Code::E0536.as_str()))?;
    Ok(Value::Nil)
}

/// Carrega para `g` os pesos de `path`, e os adaptadores LoRA se o ficheiro os tiver (exigem LoRA
/// activo: ignorá-los dava a base sem o ajuste fino). Tudo é validado antes da primeira escrita: um
/// `Err` deixa o modelo como estava.
fn load_gpt(g: &ayize_stdlib::gpt::Gpt, path: &str) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
    let map = ayize_stdlib::checkpoint::load_state(&bytes).map_err(ckpt_err)?;
    for (name, expected) in g.state() {
        match map.get(&name) {
            Some(loaded) if loaded.shape != expected.shape => {
                return Err(format!(
                    "{}: shape mismatch for `{name}`: file has {:?}, model expects {:?}",
                    Code::E0562.as_str(),
                    loaded.shape,
                    expected.shape
                ));
            }
            Some(_) => {}
            None => return Err(format!("{}: weights file is missing tensor `{name}`", Code::E0562.as_str())),
        }
    }
    if map.keys().any(|k| k.starts_with("lora.")) {
        if !g.lora_active() {
            return Err(format!(
                "{}: '{path}' contains LoRA adapters but LoRA is not active on this model — create the model, \
                 call .lora(rank) and then .load(path)",
                Code::E0562.as_str()
            ));
        }
        g.load_lora_state(&map).map_err(|e| format!("{}: {e}", Code::E0562.as_str()))?;
    }
    g.load_state(&map);
    Ok(Value::Nil)
}

fn checkpoint_save(args: &[Value]) -> Result<Value, String> {
    Ok(as_result((|| -> Result<Value, String> {
        save_gpt(arg_gpt(args, 0, "checkpoint.save")?, &arg_str(args, 1, "checkpoint.save")?)
    })()))
}

/// `checkpoint.load(model, path)` → carrega pesos PARA `model` (valida shapes). Devolve nil.
fn checkpoint_load(args: &[Value]) -> Result<Value, String> {
    Ok(as_result((|| -> Result<Value, String> {
        load_gpt(arg_gpt(args, 0, "checkpoint.load")?, &arg_str(args, 1, "checkpoint.load")?)
    })()))
}

/// `checkpoint.info(path)` → struct com `tensors` (nº) e `bytes` (tamanho do ficheiro).
fn checkpoint_info(args: &[Value]) -> Result<Value, String> {
    Ok(as_result((|| -> Result<Value, String> {
        let path = arg_str(args, 0, "checkpoint.info")?;
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))?;
        let map = ayize_stdlib::checkpoint::load_state(&bytes).map_err(ckpt_err)?;
        Ok(make_struct("CheckpointInfo", vec![
            ("tensors", Value::Int(map.len() as i64)),
            ("bytes", Value::Int(bytes.len() as i64)),
            ("path", Value::Str(Rc::new(path))),
        ]))
    })()))
}

// ═══════════════════════════════════════════════════════════════════════════════
// TEST FRAMEWORK — Ayize Test Suite 2.0
// Suporta: describe/it/expect (unit), fuzz (property-based), e2e (CLI/HTTP).
// ═══════════════════════════════════════════════════════════════════════════════

/// Expectation interna — armazena o valor sob teste + flag de negação. O `id` é o do
/// `test.expect` que a criou, para se saber se chegou a comparar (`testrun::check_expects`).
struct AyizeExpectation {
    id: u64,
    value: Value,
    negated: bool,
}

fn expect_method(exp: &AyizeExpectation, method: &str, args: &[Value]) -> Result<Value, String> {
    let v = &exp.value;
    let neg = exp.negated;
    if method != "not" {
        crate::testrun::expect_compared(exp.id);
    }

    macro_rules! assert_eq_like {
        ($cond:expr, $msg:expr) => {{
            let passed = $cond;
            let passed = if neg { !passed } else { passed };
            if passed { Ok(Value::Bool(true)) }
            else { Err(crate::codes::err(Code::E0550, $msg)) }
        }};
    }

    match method {
        "not" => {
            Ok(obj("Expectation", AyizeExpectation { id: exp.id, value: v.clone(), negated: !neg }))
        }
        "to_equal" | "to_be" => {
            let expected = args.first().cloned().unwrap_or(Value::Nil);
            assert_eq_like!(v == &expected,
                format!("expected {} {} {}", crate::value::display(v), if neg {"!="} else {"=="}, crate::value::display(&expected)))
        }
        "to_be_truthy" => {
            let truthy = matches!(v, Value::Bool(true)) || !matches!(v, Value::Bool(false) | Value::Nil);
            assert_eq_like!(truthy, format!("expected {} to be truthy", crate::value::display(v)))
        }
        "to_be_falsy" => {
            let falsy = matches!(v, Value::Bool(false) | Value::Nil);
            assert_eq_like!(falsy, format!("expected {} to be falsy", crate::value::display(v)))
        }
        "to_be_nil" => {
            assert_eq_like!(matches!(v, Value::Nil), format!("expected nil, got {}", crate::value::display(v)))
        }
        "to_be_greater_than" => {
            let n = args.first().and_then(crate::num::as_f64).unwrap_or(0.0);
            let Some(actual) = crate::num::as_f64(v) else { return Err(crate::codes::err(Code::E0531, "to_be_greater_than: expected a number")) };
            assert_eq_like!(actual > n, format!("{} is not > {n}", actual))
        }
        "to_be_less_than" => {
            let n = args.first().and_then(crate::num::as_f64).unwrap_or(0.0);
            let Some(actual) = crate::num::as_f64(v) else { return Err(crate::codes::err(Code::E0531, "to_be_less_than: expected a number")) };
            assert_eq_like!(actual < n, format!("{} is not < {n}", actual))
        }
        "to_be_between" => {
            let lo = args.first().and_then(crate::num::as_f64).unwrap_or(f64::MIN);
            let hi = args.get(1).and_then(crate::num::as_f64).unwrap_or(f64::MAX);
            let Some(actual) = crate::num::as_f64(v) else { return Err(crate::codes::err(Code::E0531, "to_be_between: expected a number")) };
            assert_eq_like!(actual >= lo && actual <= hi, format!("{actual} is not between {lo} and {hi}"))
        }
        "to_contain" => {
            let needle = args.first().cloned().unwrap_or(Value::Nil);
            let contains = match (v, &needle) {
                (Value::Str(s), Value::Str(n)) => s.contains(n.as_ref()),
                (Value::List(xs), _) => xs.borrow().iter().any(|x| x == &needle),
                _ => false,
            };
            assert_eq_like!(contains, format!("{} does not contain {}", crate::value::display(v), crate::value::display(&needle)))
        }
        "to_start_with" => {
            let prefix = match args.first() { Some(Value::Str(s)) => s.as_ref().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_start_with: expected a string")) };
            let s = match v { Value::Str(s) => s.as_ref().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_start_with: value is not a string")) };
            assert_eq_like!(s.starts_with(&prefix), format!("{:?} does not start with {:?}", s, prefix))
        }
        "to_end_with" => {
            let suffix = match args.first() { Some(Value::Str(s)) => s.as_ref().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_end_with: expected a string")) };
            let s = match v { Value::Str(s) => s.as_ref().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_end_with: value is not a string")) };
            assert_eq_like!(s.ends_with(&suffix), format!("{:?} does not end with {:?}", s, suffix))
        }
        "to_have_length" => {
            let expected_len = match args.first() { Some(Value::Int(n)) => *n as usize, _ => return Err(crate::codes::err(Code::E0531, "to_have_length: expected an int")) };
            let actual_len = match v {
                Value::List(xs) => xs.borrow().len(),
                Value::Str(s) => s.chars().count(),
                Value::Map(m) => m.borrow().len(),
                _ => return Err(crate::codes::err(Code::E0531, "to_have_length: value has no length")),
            };
            assert_eq_like!(actual_len == expected_len, format!("length {} != {expected_len}", actual_len))
        }
        "to_be_empty" => {
            let empty = match v {
                Value::List(xs) => xs.borrow().is_empty(),
                Value::Str(s) => s.is_empty(),
                Value::Map(m) => m.borrow().is_empty(),
                Value::Nil => true,
                _ => false,
            };
            assert_eq_like!(empty, format!("{} is not empty", crate::value::display(v)))
        }
        "to_be_one_of" => {
            let list = match args.first() { Some(Value::List(xs)) => xs.borrow().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_be_one_of: expected a list")) };
            let found = list.iter().any(|x| x == v);
            assert_eq_like!(found, format!("{} is not one of [{}]", crate::value::display(v), list.iter().map(crate::value::display).collect::<Vec<_>>().join(", ")))
        }
        "to_match" => {
            // Simple substring match (full regex would need a dep)
            let pattern = match args.first() { Some(Value::Str(s)) => s.as_ref().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_match: expected a string pattern")) };
            let s = match v { Value::Str(s) => s.as_ref().clone(), _ => return Err(crate::codes::err(Code::E0531, "to_match: value is not a string")) };
            assert_eq_like!(s.contains(&pattern), format!("{:?} does not match {:?}", s, pattern))
        }
        "to_be_ok" => {
            let ok = matches!(v, Value::Result(true, _));
            assert_eq_like!(ok, format!("{} is not Ok", crate::value::display(v)))
        }
        "to_be_err" => {
            let err = matches!(v, Value::Result(false, _));
            assert_eq_like!(err, format!("{} is not Err", crate::value::display(v)))
        }
        other => Err(crate::codes::err(Code::E0542, format!("Expectation has no method `{other}` — try to_equal/to_be/to_contain/to_be_greater_than/to_be_truthy/etc.")))
    }
}

// ── test.describe / test.it / test.expect ────────────────────────────────────

fn test_describe(args: &[Value]) -> Result<Value, String> {
    let (args, tags) = test_tags(args, "test.describe")?;
    let name = arg_str(args, 0, "test.describe")?;
    let cb = args.get(1).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "test.describe: expects a function as second arg"))?;
    crate::testrun::TestState::in_suite(name, tags, || crate::call_test(cb, vec![])).map(|_| Value::Nil)
}

/// Separa o argumento `tags: [...]` de um teste ou de um `describe` (para o `ayize test --tag`).
fn test_tags<'a>(args: &'a [Value], what: &str) -> Result<(&'a [Value], Vec<String>), String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["tags"], what)?;
    Ok((pos, tags_of(&kw, what)?))
}

fn tags_of(kw: &std::collections::HashMap<String, Value>, what: &str) -> Result<Vec<String>, String> {
    let bad = || crate::codes::err(Code::E0533, format!("{what}: `tags` must be a list of strings, e.g. `tags: [\"slow\"]`"));
    match kw.get("tags") {
        None => Ok(Vec::new()),
        Some(Value::List(xs)) => {
            xs.borrow().iter().map(|x| if let Value::Str(s) = x { Ok(s.to_string()) } else { Err(bad()) }).collect()
        }
        Some(_) => Err(bad()),
    }
}

fn test_it(args: &[Value]) -> Result<Value, String> {
    let (args, tags) = test_tags(args, "test.it")?;
    let name = arg_str(args, 0, "test.it")?;
    let cb = args.get(1).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "test.it: expects a function as second arg"))?;
    crate::testrun::run_case(name, "unit", tags, || (crate::call_test(cb, vec![]).map(|_| ()), None));
    Ok(Value::Nil)
}

fn test_skip(args: &[Value]) -> Result<Value, String> {
    let name = arg_str(args, 0, "test.skip")?;
    crate::testrun::TestState::record_unrun(format!("⟳ {name}"), "skip");
    Ok(Value::Nil)
}

fn test_todo(args: &[Value]) -> Result<Value, String> {
    let name = arg_str(args, 0, "test.todo")?;
    crate::testrun::TestState::record_unrun(format!("○ {name}"), "todo");
    Ok(Value::Nil)
}

fn test_before_each(args: &[Value]) -> Result<Value, String> {
    // Para v0.1: executar imediatamente (futuro: hook global por describe)
    let cb = args.first().cloned().ok_or_else(|| crate::codes::err(Code::E0533, "test.before_each: expects a function"))?;
    crate::call_test(cb, vec![]).map(|_| Value::Nil)
}

fn test_after_each(args: &[Value]) -> Result<Value, String> {
    let cb = args.first().cloned().ok_or_else(|| crate::codes::err(Code::E0533, "test.after_each: expects a function"))?;
    crate::call_test(cb, vec![]).map(|_| Value::Nil)
}

fn test_expect(args: &[Value]) -> Result<Value, String> {
    let value = args.first().cloned().unwrap_or(Value::Nil);
    Ok(obj("Expectation", AyizeExpectation { id: crate::testrun::expect_created(), value, negated: false }))
}

// ── Fuzzing (property-based testing) ─────────────────────────────────────────

/// `fuzz.run(generator, property_fn, runs?: int, seed?: int)`.
/// Executa a propriedade com inputs aleatórios do gerador.
/// Ao encontrar uma falha, reporta o input que a causou.
fn fuzz_run(args: &[Value]) -> Result<Value, String> {
    use ayize_stdlib::testkit::FuzzRng;

    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["name", "runs", "seed", "tags"], "fuzz.run")?;
    let tags = tags_of(&kw, "fuzz.run")?;
    let gen_fn  = pos.first().cloned().ok_or_else(|| crate::codes::err(Code::E0533, "fuzz.run: missing generator"))?;
    let prop_fn = pos.get(1).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "fuzz.run: missing property function"))?;
    let name    = kw.get("name").and_then(|v| if let Value::Str(s) = v { Some(s.as_ref().clone()) } else { None }).unwrap_or_else(|| "fuzz property".to_string());
    let runs    = kw.get("runs").and_then(|v| if let Value::Int(n) = v { Some(*n as u64) } else { None }).or_else(|| pos.get(2).and_then(|v| if let Value::Int(n) = v { Some(*n as u64) } else { None })).unwrap_or(1000);
    let seed    = kw.get("seed").and_then(|v| if let Value::Int(n) = v { Some(*n as u64) } else { None }).or_else(|| pos.get(3).and_then(|v| if let Value::Int(n) = v { Some(*n as u64) } else { None })).unwrap_or(0xdeadbeef);

    let mut rng = FuzzRng::new(seed);
    // Gerar um input: chamar o gerador com o rng como seed. Se é um Gen, usa gen_method("generate").
    let generate = |rng_seed: u64| {
        let seed_val = Value::Int(rng_seed as i64);
        match &gen_fn {
            Value::Object { type_name, data } if type_name.as_str() == "Gen" => match data.downcast_ref::<AyizeGen>() {
                Some(g) => gen_method(g, "generate", &[seed_val]),
                None => Err(crate::codes::err(Code::E0531, "fuzz: invalid Gen object")),
            },
            _ => crate::eval::call(gen_fn.clone(), vec![seed_val]).map_err(|e| e.into_message()),
        }
    };
    let passed = crate::testrun::run_case(name, "fuzz", tags, || {
        for i in 0..runs {
            let generated = match generate(rng.next_u64()) {
                Ok(v) => v,
                Err(e) => return (Err(format!("the generator failed on input #{i}\n    {e}")), Some(i)),
            };
            let msg = match crate::call_test(prop_fn.clone(), vec![generated.clone()]) {
                Err(e) => e,
                Ok(Value::Bool(false)) => "property returned false".into(),
                Ok(_) => continue,
            };
            let input = crate::value::display(&generated);
            return (Err(format!("failed on input #{i}: {input}\n    {msg}")), Some(i + 1));
        }
        (Ok(()), Some(runs))
    });
    Ok(Value::Bool(passed))
}

// ── Geradores ─────────────────────────────────────────────────────────────────

// Geradores são struct-wrappers (NativeFn não suporta closures com capturas).
// Cada gen_* cria um objeto "Gen" com params, e fuzz_run chama-o com a seed.

struct AyizeGen {
    kind: &'static str,
    min_i: i64,
    max_i: i64,
    min_f: f64,
    max_f: f64,
    min_len: usize,
    max_len: usize,
    choices: Vec<Value>,
    inner: Option<Box<Value>>,
    inner2: Option<Box<Value>>,
}

/// Gera um valor a partir de um gerador (Gen object ou closure Ayize).
fn call_gen(gen: &Value, seed: u64) -> Result<Value, String> {
    let seed_val = Value::Int(seed as i64);
    match gen {
        Value::Object { type_name, data } if type_name.as_str() == "Gen" => {
            match data.downcast_ref::<AyizeGen>() {
                Some(g) => gen_method(g, "generate", &[seed_val]),
                None => Err(crate::codes::err(Code::E0531, "fuzz: invalid Gen object")),
            }
        }
        other => crate::eval::call(other.clone(), vec![seed_val]).map_err(|e| e.into_message()),
    }
}

fn gen_method(g: &AyizeGen, method: &str, args: &[Value]) -> Result<Value, String> {
    if method != "generate" { return Err(crate::codes::err(Code::E0542, format!("Gen has no method `{method}` (use via fuzz.run)"))); }
    let seed = match args.first() { Some(Value::Int(n)) => *n as u64, _ => 42 };
    let mut rng = ayize_stdlib::testkit::FuzzRng::new(seed);
    match g.kind {
        "int"    => Ok(Value::Int(rng.next_i64(g.min_i, g.max_i))),
        "float"  => Ok(Value::Float(g.min_f + rng.next_f64() * (g.max_f - g.min_f))),
        "bool"   => Ok(Value::Bool(rng.next_bool())),
        "str"    => Ok(Value::Str(Rc::new(rng.next_string(g.min_len, g.max_len)))),
        "list"   => {
            let n = rng.next_len(g.min_len, g.max_len + 1);
            let gen = g.inner.as_ref().map(|b| *b.clone()).unwrap_or(Value::Nil);
            let items: Vec<Value> = (0..n).map(|_| {
                let s = rng.next_u64();
                call_gen(&gen, s).unwrap_or(Value::Nil)
            }).collect();
            Ok(Value::list(items))
        }
        "one_of" => {
            if g.choices.is_empty() { return Ok(Value::Nil); }
            let idx = rng.next_u64() as usize % g.choices.len();
            Ok(g.choices[idx].clone())
        }
        "tuple2" => {
            let g1 = g.inner.as_ref().map(|b| *b.clone()).unwrap_or(Value::Nil);
            let g2 = g.inner2.as_ref().map(|b| *b.clone()).unwrap_or(Value::Nil);
            let s1 = rng.next_u64();
            let s2 = rng.next_u64();
            let v1 = call_gen(&g1, s1)?;
            let v2 = call_gen(&g2, s2)?;
            Ok(Value::Tuple(Rc::new(vec![v1, v2])))
        }
        _ => Ok(Value::Nil),
    }
}

fn gen_int(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["min", "max"], "gen.int")?;
    let min = kw.get("min").and_then(|v| if let Value::Int(n) = v { Some(*n) } else { None }).or_else(|| pos.first().and_then(|v| if let Value::Int(n) = v { Some(*n) } else { None })).unwrap_or(i64::MIN / 2);
    let max = kw.get("max").and_then(|v| if let Value::Int(n) = v { Some(*n) } else { None }).or_else(|| pos.get(1).and_then(|v| if let Value::Int(n) = v { Some(*n) } else { None })).unwrap_or(i64::MAX / 2);
    Ok(obj("Gen", AyizeGen { kind: "int", min_i: min, max_i: max, ..Default::default() }))
}
impl Default for AyizeGen { fn default() -> Self { AyizeGen { kind: "int", min_i: i64::MIN/2, max_i: i64::MAX/2, min_f: -1e9, max_f: 1e9, min_len: 0, max_len: 32, choices: vec![], inner: None, inner2: None } } }

fn gen_float(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["min", "max"], "gen.float")?;
    let min = kw.get("min").and_then(|v| match v { Value::Float(f) => Some(*f), Value::Int(n) => Some(*n as f64), _ => None }).or_else(|| pos.first().and_then(|v| match v { Value::Float(f) => Some(*f), Value::Int(n) => Some(*n as f64), _ => None })).unwrap_or(-1e9);
    let max = kw.get("max").and_then(|v| match v { Value::Float(f) => Some(*f), Value::Int(n) => Some(*n as f64), _ => None }).or_else(|| pos.get(1).and_then(|v| match v { Value::Float(f) => Some(*f), Value::Int(n) => Some(*n as f64), _ => None })).unwrap_or(1e9);
    Ok(obj("Gen", AyizeGen { kind: "float", min_f: min, max_f: max, ..Default::default() }))
}

fn gen_bool(_args: &[Value]) -> Result<Value, String> {
    Ok(obj("Gen", AyizeGen { kind: "bool", ..Default::default() }))
}

fn gen_str(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["min_len", "max_len"], "gen.str")?;
    let min_len = kw.get("min_len").and_then(|v| if let Value::Int(n) = v { Some(*n as usize) } else { None }).or_else(|| pos.first().and_then(|v| if let Value::Int(n) = v { Some(*n as usize) } else { None })).unwrap_or(0);
    let max_len = kw.get("max_len").and_then(|v| if let Value::Int(n) = v { Some(*n as usize) } else { None }).or_else(|| pos.get(1).and_then(|v| if let Value::Int(n) = v { Some(*n as usize) } else { None })).unwrap_or(64);
    Ok(obj("Gen", AyizeGen { kind: "str", min_len, max_len, ..Default::default() }))
}

fn gen_list(args: &[Value]) -> Result<Value, String> {
    let elem_gen = args.first().cloned().ok_or_else(|| crate::codes::err(Code::E0533, "fuzz.list: missing element generator"))?;
    let min_len = args.get(1).and_then(|v| if let Value::Int(n) = v { Some(*n as usize) } else { None }).unwrap_or(0);
    let max_len = args.get(2).and_then(|v| if let Value::Int(n) = v { Some(*n as usize) } else { None }).unwrap_or(10);
    Ok(obj("Gen", AyizeGen { kind: "list", min_len, max_len, inner: Some(Box::new(elem_gen)), ..Default::default() }))
}

fn gen_one_of(args: &[Value]) -> Result<Value, String> {
    let choices = match args.first() { Some(Value::List(xs)) => xs.borrow().clone(), _ => return Err(crate::codes::err(Code::E0533, "fuzz.one_of: expects a list of values")) };
    Ok(obj("Gen", AyizeGen { kind: "one_of", choices: choices.into(), ..Default::default() }))
}

fn gen_tuple2(args: &[Value]) -> Result<Value, String> {
    let g1 = args.first().cloned().ok_or_else(|| crate::codes::err(Code::E0533, "fuzz.tuple2: missing first generator"))?;
    let g2 = args.get(1).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "fuzz.tuple2: missing second generator"))?;
    Ok(obj("Gen", AyizeGen { kind: "tuple2", inner: Some(Box::new(g1)), inner2: Some(Box::new(g2)), ..Default::default() }))
}

// ── E2E ───────────────────────────────────────────────────────────────────────

struct AyizeProcess {
    started: std::time::Instant,
    child: std::sync::Arc<std::sync::Mutex<std::process::Child>>,
}

fn e2e_shell(args: &[Value]) -> Result<Value, String> {
    use ayize_stdlib::testkit::run_shell;
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["env", "timeout_ms"], "e2e.shell")?;
    let cmd = arg_str(pos, 0, "e2e.shell")?;
    let timeout = kw.get("timeout_ms").and_then(|v| if let Value::Int(n) = v { Some(*n as u64) } else { None }).unwrap_or(30_000);
    let env: Vec<(String, String)> = kw.get("env").and_then(|v| if let Value::Map(m) = v {
        Some(m.borrow().iter().map(|(k, v)| (k.clone(), match v { Value::Str(s) => s.as_ref().clone(), other => crate::value::display(other) })).collect())
    } else { None }).unwrap_or_default();

    // Bloqueia até o processo terminar: larga o token do escalonador (outras tarefas
    // `spawn` continuam a correr enquanto esperamos pelo SO).
    match crate::conc::blocking(|| run_shell(&cmd, timeout, env)) {
        Ok(r) => Ok(make_struct("ShellResult", vec![
            ("stdout",      Value::Str(Rc::new(r.stdout))),
            ("stderr",      Value::Str(Rc::new(r.stderr))),
            ("exit_code",   Value::Int(r.exit_code as i64)),
            ("duration_ms", Value::Int(r.duration_ms as i64)),
            ("ok",          Value::Bool(r.exit_code == 0)),
        ])),
        Err(e) => Err(crate::codes::err(Code::E0536, format!("e2e.shell failed: {e}"))),
    }
}

fn e2e_spawn(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["env"], "e2e.spawn")?;
    let cmd = arg_str(pos, 0, "e2e.spawn")?;
    let env: Vec<(String, String)> = kw.get("env").and_then(|v| if let Value::Map(m) = v {
        Some(m.borrow().iter().map(|(k, v)| (k.clone(), match v { Value::Str(s) => s.as_ref().clone(), other => crate::value::display(other) })).collect())
    } else { None }).unwrap_or_default();

    let mut parts = cmd.split_whitespace();
    let prog = parts.next().ok_or_else(|| crate::codes::err(Code::E0533, "e2e.spawn: empty command"))?;
    let args_v: Vec<&str> = parts.collect();
    ayize_target::host_supports(ayize_target::Feature::Processes)?;
    let mut proc = std::process::Command::new(prog);
    proc.args(&args_v).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    for (k, v) in &env { proc.env(k, v); }
    let child = proc.spawn().map_err(|e| crate::codes::err(Code::E0536, format!("e2e.spawn: {e}")))?;
    let handle = AyizeProcess { started: std::time::Instant::now(), child: std::sync::Arc::new(std::sync::Mutex::new(child)) };
    Ok(obj("ProcessHandle", handle))
}

fn process_method(p: &AyizeProcess, method: &str, _args: &[Value]) -> Result<Value, String> {
    match method {
        "kill" => {
            if let Ok(mut c) = p.child.lock() { let _ = c.kill(); }
            Ok(Value::Nil)
        }
        "wait" => {
            // wait() não consome o Child (diferente de wait_with_output)
            // Espera pelo SO fora do token do escalonador (não congela as outras tarefas).
            match crate::conc::blocking(|| p.child.lock().map(|mut c| c.wait())) {
                Ok(w) => match w {
                    Ok(status) => Ok(make_struct("ShellResult", vec![
                        ("stdout",    Value::Str(Rc::new(String::new()))), // stdout lido fora
                        ("stderr",    Value::Str(Rc::new(String::new()))),
                        ("exit_code", Value::Int(status.code().unwrap_or(-1) as i64)),
                        ("duration_ms", Value::Int(p.started.elapsed().as_millis() as i64)),
                        ("ok",        Value::Bool(status.success())),
                    ])),
                    Err(e) => Err(crate::codes::err(Code::E0536, format!("wait failed: {e}"))),
                },
                Err(_) => Err(crate::codes::err(Code::E0536, "process lock poisoned")),
            }
        }
        other => Err(crate::codes::err(Code::E0542, format!("ProcessHandle has no method `{other}` (try wait/kill)"))),
    }
}

fn e2e_it(args: &[Value]) -> Result<Value, String> {
    let (args, tags) = test_tags(args, "e2e.it")?;
    let name = arg_str(args, 0, "e2e.it")?;
    let cb = args.get(1).cloned().ok_or_else(|| crate::codes::err(Code::E0533, "e2e.it: expects a function"))?;
    crate::testrun::run_case(name, "e2e", tags, || (crate::call_test(cb, vec![]).map(|_| ()), None));
    Ok(Value::Nil)
}

// ── nn + autograd (treino de dentro do .az — o objetivo Raschka/Karpathy) ────

use ayize_stdlib::autograd::{self as ag, Var};

/// Extrai um `&Var` de um argumento `Value::Object`.
fn arg_var<'a>(args: &'a [Value], i: usize, method: &str) -> Result<&'a Var, String> {
    match args.get(i) {
        Some(Value::Object { data, .. }) => {
            data.downcast_ref::<Var>().ok_or_else(|| format!("{}: `{method}` expects a Var (autograd node)", Code::E0531.as_str()))
        }
        _ => Err(format!("{}: `{method}` expects a Var argument", Code::E0531.as_str())),
    }
}

/// `nn.param(tensor)` — embrulha um tensor num nó diferenciável (folha treinável).
/// Versões das funções `nn.*` (autograd: só `Var`/`Tensor`/números, sem callbacks `.az`) que,
/// sobre tensores grandes, correm fora do token do escalonador ([`crate::conc::heavy`]) — como o
/// `@`. O trabalho é o maior nº de elementos entre os argumentos. Abaixo do limiar nada muda.
mod heavy_nn {
    use super::Value;
    macro_rules! heavy {
        ($($f:ident),* $(,)?) => {$(
            pub(super) fn $f(args: &[Value]) -> Result<Value, String> {
                crate::conc::heavy(super::tensor_args_numel(args), || super::$f(args))
            }
        )*};
    }
    heavy!(nn_sum, nn_add, nn_sub, nn_div, nn_add_bias, nn_relu, nn_gelu, nn_silu, nn_mul,
        nn_reshape, nn_permute, nn_transpose, nn_rms_norm, nn_rope, nn_softmax_rows, nn_mse,
        nn_cross_entropy, nn_seq_logprob, nn_dpo_loss, nn_embedding, nn_layernorm, nn_attention,
        nn_attention_masked, nn_cat);
}

fn nn_param(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", Var::new(arg_tensor(args, 0, "param")?.clone())))
}
fn nn_matmul(args: &[Value]) -> Result<Value, String> {
    // `try_matmul`: shape do utilizador — incompatível é Err (E0562), nunca pânico.
    let (a, b) = (arg_var(args, 0, "matmul")?, arg_var(args, 1, "matmul")?);
    let work = matmul_macs(&a.shape(), &b.shape());
    Ok(obj("Var", crate::conc::heavy(work, || ag::try_matmul(a, b))?))
}
fn nn_add(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_add(arg_var(args, 0, "add")?, arg_var(args, 1, "add")?)?))
}
fn nn_add_bias(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_add_bias(arg_var(args, 0, "add_bias")?, arg_var(args, 1, "add_bias")?)?))
}
/// `nn.sum(v)` → Var escalar (soma de todos os elementos) — a redução canónica
/// antes de `nn.backward` (que exige loss escalar).
fn nn_sum(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::sum(arg_var(args, 0, "sum")?)))
}
fn nn_relu(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::relu(arg_var(args, 0, "relu")?)))
}
fn nn_gelu(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::gelu(arg_var(args, 0, "gelu")?)))
}
fn nn_silu(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::silu(arg_var(args, 0, "silu")?)))
}
fn nn_mul(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_mul(arg_var(args, 0, "mul")?, arg_var(args, 1, "mul")?)?))
}
fn nn_sub(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_sub(arg_var(args, 0, "sub")?, arg_var(args, 1, "sub")?)?))
}
fn nn_div(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_div(arg_var(args, 0, "div")?, arg_var(args, 1, "div")?)?))
}
fn nn_reshape(args: &[Value]) -> Result<Value, String> {
    let x = arg_var(args, 0, "reshape")?;
    let shape = arg_shape(args.get(1), "reshape")?;
    Ok(obj("Var", ag::try_reshape(x, shape)?))
}
fn nn_permute(args: &[Value]) -> Result<Value, String> {
    let x = arg_var(args, 0, "permute")?;
    let axes = arg_shape(args.get(1), "permute")?;
    Ok(obj("Var", ag::try_permute(x, &axes)?))
}
fn nn_transpose(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_transpose(arg_var(args, 0, "transpose")?)?))
}
fn nn_rms_norm(args: &[Value]) -> Result<Value, String> {
    let x = arg_var(args, 0, "rms_norm")?;
    let gamma = arg_var(args, 1, "rms_norm")?;
    let eps = args.get(2).map(|_| as_float(args, 2, "rms_norm eps")).transpose()?.unwrap_or(1e-5);
    Ok(obj("Var", ag::try_rms_norm(x, gamma, eps)?))
}
fn nn_rope(args: &[Value]) -> Result<Value, String> {
    let x = arg_var(args, 0, "rope")?;
    let base = args.get(1).map(|_| as_float(args, 1, "rope base")).transpose()?.unwrap_or(10000.0);
    Ok(obj("Var", ag::try_rope(x, base)?))
}
fn nn_softmax_rows(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_softmax_rows(arg_var(args, 0, "softmax_rows")?)?))
}
fn nn_mse(args: &[Value]) -> Result<Value, String> {
    Ok(obj("Var", ag::try_mse(arg_var(args, 0, "mse")?, arg_tensor(args, 1, "mse")?)?))
}
/// Valida que `logits` é 2-D `[seq, vocab]`, não-vazio, e que cada target está em `[0, vocab)`
/// — evita pânicos de índice nas primitivas autograd a partir de input de script.
fn check_logits_targets(logits: &Var, targets: &[usize], what: &str) -> Result<(), String> {
    let lv = logits.value();
    if lv.shape.len() != 2 {
        return Err(crate::codes::err(Code::E0531, format!("{what}: logits must be 2-D [seq, vocab]")));
    }
    let (seq, vocab) = (lv.shape[0], lv.shape[1]);
    if seq == 0 || targets.is_empty() {
        return Err(crate::codes::err(Code::E0534, format!("{what}: empty sequence")));
    }
    if targets.len() != seq {
        return Err(crate::codes::err(Code::E0534, format!("{what}: targets length {} != seq {seq}", targets.len())));
    }
    if let Some(&t) = targets.iter().find(|&&t| t >= vocab) {
        return Err(crate::codes::err(Code::E0534, format!("{what}: target {t} out of vocab range [0, {vocab})")));
    }
    Ok(())
}

fn nn_cross_entropy(args: &[Value]) -> Result<Value, String> {
    let logits = arg_var(args, 0, "cross_entropy")?;
    let targets: Vec<usize> = match args.get(1) {
        Some(Value::List(xs)) => {
            let mut t = Vec::new();
            for item in xs.borrow().iter() {
                let n = as_int(item, "cross_entropy target")?;
                if n < 0 {
                    return Err(crate::codes::err(Code::E0534, "cross_entropy targets must be >= 0"));
                }
                t.push(n as usize);
            }
            t
        }
        _ => return Err(crate::codes::err(Code::E0533, "cross_entropy expects a list of target indices")),
    };
    check_logits_targets(logits, &targets, "cross_entropy")?;
    Ok(obj("Var", ag::cross_entropy(logits, &targets)))
}

/// `nn.seq_logprob(logits, targets)` → log-prob da sequência (Var) = -(n·cross_entropy).
fn nn_seq_logprob(args: &[Value]) -> Result<Value, String> {
    let logits = arg_var(args, 0, "seq_logprob")?;
    let targets: Vec<usize> = match args.get(1) {
        Some(Value::List(xs)) => {
            let mut t = Vec::new();
            for item in xs.borrow().iter() {
                let n = as_int(item, "seq_logprob target")?;
                if n < 0 {
                    return Err(crate::codes::err(Code::E0534, "seq_logprob targets must be >= 0"));
                }
                t.push(n as usize);
            }
            t
        }
        _ => return Err(crate::codes::err(Code::E0533, "seq_logprob expects a list of target indices")),
    };
    check_logits_targets(logits, &targets, "seq_logprob")?;
    Ok(obj("Var", ag::seq_logprob(logits, &targets)))
}

/// `nn.dpo_loss(policy_chosen, policy_rejected, ref_chosen, ref_rejected, beta)` → loss DPO (Var).
fn nn_dpo_loss(args: &[Value]) -> Result<Value, String> {
    let pc = arg_var(args, 0, "dpo_loss")?;
    let pr = arg_var(args, 1, "dpo_loss")?;
    let ref_c = as_float(args, 2, "dpo_loss ref_chosen")?;
    let ref_r = as_float(args, 3, "dpo_loss ref_rejected")?;
    let beta = as_float(args, 4, "dpo_loss beta")?;
    if pc.value().data.is_empty() || pr.value().data.is_empty() {
        return Err(crate::codes::err(Code::E0531, "dpo_loss expects scalar log-prob Vars (use nn.seq_logprob)"));
    }
    Ok(obj("Var", ag::dpo_loss(pc, pr, ref_c, ref_r, beta)))
}

// ── AEP-0045 F1: camadas ─────────────────────────────────────────────────────────────────────
// As primitivas são as do autograd (gradient-checked em Rust). Aqui só se valida o que vem do
// `.az` — forma, índices, probabilidades — para que um erro de quem chama seja E0562 com as formas
// na mensagem, e nunca um pânico do núcleo (que chegaria ao `.az` como E0500).

/// A forma `[linhas, colunas]` de um `Var` 2-D; outra forma é E0562.
fn var_2d(v: &Var, what: &str) -> Result<(usize, usize), String> {
    match v.shape().as_slice() {
        [r, c] => Ok((*r, *c)),
        other => Err(crate::codes::err(Code::E0562, format!("{what} must be 2-D [rows, cols], got shape {other:?}"))),
    }
}

/// Um `bool` posicional ou nomeado, com omissão.
fn kw_bool(
    kw: &std::collections::HashMap<String, Value>,
    key: &str,
    args: &[Value],
    pos: usize,
    default: bool,
    ctx: &str,
) -> Result<bool, String> {
    match kw.get(key).or_else(|| args.get(pos)) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(crate::codes::err(
            Code::E0531,
            format!("{ctx}: `{key}` must be a bool, got {}", crate::value::type_name(other)),
        )),
    }
}

/// Um inteiro (pode ser 0 ou negativo, para a mensagem dizer qual) posicional ou nomeado.
fn kw_index(
    kw: &std::collections::HashMap<String, Value>,
    key: &str,
    args: &[Value],
    pos: usize,
    default: Option<i64>,
    ctx: &str,
) -> Result<i64, String> {
    match kw.get(key).or_else(|| args.get(pos)) {
        Some(v) => as_int(v, key),
        None => default.ok_or_else(|| crate::codes::err(Code::E0533, format!("{ctx}: missing `{key}`"))),
    }
}

/// `nn.embedding(tabela, ids)` → `[len(ids), d]`; a linha `i` é `tabela[ids[i]]`.
fn nn_embedding(args: &[Value]) -> Result<Value, String> {
    let table = arg_var(args, 0, "embedding")?;
    let (rows, _) = var_2d(table, "embedding: the table")?;
    let ids = match args.get(1) {
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for x in xs.borrow().iter() {
                let id = as_int(x, "embedding id")?;
                if id < 0 || id as usize >= rows {
                    return Err(crate::codes::err(
                        Code::E0562,
                        format!("embedding: id {id} is out of range for a table of {rows} rows"),
                    ));
                }
                out.push(id as usize);
            }
            out
        }
        _ => return Err(crate::codes::err(Code::E0531, "embedding expects a list of ids")),
    };
    if ids.is_empty() {
        return Err(crate::codes::err(Code::E0562, "embedding: the list of ids must not be empty"));
    }
    Ok(obj("Var", ag::embedding(table, &ids)))
}

/// `nn.layernorm(x, gamma, beta, eps = 1e-5)` — normaliza cada linha de `x` `[n, d]`.
fn nn_layernorm(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["eps"], "nn.layernorm")?;
    let x = arg_var(pos, 0, "layernorm")?;
    let (gamma, beta) = (arg_var(pos, 1, "layernorm")?, arg_var(pos, 2, "layernorm")?);
    let (_, d) = var_2d(x, "layernorm: x")?;
    for (name, p) in [("gamma", gamma), ("beta", beta)] {
        let shape = p.shape();
        if !(shape == [d] || shape == [1, d]) {
            return Err(crate::codes::err(
                Code::E0562,
                format!("layernorm: {name} must have shape [{d}] or [1, {d}] for x of shape {:?}, got {shape:?}", x.shape()),
            ));
        }
    }
    let eps = kw_float(&kw, "eps", pos, 3, Some(1e-5), "nn.layernorm")?;
    if !(eps > 0.0 && eps.is_finite()) {
        return Err(crate::codes::err(Code::E0562, format!("layernorm: eps must be > 0, got {eps}")));
    }
    Ok(obj("Var", ag::layernorm(x, gamma, beta, eps)))
}

/// Os argumentos comuns da atenção: `q`, `k`, `v` (todos `[s, d]`), `causal`, `scale`.
fn attention_args(
    pos: &[Value],
    kw: &std::collections::HashMap<String, Value>,
    flag_pos: usize,
    what: &str,
) -> Result<(Var, Var, Var, bool, f64), String> {
    let (q, k, v) = (arg_var(pos, 0, what)?, arg_var(pos, 1, what)?, arg_var(pos, 2, what)?);
    let (s, d) = var_2d(q, &format!("{what}: q"))?;
    if s == 0 || d == 0 {
        return Err(crate::codes::err(Code::E0562, format!("{what}: q must not be empty, got shape {:?}", q.shape())));
    }
    for (name, t) in [("k", k), ("v", v)] {
        if t.shape() != q.shape() {
            return Err(crate::codes::err(
                Code::E0562,
                format!("{what}: q, k and v must have the same shape, got q {:?} and {name} {:?}", q.shape(), t.shape()),
            ));
        }
    }
    let causal = kw_bool(kw, "causal", pos, flag_pos, true, what)?;
    let scale = match kw.get("scale").or_else(|| pos.get(flag_pos + 1)) {
        None | Some(Value::Nil) => 1.0 / (d as f64).sqrt(),
        Some(Value::Float(f)) => *f,
        Some(Value::Int(n)) => *n as f64,
        Some(other) => {
            return Err(crate::codes::err(
                Code::E0531,
                format!("{what}: `scale` must be a number or nil, got {}", crate::value::type_name(other)),
            ))
        }
    };
    Ok((q.clone(), k.clone(), v.clone(), causal, scale))
}

/// `nn.attention(q, k, v, causal = true, scale = nil)` → `softmax(q kᵀ · scale) v`.
fn nn_attention(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["causal", "scale"], "nn.attention")?;
    let (q, k, v, causal, scale) = attention_args(pos, &kw, 3, "attention")?;
    Ok(obj("Var", ag::attention(&q, &k, &v, scale, causal)))
}

/// `nn.attention_masked(q, k, v, key_mask, causal = true, scale = nil)` — as chaves com `false`
/// não recebem atenção. Uma linha sem nenhuma chave visível é E0562 (o núcleo daria zeros).
fn nn_attention_masked(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["causal", "scale"], "nn.attention_masked")?;
    let mask: Vec<bool> = match pos.get(3) {
        Some(Value::List(xs)) => {
            let mut out = Vec::new();
            for x in xs.borrow().iter() {
                match x {
                    Value::Bool(b) => out.push(*b),
                    other => {
                        return Err(crate::codes::err(
                            Code::E0531,
                            format!("attention_masked: key_mask must be a list of bool, got a {}", crate::value::type_name(other)),
                        ))
                    }
                }
            }
            out
        }
        _ => return Err(crate::codes::err(Code::E0531, "attention_masked expects key_mask: list<bool>")),
    };
    let without_mask: Vec<Value> = pos.iter().enumerate().filter(|(i, _)| *i != 3).map(|(_, v)| v.clone()).collect();
    let (q, k, v, causal, scale) = attention_args(&without_mask, &kw, 3, "attention_masked")?;
    let s = q.shape()[0];
    if mask.len() != s {
        return Err(crate::codes::err(
            Code::E0562,
            format!("attention_masked: key_mask has {} entries, but there are {s} keys", mask.len()),
        ));
    }
    for i in 0..s {
        let visible = if causal { &mask[..=i] } else { &mask[..] };
        if !visible.iter().any(|&m| m) {
            return Err(crate::codes::err(
                Code::E0562,
                format!("attention_masked: query {i} has no visible key (every key it may see is masked)"),
            ));
        }
    }
    Ok(obj("Var", ag::attention_masked(&q, &k, &v, scale, causal, mask)))
}

/// `nn.dropout(x, p, rng, training = true)` — a máscara sai do `random.Rng` de quem chama: o mesmo
/// `seed` dá a mesma máscara, e não há RNG global (invariante 2).
fn nn_dropout(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["training"], "nn.dropout")?;
    let x = arg_var(pos, 0, "dropout")?;
    let p = as_float(pos, 1, "dropout p")?;
    if !(0.0..1.0).contains(&p) {
        return Err(crate::codes::err(Code::E0562, format!("dropout: p must be in [0, 1), got {p}")));
    }
    let rng = match pos.get(2) {
        Some(Value::Object { data, .. }) => data
            .downcast_ref::<std::cell::RefCell<ayize_stdlib::random::Rng>>()
            .ok_or_else(|| crate::codes::err(Code::E0531, "dropout expects a random.Rng as its third argument"))?,
        _ => return Err(crate::codes::err(Code::E0531, "dropout expects a random.Rng as its third argument")),
    };
    let training = kw_bool(&kw, "training", pos, 3, true, "dropout")?;
    let mut r = rng.borrow_mut();
    Ok(obj("Var", ag::dropout(x, p, training, &mut r)))
}

/// `nn.cat(partes, axis)` — nesta fase só `axis: 1` (colunas); o AEP-0047 generaliza.
fn nn_cat(args: &[Value]) -> Result<Value, String> {
    // Qualquer eixo (AEP-0047): as outras dimensões têm de ser iguais, senão E0562 com as formas.
    let (items, axis) = list_and_axis(args, "nn.cat")?;
    let vs: Vec<Var> = objects_of::<Var>(&items, "Var", "nn.cat")?.into_iter().cloned().collect();
    if vs.is_empty() {
        return Err(crate::codes::err(Code::E0562, "nn.cat: the list of Vars is empty"));
    }
    ag::cat_axis(&vs, axis).map(|v| obj("Var", v))
}

/// `nn.slice(x, start, end, axis = 1)` — colunas (ou, com `axis: 0`, linhas) `start..end`.
fn nn_slice(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["axis"], "nn.slice")?;
    let x = arg_var(pos, 0, "slice")?;
    let (rows, cols) = var_2d(x, "slice: x")?;
    let start = kw_index(&kw, "start", pos, 1, None, "nn.slice")?;
    let end = kw_index(&kw, "end", pos, 2, None, "nn.slice")?;
    let axis = kw_index(&kw, "axis", pos, 3, Some(1), "nn.slice")?;
    let dim = match axis {
        0 => rows,
        1 => cols,
        _ => return Err(crate::codes::err(Code::E0562, format!("slice: axis must be 0 or 1, got {axis}"))),
    };
    if start < 0 || end > dim as i64 || start >= end {
        return Err(crate::codes::err(
            Code::E0562,
            format!("slice: {start}..{end} is not a non-empty range inside 0..{dim} (axis {axis} of shape {:?})", x.shape()),
        ));
    }
    let (a, len) = (start as usize, (end - start) as usize);
    Ok(obj("Var", if axis == 0 { ag::slice_rows(x, a, len) } else { ag::slice_cols(x, a, len) }))
}

/// `nn.scale(x, s)` → `x · s`.
fn nn_scale(args: &[Value]) -> Result<Value, String> {
    let x = arg_var(args, 0, "scale")?;
    let s = as_float(args, 1, "scale")?;
    Ok(obj("Var", ag::scale(x, s)))
}

/// Devolve como `Err` (E0589) uma falha de GPU IRRECUPERÁVEL que o autograd registou (os dados só
/// existiam num device envenenado → o valor seria NaN). Sem isto, o programa via NaN — e o guarda de
/// loss não-finita reportava um E0549 ("training diverged") enganador.
fn gpu_fault_check() -> Result<(), String> {
    match ayize_stdlib::linalg::take_gpu_fault() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn nn_backward(args: &[Value]) -> Result<Value, String> {
    let loss = arg_var(args, 0, "backward")?;
    // backward exige uma loss ESCALAR (convenção PyTorch): a semente d(loss)/d(loss)=1
    // só está definida para 1 elemento — um output não-escalar corrompia o
    // sum_to_shape (pânico). Reduzir primeiro é explícito, nunca implícito.
    if loss.value().data.len() != 1 {
        return Err(crate::codes::err(Code::E0562,
            format!("backward expects a scalar loss, got shape {:?} — reduce first (nn.sum, nn.mse, nn.cross_entropy)",
                loss.value().shape)));
    }
    // uma falha de GPU irrecuperável ao calcular a loss vem ANTES do guarda de NaN (era a causa).
    gpu_fault_check()?;
    // Guarda de correção (Graydon): uma loss NaN/Inf é divergência — FALHA aqui,
    // em vez de propagar gradientes corrompidos em silêncio por todo o modelo.
    if !loss.value().data.iter().all(|x| x.is_finite()) {
        return Err(
            crate::codes::err(Code::E0549, "non-finite loss (NaN/Inf) — training diverged (try a smaller learning rate)"),
        );
    }
    // O backward percorre o grafo inteiro em Rust: num modelo grande segura o escalonador tanto
    // como um matmul. Trabalho ≈ nº total de elementos no grafo (`ag::graph_numel`, uma passagem
    // topológica barata); acima do limiar corre fora do token (`conc::heavy`). Seguro pela regra
    // de `blocking`: os `Var` são `Rc` desta tarefa e os backward dos nós são closures Rust, que
    // nunca chamam o interpretador.
    crate::conc::heavy(ag::graph_numel(loss), || ag::backward(loss));
    gpu_fault_check()?;
    Ok(Value::Nil)
}
/// Extrai uma lista de parâmetros `Var` do primeiro argumento (para os optimizers).
fn arg_param_list(args: &[Value], what: &str) -> Result<Vec<Var>, String> {
    match args.first() {
        Some(Value::List(xs)) => {
            let mut p = Vec::new();
            for item in xs.borrow().iter() {
                match item {
                    Value::Object { data, .. } if data.downcast_ref::<Var>().is_some() => {
                        p.push(data.downcast_ref::<Var>().unwrap().clone());
                    }
                    _ => return Err(format!("{}: {what} params must be a list of Var", Code::E0531.as_str())),
                }
            }
            Ok(p)
        }
        _ => Err(format!("{}: {what} expects a list of params", Code::E0533.as_str())),
    }
}

fn nn_sgd(args: &[Value]) -> Result<Value, String> {
    let params = arg_param_list(args, "sgd")?;
    let lr = as_float(args, 1, "sgd")?;
    Ok(obj("Sgd", ayize_stdlib::optim::Sgd::new(params, lr)))
}

fn nn_adam(args: &[Value]) -> Result<Value, String> {
    let params = arg_param_list(args, "adam")?;
    let lr = as_float(args, 1, "adam")?;
    Ok(obj("Adam", std::cell::RefCell::new(ayize_stdlib::optim::Adam::new(params, lr))))
}

/// O `k` de `tril`/`triu` (a diagonal; omisso, 0).
fn tri_k(args: &[Value], what: &str) -> Result<i64, String> {
    match args {
        [] => Ok(0),
        [Value::Int(k)] => Ok(*k),
        [other] => Err(crate::codes::err(Code::E0531, format!("{what}: the diagonal `k` is an int, got {}", crate::value::type_name(other)))),
        _ => Err(crate::codes::err(Code::E0533, format!("{what} takes at most 1 argument (k), got {}", args.len()))),
    }
}

/// Os argumentos de `cat`/`stack`: a lista e o eixo, por posição ou `axis:`, obrigatório e >= 0.
fn list_and_axis(args: &[Value], what: &str) -> Result<(Vec<Value>, usize), String> {
    let (pos, kw) = extract_kwargs(args);
    kw_check(&kw, &["axis"], what)?;
    let items = match pos.first() {
        Some(Value::List(xs)) => xs.borrow().to_vec(),
        Some(other) => return Err(crate::codes::err(Code::E0531, format!("{what} expects a list, got {}", crate::value::type_name(other)))),
        None => return Err(crate::codes::err(Code::E0533, format!("{what} expects a list and an axis, as in {what}([a, b], axis: 0)"))),
    };
    let axis = match (pos.get(1), kw.get("axis")) {
        (Some(_), Some(_)) => return Err(crate::codes::err(Code::E0533, format!("{what}: the axis is given twice"))),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return Err(crate::codes::err(Code::E0533, format!("{what} needs an axis, as in {what}([a, b], axis: 0)"))),
    };
    let axis = match axis {
        Value::Int(n) => usize::try_from(*n).map_err(|_| crate::codes::err(Code::E0562, format!("{what}: the axis is >= 0, got {n} (there are no negative axes)")))?,
        other => return Err(crate::codes::err(Code::E0531, format!("{what}: the axis is an int, got {}", crate::value::type_name(other)))),
    };
    if pos.len() > 2 {
        return Err(crate::codes::err(Code::E0533, format!("{what} takes a list and an axis, got {} arguments", pos.len())));
    }
    Ok((items, axis))
}

/// Os objectos `T` de uma lista (`Tensor` ou `Var`), ou E0531 com a posição do que não é.
fn objects_of<'a, T: 'static>(items: &'a [Value], ty: &str, what: &str) -> Result<Vec<&'a T>, String> {
    items
        .iter()
        .enumerate()
        .map(|(i, v)| match v {
            Value::Object { data, .. } => data.downcast_ref::<T>(),
            _ => None,
        }
        .ok_or_else(|| crate::codes::err(Code::E0531, format!("{what}: item {i} is a {}, not a {ty}", crate::value::type_name(&items[i])))))
        .collect()
}

/// `linalg.cat(ts, axis)`: junta tensores num eixo que existe (AEP-0047).
fn la_cat(args: &[Value]) -> Result<Value, String> {
    let (items, axis) = list_and_axis(args, "linalg.cat")?;
    let ts = objects_of::<ayize_stdlib::linalg::Tensor>(&items, "Tensor", "linalg.cat")?;
    ayize_stdlib::linalg::cat(&ts, axis).map(|t| obj("Tensor", t))
}

/// `linalg.stack(ts, axis)`: empilha tensores da mesma forma num eixo novo.
fn la_stack(args: &[Value]) -> Result<Value, String> {
    let (items, axis) = list_and_axis(args, "linalg.stack")?;
    let ts = objects_of::<ayize_stdlib::linalg::Tensor>(&items, "Tensor", "linalg.stack")?;
    ayize_stdlib::linalg::stack(&ts, axis).map(|t| obj("Tensor", t))
}

/// `nn.stack(vs, axis)`: o `stack` diferenciável.
fn nn_stack(args: &[Value]) -> Result<Value, String> {
    let (items, axis) = list_and_axis(args, "nn.stack")?;
    let vs: Vec<Var> = objects_of::<Var>(&items, "Var", "nn.stack")?.into_iter().cloned().collect();
    ag::stack_axis(&vs, axis).map(|v| obj("Var", v))
}

/// `linalg.tril(n, k)` / `linalg.triu(n, k)`: a máscara `n × n` (a causal é `linalg.tril(T)`).
fn la_tri(args: &[Value], lower: bool) -> Result<Value, String> {
    let what = if lower { "linalg.tril" } else { "linalg.triu" };
    let n = match args.first() {
        Some(Value::Int(n)) if *n >= 0 => *n as usize,
        Some(Value::Int(n)) => return Err(crate::codes::err(Code::E0562, format!("{what}: the size is >= 0, got {n}"))),
        Some(other) => return Err(crate::codes::err(Code::E0531, format!("{what}: the size is an int, got {}", crate::value::type_name(other)))),
        None => return Err(crate::codes::err(Code::E0533, format!("{what} expects a size, as in {what}(4)"))),
    };
    if n > 46_340 {
        return Err(crate::codes::err(Code::E0534, format!("{what}({n}) would have {} elements", n as u128 * n as u128)));
    }
    let k = tri_k(&args[1..], what)?;
    Ok(obj("Tensor", ayize_stdlib::linalg::tri_mask(n, k, lower)))
}

fn la_tril(args: &[Value]) -> Result<Value, String> {
    la_tri(args, true)
}

fn la_triu(args: &[Value]) -> Result<Value, String> {
    la_tri(args, false)
}

fn var_method(v: &Var, method: &str, _args: &[Value]) -> Result<Value, String> {
    match method {
        "value" => { let t = v.value(); gpu_fault_check()?; Ok(obj("Tensor", t)) }
        "grad"  => { let t = v.grad(); gpu_fault_check()?; Ok(obj("Tensor", t)) }
        "zero_grad" => { v.zero_grad(); Ok(Value::Nil) }
        // AEP-0045 F1: substituir o valor (mesma forma) e contar os elementos
        "set_value" => {
            let t = arg_tensor(_args, 0, "set_value")?;
            if t.shape != v.shape() {
                return Err(crate::codes::err(
                    Code::E0562,
                    format!("set_value: the new value has shape {:?}, but the Var has shape {:?}", t.shape, v.shape()),
                ));
            }
            v.set_value(t.clone());
            v.zero_grad();
            Ok(Value::Nil)
        }
        "numel" => Ok(Value::Int(v.shape().iter().product::<usize>() as i64)),
        // shape(), to_list() — delegam ao tensor de valores
        "shape" => {
            let t = v.value();
            let shape: Vec<Value> = t.shape.iter().map(|d| Value::Int(*d as i64)).collect();
            Ok(Value::list(shape))
        }
        "to_list" => {
            let t = v.value();
            Ok(Value::list(
                t.data.iter().map(|f| Value::Float(*f)).collect()
            ))
        }
        "tril" => Ok(obj("Var", ag::tri_keep(v, tri_k(_args, "tril")?, true)?)),
        "triu" => Ok(obj("Var", ag::tri_keep(v, tri_k(_args, "triu")?, false)?)),
        "dtype" => Ok(Value::Str(Rc::new("f64".to_string()))),
        other => Err(crate::codes::err(Code::E0542,
            format!("Var has no method `{other}` (try value/grad/shape/to_list/zero_grad/set_value/numel/tril/triu/dtype)"))),
    }
}

fn sgd_method(o: &ayize_stdlib::optim::Sgd, method: &str, _args: &[Value]) -> Result<Value, String> {
    match method {
        "step" => {
            // O(parâmetros): fora do token do escalonador num modelo grande (`conc::heavy`).
            crate::conc::heavy(o.numel(), || o.step());
            Ok(Value::Nil)
        }
        "zero_grad" => {
            o.zero_grad();
            Ok(Value::Nil)
        }
        _ => Err(format!("Sgd has no method `{method}`")),
    }
}

fn adam_method(
    cell: &std::cell::RefCell<ayize_stdlib::optim::Adam>,
    method: &str,
    _args: &[Value],
) -> Result<Value, String> {
    match method {
        "step" => {
            // Adam tem estado mutável (momentos). Num modelo grande o step é O(parâmetros):
            // fora do token do escalonador acima do limiar (`conc::heavy`).
            let work = cell.borrow().numel();
            crate::conc::heavy(work, || cell.borrow_mut().step());
            Ok(Value::Nil)
        }
        "zero_grad" => {
            cell.borrow().zero_grad();
            Ok(Value::Nil)
        }
        _ => Err(format!("Adam has no method `{method}`")),
    }
}

#[cfg(test)]
mod http_client_tests {
    /// Corre `main` com uma chamada ao cliente HTTP e devolve o erro (as opções inválidas
    /// são erros de programação: abortam com a causa antes de qualquer ligação).
    fn erro(chamada: &str) -> String {
        let src = format!("import http\nfn main() {{\n    {chamada}\n}}\n");
        match crate::conc::run_program(&src, None) {
            Ok(v) => panic!("devia falhar: {chamada} → {}", crate::value::display(&v)),
            Err(e) => e,
        }
    }

    #[test]
    fn opcoes_invalidas_dao_erro_com_causa() {
        let u = "\"http://8.8.8.8/\"";
        for (chamada, esperado) in [
            (format!("http.get({u}, {{\"timout_ms\": 5}})"), "unknown option `timout_ms`"),
            (format!("http.get({u}, {{\"alow_hosts\": [\"x\"]}})"), "unknown option `alow_hosts`"),
            (format!("http.get({u}, {{\"timeout_ms\": \"5\"}})"), "timeout_ms must be an integer >= 1"),
            (format!("http.get({u}, {{\"timeout_ms\": 0}})"), "timeout_ms must be an integer >= 1"),
            (format!("http.get({u}, {{\"headers\": [1]}})"), "opts.headers must be a map"),
            (format!("http.get({u}, {{\"headers\": {{\"X-N\": 1}}}})"), "opts.headers.X-N must be a string"),
            (format!("http.get({u}, [1])"), "opts must be a map"),
            (format!("http.request(\"PUT\", {u}, {{\"body\": \"a\", \"bytes\": [1]}})"), "not both"),
            (format!("http.request(\"PUT\", {u}, {{\"bytes\": [256]}})"), "byte out of range"),
            (format!("http.request(\"PUT\", {u}, {{\"body\": [1]}})"), "use opts.bytes for binary"),
            (format!("http.get({u}, {{\"allow_hosts\": \"127.0.0.1\"}})"), "allow_hosts must be a list"),
            (format!("http.get({u}, {{\"allow_hosts\": [1]}})"), "list of host strings"),
            (format!("http.get({u}, {{\"allow_hosts\": [\"http://svc\"]}})"), "not a URL"),
            (format!("http.get({u}, {{\"allow_hosts\": [\"*.internal\"]}})"), "wildcards are not allowed"),
            (format!("http.get({u}, {{\"body\": \"x\"}})"), "a GET has no body"),
            (format!("http.post({u}, \"x\", {{\"body\": \"y\"}})"), "the body is post's 2nd argument"),
            (format!("http.post({u}, 3)"), "body: string or bytes"),
        ] {
            let e = erro(&chamada);
            assert!(e.contains(esperado), "{chamada}\n  esperava `{esperado}`\n  veio: {e}");
        }
    }

    /// Sem `allow_hosts`, a guarda recusa e a mensagem diz como abrir a excepção.
    #[test]
    fn ssrf_bloqueado_aponta_a_excepcao() {
        let src = "import http\nfn main() { return http.get(\"http://127.0.0.1:9/\") }\n";
        let v = crate::conc::run_program(src, None).unwrap();
        let s = crate::value::display(&v);
        assert!(s.starts_with("Err(") && s.contains("opts.allow_hosts"), "{s}");
    }
}

/// Colunas com o mesmo nome num resultado SQL: `Err`, nunca um mapa com uma coluna a menos.
/// O SQLite, que não precisa de servidor, está em `conformance/85-sql-colunas-repetidas.az`.
#[cfg(all(test, feature = "sql"))]
mod sql_duplicate_columns_tests {
    use super::*;
    use crate::value::display;
    use ayize_stdlib::{postgres::QueryResult, sql_wire::Cell};

    fn nomes(cols: &[&str]) -> Vec<String> {
        cols.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn colunas_repetidas_sao_err_que_sugere_as() {
        let linha = vec![vec![Cell::Int(1), Cell::Int(2)]];
        let e = sql_result_maps(&nomes(&["id", "id"]), &linha).unwrap_err();
        for parte in ["E0534", "`id`", "`AS`", "`rows`"] {
            assert!(e.contains(parte), "falta {parte}; veio: {e}");
        }
        // depende da query e não dos dados: sem linhas também falha.
        assert!(sql_result_maps(&nomes(&["id", "id"]), &[]).is_err());
        // nomes que só diferem em maiúsculas são chaves diferentes: nada se perde.
        assert_eq!(display(&sql_result_maps(&nomes(&["id", "ID"]), &linha).unwrap()), "[{id: 1, ID: 2}]");
        // um INSERT não devolve colunas.
        assert_eq!(display(&sql_result_maps(&[], &[]).unwrap()), "[]");
    }

    #[test]
    fn pipeline_marca_so_o_statement_com_colunas_repetidas() {
        let res = |cols: &[&str], linha: Vec<Cell>| QueryResult {
            columns: nomes(cols),
            rows: vec![linha],
            affected: 1,
            command_tag: "SELECT 1".into(),
            result_sets: 1,
        };
        let v = pipeline_results_to_value(&[
            res(&["id", "id"], vec![Cell::Int(1), Cell::Int(2)]),
            res(&["x"], vec![Cell::Int(3)]),
        ]);
        let s = display(&v);
        assert!(s.starts_with("[{ok: false, command_tag: ERROR: E0534"), "veio: {s}");
        assert!(s.contains("the server did run this statement: SELECT 1), affected: 1, rows: []}"), "veio: {s}");
        assert!(s.ends_with("{ok: true, command_tag: SELECT 1, affected: 1, rows: [{x: 3}]}]"), "veio: {s}");
    }

    #[test]
    fn varios_resultados_num_so_sql_sao_err() {
        let com = |result_sets| QueryResult { result_sets, ..Default::default() };
        assert!(check_single_result(&com(0)).is_ok()); // INSERT, ou query com parâmetros
        assert!(check_single_result(&com(1)).is_ok());
        let e = check_single_result(&com(2)).unwrap_err();
        assert!(e.starts_with("E0534: 2 statements") && e.contains("`pipeline`"), "veio: {e}");
    }

    /// Corre `corpo` com `db` ligado e devolve o que `main` devolve.
    fn corre(ligar: &str, corpo: &str) -> String {
        let src = format!("import sql\nfn main() {{\n    let db = {ligar}?\n    return {corpo}\n}}\n");
        display(&crate::conc::run_program(&src, None).unwrap_or_else(|e| panic!("{corpo}: {e}")))
    }

    fn env(nome: &str, omissao: &str) -> String {
        std::env::var(nome).unwrap_or_else(|_| omissao.into())
    }

    /// Só corre com `AYIZE_MY_HOST` definida, como os testes de integração da stdlib.
    #[test]
    fn integration_mysql_colunas_repetidas() {
        let Ok(host) = std::env::var("AYIZE_MY_HOST") else {
            return;
        };
        let ligar = format!(
            "sql.mysql({{\"host\": \"{host}\", \"port\": \"{}\", \"user\": \"{}\", \"password\": \"{}\", \"database\": \"{}\"}})",
            env("AYIZE_MY_PORT", "3306"),
            env("AYIZE_MY_USER", "root"),
            env("AYIZE_MY_PASSWORD", ""),
            env("AYIZE_MY_DB", ""),
        );
        for q in [
            r#"db.query("SELECT 1 AS id, 2 AS id")"#,
            r#"db.query("SELECT ? AS id, 2 AS id", [1])"#,
            r#"db.query_cursor("SELECT 1 AS id, 2 AS id", [], 1)"#,
        ] {
            let s = corre(&ligar, q);
            assert!(s.starts_with("Err(E0534") && s.contains("`AS`"), "{q}: {s}");
        }
        assert_eq!(corre(&ligar, r#"db.rows("SELECT 1 AS id, 2 AS id")"#), "Ok([[1, 2]])");
        // depois do `Err` a ligação continua utilizável.
        assert_eq!(
            corre(&ligar, r#"[db.query("SELECT 1 AS id, 2 AS id").is_err(), db.query("SELECT 1 AS a, 2 AS b")?]"#),
            "[true, [{a: 1, b: 2}]]"
        );
    }

    /// Só corre com `AYIZE_PG_HOST` definida, como os testes de integração da stdlib.
    #[test]
    fn integration_postgres_colunas_repetidas() {
        let Ok(host) = std::env::var("AYIZE_PG_HOST") else {
            return;
        };
        let ligar = format!(
            "sql.postgres({{\"host\": \"{host}\", \"port\": \"{}\", \"user\": \"{}\", \"password\": \"{}\", \"database\": \"{}\"}})",
            env("AYIZE_PG_PORT", "5432"),
            env("AYIZE_PG_USER", "postgres"),
            env("AYIZE_PG_PASSWORD", ""),
            env("AYIZE_PG_DB", &env("AYIZE_PG_USER", "postgres")),
        );
        for q in [
            r#"db.query("SELECT 1 AS id, 2 AS id")"#,
            r#"db.query("SELECT 1 AS id, 2 AS id WHERE $1 = 'a'", ["a"])"#,
            // sem `AS`, o Postgres chama `?column?` às duas.
            r#"db.query("SELECT 1, 2")"#,
        ] {
            let s = corre(&ligar, q);
            assert!(s.starts_with("Err(E0534") && s.contains("`AS`"), "{q}: {s}");
        }
        assert_eq!(corre(&ligar, r#"db.rows("SELECT 1 AS id, 2 AS id")"#), "Ok([[1, 2]])");
        // vários SELECT num só SQL: antes, as linhas vinham todas com os nomes do último.
        for q in [
            r#"db.query("SELECT 1 AS a; SELECT 2 AS b")"#,
            r#"db.rows("SELECT 1 AS a; SELECT 2 AS b")"#,
            r#"db.query("SELECT 1 AS id, 2 AS id; SELECT 3 AS x")"#,
            r#"db.query("SELECT 1 AS a WHERE false; SELECT 2 AS b")"#,
        ] {
            let s = corre(&ligar, q);
            assert!(s.starts_with("Err(E0534: 2 statements") && s.contains("`pipeline`"), "{q}: {s}");
        }
        assert_eq!(corre(&ligar, r#"db.query("SET search_path = public; SELECT 2 AS b")"#), "Ok([{b: 2}])");
        assert_eq!(corre(&ligar, r#"db.exec("SELECT 1; SELECT 2; CREATE TEMP TABLE z (a int); INSERT INTO z VALUES (1), (2)")"#), "Ok(2)");
        let s = corre(&ligar, r#"db.pipeline(["SELECT 1 AS id, 2 AS id", "SELECT 3 AS x"])"#);
        assert!(s.starts_with("Ok([{ok: false, command_tag: ERROR: E0534"), "veio: {s}");
        assert!(s.ends_with("{ok: true, command_tag: SELECT 1, affected: 1, rows: [{x: 3}]}])"), "veio: {s}");
    }
}
