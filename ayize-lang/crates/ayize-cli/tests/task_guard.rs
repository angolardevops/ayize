//! `task.guard` (AEP-0042): o que ele NÃO pode conter, e o que muda com a paragem, as bibliotecas, o
//! colector e o traço. O caminho normal está na conformance `76-task-guard`.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Corre `ayize <args>` numa pasta com `files`, com o backend `sched`.
fn ayize(name: &str, sched: &str, args: &[&str], files: &[(&str, &str)]) -> (Output, PathBuf) {
    let dir = std::env::temp_dir().join(format!("ayize_guard_{name}_{sched}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (f, text) in files {
        std::fs::write(dir.join(f), text).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .current_dir(&dir)
        .args(args)
        .env("AYIZE_SCHED", sched)
        .env_remove("AYIZE_GC")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Uma paragem contida deixa o programa a correr para sempre: isso é uma falha, e não uma espera.
    // (Os programas escrevem pouco: nenhum enche o pipe antes de acabar.)
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("{name} [{sched}]: não acabou em 20 s");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    (child.wait_with_output().unwrap(), dir)
}

/// Corre o programa nos dois backends, e compara o código de saída, o stdout e parte do stderr.
fn check(name: &str, files: &[(&str, &str)], code: i32, stdout: &str, stderr: &str) {
    for sched in ["threads", "green"] {
        let (o, dir) = ayize(name, sched, &["run", "m.az"], files);
        let _ = std::fs::remove_dir_all(dir);
        let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert_eq!((o.status.code(), out.trim()), (Some(code), stdout), "{name} [{sched}]: {err}");
        assert!(err.contains(stderr), "{name} [{sched}]: {err}");
    }
}

/// Uma em cada dez mensagens falha: o estado conta as outras, e a tarefa chega ao fim.
#[test]
fn a_dona_do_estado_sobrevive_a_mil_erros() {
    let src = r#"
import task
fn dona(entrada: chan<int>, saida: chan<string>) {
    let estado = {"boas": 0, "mas": 0}
    let vazia: list<int> = []
    for m in entrada {
        let r = task.guard(fn() {
            if m % 10 == 0 { return vazia[m] }
            estado["boas"] = estado["boas"] + 1
        })
        if r.is_err() { estado["mas"] = estado["mas"] + 1 }
    }
    saida <- "${estado["boas"]} ${estado["mas"]}"
}
fn main() {
    let entrada = chan(64)
    let saida = chan(1)
    spawn dona(entrada, saida)
    for i in 0..10000 { entrada <- i }
    close(entrada)
    print(<- saida)
}
"#;
    check("dona", &[("m.az", src)], 0, "9000 1000", "");
}

/// `t.cancel()` pára uma tarefa que chama `task.guard` num ciclo, parada num canal ou a calcular.
#[test]
fn o_cancel_passa_pelo_guard() {
    let src = r#"
import task
fn espera(c: chan<dyn>) { while true { let _r = task.guard(fn() => <- c) } }
fn calcula(_c: chan<dyn>) { while true { let _r = task.guard(fn() { let mut n = 0  while n < 1000 { n = n + 1 } }) } }
fn main() {
    let c = chan()
    for t in [spawn espera(c), spawn calcula(c)] {
        task.scope(fn(_s) => 1)?
        t.cancel()
        print(str(t.wait()).contains("E0586"))
    }
}
"#;
    check("cancel", &[("m.az", src)], 0, "true\ntrue", "");
}

/// O prazo de um `task.scope` pára o corpo e as filhas, mesmo com um `guard` pelo meio. Um scope
/// DENTRO do `guard` cujo prazo passou é um `Err` normal: ninguém mandou parar esta tarefa.
#[test]
fn o_prazo_de_fora_passa_e_o_de_dentro_e_um_valor() {
    let src = r#"
import task
fn gira(c: chan<int>) { while true { let _r = task.guard(fn() => <- c) } }
fn main() {
    let c: chan<int> = chan()
    print(task.scope(fn(s) { s.spawn(gira, c)  return <- c }, timeout: 0.05))
    print(task.scope(fn(_s) { while true { let _r = task.guard(fn() => <- c) } }, timeout: 0.05))
    print(task.guard(fn() => task.scope(fn(_s) => <- c, timeout: 0.05)))
    print(task.guard(fn() => task.scope(fn(_s) => <- c, timeout: 0.05)?))
    print("viva")
}
"#;
    let e = "Err(E0587: deadline exceeded)";
    check("prazo", &[("m.az", src)], 0, &format!("{e}\n{e}\n{e}\n{e}\nviva"), "");
}

/// O resultado de uma filha cancelada é um valor, e abri-lo à força é um erro como outro.
#[test]
fn a_paragem_de_outra_tarefa_nao_e_a_desta() {
    let src = r#"
import task
fn espera(c: chan<int>) -> int { return <- c }
fn main() {
    let t = spawn espera(chan())
    t.cancel()
    print(str(task.guard(fn() => t.wait())).contains("E0586"))
    print(task.guard(fn() => assert(t.wait().is_ok())).is_err())
    print("viva")
}
"#;
    check("outra", &[("m.az", src)], 0, "true\ntrue\nviva", "");
}

/// Um deadlock é do programa inteiro: contê-lo escondia-o.
#[test]
fn um_deadlock_nao_e_contido() {
    let src = "import task\nfn main() { let c: chan<int> = chan()  let _r = task.guard(fn() => <- c)  print(\"nunca\") }\n";
    check("deadlock", &[("m.az", src)], 1, "", "E0576");
}

/// `os.exit` termina o programa, e não é um erro.
#[test]
fn o_exit_nao_e_contido() {
    let src = "import os\nimport task\nfn main() { let _r = task.guard(fn() => os.exit(7))  print(\"nunca\") }\n";
    check("exit", &[("m.az", src)], 7, "", "");
}

/// O que o `spawn` não alcança: uma biblioteca isola a closure que o programa lhe deu.
#[test]
fn uma_biblioteca_isola_o_codigo_do_programa() {
    let lib = "import task\nfn interna(f: fn() -> dyn) -> dyn { return f() }\nexport fn corre(f: fn() -> dyn) -> Result<dyn, string> { return task.guard(fn() => interna(f)) }\n";
    let src = r#"
import lib
fn main() {
    let xs = [1]
    print(lib.corre(fn() => xs[0]))
    print(lib.corre(fn() => xs[9]).is_err())
}
"#;
    check("lib", &[("lib.az", lib), ("m.az", src)], 0, "Ok(1)\ntrue", "");
}

/// Um uso errado é um erro de quem chama: sobe, e não fica num `Err` que alguém pode ignorar.
#[test]
fn um_uso_errado_sobe() {
    for (arg, code) in [("3", "E0533"), ("", "E0533"), ("fn(x) => x", "E0581")] {
        let src = format!("import task\nfn main() {{ let task: dyn = task  let _r = task.guard({arg})  print(\"nunca\") }}\n");
        check("uso", &[("m.az", &src)], 1, "", code);
    }
}

/// Um erro contido não deixa ciclos nem estado do avaliador para trás.
#[test]
fn erros_contidos_nao_deixam_fugas() {
    let src = r#"
import task
@test
fn test_guard() {
    let xs = [1]
    let mut i = 0
    while i < 200 {
        assert(task.guard(fn() => xs[9]).is_err(), "contido")
        i = i + 1
    }
}
"#;
    let (o, dir) = ayize("fugas", "threads", &["test", "--leaks", "m.az"], &[("m.az", src)]);
    let _ = std::fs::remove_dir_all(dir);
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success() && text.contains("1 passed"), "{text}");
}

/// Mais erros contidos do que a profundidade máxima de chamadas: a contagem volta atrás em cada um.
#[test]
fn a_profundidade_de_chamadas_volta_atras() {
    let src = r#"
import task
fn f(n: int) -> int { return f(n + 1) + 1 }
fn main() {
    let xs: list<int> = []
    for _i in 0..20000 { let _r = task.guard(fn() => xs[0]) }
    for _i in 0..3 { print(str(task.guard(fn() => f(0))).contains("E0522")) }
}
"#;
    check("fundo", &[("m.az", src)], 0, "true\ntrue\ntrue", "");
}

/// Com `--trace`, o erro contido aparece na tarefa, que acaba bem.
#[test]
fn o_traco_mostra_o_erro_contido() {
    let src = "import task\nfn main() { let xs: list<int> = []  let _r = task.guard(fn() => xs[0]) }\n";
    let (o, dir) = ayize("traco", "threads", &["run", "--trace=t.json", "m.az"], &[("m.az", src)]);
    let trace = std::fs::read_to_string(dir.join("t.json")).unwrap_or_else(|e| panic!("{e}: {o:?}"));
    let _ = std::fs::remove_dir_all(dir);
    let event = trace.lines().find(|l| l.contains("\"task.guard\"")).unwrap_or_else(|| panic!("{trace}"));
    assert!(event.contains("E0502"), "{event}");
}
