//! `ayize test --leaks` (AEP-0032 F2): um teste que passa mas deixa contentores em ciclos
//! falha com E0584; sem a flag, passa como antes.

use std::process::Command;

const SRC: &str = r#"
struct Node { next: any  v: int }

fn test_clean() {
    let xs = [1, 2, 3]
    let n = Node { next: xs, v: 1 }
    assert(n.v == 1)
}

fn test_leaky() {
    let n = Node { next: nil, v: 1 }
    n.next = n
    assert(n.v == 1)
}

fn test_leaky_closure() {
    let k = 10
    let mut f = nil
    f = fn(x) => if x <= 0 { k } else { f(x - 1) }
    assert(f(1) == 10)
}

// Só a closure usa o escopo: guardá-la numa variável ao lado não faz um ciclo.
fn test_clean_closure() {
    let k = 10
    let f = fn(x) => x + k
    assert(f(1) == 11)
}

// Uma `fn` local vê-se a si própria sem se capturar (AEP-0056).
fn uma(n: int) -> int {
    fn f(k: int) -> int { if k == 0 { 0 } else { [k].map(fn(z) => f(z - 1))[0] } }
    return f(n)
}
fn test_clean_local_fn() {
    let mut s = 0
    for i in 0..100000 { s = s + uma(i % 3) }
    assert(s == 0)
}
struct P { x: int }
impl P { fn m(self) -> int => self.x }
fn test_clean_method_value() {
    let f = P { x: 1 }.m
    assert(f() == 1)
}
"#;

fn run(args: &[&str], file: &std::path::Path) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(args)
        .arg(file)
        .env_remove("AYIZE_GC")
        .output()
        .expect("lança o ayize");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

#[test]
fn leaks_flag_fails_tests_that_leave_cycles() {
    let dir = std::env::temp_dir().join(format!("ayize-test-leaks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("leaks_test.az");
    std::fs::write(&file, SRC).unwrap();

    let (ok, text) = run(&["test"], &file);
    assert!(ok, "sem --leaks todos os testes passam:\n{text}");

    let (ok, text) = run(&["test", "--leaks"], &file);
    assert!(!ok, "com --leaks a corrida falha:\n{text}");
    assert!(text.contains("E0584"), "a falha traz o código E0584:\n{text}");
    assert!(text.contains("4 passed"), "só os quatro test_clean passam:\n{text}");
    assert!(text.contains("2 failed"), "os dois testes com ciclos falham:\n{text}");

    // A saída de emergência não esconde as fugas: `--leaks` liga o colector.
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(["test", "--leaks"])
        .arg(&file)
        .env("AYIZE_GC", "0")
        .output()
        .unwrap();
    assert!(!out.status.success(), "com AYIZE_GC=0 o --leaks continua a ver as fugas");
    let _ = std::fs::remove_dir_all(&dir);
}
