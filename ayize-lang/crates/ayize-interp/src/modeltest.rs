//! `ayize test --model` (AEP-0069 §7): as verificações de um caso `@model`.
//!
//! PORQUÊ aqui e não num módulo `.az`: comparam respostas bit a bit, olham para os métodos de um tipo que
//! não conhecem e estragam ficheiros de propósito. O autor do modelo só escreve o caso.
//!
//! Provam o contrato, e não a qualidade: um modelo que passa pode ser mau.

use crate::codes::{err, Code};
use crate::eval::{call, find_method_in, EvalResult};
use crate::model::{self, model_name};
use crate::testrun::{self, run_case};
use crate::typing::{describe_value, type_info};
use crate::value::{display, Value};
use ayize_parser::model::{contracts, native_arity, Verb};
use ayize_stdlib::{autograd, json, linalg};
use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const CONTRACT: &str = "contract";
/// A seed de um caso sem `config`.
const SEED: i64 = 1;
/// Quantos ids novos se pedem a um gerador.
const NEW_TOKENS: i64 = 8;

fn broken(msg: impl Into<String>) -> String {
    format!("[{}] {}", Code::E0632.as_str(), msg.into())
}

/// O que a função `@model` devolveu. Pede-se um novo por cada uso: um modelo pode mudar os dados que recebe.
struct Case {
    create: Value,
    input: Value,
    data: Value,
    config: Value,
}

impl Case {
    fn read(name: &str, f: &Value) -> Result<Case, String> {
        let v = match crate::call_test(f.clone(), vec![])? {
            Value::Result(true, v) => (*v).clone(),
            v => v,
        };
        let Value::Struct { type_name, fields } = &v else {
            return Err(broken(format!("`@model fn {name}` must return a ModelCase, got {}", describe_value(&v))));
        };
        if type_name.as_str() != "ModelCase" {
            return Err(broken(format!("`@model fn {name}` must return a ModelCase, got {}", describe_value(&v))));
        }
        let fields = fields.borrow();
        let get = |k: &str| fields.get(k).cloned().unwrap_or(Value::Nil);
        Ok(Case { create: get("create"), input: get("input"), data: get("data"), config: get("config") })
    }

    fn option(&self, key: &str) -> Option<i64> {
        match &self.config {
            Value::Struct { fields, .. } => match fields.borrow().get(key) {
                Some(Value::Int(n)) => Some(*n),
                _ => None,
            },
            _ => None,
        }
    }

    fn seed(&self) -> i64 {
        self.option("seed").unwrap_or(SEED)
    }

    fn create(&self, seed: i64) -> Result<Value, String> {
        match text(call(self.create.clone(), vec![Value::Int(seed)]))? {
            Value::Result(true, m) => Ok((*m).clone()),
            Value::Result(false, e) => Err(broken(format!("`create({seed})` returned Err: {}", display(&e)))),
            m => Ok(m),
        }
    }

    /// `train m { data: …, … }`, com as opções do caso.
    fn train(&self, m: &Value) -> Result<Value, String> {
        let Value::Struct { fields, .. } = &self.config else {
            return Err(broken("the model is Trainable, and the case has no `config`: add `config: TrainConfig { … }`"));
        };
        if matches!(self.data, Value::Nil) {
            return Err(broken("the model is Trainable, and the case has no `data`"));
        }
        let mut options: Vec<(String, Value)> =
            fields.borrow().iter().filter(|(_, v)| !matches!(v, Value::Nil)).map(|(k, v)| (k.clone(), v.clone())).collect();
        options.sort_by(|a, b| a.0.cmp(&b.0));
        options.insert(0, ("data".to_string(), self.data.clone()));
        text(model::train(m, Value::KwArgs(Rc::new(options))))
    }
}

fn text<T>(r: EvalResult<T>) -> Result<T, String> {
    r.map_err(|e| e.into_message())
}

