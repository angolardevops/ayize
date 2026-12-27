//! O treino do lado da linguagem: os optimizadores e o *clipping* do `nn` (AEP-0045 §3 e §4),
//! os *schedules* (§5) e o checkpoint de tensores com nome (§6).
//!
//! A matemática está em [`ayize_stdlib::optim`]; aqui ficam os argumentos (com nome), as
//! validações e os métodos. PORQUÊ validar aqui: um `lr` negativo ou um `beta` igual a 1 não
//! falham no primeiro passo, estragam o treino devagar. São erros de quem chama (E0562), ditos
//! na linha do construtor, como os outros construtores do `nn`, sem `Result`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use ayize_stdlib::autograd::Var;
use ayize_stdlib::linalg::Tensor;
use ayize_stdlib::optim::{self, Adam, Sgd};

use crate::codes::{err, Code};
use crate::value::{type_name, OrderedMap, Value};

fn obj<T: std::any::Any>(name: &str, value: T) -> Value {
    Value::Object { type_name: Rc::new(name.to_string()), data: Rc::new(value) }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Float(x) => Some(*x),
        Value::Int(n) => Some(*n as f64),
        _ => None,
    }
}

/// Os parâmetros (uma lista de `Var`, não vazia e sem repetidos) e o `lr`, posicionais, e os
/// argumentos com nome, verificados contra `allowed`.
struct Args {
    params: Vec<Var>,
    lr: f64,
    kw: std::collections::HashMap<String, Value>,
}

fn args(raw: &[Value], what: &str, allowed: &[&str]) -> Result<Args, String> {
    let (pos, kw) = crate::modules::extract_kwargs(raw);
    for k in kw.keys() {
        if !allowed.contains(&k.as_str()) {
            let mut all = vec!["params", "lr"];
            all.extend(allowed);
            return Err(err(Code::E0581, format!("`{what}` has no parameter `{k}` (parameters: {})", all.join(", "))));
        }
    }
    let [ps, lr] = pos else {
        return Err(err(
            Code::E0533,
            format!("{what} takes the parameters and the learning rate, as in {what}(nn.params(m), 0.001), got {} positional arguments", pos.len()),
        ));
    };
    let params = var_list(ps, what)?;
    if params.is_empty() {
        return Err(err(Code::E0562, format!("{what}: the list of parameters is empty: there is nothing to train")));
    }
    let mut seen = HashSet::new();
    for (i, p) in params.iter().enumerate() {
        if !seen.insert(p.id()) {
            return Err(err(
                Code::E0562,
                format!("{what}: parameter {i} is the same Var as an earlier one; it would get two steps (nn.params(m) lists each Var once)"),
            ));
        }
    }
    let lr = num(lr).ok_or_else(|| err(Code::E0531, format!("{what}: `lr` is a number, got {}", type_name(lr))))?;
    check_lr(lr, what)?;
    Ok(Args { params, lr, kw })
}

fn var_list(v: &Value, what: &str) -> Result<Vec<Var>, String> {
    let Value::List(xs) = v else {
        return Err(err(Code::E0531, format!("{what}: the parameters are a list<Var>, got {}", type_name(v))));
    };
    xs.borrow()
        .iter()
        .enumerate()
        .map(|(i, x)| match x {
            Value::Object { data, .. } if data.downcast_ref::<Var>().is_some() => Ok(data.downcast_ref::<Var>().unwrap().clone()),
            other => Err(err(Code::E0531, format!("{what}: parameter {i} is a {}, not a Var", type_name(other)))),
        })
        .collect()
}

fn check_lr(lr: f64, what: &str) -> Result<(), String> {
    if lr.is_finite() && lr > 0.0 {
        Ok(())
    } else {
        Err(err(Code::E0562, format!("{what}: the learning rate is a finite number > 0, got {lr}")))
    }
}

/// Um número com nome (`key:`), em falta `default`, que `ok` aceita; senão E0562 com `rule`.
fn kw_num(a: &Args, key: &str, default: f64, what: &str, ok: impl Fn(f64) -> bool, rule: &str) -> Result<f64, String> {
    let x = match a.kw.get(key) {
        None => return Ok(default),
        Some(v) => num(v).ok_or_else(|| err(Code::E0531, format!("{what}: `{key}` is a number, got {}", type_name(v))))?,
    };
    if x.is_finite() && ok(x) {
        Ok(x)
    } else {
        Err(err(Code::E0562, format!("{what}: `{key}` is {rule}, got {x}")))
    }
}

