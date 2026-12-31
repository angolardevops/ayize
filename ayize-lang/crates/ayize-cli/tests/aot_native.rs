//! Teste de equivalência do **binário nativo** (AEP-0019 Fase 3): `ayize build --native`
//! compila um programa do subset para um ELF; correr o binário tem de dar EXACTAMENTE a
//! mesma saída que o interpretador (`ayize run`) — o análogo AOT do harness JIT. Também
//! verifica que um programa FORA do subset (uso de `Dynamic`, ex.: string) devolve um ERRO
//! de build limpo e NÃO produz binário (o AOT é opt-in, sem fallback silencioso).
//!
//! Só corre a sério com a feature `jit` (LLVM 18). Sem ela, `--native` recusa de forma
//! limpa e o teste no-opa (passa), para não bloquear a CI base.

mod module_programs;

use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Uma pasta temporária só deste teste, apagada no fim: com nomes fixos, duas suítes ao mesmo tempo apagavam os
/// ficheiros uma da outra.
struct OwnDir(std::path::PathBuf);

impl OwnDir {
    fn new() -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ayize_aot_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        OwnDir(dir)
    }
}

impl std::ops::Deref for OwnDir {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for OwnDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Corre um programa que começa por escrever uma linha e tem de acabar até `limit` depois dela. Conta a partir da
/// linha, e não do arranque: o macOS examina cada binário novo antes de o deixar correr, e com a máquina carregada
/// isso já levou 19 s.
fn run_until_stop(name: &str, path: &std::path::Path, limit: Duration) -> (ExitStatus, String, String) {
    let mut child = Command::new(path).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("failed to run native binary");
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let (started, has_started) = mpsc::channel();
    let (ended, has_ended) = mpsc::channel();
    let stdout = std::thread::spawn(move || {
        let mut text = vec![0];
        // Sem uma primeira letra, o programa acabou sem escrever nada: quem chama vê a saída vazia.
        let n = out.read(&mut text).unwrap();
        text.truncate(n);
        let _ = started.send(());
        out.read_to_end(&mut text).unwrap();
        let _ = ended.send(());
        String::from_utf8_lossy(&text).into_owned()
    });
    let stderr = std::thread::spawn(move || {
        let mut text = Vec::new();
        err.read_to_end(&mut text).unwrap();
        String::from_utf8_lossy(&text).into_owned()
    });
    let mut give_up = |why: &str| -> ! {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{name}: {why}")
    };
    if has_started.recv_timeout(Duration::from_secs(180)).is_err() {
        give_up("the native binary did not start");
    }
    if has_ended.recv_timeout(limit).is_err() {
        give_up("the native binary did not stop at the error (kept running)");
    }
    (child.wait().unwrap(), stdout.join().unwrap(), stderr.join().unwrap())
}

/// `ayize run <path>` (interpretador) → stdout sem linhas de diagnóstico (`[...]`).
fn interp_output(bin: &str, path: &std::path::Path) -> String {
    let out = Command::new(bin)
        .arg("run")
        .arg(path)
        .output()
        .expect("failed to launch ayize run");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim_start().starts_with('['))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn native_binary_matches_interpreter() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar (compila com --features jit para correr)");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();

