//! Casos difíceis do motor de bytecode (LE-016, passo 4): a saída, os erros com a sua posição, e o código
//! de saída.
//!
//! O que se espera está em `bytecode.txt`. Foi gravado com o avaliador de árvore, antes de ele ser apagado,
//! e é por isso uma segunda opinião sobre o bytecode. Com `AYIZE_BLESS=1` escreve-se outra vez: revê a
//! diferença antes de a aceitar.

use std::path::Path;
use std::process::Command;

/// O que `file` escreve e com que código sai, com `<case>` em vez do caminho dele.
fn run(file: &Path) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("run")
        .arg(file)
        .env_remove("AYIZE_GC")
        .env_remove("AYIZE_LANG")
        .output()
        .unwrap_or_else(|e| panic!("failed to launch {}: {e}", file.display()));
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace(&file.display().to_string(), "<case>");
    format!("{}{}exit {}\n", text(&o.stdout), without_warnings(&text(&o.stderr)), o.status.code().unwrap_or(-1))
}

/// Sem os avisos da análise: um lint novo não pode mudar o que se espera do motor.
fn without_warnings(err: &str) -> String {
    let (mut out, mut place, mut skip_hint) = (String::new(), String::new(), false);
    for line in err.lines() {
        if skip_hint && line.trim_start().starts_with("hint:") {
            continue;
        }
        skip_hint = line.starts_with("[W");
        if skip_hint {
            place.clear();
            continue;
        }
        place += line;
        place.push('\n');
        if !line.starts_with(' ') {
            out += &std::mem::take(&mut place);
        }
    }
    out + &place
}

/// `f` sobre cada item, pela ordem deles, em oito threads: quase todo o tempo é o de lançar processos.
fn in_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(x) = items.get(i) else { break };
                let r = f(x);
                out.lock().expect("a worker panicked").push((i, r));
            });
        }
    });
    let mut out = out.into_inner().expect("a worker panicked");
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, r)| r).collect()
}

/// Definições comuns aos casos.
const PRELUDE: &str = r#"
import task
struct P { x: int, tag: string }
impl P {
    fn sum(self, n: int) -> int { return self.x + n }
    fn me(self) -> P { return self }
    @property fn double(self) -> int { return self.x * 2 }
    @setter fn double(self, v: int) { self.x = v / 2 }
    @property fn fixed(self) -> int { return 7 }
}
enum Shape { Circle(float), Rect(int, int), Empty }
fn id(x: dyn) -> dyn { return x } fn or0(x: ?int) -> int { return if x == nil { 0 } else { x } }
fn guarded(f: dyn) -> Result<dyn, string> { return task.guard(f) }
fn pair(a: dyn, b: dyn) -> dyn { return (a, b) }
fn say(x: dyn) -> dyn { print("say ${x}") return x }
fn typed(n: int, s: string) -> string { return "${s}${n}" }
fn liar(n: dyn) -> int { return n }
fn half(n: int) -> Result<int, string> { if n % 2 == 0 { return Ok(n / 2) } return Err("odd ${n}") }
fn quarter(n: int) -> Result<int, string> { let mut h = half(n)? return Ok(half(h)?) }
fn forever(n: int) -> int { return 1 + forever(n + 1) }
fn ping(n: int) -> list<dyn> { return [n].map(fn(x) => pong(x + 1)) }
fn pong(n: int) -> list<dyn> { return ping(n + 1) }
fn sender(c: chan<int>, n: int) {
    c <- n
    c <- n + 1
}
fn select_in(c: chan<int>) -> dyn {
    select { case v = <- c: { return fn() => v } }
    return nil
}
fn count(n: int) -> int { let mut t = 0 for i in 0..n { t += i } return t }
"#;

