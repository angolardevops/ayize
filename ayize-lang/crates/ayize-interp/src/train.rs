//! A ponte do `train` (AEP-0053): lê a configuração e corre o treino do núcleo.
//!
//! O bloco `train m { ... }` e o método `m.train(data: ..., ...)` chegam aqui os dois, para os três
//! modelos. Antes cada modelo lia a sua configuração, com chaves e erros diferentes. O texto dos
//! erros é o de [`ayize_parser::train`], o mesmo do `ayize check`.

use crate::codes::{err, Code};
use crate::modules::{dataset_items, extract_kwargs, make_struct};
use crate::value::{type_name, Value};
use ayize_parser::train::{self as table, Model, Shape};
use ayize_stdlib::gpt::train::{Budget, Config, Examples, Learner, Method, DEFAULT_SEED};
use ayize_stdlib::gpt::{Classifier, Gpt, Llama, LoraSpec};
use std::collections::HashMap;

type Named = HashMap<String, Value>;

/// Prefixa a mensagem da tabela com quem chamou, e dá-lhe o código.
fn fail(code: Code, ctx: &str) -> impl Fn(String) -> String + '_ {
    move |msg| err(code, format!("{ctx}: {msg}"))
}

fn model_of(m: &Learner) -> Model {
    match m {
        Learner::Gpt(_) => Model::Gpt,
        Learner::Llama(_) => Model::Llama,
        Learner::Classifier(_) => Model::Classifier,
    }
}

/// Os passos ou as épocas, e só um deles.
fn budget_of(kw: &Named, ctx: &str) -> Result<Budget, String> {
    match (count(kw, "epochs", ctx)?, count(kw, "steps", ctx)?) {
        (Some(_), Some(_)) => Err(fail(Code::E0581, ctx)(table::BOTH_BUDGETS.into())),
        (Some(n), None) => Ok(Budget::Epochs(n)),
        (None, Some(n)) => Ok(Budget::Steps(n)),
        (None, None) => Err(fail(Code::E0533, ctx)(table::MISSING_BUDGET.into())),
    }
}

/// A taxa, se vier escrita.
fn lr_of(kw: &Named, ctx: &str) -> Result<Option<f64>, String> {
    let lr = float(kw, "lr", ctx)?;
    lr.map_or(Ok(()), table::check_lr)
        .map_err(fail(Code::E0534, ctx))?;
    Ok(lr)
}

fn seed_of(kw: &Named, ctx: &str) -> Result<u64, String> {
    kw.get("seed").map_or(Ok(DEFAULT_SEED), |v| seed(v, ctx))
}

/// O E0581 de uma opção que não existe.
fn known_keys(kw: &Named, ctx: &str) -> Result<(), String> {
    match kw
        .keys()
        .filter(|k| !table::KEYS.contains(&k.as_str()))
        .min()
    {
        Some(k) => Err(fail(Code::E0581, ctx)(table::unknown_key(k))),
        None => Ok(()),
    }
}

/// Os `data` e o `TrainConfig` de um `train` sobre um modelo que não é da biblioteca (AEP-0069). A forma
/// dos dados é com o modelo, que é quem a conhece.
pub(crate) fn own_model(config: &Value, ctx: &str) -> Result<(Value, Value), String> {
    let (_, mut kw) = extract_kwargs(std::slice::from_ref(config));
    known_keys(&kw, ctx)?;
    if let Some(k) = ["from", "method"].into_iter().find(|k| kw.contains_key(*k)) {
        return Err(fail(Code::E0534, ctx)(table::only_builtin(k)));
    }
    let data = kw
        .remove("data")
        .ok_or_else(|| fail(Code::E0533, ctx)(table::MISSING_DATA.into()))?;
    let fields = config_fields(&kw, ctx)?;
    Ok((data, make_struct("TrainConfig", fields)))
}

fn config_fields(kw: &Named, ctx: &str) -> Result<Vec<(&'static str, Value)>, String> {
    let (epochs, steps) = match budget_of(kw, ctx)? {
        Budget::Epochs(n) => (Value::Int(n as i64), Value::Nil),
        Budget::Steps(n) => (Value::Nil, Value::Int(n as i64)),
    };
    Ok(vec![
        ("steps", steps),
        ("epochs", epochs),
        ("lr", lr_of(kw, ctx)?.map_or(Value::Nil, Value::Float)),
        ("seed", Value::Int(seed_of(kw, ctx)? as i64)),
        ("val", kw.get("val").cloned().unwrap_or(Value::Nil)),
    ])
}

