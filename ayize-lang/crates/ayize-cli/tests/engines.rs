//! Os dois motores do interpretador têm de ser indistinguíveis (LE-016, passo 4): a mesma saída, os
//! mesmos erros com a mesma posição, e o mesmo código de saída.
//!
//! `AYIZE_ENGINE=tree` corre as funções no avaliador de árvore; sem ele, correm todas em bytecode.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(PartialEq)]
struct Ran {
    out: String,
    err: String,
    code: Option<i32>,
}

fn run(engine: &str, file: &Path) -> Ran {
    let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("run")
        .arg(file)
        .env("AYIZE_ENGINE", engine)
        .env_remove("AYIZE_GC")
        .env_remove("AYIZE_LANG")
        .output()
        .unwrap_or_else(|e| panic!("failed to launch {}: {e}", file.display()));
    Ran {
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
        code: o.status.code(),
    }
}

fn difference(file: &Path) -> Option<String> {
    compare(file, &run("tree", file), &run("bytecode", file))
}

fn compare(file: &Path, t: &Ran, b: &Ran) -> Option<String> {
    (t != b).then(|| {
        format!(
            "{}\n--- tree ({:?}) ---\n{}{}\n--- bytecode ({:?}) ---\n{}{}",
            file.display(),
            t.code,
            t.out,
            t.err,
            b.code,
            b.out,
            b.err
        )
    })
}

/// `f` sobre cada item, em oito threads: quase todo o tempo é o de lançar processos.
fn in_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                while let Some(x) = items.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let r = f(x);
                    out.lock().expect("a worker panicked").push(r);
                }
            });
        }
    });
    out.into_inner().expect("a worker panicked")
}

