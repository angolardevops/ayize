//! `ayize test --model` (AEP-0069 §7): os modelos da biblioteca e um escrito em Ayize passam, e cada
//! verificação apanha o defeito que lhe cabe.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ayize-model-suite-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn write(&self, name: &str, text: &str) -> &Dir {
        std::fs::write(self.0.join(name), text).unwrap();
        self
    }

    /// O código de saída e o relatório.
    fn test(&self, args: &[&str]) -> (i32, String) {
        run(&self.0, args)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("test").args(args).current_dir(dir).output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stderr).into_owned())
}

/// Um modelo minúsculo que cumpre tudo. Cada defeito troca uma linha.
const MODEL: &str = r#"import checkpoint
import linalg
import nn
import os
import time

struct M { w: Var, size: int, calls: list<int> }

fn new(seed: int) -> Result<M, string> {
    return Ok(M { w: nn.param(linalg.randn(1, 2, seed)), size: 2, calls: [] })
}

impl M {
    fn weights(self) -> list<float> { return self.w.value().to_list() }
    fn train(self, data: dyn, config: TrainConfig) -> Result<TrainResult, string> {
        if config.steps == nil { return Err("give me steps") }
        let w = self.weights()
        self.w.set_value(linalg.matrix(1, 2, [w[0] / 2.0, w[1] / 2.0])?)
        return Ok(TrainResult { loss: 0.5, first_loss: 2.0, final_loss: 0.5, steps: config.steps, epochs: 1 })
    }
    fn predict(self, input: dyn) -> dyn { return self.weights() }
    fn generate(self, prompt: list<int>, max_tokens: int, temperature: float, seed: int) -> list<int> {
        return if max_tokens > 0 { prompt + [7] } else { prompt }
    }
    fn embed(self, input: dyn) -> list<float> { return self.weights() }
    fn config(self) -> map<string, dyn> { return {"size": self.size} }
    fn save(self, path: string) -> Result<(), string> { return checkpoint.save_tensors(path, {"w": self.w}) }
    fn load(self, path: string) -> Result<(), string> {
        let (t, _) = checkpoint.load_tensors(path)?
        self.w.set_value(t["w"])
        return Ok(nil)
    }
}

@model
fn tiny() -> ModelCase {
    return ModelCase {
        create: fn(seed: int) => new(seed),
        data: [1],
        config: TrainConfig { steps: 3 },
        input: [1, 2],
    }
}
"#;

fn with(from: &str, to: &str) -> String {
    assert_eq!(MODEL.matches(from).count(), 1, "{from}");
    MODEL.replace(from, to)
}

/// As verificações que falharam.
fn failed(report: &str) -> Vec<&str> {
    report.lines().filter_map(|l| l.trim().strip_prefix("FAIL tiny › ")).collect()
}

#[test]
fn os_modelos_da_biblioteca_e_um_escrito_em_ayize_passam() {
    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models");
    let (code, out) = run(&models, &["--model", "."]);
    assert_eq!(code, 0, "{out}");
    for line in [
        "contract  Gpt: Trainable, Generator, Embedder, Persistent",
        "contract  Llama: Trainable, Generator, Embedder, Persistent",
        "contract  Classifier: Trainable, Predictor, Persistent",
        "contract  linreg.Linear: Trainable, Predictor, Persistent",
        "38 passed",
    ] {
        assert!(out.contains(line), "falta `{line}`:\n{out}");
    }
}