    // Um programa por tipo escalar de retorno de `main` (int/float/bool).
    let cases: &[&str] = &[
        // as chaves do `crypto` (AEP-0063).
        include_str!("native/crypto-seal.az"),
        include_str!("native/crypto-kem.az"),
        include_str!("native/crypto-sign.az"),
        include_str!("native/crypto-password.az"),
        // structs devolvidos por funções e métodos.
        include_str!("native/struct-return.az"),
        include_str!("native/struct-return-method.az"),
        include_str!("native/struct-return-fields.az"),
        include_str!("native/struct-return-nested.az"),
        include_str!("native/struct-return-alias.az"),
        include_str!("native/struct-return-slot.az"),
        include_str!("native/struct-return-tail.az"),
        include_str!("native/struct-return-loop.az"),
        // structs partilhados com valores dinâmicos, e criados em ciclos.
        include_str!("native/struct-shared.az"),
        include_str!("native/struct-loop.az"),
        include_str!("native/struct-loop-previous.az"),
        include_str!("native/struct-loop-reuse.az"),
        "fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(20) }\n",
        "fn area(r: float) -> float { return 3.0 * r * r }\nfn main() -> float { return area(2.0) / 2.0 }\n",
        "fn main() -> bool { let a = 3 > 1 && 2 < 5  return a }\n",
        // hello-world (string concat + print), retorno unidade.
        "fn main() { print(\"hello, \" + \"world\") }\n",
        // print de escalares (Display, com `\n`).
        "fn main() { print(42)  print(3.0)  print(true) }\n",
        // float shortest-round-trip (o `%g` daria `0.3`).
        "fn main() { print(0.1 + 0.2) }\n",
        // string em parâmetro/retorno + igualdade.
        "fn echo(s: string) -> string { return s }\nfn main() { print(echo(\"a\" + \"b\"))  if \"x\" == \"x\" { print(\"eq\") } }\n",
        // laço que constrói/concatena strings (smoke test de refcount — sem double-free).
        "fn main() {\n  let mut i = 0\n  while i < 100 {\n    let s = \"x\" + \"y\"\n    print(s)\n    i = i + 1\n  }\n}\n",
        // reatribuição do mesmo local (release(antigo) no Store) — sem double-free.
        "fn main() {\n  let mut s = \"a\"\n  s = \"b\"\n  s = \"c\" + \"d\"\n  print(s)\n}\n",
        // interpolação (AEP-0019 Fase 4): int/float/bool/string/misto — native ≡ interp.
        "fn main() { let n = 3  print(\"n = ${n}, sq = ${n * n}\") }\n",
        "fn main() { let x = 0.1 + 0.2  print(\"x = ${x}\") }\n",
        "fn main() { let b = 3 > 2  let s = \"hi\"  print(\"${b} and ${s}\") }\n",
        // `const` (AEP-0048, §2): o parser dobra-as em literais, por isso compilam como eles.
        "const N = 4\nconst NOME = \"lado ${N}\"\nfn main() -> int {\n  let mut s = 0\n  for i in 0..N { s = s + i }\n  if s == N + 2 { print(NOME) }\n  return s * N\n}\n",
        // formato na interpolação (AEP-0048, §1): a mesma função do interpretador, pela ponte.
        "fn main() { let pi = 3.14159  let n = 1234567  print(\"pi=[${pi:>8.3f}] ${n:,} ${255:#x} [${\"ab\":^6}] ${[1, 2]:?}\")\n  let mut i = 0\n  while i < 50 { print(\"${i:03d} ${float(i) * 0.5:.1f}\")  i = i + 1 } }\n",
        // uma função de topo usada como VALOR (AEP-0044, B5): vira a lambda que lhe reencaminha os
        // argumentos — em `map`/`reduce`, num `let` e como argumento de outra função.
        "fn dobro(x: int) -> int { return x * 2 }\nfn soma(a: int, b: int) -> int { return a + b }\nfn aplica(f: fn(int) -> int, x: int) -> int { return f(x) }\nfn main() {\n  print([1, 2, 3].map(dobro)[2])\n  print(aplica(dobro, 21))\n  let g = soma\n  print(g(2, 3))\n  print([1, 2, 3].reduce(soma, 0))\n}\n",
        // interpolação num laço (smoke test de refcount — sem double-free, memória limitada).
        "fn main() {\n  let mut i = 0\n  while i < 100 {\n    print(\"i = ${i}, double = ${i * 2}\")\n    i = i + 1\n  }\n}\n",
        // ── listas escalares (AEP-0019 Fase 4): índice, len, for, float, passar/retornar ──
        "fn main() -> int { let xs = [10, 20, 30, 40]  let mut s = 0  for x in xs { s = s + x }  return s }\n",
        "fn main() -> int { let xs = [5, 6, 7]  return xs[1] }\n",
        "fn main() -> int { let xs = [5, 6, 7]  return xs.len() }\n",
        "fn main() -> float { let ys = [1.5, 2.5]  return ys[0] + ys[1] }\n",
        "fn soma(xs: [int]) -> int { let mut s = 0  for x in xs { s = s + x }  return s }\nfn faz() -> [int] { return [1, 2, 3, 4] }\nfn main() -> int { return soma(faz()) }\n",
        // lista construída/iterada num laço (smoke test de refcount nativo — sem double-free).
        "fn main() -> int {\n  let mut i = 0\n  let mut acc = 0\n  while i < 100 {\n    let xs = [i, i + 1, i + 2]\n    for x in xs { acc = acc + x }\n    i = i + 1\n  }\n  return acc\n}\n",
        // ── mutação de listas escalares (AEP-0019 Fase 4): push + atribuição indexada ──
        "fn main() { let mut xs = [1, 2]  xs.push(3)  xs.push(4)  print(xs.len())  print(xs[3]) }\n",
        "fn main() { let mut xs = [10, 20, 30]  xs[1] = 99  print(xs[1]) }\n",
        // aliasing (Rc<RefCell>): o `xs` vê o push/atribuição feitos via `ys` (handle partilhado).
        "fn main() { let xs = [1, 2]  let ys = xs  ys.push(3)  print(xs.len()) }\n",
        "fn main() { let xs = [1, 2, 3]  let ys = xs  ys[0] = 42  print(xs[0]) }\n",
        // crescimento ao longo de muitos pushes (vários reallocs) + soma.
        "fn main() { let mut xs = [0]  let mut i = 1  while i < 1000 { xs.push(i)  i = i + 1 }  let mut s = 0  for x in xs { s = s + x }  print(s) }\n",
        "fn main() { let mut ys = [1.5]  ys.push(2.5)  print(ys[0] + ys[1]) }\n",
        // push num laço (smoke test de refcount nativo + realloc liberta o buffer antigo).
        "fn main() {\n  let mut i = 0\n  while i < 100 {\n    let mut xs = [i]\n    xs.push(i + 1)\n    xs.push(i + 2)\n    i = i + 1\n  }\n  print(i)\n}\n",
        // ── Result + `?` (AEP-0019 Fase 4): native ≡ interp ──
        // guarda clássico: Ok(5) / Err(div by zero).
        "fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn main() { print(checked_div(10, 2))  print(checked_div(10, 0)) }\n",
        // `?` propaga o Err para fora de `run`, que main imprime.
        "fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn run() -> Result<int, string> {\n  let x = checked_div(10, 0)?\n  return Ok(x + 1)\n}\nfn main() { print(run()) }\n",
        // `?` num Ok desempacota e continua.
        "fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn run() -> Result<int, string> {\n  let x = checked_div(20, 4)?\n  return Ok(x + 100)\n}\nfn main() { print(run()) }\n",
        // is_ok/is_err/unwrap_or (forma livre e fluente).
        "fn main() { let r = Ok(1)  print(is_ok(r))  print(r.is_err())  print(unwrap_or(r, 0)) }\n",
        "fn main() { let r = Err(\"e\")  print(r.is_ok())  print(r.unwrap_or(7)) }\n",
        // match Ok(x)/Err(e) sobre um Result.
        "fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn main() {\n  match checked_div(9, 3) {\n    Ok(v) => { print(v) },\n    Err(e) => { print(e) },\n  }\n  match checked_div(9, 0) {\n    Ok(v) => { print(v) },\n    Err(e) => { print(e) },\n  }\n}\n",
        // Result a viver numa lista heterogénea (valor de primeira classe).
        "fn main() { let xs = [Ok(1), Err(\"e\")]  print(xs[0])  print(xs[1]) }\n",
        // ── Mapas (AEP-0019 Fase 4): literal, índice, len, for-chaves, index-assign, print ──
        "fn main() { let m = {\"a\": 1, \"b\": 2}  print(m[\"a\"])  print(m.len())  for k in m { print(k) } }\n",
        "fn main() { let m = {\"a\": 1, \"b\": 2}  m[\"a\"] = 99  m[\"c\"] = 3  for k in m { print(k) }  print(m[\"a\"]) }\n",
        "fn main() { let m = {\"a\": 1, \"b\": 2}  print(m.contains(\"a\"))  print(m.get(\"b\"))  print(m.get(\"z\"))  print(m.remove(\"a\"))  print(m.len()) }\n",
        "fn main() { let m = {\"a\": 1, \"b\": 2}  print(m) }\n",
        "fn main() { let m = {\"a\": 1, \"b\": 2}  for k in m.keys() { print(k) }  for v in m.values() { print(v) } }\n",
        // mapa construído num laço (smoke de refcount nativo — sem double-free).
        "fn main() {\n  let mut n = 0\n  let mut i = 0\n  while i < 100 {\n    let m = {\"a\": \"x\", \"b\": \"y\"}\n    n = n + m.len()\n    i = i + 1\n  }\n  print(n)\n}\n",
        // ── Conjuntos (AEP-0019 Fase 4): literal, dedup, len, contains, for, union/inter/diff ──
        "fn main() { let s = set{3, 1, 3, 2}  print(s.len())  print(s.contains(1))  for x in s { print(x) } }\n",
        "fn main() { let s = set{1, 2}  print(s.add(3))  print(s.add(2))  print(s.len())  print(s.remove(1)) }\n",
        "fn main() { let a = set{1, 2, 3}  let b = set{2, 3, 4}  for x in a.union(b) { print(x) }  for x in a.inter(b) { print(x) }  for x in a.diff(b) { print(x) } }\n",
        "fn main() { let s = set{\"a\", \"b\", \"a\"}  print(s.len())  print(s) }\n",
        // conjunto construído num laço (smoke de refcount nativo).
        "fn main() {\n  let mut n = 0\n  let mut i = 0\n  while i < 100 {\n    let s = set{\"a\", \"b\", \"a\", \"c\"}\n    n = n + s.len()\n    i = i + 1\n  }\n  print(n)\n}\n",
        // ── Enums (tipos-soma) + match (AEP-0019 Fase 4): native ≡ interp ──
        // o exemplo canónico `area` (match-expr exaustivo, payload binding, multi-campo).
        "enum Shape { Circle(float), Rect(float, float), Empty }\nfn area(s: Shape) -> float { return match s { Circle(r) => 3.14159 * r * r, Rect(w, h) => w * h, Empty => 0.0 } }\nfn main() { print(area(Circle(2.0)))  print(area(Rect(3.0, 4.0)))  print(area(Empty)) }\n",
        // print de valores de enum: rendering nulária / com campos / multi-campo.
        "enum Shape { Circle(float), Rect(float, float), Empty }\nfn main() { print(Circle(2.0))  print(Rect(3.0, 4.0))  print(Empty) }\n",
        // match como statement com catch-all e payload multi-campo.
        "enum Shape { Circle(float), Rect(float, float), Empty }\nfn main() {\n  let s = Rect(3.0, 4.0)\n  match s {\n    Rect(w, h) => { print(w * h) },\n    _ => { print(0.0) },\n  }\n}\n",
        // match exaustivo sem `_` (todas as variantes), payload de int.
        "enum Opt { Some(int), None }\nfn main() {\n  let o = Some(7)\n  match o {\n    Some(v) => { print(v) },\n    None => { print(-1) },\n  }\n}\n",
        // igualdade de enums.
        "enum Color { Red, Green, Blue }\nfn main() { print(Red == Red)  print(Red == Blue) }\n",
        "enum Opt { Some(int), None }\nfn main() { print(Some(1) == Some(1))  print(Some(1) == Some(2))  print(Some(1) == None) }\n",
        // payload de string + variante nulária.
        "enum Msg { Text(string), Quit }\nfn main() { print(Text(\"hi\"))  print(Quit) }\n",
        // valores de enum numa lista, iterados (smoke de refcount nativo — sem double-free).
        "enum Color { Red, Green, Blue }\nfn main() {\n  let mut i = 0\n  while i < 100 {\n    let xs = [Red, Green, Blue]\n    for x in xs { print(x) }\n    i = i + 1\n  }\n}\n",
        // ── Closures + chamadas de ordem superior (AEP-0019 Fase 4): native ≡ interp ──
        "fn main() { let n = 10  let add = fn(x) => x + n  print(add(5)) }\n",
        "fn apply(f: fn(dyn) -> dyn, v: int) -> dyn { return f(v) }\nfn main() { let g = fn(x) => x * 2  print(apply(g, 21)) }\n",
        "fn adder(n: int) -> fn(dyn) -> dyn { return fn(x) => x + n }\nfn main() { let a5 = adder(5)  print(a5(100)) }\n",
        "fn main() { print((fn(x) => x + 1)(41)) }\n",
        "fn main() { let greeting = \"Hello, \"  let greet = fn(name) => greeting + name  print(greet(\"World\")) }\n",
        "fn main() { let f = fn(x: int) => x + 1  print(f) }\n",
        // factory de closures que capturam uma string, em laço — smoke de refcount (env release).
        "fn mkgreeter(prefix: string) -> fn(dyn) -> dyn { return fn(name) => prefix + name }\nfn main() {\n  let mut i = 0\n  while i < 100 {\n    let g = mkgreeter(\"Hi \")\n    print(g(\"Bob\"))\n    i = i + 1\n  }\n}\n",
        // ── AEP-0022 Fase 1: chamadas à stdlib VALOR-PURA compilam para nativo (native ≡ interp) ──
        "import math\nfn main() { print(math.sqrt(16.0))  print(math.pow(2.0, 10.0)) }\n",
        "import stats\nfn main() { print(stats.mean([1.0, 2.0, 3.0])) }\n",
        "import json\nfn main() { print(json.to_string({\"a\": 1, \"b\": 2})) }\n",
        "import encoding\nfn main() { print(encoding.base64_encode([104, 105])) }\n",
        "import hash\nfn main() { print(hash.sha256_hex([97, 98, 99])) }\n",
        "import text\nfn main() { print(text.levenshtein(\"kitten\", \"sitting\")) }\n",
        // chamadas à stdlib num laço (smoke de refcount nativo — sem double-free, memória limitada).
        "import hash\nfn main() {\n  let mut i = 0\n  while i < 100 {\n    print(hash.sha256_hex([97, 98, 99]))\n    i = i + 1\n  }\n}\n",
        // ── AEP-0022 Fase 3: callbacks de ordem superior compilam para nativo (native ≡ interp) ──
        // NOTA: imprimimos via interpolação (não `print(<lista>)` nu) porque o harness filtra linhas
        // que começam por `[` (diagnóstico) — uma lista impressa nua colidiria. A interpolação põe
        // a lista no meio da string, validando o mesmo resultado sem a colisão de filtro.
        // lista `map(f)` com callback nativo (trampolim) → [2, 4, 6].
        "fn main() { let xs = [1, 2, 3]  print(\"r = ${xs.map(fn(x) => x * 2)}\") }\n",
        // callback que CAPTURA + `filter`.
        "fn main() { let k = 100  let xs = [1, 2, 3]  print(\"r = ${xs.map(fn(x) => x + k)}\") }\n",
        "fn main() { let xs = [1, 2, 3, 4, 5, 6]  print(\"r = ${xs.filter(fn(x) => x % 2 == 0)}\") }\n",
        // `reduce` (callback de aridade 2) → escalar 10.
        "fn main() { let xs = [1, 2, 3, 4]  print(xs.reduce(fn(a, b) => a + b, 0)) }\n",
        // combinadores (AEP-0060). O `map` de um `Result` não se pode confundir com o da lista.
        "import opt\nfn main() {\n  let xs = [1, 2, 3]\n  print(xs.try_map(fn(x) => Ok(x * 2)))\n  print(\"8\".to_int().map(fn(x) => x + 1).unwrap_or(0))\n  print(\"z\".to_int().map_err(fn(e) => \"x: ${e}\"))\n  let (a, b) = xs.partition(fn(x) => x > 1)\n  print(\"r = ${a} ${b}\")\n  print(\"r = ${xs.group_by(fn(x) => x % 2)}\")\n  print(opt.unwrap_or(xs.find(fn(x) => x > 5), 0))\n}\n",
        // lambda anotado com escalares (AEP-0054).
        "fn main() { let f = fn(x: int, s: string) -> string => \"${s}${x}\"  print(f(1, \"a\"))  let g = fn(x: float) -> float => x  print(g(3.0)) }\n",
        // `retry.run` (callback de módulo, síncrono) → Ok(42).
        "import retry\nfn main() { print(retry.run(3, 0, fn() => Ok(42))) }\n",
        // `parallel.map` (callback em THREADS-WORKER, AEP-0022): o trampolim *snapshotável* atravessa
        // para as workers (fn_ptr + capturas deep-copiadas; env reconstruído thread-local) → mesma
        // lista, mesma ordem, que o interpretador. Interpolação evita a colisão do filtro `[`.
        "import parallel\nfn main() { let xs = [1, 2, 3, 4]  print(\"r = ${parallel.map(xs, fn(x) => x * x)}\") }\n",
        // callback paralelo que CAPTURA um escalar (Send) → corre em paralelo.
        "import parallel\nfn main() { let k = 10  let xs = [1, 2, 3]  print(\"r = ${parallel.map(xs, fn(x) => x * k)}\") }\n",
        // ── AEP-0022 Fase 4: módulos EFEITOSOS compilam para nativo (native ≡ interp) ──
        // O binário nativo executa o EFEITO de SO em tempo de execução (mesmo código de
        // `ayize-stdlib`). Estes casos são DETERMINÍSTICOS e auto-contidos: escrevem num caminho
        // único e leem-no de volta (o stdout é o readback, idêntico em native e interp).
        // io.write + io.read_to_string (o ficheiro é reescrito por cada corrida → readback estável).
        "import io\nfn main() { let _w = io.write(\"/tmp/ayz_aot_io_eq.txt\", \"native-io\")  print(unwrap_or(io.read_to_string(\"/tmp/ayz_aot_io_eq.txt\"), \"FAIL\")) }\n",
        // fs.exists / fs.size sobre um ficheiro escrito por io.write.
        "import io\nimport fs\nfn main() { let _w = io.write(\"/tmp/ayz_aot_fs_eq.txt\", \"abcde\")  print(fs.exists(\"/tmp/ayz_aot_fs_eq.txt\"))  print(fs.size(\"/tmp/ayz_aot_fs_eq.txt\")) }\n",
        // os.env de uma variável presente em todo o ambiente (PATH) → ?string. O native e o interp
        // herdam o MESMO ambiente do processo de teste, por isso a leitura é idêntica.
        "import os\nfn main() { print(os.env(\"PATH\")) }\n",
        // http.get a um host bloqueado (SSRF guard) → o MESMO Err marshalado, sem rede.
        "import http\nfn main() { print(http.get(\"http://127.0.0.1:1/\")) }\n",
        // ── AEP-0022 (TAG_TUPLE): tuplos atravessam a ponte e destructuram-se em nativo ──
        // `Matrix.lu()` devolve `Result<(Matrix, Matrix, Matrix)>` — um TUPLO de Objects via a ponte;
        // `?` desempacota e `let (l, u, p) = ...` extrai por posição (DynTupleGet). native ≡ interp.
        "import sci\nfn run() -> Result<int, string> {\n  let m = sci.identity(3)\n  let (l, u, p) = m.lu()?\n  print(l)\n  print(u)\n  print(p)\n  return Ok(0)\n}\nfn main() { print(run()) }\n",
        // `Matrix.qr()` → `Result<(Matrix, Matrix)>` — tuplo de 2 Objects.
        "import sci\nfn run() -> Result<int, string> {\n  let m = sci.identity(2)\n  let (q, r) = m.qr()?\n  print(q)\n  print(r)\n  return Ok(0)\n}\nfn main() { print(run()) }\n",
        // ── AEP-0022 (Result<Object> → Object): método sobre uma conexão/objecto obtido por `?` ──
        // `regex.new(p)?` devolve `Result<Regex>`; o `?` desempacota para um Object → `re.is_match(s)`
        // despacha por StdMethod (a ponte → call_method). native ≡ interp.
        "import regex\nfn run() -> Result<int, string> {\n  let re = regex.new(\"a+\")?\n  print(re.is_match(\"aaa\"))\n  print(re.is_match(\"bbb\"))\n  return Ok(0)\n}\nfn main() { print(run()) }\n",
        // `bytes` (AEP-0041 F4): o mesmo `.out` do interpretador, e um programa SEM stdlib, que tem na
        // mesma de ligar a ponte.
        include_str!("../../../conformance/67-bytes-nativo.az"),
        // ordem entre strings (AEP-0061 §3).
        "fn ordenada(xs: [string]) -> bool {\n  let mut ok = true\n  for i in 1..xs.len() { if !(xs[i - 1] <= xs[i]) { ok = false } }\n  return ok\n}\nfn main() {\n  let a = \"a\"\n  print(a < \"b\")\n  print(a > \"b\")\n  print(a <= a + \"\")\n  print(\"\" >= a)\n  print(\"ana\" < \"anabela\")\n  print(\"Z\" < \"a\")\n  print(\"z\" < \"é\")\n  print(\"€\" < \"🙂\")\n  print(\"10\" < \"9\")\n  print(ordenada([\"\", \"10\", \"9\", \"Zé\", \"ana\", \"é\", \"🙂\"]))\n  print(ordenada([\"b\", \"a\"]))\n  let m: list<dyn> = [\"b\", 1, \"a\"]\n  print(m[2] < m[0])\n}\n",
        // temporários vivos através dos blocos abertos a meio de uma expressão (ver o `.az`).
        include_str!("../../../conformance/68-temporarios-entre-blocos.az"),
        "fn main() { let b = b\"ab\\xff\"  print(b)  print(b[1..3] == b\"b\\xff\") }\n",
        // As fatias abertas de `bytes` (AEP-0048 §3): o fim omisso é o comprimento, sem cópia.
        "fn main() {\n  let b = b\"abcdef\"\n  print(b[2..])\n  print(b[..2])\n  print(b[..].len())\n  print(b[1..=2])\n  let n = 3\n  print(b[n..] == b\"def\")\n}\n",
        // As fatias de listas e de strings vão pela ponte `__slice.range`, com as regras do interpretador.
        // (as listas vão numa interpolação: o comparador descarta as linhas que começam por `[`.)
        "fn main() {\n  let xs = [1, 2, 3, 4]\n  print(\"xs=${xs[..=1]}\")\n  print(xs[1..].len())\n  let fs = [1.5, 2.5]\n  print(\"fs=${fs[1..]}\")\n  let s = \"olá mundo\"\n  print(s[4..])\n  print(s[..3] + \"!\")\n  let ws = [\"a\", \"b\", \"c\"]\n  print(\"ws=${ws[1..]}\")\n}\n",
    ];

