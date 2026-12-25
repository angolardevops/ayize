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
    assert!(text.contains("bench_soma") && text.contains("95% [") && text.contains("cv ") && text.contains("alloc"), "{text}");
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
        r#"fn faz(n) { return "k" + str(n) }
fn bench_chamada() { faz(3) }
fn bench_variavel() { let _x = "k" + str(3) }
fn bench_devolve() { return "k" + str(3) }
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
        r#"fn setup_soma(n) { return (0..n).map(fn(i) => i) }
fn bench_soma(xs) { let mut s = 0  for x in xs { s += x } }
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
        "fn setup_a(n) { return [n] }\nfn bench_a() { }\nfn bench_b(x, y) { }\n\
         fn setup_c(n) { return [n] }\nfn bench_c(xs) { xs.push(1) }\nfn bench_ok() { }",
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

/// `--against python` era ignorado: corria só a Ayize e saía com 0.
#[test]
fn referencia_desconhecida_no_compare_e_erro() {
    let d = Dir::new("against");
    std::fs::write(d.0.join("suite.toml"), "[[workload]]\nname = \"w\"\ninterp = \"b.az\"\n").unwrap();
    d.write("print(1)");
    let o = d.run(&["compare", "--dir", ".", "--against", "python", "--rounds", "3"]);
    assert!(!o.status.success(), "{}", stdout(&o));
    assert!(stderr(&o).contains("unknown reference `python`") && stderr(&o).contains("rust, go"), "{}", stderr(&o));
}
