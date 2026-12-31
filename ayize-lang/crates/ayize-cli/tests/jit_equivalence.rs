//! Teste diferencial do **backend compilado** (AEP-5 / AEP-0019 Fase 2): para um corpus
//! de programas, o resultado do **JIT** (`ayize run --jit`) tem de ser idêntico ao do
//! **interpretador** (`ayize run`) — o contrato `compilado ≡ interpretado`. É o
//! companheiro executável do AEP-5 e a **rede de segurança** da migração do backend para
//! baixar a partir da MIR tipada.
//!
//! Cobre casos adversariais: `&&`/`||` com CURTO-CIRCUITO + efeito lateral (divisão por
//! zero no lado direito, que nunca é avaliado) — que AMBOS os modos tratam igual; overflow
//! inteiro (caminho de fallback); divisão por zero; recursão profunda (fib); structs
//! aninhados + métodos + MUTAÇÃO DE CAMPO; tuplos (desempacotar/indexar); `match` com
//! catch-all; aritmética e comparação int/float mistas.
//!
//! Além da equivalência, verifica que cada programa IN-SUBSET é REALMENTE compilado pelo
//! JIT (a linha de diagnóstico `[compilado e executado via LLVM JIT]` aparece) — para que
//! a migração não introduza fallbacks silenciosos (regressão de cobertura).
//!
//! Só corre a sério quando compilado com a feature `jit` (que exige LLVM 18). Sem ela,
//! `--jit` cai no interpretador e o teste no-opa (passa), para não bloquear a CI base.

mod module_programs;

use std::process::Command;

/// Um caso do corpus: `(fonte, in_subset)`. `in_subset == true` significa que o programa
/// DEVE ser compilado pelo JIT (não cair no interpretador) — verificamos o diagnóstico.
struct Case {
    src: &'static str,
    in_subset: bool,
}
const fn c(src: &'static str) -> Case {
    Case { src, in_subset: true }
}
/// Caso fora do subset: o JIT cai no interpretador; ambos têm de dar a MESMA saída.
const fn fb(src: &'static str) -> Case {
    Case { src, in_subset: false }
}

