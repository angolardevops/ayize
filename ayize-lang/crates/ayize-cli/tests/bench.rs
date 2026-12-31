//! `ayize bench <ficheiro>`: o que promete sem depender da velocidade da máquina. As contagens de
//! alocações são exactas, e por isso servem para provar que um corpo correu; os tempos só se comparam
//! aqui com margens enormes.

use ayize_stdlib::json::{self, Json};
use std::path::PathBuf;
use std::process::{Command, Output};

/// Um directório só deste teste: as baselines ficam no directório actual.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ayize_bench_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("mkdir");
        Dir(d)
    }
    fn write(&self, src: &str) {
        std::fs::write(self.0.join("b.az"), src).expect("write");
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ayize")).arg("bench").args(args).current_dir(&self.0).output().expect("launch ayize")
    }
    /// A corrida mais curta que ainda dá um intervalo.
    fn quick(&self, args: &[&str]) -> Output {
        self.run(&[&["b.az", "--rounds", "3", "--target-ms", "2"], args].concat())
    }
    fn json(&self, file: &str) -> Json {
        json::parse(&std::fs::read_to_string(self.0.join(file)).expect("read json")).expect("valid json")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn num(j: &Json) -> f64 {
    match j {
        Json::Num(x) => *x,
        Json::Int(n) => *n as f64,
        other => panic!("not a number: {other:?}"),
    }
}
fn list(j: Option<&Json>) -> &[Json] {
    match j {
        Some(Json::Array(v)) => v,
        other => panic!("not a list: {other:?}"),
    }
}

#[test]
fn mede_em_varios_processos_e_grava_o_json() {
    let d = Dir::new("json");
    d.write("fn bench_soma() { let mut s = 0  for i in 0..3 { s += i } }"); // curto: calibra várias iterações mesmo com carga
    let o = d.quick(&["--out", "r.json"]);
    assert!(o.status.success(), "{}{}", stdout(&o), stderr(&o));
    let text = stdout(&o);
    assert!(text.contains("bench_soma") && ["95% interval", "cv", "allocs/iter"].iter().all(|c| text.contains(c)), "{text}");
    let j = d.json("r.json");
    let r = &list(j.get("results"))[0];
    assert_eq!(list(r.get("samples_ns")).len(), 3, "um valor por processo");
    let s = r.get("ns_per_iter").unwrap();
    let ci = list(s.get("ci95"));
    let median = num(s.get("median").unwrap());
    assert!(num(&ci[0]) <= median && median <= num(&ci[1]) && median > 0.0);
    assert!(list(r.get("iters")).iter().all(|n| num(n) > 1.0), "um corpo curto calibra mais do que uma iteração");
}

/// A garantia de que o trabalho não é eliminado: cada corpo descarta uma string, e ela é alocada.
#[test]
fn um_resultado_que_ninguem_usa_e_calculado() {
    let d = Dir::new("keep");
    d.write(
        r#"fn faz(n: int) -> string { return "k" + str(n) }
fn bench_chamada() { faz(3) }
fn bench_variavel() { let _x = "k" + str(3) }
fn bench_devolve() -> string { return "k" + str(3) }
fn bench_vazio() { }"#,
    );
    let o = d.quick(&["--out", "r.json"]);
    assert!(o.status.success(), "{}{}", stdout(&o), stderr(&o));
    let j = d.json("r.json");
    let allocs = |name: &str| {
        let r = list(j.get("results")).iter().find(|r| matches!(r.get("name"), Some(Json::Str(s)) if s == name)).unwrap();
        num(r.get("allocs_per_iter").unwrap())
    };
    let empty = allocs("bench_vazio");
    for b in ["bench_chamada", "bench_variavel", "bench_devolve"] {
        assert!(allocs(b) >= empty + 1.0, "{b}: {} contra {empty}", allocs(b));
    }
    assert!(stdout(&o).contains("close to the cost of calling an empty function"), "{}", stdout(&o));
}

#[test]
fn tamanhos_setup_e_crescimento() {
    let d = Dir::new("sizes");
    d.write(
        r#"fn setup_soma(n: int) -> list<int> { return (0..n).map(fn(i) => i) }
fn bench_soma(xs: list<int>) { let mut s = 0  for x in xs { s += x } }
fn bench_n(n: int) { let mut s = 0  for i in 0..n { s += i } }"#,
    );
    let o = d.quick(&["--sizes", "100,3000", "--out", "r.json"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{text}{}", stderr(&o));
    for l in ["bench_soma n=100", "bench_soma n=3000", "bench_n n=100", "bench_n n=3000"] {
        assert!(text.contains(l), "falta {l}:\n{text}");
    }
    let j = d.json("r.json");
    for b in ["bench_soma", "bench_n"] {
        let k = num(j.get("growth_exponent").unwrap().get(b).unwrap());
        assert!((0.4..1.6).contains(&k), "{b} é linear, deu n^{k}");
    }
    let default = d.quick(&["--filter", "bench_n"]);
    assert!(stdout(&default).contains("n=10000") && !stdout(&default).contains("bench_soma"), "{}", stdout(&default));
}

#[test]
fn assinaturas_que_nao_se_podem_medir_dizem_porque() {
    let d = Dir::new("sig");
    d.write(
        "fn setup_a(n: int) -> list<int> { return [n] }\nfn bench_a() { }\nfn bench_b(x: int, y: int) { }\n\
         fn setup_c(n: int) -> list<int> { return [n] }\nfn bench_c(xs: list<int>) { xs.push(1) }\nfn bench_ok() { }",
    );
    let o = d.quick(&["--sizes", "2"]);
    let text = stdout(&o);
    assert!(!o.status.success(), "{text}");
    assert!(text.contains("the value of `setup_a` would be ignored"), "{text}");
    assert!(text.contains("at most one parameter"), "{text}");
    assert!(text.contains("`bench_c` changes the value prepared by `setup_c`"), "{text}");
    assert!(text.contains("bench_ok"), "os outros correm na mesma:\n{text}");
}

#[test]
fn baseline_deteta_a_regressao_e_aceita_a_melhoria() {
    let d = Dir::new("base");
    let src = |n: u32| format!("fn bench_x() {{ let mut s = 0  for i in 0..{n} {{ s += i }} }}");
    // 100 vezes mais trabalho: vê-se em qualquer máquina, por mais carregada que esteja.
    d.write(&src(200));
    let o = d.quick(&["--save-baseline", "antes"]);
    assert!(o.status.success(), "{}{}", stdout(&o), stderr(&o));
    let saved = d.json(".ayize/bench/antes.json");
    d.write(&src(20_000));
    let slow = d.quick(&["--baseline", "antes", "--save-baseline", "antes"]);
    assert_eq!(slow.status.code(), Some(1), "{}", stdout(&slow));
    assert!(stdout(&slow).contains("SLOWER"), "{}", stdout(&slow));
    assert_eq!(d.json(".ayize/bench/antes.json"), saved, "uma regressão não substitui a baseline");
    let high = d.quick(&["--baseline", "antes", "--threshold", "10000000"]);
    assert!(high.status.success(), "{}", stdout(&high));
    d.write(&src(2));
    let fast = d.quick(&["--baseline", "antes"]);
    assert!(fast.status.success() && stdout(&fast).contains("faster"), "{}", stdout(&fast));
}

#[test]
fn baseline_de_outra_maquina_e_recusada() {
    let d = Dir::new("machine");
    d.write("fn bench_x() { }");
    assert!(d.quick(&["--save-baseline", "m"]).status.success());
    let p = d.0.join(".ayize/bench/m.json");
    let text = std::fs::read_to_string(&p).unwrap();
    let Some(Json::Str(here)) = json::parse(&text).unwrap().get("meta").and_then(|m| m.get("platform")).cloned() else {
        panic!("no platform")
    };
    std::fs::write(&p, text.replace(&here, "plan9-mips")).unwrap();
    let o = d.quick(&["--baseline", "m"]);
    assert!(!o.status.success() && stderr(&o).contains("another machine"), "{}", stderr(&o));
}

#[test]
fn pedidos_impossiveis_sao_erros() {
    let d = Dir::new("bad");
    d.write("fn bench_x() { }");
    for (args, want) in [
        (&["--filter", "nada"][..], "matches none of the 1 benchmarks"),
        (&["--sizes", "10"], "no benchmark takes a size"),
        (&["--sizes", "0"], "positive numbers"),
        (&["--baseline", "nunca"], "no baseline `nunca`"),
        (&["--baseline", "../x"], "invalid baseline name"),
        (&["--threshold", "-1"], "--threshold"),
        (&["--against", "go"], "can only apply to `ayize bench compare`"),
    ] {
        // `--threshold -1` lê-se como outra opção se não for com `=`.
        let args: Vec<String> = match args {
            ["--threshold", v] => vec![format!("--threshold={v}")],
            _ => args.iter().map(|s| s.to_string()).collect(),
        };
        let o = d.quick(&args.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(!o.status.success() && stderr(&o).contains(want), "{args:?}: {}", stderr(&o));
    }
    let o = d.run(&["b.az", "--rounds", "2"]);
    assert!(!o.status.success() && stderr(&o).contains("--rounds must be at least 3"), "{}", stderr(&o));
    let o = d.run(&["compare", "--filter", "x"]);
    assert!(!o.status.success() && stderr(&o).contains("--filter does not apply here"), "{}", stderr(&o));
}

/// Uma suite só com Ayize e Python, que não precisa de compilar nada.
const PY_SUITE: &str = "[startup]\ninterp = \"empty.az\"\npython = \"empty.py\"\n\n\
    [[workload]]\nname = \"w\"\ninterp = \"b.az\"\npython = \"b.py\"\n";

fn py_suite(name: &str, suite: &str) -> Dir {
    let d = Dir::new(name);
    for (f, text) in [
        ("suite.toml", suite),
        ("empty.az", "print(1)"),
        ("empty.py", "print(1)"),
        ("b.az", "let mut s = 0\nfor i in 0..200000 { s += i }\nprint(s)"),
        ("b.py", "print(sum(range(200000)))"),
    ] {
        std::fs::write(d.0.join(f), text).unwrap();
    }
    d
}

fn text(j: &Json, k: &str) -> String {
    match j.get(k) {
        Some(Json::Str(s)) => s.clone(),
        other => panic!("`{k}` is not a string: {other:?}"),
    }
}

fn compare(d: &Dir, args: &[&str]) -> Output {
    d.run(&[&["compare", "--dir", ".", "--rounds", "3"], args].concat())
}

/// Uma referência ignorada em silêncio dava um relatório sem ela e exit 0.
#[test]
fn referencia_que_nao_existe_ou_sem_programa_e_erro() {
    let d = py_suite("against", PY_SUITE);
    for (against, want) in [("ruby", "unknown reference `ruby`"), ("python,go", "no selected workload has a `go` program")] {
        let o = compare(&d, &["--against", against]);
        assert!(!o.status.success() && stderr(&o).contains(want), "{against}: {}", stderr(&o));
    }
    let o = compare(&d, &["--against", "python", "--python", "nao-existe-este-python"]);
    assert!(!o.status.success() && stderr(&o).contains("does not run") && stderr(&o).contains("--python"), "{}", stderr(&o));
}

#[test]
fn compara_com_python_e_separa_o_arranque() {
    let d = py_suite("python", PY_SUITE);
    let o = compare(&d, &["--against", "python", "--out", "r.json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stderr(&o).contains("interpreter vs interpreter") && stderr(&o).contains("= startup"), "{}", stderr(&o));
    let j = d.json("r.json");
    assert!(text(j.get("meta").unwrap(), "python").contains("Python 3."), "a versão fica registada");
    let r = &list(j.get("results"))[0];
    let (total, start) = (list(r.get("samples_ms")), list(r.get("samples_startup_ms")));
    assert_eq!((total.len(), start.len()), (3, 3), "um arranque por ronda");
    let c = &list(j.get("comparisons"))[0];
    assert_eq!((text(c, "category").as_str(), text(c, "impl").as_str(), text(c, "against").as_str()), ("interpreter", "ayize-interp", "python"));
}

/// A nota de um workload assimétrico só aparecia numa parte do JSON, longe do veredicto.
#[test]
fn a_nota_acompanha_o_veredicto_assimetrico() {
    let d = py_suite("asym", &format!("{PY_SUITE}category = \"library\"\nasymmetric = [\"python\"]\nnote = \"porque sim\"\n"));
    let o = compare(&d, &["--against", "python", "--out", "r.json"]);
    let err = stderr(&o);
    assert!(o.status.success() && err.contains("library vs library") && err.contains("ASYMMETRIC") && err.contains("note: porque sim"), "{err}");
    let j = d.json("r.json");
    let c = &list(j.get("comparisons"))[0];
    assert_eq!((c.get("asymmetric"), text(c, "note").as_str()), (Some(&Json::Bool(true)), "porque sim"));
}

#[test]
fn suite_com_erros_e_recusada_antes_de_medir() {
    for (extra, want) in [
        ("pyton = \"b.py\"\n", "unknown key `pyton`"),
        ("asymmetric = [\"python\"]\n", "needs a `note`"),
        ("category = \"outra\"\n", "must be `language` or `library`"),
    ] {
        let d = py_suite("invalid", &format!("{PY_SUITE}{extra}"));
        let o = compare(&d, &["--against", "python"]);
        assert!(!o.status.success() && stderr(&o).contains(want), "{extra}: {}", stderr(&o));
    }
}

#[test]
fn saidas_diferentes_ou_um_programa_avariado_nao_dao_veredicto() {
    let d = py_suite("differ", PY_SUITE);
    std::fs::write(d.0.join("b.py"), "print(0)").unwrap();
    let o = compare(&d, &["--against", "python"]);
    let err = stderr(&o);
    assert!(!o.status.success() && err.contains("INVALID, no verdict") && err.contains("printed \"0\""), "{err}");
    std::fs::write(d.0.join("b.py"), "raise ValueError('avaria')").unwrap();
    let o = compare(&d, &["--against", "python"]);
    assert!(!o.status.success() && stderr(&o).contains("b.py (python) failed: ValueError: avaria"), "{}", stderr(&o));
}

/// O que o `init` cria corre logo, sem `--dir`; uma segunda vez não toca em nada.
#[test]
fn init_cria_uma_suite_que_corre() {
    let d = Dir::new("init");
    let o = d.run(&["init"]);
    assert!(o.status.success() && stdout(&o).contains("created bench/suite.toml"), "{}{}", stdout(&o), stderr(&o));
    for f in ["bench/hello.az", "bench/primes.az"] {
        let o = Command::new(env!("CARGO_BIN_EXE_ayize")).args(["fmt", "--check", f]).current_dir(&d.0).output().unwrap();
        assert!(o.status.success(), "{f}: {}", stderr(&o));
    }
    let o = d.run(&["compare", "--against", "python", "--rounds", "3", "--out", "r.json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(text(&list(d.json("r.json").get("results"))[0], "stdout"), "9592");
    std::fs::write(d.0.join("bench/suite.toml"), "meu").unwrap();
    let o = d.run(&["init"]);
    assert!(!o.status.success() && stderr(&o).contains("already exists; nothing was changed"), "{}", stderr(&o));
    assert_eq!(std::fs::read_to_string(d.0.join("bench/suite.toml")).unwrap(), "meu");
}

/// Cada JSON diz onde, com quê e como foi medido.
#[test]
fn o_json_regista_a_maquina_e_o_comando() {
    let d = Dir::new("meta");
    d.write("fn bench_x() { }");
    assert!(d.quick(&["--out", "r.json"]).status.success());
    let j = d.json("r.json");
    let meta = j.get("meta").unwrap();
    let command = text(meta, "command");
    assert!(command.starts_with("ayize bench b.az") && command.contains("--out r.json"), "{command}");
    assert!(num(meta.get("cores").unwrap()) >= 1.0 && num(meta.get("unix_time").unwrap()) > 1.7e9);
    for k in ["platform", "os", "cpu", "commit", "dirty", "load_before", "power", "cpu_frequency", "ayize_version"] {
        assert!(meta.get(k).is_some(), "falta `{k}` (pode ser nulo, mas não omitido)");
    }
}

/// O mesmo binário dos dois lados, sem limite para o ruído; e um binário que não serve é um erro.
#[test]
fn outro_ayize_corre_em_rondas_alternadas() {
    let d = Dir::new("ab");
    d.write("fn bench_x() { let mut s = 0  for i in 0..200 { s += i } }");
    let me = env!("CARGO_BIN_EXE_ayize");
    let o = d.quick(&["--base-ayize", me, "--threshold", "10000000", "--out", "r.json"]);
    assert!(o.status.success() && stdout(&o).contains("against the base `ayize "), "{}{}", stdout(&o), stderr(&o));
    let c = &list(d.json("r.json").get("comparisons")).to_vec()[0];
    assert!(num(c.get("ratio").unwrap()) > 0.0 && text(c, "name") == "bench_x");
    let r = d.run(&["report", "r.json"]);
    assert!(stdout(&r).contains("Against the base") && stdout(&r).contains("bench_x"), "{}{}", stdout(&r), stderr(&r));

    for (exe, want) in [("nao-ha", "is not a file"), ("b.az", "is not an ayize binary")] {
        let o = d.quick(&["--base-ayize", exe]);
        assert!(!o.status.success() && stderr(&o).contains(want), "{exe}: {}", stderr(&o));
    }
}

#[test]
fn report_mostra_compara_e_recusa_outra_maquina() {
    let d = Dir::new("report");
    let src = |n: u32| format!("fn bench_x() {{ let mut s = 0  for i in 0..{n} {{ s += i }} }}");
    d.write(&src(200));
    assert!(d.quick(&["--out", "a.json"]).status.success());
    d.write(&src(20_000));
    assert!(d.quick(&["--out", "b.json"]).status.success());

    let o = d.run(&["report", "a.json", "b.json"]);
    assert!(o.status.success() && stdout(&o).contains("worse"), "{}{}", stdout(&o), stderr(&o));
    for (format, want) in [("markdown", "| bench\\_x |"), ("html", "<!DOCTYPE html>")] {
        let o = d.run(&["report", "a.json", "--format", format, "--out", "r"]);
        let text = std::fs::read_to_string(d.0.join("r")).unwrap_or_default();
        assert!(o.status.success() && text.contains(want) && text.contains("ayize bench b.az"), "{text}{}", stderr(&o));
    }

    let a = std::fs::read_to_string(d.0.join("a.json")).unwrap();
    let here = text(d.json("a.json").get("meta").unwrap(), "platform");
    std::fs::write(d.0.join("other.json"), a.replace(&here, "plan9-mips")).unwrap();
    std::fs::write(d.0.join("x.json"), "{}").unwrap();
    for (args, want) in [
        (vec!["report", "other.json", "b.json"], "different machines"),
        (vec!["report", "x.json"], "not a result of `ayize bench`"),
        (vec!["report"], "one or two JSON files expected"),
        (vec!["report", "a.json", "--rounds", "3"], "--rounds"),
    ] {
        let o = d.run(&args);
        assert!(!o.status.success() && stderr(&o).contains(want), "{args:?}: {}", stderr(&o));
    }
}

/// Uma diferença enorme é vista, e o JSON diz o mesmo que o ecrã.
#[test]
fn cmd_compara_dois_comandos() {
    let d = Dir::new("cmd");
    let ayize = env!("CARGO_BIN_EXE_ayize");
    d.write("print(1)");
    std::fs::write(d.0.join("lento.az"), "import time\ntime.sleep(0.4)").unwrap();
    let (fast, slow) = (format!("'{ayize}' run b.az"), format!("'{ayize}' run lento.az"));
    let o = d.run(&["cmd", &fast, &slow, "--rounds", "3", "--out", "r.json"]);
    assert!(o.status.success() && stdout(&o).contains("[1] vs [2]  time better"), "{}{}", stdout(&o), stderr(&o));
    let j = d.json("r.json");
    let c = &list(j.get("comparisons"))[0];
    assert_eq!((text(c, "command"), text(c, "against"), text(c, "time")), (fast.clone(), slow, "better".into()));
    assert_eq!(list(list(j.get("results"))[1].get("samples_ms")).len(), 3);

    let o = d.run(&["cmd", &fast, "--rounds", "3"]);
    assert!(o.status.success() && !stdout(&o).contains(" vs "), "um só comando mede-se sem veredicto: {}", stdout(&o));
}

/// Um comando que falha não pode dar um tempo: costuma ser o mais rápido.
#[test]
fn cmd_recusa_o_que_nao_consegue_medir() {
    let d = Dir::new("cmderr");
    d.write("import os\nos.exit(3)");
    let ayize = env!("CARGO_BIN_EXE_ayize");
    let failing = format!("'{ayize}' run b.az");
    let version = format!("'{ayize}' --version");
    for (args, want) in [
        (vec!["cmd"], "no command to measure"),
        (vec!["cmd", version.as_str(), failing.as_str()], "exited with 3"),
        (vec!["cmd", "a | b"], "shell syntax"),
        (vec!["cmd", "nao-existe-este-comando"], "cannot run `nao-existe-este-comando`"),
        (vec!["cmd", version.as_str(), "--rounds", "2"], "at least 3"),
        (vec!["cmd", version.as_str(), "--suite", "cpu"], "--suite does not apply here"),
        (vec!["b.az", "outro.az"], "unexpected argument `outro.az`"),
    ] {
        let o = d.run(&args);
        assert!(!o.status.success() && stderr(&o).contains(want), "{args:?}: {}", stderr(&o));
    }
}
