//! Os nomes de tipo que existem sem declaração. Vivem aqui porque a sema (que recusa nomes
//! desconhecidos) e o interpretador (que verifica valores) têm de concordar na mesma lista.

/// Tipos da linguagem que se escrevem como um nome.
pub const PRIMITIVES: &[&str] = &[
    "int", "float", "string", "str", "bytes", "char", "bool", "nil", "any", "map", "dict", "tuple", "function",
    "Result", "decimal", "i8", "i16", "i32", "u8", "u16", "u32", "u64", "f32",
];

/// Elementos de `tensor<T>`: dtypes, que só existem dentro de um tensor.
pub const DTYPES: &[&str] = &[
    "f64", "f32", "f16", "bf16", "i64", "i32", "i16", "i8", "u64", "u32", "u16", "u8",
];

/// Kinds dos objectos opacos da stdlib (`Value::Object`): um nome destes numa anotação
/// (`fn f(df: Frame)`) é verificado pelo kind do objecto. Um `struct`/`type` homónimo
/// declarado no módulo tem precedência (é resolvido primeiro). O teste
/// `stdlib_objects_cobre_os_kinds_da_ponte` garante que a lista não fica para trás.
pub const STDLIB_OBJECTS: &[&str] = &[
    "Adam", "AdamW", "Agent", "AgentTool", "Args", "Bpe", "BytesBuilder", "BytesReader", "CharTokenizer", "ChatSession", "Classifier",
    "Column", "Complex", "Context", "Dataset", "Deque", "DlCapsule", "Duration", "Error", "Expectation",
    "FfiBuffer", "FfiLib", "FfiPtr",
    "Frame", "Gen", "Gpt", "Heap", "HfBpe", "Image", "Instant", "Iter", "KemPublic", "KemSecret", "KnowledgeBase",
    "KvAttention", "Lazy", "LazyColumn", "LazyRolling", "Llama", "Loader", "Matrix", "MpiTransport", "MyConn", "PgConn",
    "Plot", "ProcessHandle", "Prompt", "Q4Tensor", "QTensor", "Queue", "RagChat", "Regex", "Rng", "Rolling", "Router", "Scope",
    "SealKey", "Sgd", "SharedSecret", "SignSecret", "Spm", "SqliteDb", "Stopwatch", "Task", "TcpListener", "TcpStream",
    "TcpTransport", "Tensor", "Timestamp", "TypeInfo", "UdpSocket", "Var", "VerifyKey",
];

/// Os objectos com um segredo: não se imprimem, não se serializam, e comparam-se com `crypto.equal`.
pub fn is_secret(name: &str) -> bool {
    matches!(name, "SealKey" | "KemSecret" | "SharedSecret" | "SignSecret")
}

/// Structs devolvidos pela stdlib (`make_struct`): verificados pelo nome do tipo.
pub const STDLIB_STRUCTS: &[&str] = &[
    "CheckpointInfo", "Example", "FullConfig", "LoRAConfig", "ModelCase", "ShellResult", "TrainConfig",
    "TrainResult",
];