    // sql (SQLite, auto-contido) só liga ao nativo com a feature `sql` (drivers de fio). Com ela:
    // CREATE + INSERT + SELECT → as MESMAS linhas (e o MESMO ficheiro .db) em native e interp.
    #[cfg(feature = "sql")]
    let cases: Vec<&str> = {
        let mut v = cases.to_vec();
        v.push(
            "import sql\nfn main() {\n  let db = \"/tmp/ayz_aot_sql_eq.db\"\n  let _a = sql.sqlite_exec(db, \"CREATE TABLE IF NOT EXISTS t (id INTEGER, name TEXT)\")\n  let _x = sql.sqlite_exec(db, \"DELETE FROM t\")\n  let _b = sql.sqlite_exec(db, \"INSERT INTO t (id, name) VALUES (1, 'alice')\")\n  let _c = sql.sqlite_exec(db, \"INSERT INTO t (id, name) VALUES (2, 'bob')\")\n  print(sql.sqlite_query(db, \"SELECT id, name FROM t ORDER BY id\"))\n}\n",
        );
        // db.query SOBRE A CONEXÃO (Result<Object> → Object via `?`): a conexão é um Object e o
        // método `query` despacha por StdMethod. `DELETE` torna o efeito idempotente (mesma saída
        // em native e interp, independentemente do estado anterior do ficheiro).
        v.push(
            "import sql\nfn run() -> Result<int, string> {\n  let p = \"/tmp/ayz_aot_sql_conn_eq.db\"\n  let _c = sql.sqlite_exec(p, \"CREATE TABLE IF NOT EXISTS t (id INTEGER, name TEXT)\")\n  let _x = sql.sqlite_exec(p, \"DELETE FROM t\")\n  let _d = sql.sqlite_exec(p, \"INSERT INTO t (id, name) VALUES (1, 'alice')\")\n  let db = sql.sqlite(p)?\n  print(db.query(\"SELECT id, name FROM t ORDER BY id\"))\n  return Ok(0)\n}\nfn main() { print(run()) }\n",
        );
        // `Ok()` é o que devolve uma função `-> Result<(), E>` (AEP-0043).
        v.push(
            "fn f(n: int) -> Result<(), string> {\n  if n < 0 { return Err(\"negativo\") }\n  return Ok()\n}\nfn g(n: int) -> Result<(), string> {\n  f(n)?\n  print(\"passou\")\n  return Ok()\n}\nfn main() {\n  print(f(1))\n  print(g(1))\n  print(g(0 - 1))\n  match f(1) { Ok(v) => print(v), Err(e) => print(e) }\n}\n",
        );
        // `http.router` (AEP-0050): o router é um Object e encaminha pelo `http.dispatch`; o 405
        // traz o `Allow`, e o middleware envolve o handler, como no interpretador.
        v.push(
            "import http\nfn main() {\n  let r = http.router()\n  r.use(fn(req, next) => next(req))\n  r.get(\"/u/:id\", fn(req) => \"ok\")\n  print(http.dispatch(r, {\"method\": \"GET\", \"path\": \"/u/42\", \"headers\": {}}))\n  print(http.dispatch(r, {\"method\": \"POST\", \"path\": \"/u/42\", \"headers\": {}}))\n  print(http.dispatch(r, {\"method\": \"GET\", \"path\": \"/nada\", \"headers\": {}}))\n}\n",
        );
        v
    };