const CORPUS: &[Case] = &[
    // ── números de tamanho fixo num `let`: só no interpretador, até à F5 do AEP-0043 ──
    fb("fn main() { let b: u8 = 200\n let c: u8 = 100\n print(b + c) }\n"),
    fb("fn main() { let a: f32 = 0.1\n let b: f32 = 0.2\n print(a + b) }\n"),
    fb("fn main() { let xs: list<u8> = [200, 100]\n print(xs[0] + xs[1]) }\n"),
    // ── AEP-0057: soma de listas e cópias alteradas de `[int]` baixam; o resto interpreta-se ──
    c("fn main() { let xs = [1, 2]  let ys = xs + [3]  print(xs)  print(ys)  print(xs + xs) }\n"),
    c("fn main() { let xs = [1, 2, 3]  print(xs.with(0, 9))  print(xs.with(-1, 9))  print(xs.without(1))  print(xs) }\n"),
    c("fn main() { let xs = [1.5, 2.5]  print(xs.with(0, 9.5))  print(xs.without(-1))  print(xs) }\n"),
    fb("struct P { x: int, y: int }\nfn main() { let p = P { x: 1, y: 2 }  print(P { ..p, x: 9 }, p) }\n"),
    fb("fn main() { let xs = [1, 2, 3]  print(xs[1..], xs[..=1], \"olá\"[1..]) }\n"),
    fb("fn main() { let xs = [\"a\", \"b\"]  print({k: k + k for k in xs}, xs.with(0, \"c\")) }\n"),
    fb("fn main() { let m = {\"a\": 1}  print(m.with(\"b\", 2), m.without(\"a\"), m.with_all({\"c\": 3}), m) }\n"),
    fb("fn main() { let s = set{1, 2}  print(s.with(3), s.without(1), s) }\n"),
    // ── get com omissão: pode ter outro tipo que o elemento, por isso interpreta-se ──
    fb("fn main() { let xs = [1, 2]  print(xs.get(9, \"nada\"))  print(xs.get(0, \"nada\")) }\n"),
    fb("fn main() { let m = { \"a\": 1 }  print(m.get(\"b\", 0))  print(m.get(\"a\", 0)) }\n"),
    // ── any/all de lista: com a função (que nunca pode ser ignorada) e sem ela ──
    c("fn main() { let xs = [1, 2, 3]  print(xs.any(fn(x) => x > 2))  print(xs.all(fn(x) => x > 2))  print(xs.any(fn(x) => x > 9))  print([true, false].any())  print([true, false].all()) }\n"),
    // ── argumentos nomeados: reordenados pelos parâmetros, como no interpretador ──
    c("fn transfere(de: string, para: string, valor: int) { print(\"${de} -> ${para}: ${valor}\") }\nfn main() { transfere(valor: 5, de: \"Rui\", para: \"Ana\")  transfere(\"Ana\", valor: 30, para: \"Rui\") }\n"),
    c("fn sub(a: int, b: int) -> int { return a - b }\nfn main() -> int { let x = 10  return sub(b: x * 2, a: 1) }\n"),
    c("struct P { x: int }\nimpl P { fn mov(self, dx: int, dy: int) -> int { return self.x * 100 + dx * 10 + dy } }\nfn main() -> int { let p = P { x: 1 }  return p.mov(dy: 3, dx: 2) }\n"),
    // dois argumentos com efeitos em ordem trocada: a ordem de avaliação da fonte manda → fallback.
    fb("fn um() -> int { print(\"um\")  return 1 }\nfn dois() -> int { print(\"dois\")  return 2 }\nfn sub(a: int, b: int) -> int { return a - b }\nfn main() -> int { return sub(b: dois(), a: um()) }\n"),
    // nome inexistente: o interpretador dá E0581 → fallback, mesma saída.
    fb("fn f(a: int) -> int { return a }\nfn main() -> int { return f(b: 1) }\n"),
    // ── AEP-0039 F4: retornos sem anotação que a side-table do typeck prova (I64/F64/Str) ──
    c("fn fact(n: int) -> int { if n <= 1 { return 1 } return n * fact(n-1) }\nfn metade(x: int) -> float { return float(x) / 2.0 }\nfn main() -> float { return float(fact(10)) + metade(5) }\n"),
    // um `main` com `?`: acaba em nil, devolve um Result ou um valor dinâmico.
    c("fn f(n: int) -> Result<int, string> { if n > 2 { return Err(\"grande\") } return Ok(n) }\nfn main() { let a = f(1)?  print(a) }\n"),
    c("fn f(n: int) -> Result<int, dyn> { return Ok(n) }\nfn main() -> Result<dyn, dyn> { let a = f(1)?  return Ok(a) }\n"),
    c("fn main() { print(len(\"olá\"))  print(len([1, 2]))  print(len([\"a\"]))  print(len(b\"abc\")) }\n"),
    c("fn eh(x: ?list<dyn>) -> ?list<dyn> { return x }\nfn main() { print(eh(nil))  print(eh([])) }\n"),
    // um enum, uma função e um opcional só compilam com o tipo provado; um `dyn` confere-se no interpretador.
    fb("enum E { A(int), B }\nfn f(e: E) -> int { return match e { A(n) => n, B => 0 } }\nfn main() { let d: dyn = A(1)  print(f(d)) }\n"),
    fb("enum E { A(int), B }\nfn f(e: E) -> int { return 1 }\nfn main() { let d: dyn = 3  print(f(d)) }\n"),
    fb("enum E { A(int), B }\nfn f(d: dyn) -> E { return d }\nfn main() { print(f(3)) }\n"),
    // um `int` guardado num `dyn` sai `int` de uma função `-> float`: 3, e não 3.0.
    c("fn f(d: dyn) -> float { return d }\nfn main() { print(f(3))  print(f(2.5)) }\n"),
    c("fn f(d: dyn) -> string { return d }\nfn main() { print(f(\"a\")) }\n"),
    fb("fn f(x: ?int) -> ?int { return x }\nfn main() { let d: dyn = \"a\"  print(f(d)) }\n"),
    c("fn f(x: ?int) -> ?int { return x }\nfn main() { print(f(nil))  print(f(3)) }\n"),
    c("fn eco(s: string) -> string { return s + \"!\" }\nfn main() { print(eco(\"ola\")) }\n"),
    // ── núcleo: aritmética, recursão, controlo de fluxo ──
    c("fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(20) }\n"),
    c("fn fact(n: int) -> int { if n <= 1 { return 1 } return n * fact(n-1) }\nfn main() -> int { return fact(10) }\n"),
    // recursão profunda (fib(28) — milhares de chamadas).
    c("fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(28) }\n"),
    c("fn main() -> int { let mut s = 0  for i in 0..1000 { s = s + i }  return s }\n"),
    c("fn main() -> int { let mut n = 1  let mut i = 0  while i < 10 { n = n * 2  i = i + 1 }  return n }\n"),
    c("fn main() -> int { return 2 ** 10 + 17 % 5 }\n"),
    // ── int/float misto: aritmética e comparação ──
    c("fn area(r: float) -> float { return 3.14159 * r * r }\nfn main() -> float { return area(3.0) }\n"),
    c("fn main() -> float { return 17.0 / 5.0 + 1.0 }\n"),
    c("fn main() -> float { return 3.0 * 2.5 - 1.0 }\n"),
    c("fn main() -> int { let r = 2.0  if r < 1.5 { return 1 } return 0 }\n"),
    // ── match (como statement, no subset) com catch-all e BINDING (`k`) ──
    c("fn f(n: int) -> int {\n  let mut r = 0\n  match n {\n    1 => { r = 11 },\n    2 => { r = 22 },\n    k => { r = k * 100 },\n  }\n  return r\n}\nfn main() -> int { return f(1) + f(2) + f(9) }\n"),
    // ── if-expr / match-expr (em posição de VALOR): nunca estiveram no subset do JIT
    //    (nem o antigo nem o novo os baixam) → fallback ao interpretador; mesma saída. ──
    fb("fn main() -> int { return if 3 > 2 && 1 < 0 { 10 } else { 20 } }\n"),
    fb("fn main() -> int { let x = 7  return match x { 0 => 100, 7 => 777, _ => -1 } }\n"),
    // ── structs: método (leitura) ──
    c("struct P { x: int  y: int\n}\n\nimpl P {\n  fn soma(self) -> int { return self.x + self.y } }\nfn main() -> int { let p = P { x: 3, y: 4 }  return p.soma() }\n"),
    // ── struct: MUTAÇÃO DE CAMPO (cobertura preservada pela MIR `StructSet`) ──
    c("struct P { x: int  y: int }\nfn main() -> int { let mut p = P { x: 1, y: 2 }  p.x = p.x + 10  return p.x + p.y }\n"),
    // ── struct: método que MUTA self (semântica de referência) ──
    c("struct Conta { saldo: int\n}\n\nimpl Conta {\n  fn deposita(self, x: int) -> int { self.saldo = self.saldo + x  return self.saldo } }\nfn main() -> int { let c = Conta { saldo: 100 }  c.deposita(50)  return c.deposita(25) }\n"),
    // ── struct passado a função de topo ──
    c("struct V { a: int  b: int }\nfn soma(v: V) -> int { return v.a + v.b }\nfn main() -> int { let v = V { a: 3, b: 4 }  return soma(v) }\n"),
    // ── tuplos: construir, desempacotar, indexar, misto ──
    c("fn main() -> int { let t = (3, 4)  let (a, b) = t  return a + b }\n"),
    c("fn main() -> int { let t = (10, 20, 30)  return t[0] + t[1] + t[2] }\n"),
    c("fn main() -> float { let t = (2, 1.5)  let (a, b) = t  return float(a) + b }\n"),
    c("fn dist2(a: int, b: int) -> int { let t = (a, b)  let (x, y) = t  return x * x + y * y }\nfn main() -> int { return dist2(3, 4) }\n"),
    // ── `&&`/`||` com CURTO-CIRCUITO + efeito lateral: o lado direito NUNCA é avaliado
    //    quando o esquerdo decide, por isso `(10 / x)` (x=0) e `(10 / 0)` JAMAIS executam.
    //    Não há E0501 — o programa devolve o valor seguro (7 / 1). Como o `right` é
    //    inalcançável em runtime, o JIT compila o diamante de CFG (não cai no interp) e dá
    //    EXATAMENTE o mesmo resultado que o interpretador. Prova da semântica nova. ──
    c("fn main() -> int {\n  let x = 0\n  if x != 0 && (10 / x) > 1 { return 1 }\n  return 7\n}\n"),
    c("fn main() -> int {\n  let x = 5\n  if x == 5 || (10 / 0) > 1 { return 1 }\n  return 7\n}\n"),
    // ── overflow inteiro: o JIT verifica e cai no interpretador → ambos erram (E0521) ──
    fb("fn main() -> int { return 9223372036854775807 + 1 }\n"),
    fb("fn main() -> int { let mut x = 1  let mut i = 0  while i < 64 { x = x * 2  i = i + 1 }  return x }\n"),
    // ── divisão por zero: ambos erram (E0501) ──
    fb("fn main() -> int { let z = 0  return 10 / z }\n"),
    fb("fn main() -> int { let z = 0  return 10 % z }\n"),
    // ── strings + print (AEP-0019 Fase 4): compilam pelo JIT (não caem no interp) ──
    c("fn main() { print(\"hello\") }\n"),
    c("fn main() { let s = \"a\" + \"b\"  print(s) }\n"),
    c("fn main() { print(42) }\n"),
    c("fn main() { print(3.5) }\n"),
    // float que o `%g` mangaria (forma curta de round-trip — fix do print de float).
    c("fn main() { print(0.1 + 0.2) }\n"),
    c("fn main() { print(true) }\n"),
    // string num parâmetro/retorno + igualdade.
    c("fn echo(s: string) -> string { return s }\nfn main() { print(echo(\"x\" + \"y\")) }\n"),
    c("fn main() {\n  if \"abc\" == \"abc\" { print(\"eq\") }\n  if \"a\" != \"b\" { print(\"ne\") }\n}\n"),
    // ordem entre strings (AEP-0061 §3), com tipos conhecidos, num laço, e com valores dinâmicos.
    c("fn main() { print(\"a\" < \"b\")  print(\"b\" <= \"a\")  print(\"Z\" > \"a\")  print(\"z\" >= \"é\")  print(\"\" < \"a\") }\n"),
    c("fn menor(a: string, b: string) -> bool { return a < b }\nfn main() {\n  let mut n = 0\n  let mut i = 0\n  while i < 50 { if menor(\"k\" + \"${i}\", \"k3\") { n = n + 1 }  i = i + 1 }\n  print(n)\n}\n"),
    c("fn main() { let xs: list<dyn> = [\"b\", 1, \"a\"]  print(xs[0] < xs[2])  print(xs[0] >= xs[2]) }\n"),
    fb("fn main() { let xs: list<dyn> = [\"b\", 1]  print(xs[0] < xs[1]) }\n"),
    // ── string interpolação (AEP-0019 Fase 4): compila pelo JIT (fold StrConcat + ToStr) ──
    c("fn main() { let n = 3  print(\"n = ${n}, sq = ${n * n}\") }\n"),
    // float interpolado == forma curta de round-trip do interpretador (não `%g`).
    c("fn main() { let x = 0.1 + 0.2  print(\"x = ${x}\") }\n"),
    c("fn main() { let x = 2.0  print(\"${x}\") }\n"),
    c("fn main() { let b = 3 > 2  print(\"b = ${b}\") }\n"),
    c("fn main() { let s = \"foo\"  print(\"s = ${s}!\") }\n"),
    c("fn main() { let a = 1  let b = 2  print(\"${a} and ${b}\") }\n"),
    // interpolação num laço (string construída a cada iteração) — sem crash, memória limitada.
    c("fn main() {\n  let mut i = 0\n  while i < 5 { print(\"i = ${i}, double = ${i * 2}\")  i = i + 1 }\n}\n"),
    // ── listas escalares (AEP-0019 Fase 4): compilam pelo JIT (não caem no interp) ──
    c("fn main() {\n  let xs = [10, 20, 30, 40]\n  let mut s = 0\n  for x in xs { s = s + x }\n  print(s)\n}\n"),
    c("fn main() { let xs = [5, 6, 7]  print(xs[1])  print(xs.len()) }\n"),
    c("fn main() { let xs = [5, 6, 7]  print(xs[-1]) }\n"),
    c("fn main() { let ys = [1.5, 2.5]  print(ys[0] + ys[1]) }\n"),
    c("fn soma(xs: [int]) -> int { let mut s = 0  for x in xs { s = s + x }  return s }\nfn faz() -> [int] { return [1, 2, 3, 4] }\nfn main() { print(soma(faz())) }\n"),
    c("fn main() { let mut s = 0  for x in [2, 4, 6] { s = s + x }  print(s) }\n"),
    // índice fora de limites SEM efeito lateral antes do erro: o JIT corre o código
    // compilado (índice "seguro"), o flag de erro dispara e `run_main` cai no interpretador
    // → ambos erram (E0502), com a MESMA saída (nenhuma). NOTA: se houvesse um `print` ANTES
    // do índice mau, o caminho compilado já o teria emitido antes de cair no interpretador
    // (mesma limitação que a div-por-zero com efeito lateral antes) — por isso o caso usa um
    // `return`, sem efeito lateral prévio. Ver a nota de gap no AEP-0019.
    fb("fn main() -> int { let xs = [1, 2]  return xs[5] }\n"),
    // ── mutação de listas escalares (AEP-0019 Fase 4): compilam pelo JIT ──
    c("fn main() { let mut xs = [1, 2]  xs.push(3)  xs.push(4)  print(xs.len())  print(xs[3]) }\n"),
    c("fn main() { let mut xs = [10, 20, 30]  xs[1] = 99  print(xs[1]) }\n"),
    // ── Atribuição composta `+=` (etapa 3): o lowering reproduz `alvo = alvo op valor`,
    //    logo o JIT compila `+=` sobre nome/índice/campo tal como antes (cobertura mantida). ──
    c("fn main() { let mut s = 0  s += 5  s += 7  print(s) }\n"),
    c("fn main() { let mut xs = [1, 2, 3]  xs[1] += 10  print(xs[1]) }\n"),
    c("fn main() { let mut xs = [10, 20, 30]  xs[2] -= 5  print(xs[2]) }\n"),
    c("struct P { x: int  y: int }\nfn main() { let mut p = P { x: 1, y: 2 }  p.x += 10  print(p.x + p.y) }\n"),
    // aliasing (Rc<RefCell>): `ys = xs` partilha o handle; push/atribuição vistos por ambos.
    c("fn main() { let xs = [1, 2]  let ys = xs  ys.push(3)  print(xs.len()) }\n"),
    c("fn main() { let xs = [1, 2, 3]  let ys = xs  ys[0] = 42  print(xs[0]) }\n"),
    c("fn main() { let mut xs = [0]  let mut i = 1  while i < 1000 { xs.push(i)  i = i + 1 }  let mut s = 0  for x in xs { s = s + x }  print(s) }\n"),
    c("fn main() { let mut ys = [1.5]  ys.push(2.5)  print(ys[0] + ys[1]) }\n"),
    // atribuição indexada OOB: flag dispara, cai no interp → ambos erram (E0502), sem efeito prévio.
    fb("fn main() -> int { let mut xs = [1, 2]  xs[99] = 1  return 0 }\n"),
    // lista de strings / heterogénea / push de string → fora do subset: JIT cai no interp.
    fb("fn main() { let xs = [\"a\", \"b\"]  print(xs[0]) }\n"),
    fb("fn main() { let xs: list<dyn> = [1, 2.0]  print(xs.len()) }\n"),
    fb("fn main() { let mut xs = [\"a\"]  xs.push(\"b\")  print(xs.len()) }\n"),
    // interpolação de um NÃO-escalar (lista) → AINDA fora do subset: JIT cai no interp.
    fb("fn main() { let xs = [1, 2, 3]  print(\"xs = ${xs}\") }\n"),
    // ── fora do subset: tuplo com string → JIT cai no interpretador; mesma saída ──
    fb("fn main() -> int { let t = (1, \"x\")  let (a, b) = t  return a }\n"),
    // ── Result + `?` (AEP-0019 Fase 4): compilam pelo JIT (não caem no interp) ──────────
    // o guarda clássico: `Ok(5)` / `Err(div by zero)` (Display idêntico ao interpretador).
    c("fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn main() { let r = checked_div(10, 2)  print(r) }\n"),
    c("fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn main() { let r = checked_div(10, 0)  print(r) }\n"),
    // `?` propaga o Err para uma fn que devolve Result, que o passa a `main` (que imprime).
    c("fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn run() -> Result<int, string> {\n  let x = checked_div(10, 0)?\n  return Ok(x + 1)\n}\nfn main() { print(run()) }\n"),
    // `?` em Ok desempacota e continua.
    c("fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn run() -> Result<int, string> {\n  let x = checked_div(20, 4)?\n  return Ok(x + 100)\n}\nfn main() { print(run()) }\n"),
    // is_ok / is_err (forma livre e fluente).
    c("fn main() { let r = Ok(1)  print(is_ok(r))  print(is_err(r)) }\n"),
    c("fn main() { let r = Err(\"x\")  print(r.is_ok())  print(r.is_err()) }\n"),
    // unwrap_or (forma livre e fluente) — Ok → interior; Err → default.
    c("fn main() { let r = Ok(42)  print(unwrap_or(r, 0)) }\n"),
    c("fn main() { let r = Err(\"boom\")  print(r.unwrap_or(7)) }\n"),
    // match Ok(x)/Err(e) sobre um Result.
    c("fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn main() {\n  let r = checked_div(9, 3)\n  match r {\n    Ok(v) => { print(v) },\n    Err(e) => { print(e) },\n  }\n}\n"),
    c("fn checked_div(a: int, b: int) -> Result<int, string> {\n  if b == 0 { return Err(\"div by zero\") }\n  return Ok(a / b)\n}\nfn main() {\n  let r = checked_div(9, 0)\n  match r {\n    Ok(v) => { print(v) },\n    Err(e) => { print(e) },\n  }\n}\n"),
    // Result a viver numa lista heterogénea (valor de primeira classe).
    c("fn main() { let xs = [Ok(1), Err(\"e\")]  print(xs[0])  print(xs[1]) }\n"),
    // ── Result/`?` cujo `main` devolve o payload (Dynamic) → fallback; mesma saída ──
    fb("fn safe(n: int) -> Result<int, string> { if n < 0 { return Err(\"neg\") } return Ok(n) }\nfn main() -> int { let r = safe(7)?  return r }\n"),
    // ── Mapas (AEP-0019 Fase 4): literal, índice, len, for-iteração (chaves), index-assign ──
    c("fn main() { let m = {\"a\": 1, \"b\": 2}  print(m[\"a\"])  print(m.len())  for k in m { print(k) } }\n"),
    // index-assign + update-in-place (re-atribuir uma chave existente mantém a ordem).
    c("fn main() { let m = {\"a\": 1, \"b\": 2}  m[\"a\"] = 99  m[\"c\"] = 3  for k in m { print(k) }  print(m[\"a\"]) }\n"),
    // chave nova por index-assign.
    c("fn main() { let m = {\"x\": 1}  m[\"y\"] = 2  print(m.len())  print(m[\"y\"]) }\n"),
    // chave repetida no literal: a última prevalece, mantém a 1ª posição.
    c("fn main() { let m = {\"a\": 1, \"b\": 2, \"a\": 9}  print(m.len())  print(m[\"a\"])  for k in m { print(k) } }\n"),
    // métodos de mapa: contains/has/get/remove/keys/values/is_empty.
    c("fn main() { let m = {\"a\": 1, \"b\": 2}  print(m.contains(\"a\"))  print(m.contains(\"z\"))  print(m.get(\"b\"))  print(m.get(\"z\")) }\n"),
    c("fn main() { let m = {\"a\": 1, \"b\": 2}  print(m.remove(\"a\"))  print(m.len())  print(m.is_empty()) }\n"),
    c("fn main() { let m = {\"a\": 1, \"b\": 2}  for k in m.keys() { print(k) }  for v in m.values() { print(v) } }\n"),
    // valores mistos (int/string) num mapa.
    c("fn main() { let m: map<string, dyn> = {\"n\": 1, \"s\": \"hi\"}  print(m[\"n\"])  print(m[\"s\"]) }\n"),
    // mapa vazio.
    c("fn main() { let m = {\"a\": 1}  m.remove(\"a\")  print(m.len())  print(m.is_empty()) }\n"),
    // chave em falta → erro (E0553), igual ao interpretador (ambos sem saída antes do erro).
    fb("fn main() { let m = {\"a\": 1}  print(m[\"nope\"]) }\n"),
    // ── Conjuntos (AEP-0019 Fase 4): literal, dedup, len, contains, for-iteração ──
    c("fn main() { let s = set{3, 1, 3, 2}  print(s.len())  print(s.contains(1))  for x in s { print(x) } }\n"),
    c("fn main() { let s = set{1, 2, 3}  print(s.contains(2))  print(s.contains(9))  print(s.is_empty()) }\n"),
    // add/remove (mutação).
    c("fn main() { let s = set{1, 2}  print(s.add(3))  print(s.add(2))  print(s.len())  print(s.remove(1))  print(s.len()) }\n"),
    // union/inter/diff (novos conjuntos), iterados por ordem.
    c("fn main() { let a = set{1, 2, 3}  let b = set{2, 3, 4}  for x in a.union(b) { print(x) } }\n"),
    c("fn main() { let a = set{1, 2, 3}  let b = set{2, 3, 4}  for x in a.inter(b) { print(x) } }\n"),
    c("fn main() { let a = set{1, 2, 3}  let b = set{2, 3, 4}  for x in a.diff(b) { print(x) } }\n"),
    // to_list.
    c("fn main() { let s = set{10, 20, 30}  for x in s.to_list() { print(x) } }\n"),
    // conjunto de strings.
    c("fn main() { let s = set{\"a\", \"b\", \"a\"}  print(s.len())  for x in s { print(x) } }\n"),
    // ── print(map)/print(set) directo: compila (DynPrint → ay_display do runtime, idêntico) ──
    c("fn main() { let m = {\"a\": 1, \"b\": 2}  print(m) }\n"),
    c("fn main() { let s = set{1, 2, 3}  print(s) }\n"),
    // lista escalar dentro de um valor de mapa: o valor `List(int)` não é boxável nesta fatia
    // (só `List(Dynamic)`), por isso o literal cai no interpretador; mesma saída.
    fb("fn main() { let m = {\"xs\": [1, 2, 3]}  print(m.len()) }\n"),
    // lista HETEROGÉNEA (List(Dynamic)) como valor de mapa: boxável → compila.
    c("fn main() { let m: map<string, list<dyn>> = {\"xs\": [1, \"a\", 2]}  print(m.len()) }\n"),
    // ── fallback: chave não-string (E0548) → ambos caem no interpretador ──
    fb("fn main() { let m = {1: 2}  print(m.len()) }\n"),
    // ── Enums (tipos-soma) + match (AEP-0019 Fase 4) ──
    // o exemplo canónico `area`: match-expr exaustivo (sem `_`) sobre um enum, payload binding.
    c("enum Shape { Circle(float), Rect(float, float), Empty }\nfn area(s: Shape) -> float { return match s { Circle(r) => 3.14159 * r * r, Rect(w, h) => w * h, Empty => 0.0 } }\nfn main() { print(area(Circle(2.0)))  print(area(Rect(3.0, 4.0)))  print(area(Empty)) }\n"),
    // match como STATEMENT com catch-all `_`, ligação de payload multi-campo.
    c("enum Shape { Circle(float), Rect(float, float), Empty }\nfn main() {\n  let s = Rect(3.0, 4.0)\n  match s {\n    Rect(w, h) => { print(w * h) },\n    _ => { print(0.0) },\n  }\n}\n"),
    // print de um valor de enum (rendering: `Circle(2.0)`, `Empty`, multi-campo).
    c("enum Shape { Circle(float), Rect(float, float), Empty }\nfn main() { print(Circle(2.0))  print(Rect(3.0, 4.0))  print(Empty) }\n"),
    // valores de enum guardados numa lista (heterogénea) e impressos por iteração (cada elemento
    // é um `AyValue` Enum → `DynPrint`). `print(lista-inteira)` não está no subset nativo (pré-
    // existente, não-enum) por isso iteramos.
    c("enum Color { Red, Green, Blue }\nfn main() { let xs = [Red, Green, Blue]  for x in xs { print(x) } }\n"),
    // um valor de enum devolvido de uma função e re-matchado.
    c("enum Opt { Some(int), None }\nfn wrap(n: int) -> Opt { return Some(n) }\nfn main() {\n  let o = wrap(7)\n  match o {\n    Some(v) => { print(v) },\n    None => { print(-1) },\n  }\n}\n"),
    // igualdade de enums (`==`): mesma variante+payload, e variantes diferentes.
    c("enum Color { Red, Green, Blue }\nfn main() { print(Red == Red)  print(Red == Blue) }\n"),
    c("enum Opt { Some(int), None }\nfn main() { print(Some(1) == Some(1))  print(Some(1) == Some(2))  print(Some(1) == None) }\n"),
    // variante nulária e variante com payload de string.
    c("enum Msg { Text(string), Quit }\nfn main() { print(Text(\"hi\"))  print(Quit) }\n"),
    // ── fallback: match NÃO-exaustivo sem `_` (nem todas as variantes) → ambos no interpretador;
    //    o interpretador dá E0547 conforme o valor (aqui o valor casa, mas o subset exige
    //    exaustividade/catch-all no native → fallback; mesma saída). ──
    fb("enum Shape { Circle(float), Rect(float, float), Empty }\nfn f(s: dyn) -> int { return match s { Circle(r) => 1, Rect(w, h) => 2 } }\nfn main() { print(f(Circle(1.0))) }\n"),
    // ── Closures + chamadas de ordem superior (AEP-0019 Fase 4) ──
    // captura de um escalar `let` (nunca reatribuído → snapshot ≡ live).
    c("fn main() { let n = 10  let add = fn(x) => x + n  print(add(5)) }\n"),
    // chamada de ordem superior: closure passada como argumento e chamada lá dentro.
    c("fn apply(f: fn(dyn) -> dyn, v: int) -> dyn { return f(v) }\nfn main() { let g = fn(x) => x * 2  print(apply(g, 21)) }\n"),
    // closure DEVOLVIDA de uma função (factory/adder) — captura o parâmetro `n`.
    c("fn adder(n: int) -> fn(dyn) -> dyn { return fn(x) => x + n }\nfn main() { let a5 = adder(5)  print(a5(100)) }\n"),
    // chamada DIRECTA de uma lambda: `(fn(x) => x + 1)(41)`.
    c("fn main() { print((fn(x) => x + 1)(41)) }\n"),
    // captura de uma STRING + concatenação na closure (payload de heap capturado).
    c("fn main() { let greeting = \"Hello, \"  let greet = fn(name) => greeting + name  print(greet(\"World\")) }\n"),
    // factory de closures que capturam uma string, num laço — exercita o release recursivo do env.
    c("fn mkgreeter(prefix: string) -> fn(dyn) -> dyn { return fn(name) => prefix + name }\nfn main() {\n  let mut i = 0\n  while i < 1000 {\n    let g = mkgreeter(\"Hi \")\n    print(g(\"Bob\"))\n    i = i + 1\n  }\n}\n"),
    // closures guardadas numa lista e chamadas por índice (higher-order via lista).
    c("fn main() { let fns = [fn(x: int) => x + 1, fn(x: int) => x * 2]  print(fns[0](10))  print(fns[1](10)) }\n"),
    // display de uma closure: `print(f)` → `<fn>` (igual a `value::display`).
    c("fn main() { let f = fn(x: int) => x + 1  print(f) }\n"),
    // ── closure que CAPTURA UM STRUCT e acede aos seus campos (AEP-0019 Fase 4) ──
    // o caso-lacuna: `u` capturado é Dynamic, `u.age` → DynField; o struct de caminho rápido é
    // boxado (StructBoxDyn) para fluir como Dynamic. Compila para native (≡ interpretador = 35).
    c("struct U { age: int }\nfn main() { let u = U { age: 30 }  let add = fn(x) => x + u.age  print(add(5)) }\n"),
    // campo STRING de um struct de heap capturado (`u.name`), concatenado na closure.
    c("struct U { name: string\n  age: int }\nfn main() { let u = U { name: \"Ana\", age: 30 }  let g = fn() => \"Hi \" + u.name  print(g()) }\n"),
    // mutação de campo de um struct de HEAP capturado (refcontado → semântica de referência ≡ interp).
    c("struct C { name: string\n  n: int }\nfn main() { let c = C { name: \"x\", n: 1 }  let bump = fn() { c.n = c.n + 10  return c.n }  print(bump())  print(bump())  print(c.n) }\n"),
    // ── fallback: struct de CAMINHO RÁPIDO capturado e MUTADO por campo (cópia ≠ referência) →
    //    cai no interpretador (mesma saída) em vez de divergir. ──
    fb("struct C { n: int }\nfn main() { let c = C { n: 1 }  let bump = fn() { c.n = c.n + 10  return c.n }  print(bump())  print(bump())  print(c.n) }\n"),
    // ── fallback (captura VIVA ≠ snapshot): uma captura reatribuída APÓS a criação. O backend
    //    nativo captura por valor; como o interpretador partilha o binding vivo, isto cai no
    //    interpretador (mesma saída) em vez de dar um resultado errado. ──
    fb("fn main() { let mut n = 10  let f = fn() => n  n = 20  print(f()) }\n"),
    // ── fallback: contador com estado (a closure MUTA a variável capturada). ──
    fb("fn make() -> fn() -> dyn { let mut c = 0  let inc = fn() { c = c + 1  return c }  return inc }\nfn main() { let f = make()  print(f())  print(f())  print(f()) }\n"),

    // ── AEP-0022 Fase 1: chamadas à stdlib VALOR-PURA pela ponte de marshalling (compilam) ──
    // math: escalares → Float (4.0 / 1024.0).
    c("import math\nfn main() { print(math.sqrt(16.0))  print(math.pow(2.0, 10.0)) }\n"),
    // json: to_string de um map → string (round-trip de valor pela stdlib, in-subset).
    c("import json\nfn main() { print(json.to_string({\"a\": 1})) }\n"),
    // json: parse → Ok(map); o `match` que liga o payload do Result cai no interpretador (forma
    // fora do subset), mas o VALOR round-trippa pela stdlib e ambos imprimem `1`.
    fb("import json\nfn main() {\n  match json.parse(\"{\\\"a\\\": 1}\") {\n    Ok(o) => print(o[\"a\"]),\n    Err(_e) => print(\"err\"),\n  }\n}\n"),
    // stats: agregado sobre uma lista escalar de floats (→ 2.0).
    c("import stats\nfn main() { print(stats.mean([1.0, 2.0, 3.0])) }\n"),
    // encoding: base64 de uma byte-list (→ "aGk=").
    c("import encoding\nfn main() { print(encoding.base64_encode([104, 105])) }\n"),
    // hash: sha256 hex de uma byte-list ("abc") → hash conhecido.
    c("import hash\nfn main() { print(hash.sha256_hex([97, 98, 99])) }\n"),
    // text: levenshtein (str, str) → int.
    c("import text\nfn main() { print(text.levenshtein(\"kitten\", \"sitting\")) }\n"),
    // ── AEP-0022 Fase 2: handles OPACOS (Object) cruzam a fronteira → ML/dados/regex/random compilam ──
    // data: um Frame é uma tabela no topo e uma linha dentro de uma lista, também no nativo.
    c("import data\nfn main() { let df = data.from_cols({\"k\": [\"a\", \"b\"], \"v\": [1, 20]})  print(df)  print([df, df])  print(df[\"v\"]) }\n"),
    // data: `df["v"]` e os operadores entre colunas (AEP-0072) compilam, no Frame e no Lazy.
    c("import data\nfn main() { let df = data.from_cols({\"k\": [\"a\", \"b\", \"a\"], \"v\": [1, 20, 3]})  let v = df[\"v\"]  print((v * 2).to_list())  print((30 - v).to_list())  print((-v).to_list())  print(df.filter((v > 5) | (df[\"k\"] == \"a\")))  print(df.filter(!(v > 5)).nrows())  print(df[\"k\"].upper().contains(\"A\").to_list())  print(data.column([1, 2]) == 2)  let lz = df.lazy()  print(lz.with_column(\"w\", lz[\"v\"] + 1).filter(lz[\"w\"] >= 2).collect()) }\n"),
    // data: texto e janelas móveis.
    c("import data\nfn main() { let df = data.from_cols({\"s\": [\" ana\", \"BIA\", \"rui\"], \"v\": [1, 2, 4]})  let s = df[\"s\"].trim().capitalize()  print(s.slice(0, 2).pad_end(4, \".\"))  print(df.filter(s.starts_with(\"B\") | s.ends_with(\"i\")))  let w = df[\"v\"].rolling(2)  print(w.mean())  print(w.max() - w.min())  let lz = df.lazy()  print(lz.with_column(\"m\", lz[\"v\"].rolling(2).sum()).collect()) }"),
    // data: colunas `datetime`.
    c("import data\nfn main() { let t = data.from_cols({\"dia\": [\"2024-01-05\", \"2024-01-20\", \"2024-02-03\"], \"v\": [1, 2, 20]})  let df = t.with_column(\"dia\", t[\"dia\"].cast(\"datetime\"))  print(df)  let d = df[\"dia\"]  print(d.month().to_list())  let m = df.with_column(\"mes\", d.trunc(\"month\"))  print(m.group_by(\"mes\", {\"v\": \"sum\"}))  print(m[\"mes\"].format(\"%Y-%m\").to_list())  print(d.max())  print(df.filter(d == d.max()))  let lz = m.lazy()  print(lz.filter(lz[\"mes\"].year() > 2000).collect()) }\n"),
    // data: mudar a forma de uma tabela.
    c("import data\nfn main() { let a = data.from_cols({\"k\": [\"a\", \"b\"], \"v\": [1, 20]})  let b = data.from_cols({\"v\": [0.5, 2.0], \"k\": [\"a\", \"c\"]})  let t = data.concat([a, b])  print(t)  print(t.drop_duplicates([\"k\"]).drop([\"v\"]))  print(t.drop_duplicates().nrows())  let m = t.with_column(\"w\", t[\"v\"] * 2).melt([\"k\"], \"n\", \"x\")  print(m)  print(t.lazy().melt([\"k\"], \"n\", \"x\").drop([\"n\"]).drop_duplicates([\"k\"]).collect()) }\n"),
    // data: conhecer uma tabela.
    c("import data\nfn main() { let df = data.from_cols({\"k\": [\"a\", \"b\", \"a\"], \"v\": [1, 20, 3], \"w\": [1.5, 2.0, 0.5]})  print(df.describe())  print(df.corr())  let vc = df[\"k\"].value_counts()  print(vc.filter(vc[\"count\"] > 1)[\"value\"].to_list())  print(df[\"k\"].unique().upper().to_list())  print(df.sample(2, 7)) }\n"),
    // complex: construtor → Object (Complex); `.abs()` devolve Float (→ 5.0). COMPILA agora.
    c("import complex\nfn main() { let z = complex.new(3.0, 4.0)  print(z.abs()) }\n"),
    // complex: ENCADEAMENTO de métodos que devolvem Objects (`conj`/`scale` → Complex) + leitura.
    c("import complex\nfn main() { let z = complex.new(1.0, 2.0)  print(z.conj().im())  print(z.scale(2.0).re()) }\n"),
    // linalg/Tensor: construtor → Object; `reshape` (Object) encadeado com `shape`/`sum` (valores).
    c("import linalg\nfn main() { let a = linalg.arange(4)  let b = a.reshape([2, 2])  print(b.shape())  print(b.sum()) }\n"),
    // linalg: Tensor n-d, ufunc + redução (`scale`/`add` → Tensor; `mean` → Float).
    c("import linalg\nfn main() { let a = linalg.ones([2, 3])  let b = a.scale(2.0)  print(b.mean()) }\n"),
    // linalg/Tensor: `print(<tensor>)` → `<Tensor>` (display de Object pela ponte, igual ao interp).
    c("import linalg\nfn main() { let a = linalg.arange(4)  print(a) }\n"),
    // random/Rng (Object MUTÁVEL): chamadas sequenciais avançam o estado partilhado da célula.
    c("import random\nfn main() { let r = random.Rng(42)  print(r.next_u64())  print(r.next_u64()) }\n"),
    // random/Rng ALIASING: `s = r` partilha a MESMA célula → mutar via `r` é visto via `s` (a != b,
    // logo `false`) — semântica de referência idêntica ao `Rc<RefCell>` do interpretador.
    c("import random\nfn main() { let r = random.Rng(7)  let s = r  let a = r.next_u64()  let b = s.next_u64()  print(a == b) }\n"),
    // sci: matrix → Result<Matrix> (NÃO um Object nu) → `.transpose()` precisa de unwrap → fallback
    // honesto (forma fora do subset), mesma saída. `sci.identity` devolve um Matrix nu (compila).
    c("import sci\nfn main() { let m = sci.identity(3)  print(m.rows())  print(m.trace()) }\n"),
    // ── AEP-0022 Fase 3: callbacks de ordem superior a cruzar a fronteira (trampolim) — COMPILAM ──
    // NOTA: as listas imprimem-se por interpolação (não `print(<lista>)` nu) porque o harness filtra
    // linhas que começam por `[` (diagnóstico). A interpolação valida o MESMO conteúdo sem colidir.
    // lista `map(f)` com callback nativo → [2, 4, 6] (native ≡ interp).
    c("fn main() { let xs = [1, 2, 3]  print(\"r = ${xs.map(fn(x) => x * 2)}\") }\n"),
    // callback que CAPTURA uma variável (`k`) — a captura cruza a fronteira na célula da closure.
    c("fn main() { let k = 10  let xs = [1, 2, 3]  print(\"r = ${xs.map(fn(x) => x + k)}\") }\n"),
    // `filter(f)` → mantém os pares.
    c("fn main() { let xs = [1, 2, 3, 4, 5, 6]  print(\"r = ${xs.filter(fn(x) => x % 2 == 0)}\") }\n"),
    // `reduce(f, init)` — callback de ARIDADE 2 → soma 10.
    c("fn main() { let xs = [1, 2, 3, 4]  print(xs.reduce(fn(a, b) => a + b, 0)) }\n"),
    // `find(f)` → 1.º elemento > 2.
    c("fn main() { let xs = [1, 2, 3, 4]  print(xs.find(fn(x) => x > 2)) }\n"),
    // `sort_by(f)` → ordena por chave decrescente.
    c("fn main() { let xs = [3, 1, 2]  print(\"r = ${xs.sort_by(fn(x) => 0 - x)}\") }\n"),
    // ── combinadores (AEP-0060): `try_map`, os métodos de `Result` e o módulo `opt` ──
    c("fn main() { let xs = [1, 2, 3]  let r = xs.try_map(fn(x) => Ok(x * 2))  print(r)  print(r.map(fn(ys) => 7)) }\n"),
    // ── lambdas anotados (AEP-0054): os escalares conferem-se no nativo; o resto recua ──
    c("fn main() { let f = fn(x: int, s: string) -> string => \"${s}${x}\"  print(f(1, \"a\"))  let g = fn(x: float) -> float => x  print(g(3.0)) }\n"),
    fb("fn d(x: dyn) -> dyn { return x }\nfn main() { print(1)  let f = fn(x: int) => [x]  print(f(d(\"a\"))) }\n"),
    fb("fn main() { print(1)  let f = fn(x: dyn) -> int => x  print(f(\"a\")) }\n"),
    fb("fn main() { let f = fn(xs: [int]) => xs.len()  print(f([1, 2])) }\n"),
    // ── padrões (AEP-0055): guardas e formas novas recuam, com a mesma saída ──
    fb("fn main() { match 3 { n if n > 2 => print(\"g\"), _ => print(\"p\") } }\n"),
    fb("enum E { A(int), B }\nfn f(e: E) -> int { return match e { A(n) if n > 1 => n, A(_) => 0, B => 9 } }\nfn main() { print(f(A(1)), f(A(5)), f(B)) }\n"),
    fb("fn main() { match \"5\".to_int() { Ok(n) if n > 9 => print(\"a\"), Ok(n) => print(\"b\", n), Err(e) => print(e) } }\n"),
    fb("fn main() { match 3 { 1 | 3 => print(\"s\"), _ => print(\"n\") } }\n"),
    fb("fn f(x: ?int) -> int { return match x { nil => 0, n => n } }\nfn main() { print(f(nil), f(4)) }\n"),
    fb("fn s(xs: [int]) -> int { return match xs { [] => 0, [x, ..r] => x + s(r) } }\nfn main() { print(s([1, 2, 3])) }\n"),
    fb("struct P { x: int }\nfn main() { let P { x } = P { x: 4 }  print(x) }\n"),
    fb("fn main() { let (a, (b, c)) = (1, (2, 3))  print(a + b + c) }\n"),
    fb("fn f((a, b): (int, int)) -> int { return a * 10 + b }\nfn main() { print(f((1, 2)))  print([(1, 2)].map(fn((a, b)) => a + b)) }\n"),
    fb("fn d(x: dyn) -> dyn { return x }\nfn main() { let (a, b) = d((1, 2, 3))  print(a, b) }\n"),
    fb("fn main() { for (a, (b, c)) in [(1, (2, 3))] { print(a + b + c) }  print([a + b for (a, b) in [(1, 2)]]) }\n"),
    c("fn main() { let (_, b) = (1, 2)  print(b) }\n"),
    c("fn main() { print([\"1\", \"x\", \"3\"].try_map(fn(s) => s.to_int())) }\n"),
    c("fn main() { print(\"8\".to_int().map(fn(x) => x + 1).unwrap_or(0)) }\n"),
    c("fn main() { print(\"8\".to_int().and_then(fn(x) => Ok(x + 1))) }\n"),
    c("fn main() { print(\"z\".to_int().map_err(fn(e) => \"x: ${e}\")) }\n"),
    c("import opt\nfn main() { let xs = [1, 2, 3]  print(opt.map(xs.find(fn(x) => x > 1), fn(x) => x * 2)) }\n"),
    c("import opt\nfn main() { let xs = [1, 2, 3]  print(opt.unwrap_or(xs.find(fn(x) => x > 5), 0))  print(opt.ok_or(nil, \"nada\")) }\n"),
    c("fn main() { print([1, 2, 3].partition(fn(x) => x > 1)) }\n"),
    c("fn main() { print([1, 2, 3].group_by(fn(x) => x % 2)) }\n"),
    // `flat_map(f)` → map + flatten.
    c("fn main() { let xs = [1, 2, 3]  print(\"r = ${xs.flat_map(fn(x) => [x, x * 10])}\") }\n"),
    // `retry.run(attempts, base_ms, f)` — callback de MÓDULO (aridade 0), síncrono → Ok(42).
    c("import retry\nfn main() { print(retry.run(3, 0, fn() => Ok(42))) }\n"),
    // `retry` com callback que CAPTURA e devolve Err → esgota as tentativas, devolve o último Err.
    c("import retry\nfn main() { let n = 7  print(retry.run(2, 0, fn() => Err(n))) }\n"),
    // ── parallel.* (callback em threads-worker): NÃO é seguro com um callback nativo (refcount
    //    não-atómico) → fallback honesto (o `to_send` recusa o `NativeClosure`); mesma saída. ──
    fb("import parallel\nfn main() { print(parallel.map([1, 2, 3], fn(x) => x * x)) }\n"),
    // ── AEP-0022 efeitos de SO (Fase 4) AINDA caem em fallback (mesma saída) ──
    // io (efeito de SO) → fallback honesto.
    fb("import io\nfn main() { let r = io.read_to_string(\"/etc/hostname\")  print(r.is_ok()) }\n"),
    // ── `bytes` (AEP-0041 F4): o programa de conformance inteiro e as fronteiras de tipo ──
    // temporários refcontados vivos através dos blocos que `?`, `&&`/`||`, `unwrap_or` e `match`
    // abrem a meio da expressão, também na saída antecipada do `?`.
    c(include_str!("../../../conformance/68-temporarios-entre-blocos.az")),
    c(include_str!("../../../conformance/67-bytes-nativo.az")),
    // closures que capturam `bytes`, também em worker threads.
    c("import parallel\nfn main() { let k = b\"-\"  let xs = [b\"a\", b\"b\"]  print(xs.map(fn(x) => k + x))  print(parallel.map(xs, fn(x) => x + k)) }\n"),
    // `[bytes]` como parâmetro; payload de enum; `match` que dá `bytes`.
    c("fn total(xs: [bytes]) -> int { let mut t = 0  for x in xs { t = t + x.len() }  return t }\nfn main() { let mut xs = [b\"a\"]  xs.push(b\"bcd\")  print(total(xs))  print(xs) }\n"),
    c("enum M { D(bytes), F }\nfn v(m: M) -> bytes { return match m { D(_b) => b\"d\", F => b\"f\" } }\nfn main() { print(v(D(b\"x\")))  print(D(b\"x\") == D(b\"x\"))  print(D(b\"\\xff\")) }\n"),
    // `slice`/`reverse` sobre um receptor dinâmico devolvem o tipo dele, não uma string.
    c("fn main() { for x in [[\"a\", \"b\"], [\"c\"]] { print(x.reverse())  print(x.slice(0, 1)) } }\n"),
    // os operadores sobre outros objectos seguem o interpretador (tensor + tensor; `==` é falso).
    // ── AEP-0056: `fn` local, `=>` com nome, o valor de um corpo; métodos como valores não baixam ──
    c("fn f(x: int) -> int => x + 1\nfn main() { let g = fn(x) { let d = x * 2  d }  print(f(2))  print(g(4)) }\n"),
    c("fn main() { fn h(n: int) -> int { let g = fn(k) { if k == 0 { 0 } else { h(k - 1) } }  g(n) }  print(h(4)) }\n"),
    c("fn faz(k: string) -> fn(int, string) -> string { fn soma(n: int, acc: string) -> string { if n == 0 { return acc + k }  return soma(n - 1, acc + \"x\") }  return soma }\nfn main() { print(faz(\"fim\")(3, \"a\")) }\n"),
    c("fn main() { fn f(f) => f + 1  print(f(1)) }\n"),
    fb("struct P { x: int }\nimpl P { fn m(self) -> int => self.x }\nfn main() { let f = P { x: 3 }.m  print(f()) }\n"),
    fb("struct P { x: int }\nimpl P { fn m(self) -> int => self.x }\nfn main() { print([P { x: 3 }].map(P.m)) }\n"),
    fb("struct P { x: int }\nimpl P { fn m(self) -> int => self.x }\nfn f(p: P) -> dyn { return p.m }\nfn main() { print(f(P { x: 3 })()) }\n"),
    // Chamadas em posição de cauda (AEP-0059): a si própria, com argumentos trocados.
    c("fn soma(n: int, acc: int) -> int { if n == 0 { return acc }  soma(n - 1, acc + n) }\nfn troca(n: int, a: string, b: string) -> string { if n == 0 { return a + \"|\" + b }  return troca(n - 1, b, a) }\nfn main() { print(soma(100000, 0))  print(troca(100001, \"um\" + \"x\", \"do\" + \"is\")) }\n"),
    // Mútua, com assinaturas diferentes e argumentos que não cabem nos registos.
    c("fn par(n: int) -> bool { if n == 0 { return true }  return impar(n - 1) }\nfn impar(n: int) -> bool { if n == 0 { return false }  return par(n - 1) }\nfn um(n: int, s: string) -> string { if n == 0 { return s }  return dois(n - 1, 2.5, s, n, 7, 8, 9, 10, 11, 12) }\nfn dois(n: int, _x: float, s: string, _a: int, _b: int, _c: int, _d: int, _e: int, _f: int, g: int) -> string { if n == 0 { return s + \"${g}\" }  return um(n - 1, s) }\nfn main() { print(par(100000))  print(um(100001, \"oi\")) }\n"),
    // Closures: continuações, uma fn local anotada, e ida e volta por uma função do topo.
    c("fn soma(n: int, k: dyn) -> dyn { if n == 0 { return k(0) }  return soma(n - 1, fn(r) => k((r + n) % 1000003)) }\nfn aplica(f: dyn, x: dyn) -> dyn { return f(x) }\nfn main() {\n    print(soma(100000, fn(r) => r))\n    fn local(n: int, s: string) -> string { if n == 0 { return s }  return local(n - 1, s) }\n    print(local(100000, \"fim\" + \"!\"))\n    let base = 5\n    fn ping(n: dyn) -> dyn { if n == 0 { return base }  return aplica(ping, n - 1) }\n    print(ping(100000))\n    print([1, 2].map(fn(x) => aplica(ping, x)))\n}\n"),
    // Um struct de números que vive no frame: como estado, como receptor e só dentro da função.
    c("struct Estado { i: int, soma: int }\nstruct C { passo: int }\nimpl C { fn desce(self, n: int) -> int { if n <= 0 { return self.passo }  return self.desce(n - self.passo) } }\nfn corre(e: Estado) -> int { if e.i == 0 { return e.soma }  return corre(Estado { i: e.i - 1, soma: e.soma + e.i }) }\nfn tmp(n: int, acc: int) -> int { if n == 0 { return acc }  let p = Estado { i: n, soma: acc }  return tmp(p.i - 1, p.soma + 1) }\nfn main() { print(corre(Estado { i: 100000, soma: 0 }))  print(C { passo: 1 }.desce(100000))  print(tmp(100000, 0)) }\n"),
    // Pelo resultado de um `match`.
    c("enum Op { Mais(int), Menos(int), Fim }\nfn op(n: int) -> Op { if n <= 0 { return Fim }  if n % 2 == 0 { return Mais(2) }  return Menos(1) }\nfn corre(o: Op, n: int, acc: int) -> int { return match o { Mais(k) => corre(op(n), n - 1, acc + k), Menos(k) => corre(op(n), n - 1, acc - k), Fim => acc } }\nfn main() { print(corre(Mais(2), 100000, 0)) }\n"),
    // O retorno anotado do lambda é conferido por quem devolve, no fim da cadeia.
    c("fn duas(f: fn(int) -> int, g: fn(int) -> int) -> fn(int) -> int { return fn(x: int) -> int => g(f(x)) }\nfn main() { print(duas(fn(x) => x + 1, fn(x) => x * 2)(5)) }\n"),
    c("fn main() { fn h(n: int) -> int { let g = fn(k) { if k == 0 { 0 } else { h(k - 1) } }  g(n) }  print(h(100000)) }\n"),
    fb("fn main() { fn h(n: int) -> int { let g: fn(int) -> dyn = fn(k) { if k == 0 { \"texto\" } else { h(k - 1) } }  let r = g(n)  r }  let xs = [h(9)]  print(xs) }\n"),
    fb("fn main() { fn h(n: int) -> int { let g: fn(int) -> dyn = fn(k) { if k == 0 { \"texto\" } else { h(k - 1) } }  g(n) }  let xs = [h(9)]  print(xs) }\n"),
    c("fn duas(f: fn(int) -> int, g: fn(int) -> int) -> fn(int) -> int { return fn(x) => g(f(x)) }\nfn main() { print(duas(fn(x) => x + 1, fn(x) => x * 2)(5))  print([1, 2].map(duas(fn(x) => x + 1, fn(x) => x * 2))) }\n"),
    c("import linalg\nfn main() { let a = linalg.ones([2])  print(a + a)  print(a == a) }\n"),
    // um método do programa com o nome de um de `bytes`: o receptor pode ser o struct.
    fb("struct P { n: string }\nimpl P { fn hex(self) -> string { return \"p\" } }\nfn f(x: P) { print(x.hex()) }\nfn main() { f(P { n: \"a\" }) }\n"),
    // ── structs devolvidos por funções e métodos: os mesmos programas do `aot_native` ──
    c(include_str!("native/struct-return.az")),
    c(include_str!("native/struct-return-method.az")),
    c(include_str!("native/struct-return-fields.az")),
    c(include_str!("native/struct-return-nested.az")),
    c(include_str!("native/struct-return-alias.az")),
    c(include_str!("native/struct-return-slot.az")),
    c(include_str!("native/struct-return-tail.az")),
    c(include_str!("native/struct-return-loop.az")),
    // ── structs partilhados com valores dinâmicos, e criados em ciclos: os mesmos programas do `aot_native` ──
    c(include_str!("native/struct-shared.az")),
    c(include_str!("native/struct-loop.az")),
    c(include_str!("native/struct-loop-previous.az")),
    c(include_str!("native/struct-loop-reuse.az")),
    // ler um campo de um struct que está dentro de outro ainda não se compila.
    fb("struct P { x: int }\nstruct L { a: P, b: P }\nfn f(l: L) -> L { return L { a: l.b, b: P { x: l.b.x + 1 } } }\nfn main() {\n  let mut l = L { a: P { x: 1 }, b: P { x: 2 } }\n  for _i in 0..3 { l = f(l) }\n  print(l)\n}\n"),
    // ── as chaves do `crypto` (AEP-0063): os mesmos programas do `aot_native` ──
    c(include_str!("native/crypto-seal.az")),
    c(include_str!("native/crypto-kem.az")),
    c(include_str!("native/crypto-sign.az")),
    c(include_str!("native/crypto-password.az")),
    // o interpretador confere o tipo de um parâmetro ou retorno `SealKey`: sem o saber, não se compila.
    fb("fn f(k: SealKey) { print(k) }\nfn main() { let x: dyn = 3  f(x) }\n"),
    fb("fn f() -> SealKey { let x: dyn = 3  return x }\nfn main() { print(f()) }\n"),
    fb("import crypto\nfn f() -> SealKey { return crypto.seal_key(b\"curta\")? }\nfn main() { print(f()) }\n"),
    // um erro a meio pára no mesmo sítio.
    fb("import crypto\nfn main() { let k: dyn = crypto.seal_key()?  print(\"antes\")  print(k == k)  print(\"depois\") }\n"),
    fb("import crypto\nfn main() { let k = crypto.sign_secret(b\"0123456789abcdef0123456789abcdef\", \"ed25519\")?  print(\"antes\")  print(k.sign(b\"x\", context: \"a\"))  print(\"depois\") }\n"),
];