/// Os campos de um `TrainConfig` ou de um `TrainResult` escrito num programa: verificados, e com os que
/// faltam no seu valor por omissão. Um `TrainConfig` segue as regras do bloco `train`.
pub(crate) fn library_struct(name: &str, mut fields: Named) -> Result<Named, String> {
    let mut written: Vec<&str> = fields.keys().map(String::as_str).collect();
    // O mapa não tem ordem: com dois campos errados, a mensagem tem de ser sempre a mesma.
    written.sort_unstable();
    ayize_parser::model::check_literal(name, written.into_iter(), false)
        .map_err(|m| err(Code::E0556, m))?;
    if name == "TrainConfig" {
        fields.retain(|k, v| k == "seed" || !matches!(v, Value::Nil));
        return Ok(config_fields(&fields, name)?
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect());
    }
    let types = ayize_parser::stdlib::stdlib()
        .types
        .get(name)
        .map(|g| &g.lets);
    for (field, c) in types.into_iter().flatten() {
        let check = crate::typing::NameCtx::empty().resolve(&c.ty);
        let v = fields.entry(field.clone()).or_insert(Value::Nil);
        if !check.matches(v) {
            let (want, got) = (check.describe(), crate::typing::explain_mismatch(&check, v));
            return Err(err(
                Code::E0556,
                format!("field `{name}.{field}` expects {want}, got {got}"),
            ));
        }
    }
    Ok(fields)
}

/// Treina `m` com a configuração de `args`. `ctx` é o nome para as mensagens (`gpt.train`).
///
/// Por posição, são os do contrato (AEP-0069): `(data, config)`, com um `TrainConfig`.
pub(crate) fn train(m: Learner, args: &[Value], ctx: &str) -> Result<Value, String> {
    let (pos, mut kw) = extract_kwargs(args);
    known_keys(&kw, ctx)?;
    let (data, config) = match pos {
        [] => (None, None),
        [data] => (Some(data), None),
        [data, Value::Struct { type_name: tn, fields }] if tn.as_str() == "TrainConfig" => (Some(data), Some(fields.borrow())),
        _ => return Err(fail(Code::E0533, ctx)(table::POSITIONAL.into())),
    };
    // Um campo a `nil` é uma opção que não foi escrita.
    let config = config.iter().flat_map(|c| c.iter()).filter(|(_, v)| !matches!(v, Value::Nil));
    let given = data.map(|d| ("data", d)).into_iter().chain(config.map(|(k, v)| (k.as_str(), v)));
    let mut twice: Vec<&str> = Vec::new();
    for (key, v) in given {
        if kw.insert(key.to_string(), v.clone()).is_some() {
            twice.push(key);
        }
    }
    if let Some(key) = twice.into_iter().min() {
        return Err(fail(Code::E0581, ctx)(format!("`{key}` is given twice: keep only one")));
    }

    let model = model_of(&m);
    let data = kw.get("data").ok_or_else(|| fail(Code::E0533, ctx)(table::MISSING_DATA.into()))?;
    let data = examples(data, model, "data", ctx)?;
    let val = kw.get("val").map(|v| examples(v, model, "val", ctx)).transpose()?;
    let budget = budget_of(&kw, ctx)?;
    let lr = lr_of(&kw, ctx)?.unwrap_or(if model == Model::Classifier { 0.02 } else { 0.01 });
    let seed = seed_of(&kw, ctx)?;
    let method = kw.get("method").map(|v| method_of(v, ctx)).transpose()?;
    let from = kw.get("from").map(|v| from_of(v, model, ctx)).transpose()?;

    let cfg = Config { from, method, data: &data, val: val.as_ref(), budget, lr, seed };
    // Puro Rust, sem callbacks: corre fora do token do escalonador.
    let r = crate::conc::blocking(|| ayize_stdlib::gpt::train::train(m, &cfg, ctx))?;
    let maybe = |x: Option<f64>| x.map_or(Value::Nil, Value::Float);
    Ok(make_struct("TrainResult", vec![
        ("loss", Value::Float(r.final_loss)),
        ("first_loss", Value::Float(r.first_loss)),
        ("final_loss", Value::Float(r.final_loss)),
        ("steps", Value::Int(r.steps as i64)),
        ("epochs", Value::Int(r.epochs as i64)),
        ("accuracy", maybe(r.accuracy)),
        ("val_loss", maybe(r.val_loss)),
        ("val_accuracy", maybe(r.val_accuracy)),
    ]))
}