    for (i, src) in cases.iter().enumerate() {
        let src_path = dir.join(format!("ayize_aot_{i}.az"));
        let bin_path = dir.join(format!("ayize_aot_{i}.bin"));
        // os programas que escrevem ficheiros também os escrevem na pasta do teste.
        let src = src.replace("/tmp/ayz_", &format!("{}/ayz_", dir.display()));
        std::fs::write(&src_path, src).unwrap();

        let build = Command::new(bin)
            .arg("build")
            .arg("--native")
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("failed to launch ayize build --native");
        assert!(
            build.status.success(),
            "native build failed for case {i}:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );
        assert!(bin_path.exists(), "case {i}: native binary was not produced");

        // corre o binário nativo standalone.
        let native = Command::new(&bin_path)
            .output()
            .expect("failed to run the native binary");
        let native_out = String::from_utf8_lossy(&native.stdout).trim_end().to_string();
        let interp_out = interp_output(bin, &src_path);

        assert_eq!(
            native_out, interp_out,
            "case {i}: native binary output diverges from the interpreter"
        );

        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&bin_path);
    }
}

/// Um `main` com `?` compila; se acaba num `Err`, o executável falha como o `ayize run`.
#[test]
fn native_main_result_matches_interpreter() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let base = std::env::temp_dir().join(format!("ayize_aot_main_{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let f = "fn f(n: int) -> Result<int, string> { if n > 2 { return Err(\"grande\") } return Ok(n) }\n";
    for (corpo, code) in [
        ("let a = f(1)?  print(a)", 0),
        ("let a = f(3)?  print(a)", 1),
        ("return Ok(\"fim\")", 0),
        ("return Err(\"mau\")", 1),
    ] {
        let (az, exe) = (base.join("m.az"), base.join("m"));
        let ret = if corpo.starts_with("return") { " -> Result<string, string>" } else { "" };
        std::fs::write(&az, format!("{f}fn main(){ret} {{ print(\"antes\")  print(is_ok(f(1)))  {corpo} }}\n")).unwrap();
        let b = Command::new(bin).args(["build", "--native"]).arg(&az).arg("-o").arg(&exe).output().unwrap();
        assert!(b.status.success(), "{corpo}: {}", String::from_utf8_lossy(&b.stderr));
        let run = Command::new(bin).arg("run").arg(&az).output().unwrap();
        let jit = Command::new(bin).args(["run", "--jit"]).arg(&az).output().unwrap();
        let aot = Command::new(&exe).output().unwrap();
        assert!(!String::from_utf8_lossy(&jit.stderr).contains("a interpretar"), "{corpo}: o JIT não compilou");
        for o in [&run, &jit, &aot] {
            assert_eq!(o.status.code(), Some(code), "{corpo}: {o:?}");
            assert_eq!(o.stdout, run.stdout, "{corpo}");
            let e = String::from_utf8_lossy(&o.stderr);
            assert_eq!(e.contains("[E0524] the program exited with an error: "), code == 1, "{corpo}: {e}");
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// STRESS nativo (AEP-0019 Fase 4): um binário que faz ~100k concatenações/alocações de
/// string num laço tem de correr até ao fim SEM crashar (um double-free crasharia com
/// SIGABRT/SIGSEGV → exit status != 0). A memória fica LIMITADA pela disciplina balanceada
/// de retain/release (o valor anterior do slot é libertado em cada `Store`); se o
/// `/usr/bin/time -v` existir, confirmamos que o RSS máximo fica abaixo de um tecto
/// generoso (uma fuga de 100k strings excederia-o largamente).
#[test]
fn native_string_loop_stress_no_crash_bounded_rss() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_stress.az");
    let bin_path = dir.join("ayize_aot_stress.bin");
    // 100k iterações: reatribui `s` (concat) sem imprimir (saída pequena); a memória fica
    // limitada porque cada `Store` liberta o valor anterior.
    let src = "fn main() -> int {\n  let mut s = \"x\"\n  let mut i = 0\n  while i < 100000 {\n    s = \"a\" + \"b\"\n    i = i + 1\n  }\n  return i\n}\n";
    std::fs::write(&src_path, src).unwrap();

    let build = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    assert!(
        build.status.success(),
        "native stress build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    // Corre o binário; tem de terminar com sucesso (um double-free crasharia).
    let run = Command::new(&bin_path)
        .output()
        .expect("failed to run the native stress binary");
    assert!(
        run.status.success(),
        "native stress binary crashed or exited non-zero (status {:?}) — possible double-free/UAF",
        run.status
    );

    // RSS limitado (se `/usr/bin/time -v` existir): tecto generoso de 64 MiB. Uma fuga de
    // 100k strings (cada ≥ 24 bytes + overhead do alocador) consumiria muito mais; este
    // tecto distingue claramente "limitado" de "a vazar". Se a ferramenta não existir,
    // a ausência de fuga já está provada pelo teste de live-count (in-process JIT).
    if std::path::Path::new("/usr/bin/time").exists() {
        let timed = Command::new("/usr/bin/time")
            .arg("-v")
            .arg(&bin_path)
            .output()
            .expect("failed to launch /usr/bin/time");
        let stderr = String::from_utf8_lossy(&timed.stderr);
        if let Some(line) = stderr.lines().find(|l| l.contains("Maximum resident set size")) {
            if let Some(kb) = line.rsplit(':').next().and_then(|s| s.trim().parse::<u64>().ok()) {
                assert!(
                    kb < 64 * 1024,
                    "native stress RSS not bounded: {kb} KiB (expected < 64 MiB) — leak?"
                );
                eprintln!("native stress max RSS: {kb} KiB (bounded)");
            }
        }
    }

    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

/// O RSS máximo de `bin` em KiB, ou `None` se não houver `/usr/bin/time`. O GNU (`-v`) reporta em
/// KiB; o do macOS (`-l`) em bytes.
fn max_rss_kib(bin: &std::path::Path) -> Option<u64> {
    let mac = cfg!(target_os = "macos");
    let out = Command::new("/usr/bin/time").arg(if mac { "-l" } else { "-v" }).arg(bin).output().ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stderr.lines().find(|l| l.to_lowercase().contains("maximum resident set size"))?;
    let n: u64 = line.split(|c: char| !c.is_ascii_digit()).find(|t| !t.is_empty())?.parse().ok()?;
    Some(if mac { n / 1024 } else { n })
}

/// Um ciclo longo com temporários que atravessam blocos, no ramo de sucesso e no de erro: não
/// crasha nem faz crescer a memória. Uma só string perdida por volta já passaria o tecto.
#[test]
fn native_temporaries_across_blocks_bounded_rss() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_xblk_stress.az");
    let bin_path = dir.join("ayize_aot_xblk_stress.bin");
    let src = r#"enum E { A(string), B }
fn g(n: int) -> Result<int, string> { if n % 2 == 0 { return Err("e") } return Ok(n) }
fn h(a: string, n: int) -> int { return a.len() + n * 0 }
fn flag(a: string, b: bool) -> int { if b { return a.len() } return 0 }
fn cat(a: string, b: string) -> string { return a + b }
fn attempt(q: string, n: int) -> Result<int, string> { return Ok(h("a long enough prefix to be seen in the RSS: " + q, g(n)?)) }
fn main() {
  let q = "z"
  let mut i = 0
  let mut t = 0
  while i < 600000 {
    if is_ok(attempt(q, i)) { t = t + 1 }
    t = t + flag("ab" + q, i > 5 && "a" + q == "az")
    t = t + h("ab" + q, unwrap_or(g(i), 0))
    t = t + cat("ab" + q, match A("k") { A(s) => s + q, B => "b" }).len()
    i = i + 1
  }
  print(t)
}
"#;
    std::fs::write(&src_path, src).unwrap();
    let build = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    assert!(build.status.success(), "native build failed:\n{}", String::from_utf8_lossy(&build.stderr));

    let run = Command::new(&bin_path).output().expect("failed to run the native binary");
    assert!(run.status.success(), "crashed ({:?}) — possible double-free/UAF", run.status);
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "6899982");
    if let Some(kib) = max_rss_kib(&bin_path) {
        assert!(kib < 24 * 1024, "RSS not bounded: {kib} KiB (expected < 24 MiB) — leak?");
    }

    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

#[test]
fn native_build_rejects_out_of_subset() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    // Programa GENUINAMENTE fora do subset → MIR contém `Unsupported` → build error, SEM binário.
    // (Strings/listas/Result/enums/CLOSURES JÁ compilam — `Dynamic`, não `Unsupported`.) Usamos uma
    // lista VAZIA de `dyn` (`Unsupported`), que continua fora do subset.
    let src_path = dir.join("ayize_aot_dynamic.az");
    let bin_path = dir.join("ayize_aot_dynamic.bin");
    let _ = std::fs::remove_file(&bin_path);
    std::fs::write(&src_path, "fn main() -> int { let xs: list<dyn> = []  return xs.len() }\n").unwrap();

    let out = Command::new(bin)
        .arg("build")
        .arg("--native")
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");

    assert!(
        !out.status.success(),
        "out-of-subset program should NOT build to native"
    );
    assert!(
        !bin_path.exists(),
        "out-of-subset program must not produce a binary (no silent fallback)"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("outside the compiled subset"),
        "expected a clean out-of-subset error, got: {stderr}"
    );
    // a mensagem diz QUE função e que linha (AEP-0044, B5), não uma lista fixa do que compila
    assert!(
        stderr.contains("`main`, line 1: fn main() -> int { let xs: list<dyn> = []  return xs.len() }"),
        "expected the function and line that leave the subset, got: {stderr}"
    );
    let _ = std::fs::remove_file(&src_path);
}

/// Um `u8` local compilava como `int`: o binário escrevia 300 onde o `run` dá E0521. Até à F5 do
/// AEP-0043, o build recusa e aponta a linha.
#[test]
fn native_build_rejects_fixed_size_numbers() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let dir = OwnDir::new();
    let src_path = dir.join(format!("ayize_aot_u8_{}.az", std::process::id()));
    let bin_path = src_path.with_extension("bin");
    std::fs::write(&src_path, "fn main() {\n    let b: u8 = 200\n    let c: u8 = 100\n    print(b + c)\n}\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let built = bin_path.exists();
    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
    assert!(!out.status.success() && !built, "a u8 must not compile as an int");
    assert!(stderr.contains("`main`, line 2: let b: u8 = 200"), "expected the line of the `u8`, got: {stderr}");
}

/// Os padrões que o nativo ainda não baixa (AEP-0055) recusam-se; nunca dão outro resultado.
#[test]
fn native_build_rejects_new_patterns_and_method_values() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let dir = OwnDir::new();
    let programs = [
        "fn main() { match 3 { n if n > 2 => print(1), _ => print(2) } }",
        "fn main() { match 3 { 1 | 3 => print(1), _ => print(2) } }",
        "fn main() { match [1, 2] { [] => print(0), [x, ..r] => print(x, r) } }",
        "fn f(x: ?int) -> int { return match x { nil => 0, n => n } }\nfn main() { print(f(nil)) }",
        "struct P { x: int }\nfn main() { let P { x } = P { x: 4 }  print(x) }",
        "fn main() { print([(1, 2)].map(fn((a, b)) => a + b)) }",
        // AEP-0056: um método como valor
        "struct P { x: int }\nimpl P { fn m(self) -> int => self.x }\nfn main() { let f = P { x: 3 }.m  print(f()) }",
        "struct P { x: int }\nimpl P { fn m(self) -> int => self.x }\nfn f(p: P) -> dyn { return p.m }\nfn main() { print(f(P { x: 3 })()) }",
    ];
    for (i, src) in programs.iter().enumerate() {
        let src_path = dir.join(format!("ayize_aot_pattern_{i}.az"));
        let bin_path = dir.join(format!("ayize_aot_pattern_{i}.bin"));
        let _ = std::fs::remove_file(&bin_path);
        std::fs::write(&src_path, src).expect("write the program");
        let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .args(["build", "--native"])
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("failed to launch ayize build --native");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && !bin_path.exists(), "built: {src}");
        assert!(stderr.contains("outside the compiled subset"), "{src}\n{stderr}");
        let _ = std::fs::remove_file(&src_path);
    }
}

/// AEP-0044, B5: um `http.serve` com um handler COM NOME tem build nativo (antes, a função usada
/// como valor caía fora do subset, e a mensagem afirmava que o `http serve` compilava).
#[test]
fn native_build_http_serve_with_named_handler() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_http_named.az");
    let bin_path = dir.join("ayize_aot_http_named.bin");
    let _ = std::fs::remove_file(&bin_path);
    std::fs::write(
        &src_path,
        "import http\nfn h(_req: dyn) -> dyn { return {\"body\": \"ok\"} }\nfn main() -> int { http.serve(\"127.0.0.1:0\", h)  return 0 }\n",
    )
    .unwrap();
    let out = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(bin_path.exists());
    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

/// AEP-0022 Fase 5 (gestão de tamanho): o binário nativo é *stripped* + `--gc-sections` por
/// defeito. Um programa CORE (sem stdlib) liga só `libayize_rt.a` e fica PEQUENO — bem abaixo do
/// binário não-stripped de ~6 MB. Guarda o ganho (core medido ≈ 0,34 MB; teto folgado de 3 MB).
#[test]
fn native_core_binary_is_small_and_stripped() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_size.az");
    let bin_path = dir.join("ayize_aot_size.bin");
    let _ = std::fs::remove_file(&bin_path);
    std::fs::write(&src_path, "fn main() { print(2 + 2) }\n").unwrap();

    let out = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    assert!(out.status.success(), "core program should build to native");
    let size = std::fs::metadata(&bin_path).expect("binary exists").len();
    assert!(
        size < 3_000_000,
        "stripped core native binary should be small (got {size} bytes)"
    );
    // corre e produz a saída esperada (o strip não quebra a execução).
    let run = Command::new(&bin_path).output().expect("run native binary");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "4");
    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

/// Programa GENUINAMENTE fora do subset compilável (chamada a stdlib com um callback MULTI-thread —
/// `parallel.map` corre o callback em threads-worker, que recusam um callback nativo não-`Send`) →
/// build error nativo limpo, SEM binário. (As funções VALOR-PURA — math/stats/json — e os módulos
/// EFEITOSOS — io/fs/os/http/sql, AEP-0022 Fase 4 — JÁ compilam; ver o harness de equivalência.)
/// Confirma que uma chamada FORA da allow-list cai num erro limpo, não num resultado errado, no AOT.
#[test]
fn native_build_rejects_non_allowlisted_stdlib_call() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_stdlib.az");
    let bin_path = dir.join("ayize_aot_stdlib.bin");
    let _ = std::fs::remove_file(&bin_path);
    // `parallel.go` devolve um handle de tarefa (Task Object) → fora da allow-list nativa → o
    // `build --native` recusa com erro limpo. (`parallel.map` JÁ compila para nativo via o
    // trampolim snapshotável — coberto pelos casos de equivalência acima.)
    std::fs::write(
        &src_path,
        "import parallel\nfn main() { let _t = parallel.go(fn() => 1)  print(\"x\") }\n",
    )
    .unwrap();

    let out = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    assert!(!out.status.success(), "a non-allow-listed stdlib call should NOT build to native");
    assert!(!bin_path.exists(), "no binary for out-of-subset program");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("outside the compiled subset"),
        "expected a clean out-of-subset error, got: {stderr}"
    );
    let _ = std::fs::remove_file(&src_path);
}

/// Lista DINÂMICA / HETEROGÉNEA → compila a binário nativo e corre (AEP-0019 Fase 4, AyValue).
#[test]
fn native_dynamic_list_builds_and_runs() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_dynlist.az");
    let bin_path = dir.join("ayize_aot_dynlist.bin");
    let _ = std::fs::remove_file(&bin_path);
    // imprime cada elemento de uma lista heterogénea (retorno unidade) — caso canónico.
    std::fs::write(
        &src_path,
        "fn main() { let xs: list<dyn> = [1, \"two\", true]  for x in xs { print(x) } }\n",
    )
    .unwrap();

    let out = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "dynamic list should build to native, stderr: {stderr}");
    assert!(bin_path.exists(), "expected a native binary");

    let run = Command::new(&bin_path).output().expect("failed to run native binary");
    assert!(run.status.success(), "native binary should run cleanly");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(stdout, "1\ntwo\ntrue\n", "native output must match the interpreter");

    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