/// Que contratos o tipo cumpre, e o que falta aos que ficaram a meio.
struct Contracts {
    met: Vec<&'static str>,
    partial: Vec<String>,
}

impl Contracts {
    fn of(m: &Value) -> Contracts {
        let arity = |method: &str, want: usize| match m {
            Value::Struct { type_name, .. } => type_info(type_name)?.methods.get(method).copied(),
            Value::Object { type_name, .. } => native_arity(type_name, method, want),
            _ => None,
        };
        let mut found = Contracts { met: Vec::new(), partial: Vec::new() };
        for c in contracts() {
            let wanted = c.methods.iter().map(|w| (w.name.as_str(), w.params.len().saturating_sub(1)));
            let has: Vec<_> = wanted.map(|(name, n)| (name, n, arity(name, n))).collect();
            if has.iter().all(|(_, n, got)| *got == Some(*n)) {
                found.met.push(c.name.as_str());
            } else if has.iter().any(|(_, _, got)| got.is_some()) {
                let wrong = has.iter().filter_map(|(name, n, got)| match got {
                    None => Some(format!("it has no `{name}`")),
                    Some(g) if g != n => Some(format!("`{name}` takes {g} argument(s), not {n}")),
                    _ => None,
                });
                found.partial.push(format!("not {}: {}", c.name, wrong.collect::<Vec<_>>().join(", ")));
            }
        }
        found
    }

    fn has(&self, name: &str) -> bool {
        self.met.contains(&name)
    }

    fn describe(&self, m: &Value) -> String {
        let all = std::iter::once(self.met.join(", ")).chain(self.partial.iter().cloned());
        format!("{}: {}", model_name(m), all.collect::<Vec<_>>().join("; "))
    }

    /// Os métodos que respondem a uma entrada.
    fn verbs(&self) -> Vec<Verb> {
        [("Predictor", Verb::Predict), ("Generator", Verb::Generate), ("Embedder", Verb::Embed)]
            .into_iter()
            .filter(|(c, _)| self.has(c))
            .map(|(_, v)| v)
            .collect()
    }
}

/// Chama um método que não é do `train`, do `infer` nem do `embed`.
fn method(m: &Value, name: &str, args: Vec<Value>) -> Result<Value, String> {
    let missing = || broken(format!("`{}` has no method `{name}`", model_name(m)));
    match m {
        Value::Object { type_name, data } => crate::modules::call_method(type_name, name, data, &args).ok_or_else(missing)?,
        Value::Struct { type_name, .. } => {
            let f = find_method_in(type_name, name).ok_or_else(missing)?;
            text(call(f, std::iter::once(m.clone()).chain(args).collect()))
        }
        _ => Err(missing()),
    }
}

fn answer(m: &Value, verb: Verb, input: &Value, tokens: i64) -> Result<Value, String> {
    let args = match verb {
        Verb::Generate => vec![input.clone(), Value::Int(tokens), Value::Float(0.0), Value::Int(0)],
        _ => vec![input.clone()],
    };
    text(model::run(m, verb, args))
}

fn answers(case: &Case, m: &Value, verbs: &[Verb]) -> Result<Vec<Value>, String> {
    verbs.iter().map(|v| answer(m, *v, &case.input, NEW_TOKENS)).collect()
}