fn int(v: &Value, key: &str, ctx: &str) -> Result<i64, String> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(fail(Code::E0531, ctx)(format!("`{key}` must be an integer, got {}", type_name(other)))),
    }
}

fn count(kw: &Named, key: &str, ctx: &str) -> Result<Option<usize>, String> {
    let Some(v) = kw.get(key) else { return Ok(None) };
    let n = int(v, key, ctx)?;
    table::check_count(key, n).map_err(fail(Code::E0534, ctx))?;
    Ok(Some(n as usize))
}

fn seed(v: &Value, ctx: &str) -> Result<u64, String> {
    let n = int(v, "seed", ctx)?;
    table::check_seed(n).map_err(fail(Code::E0534, ctx))?;
    Ok(n as u64)
}

fn float(kw: &Named, key: &str, ctx: &str) -> Result<Option<f64>, String> {
    match kw.get(key) {
        None => Ok(None),
        Some(Value::Float(f)) => Ok(Some(*f)),
        Some(Value::Int(n)) => Ok(Some(*n as f64)),
        Some(other) => Err(fail(Code::E0531, ctx)(format!("`{key}` must be a number, got {}", type_name(other)))),
    }
}

// ── `from:` e `method:` ──

fn from_of<'a>(v: &'a Value, target: Model, ctx: &str) -> Result<Learner<'a>, String> {
    let bad = |found: &str| fail(Code::E0531, ctx)(table::from_other_model(target, found));
    match v {
        Value::Str(_) => Err(fail(Code::E0531, ctx)(table::FROM_IS_A_PATH.into())),
        Value::Object { type_name: tn, data } => {
            let found = match Model::from_name(tn.as_str()) {
                Some(Model::Gpt) => data.downcast_ref::<Gpt>().map(Learner::Gpt),
                Some(Model::Llama) => data.downcast_ref::<Llama>().map(Learner::Llama),
                Some(Model::Classifier) => data.downcast_ref::<Classifier>().map(Learner::Classifier),
                None => None,
            };
            found.filter(|l| model_of(l) == target).ok_or_else(|| bad(tn.as_str()))
        }
        // Quase sempre um `gpt.load(...)` a que falta o `?`.
        Value::Result(..) => Err(bad("Result: unwrap it with `?`")),
        other => Err(bad(type_name(other))),
    }
}

fn method_of(v: &Value, ctx: &str) -> Result<Method, String> {
    if let Value::Struct { type_name: tn, fields } = v {
        match tn.as_str() {
            "FullConfig" => return Ok(Method::Full),
            // Relido e verificado: os campos de um struct podem mudar depois do `gpt.lora(...)`.
            "LoRAConfig" => return Ok(Method::Lora(lora_spec(&fields.borrow(), ctx)?)),
            _ => {}
        }
    }
    Err(fail(Code::E0531, ctx)(format!(
        "`method` must be `gpt.full()` or `gpt.lora(...)`, got {}",
        crate::typing::describe_value(v)
    )))
}

/// Lê e verifica uma configuração de LoRA. `rank` é obrigatório; `alpha` vale `rank` por omissão.
pub(crate) fn lora_spec(kw: &Named, ctx: &str) -> Result<LoraSpec, String> {
    let rank = count(kw, "rank", ctx)?.ok_or_else(|| fail(Code::E0533, ctx)("missing `rank`".into()))?;
    let alpha = float(kw, "alpha", ctx)?.unwrap_or(rank as f64);
    if !alpha.is_finite() || alpha <= 0.0 {
        return Err(fail(Code::E0534, ctx)(format!("`alpha` must be a finite number > 0, got {alpha}")));
    }
    let dropout = float(kw, "dropout", ctx)?.unwrap_or(0.0);
    if !(0.0..1.0).contains(&dropout) {
        return Err(fail(Code::E0534, ctx)(format!("`dropout` must be in [0, 1), got {dropout}")));
    }
    let seed = kw.get("seed").map_or(Ok(0), |v| seed(v, ctx))?;
    Ok(LoraSpec { rank, alpha, dropout, seed })
}

// ── `data:` e `val:` ──

/// Um campo de um `data.example(...)`, ou de um mapa com as mesmas chaves.
fn field(item: &Value, name: &str) -> Option<Value> {
    match item {
        Value::Struct { fields, .. } => fields.borrow().get(name).cloned(),
        Value::Map(m) => m.borrow().iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()),
        _ => None,
    }
}