/// Índice de lista fora de limites no binário NATIVO: o programa tem de FALHAR de forma
/// observável (exit != 0), como o interpretador (que reporta E0502). A mensagem/forma
/// difere (o AOT não tem o interpretador para dar o código exacto — ver a nota de gap no
/// AEP-0019); o que se exige aqui é a equivalência OBSERVÁVEL "ambos falham".
#[test]
fn native_list_oob_aborts_like_interpreter() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let src_path = dir.join("ayize_aot_oob.az");
    let bin_path = dir.join("ayize_aot_oob.bin");
    let src = "fn main() -> int { let xs = [1, 2]  return xs[5] }\n";
    std::fs::write(&src_path, src).unwrap();

    let build = Command::new(bin)
        .args(["build", "--native"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");
    assert!(
        build.status.success(),
        "OOB program is IN-subset and must build:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    // o binário nativo tem de FALHAR (exit != 0) ao atingir o índice fora de limites.
    let native = Command::new(&bin_path).output().expect("failed to run native binary");
    assert!(
        !native.status.success(),
        "native OOB binary should fail (exit != 0), like the interpreter errors"
    );
    // o interpretador também erra (exit != 0).
    let interp = Command::new(bin)
        .arg("run")
        .arg(&src_path)
        .output()
        .expect("failed to run interpreter");
    assert!(!interp.status.success(), "interpreter should error on OOB too");

    let _ = std::fs::remove_file(&src_path);
    let _ = std::fs::remove_file(&bin_path);
}

/// Auditoria C2: o binário nativo PÁRA no ponto do erro (overflow, divisão por zero, índice
/// inválido — também num callee), como o interpretador. Antes corria até ao fim de `main` com o
/// valor-substituto (`0`): um ciclo cuja condição dependesse dele nunca terminava. Cada programa
/// imprime `antes`, falha, e depois tem um ciclo infinito — só passa se o binário parar já.
#[test]
fn native_stops_at_the_error_point() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let cases = [
        (
            "idx",
            "fn main() {\n  let xs = [1, 2]\n  print(\"antes\")\n  let k = xs[5]\n  let mut i = 0\n  while k == 0 { i = i + 1 }\n  print(i)\n}\n",
            "E0502",
        ),
        (
            "ovf",
            "fn main() {\n  let mut x = 9223372036854775807\n  print(\"antes\")\n  x = x + 1\n  let mut n = 0\n  while x < 0 { n = n + 1 }\n  print(n)\n}\n",
            "E0521",
        ),
        (
            "div",
            "fn f(a: int, b: int) -> int { return a / b }\nfn main() {\n  print(\"antes\")\n  let r = f(1, 0)\n  let mut n = 0\n  while r == 0 { n = n + 1 }\n  print(n)\n}\n",
            "E0501",
        ),
        (
            "bytes_idx",
            "fn main() {\n  let b = b\"ab\"\n  print(\"antes\")\n  let k = b[2]\n  while k == k { }\n}\n",
            "E0502",
        ),
        (
            "bytes_fatia",
            "fn main() {\n  let b = b\"ab\"\n  print(\"antes\")\n  let k = b[1..3]\n  while k == k { }\n}\n",
            "E0502",
        ),
        (
            "bytes_fatia_aberta",
            "fn main() {\n  let b = b\"ab\"\n  print(\"antes\")\n  let k = b[3..]\n  while k == k { }\n}\n",
            "E0502",
        ),
        (
            "str_fatia",
            "fn main() {\n  let s = \"abc\"\n  print(\"antes\")\n  let k = s[1..9]\n  while k == k { }\n}\n",
            "E0502",
        ),
        (
            "bytes_metodo",
            "fn main() {\n  let b = b\"ab\"\n  print(\"antes\")\n  let k = b.contains(256)\n  while k == k { }\n}\n",
            "E0534",
        ),
        (
            "bytes_param",
            "fn f(b: bytes) -> int { return b.len() }\nfn main() {\n  print(\"antes\")\n  let xs: list<dyn> = [\"a\", 1]\n  for x in xs { let k = f(x)  while k == k { } }\n}\n",
            "E0510",
        ),
        (
            "minneg",
            "fn f(a: int, b: int) -> int { return a / b }\nfn main() {\n  print(\"antes\")\n  let m = -9223372036854775807 - 1\n  let r = f(m, -1)\n  let mut n = 0\n  while r == 0 { n = n + 1 }\n  print(n)\n}\n",
            "E0521",
        ),
        // elementos ou chaves que não se comparam: a lista nunca volta por ordenar.
        (
            "sort_desc_misto",
            "fn main() {\n  let xs: list<dyn> = [3, \"a\", 1]\n  print(\"antes\")\n  print(xs.sort_desc())\n}\n",
            "E0546",
        ),
        (
            "sort_by_chave",
            "fn main() {\n  let xs = [3, 1, 2]\n  print(\"antes\")\n  print(xs.sort_by(fn(x) => x == 1))\n}\n",
            "E0546",
        ),
        // sem o tipo de `x`, o nativo esperava um `bool`: uma coluna é um erro, e não `false` (AEP-0072).
        (
            "coluna_dyn_ordem",
            "import data\nfn f(x: dyn, n: int) -> dyn { return x > n }\nfn main() {\n  let c = data.column([1, 9])\n  print(\"antes\")\n  print(f(c, 5))\n}\n",
            "E0510",
        ),
        (
            "coluna_dyn_igual",
            "import data\nfn f(x: dyn, n: int) -> dyn { return x != n }\nfn main() {\n  let c = data.column([1, 9])\n  print(\"antes\")\n  print(f(c, 5))\n}\n",
            "E0510",
        ),
        // chamar o que não é uma função saltava para o endereço 0 (SIGSEGV).
        (
            "chama_int",
            "fn chama(f: dyn) -> dyn { return f(1, 2) }\nfn main() {\n  print(\"antes\")\n  print(chama(3))\n}\n",
            "E0530",
        ),
        // com argumentos a mais a lambda corria; com argumentos a menos lia o que ninguém passou.
        (
            "aridade_mais",
            "fn chama(f: dyn) -> dyn { return f(1, 2) }\nfn main() {\n  print(\"antes\")\n  print(chama(fn(x) => x))\n}\n",
            "E0581",
        ),
        (
            "aridade_menos",
            "fn chama(f: dyn) -> dyn { return f(1) }\nfn main() {\n  print(\"antes\")\n  print(chama(fn(x, y) => y))\n}\n",
            "E0581",
        ),
    ];
    for (name, src, code) in cases {
        let src_path = dir.join(format!("{name}.az"));
        let bin_path = dir.join(format!("{name}.bin"));
        std::fs::write(&src_path, src).unwrap();
        let build = Command::new(bin)
            .args(["build", "--native"])
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("failed to launch ayize build --native");
        assert!(build.status.success(), "{name}: must build:\n{}", String::from_utf8_lossy(&build.stderr));

        let (status, out, err) = run_until_stop(name, &bin_path, Duration::from_secs(20));
        assert!(!status.success(), "{name}: must exit != 0");
        assert_eq!(out, "antes\n", "{name}: nothing may run after the error");
        // o MESMO código E05xx que o interpretador reporta (antes: mensagem genérica sem código).
        assert!(err.contains("runtime error") && err.contains(code), "{name}: must report {code}, got: {err}");
        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&bin_path);
    }
}