/// O corpo da `main` de cada caso. Um caso que acaba em erro só prova esse erro, por isso são muitos.
const CASES: &[&str] = &[
    // valores e operadores
    "print(1 + 2 * 3 - 4 / 3 % 2, 2 ** 10, 1.5 * 2.0, 3.0 / 2.0, \"a\" + \"b\", -5, !true)",
    "print(id(1) == 1.0, \"a\" == 1, nil == nil, [1] == [1], 2 != 3, id(1) < 2.5)",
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
    "let mut v = match id(3) { 1 => 1, 2 => 2 }\nprint(v)",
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
    "let xs: dyn = [1, 2, 3]
for x in xs.iter().map(fn(x) => x * x) { print(x) }",
    "let mut n = 0\nwhile n < 5 { n += 1\n if n == 2 { continue }\n if n == 4 { break }\n print(n) }",
    "let mut n = 3\nwhile n { n -= 1 }",
    "let mut n = 2\nwhile 10 / n > 0 {\n    n -= 1\n    print(n)\n}",
    "let mut n = 0\nloop { n += 1\n for i in 0..3 { if i == n { break } print(n, i) }\n if n > 2 { break } }",
    "let mut c = chan(3)\nc <- 1\nc <- 2\nclose(c)\nfor v in c { print(v) }\nprint(<- c)",
    "let mut c: chan<int> = chan(-1)\nprint(c)",
    "let mut c: chan<int> = chan()\nprint(<- c)",
    "let mut c = 3\nc <- 1",
    // nomes e escopos
    "let mut x = 1\nif true { let mut x = 2\n x = 3\n print(x) }\nprint(x)",
    "let mut x = 1\nlet mut x = x + 1\nlet mut x = [x, x]\nprint(x)",
    "let (a, b) = (1, 2)\nlet (b, a) = (a, b)\nprint(a, b)",
    "let (a, b) = id((1, 2, 3))\nprint(a, b)",
    "let (a, b) = id(7)\nprint(a, b)",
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
    "let mut xs = [1, 2]\nxs[1] += or0(xs.pop())",
    "let mut m = {\"a\": 1}\nm[\"b\"] = 2\nm[\"a\"] += 5\nm[\"a\"] += or0(m.remove(\"a\"))\nprint(m)",
    "let mut m = {\"a\": 1}\nm[\"z\"] += 1",
    "let mut t = (1, 2)\nt[0] = 5",
    "let mut i = 0\nlet mut xs = [10, 20]\nxs[if true { i = 1 0 } else { 1 }] += i\nprint(xs, i)",
    "let mut k: dyn = 1\nprint({\"a\": say(1), k: say(2)})",
    "print({\"a\": 1, \"a\": 2, id(\"b\"): 3}, set{1, 1, 2}, (), [])",
    "let mut b = b\"abcdef\"\nprint(b[1..3], b[1..=3])\nprint(b[2..99])",
    "let mut b = b\"abc\"\nprint(b[id(\"x\")..2])",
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
    "match id(5) { 1 => print(1) }",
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
    "let mut fs = [fn(x: int) => x + 1, id]\nprint(fs[0](1), fs[1](2))",
    "let mut add = fn(a: int) => fn(b: int) => a + b\nlet mut inc = add(1)\nlet mut t = 0\nfor i in 0..10 { t += inc(i) }\nprint(t)",
    "let mut n = 0\nlet mut bump = fn() { n += 1\n return n }\nfor _ in 0..10 { bump() }\nprint(n)",
    "let xs: dyn = [3, 1, 2]
print(xs.sort_by(fn(a, b) => a - b), [1, 2, 3].map(count), [1, 2].map(fn(x) => 1 / (x - 2)))",
    "print(forever(0))",
    "print(ping(0))",
    // closures que capturam
    "let mut fs = []\nfor i in 0..3 { fs.push(fn() => i * 10) }\nprint([f() for f in fs])",
    "let mut n = 0\nlet inc = fn() { n += 1\n return n }\ninc()\nn = n * 10\ninc()\nprint(n, inc())",
    "let mut n = 0\nlet set = fn(v) { n = v }\nset(5)\nprint(n + if true { set(7) n } else { 0 }, n)",
    "let mut x = 1\nlet f = fn() => x\nif true { let mut x = 2\n x = 3\n print(f(), x) }\nprint(f(), x)",
    "let mut x = 1\nlet f = fn() => x\nlet mut x = \"novo\"\nprint(f(), x)",
    "let (a, b) = (1, 2)\nlet g = fn() => a + b\nprint(g())",
    "let fat = fn(n: int, me: dyn) => if n < 2 { 1 } else { n * me(n - 1, me) }\nprint(fat(10, fat))",
    "let x = 3\nlet f = fn(y) { let z = x + y\n return fn(w: int) => [x, y, z, w] }\nprint(f(1)(2))",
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
    "let v = if true { spawn count(3) } else { nil }\nif v != nil { print(v.wait()) }",
    "let c = chan(1)\nselect { case v = <- c: { print(v) } default: { print(\"vazio\") } }\nselect { case c <- 5: { print(\"enviado\") } }\nselect { case v = <- c: { let w = v + 1\n print(w) } }",
    "let c: chan<int> = chan(3)\nlet d = chan(3)\nfor i in 0..3 { d <- i }\nclose(d)\nlet mut n = 0\nloop { select { case v = <- d: { if v == nil { break }\n n += v } case <- c: { print(\"nunca\") } } }\nprint(n)",
    "let c = chan(1)\nc <- 7\nlet f = select_in(c)\nprint(f())",
    "select { case v = <- id(3): { print(v) } }",
    "let c: chan<int> = chan()\nselect { case v = <- c: { print(v) } }",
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
    "for i in 0..2 { let xs: list<dyn> = [1, 2, 3, 4, -5, 6.5, nil, true, \"a\", 10]\n xs.push(i)\n xs[0] = i\n print(xs) }",
    // ordem de avaliação
    "print([say(1), say(2)], say(3) + say(4), say([5])[say(0)], typed(say(6), say(\"z\")))",
    "let mut xs = [0, 0]\nxs[say(1)] = say(5)\nprint(xs, \"${say(1)}-${say(2)}\")",
];

