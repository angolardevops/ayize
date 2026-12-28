//! Gravar e ler pesos (AEP-0069 §5 e §6): `save`, `load` e `config` dos modelos da biblioteca, e
//! `checkpoint.save_tensors` e `checkpoint.load_tensors` para os de um programa.
//!
//! PORQUÊ num sítio só: os três modelos gravam o mesmo ficheiro *safetensors*, com a arquitectura nos
//! metadados, e recusam um ficheiro de outra pela mesma regra. As formas dos tensores não chegam para isso:
//! o número de cabeças não aparece em nenhuma, e um modelo com outro número lia os pesos e dava outras
//! respostas sem avisar.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ayize_stdlib::autograd::Var;
use ayize_stdlib::checkpoint::{self, Metadata};
use ayize_stdlib::gpt::{Classifier, Gpt, Llama};
use ayize_stdlib::json::{self, Json};
use ayize_stdlib::linalg::Tensor;

use crate::codes::{err, Code};
use crate::value::{type_name, OrderedMap, Value};

type Named = HashMap<String, Tensor>;

/// O que um modelo da biblioteca precisa de ter para se gravar e ler.
pub(crate) trait Weights {
    const NAME: &'static str;
    /// Os argumentos do construtor, sem a `seed`: os pesos gravados já não dependem dela.
    fn config(&self) -> Vec<(&'static str, usize)>;
    /// Todos os pesos, com os adaptadores LoRA se os houver.
    fn tensors(&self) -> Vec<(String, Tensor)>;
    /// Os pesos sem os adaptadores: os que um ficheiro tem de trazer.
    fn required(&self) -> Vec<(String, Tensor)>;
    /// Escreve os pesos, já conferidos com o `required`. Ou muda tudo, ou nada.
    fn write(&self, map: &Named, path: &str) -> Result<(), String>;
}

impl Weights for Gpt {
    const NAME: &'static str = "Gpt";

    fn config(&self) -> Vec<(&'static str, usize)> {
        vec![
            ("vocab_size", self.vocab),
            ("seq_len", self.block_size),
            ("embedding_dim", self.d),
            ("hidden_dim", self.hidden()),
            ("heads", self.heads),
            ("layers", self.n_layers),
        ]
    }

    fn tensors(&self) -> Vec<(String, Tensor)> {
        let mut s = self.state();
        s.extend(self.lora_state());
        s
    }

    fn required(&self) -> Vec<(String, Tensor)> {
        self.state()
    }

    /// Os adaptadores LoRA do ficheiro restauram-se se o LoRA estiver activo neste modelo; se não
    /// estiver, é `Err`: ignorá-los em silêncio produzia o modelo base a fazer-se passar pelo afinado.
    fn write(&self, map: &Named, path: &str) -> Result<(), String> {
        if map.keys().any(|k| k.starts_with("lora.")) {
            if !self.lora_active() {
                return Err(err(
                    Code::E0562,
                    format!(
                        "'{path}' contains LoRA adapters but LoRA is not active on this model — create the model, \
                         call .lora(rank) and then .load(path)"
                    ),
                ));
            }
            self.load_lora_state(map).map_err(|e| err(Code::E0562, e))?;
        }
        self.load_state(map);
        Ok(())
    }
}

impl Weights for Llama {
    const NAME: &'static str = "Llama";

    fn config(&self) -> Vec<(&'static str, usize)> {
        vec![
            ("vocab", self.vocab),
            ("d", self.d),
            ("block_size", self.block_size),
            ("hidden", self.hidden()),
            ("n_heads", self.n_heads),
            ("n_kv_heads", self.n_kv_heads),
            ("n_layers", self.n_layers()),
        ]
    }

    fn tensors(&self) -> Vec<(String, Tensor)> {
        self.state()
    }

    fn required(&self) -> Vec<(String, Tensor)> {
        self.state()
    }

    fn write(&self, map: &Named, _path: &str) -> Result<(), String> {
        self.load_state(map);
        Ok(())
    }
}

impl Weights for Classifier {
    const NAME: &'static str = "Classifier";

    fn config(&self) -> Vec<(&'static str, usize)> {
        let mut c = Weights::config(self.body());
        c.push(("num_classes", self.num_classes));
        c
    }

    fn tensors(&self) -> Vec<(String, Tensor)> {
        let mut s = self.state();
        s.extend(self.body().lora_state());
        s
    }