#[test]
fn a_conformance_e_igual_nos_dois_motores() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("conformance dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "az"))
        .collect();
    files.sort();
    assert!(files.len() > 50, "only {} conformance programs", files.len());
    let bad: Vec<String> = in_parallel(&files, |f| difference(f)).into_iter().flatten().collect();
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// Definições comuns aos casos.
const PRELUDE: &str = r#"
import task
struct P { x: int, tag: string }
impl P {
    fn sum(self, n: int) -> int { return self.x + n }
    fn me(self) { return self }
    @property fn double(self) -> int { return self.x * 2 }
    @setter fn double(self, v: int) { self.x = v / 2 }
    @property fn fixed(self) -> int { return 7 }
}
enum Shape { Circle(float), Rect(int, int), Empty }
fn id(x) { return x }
fn guarded(f) { return task.guard(f) }
fn pair(a, b) { return (a, b) }
fn say(x) { print("say ${x}") return x }
fn typed(n: int, s: string) -> string { return "${s}${n}" }
fn liar(n) -> int { return n }
fn half(n: int) { if n % 2 == 0 { return Ok(n / 2) } return Err("odd ${n}") }
fn quarter(n: int) { let mut h = half(n)? return Ok(half(h)?) }
fn forever(n) { return forever(n + 1) }
fn ping(n) { return [n].map(fn(x) => pong(x + 1)) }
fn pong(n) { return ping(n + 1) }
fn sender(c, n) {
    c <- n
    c <- n + 1
}
fn select_in(c) {
    select { case v = <- c: { return fn() => v } }
    return nil
}
fn count(n) { let mut t = 0 for i in 0..n { t += i } return t }
"#;

/// O corpo da `main` de cada caso. Um caso que acaba em erro só prova esse erro, por isso são muitos.
const CASES: &[&str] = &[
    // valores e operadores
    "print(1 + 2 * 3 - 4 / 3 % 2, 2 ** 10, 1.5 * 2, 3 / 2.0, \"a\" + \"b\", -5, !true)",
    "print(1 == 1.0, \"a\" == 1, nil == nil, [1] == [1], 2 != 3, 1 < 2.5)",
    "let mut a = 9223372036854775807\nprint(a + 1)",
    "let mut a = 0\nprint(1 / a)",
    "let mut a = 0\nprint(1 % a)",
    "let mut a: dyn = \"x\"\nprint(a - 1)",
    "let mut a: dyn = [1]\nprint(-a)",
    "let mut a: dyn = 3\nprint(!a)",
    "let mut a = 2\nprint(a ** -1)",
    // `&&` e `||`
    "let mut t = true\nlet mut f = false\nprint(t && f, t || f, f && say(true), t || say(false), f || say(true))",
    "let mut a = true\na = a && a\nlet mut b = false\nb = b || a\nprint(a, b)",
    "let mut x: dyn = 1\nprint(true && x)",
    "let mut x: dyn = 1\nprint(x && say(true))",
    "let mut x = 1\nif 1 < 2 && id(x) { print(1) }",
    "let mut x = 1\nif x < 2 && x > 0 && x != 5 { print(\"sim\") } else { print(\"nao\") }",
    "let mut x = \"a\"\nif x { print(1) }",
    "let mut x = [1]\nif id(x) { print(1) }",
    "let mut x: dyn = [1]\nif x < 2 { print(1) }",
    // blocos com valor
    "let mut x = 5\nlet mut y = x + if x > 3 { x = 100 1 } else { 2 }\nprint(x, y)",
    "let mut x = 5\nx = if x > 3 { let mut x = 7 x + 1 } else { 0 }\nprint(x)",
    "let mut v = if false { 1 }\nprint(v)",
    "let mut v = 1 / if true { 0 } else { 1 }\nprint(v)",
    "let mut v = if true { let mut a = 1\n let mut b = 0\n a / b } else { 1 }\nprint(v)",
    "let mut v = match 3 { 1 => \"um\", n => \"outro ${n}\" }\nprint(v)",
    "let mut v = match 3 { 1 => 1, 2 => 2 }\nprint(v)",
    "let mut v = if true { for i in 0..5 { if i == 2 { break } print(i) } 9 } else { 0 }\nprint(v)",
    "let mut v = if true { return 1 } else { 2 }\nprint(v)",
    // ciclos
    "for i in 0..=3 { if i == 1 { continue } print(i) }",
    "for i in 3..0 { print(i) }\nfor i in -2..2 { print(i) }",
    "for i in 0..\"a\" { print(i) }",
    "for i in nil..3 { print(i) }",
    "for i in 0..=9223372036854775807 { print(i) }",
    "for i in 0..3 { let mut i = \"s${i}\"\n print(i) }",
    "for i in 0..3 { i = i * 2\n print(i) }",
    "let mut xs = [1, 2, 3]\nfor x in xs { xs.push(x * 10)\n print(x) }\nprint(xs)",
    "for (k, v) in {\"a\": 1, \"b\": 2} { print(k, v) }\nfor k in {\"c\": 1} { print(k) }",
    "for a, b in [(1, 2), [3, 4]] { print(a, b) }",
    "for a, b in [(1, 2), (3, 4, 5)] { print(a, b) }",
    "for a, b in [1] { print(a, b) }",
    "for x in 5 { print(x) }",
    "for x in set{3, 1, 3} { print(x) }\nfor b in b\"az\" { print(b) }",
    "for x in [1, 2, 3].iter().map(fn(x) => x * x) { print(x) }",
    "let mut n = 0\nwhile n < 5 { n += 1\n if n == 2 { continue }\n if n == 4 { break }\n print(n) }",
    "let mut n = 3\nwhile n { n -= 1 }",
    "let mut n = 2\nwhile 10 / n > 0 {\n    n -= 1\n    print(n)\n}",
    "let mut n = 0\nloop { n += 1\n for i in 0..3 { if i == n { break } print(n, i) }\n if n > 2 { break } }",
    "let mut c = chan(3)\nc <- 1\nc <- 2\nclose(c)\nfor v in c { print(v) }\nprint(<- c)",
    "let mut c = chan(-1)\nprint(c)",
    "let mut c = chan()\nprint(<- c)",
    "let mut c = 3\nc <- 1",
    // nomes e escopos
    "let mut x = 1\nif true { let mut x = 2\n x = 3\n print(x) }\nprint(x)",
    "let mut x = 1\nlet mut x = x + 1\nlet mut x = [x, x]\nprint(x)",
    "let (a, b) = (1, 2)\nlet (b, a) = (a, b)\nprint(a, b)",
    "let (a, b) = (1, 2, 3)\nprint(a, b)",
    "let (a, b) = 7\nprint(a, b)",
    "let mut x: int = id(\"s\")\nprint(x)",
    "let mut x: float = id(3)\nprint(x)",
    // listas, mapas e índices
    "let mut xs = [1, 2, 3]\nprint(xs[0], xs[-1], \"olá\"[2], (4, 5)[1], {\"k\": 6}[\"k\"], b\"ab\"[0])",
    "let mut xs = [1, 2, 3]\nprint(xs[3])",
    "let mut xs = [1, 2, 3]\nprint(xs[-4])",
    "let mut xs: dyn = [1]\nprint(xs[\"a\"])",
    "let mut m = {\"a\": 1}\nprint(m[\"b\"])",
    "let mut m: dyn = {\"a\": 1}\nprint(m[1])",
    "let mut x = 3\nprint(x[0])",
    "let mut xs: dyn = [1, 2, 3]\nxs[0] = \"a\"\nxs[-1] = 9\nxs[1] += 5\nprint(xs)",
    "let mut xs = [1, 2, 3]\nxs[7] = 1",
    "let mut xs = [1, 2, 3]\nxs[7] += 1",
    "let mut xs = [1, 2]\nxs[1] += xs.pop()",
    "let mut m = {\"a\": 1}\nm[\"b\"] = 2\nm[\"a\"] += 5\nm[\"a\"] += m.remove(\"a\")\nprint(m)",
    "let mut m = {\"a\": 1}\nm[\"z\"] += 1",
    "let mut t = (1, 2)\nt[0] = 5",
    "let mut i = 0\nlet mut xs = [10, 20]\nxs[if true { i = 1 0 } else { 1 }] += i\nprint(xs, i)",
    "let mut k: dyn = 1\nprint({\"a\": say(1), k: say(2)})",
    "print({\"a\": 1, \"a\": 2, id(\"b\"): 3}, set{1, 1, 2}, (), [])",
    "let mut b = b\"abcdef\"\nprint(b[1..3], b[1..=3])\nprint(b[2..99])",
    "let mut b = b\"abc\"\nprint(b[\"x\"..2])",
    "let mut xs: dyn = [1, 2, 3]\nprint(xs[0..2])",
    "print(0..4, 0..=4)\nlet mut z = \"q\"\nprint(z..3)",
    "print(2 in [1, 2], \"b\" in \"abc\", \"k\" in {\"k\": 1}, 5 in set{1})\nprint(1 in 2)",
    // structs
    "let mut p = P { x: 3, tag: \"t\" }\np.x = 4\np.x += 1\nprint(p.x, p.tag, p.sum(2), p.me().x, p.double, p)",
    "let mut p = P { x: 3, tag: \"t\" }\np.double = 20\np.double += 2\nprint(p.x)",
    "let mut p = P { x: 3, tag: \"t\" }\np.fixed = 1",
    "let mut p = P { x: 3, tag: \"t\" }\np.fixed += say(1)",
    "let mut p: dyn = P { x: 3, tag: \"t\" }\np.x = \"s\"",
    "let mut p = id(P { x: 3, tag: \"t\" })\nprint(p.nope)",
    "let mut p = id(P { x: 3, tag: \"t\" })\np.nope = 1",
    "let mut p = id(P { x: 3, tag: \"t\" })\np.nope()",
    "let mut p = id(P { x: 3, tag: \"t\" })\nprint(p.double())",
    "let mut p = P { x: id(\"s\"), tag: \"t\" }\nprint(p)",
    "let mut p = id(3)\nprint(p.x)",
    "let mut p = id(3)\nprint(p.foo(1))",
    // enums e `match`
    "for s in [Circle(1.5), Rect(2, 3), Empty] { match s { Circle(r) => print(r), Rect(a, b) => { let mut c = a * b\n print(c) }, Empty => print(\"-\") } }",
    "match Ok(3) { Ok(v) => print(v), Err(e) => print(e) }\nmatch \"a\" { \"b\" => print(1), _ => print(2) }",
    "for i in 0..4 { match i { 1 => continue, 3 => break, n => print(n) } }",
    "match 5 { 1 => print(1) }",
    "if let v = id(nil) { print(v) } else { print(\"nada\") }\nif let v = id(4) { v = v + 1\n print(v) }",
    // `Result` e `?`
    "print(quarter(8), quarter(6), quarter(3))",
    "let mut v = quarter(3)?\nprint(v)",
    "let mut v = id(3)?\nprint(v)",
    "let mut v = if true { half(3)? } else { 0 }\nprint(v)",
    // chamadas
    "print(typed(1, \"a\"), typed(s: \"b\", n: 2), typed(3, s: \"c\"))",
    "print(typed(id(\"x\"), \"a\"))",
    "print(liar(1))\nprint(liar(\"s\"))",
    "let mut f = id(typed)\nprint(f(1))",
    "let mut f = id(typed)\nprint(f(1, zz: 2))",
    "let mut f = id(typed)\nprint(f(1, \"a\", 3))",
    "let mut f = id(3)\nprint(f(1))",
    "print(3 |> id, 3 |> say |> pair(\"p\"), [1, 2] |> len)",
    "let mut fs = [fn(x) => x + 1, id]\nprint(fs[0](1), fs[1](2))",
    "let mut add = fn(a) => fn(b) => a + b\nlet mut inc = add(1)\nlet mut t = 0\nfor i in 0..10 { t += inc(i) }\nprint(t)",
    "let mut n = 0\nlet mut bump = fn() { n += 1\n return n }\nfor _ in 0..10 { bump() }\nprint(n)",
    "print([3, 1, 2].sort_by(fn(a, b) => a - b), [1, 2, 3].map(count), [1, 2].map(fn(x) => 1 / (x - 2)))",
    "print(forever(0))",
    "print(ping(0))",
    // closures que capturam
    "let mut fs = []\nfor i in 0..3 { fs.push(fn() => i * 10) }\nprint([f() for f in fs])",
    "let mut n = 0\nlet inc = fn() { n += 1\n return n }\ninc()\nn = n * 10\ninc()\nprint(n, inc())",
    "let mut n = 0\nlet set = fn(v) { n = v }\nset(5)\nprint(n + if true { set(7) n } else { 0 }, n)",
    "let mut x = 1\nlet f = fn() => x\nif true { let mut x = 2\n x = 3\n print(f(), x) }\nprint(f(), x)",
    "let mut x = 1\nlet f = fn() => x\nlet mut x = \"novo\"\nprint(f(), x)",
    "let (a, b) = (1, 2)\nlet g = fn() => a + b\nprint(g())",
    "let fat = fn(n, me) => if n < 2 { 1 } else { n * me(n - 1, me) }\nprint(fat(10, fat))",
    "let x = 3\nlet f = fn(y) { let z = x + y\n return fn(w) => [x, y, z, w] }\nprint(f(1)(2))",
    "let mut acc = [0]\nfor a, b in [(1, 2), (3, 4)] { acc.push(fn() => a * b) }\nprint(acc[1](), acc[2]())",
    "match Ok(5) { Ok(v) => { let f = fn() => v + 1\n print(f()) }, Err(_) => {} }\nif let v = id(2) { let f = fn() => v\n print(f()) }",
    "let v = if true { let k = 3\n let f = fn() => k\n f() } else { 0 }\nprint(v)",
    "let mut i = 0\nlet mut fs = []\nwhile i < 3 { let j = i\n fs.push(fn() { i += j\n return i })\n i += 1 }\nprint(fs[2](), fs[1](), i)",
    "let f = fn(x) => 1 / x\nprint([f(i) for i in [2, 1, 0]])",
    "let f: dyn = fn(x) => x\nprint(f(1, 2))",
    "let m = {\"k\": 1}\nlet f = fn() { m[\"k\"] += 1\n return m }\nf()\nprint(f(), m)",
    "let n: int = 3\nlet f = fn() => n\nprint(f())",
    "let n: int = id(\"s\")\nlet f = fn() => n\nprint(f())",
    "let c = id(2)\nlet r = [x for x in 0..5 if x != c].map(fn(x) => x + c).filter(fn(x) => x % 2 == 0)\nprint(r)",
    // compreensões
    "print([x * x for x in 0..5], [x for x in 0..=3 if x % 2 == 1], [c for c in \"olá\"], [k for k in {\"a\": 1}])",
    "print([[x * y for y in 1..3] for x in 1..3], [b for b in b\"az\"], [s for s in set{2, 1, 2}])",
    "print([x for x in id(5)])",
    "print([x for x in 0..id(\"a\")])",
    "print([x for x in id(nil)..4])",
    "print([x for x in 0..=9223372036854775807])",
    "print([x for x in [1, 2] if id(x)])",
    "let x = 9\nprint([x + 1 for x in [1, 2]], x)",
    "print([half(x)? for x in [2, 4, 5, 6]])",
    // `defer`
    "defer print(\"um\")\ndefer print(\"dois\")\nprint(\"corpo\")",
    "let mut x = 1\ndefer print(\"x\", x)\nx = 2\nreturn x",
    "let mut x = 1\nif true { defer say(\"dentro\")\n x = 5\n if x == 5 { return x } }\nprint(\"nunca\")",
    "for i in 0..4 { defer say(i)\n if i == 1 { continue }\n if i == 2 { break }\n print(\"volta\", i) }",
    "defer say(\"limpo\")\nlet z = id(0)\nprint(1 / z)",
    "defer say(\"limpo\")\nlet v = quarter(3)?\nprint(v)",
    "let z = id(0)\ndefer say(\"a\")\ndefer print(1 / z)\ndefer say(\"b\")\nprint(\"corpo\")",
    "let z = id(0)\ndefer say(\"a\")\ndefer print(1 / z)\nprint([1][id(4)])",
    "let z = id(0)\ndefer print(1 % z)\ndefer print(1 / z)\nlet v = quarter(3)?\nprint(v)",
    "defer quarter(3)?\nprint(\"corpo\")",
    "if true { defer say(\"fora\")\n if true { defer say(\"dentro\")\n print([1][id(4)]) } }",
    "defer say(\"d\")\nprint(typed(id(\"x\"), \"a\"))",
    "defer say(\"d\")\nprint(forever(0))",
    "defer say([i for i in 0..3])\nlet v = if true { defer say(\"v\")\n let k = 2\n k * 2 } else { 0 }\nprint(v)",
    "let mut n = 0\ndefer say(n)\nlet up = fn() { n += 1 }\nup()\nup()",
    "match 3 { n => { defer say(n)\n print(\"braço\") } }\nprint(\"fim\")",
    "let r = guarded(fn() { defer say(\"g\")\n let z = id(0)\n return 1 / z })\nprint(r.is_err())",
    // tarefas e `select`
    "let c = chan(2)\nspawn sender(c, 4)\nprint(<- c, <- c)\nlet t = spawn count(5)\nprint(t.wait())",
    "let t = spawn typed(s: \"a\", n: 1)\nprint(t.wait())",
    "let k = 6\nlet t = spawn go count(k)\nprint(t.wait())",
    "let v = if true { spawn count(3) } else { nil }\nprint(v.wait())",
    "let c = chan(1)\nselect { case v = <- c: { print(v) } default: { print(\"vazio\") } }\nselect { case c <- 5: { print(\"enviado\") } }\nselect { case v = <- c: { let w = v + 1\n print(w) } }",
    "let c = chan(3)\nlet d = chan(3)\nfor i in 0..3 { d <- i }\nclose(d)\nlet mut n = 0\nloop { select { case v = <- d: { if v == nil { break }\n n += v } case <- c: { print(\"nunca\") } } }\nprint(n)",
    "let c = chan(1)\nc <- 7\nlet f = select_in(c)\nprint(f())",
    "select { case v = <- id(3): { print(v) } }",
    "let c = chan()\nselect { case v = <- c: { print(v) } }",
    // sair de um bloco com valor, e outros erros que só existem se lá se chegar
    "let v = if id(true) { defer say(1)\n return say(2) } else { 3 }\nprint(v)",
    "for i in 0..3 { let v = if i == 1 { defer say(i)\n break } else { i }\n print(v) }",
    "let v = match 1 { 1 => { if id(true) { return 5 }\n 6 }, _ => 0 }\nprint(v)",
    "let v = if id(false) { return 1 } else { 2 }\nprint(v)",
    // argumentos nomeados
    "print(typed(say(1), s: say(\"b\")), pair(b: say(1), a: say(2)))",
    "let f = id(pair)\nprint(f(b: say(1), say(2)))\nprint(f(a: 1, 2))",
    "let f: dyn = fn(a, b) => [a, b]\nprint(f(b: 1, a: 2), f(1, b: 3))\nprint(f(a: 1))",
    // a mesma variável, declarada outra vez depois do `defer`
    "let x = 1\ndefer say(x)\nlet x = 2\nprint(x)",
    "let x = 1\ndefer say(x)\nlet (x, y) = (2, 3)\nprint(x, y)",
    "let x = 1\nlet f = fn() => x\ndefer say(x)\nlet (x, y) = (2, 3)\nprint(f(), x, y)",
    // um literal grande é um valor novo de cada vez
    "for i in 0..2 { let xs = [1, 2, 3, 4, -5, 6.5, nil, true, \"a\", 10]\n xs.push(i)\n xs[0] = i\n print(xs) }",
    // ordem de avaliação
    "print([say(1), say(2)], say(3) + say(4), say([5])[say(0)], typed(say(6), say(\"z\")))",
    "let mut xs = [0, 0]\nxs[say(1)] = say(5)\nprint(xs, \"${say(1)}-${say(2)}\")",
];

#[test]
fn os_casos_dificeis_sao_iguais_nos_dois_motores() {
    let dir = std::env::temp_dir().join(format!("ayize-engines-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let cases: Vec<(usize, &str)> = CASES.iter().copied().enumerate().collect();
    let results = in_parallel(&cases, |(i, body)| {
        let file = dir.join(format!("{i}.az"));
        std::fs::write(&file, format!("{PRELUDE}\nfn body() {{\n{body}\n}}\nfn main() {{ print(body()) }}\n")).expect("write case");
        let (t, b) = (run("tree", &file), run("bytecode", &file));
        // Um caso que nem passa na análise não prova nada sobre os motores.
        let rejected = t.err.contains("cannot run the program").then(|| format!("{body}\n{}", t.err));
        (rejected, compare(&file, &t, &b).map(|d| format!("{body}\n{d}")))
    });
    let rejected: Vec<String> = results.iter().filter_map(|r| r.0.clone()).collect();
    let bad: Vec<String> = results.into_iter().filter_map(|r| r.1).collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(rejected.is_empty(), "{} rejected before running:\n{}", rejected.len(), rejected.join("\n\n"));
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n\n"));
}

/// A intercalação das tarefas depende de quantas vezes cada uma cede a vez: tem de ser a mesma.
#[test]
fn as_tarefas_intercalam_se_da_mesma_maneira() {
    let file = std::env::temp_dir().join(format!("ayize-engines-tasks-{}.az", std::process::id()));
    std::fs::write(
        &file,
        r#"
fn step(x) { return x + 1 }
fn work(name, n, done) {
    let mut t = 0
    for i in 0..n {
        t = step(t)
        let mut j = 0
        while j < 3 { j += 1 }
        if i % 500 == 0 { print(name, i) }
    }
    for x in [1, 2, 3] { t += x }
    done <- t
}
fn main() {
    let done = chan(3)
    spawn work("a", 4000, done)
    spawn work("b", 3000, done)
    spawn work("c", 2000, done)
    for _ in 0..3 { print(<- done) }
}
"#,
    )
    .expect("write program");
    let (t, b) = (run("tree", &file), run("bytecode", &file));
    let d = compare(&file, &t, &b);
    let _ = std::fs::remove_file(&file);
    assert_eq!(t.code, Some(0), "{}", t.err);
    assert!(d.is_none(), "{}", d.unwrap_or_default());
}