/// Iguais bit a bit: dois `NaN` são iguais, e `0.0` não é `-0.0`. `Err` se não se sabem comparar.
fn same(a: &Value, b: &Value) -> Result<bool, String> {
    let floats = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits());
    let each = |a: &[Value], b: &[Value]| -> Result<bool, String> {
        if a.len() != b.len() {
            return Ok(false);
        }
        a.iter().zip(b).try_fold(true, |all, (x, y)| Ok(same(x, y)? && all))
    };
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => Ok(x.to_bits() == y.to_bits()),
        (Value::List(x), Value::List(y)) => each(&x.borrow(), &y.borrow()),
        (Value::Tuple(x), Value::Tuple(y)) => each(x, y),
        (Value::Result(x, v), Value::Result(y, w)) => Ok(x == y && same(v, w)?),
        (Value::Enum { variant: x, payload: v, .. }, Value::Enum { variant: y, payload: w, .. }) => Ok(x == y && each(v, w)?),
        (Value::Map(x), Value::Map(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            if x.len() != y.len() {
                return Ok(false);
            }
            x.iter().try_fold(true, |all, (k, v)| Ok(y.get(k).map_or(Ok(false), |w| same(v, w))? && all))
        }
        (Value::Struct { type_name: x, fields: v }, Value::Struct { type_name: y, fields: w }) => {
            let (v, w) = (v.borrow(), w.borrow());
            if x != y || v.len() != w.len() {
                return Ok(false);
            }
            v.iter().try_fold(true, |all, (k, v)| Ok(w.get(k).map_or(Ok(false), |w| same(v, w))? && all))
        }
        (Value::Object { type_name: x, data: v }, Value::Object { type_name: y, data: w }) => {
            if x != y {
                return Ok(false);
            }
            if let (Some(v), Some(w)) = (v.downcast_ref::<linalg::Tensor>(), w.downcast_ref::<linalg::Tensor>()) {
                return Ok(v.shape == w.shape && floats(&v.data, &w.data));
            }
            if let (Some(v), Some(w)) = (v.downcast_ref::<autograd::Var>(), w.downcast_ref::<autograd::Var>()) {
                let (v, w) = (v.value(), w.value());
                return Ok(v.shape == w.shape && floats(&v.data, &w.data));
            }
            let rows = match x.as_str() {
                "Column" => "to_list",
                "Frame" => "to_rows",
                _ => return Err(broken(format!("the suite cannot compare two `{x}`: return numbers, lists, maps, tensors or a Frame"))),
            };
            same(&method(a, rows, vec![])?, &method(b, rows, vec![])?)
        }
        _ => Ok(a == b),
    }
}

