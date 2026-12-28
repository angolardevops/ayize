//! A tabela do `train` (AEP-0053): as chaves do bloco, o que cada modelo aceita em `data` e o texto
//! dos erros.
//!
//! Vive aqui porque três crates precisam dela e nenhum depende dos outros: a análise (`ayize check`),
//! a execução e o editor. Com uma cópia em cada um, o `check` e o programa a correr acabavam a dizer
//! coisas diferentes do mesmo erro.

use crate::similar::closest;

/// As chaves do bloco, pela ordem em que a doc as apresenta. Não são palavras reservadas.
pub const KEYS: [&str; 8] = ["from", "method", "data", "epochs", "steps", "lr", "seed", "val"];

/// Os campos do `TrainResult`, sempre os mesmos.
pub const RESULT_FIELDS: [&str; 8] =
    ["loss", "first_loss", "final_loss", "steps", "epochs", "accuracy", "val_loss", "val_accuracy"];

/// Os modelos que se treinam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Gpt,
    Llama,
    Classifier,
}

impl Model {
    pub const ALL: [Model; 3] = [Model::Gpt, Model::Llama, Model::Classifier];

    /// O nome do tipo na Ayize.
    pub fn name(self) -> &'static str {
        match self {
            Model::Gpt => "Gpt",
            Model::Llama => "Llama",
            Model::Classifier => "Classifier",
        }
    }

    pub fn from_name(name: &str) -> Option<Model> {
        Model::ALL.into_iter().find(|m| m.name() == name)
    }

    /// E0531 se os dados desta forma não servem a este modelo.
    pub fn accepts(self, key: &str, shape: Shape) -> Result<(), String> {
        let why = match (self, shape) {
            (Model::Gpt | Model::Llama, Shape::Token | Shape::Pair) | (Model::Classifier, Shape::Label) => {
                return Ok(());
            }
            (Model::Gpt | Model::Llama, Shape::Label) => format!(
                "labels are for a Classifier; a {} takes (prompt, response) pairs, or a list of token ids",
                self.name()
            ),
            (Model::Classifier, Shape::Pair) => "(prompt, response) pairs are for a Gpt or a Llama; a \
                                                 Classifier takes (ids, label) pairs"
                .to_string(),
            (Model::Classifier, Shape::Token) => {
                "a list of token ids is for a Gpt or a Llama; a Classifier takes (ids, label) pairs".to_string()
            }
            (_, Shape::Text) => text_needs_encoding(),
        };
        Err(format!("`{key}`: {why}"))
    }
}

/// A forma de um elemento de `data` ou de `val`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Um id: os dados são um corpus.
    Token,
    /// (prompt, resposta).
    Pair,
    /// (ids, rótulo).
    Label,
    /// Texto por codificar.
    Text,
}

impl Shape {
    pub fn describe(self) -> &'static str {
        match self {
            Shape::Token => "a token id",
            Shape::Pair => "a (prompt, response) pair",
            Shape::Label => "an (ids, label) pair",
            Shape::Text => "text",
        }
    }
}

fn text_needs_encoding() -> String {
    "training takes token ids, not text: encode it first with `tok.encode(...)`".to_string()
}

/// E0531: um elemento com outra forma que o primeiro.
pub fn mixed_shapes(key: &str, i: usize, first: Shape, found: Shape) -> String {
    format!(
        "`{key}`: item {i} is {}, but item 0 is {}: every item must have the same shape",
        found.describe(),
        first.describe()
    )
}

/// E0581.
pub fn unknown_key(key: &str) -> String {
    match closest(key, KEYS) {
        Some(k) => format!("`{key}` is not a training option: did you mean `{k}`?"),
        None => format!("`{key}` is not a training option (options: {})", KEYS.join(", ")),
    }
}

/// E0541.
pub fn unknown_result_field(field: &str) -> String {
    match closest(field, RESULT_FIELDS) {
        Some(k) => format!("`TrainResult` has no field `{field}`: did you mean `{k}`?"),
        None => format!("`TrainResult` has no field `{field}` (fields: {})", RESULT_FIELDS.join(", ")),
    }
}

/// E0533.
pub const MISSING_DATA: &str = "missing `data`";
/// E0533.
pub const MISSING_BUDGET: &str =
    "missing `epochs` or `steps`: `epochs` counts passes over the data, `steps` counts optimizer steps";
/// E0581.
pub const BOTH_BUDGETS: &str = "`epochs` and `steps` are both given: keep only one";
/// E0531.
pub const FROM_IS_A_PATH: &str =
    "`from` takes a model, not a path: load it first, `from: gpt.load(path, ...)?`";
/// E0533: a forma antiga, `m.train(ids, steps, lr)`, ou outra com argumentos a mais.
pub const POSITIONAL: &str = "takes `(data, config)`, with a TrainConfig, or named options: write \
    `train m { data: ..., steps: ..., lr: ... }`";

/// E0534: `from` e `method` num modelo que não é da biblioteca.
pub fn only_builtin(key: &str) -> String {
    let instead = match key {
        "from" => "to start from other weights, load them first with the model's `load`",
        _ => "how it trains is up to its `train`",
    };
    format!("`{key}` is only for a Gpt, a Llama or a Classifier: {instead}")
}

/// E0534.
pub const NO_LORA_IN_LLAMA: &str =
    "LoRA is not available for a Llama: use `method: gpt.full()`, or leave `method` out";

/// E0531.
pub fn from_other_model(target: Model, found: &str) -> String {
    format!("`from` must be a {}, like the model being trained, got a {found}", target.name())
}

/// E0534 se a taxa não é finita e > 0. Com uma negativa o Adam SOBE a loss, com zero não treina, e
/// com `nan` ou `inf` estraga os pesos.
pub fn check_lr(lr: f64) -> Result<(), String> {
    if lr.is_finite() && lr > 0.0 {
        return Ok(());
    }
    Err(format!("`lr` must be a finite number > 0, got {lr}: try a small value such as 0.01"))
}

/// E0534 se `epochs` ou `steps` não é > 0.
pub fn check_count(key: &str, n: i64) -> Result<(), String> {
    if n > 0 { Ok(()) } else { Err(format!("`{key}` must be > 0, got {n}")) }
}

/// E0534 se a semente é negativa.
pub fn check_seed(n: i64) -> Result<(), String> {
    if n >= 0 { Ok(()) } else { Err(format!("`seed` must be >= 0, got {n}")) }
}