    fn required(&self) -> Vec<(String, Tensor)> {
        self.state()
    }

    /// Um classificador não tem um método para activar o LoRA antes de ler: fica com o do ficheiro.
    fn write(&self, map: &Named, _path: &str) -> Result<(), String> {
        self.load_state(map).map_err(|e| err(Code::E0562, e))
    }
}

/// `m.config()`: os argumentos do construtor.
pub(crate) fn config<M: Weights>(m: &M) -> Value {
    let entries = m.config().into_iter().map(|(k, n)| (k.to_string(), Value::Int(n as i64)));
    map_value(entries)
}

fn config_json<M: Weights>(m: &M) -> String {
    json::to_string(&Json::Object(m.config().into_iter().map(|(k, n)| (k.to_string(), Json::Int(n as i64))).collect()))
}

/// `m.save(path)`: os pesos em `f64`, sem perda, com a arquitectura nos metadados.
pub(crate) fn save<M: Weights>(m: &M, path: &str) -> Result<Value, String> {
    let meta = vec![("model".to_string(), M::NAME.to_string()), ("config".to_string(), config_json(m))];
    write_file(path, &checkpoint::save_state_with(&m.tensors(), &meta, "f64")?)
}

/// `m.load(path)`: valida tudo antes de escrever o primeiro peso.
pub(crate) fn load<M: Weights>(m: &M, path: &str) -> Result<Value, String> {
    let (tensors, meta) = read_file(path)?;
    same_architecture(m, &meta, path)?;
    let map: Named = tensors.into_iter().collect();
    for (name, expected) in m.required() {
        match map.get(&name) {
            Some(loaded) if loaded.shape != expected.shape => {
                return Err(err(
                    Code::E0562,
                    format!("shape mismatch for `{name}`: file has {:?}, model expects {:?}", loaded.shape, expected.shape),
                ));
            }
            Some(_) => {}
            None => return Err(err(Code::E0562, format!("weights file is missing tensor `{name}`"))),
        }
    }
    m.write(&map, path)?;
    Ok(Value::Nil)
}

/// E0562 se o ficheiro diz que é de outro modelo, ou do mesmo com outro tamanho. Um ficheiro sem estes
/// metadados (gravado por outra ferramenta) confere-se só pelas formas dos tensores.
fn same_architecture<M: Weights>(m: &M, meta: &Metadata, path: &str) -> Result<(), String> {
    let get = |key: &str| meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let Some(model) = get("model").filter(|n| [Gpt::NAME, Llama::NAME, Classifier::NAME].contains(n)) else {
        return Ok(());
    };
    if model != M::NAME {
        return Err(err(Code::E0562, format!("'{path}' holds the weights of a {model}, and this model is a {}", M::NAME)));
    }
    let Some(config) = get("config") else { return Ok(()) };
    let config = json::parse(config).map_err(|e| err(Code::E0563, format!("'{path}': invalid `config`: {e}")))?;
    let differs = |(key, here): (&'static str, usize)| match config.get(key) {
        Some(Json::Int(n)) if *n == here as i64 => None,
        Some(Json::Int(n)) => Some(format!("`{key}` is {n} in the file and {here} in this model")),
        _ => Some(format!("the file does not say its `{key}`")),
    };
    let problems: Vec<String> = m.config().into_iter().filter_map(differs).collect();
    if problems.is_empty() {
        return Ok(());
    }
    Err(err(Code::E0562, format!("'{path}' is a {} with another architecture: {}", M::NAME, problems.join("; "))))
}

// ── `checkpoint.save_tensors` e `checkpoint.load_tensors` ──

/// `checkpoint.save_tensors(path, tensors, meta: {}, dtype: "f64")` → `Result<(), string>`. Um `Var` grava
/// o valor, sem o gradiente.
pub(crate) fn save_tensors(args: &[Value]) -> Result<Value, String> {
    const WHAT: &str = "checkpoint.save_tensors";
    let named = crate::modules::named_args(args, &["path", "tensors", "meta", "dtype"], WHAT)?;
    let path = text(named.get("path"), "path", WHAT)?;
    let Some(tensors) = named.get("tensors") else {
        return Err(err(Code::E0533, format!("{WHAT}: missing `tensors`")));
    };
    let tensors = entries(tensors, "tensors", "map<string, Tensor | Var>", WHAT)?;
    let tensors: Vec<(String, Tensor)> = tensors
        .into_iter()
        .map(|(name, v)| match tensor_of(&v) {
            Some(t) => Ok((name, t)),
            None => Err(err(Code::E0531, format!("{WHAT}: `{name}` must be a Tensor or a Var, got {}", type_name(&v)))),
        })
        .collect::<Result<_, _>>()?;
    let meta = match named.get("meta") {
        None => Vec::new(),
        Some(m) => entries(m, "meta", "map<string, string>", WHAT)?
            .into_iter()
            .map(|(k, v)| match v {
                Value::Str(s) => Ok((k, s.as_str().to_string())),
                v => Err(err(Code::E0531, format!("{WHAT}: `meta.{k}` must be a string, got {}", type_name(&v)))),
            })
            .collect::<Result<_, _>>()?,
    };
    let dtype = match named.get("dtype") {
        None => "f64",
        d => text(d, "dtype", WHAT)?,
    };
    if !checkpoint::DTYPES.contains(&dtype) {
        return Err(err(Code::E0562, format!("{WHAT}: unknown dtype `{dtype}` (expected {})", checkpoint::DTYPES.join(", "))));
    }
    Ok(result(checkpoint::save_state_with(&tensors, &meta, dtype).and_then(|bytes| write_file(path, &bytes))))
}

/// `checkpoint.load_tensors(path)` → `Result<(map<string, Tensor>, map<string, string>), string>`, os dois
/// pela ordem do ficheiro.
pub(crate) fn load_tensors(args: &[Value]) -> Result<Value, String> {
    const WHAT: &str = "checkpoint.load_tensors";
    let named = crate::modules::named_args(args, &["path"], WHAT)?;
    let path = text(named.get("path"), "path", WHAT)?;
    Ok(result(read_file(path).map(|(tensors, meta)| {
        let tensor = |t: Tensor| Value::Object { type_name: Rc::new("Tensor".into()), data: Rc::new(t) };
        let tensors = map_value(tensors.into_iter().map(|(k, t)| (k, tensor(t))));
        let meta = map_value(meta.into_iter().map(|(k, v)| (k, Value::Str(Rc::new(v)))));
        Value::Tuple(Rc::new(vec![tensors, meta]))
    })))
}

fn result(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => Value::Result(true, Rc::new(v)),
        Err(e) => Value::Result(false, Rc::new(Value::Str(Rc::new(e)))),
    }
}