fn unit(x: f64) -> bool {
    (0.0..1.0).contains(&x)
}

fn betas(a: &Args, what: &str) -> Result<(f64, f64), String> {
    let Some(v) = a.kw.get("betas") else { return Ok((0.9, 0.999)) };
    let pair = match v {
        Value::Tuple(xs) if xs.len() == 2 => (num(&xs[0]), num(&xs[1])),
        _ => (None, None),
    };
    match pair {
        (Some(b1), Some(b2)) if unit(b1) && unit(b2) => Ok((b1, b2)),
        (Some(b1), Some(b2)) => Err(err(Code::E0562, format!("{what}: each of `betas` is in [0, 1), got ({b1}, {b2})"))),
        _ => Err(err(Code::E0531, format!("{what}: `betas` is a pair of numbers, as in betas: (0.9, 0.95), got {}", type_name(v)))),
    }
}

/// `nn.sgd(params, lr, momentum: 0.0, weight_decay: 0.0)`.
pub(crate) fn nn_sgd(raw: &[Value]) -> Result<Value, String> {
    const W: &str = "nn.sgd";
    let a = args(raw, W, &["momentum", "weight_decay"])?;
    let mu = kw_num(&a, "momentum", 0.0, W, unit, "in [0, 1)")?;
    let wd = kw_num(&a, "weight_decay", 0.0, W, |x| x >= 0.0, "a number >= 0")?;
    Ok(obj("Sgd", Sgd::with(a.params, a.lr, mu, wd)))
}

fn adam_like(raw: &[Value], what: &str, decay: bool) -> Result<Adam, String> {
    let allowed: &[&str] = if decay { &["betas", "eps", "weight_decay"] } else { &["betas", "eps"] };
    let a = args(raw, what, allowed)?;
    let b = betas(&a, what)?;
    let eps = kw_num(&a, "eps", 1e-8, what, |x| x > 0.0, "a number > 0")?;
    let wd = if decay { kw_num(&a, "weight_decay", 0.01, what, |x| x >= 0.0, "a number >= 0")? } else { 0.0 };
    Ok(Adam::with(a.params, a.lr, b, eps, wd))
}

/// `nn.adam(params, lr, betas: (0.9, 0.999), eps: 1e-8)`.
pub(crate) fn nn_adam(raw: &[Value]) -> Result<Value, String> {
    Ok(obj("Adam", RefCell::new(adam_like(raw, "nn.adam", false)?)))
}

/// `nn.adamw(params, lr, betas: (0.9, 0.999), eps: 1e-8, weight_decay: 0.01)`.
pub(crate) fn nn_adamw(raw: &[Value]) -> Result<Value, String> {
    Ok(obj("AdamW", RefCell::new(adam_like(raw, "nn.adamw", true)?)))
}

/// `nn.clip_grad_norm(params, max_norm)` → `Result<float, string>`.
pub(crate) fn nn_clip_grad_norm(raw: &[Value]) -> Result<Value, String> {
    const W: &str = "nn.clip_grad_norm";
    let [ps, mx] = raw else {
        return Err(err(Code::E0533, format!("{W} takes the parameters and the maximum norm, as in {W}(nn.params(m), 1.0), got {} arguments", raw.len())));
    };
    let params = var_list(ps, W)?;
    let max = num(mx).ok_or_else(|| err(Code::E0531, format!("{W}: `max_norm` is a number, got {}", type_name(mx))))?;
    if !(max.is_finite() && max > 0.0) {
        return Err(err(Code::E0562, format!("{W}: `max_norm` is a finite number > 0, got {max}")));
    }
    Ok(match optim::clip_grad_norm(&params, max) {
        Ok(n) => Value::Result(true, Rc::new(Value::Float(n))),
        Err(optim::ClipError::NotFinite(n)) => Value::Result(
            false,
            Rc::new(Value::Str(Rc::new(format!("the gradient norm is {n}, not finite: the gradients were left as they were")))),
        ),
    })
}

fn state_value(s: optim::State) -> Value {
    let mut m = OrderedMap::new();
    for (k, t) in s {
        m.insert(k, obj("Tensor", t));
    }
    Value::Map(Rc::new(RefCell::new(m)))
}

