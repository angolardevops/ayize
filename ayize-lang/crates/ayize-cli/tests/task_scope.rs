//! `task.scope` e `t.cancel()` (AEP-0030 F3): os casos que dependem do momento em que a paragem chega,
//! nos dois backends do escalonador.

use std::process::Command;
use std::time::{Duration, Instant};

/// Corre `src` em cada backend; devolve (código de saída, stdout, stderr) de cada um.
fn run(name: &str, files: &[(&str, &str)]) -> Vec<(i32, String, String)> {
    let dir = std::env::temp_dir().join(format!("ayize_scope_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (f, text) in files {
        std::fs::write(dir.join(f), text).unwrap();
    }
    let out = ["threads", "green"]
        .iter()
        .map(|backend| {
            let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
                .arg("run")
                .arg(dir.join("m.az"))
                .env("AYIZE_SCHED", backend)
                .output()
                .unwrap();
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            (o.status.code().unwrap_or(-1), text(&o.stdout), text(&o.stderr))
        })
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn check(name: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    for (c, out, err) in run(name, &[("m.az", src)]) {
        assert_eq!((c, out.trim()), (code, stdout), "{name}: {err}");
        assert!(err.contains(stderr), "{name}: {err}");
    }
}

/// O prazo passa enquanto a filha está a ser criada: tem de a apanhar.
#[test]
fn um_prazo_durante_o_spawn_apanha_a_filha() {
    let src = r#"
import task
fn f(c: chan<int>) -> int { return <- c }
fn main() {
    let c: chan<int> = chan()
    for _i in 0..200 {
        let r = task.scope(fn(s) { s.spawn(f, c) return 3 }, timeout: 0.0)
        if r.is_ok() { print("sem prazo") }
    }
    print("fim")
}
"#;
    for _ in 0..5 {
        check("spawn", src, 0, "fim", "");
    }
}

/// O `Err` do scope INTERNO de uma tarefa que ninguém mandou parar é uma falha como outra.
#[test]
fn o_prazo_de_um_scope_interno_nao_se_perde() {
    let base = r#"
import task
import time
fn slow() -> int { time.sleep(5.0) return 1 }
fn fetch() -> Result<dyn, dyn> { return task.scope(fn(s) { return s.spawn(slow).wait()? }, timeout: 0.02) }
"#;
    let outer = format!("{base}\nfn main() {{ print(task.scope(fn(s) {{ s.spawn(fetch) return 1 }})) }}\n");
    check("interno", &outer, 0, "Err(E0587: deadline exceeded)", "");
    let unwaited = format!("{base}\nfn main() {{\n    let _t = spawn fetch()\n    time.sleep(0.3)\n}}\n");
    check("sem_wait", &unwaited, 1, "", "deadline exceeded");
}

/// O cancelamento chega durante o `os.exec`: o `defer` corre na mesma, e o que aconteceu antes de a
/// tarefa o ver (um erro verdadeiro, ou o resultado) fica.
#[test]
fn cancelar_durante_io_nao_perde_o_erro_nem_a_limpeza() {
    let prog = |end: &str| {
        format!(
            r#"
import os
import time
fn put(c: chan<string>, v: string) {{ c <- v }}
fn work(out: chan<string>) -> dyn {{
    defer put(out, "limpeza")
    let _r = os.exec("sleep", ["0.3"])
    return {end}
}}
fn main() {{
    let out = chan(4)
    let t = spawn work(out)
    time.sleep(0.05)
    t.cancel()
    print(t.wait().is_ok())
    print(<- out)
}}
"#
        )
    };
    check("io_ok", &prog("5"), 0, "true\nlimpeza", "");
    let unwaited = prog("1 / 0").replace("print(t.wait().is_ok())", "time.sleep(0.6)");
    check("io_err", &unwaited, 1, "limpeza", "division by zero");
}

/// Algo que apanhe o erro da paragem não pode deixar a tarefa às voltas para sempre.
#[test]
fn um_ciclo_que_apanha_a_paragem_tambem_acaba() {
    let src = r#"
import task
import test
fn stuck(c: chan<int>) {
    while true { test.it("x", fn() { let _v = <- c }) }
}
fn main() {
    let c: chan<int> = chan()
    let _r = task.scope(fn(s) { s.spawn(stuck, c) return <- c }, timeout: 0.05)
    print("fim")
}
"#;
    let start = Instant::now();
    for (_, out, err) in run("ciclo", &[("m.az", src)]) {
        assert!(out.trim_end().ends_with("fim"), "{out}\n{err}");
    }
    assert!(start.elapsed() < Duration::from_secs(20));
}

/// Quem espera numa `queue` acorda com a paragem.
#[test]
fn parar_acorda_quem_espera_numa_queue() {
    let src = r#"
import queue
import task
import time
fn take(q: Queue) -> dyn { return <- q }
fn main() {
    let q = queue.new()
    let t0 = time.Instant.now()
    let r = task.scope(fn(s) {
        for _i in 0..50 { s.spawn(take, q) }
        return 1
    }, timeout: 0.1)
    print(r, t0.elapsed().secs_f64() < 3.0)
    let t = spawn take(q)
    time.sleep(0.05)
    t.cancel()
    print(t.wait().is_ok())
}
"#;
    check("queue", src, 0, "Err(E0587: deadline exceeded) true\nfalse", "");
}

/// A função de um módulo com o nome de uma do programa não pode correr a errada.
#[test]
fn a_funcao_de_um_modulo_nao_se_confunde_com_a_do_programa() {
    let main = r#"
import task
import util
fn work(x: int) { print("main", x) }
fn main() {
    print(task.scope(fn(s) { s.spawn(work, 1) return 2 }))
    let _r = task.scope(fn(s) { s.spawn(util.work, 3) return 4 })
}
"#;
    for (code, out, err) in run("modulo", &[("m.az", main), ("util.az", "fn work(x: int) { print(\"util\", x) }\n")]) {
        assert_eq!((code, out.trim()), (1, "main 1\nOk(2)"), "{err}");
        assert!(err.contains("top-level function of the main program"), "{err}");
    }
}