/// As duas metades de um exemplo: `(a, b)`, ou `input` e `label`.
fn halves(item: &Value) -> Option<(Value, Value)> {
    match item {
        Value::Tuple(t) if t.len() == 2 => Some((t[0].clone(), t[1].clone())),
        _ => Some((field(item, "input")?, field(item, "label")?)),
    }
}

/// A forma de um elemento. Só olha para os tipos: o conteúdo verifica-se ao converter.
fn shape_of(item: &Value) -> Option<Shape> {
    match item {
        Value::Int(_) => return Some(Shape::Token),
        Value::Str(_) => return Some(Shape::Text),
        _ => {}
    }
    match halves(item)? {
        (Value::Str(_), _) | (_, Value::Str(_)) => Some(Shape::Text),
        (Value::List(_), Value::List(_)) => Some(Shape::Pair),
        (Value::List(_), Value::Int(_)) => Some(Shape::Label),
        _ => None,
    }
}

/// Converte `data` ou `val`. O primeiro elemento fixa a forma, e a forma tem de servir ao modelo:
/// nunca se tenta uma leitura para, se falhar, tentar outra.
fn examples(v: &Value, model: Model, key: &str, ctx: &str) -> Result<Examples, String> {
    let bad = fail(Code::E0531, ctx);
    if let Value::Str(_) = v {
        return Err(bad(model.accepts(key, Shape::Text).expect_err("texto não treina nenhum modelo")));
    }
    let items = dataset_items(v)
        .ok_or_else(|| bad(format!("`{key}` must be a list or a Dataset, got {}", type_name(v))))?;
    let mut shapes = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let shape = shape_of(item).ok_or_else(|| {
            bad(format!(
                "`{key}`: item {i} is {}: expected a token id, a (prompt, response) pair or an (ids, label) pair",
                crate::typing::describe_value(item)
            ))
        })?;
        match shapes.first() {
            None => model.accepts(key, shape).map_err(&bad)?,
            Some(first) if *first != shape => return Err(bad(table::mixed_shapes(key, i, *first, shape))),
            Some(_) => {}
        }
        shapes.push(shape);
    }
    // Uma lista vazia não tem forma: o núcleo recusa-a (E0534) com o texto do modelo.
    let shape = shapes.first().copied().unwrap_or(if model == Model::Classifier { Shape::Label } else { Shape::Token });

    let pairs = || items.iter().enumerate().filter_map(|(i, it)| halves(it).map(|(a, b)| (i, a, b)));
    match shape {
        Shape::Pair => {
            let read = |(i, a, b): (usize, Value, Value)| {
                Ok((ids(&a, &format!("example {i}: the prompt"), key, ctx)?, ids(&b, &format!("example {i}: the response"), key, ctx)?))
            };
            pairs().map(read).collect::<Result<_, String>>().map(Examples::Pairs)
        }
        Shape::Label => {
            let read = |(i, a, b): (usize, Value, Value)| {
                let label = id(&b, &format!("example {i}: the label"), key, ctx)?;
                Ok((ids(&a, &format!("example {i}: the ids"), key, ctx)?, label))
            };
            pairs().map(read).collect::<Result<_, String>>().map(Examples::Labels)
        }
        Shape::Token | Shape::Text => {
            let read = |(i, it): (usize, &Value)| id(it, &format!("item {i}"), key, ctx);
            items.iter().enumerate().map(read).collect::<Result<_, _>>().map(Examples::Tokens)
        }
    }
}

/// Um inteiro >= 0. O limite de cima depende do modelo e é o núcleo que o verifica.
fn id(v: &Value, what: &str, key: &str, ctx: &str) -> Result<usize, String> {
    match v {
        Value::Int(n) if *n >= 0 => Ok(*n as usize),
        Value::Int(n) => Err(fail(Code::E0534, ctx)(format!("`{key}`: {what} must be >= 0, got {n}"))),
        other => Err(fail(Code::E0531, ctx)(format!("`{key}`: {what} must be an integer, got {}", type_name(other)))),
    }
}

fn ids(v: &Value, what: &str, key: &str, ctx: &str) -> Result<Vec<usize>, String> {
    match v {
        Value::List(xs) => {
            let what = format!("{what} (a list of token ids)");
            xs.borrow().iter().map(|x| id(x, &what, key, ctx)).collect()
        }
        other => Err(fail(Code::E0531, ctx)(format!("`{key}`: {what} must be a list of token ids, got {}", type_name(other)))),
    }
}