fn state_arg(args: &[Value], what: &str) -> Result<optim::State, String> {
    let [Value::Map(m)] = args else {
        return Err(err(Code::E0533, format!("{what}.load_state takes one map<string, Tensor>, as opt.state() gives it")));
    };
    m.borrow()
        .iter()
        .map(|(k, v)| match v {
            Value::Object { type_name: t, data } if t.as_str() == "Tensor" => match data.downcast_ref::<Tensor>() {
                Some(x) => Ok((k.clone(), x.clone())),
                None => Err(err(Code::E0531, format!("{what}.load_state: `{k}` is not a Tensor"))),
            },
            other => Err(err(Code::E0531, format!("{what}.load_state: `{k}` is a {}, not a Tensor", type_name(other)))),
        })
        .collect()
}

fn lr_arg(args: &[Value], what: &str) -> Result<f64, String> {
    match args {
        [v] => {
            let x = num(v).ok_or_else(|| err(Code::E0531, format!("{what}.set_lr: the rate is a number, got {}", type_name(v))))?;
            check_lr(x, &format!("{what}.set_lr"))?;
            Ok(x)
        }
        _ => Err(err(Code::E0533, format!("{what}.set_lr takes one number, got {} arguments", args.len()))),
    }
}

const METHODS: &str = "step/zero_grad/lr/set_lr/steps/state/load_state";

pub(crate) fn sgd_method(o: &Sgd, method: &str, args: &[Value]) -> Result<Value, String> {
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
        "lr" => Ok(Value::Float(o.lr())),
        "set_lr" => {
            o.set_lr(lr_arg(args, "Sgd")?);
            Ok(Value::Nil)
        }
        "steps" => Ok(Value::Int(i64::try_from(o.steps()).unwrap_or(i64::MAX))),
        "state" => Ok(state_value(o.state())),
        "load_state" => {
            o.load_state(&state_arg(args, "Sgd")?).map_err(|e| err(Code::E0562, format!("Sgd.load_state: {e}")))?;
            Ok(Value::Nil)
        }
        other => Err(err(Code::E0542, format!("Sgd has no method `{other}` (try {METHODS})"))),
    }
}

/// Os métodos do `Adam` e do `AdamW` (o mesmo optimizador; `name` só muda as mensagens).
pub(crate) fn adam_method(cell: &RefCell<Adam>, name: &str, method: &str, args: &[Value]) -> Result<Value, String> {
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
        "lr" => Ok(Value::Float(cell.borrow().lr())),
        "set_lr" => {
            let x = lr_arg(args, name)?;
            cell.borrow_mut().set_lr(x);
            Ok(Value::Nil)
        }
        "steps" => Ok(Value::Int(i64::try_from(cell.borrow().steps()).unwrap_or(i64::MAX))),
        "state" => Ok(state_value(cell.borrow().state())),
        "load_state" => {
            let s = state_arg(args, name)?;
            cell.borrow_mut().load_state(&s).map_err(|e| err(Code::E0562, format!("{name}.load_state: {e}")))?;
            Ok(Value::Nil)
        }
        other => Err(err(Code::E0542, format!("{name} has no method `{other}` (try {METHODS})"))),
    }
}

// ── schedule (AEP-0045 §5) ──────────────────────────────────────────────────────────────