/// O texto de uma resposta, curto.
fn short(v: &Value) -> String {
    let s = display(v);
    match s.char_indices().nth(80) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// `Err` na primeira resposta diferente.
fn same_answers(verbs: &[Verb], a: &[Value], b: &[Value], what: &str) -> Result<(), String> {
    for ((verb, x), y) in verbs.iter().zip(a).zip(b) {
        if !same(x, y)? {
            return Err(broken(format!("{what}\n{}(input): {} and {}", verb.method(), short(x), short(y))));
        }
    }
    Ok(())
}

fn number(r: &Value, field: &str) -> f64 {
    match r {
        Value::Struct { fields, .. } => fields.borrow().get(field).and_then(crate::num::as_f64).unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// Uma pasta só desta verificação, apagada no fim.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Folder, String> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("ayize-model-{}-{n}-{now:x}", std::process::id()));
        // Falha se já existir: nunca se usa uma pasta que outro tenha preparado.
        std::fs::create_dir(&dir).map_err(|e| err(Code::E0536, format!("could not create `{}`: {e}", dir.display())))?;
        Ok(Folder(dir))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn path_value(p: &Path) -> Value {
    Value::Str(Rc::new(p.to_string_lossy().into_owned()))
}

fn save(m: &Value, path: &Path) -> Result<(), String> {
    match method(m, "save", vec![path_value(path)])? {
        Value::Result(false, e) => return Err(broken(format!("`save(path)` returned Err: {}", display(&e)))),
        Value::Result(true, _) => {}
        v => return Err(broken(format!("`save(path)` must return a Result, got {}", describe_value(&v)))),
    }
    match path.is_file() {
        true => Ok(()),
        false => Err(broken("`save(path)` returned Ok and wrote no file at `path`")),
    }
}

/// O modelo a verificar, com o que já se sabe dele.
struct Suite<'a> {
    name: &'a str,
    f: &'a Value,
    contracts: Contracts,
    /// Um modelo já treinado, e o resultado: as verificações que só o lêem partilham-no.
    trained: OnceCell<Result<(Value, Value), String>>,
}

impl Suite<'_> {
    fn case(&self) -> Result<Case, String> {
        Case::read(self.name, self.f)
    }

    fn fresh(&self) -> Result<(Value, Value), String> {
        let case = self.case()?;
        let m = case.create(case.seed())?;
        let r = match self.contracts.has("Trainable") {
            true => case.train(&m)?,
            false => Value::Nil,
        };
        Ok((m, r))
    }

    /// O modelo pronto a responder: treinado, se o contrato o permitir.
    fn ready(&self) -> Result<&(Value, Value), String> {
        self.trained.get_or_init(|| self.fresh()).as_ref().map_err(Clone::clone)
    }

    fn training_result(&self) -> Result<(), String> {
        let case = self.case()?;
        let (_, r) = self.ready()?;
        for field in ["loss", "first_loss", "final_loss"] {
            let x = number(r, field);
            if !x.is_finite() {
                return Err(broken(format!("`{field}` is {}: a loss must be a finite number", display(&Value::Float(x)))));
            }
        }
        for field in ["steps", "epochs"] {
            let got = number(r, field);
            if let Some(asked) = case.option(field).filter(|n| *n as f64 != got) {
                return Err(broken(format!("the case asks for `{field}: {asked}`, and the TrainResult says {got}")));
            }
        }
        Ok(())
    }

    fn loss_goes_down(&self) -> Result<(), String> {
        let (_, r) = self.ready()?;
        let (first, last) = (number(r, "first_loss"), number(r, "final_loss"));
        if last < first {
            testrun::note(format!("{first:.4} -> {last:.4}"));
            return Ok(());
        }
        Err(broken(format!("the loss started at {first} and ended at {last}: try more steps or another `lr` in the case")))
    }

    fn same_seed(&self) -> Result<(), String> {
        let case = self.case()?;
        let (m, r) = self.ready()?;
        let (m2, r2) = self.fresh()?;
        let what = format!("two models created with seed {} disagree after training", case.seed());
        for field in ["first_loss", "final_loss", "loss"] {
            let (a, b) = (number(r, field), number(&r2, field));
            if a.to_bits() != b.to_bits() {
                return Err(broken(format!("{what}\n{field}: {a} and {b}")));
            }
        }
        let verbs = self.contracts.verbs();
        same_answers(&verbs, &answers(&case, m, &verbs)?, &answers(&case, &m2, &verbs)?, &what)
    }

    /// As respostas de um método têm a forma que o contrato promete.
    fn shape(&self, verb: Verb) -> Result<(), String> {
        let case = self.case()?;
        let (m, _) = self.ready()?;
        let first = answer(m, verb, &case.input, NEW_TOKENS)?;
        match verb {
            Verb::Generate => {
                generated(&case.input, &first, NEW_TOKENS)?;
                generated(&case.input, &answer(m, verb, &case.input, 0)?, 0)?;
            }
            Verb::Embed => embedding(&first)?,
            _ => {}
        }
        let again = answer(m, verb, &case.input, NEW_TOKENS)?;
        same_answers(&[verb], &[first], &[again], "the same input gives two different answers")
    }

    fn save_and_load(&self) -> Result<(), String> {
        let case = self.case()?;
        let (m, _) = self.ready()?;
        let (dir, verbs) = (Folder::new()?, self.contracts.verbs());
        let path = dir.file("model");
        save(m, &path)?;
        let other = case.create(case.seed() + 1)?;
        match method(&other, "load", vec![path_value(&path)])? {
            Value::Result(true, _) => {}
            Value::Result(false, e) => {
                return Err(broken(format!("`load` returned Err on a file written by `save`: {}", display(&e))))
            }
            v => return Err(broken(format!("`load(path)` must return a Result, got {}", describe_value(&v)))),
        }
        let what = "a model that loads the saved file does not answer like the one that saved it";
        same_answers(&verbs, &answers(&case, m, &verbs)?, &answers(&case, &other, &verbs)?, what)
    }

    fn config(&self) -> Result<(), String> {
        let (m, _) = self.ready()?;
        let config = method(m, "config", vec![])?;
        if !matches!(config, Value::Map(_)) {
            return Err(broken(format!("`config()` must return a map, got {}", describe_value(&config))));
        }
        let written = crate::modules::value_to_json_text(&config).map_err(|e| broken(format!("`config()` does not fit in JSON: {e}")))?;
        let read = json::parse(&json::to_string(&written)).map_err(|e| broken(format!("`config()` does not come back from JSON: {e}")))?;
        let back = crate::modules::json_to_value(read);
        match same(&config, &back)? {
            true => Ok(()),
            false => Err(broken(format!("`config()` changes when written as JSON and read back\n{} and {}", short(&config), short(&back)))),
        }
    }

    /// Um ficheiro que falta ou está cortado dá `Err`, e o modelo fica como estava.
    fn broken_file(&self) -> Result<(), String> {
        let case = self.case()?;
        let (saved, _) = self.ready()?;
        let (dir, verbs) = (Folder::new()?, self.contracts.verbs());
        let (path, cut) = (dir.file("model"), dir.file("cut"));
        save(saved, &path)?;
        let io = |e: std::io::Error| err(Code::E0536, format!("could not prepare the broken file: {e}"));
        let bytes = std::fs::read(&path).map_err(io)?;
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).map_err(io)?;
        // Outra seed: se o `load` escrever metade dos pesos antes de recusar, as respostas mudam.
        let m = case.create(case.seed() + 1)?;
        let before = answers(&case, &m, &verbs)?;
        for (what, file) in [("a missing file", dir.file("missing")), ("a truncated file", cut)] {
            match method(&m, "load", vec![path_value(&file)]) {
                Ok(Value::Result(false, _)) => {}
                Ok(v) => return Err(broken(format!("`load` of {what} must return Err, got {}", short(&v)))),
                Err(e) => return Err(broken(format!("`load` of {what} must return Err, and it stopped the program: {e}"))),
            }
            let what = format!("`load` refused {what}, and the model no longer answers as before");
            same_answers(&verbs, &before, &answers(&case, &m, &verbs)?, &what)?;
        }
        Ok(())
    }

    /// Entradas erradas podem dar qualquer erro da linguagem. Uma falha interna, ou o fim do processo, não.
    fn bad_input(&self) -> Result<(), String> {
        let case = self.case()?;
        let m = case.create(case.seed())?;
        let bad = || [("nil", Value::Nil), ("[]", Value::list(vec![])), ("true", Value::Bool(true))];
        let survives = |what: String, r: Result<Value, String>| match r {
            Err(e) if e.contains("E0500") => Err(broken(format!("{what} breaks the interpreter: {e}"))),
            _ => Ok(()),
        };
        for verb in self.contracts.verbs() {
            for (label, v) in bad() {
                survives(format!("{}({label})", verb.method()), answer(&m, verb, &v, NEW_TOKENS))?;
            }
        }
        if self.contracts.has("Trainable") {
            for (label, data) in bad() {
                // Um `nil` nos dados também é para o modelo recusar, e não a suite.
                let config = case.config.clone();
                survives(format!("train({label})"), text(model::run(&m, Verb::Train, vec![data, config])))?;
            }
        }
        Ok(())
    }
}