fn map_value(entries: impl Iterator<Item = (String, Value)>) -> Value {
    Value::Map(Rc::new(RefCell::new(entries.collect::<OrderedMap<Value>>())))
}

fn text<'a>(v: Option<&'a Value>, key: &str, what: &str) -> Result<&'a str, String> {
    match v {
        Some(Value::Str(s)) => Ok(s.as_str()),
        Some(v) => Err(err(Code::E0531, format!("{what}: `{key}` must be a string, got {}", type_name(v)))),
        None => Err(err(Code::E0533, format!("{what}: missing `{key}`"))),
    }
}

fn entries(v: &Value, key: &str, want: &str, what: &str) -> Result<Vec<(String, Value)>, String> {
    match v {
        Value::Map(m) => Ok(m.borrow().iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        v => Err(err(Code::E0531, format!("{what}: `{key}` must be a {want}, got {}", type_name(v)))),
    }
}

fn tensor_of(v: &Value) -> Option<Tensor> {
    let Value::Object { data, .. } = v else { return None };
    data.downcast_ref::<Tensor>().cloned().or_else(|| data.downcast_ref::<Var>().map(Var::value))
}

/// Atómico: um crash a meio não deixa um ficheiro truncado.
fn write_file(path: &str, bytes: &[u8]) -> Result<Value, String> {
    ayize_stdlib::io::atomic_write(std::path::Path::new(path), bytes)
        .map_err(|e| err(Code::E0536, format!("could not write '{path}': {e}")))?;
    Ok(Value::Nil)
}

fn read_file(path: &str) -> Result<(Vec<(String, Tensor)>, Metadata), String> {
    let bytes = std::fs::read(path).map_err(|e| err(Code::E0536, format!("could not read '{path}': {e}")))?;
    checkpoint::load_state_with(&bytes).map_err(crate::modules::ckpt_err)
}