/// LE-006 (B3): recursão sem fim no binário nativo dá `[E0522]` e exit 1, como o interpretador,
/// em vez de SIGSEGV (exit 139). Uma recursão funda mas finita (9000, abaixo do limite de 10000
/// do interpretador) continua a correr até ao fim.
#[test]
fn native_deep_recursion_is_e0522_not_sigsegv() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = OwnDir::new();
    let cases = [
        ("ayize_aot_rec_inf", "fn f(n: int) -> int { return 1 + f(n + 1) }\nfn main() { print(f(0)) }\n", None),
        (
            "ayize_aot_rec_9k",
            "fn d(n: int) -> int { if n == 0 { return 0 } return 1 + d(n - 1) }\nfn main() { print(d(9000)) }\n",
            Some("9000"),
        ),
    ];
    for (name, src, ok_out) in cases {
        let src_path = dir.join(format!("{name}.az"));
        let bin_path = dir.join(format!("{name}.bin"));
        std::fs::write(&src_path, src).unwrap();
        let build = Command::new(bin)
            .args(["build", "--native"])
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("failed to launch ayize build --native");
        assert!(build.status.success(), "{name} must build:\n{}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&bin_path).output().expect("failed to run native binary");
        let stderr = String::from_utf8_lossy(&out.stderr);
        match ok_out {
            None => {
                assert_eq!(out.status.code(), Some(1), "{name}: exit 1, não um sinal: {:?}\n{stderr}", out.status);
                assert!(stderr.contains("[E0522]"), "{name}: stderr: {stderr}");
            }
            Some(expected) => {
                assert!(out.status.success(), "{name}: {:?}\n{stderr}", out.status);
                assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
            }
        }
        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&bin_path);
    }
}