/// `generate` devolve o prompt e, no máximo, `max` ids novos.
fn generated(prompt: &Value, out: &Value, max: i64) -> Result<(), String> {
    let ids = |v: &Value| match v {
        Value::List(xs) => xs.borrow().iter().map(|x| if let Value::Int(n) = x { Some(*n) } else { None }).collect::<Option<Vec<i64>>>(),
        _ => None,
    };
    let Some(prompt) = ids(prompt) else {
        return Err(broken("the model is a Generator, and the `input` of the case is not a list of ids"));
    };
    let Some(out_ids) = ids(out) else {
        return Err(broken(format!("`generate` must return a list of ids, got {}", short(out))));
    };
    if !out_ids.starts_with(&prompt) {
        return Err(broken(format!("`generate` must start with the prompt {}, got {}", short(&int_list(&prompt)), short(out))));
    }
    let new = out_ids.len() - prompt.len();
    if new as i64 > max {
        return Err(broken(format!("`generate` was asked for at most {max} new ids, and gave {new}")));
    }
    Ok(())
}

fn int_list(xs: &[i64]) -> Value {
    Value::list(xs.iter().map(|n| Value::Int(*n)).collect())
}

fn embedding(v: &Value) -> Result<(), String> {
    let finite = |x: &Value| matches!(x, Value::Float(f) if f.is_finite());
    match v {
        Value::List(xs) if !xs.borrow().is_empty() && xs.borrow().iter().all(finite) => Ok(()),
        _ => Err(broken(format!("`embed` must return a list of finite floats, got {}", short(v)))),
    }
}

