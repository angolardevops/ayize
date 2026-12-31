//! `ayize run --trace` (AEP-0033 F2), de ponta a ponta: o ficheiro cumpre o formato *Chrome Trace
//! Event*, e mostra onde e porque é que uma tarefa esteve parada.

use ayize_stdlib::json::Json;
use std::collections::BTreeMap;
use std::process::{Command, Output};

struct Trace {
    out: Output,
    events: Vec<BTreeMap<String, Json>>,
}

fn object(j: &Json) -> BTreeMap<String, Json> {
    match j {
        Json::Object(kv) => kv.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        other => panic!("esperava um objecto: {other:?}"),
    }
}

fn number(j: &Json) -> f64 {
    match j {
        Json::Int(n) => *n as f64,
        Json::Num(x) => *x,
        other => panic!("esperava um número: {other:?}"),
    }
}

fn run(tag: &str, sched: &str, src: &str) -> Trace {
    let d = std::env::temp_dir().join(format!("ayize-trace-{tag}-{sched}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("p.az"), src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .current_dir(&d)
        .env("AYIZE_SCHED", sched)
        .args(["run", "--trace", "p.az"])
        .output()
        .unwrap();
    let text = std::fs::read_to_string(d.join("traco.json")).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let _ = std::fs::remove_dir_all(&d);
    let root = object(&ayize_stdlib::json::parse(&text).expect("JSON válido"));
    let Json::Array(events) = &root["traceEvents"] else { panic!("traceEvents tem de ser uma lista") };
    let t = Trace { out, events: events.iter().map(object).collect() };
    t.check_format();
    t
}

fn is(e: &BTreeMap<String, Json>, key: &str, want: &str) -> bool {
    matches!(e.get(key), Some(Json::Str(s)) if s == want)
}

impl Trace {
    /// O que o formato exige: os campos de cada tipo de acontecimento, e fatias da mesma faixa que se
    /// aninham ou não se tocam.
    fn check_format(&self) {
        let mut tracks: BTreeMap<(u64, u64), Vec<(f64, f64)>> = BTreeMap::new();
        for e in &self.events {
            let Some(Json::Str(ph)) = e.get("ph") else { panic!("sem `ph`: {e:?}") };
            assert!(matches!(e.get("name"), Some(Json::Str(_))) && e.contains_key("pid"), "{e:?}");
            match ph.as_str() {
                "M" => assert!(object(&e["args"]).contains_key("name"), "{e:?}"),
                "i" => assert!(number(&e["ts"]) >= 0.0 && e.contains_key("tid"), "{e:?}"),
                "X" => {
                    let (ts, dur) = (number(&e["ts"]), number(&e["dur"]));
                    assert!(ts >= 0.0 && dur >= 0.0, "{e:?}");
                    let track = (number(&e["pid"]) as u64, number(&e["tid"]) as u64);
                    tracks.entry(track).or_default().push((ts, ts + dur));
                }
                other => panic!("tipo inesperado {other}: {e:?}"),
            }
        }
        for (track, slices) in tracks {
            for (i, a) in slices.iter().enumerate() {
                for b in &slices[i + 1..] {
                    // folga de 1 ns: os tempos são decimais lidos como `f64`.
                    let apart = a.1 <= b.0 + 0.001 || b.1 <= a.0 + 0.001;
                    let nested = (a.0 <= b.0 && b.1 <= a.1 + 0.001) || (b.0 <= a.0 && a.1 <= b.1 + 0.001);
                    assert!(apart || nested, "faixa {track:?}: {a:?} e {b:?} cruzam-se");
                }
            }
        }
    }

    fn named(&self, name: &str) -> Vec<&BTreeMap<String, Json>> {
        self.events.iter().filter(|e| is(e, "name", name) && !is(e, "ph", "M")).collect()
    }

    fn in_function(&self, name: &str, function: &str) -> usize {
        self.named(name).iter().filter(|e| is(&object(&e["args"]), "function", function)).count()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.out.stderr).into_owned()
    }
}

#[test]
fn produtor_consumidor_mostra_as_esperas_no_canal() {
    let src = "import time\n\
        fn produz(c: chan<int>) {\n for i in [1, 2, 3] {\n time.sleep(0.005)\n c <- i\n }\n close(c)\n}\n\
        fn main() {\n let c = chan(0)\n spawn produz(c)\n let mut t = 0\n for v in c { t = t + v }\n print(t)\n}\n";
    for sched in ["threads", "green"] {
        let t = run("canal", sched, src);
        assert!(t.out.status.success(), "{}", t.stderr());
        assert_eq!(String::from_utf8_lossy(&t.out.stdout), "6\n", "o traço não muda o stdout");
        assert!(t.in_function("chan.recv", "main") >= 3, "{sched}: {:?}", t.events);
        assert!(t.in_function("chan.send", "produz") >= 3, "{sched}: {:?}", t.events);
        assert!(t.in_function("external", "produz") >= 3, "{sched}: {:?}", t.events);
        assert_eq!((t.named("task.spawn").len(), t.named("task.end").len()), (1, 1), "{sched}");
        assert!(t.events.iter().any(|e| is(e, "ph", "M") && is(&object(&e["args"]), "name", "produz#1")));
        assert!(t.named("run").len() >= 6, "{sched}");
    }
}

#[test]
fn spans_aninhados_com_atributos_e_falhas() {
    let t = run(
        "span",
        "green",
        "import trace\nimport time\n\
         fn main() {\n let c = chan(1)\n let r = trace.span(\"fora\", fn() {\n\
         let v = trace.span(\"dentro\", fn() {\n time.sleep(0.002)\n return 1\n }, attrs: {\"ficheiro\": \"x\\\"y\", \"n\": 3})\n\
         c <- v\n return v + 1\n })\n print(r)\n print(is_err(trace.span(\"mau\", fn() => Err(\"e\"))))\n}\n",
    );
    assert!(t.out.status.success(), "{}", t.stderr());
    assert_eq!(String::from_utf8_lossy(&t.out.stdout), "2\ntrue\n");
    let [outer, inner, bad] = ["fora", "dentro", "mau"].map(|n| t.named(n)[0].clone());
    assert!(number(&outer["ts"]) <= number(&inner["ts"]) && number(&outer["dur"]) >= number(&inner["dur"]));
    assert!(number(&inner["dur"]) >= 2000.0, "microssegundos: {inner:?}");
    let attrs = object(&object(&inner["args"])["attrs"]);
    assert!(is(&attrs, "ficheiro", "x\"y") && attrs["n"] == Json::Int(3), "{attrs:?}");
    assert_eq!(object(&bad["args"]).get("failed"), Some(&Json::Bool(true)));
}

#[test]
fn o_ficheiro_sai_quando_o_programa_falha() {
    let t = run("erro", "threads", "fn w() {\n let xs = [1]\n print(xs[5])\n}\nfn main() {\n let c: chan<int> = chan(0)\n spawn w()\n <-c\n}\n");
    assert!(!t.out.status.success());
    let end = object(&t.named("task.end")[0]["args"]);
    assert!(end["ok"] == Json::Bool(false) && matches!(&end["error"], Json::Str(e) if e.contains("E0502")), "{end:?}");

    let t = run("exit", "threads", "import os\nimport trace\nfn main() { trace.span(\"s\", fn() { os.exit(3) }) }\n");
    assert_eq!(t.out.status.code(), Some(3), "{}", t.stderr());
}

#[test]
fn argumentos_invalidos_falham_antes_de_correr() {
    let d = std::env::temp_dir().join(format!("ayize-trace-args-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("p.az"), "fn main() { print(\"correu\") }\n").unwrap();
    for args in [&["--trace=nao/existe.json"][..], &["--trace", "--jit"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .current_dir(&d)
            .arg("run")
            .args(args)
            .arg("p.az")
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}: {out:?}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Os spans abertos quando o programa acaba aparecem, e encaixados.
#[test]
fn um_span_aberto_no_fim_aparece_por_acabar() {
    let src = "import os\nimport trace\nfn main() {\n trace.span(\"fora\", fn() { trace.span(\"dentro\", fn() { os.exit(3) }) })\n}\n";
    for sched in ["threads", "green"] {
        let t = run("aberto", sched, src);
        assert_eq!(t.out.status.code(), Some(3));
        for name in ["fora", "dentro"] {
            let e = t.events.iter().find(|e| is(e, "name", name)).unwrap_or_else(|| panic!("falta {name}"));
            assert!(object(&e["args"]).contains_key("unfinished"), "{e:?}");
        }
    }
}