/// `--cpu` só muda as instruções: a base (a omissão) e a desta máquina dão a mesma saída. Um valor
/// desconhecido, ou a opção sem `--native`, é recusado.
#[test]
fn native_cpu_option() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let dir = std::env::temp_dir().join(format!("ayize-cpu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("p.az"),
        "fn main() {\n  let mut s = 0.0\n  let mut i = 0\n  while i < 1000 { s = s * 0.5 + 1.25  i = i + 1 }\n  print(s)\n}\n",
    )
    .unwrap();
    let ayize = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_ayize")).current_dir(&dir).args(args).output().unwrap();
    for (out, cpu) in [("omissao", None), ("base", Some("--cpu=base")), ("nativo", Some("--cpu=native"))] {
        let mut args = vec!["build", "--native", "p.az", "-o", out];
        args.extend(cpu);
        let o = ayize(&args);
        assert!(o.status.success(), "{out}: {}", String::from_utf8_lossy(&o.stderr));
        let run = Command::new(dir.join(out)).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&run.stdout), "2.5\n", "{out}");
    }
    assert!(std::fs::read(dir.join("omissao")).unwrap() == std::fs::read(dir.join("base")).unwrap());
    assert!(!ayize(&["build", "--native", "p.az", "--cpu=z80"]).status.success());
    assert!(!ayize(&["build", "--cpu=native"]).status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Uma chamada em cauda que o nativo não garante é um erro de compilação, com a linha: em silêncio, gastava
/// a pilha só no binário (AEP-0059).
#[test]
fn native_build_rejects_a_tail_call_it_cannot_guarantee() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let src = std::env::temp_dir().join(format!("ayize_aot_cauda_{}.az", std::process::id()));
    std::fs::write(&src, "fn f(n: int) -> int {\n    if n > 0 { return 0 }\n    return main()\n}\nfn main() -> int { return f(1) }\n").unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_ayize")).args(["build", "--native"]).arg(&src).arg("-o").arg(src.with_extension("bin")).output().unwrap();
    let _ = std::fs::remove_file(&src);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("line 3: the tail call in"), "{err}");
}