/// Corre as verificações do caso `f`, uma por teste, no caminho `name › verificação`.
pub(crate) fn run_suite(name: &str, f: Option<Value>) {
    let Some(f) = f else { return };
    let found: RefCell<Option<Contracts>> = RefCell::new(None);
    let discover = || -> Result<(), String> {
        let case = Case::read(name, &f)?;
        let m = case.create(case.seed())?;
        let c = Contracts::of(&m);
        if c.met.is_empty() {
            let why = if c.partial.is_empty() { String::new() } else { format!("\n{}", c.partial.join("\n")) };
            return Err(broken(format!("`{}` meets no model contract{why}", model_name(&m))));
        }
        testrun::note(c.describe(&m));
        *found.borrow_mut() = Some(c);
        Ok(())
    };
    let case = |check: &str, body: &dyn Fn() -> Result<(), String>| {
        run_case(check.to_string(), "model", Vec::new(), || (testrun::check_expects(body), None))
    };
    testrun::TestState::in_suite(name.to_string(), Vec::new(), || {
        let passed = case(CONTRACT, &discover);
        if found.borrow().is_none() {
            // Falhou agora, ficou de fora, ou já correu num processo que acabou a meio. Nesse último caso, se
            // mais nenhuma verificação correu, foi ela que o acabou: repeti-la acabava também este.
            let Some(session) = crate::conc::current_test_session().filter(|_| passed) else { return };
            let done = session.done_in(name);
            if done.contains(&CONTRACT) && done.len() == 1 {
                return;
            }
            let path = vec![name.to_string(), CONTRACT.to_string()];
            let clock = session.clock_start(None, path.clone(), "model");
            let r = discover();
            session.clock_stop(clock);
            if let Err(e) = r {
                session.record(ayize_stdlib::testkit::TestResult {
                    path,
                    passed: false,
                    error: Some(e),
                    duration_ms: 0,
                    kind: "model",
                    fuzz_cases: None,
                    note: None,
                    values: None,
                });
                return;
            }
        }
        let Some(contracts) = found.take() else { return };
        let s = Suite { name, f: &f, contracts, trained: OnceCell::new() };
        let has = |c: &str| s.contracts.has(c);
        if has("Trainable") {
            // Sem treino não há mais nada a verificar, e a mesma falha repetia-se em todas.
            if !case("training result", &|| s.training_result()) && s.ready().is_err() {
                return;
            }
            case("loss goes down", &|| s.loss_goes_down());
            case("same seed, same result", &|| s.same_seed());
        }
        for verb in s.contracts.verbs() {
            case(verb.method(), &|| s.shape(verb));
        }
        if has("Persistent") {
            case("save and load", &|| s.save_and_load());
            case("config", &|| s.config());
            case("broken file", &|| s.broken_file());
        }
        case("bad input", &|| s.bad_input());
    });
}