/// `schedule.<forma>(step, base:, warmup: 0, total:, min: 0.0)`: a taxa do passo. Opções que não
/// servem são E0562 com a regra.
fn schedule(raw: &[Value], shape: ayize_stdlib::schedule::Shape, what: &str) -> Result<Value, String> {
    use ayize_stdlib::schedule::{rate, Opts, Shape};
    let allowed: &[&str] = if shape == Shape::Constant { &["base", "warmup"] } else { &["base", "warmup", "total", "min"] };
    let (pos, kw) = crate::modules::extract_kwargs(raw);
    for k in kw.keys() {
        if !allowed.contains(&k.as_str()) {
            let mut all = vec!["step"];
            all.extend(allowed);
            return Err(err(Code::E0581, format!("`{what}` has no parameter `{k}` (parameters: {})", all.join(", "))));
        }
    }
    let int = |v: &Value, name: &str| match v {
        Value::Int(n) => Ok(*n),
        other => Err(err(Code::E0531, format!("{what}: `{name}` is an int, got {}", type_name(other)))),
    };
    let step = match pos {
        [s] => int(s, "step")?,
        _ => {
            return Err(err(
                Code::E0533,
                format!("{what} takes the step, and the options by name, as in {what}(s, base: 3e-4, warmup: 100, total: 5000)"),
            ))
        }
    };
    let base = match kw.get("base") {
        Some(v) => num(v).ok_or_else(|| err(Code::E0531, format!("{what}: `base` is a number, got {}", type_name(v))))?,
        None => return Err(err(Code::E0533, format!("{what} needs `base:`, the rate after the warmup"))),
    };
    let warmup = kw.get("warmup").map(|v| int(v, "warmup")).transpose()?.unwrap_or(0);
    let total = kw.get("total").map(|v| int(v, "total")).transpose()?;
    let min = match kw.get("min") {
        Some(v) => num(v).ok_or_else(|| err(Code::E0531, format!("{what}: `min` is a number, got {}", type_name(v))))?,
        None => 0.0,
    };
    if shape != Shape::Constant && total.is_none() {
        return Err(err(Code::E0533, format!("{what} needs `total:`, the step where the rate reaches `min`")));
    }
    rate(step, &Opts { base, warmup, total, min }, shape).map(Value::Float).map_err(|e| err(Code::E0562, format!("{what}: {e}")))
}

pub(crate) fn schedule_constant(raw: &[Value]) -> Result<Value, String> {
    schedule(raw, ayize_stdlib::schedule::Shape::Constant, "schedule.constant")
}
pub(crate) fn schedule_linear(raw: &[Value]) -> Result<Value, String> {
    schedule(raw, ayize_stdlib::schedule::Shape::Linear, "schedule.linear")
}
pub(crate) fn schedule_cosine(raw: &[Value]) -> Result<Value, String> {
    schedule(raw, ayize_stdlib::schedule::Shape::Cosine, "schedule.cosine")
}

// ── checkpoint.save_tensors / load_tensors (AEP-0045 §6) ────────────────────────────────

fn str_val(s: &str) -> Value {
    Value::Str(Rc::new(s.to_string()))
}

/// `checkpoint.save_tensors(path, tensors, meta: {}, dtype: "f64")` → `Result<(), string>`.
/// Os argumentos errados são de quem chama (E0531, E0562); só o disco dá `Err`.
pub(crate) fn checkpoint_save_tensors(raw: &[Value]) -> Result<Value, String> {
    const W: &str = "checkpoint.save_tensors";
    let (pos, kw) = crate::modules::extract_kwargs(raw);
    for k in kw.keys() {
        if k != "meta" && k != "dtype" {
            return Err(err(Code::E0581, format!("`{W}` has no parameter `{k}` (parameters: path, tensors, meta, dtype)")));
        }
    }
    let [Value::Str(path), Value::Map(map)] = pos else {
        return Err(err(
            Code::E0533,
            format!("{W} takes a path and a map<string, Tensor | Var>, as in {W}(\"m.safetensors\", nn.state(m))"),
        ));
    };
    let dtype = match kw.get("dtype") {
        None => ayize_stdlib::checkpoint::Dtype::F64,
        Some(Value::Str(s)) => ayize_stdlib::checkpoint::Dtype::parse(s)
            .ok_or_else(|| err(Code::E0562, format!("{W}: `dtype` is \"f64\", \"f32\", \"bf16\" or \"f16\", got \"{s}\"")))?,
        Some(other) => return Err(err(Code::E0531, format!("{W}: `dtype` is a string, got {}", type_name(other)))),
    };
    let mut meta = Vec::new();
    match kw.get("meta") {
        None => {}
        Some(Value::Map(m)) => {
            for (k, v) in m.borrow().iter() {
                match v {
                    Value::Str(s) => meta.push((k.clone(), s.to_string())),
                    other => {
                        return Err(err(Code::E0531, format!("{W}: the metadata are strings; `{k}` is a {} (use str(x))", type_name(other))))
                    }
                }
            }
        }
        Some(other) => return Err(err(Code::E0531, format!("{W}: `meta` is a map<string, string>, got {}", type_name(other)))),
    }
    let mut named = Vec::new();
    for (k, v) in map.borrow().iter() {
        if k == "__metadata__" {
            return Err(err(Code::E0562, format!("{W}: `__metadata__` is reserved by the format; use another name")));
        }
        let t = match v {
            Value::Object { data, .. } if data.downcast_ref::<Tensor>().is_some() => data.downcast_ref::<Tensor>().unwrap().clone(),
            Value::Object { data, .. } if data.downcast_ref::<Var>().is_some() => data.downcast_ref::<Var>().unwrap().value(),
            other => return Err(err(Code::E0531, format!("{W}: `{k}` is a {}, not a Tensor or a Var", type_name(other)))),
        };
        named.push((k.clone(), t));
    }
    let bytes = ayize_stdlib::checkpoint::save_tensors(&named, &meta, dtype);
    Ok(match ayize_stdlib::io::atomic_write(std::path::Path::new(path.as_str()), &bytes) {
        Ok(()) => Value::Result(true, Rc::new(Value::Nil)),
        Err(e) => Value::Result(false, Rc::new(str_val(&format!("{}: could not write '{path}': {e}", Code::E0536.as_str())))),
    })
}