/// A pilha principal tem 8 MiB: um milhão de passos só acaba se não gastar nenhuma por passo.
#[test]
fn native_tail_calls_use_constant_stack() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let src = std::env::temp_dir().join(format!("ayize_aot_cauda_ok_{}.az", std::process::id()));
    std::fs::write(
        &src,
        "struct E { i: int, s: int }\n\
         fn estado(e: E) -> int { if e.i == 0 { return e.s }  return estado(E { i: e.i - 1, s: e.s + 1 }) }\n\
         fn soma(n: int, acc: int) -> int { if n == 0 { acc } else { soma(n - 1, acc + n) } }\n\
         fn par(n: int) -> bool { if n == 0 { return true }  return impar(n - 1, 0.5) }\n\
         fn impar(n: int, _x: float) -> bool { if n == 0 { return false }  return par(n - 1) }\n\
         fn cont(n: int, k: dyn) -> dyn { if n == 0 { return k(0) }  return cont(n - 1, fn(r) => k(r + 1)) }\n\
         fn conferida(n: int, k: dyn) -> dyn { if n == 0 { return k(0) }  return conferida(n - 1, fn(r: int) -> int => k(r + 1)) }\n\
         fn passada(n: int, g: dyn) -> dyn { if n == 0 { return \"fim\" }  return g(n - 1, g) }\n\
         fn main() { print(conferida(1000000, fn(r) => r))  print(soma(10000000, 0))  print(par(1000000))  print(cont(1000000, fn(r) => r))  print(estado(E { i: 1000000, s: 0 }))  print(passada(1000000, passada)) }\n",
    )
    .unwrap();
    let bin = src.with_extension("bin");
    let o = Command::new(env!("CARGO_BIN_EXE_ayize")).args(["build", "--native"]).arg(&src).arg("-o").arg(&bin).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = Command::new(&bin).output().unwrap();
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "1000000\n50000005000000\ntrue\n1000000\n1000000\nfim\n", "{:?}", o.status);
}

/// Builds reprodutíveis (AEP-0034 F2): o mesmo código dá o mesmo binário, byte a byte, com outro nome
/// de saída, noutra pasta, com outra pasta temporária e com a toolchain instalada noutro sítio.
#[cfg(feature = "jit")] // o crate do compilador só existe com a feature
#[test]
fn native_build_is_reproducible() {
    let base = std::env::temp_dir().join(format!("ayize-repro-{}", std::process::id()));
    let core = "fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(20) }\n";
    // mapas, enums, structs, closures e stdlib: o que passa por tabelas no compilador.
    let mixed = "import hash\nimport json\n\
        struct P { x: int  y: string }\nstruct Q { z: float  w: int }\n\
        enum E { A(int), B, C(string) }\nenum F { G, H(int) }\n\
        fn f(e: E) { match e { A(n) => print(n), B => print(0), C(s) => print(s) } }\n\
        fn main() {\n  let m = {\"a\": 1, \"b\": 2, \"c\": 3}\n  print(m)\n  print(json.to_string(m))\n  \
        print(hash.sha256_hex([97, 98]))\n  let g = fn(x) => x + 1\n  print(g(2))\n  \
        f(A(3))\n  f(C(\"abc\"))\n  f(B)\n  let p = P { x: 1, y: \"t\" }\n  print(p.y)\n}\n";
    for (tag, src) in [("core", core), ("mixed", mixed)] {
        // Só o runtime pequeno se copia: o outro tem centenas de MB em debug.
        let lib = ayize_compiler::native_link::runtime_staticlibs().remove(0).1.expect("a staticlib do runtime");
        let build = |dir: &str, out: &str| -> Vec<u8> {
            let d = base.join(tag).join(dir);
            let tmp = d.join("tmp");
            std::fs::create_dir_all(&tmp).unwrap();
            std::fs::write(d.join("p.az"), src).unwrap();
            let home = d.join("home");
            if tag == "core" {
                let libs = home.join("lib").join(ayize_target::host_triple());
                std::fs::create_dir_all(&libs).unwrap();
                std::fs::copy(&lib, libs.join("libayize_rt.a")).unwrap();
            }
            let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
                .current_dir(&d)
                .env("TMPDIR", &tmp)
                .env("AYIZE_HOME", &home)
                .args(["build", "--native", "p.az", "-o", out])
                .output()
                .unwrap();
            assert!(o.status.success(), "{tag}: {}", String::from_utf8_lossy(&o.stderr));
            assert!(Command::new(d.join(out)).output().unwrap().status.success(), "{tag}: o binário corre");
            std::fs::read(d.join(out)).unwrap()
        };
        assert!(build("um", "app") == build("outra-pasta", "outro-nome"), "{tag}: os binários diferem");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// AEP-0075: com tipos de outros módulos, o nativo dá o mesmo que o interpretador ou recusa; nunca
/// produz um executável que dê outro resultado.
#[test]
fn native_module_types_match_or_are_refused() {
    use module_programs::{interpret, output, project, Expect, PROGRAMS};
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar (compila com --features jit para correr)");
        return;
    }
    let dir = project("aot_modules");
    for &(name, _, expect) in PROGRAMS {
        let interpreted = interpret(&dir, name, expect);
        let bin = std::path::Path::new(env!("CARGO_BIN_EXE_ayize"));
        let exe = dir.join(format!("{name}.bin"));
        let (code, _, stderr) = output(&dir, bin, &["build", "--native", &format!("{name}.az"), "-o", &format!("{name}.bin")]);
        if expect == Expect::Compiles {
            assert!(code == Some(0) && exe.exists(), "{name}: the native build failed\n{stderr}");
            let (code, stdout, stderr) = output(&dir, &exe, &[]);
            assert_eq!((code, stdout), interpreted, "{name}: the native binary diverges from the interpreter\n{stderr}");
            continue;
        }
        assert!(code != Some(0) && !exe.exists(), "{name}: should not build to native");
        // Um erro que o `check` apanha sai com o seu código; os outros estão fora do que se compila.
        let refused = stderr.contains("outside the compiled subset");
        let checked = matches!(expect, Expect::Fails(error) if stderr.contains(error));
        assert!(refused || checked, "{name}: {stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