/// A intercalação das tarefas depende de quantas vezes cada uma cede a vez.
const TASKS: &str = r#"
fn step(x: int) -> int { return x + 1 }
fn work(name: string, n: int, done: chan<int>) {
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
"#;

#[test]
fn os_casos_dificeis_dao_o_que_esta_gravado() {
    let dir = std::env::temp_dir().join(format!("ayize-bytecode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mut programs: Vec<(&str, String)> =
        CASES.iter().map(|b| (*b, format!("{PRELUDE}\nfn body() -> dyn {{\n{b}\nreturn nil\n}}\nfn main() {{ print(body()) }}\n"))).collect();
    programs.push(("tasks", TASKS.to_string()));
    let numbered: Vec<(usize, &(&str, String))> = programs.iter().enumerate().collect();
    let got = in_parallel(&numbered, |(i, (name, src))| {
        let file = dir.join(format!("{i}.az"));
        std::fs::write(&file, src).expect("write case");
        format!("{name}\n--- output ---\n{}", run(&file))
    });
    let _ = std::fs::remove_dir_all(&dir);
    // Um caso que nem passa na análise não prova nada sobre o motor.
    let rejected: Vec<&String> = got.iter().filter(|g| g.contains("cannot run the program")).collect();
    assert!(rejected.is_empty(), "rejected before running: {rejected:#?}");

    const SEP: &str = "\n=== case ===\n";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/bytecode.txt");
    if std::env::var_os("AYIZE_BLESS").is_some() {
        std::fs::write(&path, got.join(SEP)).expect("write the expected file");
    }
    let want = std::fs::read_to_string(&path).expect("the expected file");
    let want: Vec<&str> = want.split(SEP).collect();
    let bad: Vec<String> =
        got.iter().zip(&want).filter(|(g, w)| g != *w).map(|(g, w)| format!("{g}\n--- expected ---\n{w}")).collect();
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n\n"));
    assert_eq!(got.len(), want.len(), "the number of cases changed: record them again with AYIZE_BLESS=1");
}