/// `checkpoint.load_tensors(path)` → `Result<(map<string, Tensor>, map<string, string>), string>`.
pub(crate) fn checkpoint_load_tensors(raw: &[Value]) -> Result<Value, String> {
    const W: &str = "checkpoint.load_tensors";
    let [Value::Str(path)] = raw else {
        return Err(err(Code::E0533, format!("{W} takes one path, as in {W}(\"m.safetensors\")")));
    };
    let read = std::fs::read(path.as_str())
        .map_err(|e| format!("{}: could not read '{path}': {e}", Code::E0536.as_str()))
        .and_then(|b| {
            ayize_stdlib::checkpoint::load_tensors(&b).map_err(|e| if e.starts_with("E0") { e } else { format!("{}: {e}", Code::E0563.as_str()) })
        });
    Ok(match read {
        Ok((ts, meta)) => {
            let mut tm = OrderedMap::new();
            for (k, t) in ts {
                tm.insert(k, obj("Tensor", t));
            }
            let mut mm = OrderedMap::new();
            for (k, v) in meta {
                mm.insert(k, str_val(&v));
            }
            let pair = Value::Tuple(Rc::new(vec![Value::Map(Rc::new(RefCell::new(tm))), Value::Map(Rc::new(RefCell::new(mm)))]));
            Value::Result(true, Rc::new(pair))
        }
        Err(e) => Value::Result(false, Rc::new(str_val(&e))),
    })
}

#[cfg(test)]
mod tests {
    /// Corre `main` e devolve o erro: os valores inválidos são erros de quem chama (E0562).
    fn erro(linhas: &str) -> String {
        let src = format!(
            "import linalg\nimport nn\nfn main() {{\n    let w = nn.param(linalg.ones([2, 2]))\n    {linhas}\n}}\n"
        );
        match crate::conc::run_program(&src, None) {
            Ok(v) => panic!("devia falhar: {linhas} → {}", crate::value::display(&v)),
            Err(e) => e,
        }
    }

    #[test]
    fn valores_invalidos_sao_e0562_com_a_regra() {
        for (linha, quer) in [
            ("nn.adamw([w], 0.0)", "the learning rate is a finite number > 0, got 0"),
            ("nn.adam([w], -1.0)", "got -1"),
            ("nn.adamw([w], 0.1, betas: (0.9, 1.0))", "each of `betas` is in [0, 1), got (0.9, 1)"),
            ("nn.adamw([w], 0.1, eps: 0.0)", "`eps` is a number > 0"),
            ("nn.adamw([w], 0.1, weight_decay: -0.1)", "`weight_decay` is a number >= 0"),
            ("nn.sgd([w], 0.1, momentum: 1.0)", "`momentum` is in [0, 1)"),
            ("nn.sgd([], 0.1)", "the list of parameters is empty"),
            ("nn.adam([w, w], 0.1)", "parameter 1 is the same Var as an earlier one"),
            ("nn.clip_grad_norm([w], 0.0)", "`max_norm` is a finite number > 0"),
            ("nn.adam([w], 0.1).set_lr(0.0)", "Adam.set_lr: the learning rate"),
        ] {
            let e = erro(linha);
            assert!(e.contains("E0562") && e.contains(quer), "{linha}: {e}");
        }
    }