#[test]
fn cada_defeito_e_apanhado_pela_sua_verificacao() {
    let d = Dir::new("defeitos");
    let (code, out) = d.write("m.az", MODEL).test(&["m.az"]);
    assert_eq!((code, failed(&out)), (0, vec![]), "{out}");
    assert!(out.contains("contract  M: Trainable, Predictor, Generator, Embedder, Persistent"), "{out}");

    let result = "loss: 0.5, first_loss: 2.0, final_loss: 0.5, steps: config.steps";
    let body = "fn predict(self, input: dyn) -> dyn { return self.weights() }";
    let load = "        let (t, _) = checkpoint.load_tensors(path)?\n";
    let cases: &[(&str, &str, &str, &[&str], &str)] = &[
        ("loss NaN", result, "loss: 0.0 / 0.0, first_loss: 2.0, final_loss: 0.5, steps: config.steps", &["training result"], "a loss must be a finite number"),
        ("passos", result, "loss: 0.5, first_loss: 2.0, final_loss: 0.5, steps: 1", &["training result"], "asks for `steps: 3`, and the TrainResult says 1"),
        ("treino que falha", "if config.steps == nil {", "if true {", &["training result"], "give me steps"),
        ("não aprende", result, "loss: 2.0, first_loss: 2.0, final_loss: 2.0, steps: config.steps", &["loss goes down"], "started at 2 and ended at 2"),
        ("ignora a seed", "    return Ok(M { w: nn.param(linalg.randn(1, 2, seed))", "    time.sleep(0.005)\n    return Ok(M { w: nn.param(linalg.randn(1, 2, time.unix_millis()))", &["same seed, same result"], "two models created with seed"),
        ("muda de resposta", body, "fn predict(self, input: dyn) -> dyn { self.calls.push(1)  return self.calls.len() }", &["predict", "save and load", "broken file"], "two different answers"),
        ("perde o prompt", "{ prompt + [7] }", "{ [7] }", &["generate"], "must start with the prompt [1, 2], got [7]"),
        ("ids a mais", "else { prompt }", "else { prompt + [7] }", &["generate"], "at most 0 new ids, and gave 1"),
        ("texto em vez de ids", "-> list<int> {\n        return if max_tokens > 0 { prompt + [7] }", "-> dyn {\n        return if max_tokens > 0 { [1, 2, \"a\"] }", &["generate"], "must return a list of ids, got"),
        ("embedding vazio", "fn embed(self, input: dyn) -> list<float> { return self.weights() }", "fn embed(self, input: dyn) -> list<float> { return [] }", &["embed"], "list of finite floats, got []"),
        ("não lê", "        self.w.set_value(t[\"w\"])\n", "", &["save and load"], "does not answer like the one that saved it"),
        ("não grava", "return checkpoint.save_tensors(path, {\"w\": self.w})", "return Ok(nil)", &["save and load", "broken file"], "wrote no file"),
        ("config sem JSON", "{\"size\": self.size}", "{\"size\": self.w}", &["config"], "does not fit in JSON"),
        ("aceita um ficheiro partido", load, "        let (t, _) = match checkpoint.load_tensors(path) { Ok(x) => x  Err(e) => ({\"w\": self.w.value()}, {}) }\n", &["broken file"], "`load` of a missing file must return Err"),
        ("fica a meio", load, "        let old = self.w.value()\n        self.w.set_value(linalg.zeros([1, 2]))\n        let (t, _) = checkpoint.load_tensors(path)?\n", &["broken file"], "no longer answers as before"),
        ("acaba o processo", body, "fn predict(self, input: dyn) -> dyn { if input == nil { os.exit(0) }  return self.weights() }", &["bad input"], "`os.exit(0)` ended the process"),
    ];
    for (name, from, to, checks, message) in cases {
        let (code, out) = d.write("m.az", &with(from, to)).test(&["--model", "m.az"]);
        assert_eq!((code, failed(&out)), (1, checks.to_vec()), "{name}\n{out}");
        assert!(out.contains(message), "{name}: falta `{message}`\n{out}");
    }
}

