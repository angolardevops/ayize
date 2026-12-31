//! `AYIZE_MEMLIMIT` (AEP-0032 F4): passar o limite é um erro com código e com o sítio, e não uma
//! morte pelo sistema.

use std::process::{Command, Output};

fn run(tag: &str, limit: Option<&str>, src: &str) -> Output {
    run_on(tag, limit, src, None)
}

fn run_on(tag: &str, limit: Option<&str>, src: &str, sched: Option<&str>) -> Output {
    let f = std::env::temp_dir().join(format!("ayize-memlimit-{tag}-{}.az", std::process::id()));
    std::fs::write(&f, src).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ayize"));
    c.arg("run").arg(&f).env_remove("AYIZE_MEMLIMIT").env_remove("AYIZE_GC");
    if let Some(l) = limit {
        c.env("AYIZE_MEMLIMIT", l);
    }
    if let Some(s) = sched {
        c.env("AYIZE_SCHED", s);
    }
    let out = c.output().unwrap();
    let _ = std::fs::remove_file(&f);
    out
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Cresce statement a statement: o erro tem traceback e os `defer` correm.
#[test]
fn crescer_aos_poucos_da_um_erro_com_traceback() {
    let src = "fn fill() {\n defer print(\"limpo\")\n let xs = []\n while true { xs.push(\"x\".repeat(100000)) }\n}\nfn main() { fill() }\n";
    let out = run("soft", Some("64MiB"), src);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("E0585") && err.contains("limit 64.0 MiB") && err.contains("fill"), "{err}");
    assert_eq!(text(&out.stdout), "limpo\n", "{err}");
}

/// Uma só operação nativa muito acima do limite: não há statement onde parar.
#[test]
fn uma_operacao_enorme_termina_com_o_codigo_e_as_funcoes() {
    let src = "fn big() -> string { return \"x\".repeat(300000000) }\nfn main() {\n let s = big()\n print(len(s))\n}\n";
    let out = run("hard", Some("64MiB"), src);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("E0585") && err.contains("in big, line 1"), "{err}");
    assert!(out.stdout.is_empty());
    // sem limite, o mesmo programa corre.
    assert_eq!(text(&run("none", None, src).stdout), "300000000\n");
}

/// Os ciclos não contam: o colector corre antes de desistir.
#[test]
fn o_colector_corre_antes_do_erro() {
    let src = "struct N { next: any  s: string }\nfn main() {\n let mut i = 0\n while i < 900 {\n let n = N { next: nil, s: \"x\".repeat(200000) }\n n.next = n\n i = i + 1\n }\n print(\"fim\")\n}\n";
    let out = run("gc", Some("64MiB"), src);
    assert_eq!(text(&out.stdout), "fim\n", "{}", text(&out.stderr));
}

/// Uma tarefa que passa o limite falha; a memória dela larga-se e as outras continuam.
#[test]
fn numa_tarefa_so_falha_a_tarefa() {
    let src = "import runtime\nfn greedy(c: chan<dyn>) {\n defer close(c)\n let xs = []\n while true { xs.push(\"x\".repeat(100000)) }\n}\nfn main() {\n let c = chan(0)\n spawn greedy(c)\n <-c\n let xs = []\n for _i in 0..100 { xs.push(\"x\".repeat(100000)) }\n print(len(xs))\n print(runtime.stats()[\"limit_bytes\"])\n}\n";
    let out = run("task", Some("64MiB"), src);
    let err = text(&out.stderr);
    assert_eq!(text(&out.stdout), "100\n67108864\n", "{err}");
    assert!(err.contains("E0585"), "{err}");
}

#[test]
fn um_limite_invalido_nao_se_ignora() {
    let out = run("bad", Some("2 gigas"), "fn main() { print(1) }\n");
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(text(&out.stderr).contains("invalid AYIZE_MEMLIMIT"), "{}", text(&out.stderr));
}

/// O arranque não carrega o executável (dezenas de MB) para ver se traz um programa embutido: um
/// limite menor do que ele tem de chegar para um programa pequeno.
#[test]
fn o_arranque_gasta_pouca_memoria() {
    let out = run("start", None, "import runtime\nfn main() { print(runtime.stats()[\"peak_bytes\"]) }\n");
    let peak: u64 = text(&out.stdout).trim().parse().expect("um inteiro");
    assert!(peak < 8 << 20, "pico de {peak} bytes num programa vazio");
}

/// Depois de um primeiro erro, a memória desce e volta a subir aos saltos de 14 MB, que passam por cima da
/// faixa dos 90 %: cada tarefa tem o seu erro, e nenhuma leva o processo atrás.
#[test]
fn cada_ultrapassagem_tem_o_seu_erro() {
    let src = "fn greedy(c: chan<dyn>) {\n defer close(c)\n let xs = []\n while true { xs.push(\"x\".repeat(14000000)) }\n}\nfn main() {\n for i in 0..4 {\n let c = chan(0)\n spawn greedy(c)\n <-c\n print(i)\n }\n}\n";
    for sched in ["threads", "green"] {
        let out = run_on(&format!("again-{sched}"), Some("64MiB"), src, Some(sched));
        let err = text(&out.stderr);
        assert_eq!(text(&out.stdout), "0\n1\n2\n3\n", "{sched}: {err}");
        assert_eq!(err.matches("memory limit exceeded").count(), 4, "{sched}: {err}");
    }
}

/// Uma compreensão não tem statements, mas o erro sai na mesma com os `defer` a correr.
#[test]
fn uma_compreensao_da_um_erro_normal() {
    let src = "fn fill() -> list<string> {\n defer print(\"limpo\")\n return [\"x\".repeat(100000) + \"${i}\" for i in 0..3000]\n}\nfn main() { print(len(fill())) }\n";
    let out = run("comp", Some("64MiB"), src);
    let err = text(&out.stderr);
    assert_eq!((out.status.code(), text(&out.stdout).as_str()), (Some(1), "limpo\n"), "{err}");
    assert!(err.contains("E0585"), "{err}");
}