    /// Como [`erro`], com imports à escolha.
    fn erro_com(imports: &str, linhas: &str) -> String {
        let src = format!("{imports}\nfn main() {{\n    {linhas}\n}}\n");
        match crate::conc::run_program(&src, None) {
            Ok(v) => panic!("devia falhar: {linhas} → {}", crate::value::display(&v)),
            Err(e) => e,
        }
    }

    #[test]
    fn schedule_e_checkpoint_com_valores_invalidos_sao_e0562() {
        for (linha, quer) in [
            ("schedule.cosine(5, base: 0.1, warmup: 10, total: 10)", "`total` is greater than `warmup`, got total 10 and warmup 10"),
            ("schedule.linear(-1, base: 0.1, total: 10)", "the step is >= 0, got -1"),
            ("schedule.constant(0, base: 0.0)", "`base` is a finite number > 0"),
            ("schedule.cosine(0, base: 0.1, total: 10, min: 0.2)", "`min` is in [0, base]"),
            (
                "checkpoint.save_tensors(\"/tmp/az_qzx.safetensors\", {\"w\": linalg.ones([2])}, dtype: \"f8\")",
                "`dtype` is \"f64\", \"f32\", \"bf16\" or \"f16\", got \"f8\"",
            ),
            (
                "checkpoint.save_tensors(\"/tmp/az_qzx.safetensors\", {\"__metadata__\": linalg.ones([2])})",
                "`__metadata__` is reserved",
            ),
        ] {
            let e = erro_com("import checkpoint\nimport linalg\nimport schedule", linha);
            assert!(e.contains("E0562") && e.contains(quer), "{linha}: {e}");
        }
        let e = erro_com("import schedule", "schedule.cosine(5, base: 0.1)");
        assert!(e.contains("E0533") && e.contains("needs `total:`"), "{e}");
    }

    #[test]
    fn save_tensors_aceita_var_e_grava_o_valor() {
        let dir = std::env::temp_dir().join(format!("az_save_var_{}.safetensors", std::process::id()));
        let p = dir.display().to_string().replace('\\', "/");
        let src = format!(
            "import checkpoint\nimport linalg\nimport nn\nfn main() -> Result<list<float>, string> {{\n    let w = nn.param(linalg.vector([1.5, -2.0]))\n    checkpoint.save_tensors(\"{p}\", {{\"w\": w}})?\n    let (t, _) = checkpoint.load_tensors(\"{p}\")?\n    return Ok(t[\"w\"].to_list())\n}}\n"
        );
        let v = crate::value::display(&crate::conc::run_program(&src, None).unwrap());
        let _ = std::fs::remove_file(&dir);
        assert_eq!(v, "Ok([1.5, -2.0])");
    }

    #[test]
    fn load_state_de_outro_optimizador_e_e0562_e_nao_muda_nada() {
        let e = erro(
            "let s = nn.sgd([w], 0.1, momentum: 0.9)\n    let a = nn.adamw([w], 0.1)\n    a.load_state(s.state())",
        );
        assert!(e.contains("E0562") && e.contains("AdamW.load_state: nothing was changed") && e.contains("`m.0` is missing") && e.contains("`buf.0` is not part"), "{e}");
    }

    #[test]
    fn clip_de_um_gradiente_nao_finito_e_err() {
        let src = "import linalg\nimport nn\nfn main() {\n    let w = nn.param(linalg.ones([1, 2]))\n    nn.backward(nn.scale(nn.mse(w, linalg.zeros([1, 2])), 1e308))\n    nn.backward(nn.scale(nn.mse(w, linalg.zeros([1, 2])), 1e308))\n    return nn.clip_grad_norm([w], 1.0)\n}\n";
        let out = crate::value::display(&crate::conc::run_program(src, None).unwrap());
        assert!(out.starts_with("Err(") && out.contains("the gradient norm is inf, not finite"), "{out}");
        // e os gradientes ficaram como estavam: o segundo clip vê a mesma norma
        let src2 = src.replace("return nn.clip_grad_norm([w], 1.0)", "nn.clip_grad_norm([w], 1.0)\n    return w.grad().to_list()");
        let g = crate::value::display(&crate::conc::run_program(&src2, None).unwrap());
        assert_eq!(g, "[inf, inf]");
    }
}