/// Corre `ayize run [--jit] <path>` e devolve `(stdout-sem-diagnósticos, compilou_via_jit)`.
/// O segundo campo só é fiável no modo `--jit` (lê o diagnóstico em stderr).
fn run(bin: &str, jit: bool, path: &std::path::Path) -> (String, bool) {
    let mut cmd = Command::new(bin);
    cmd.arg("run");
    if jit {
        cmd.arg("--jit");
    }
    let out = cmd.arg(path).output().expect("failed to launch ayize");
    let stdout = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim_start().starts_with('['))
        .collect::<Vec<_>>()
        .join("\n");
    let compiled = String::from_utf8_lossy(&out.stderr).contains("[compilado e executado via LLVM JIT]");
    (stdout, compiled)
}

#[test]
fn jit_matches_interpreter() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar (compila com --features jit para correr)");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    // só desta execução: com nomes fixos, duas suítes ao mesmo tempo apagavam os ficheiros uma da outra.
    let dir = std::env::temp_dir().join(format!("ayize_jit_eq_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    for (i, case) in CORPUS.iter().enumerate() {
        let path = dir.join(format!("ayize_jit_eq_{i}.az"));
        std::fs::write(&path, case.src).unwrap();
        let (jit, compiled) = run(bin, true, &path);
        let (interp, _) = run(bin, false, &path);
        if jit != interp {
            failures.push(format!(
                "caso {i}: saída diverge\n--- jit ---\n{jit}\n--- interp ---\n{interp}\n--- src ---\n{}",
                case.src
            ));
        }
        // cobertura: um programa in-subset DEVE ser compilado pelo JIT (não cair no interp).
        if case.in_subset && !compiled {
            failures.push(format!(
                "caso {i}: esperado COMPILAR via JIT, mas caiu no interpretador (regressão de cobertura)\n--- src ---\n{}",
                case.src
            ));
        }
        let _ = std::fs::remove_file(&path);
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        failures.is_empty(),
        "JIT diverge do interpretador (ou regrediu cobertura):\n{}",
        failures.join("\n\n")
    );
}

/// AEP-0075: os tipos de outros módulos dão o mesmo com `--jit`, na saída e no código de saída.
#[test]
fn jit_matches_interpreter_with_module_types() {
    use module_programs::{interpret, output, project, Expect, PROGRAMS};
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar (compila com --features jit para correr)");
        return;
    }
    let dir = project("jit_modules");
    for &(name, _, expect) in PROGRAMS {
        let interpreted = interpret(&dir, name, expect);
        let bin = std::path::Path::new(env!("CARGO_BIN_EXE_ayize"));
        let (code, stdout, stderr) = output(&dir, bin, &["run", "--jit", &format!("{name}.az")]);
        assert_eq!((code, stdout), interpreted, "{name}: the JIT diverges from the interpreter\n{stderr}");
        if let Expect::Fails(error) = expect {
            assert!(stderr.contains(error), "{name}: expected {error}, got:\n{stderr}");
        }
        let compiled = stderr.contains("[compilado e executado via LLVM JIT]");
        assert_eq!(compiled, expect == Expect::Compiles, "{name}: expected {expect:?}\n{stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