#[test]
fn o_relatorio_diz_que_contratos_encontrou() {
    let d = Dir::new("contratos");
    // Um `load` com um argumento a mais: o modelo deixa de ser Persistent, e diz-se porquê.
    let (code, out) = d.write("m.az", &with("fn load(self, path: string)", "fn load(self, path: string, strict: bool)")).test(&["m.az"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("not Persistent: `load` takes 2 argument(s), not 1"), "{out}");
    assert!(!out.contains("save and load"), "{out}");

    let none = "struct P { x: int }\n@model\nfn tiny() -> ModelCase { return ModelCase { create: fn(seed: int) => P { x: seed }, input: 1 } }\n";
    let (code, out) = d.write("m.az", none).test(&["m.az"]);
    assert_eq!((code, failed(&out)), (1, vec!["contract"]), "{out}");
    assert!(out.contains("[E0632] `P` meets no model contract"), "{out}");

    // Sem `Trainable`, `data` e `config` não fazem falta.
    let only = "struct P { x: int }\nimpl P { fn predict(self, input: int) -> int { return input * 2 } }\n\
                @model\nfn tiny() -> ModelCase { return ModelCase { create: fn(seed: int) => P { x: seed }, input: 1 } }\n";
    let (code, out) = d.write("m.az", only).test(&["m.az"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("contract  P: Predictor") && out.contains("3 passed"), "{out}");

    for (from, to, message) in [
        ("        config: TrainConfig { steps: 3 },\n", "", "the case has no `config`"),
        ("        data: [1],\n", "", "the case has no `data`"),
        ("create: fn(seed: int) => new(seed)", "create: fn(seed: int) => Err(\"no disk\")", "`create(1234)` returned Err: no disk"),
        ("create: fn(seed: int) => new(seed)", "create: 3", "field `ModelCase.create` expects"),
    ] {
        let (code, out) = d.write("m.az", &with(from, to)).test(&["m.az"]);
        assert!(code == 1 && out.contains(message), "falta `{message}`\n{out}");
    }
}

#[test]
fn a_opcao_model_corre_so_os_casos() {
    let d = Dir::new("opcao");
    d.write("m.az", &format!("{MODEL}\nfn test_outro() {{ let x = 1 }}\n"));
    let (code, out) = d.test(&["m.az"]);
    assert!(code == 0 && out.contains("test_outro"), "{out}");
    let (code, out) = d.test(&["--model", "m.az"]);
    assert!(code == 0 && !out.contains("test_outro") && out.contains("tiny"), "{out}");
    // Com `--filter`, as verificações escolhem-se pelo nome, como os outros testes.
    let (code, out) = d.test(&["--model", "--filter", "save", "m.az"]);
    assert!(code == 0 && out.contains("save and load") && out.contains("1 passed, 10 not selected"), "{out}");

    d.write("s.az", "fn test_x() { let x = 1 }\n");
    let (code, out) = d.test(&["--model", "s.az"]);
    assert!(code == 1 && out.contains("no model cases found in s.az") && out.contains("@model fn name() -> ModelCase"), "{out}");
    assert_eq!(d.test(&["--model", "--allow-empty", "s.az"]).0, 0);
}

/// Um modelo que não volta: o `--timeout` reprova a verificação, e o comando acaba.
#[test]
fn um_modelo_preso_nao_prende_o_comando() {
    let d = Dir::new("preso");
    let stuck = "struct P { x: int }\nfn make(seed: int) -> P { while true { let x = seed } return P { x: 1 } }\n\
                 @model\nfn tiny() -> ModelCase { return ModelCase { create: fn(seed: int) => make(seed), input: 1 } }\n";
    d.write("m.az", stuck);
    for args in [&["--timeout", "300ms", "m.az"][..], &["--timeout", "300ms", "--filter", "predict", "m.az"]] {
        let (code, out) = d.test(args);
        assert_eq!((code, failed(&out)), (1, vec!["contract"]), "{out}");
        assert!(out.contains("E0622"), "{out}");
    }
}

#[test]
fn a_anotacao_numa_funcao_tem_regras() {
    let d = Dir::new("anotacao");
    for (src, message) in [
        ("@model\nfn m(x: int) -> ModelCase { return nil }\n", "a `@model` function takes no parameters"),
        ("@model\nfn test_m() -> ModelCase { return nil }\n", "not both"),
        ("@model\nfn m() -> int { return 1 }\n", "must return a ModelCase, got"),
    ] {
        let (code, out) = d.write("m.az", src).test(&["m.az"]);
        assert!(code == 1 && out.contains(message), "falta `{message}`\n{out}");
    }
}
