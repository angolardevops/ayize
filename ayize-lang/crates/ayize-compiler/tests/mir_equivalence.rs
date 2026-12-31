//! Teste diferencial **MIR ≡ interpretador** — a prova de correcção da Fase 2 do
//! AEP-0019. Para um corpus de programas no subset compilável, o resultado de
//! `eval_mir(lower_to_mir(parse(src)))` tem de ser IDÊNTICO ao do interpretador
//! tree-walking (`ayize_interp::try_run`), a fonte de verdade.
//!
//! Cobre: aritmética, coerção int/float, comparações, if/else, while/for/loop com
//! break/continue, recursão (fib/factorial), struct numérico + método, e tuplos
//! (construir/desempacotar/indexar). Também prova que um programa com STRING ou LISTA
//! baixa para uma MIR com `Dynamic` e `eval_mir` recusa (caso de fallback) — mostrando
//! que a decisão de fallback está localizada na MIR.
//!
//! Corre sempre (sem LLVM) — está no build base.

use ayize_compiler::{eval_mir, lower_to_mir, verify};
use ayize_interp::value::display;
use ayize_lexer::tokenize;
use ayize_parser::Parser;

/// Baixa um programa-fonte para a MIR (faz parse + lower).
fn to_mir(src: &str) -> ayize_compiler::MirProgram {
    let toks = tokenize(src).expect("lex");
    let prog = Parser::new(toks).with_src(src).parse_program().expect("parse");
    lower_to_mir(&prog)
}

/// Os programas do subset compilável. Cada um deve dar o MESMO resultado por MIR e
/// por interpretador.
const CORPUS: &[(&str, &str)] = &[
    // AEP-0039 F4: o retorno destas funções sem anotação vem da side-table do typeck.
    (
        "retorno inferido int",
        "fn dobro(x: int) { return x * 2 }\nfn main() -> int { return dobro(21) }\n",
    ),
    (
        "retorno inferido recursivo",
        "fn fact(n: int) { if n <= 1 { return 1 } return n * fact(n - 1) }\nfn main() -> int { return fact(10) }\n",
    ),
    (
        "retorno inferido float",
        "fn metade(x: int) { return x / 2.0 }\nfn main() -> float { return metade(5) }\n",
    ),
    (
        "argumentos nomeados por ordem trocada",
        "fn sub(a: int, b: int) -> int { return a - b }\nfn main() -> int { return sub(b: 2, a: 10) * 10 + sub(7, b: 4) }\n",
    ),
    (
        "aritmética + precedência",
        "fn main() -> int { return 2 + 3 * 4 - 10 / 2 }\n",
    ),
    (
        "potência inteira + módulo",
        "fn main() -> int { return 2 ** 10 + 17 % 5 }\n",
    ),
    (
        "coerção int×float",
        "fn main() -> float { return 17 / 5 + 1.0 }\n",
    ),
    (
        "float puro",
        "fn area(r: float) -> float { return 3.14159 * r * r }\nfn main() -> float { return area(3.0) }\n",
    ),
    (
        "coerção em let anotado",
        "fn main() -> float { let x: float = 7  return x + 0.5 }\n",
    ),
    (
        "comparações + bool",
        "fn main() -> bool { return 3 > 2 }\n",
    ),
    (
        "if/else como statement",
        "fn main() -> int { let x = 7  if x > 5 { return 100 } else { return 200 } }\n",
    ),
    (
        "curto-circuito && / ||",
        "fn main() -> int { if 3 > 2 && 1 < 0 { return 10 } else { return 20 } }\n",
    ),
    (
        "or curto-circuito",
        "fn main() -> int { if 1 > 2 || 5 > 3 { return 1 } return 0 }\n",
    ),
    (
        "negação unária",
        "fn main() -> int { let x = 5  return -x }\n",
    ),
    (
        "not booleano",
        "fn main() -> bool { return !(3 > 2) }\n",
    ),
    (
        "while + mutação",
        "fn main() -> int { let mut n = 1  let mut i = 0  while i < 10 { n = n * 2  i = i + 1 }  return n }\n",
    ),
    (
        "for-range somatório",
        "fn main() -> int { let mut s = 0  for i in 0..1000 { s = s + i }  return s }\n",
    ),
    (
        "for-range inclusivo",
        "fn main() -> int { let mut s = 0  for i in 1..=100 { s = s + i }  return s }\n",
    ),
    (
        "loop + break",
        "fn main() -> int { let mut i = 0  loop { if i >= 5 { break }  i = i + 1 }  return i }\n",
    ),
    (
        "for + continue",
        "fn main() -> int { let mut s = 0  for i in 0..10 { if i % 2 == 0 { continue }  s = s + i }  return s }\n",
    ),
    (
        "recursão fib",
        "fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(20) }\n",
    ),
    (
        "recursão factorial",
        "fn fact(n: int) -> int { if n <= 1 { return 1 } return n * fact(n-1) }\nfn main() -> int { return fact(10) }\n",
    ),
    (
        "match-on-int com catch-all",
        "fn main() -> int { let x = 7  match x { 0 => { return 100 }, 7 => { return 777 }, _ => { return -1 } } }\n",
    ),
    (
        "match-on-int catch-all binding",
        "fn main() -> int { let x = 42  match x { 0 => { return 0 }, n => { return n + 1 } } }\n",
    ),
    (
        "struct numérico + método",
        "type P { x: int  y: int\n  fn soma(self) -> int { return self.x + self.y } }\nfn main() -> int { let p = P { x: 3, y: 4 }  return p.soma() }\n",
    ),
    (
        "struct v0.3 + impl (paridade com type)",
        "struct Q { x: int  y: int }\nimpl Q { fn soma(self) -> int { return self.x + self.y } }\nfn main() -> int { let q = Q { x: 30, y: 12 }  return q.soma() }\n",
    ),
    (
        "impl Contract for struct (método despachado)",
        "contract Area { fn area(self) -> int }\nstruct Rect { w: int  h: int }\nimpl Area for Rect { fn area(self) -> int { return self.w * self.h } }\nfn main() -> int { let r = Rect { w: 6, h: 7 }  return r.area() }\n",
    ),
    (
        "struct campo float",
        "type V { dx: float  dy: float }\nfn main() -> float { let v = V { dx: 3.0, dy: 4.0 }  return v.dx + v.dy }\n",
    ),
    (
        "comparação int×float (coerção)",
        "fn main() -> bool { return 2 < 1.5 }\n",
    ),
    (
        "mistura aritmética int/float",
        "fn main() -> float { return 3 * 2.5 - 1 }\n",
    ),
    (
        "tuplo construir + indexar",
        "fn main() -> int { let t = (10, 20, 30)  return t[0] + t[1] + t[2] }\n",
    ),
    (
        "tuplo desempacotar",
        "fn main() -> int { let t = (3, 4)  let (a, b) = t  return a + b }\n",
    ),
    (
        "tuplo misto int/float",
        "fn main() -> float { let t = (2, 1.5)  let (a, b) = t  return a + b }\n",
    ),
    (
        "tuplo via função",
        "fn dist2(a: int, b: int) -> int { let t = (a, b)  let (x, y) = t  return x * x + y * y }\nfn main() -> int { return dist2(3, 4) }\n",
    ),
    // Curto-circuito com efeito lateral: `(10 / x)` (x=0) e `(10 / 0)` estão no lado
    // direito e NUNCA são avaliados quando o esquerdo decide → sem E0501, devolve o
    // valor seguro. MIR e interpretador têm de concordar (ambos curto-circuitam).
    (
        "&& curto-circuita rhs com div0",
        "fn main() -> int {\n  let x = 0\n  if x != 0 && (10 / x) > 1 { return 1 }\n  return 7\n}\n",
    ),
    (
        "|| curto-circuita rhs com div0",
        "fn main() -> int {\n  let x = 5\n  if x == 5 || (10 / 0) > 1 { return 1 }\n  return 7\n}\n",
    ),
    // ── strings (AEP-0019 Fase 4): retorno, concatenação, igualdade ──
    (
        "string: retorno de literal",
        "fn main() -> string { return \"hello\" }\n",
    ),
    (
        "string: concatenação",
        "fn join() -> string { let a = \"foo\"  let b = \"bar\"  return a + b }\nfn main() -> string { return join() }\n",
    ),
    (
        "string: igualdade (true)",
        "fn main() -> bool { let s = \"abc\"  return s == \"abc\" }\n",
    ),
    (
        "string: desigualdade",
        "fn main() -> bool { return \"a\" != \"b\" }\n",
    ),
    (
        "string: param e retorno",
        "fn echo(s: string) -> string { return s }\nfn main() -> string { return echo(\"x\" + \"y\") }\n",
    ),
    // ── interpolação de string (AEP-0019 Fase 4): fold de StrConcat + ToStr ──
    // listas dentro de `${}` (escalar e o resultado de um HOF) rendem-se pelo Display dinâmico.
    (
        "interp_lista_escalar",
        "fn main() -> string { let xs = [1, 2, 3]  return \"xs = ${xs}\" }\n",
    ),
    (
        "interp_lista_hof",
        "fn main() -> string { let xs = [1, 2, 3]  return \"r = ${xs.map(fn(x) => x * 2)}\" }\n",
    ),
    (
        "interp: int",
        "fn main() -> string { let n = 3  return \"n = ${n}, sq = ${n * n}\" }\n",
    ),
    (
        "interp: float (round-trip)",
        "fn main() -> string { let x = 0.1 + 0.2  return \"x = ${x}\" }\n",
    ),
    (
        "interp: float inteiro mostra .0",
        "fn main() -> string { let x = 2.0  return \"${x}\" }\n",
    ),
    (
        "interp: bool",
        "fn main() -> string { let b = 3 > 2  return \"b = ${b}\" }\n",
    ),
    (
        "interp: string dentro de string",
        "fn main() -> string { let a = \"foo\"  return \"a = ${a}!\" }\n",
    ),
    (
        "interp: misto a and b",
        "fn main() -> string { let a = 1  let b = 2  return \"${a} and ${b}\" }\n",
    ),
    (
        "interp: só texto (sem ${})",
        "fn main() -> string { return \"plain text\" }\n",
    ),
    // ── listas escalares homogéneas imutáveis (AEP-0019 Fase 4) ──
    (
        "lista: indexar",
        "fn main() -> int { let xs = [5, 6, 7]  return xs[1] }\n",
    ),
    (
        "lista: .len()",
        "fn main() -> int { let xs = [5, 6, 7]  return xs.len() }\n",
    ),
    (
        "lista: índice negativo (do fim)",
        "fn main() -> int { let xs = [5, 6, 7]  return xs[-1] }\n",
    ),
    (
        "lista: soma com for",
        "fn main() -> int { let xs = [10, 20, 30, 40]  let mut s = 0  for x in xs { s = s + x }  return s }\n",
    ),
    (
        "lista: float",
        "fn main() -> float { let ys = [1.5, 2.5]  return ys[0] + ys[1] }\n",
    ),
    (
        "lista: passada e retornada de função",
        "fn soma(xs: [int]) -> int { let mut s = 0  for x in xs { s = s + x }  return s }\nfn faz() -> [int] { return [1, 2, 3, 4] }\nfn main() -> int { return soma(faz()) }\n",
    ),
    // ── mutação de listas escalares: push + atribuição indexada (AEP-0019 Fase 4) ──
    (
        "lista: push + len",
        "fn main() -> int { let mut xs = [1, 2]  xs.push(3)  xs.push(4)  return xs.len() + xs[3] }\n",
    ),
    (
        "lista: atribuição indexada",
        "fn main() -> int { let mut xs = [10, 20, 30]  xs[1] = 99  return xs[1] }\n",
    ),
    // ── Atribuição composta `+=` (etapa 3: `Stmt::CompoundAssign`). O lowering reproduz a
    //    desugaring antiga (`alvo = alvo op valor`), por isso o backend compilado mantém a
    //    cobertura de `+=` sobre NOME, ÍNDICE e CAMPO — exactamente como antes da etapa 3. ──
    (
        "compound: += sobre nome",
        "fn main() -> int { let mut s = 0  s += 5  s += 7  return s }\n",
    ),
    (
        "compound: += sobre índice de lista",
        "fn main() -> int { let mut xs = [1, 2, 3]  xs[1] += 10  return xs[1] }\n",
    ),
    (
        "compound: -= sobre índice de lista",
        "fn main() -> int { let mut xs = [10, 20, 30]  xs[2] -= 5  return xs[2] }\n",
    ),
    (
        "compound: += sobre campo de struct",
        "type P { x: int  y: int }\nfn main() -> int { let mut p = P { x: 1, y: 2 }  p.x += 10  return p.x + p.y }\n",
    ),
    (
        "compound: *= sobre nome num laço",
        "fn main() -> int { let mut n = 1  let mut i = 0  while i < 10 { n *= 2  i += 1 }  return n }\n",
    ),
    (
        "lista: aliasing sob push (Rc<RefCell>)",
        "fn main() -> int { let xs = [1, 2]  let ys = xs  ys.push(3)  return xs.len() }\n",
    ),
    (
        "lista: aliasing sob atribuição indexada",
        "fn main() -> int { let xs = [1, 2, 3]  let ys = xs  ys[0] = 42  return xs[0] }\n",
    ),
    (
        "lista: push num laço + soma",
        "fn main() -> int { let mut xs = [0]  let mut i = 1  while i < 100 { xs.push(i)  i = i + 1 }  let mut s = 0  for x in xs { s = s + x }  return s }\n",
    ),
    (
        "lista: push de float",
        "fn main() -> float { let mut ys = [1.5]  ys.push(2.5)  return ys[0] + ys[1] }\n",
    ),
    // ── Valores DINÂMICOS / HETEROGÉNEOS (AEP-0019 Fase 4, fatia AyValue) ──────────────
    (
        "lista heterogénea: len",
        "fn main() -> int { let xs = [1, \"two\", true]  return xs.len() }\n",
    ),
    (
        "lista heterogénea: index dinâmico desboxado p/ int",
        "fn main() -> int { let xs = [10, \"x\", 20]  return xs.len() + 1 }\n",
    ),
    (
        "lista mista numérica [1, 2.0]: len",
        "fn main() -> int { let xs = [1, 2.0]  return xs.len() }\n",
    ),
    (
        "lista de strings: len",
        "fn main() -> int { let xs = [\"a\", \"b\", \"c\"]  return xs.len() }\n",
    ),
    (
        "lista dinâmica: push cresce o len",
        "fn main() -> int { let mut xs = [1, \"a\"]  xs.push(true)  xs.push(2)  return xs.len() }\n",
    ),
    (
        "lista dinâmica: index-assign + len",
        "fn main() -> int { let mut xs = [1, \"a\", 3]  xs[1] = 99  return xs.len() }\n",
    ),
    (
        "lista dinâmica: aliasing sob push",
        "fn main() -> int { let xs = [1, \"a\"]  let ys = xs  ys.push(true)  return xs.len() }\n",
    ),
    (
        "valor dinâmico int+int em runtime (desboxado)",
        "fn soma(xs: [int]) -> int { let mut s = 0  for x in xs { s = s + x }  return s }\nfn main() -> int { return soma([1, 2, 3]) }\n",
    ),
    // ── Closures (AEP-0019 Fase 4): MIR ≡ interpretador. `main` devolve `Dynamic` (o resultado da
    //    chamada da closure), comparado pelo `display`. ──
    (
        "closure: captura escalar",
        "fn main() { let n = 10  let add = fn(x) => x + n  return add(5) }\n",
    ),
    (
        "closure: higher-order arg",
        "fn apply(f, v) { return f(v) }\nfn main() { let g = fn(x) => x * 2  return apply(g, 21) }\n",
    ),
    (
        "closure: devolvida de função (adder)",
        "fn adder(n) { return fn(x) => x + n }\nfn main() { let a5 = adder(5)  return a5(100) }\n",
    ),
    (
        "closure: chamada directa de lambda",
        "fn main() { return (fn(x) => x + 1)(41) }\n",
    ),
    (
        "closure: captura string + concat",
        "fn main() { let p = \"Hi \"  let g = fn(name) => p + name  return g(\"Bob\") }\n",
    ),
    (
        // o caso-lacuna: closure captura um struct e lê um campo (`u.age` → DynField).
        "closure: captura struct + campo",
        "type U { age: int }\nfn main() { let u = U { age: 30 }  let add = fn(x) => x + u.age  return add(5) }\n",
    ),
    (
        // campo string de um struct de heap capturado.
        "closure: captura struct (campo string)",
        "type U { name: string\n  age: int }\nfn main() { let u = U { name: \"Ana\", age: 30 }  let g = fn() => u.name  return g() }\n",
    ),
    // Métodos de lista de VALOR PURO de TIPO FIXO no backend nativo (painel Pike) — desboxam limpo
    // ao bool/int/string. (sum/min/max/reverse/sort/… ficam Dynamic: correm nativos em contexto
    // dinâmico, fallback honesto se for preciso um tipo concreto — provado no teste de fallback.)
    (
        "lista: contains (→ bool)",
        "fn main() -> bool { let xs = [10, 20, 30]  return xs.contains(20) }\n",
    ),
    (
        "lista: any/all sobre bools",
        "fn main() -> bool { let xs = [true, true, false]  return xs.any() && !xs.all() }\n",
    ),
    (
        "lista: is_empty (→ bool)",
        "fn main() -> bool { let xs = [1]  return xs.is_empty() }\n",
    ),
    (
        "lista: index_of (→ int)",
        "fn main() -> int { let xs = [7, 8, 9]  return xs.index_of(9) }\n",
    ),
    (
        "lista: count (→ int)",
        "fn main() -> int { let xs = [1, 2, 2, 3, 2]  return xs.count(2) }\n",
    ),
    (
        "lista: join de strings (→ string)",
        "fn main() -> string { let xs = [\"a\", \"b\", \"c\"]  return xs.join(\"-\") }\n",
    ),
    // AEP-0025 fatia 1: métodos de valor dependentes do elemento desboxam ao tipo do escalar.
    (
        "lista<int>: sum() → int (desboxado, usável em contexto tipado)",
        "fn main() -> int { let xs = [3, 1, 2, 4]  return xs.sum() }\n",
    ),
    (
        "lista<int>: min/max → int",
        "fn main() -> int { let xs = [5, 2, 9, 1]  return xs.max() - xs.min() }\n",
    ),
    (
        "lista<float>: sum() → float",
        "fn main() -> float { let xs = [1.5, 2.5, 1.0]  return xs.sum() }\n",
    ),
    (
        "lista<int>: mean() → float (média de inteiros é float)",
        "fn main() -> float { let xs = [1, 2, 3, 4]  return xs.mean() }\n",
    ),
    (
        "lista<int>: first/last → int (encadeado em aritmética)",
        "fn main() -> int { let xs = [10, 20, 30]  return xs.first() + xs.last() }\n",
    ),
    (
        "lista<int>: sum() encadeado após push",
        "fn main() -> int { let mut xs = [1, 2]  xs.push(3)  return xs.sum() }\n",
    ),
    // AEP-0023 f3: Frame construído por VALORES no backend nativo (mapa-de-listas → from_cols),
    // métodos de valor (nrows/ncols/to_csv) despacham pela ponte de objecto.
    (
        "data: from_cols (mapa de listas) → Frame nativo + nrows/ncols",
        "import data\nfn main() { let df = data.from_cols({\"a\": [1, 2, 3], \"b\": [10, 20, 30]})  print(df.nrows())  print(df.ncols()) }\n",
    ),
    (
        "data: mapa com valores-lista (literal) compila",
        "fn main() { let m = {\"x\": [1, 2, 3], \"y\": [4, 5]}  print(m.len()) }\n",
    ),
    (
        // pipeline ENCADEADO nativo (painel McKinney): from_cols → group_by → nrows, tudo a compilar
        // (sem nó Unsupported) e == interpretador. (Forma `print`: o `return`-tipado desboxaria o
        // resultado dinâmico do método — caminho à parte.)
        "data: pipeline from_cols→group_by→nrows (Frame nativo encadeado)",
        "import data\nfn main() { let df = data.from_cols({\"k\": [1, 1, 2], \"v\": [10, 20, 30]})  print(df.group_by(\"k\", {\"v\": \"sum\"}).nrows()) }\n",
    ),
    (
        // no topo é uma tabela; dentro da lista, uma linha: o runtime nativo tem de distinguir os dois.
        "data: print de um Frame, de uma lista de Frames e de uma Column",
        "import data\nfn main() { let df = data.from_cols({\"k\": [\"a\", \"b\"], \"v\": [1, 20]})  print(df)  print([df, df])  print(df[\"v\"]) }\n",
    ),
    (
        "data: indexação e operadores entre colunas, no Frame e no Lazy",
        "import data\nfn main() { let df = data.from_cols({\"k\": [\"a\", \"b\", \"a\"], \"v\": [1, 20, 3]})  let v = df[\"v\"]  print((v * 2).to_list())  print((30 - v).to_list())  print((-v).to_list())  print(df.filter((v > 5) | (df[\"k\"] == \"a\")))  print(df.filter(!(v > 5)).nrows())  print(df[\"k\"].upper().contains(\"A\").to_list())  print(data.column([1, 2]) == 2)  let lz = df.lazy()  print(lz.with_column(\"w\", lz[\"v\"] + 1).filter(lz[\"w\"] >= 2).collect()) }\n",
    ),
    (
        "data: texto e janelas",
        "import data\nfn main() { let df = data.from_cols({\"s\": [\" ana\", \"BIA\", \"rui\"], \"v\": [1, 2, 4]})  let s = df[\"s\"].trim().capitalize()  print(s.slice(0, 2).pad_end(4, \".\"))  print(df.filter(s.starts_with(\"B\") | s.ends_with(\"i\")))  let w = df[\"v\"].rolling(2)  print(w.mean())  print(w.max() - w.min())  let lz = df.lazy()  print(lz.with_column(\"m\", lz[\"v\"].rolling(2).sum()).collect()) }",
    ),
    (
        "data: colunas datetime",
        "import data\nfn main() { let t = data.from_cols({\"dia\": [\"2024-01-05\", \"2024-01-20\", \"2024-02-03\"], \"v\": [1, 2, 20]})  let df = t.with_column(\"dia\", t[\"dia\"].cast(\"datetime\"))  print(df)  let d = df[\"dia\"]  print(d.month().to_list())  let m = df.with_column(\"mes\", d.trunc(\"month\"))  print(m.group_by(\"mes\", {\"v\": \"sum\"}))  print(m[\"mes\"].format(\"%Y-%m\").to_list())  print(d.max())  print(df.filter(d == d.max()))  let lz = m.lazy()  print(lz.filter(lz[\"mes\"].year() > 2000).collect()) }\n",
    ),
    (
        "data: concat, melt, drop e drop_duplicates",
        "import data\nfn main() { let a = data.from_cols({\"k\": [\"a\", \"b\"], \"v\": [1, 20]})  let b = data.from_cols({\"v\": [0.5, 2.0], \"k\": [\"a\", \"c\"]})  let t = data.concat([a, b])  print(t)  print(t.drop_duplicates([\"k\"]).drop([\"v\"]))  print(t.drop_duplicates().nrows())  let m = t.with_column(\"w\", t[\"v\"] * 2).melt([\"k\"], \"n\", \"x\")  print(m)  print(t.lazy().melt([\"k\"], \"n\", \"x\").drop([\"n\"]).drop_duplicates([\"k\"]).collect()) }\n",
    ),
    (
        "data: describe, corr, value_counts, unique e sample",
        "import data\nfn main() { let df = data.from_cols({\"k\": [\"a\", \"b\", \"a\"], \"v\": [1, 20, 3], \"w\": [1.5, 2.0, 0.5]})  print(df.describe())  print(df.corr())  let vc = df[\"k\"].value_counts()  print(vc.filter(vc[\"count\"] > 1)[\"value\"].to_list())  print(df[\"k\"].unique().upper().to_list())  print(df.sample(2, 7)) }\n",
    ),
    // AEP-0025 f2: pop() in-place numa lista DINÂMICA (remove+devolve o último, muta a célula).
    (
        "lista dinâmica: pop() remove+devolve o último, muta in-place",
        "fn main() { let mut xs = [\"a\", \"b\", \"c\"]  let last = xs.pop()  print(last)  print(xs.len()) }\n",
    ),
    (
        "lista dinâmica: pop() encadeado após map",
        "fn main() { let mut xs = [1, 2, 3].map(fn(x) => x * 10)  print(xs.pop())  print(xs.len()) }\n",
    ),
    // `bytes` (AEP-0041 F4).
    (
        "bytes: índice, fatia, len e for",
        "fn main() -> int { let b = b\"abc\\xff\"  let mut t = b[-1] + b[1..=2].len()  for x in b[0..2] { t = t + x }  return t }\n",
    ),
    (
        "bytes: concatenação e fatia da cópia",
        "fn f(b: bytes) -> bytes { return b[1..3] + b.copy() }\nfn main() { return f(b\"abc\") }\n",
    ),
    (
        "bytes: ==, ordem e in",
        "fn main() -> bool { let b = b\"ab\"  return b == b\"ab\" && b != \"ab\" && b < b\"b\" && 97 in b && b\"ab\" in b }\n",
    ),
    (
        "bytes: to_bytes, hex e to_str",
        "fn main() { let b = \"olá\".to_bytes()  print(b.hex())  return b.to_str() }\n",
    ),
    (
        "bytes: elementos dinâmicos de uma lista",
        "fn main() -> bool { let mut n = 0  for x in [b\"a\", b\"bc\"] { n = n + x.len() }  return n == 3 && [b\"a\"].contains(b\"a\") }\n",
    ),
];

#[test]
fn mir_matches_interpreter() {
    let mut passes = Vec::new();
    let mut failures = Vec::new();

    for (name, src) in CORPUS {
        let program = to_mir(src);
        // O verificador corre em TODO o programa baixado (parte do contrato).
        verify(&program).unwrap_or_else(|e| panic!("verify failed for `{name}`: {e}"));

        let mir_res = eval_mir(&program);
        let interp_res = ayize_interp::try_run(src);

        match (mir_res, interp_res) {
            (Ok(mv), Ok(iv)) => {
                let m = mv.display();
                let i = display(&iv);
                if m == i {
                    passes.push(format!("PASS  {name:38} = {m}"));
                } else {
                    failures.push(format!("FAIL  {name}: mir={m} interp={i}"));
                }
            }
            (Err(me), Ok(iv)) => failures.push(format!(
                "FAIL  {name}: mir refused ({me}) but interp = {}",
                display(&iv)
            )),
            (Ok(mv), Err(ie)) => failures.push(format!(
                "FAIL  {name}: mir = {} but interp errored ({ie})",
                mv.display()
            )),
            (Err(_), Err(_)) => passes.push(format!("PASS  {name:38} (both errored)")),
        }
    }

    eprintln!("\n=== MIR ≡ interpretador — corpus do subset ===");
    for p in &passes {
        eprintln!("{p}");
    }
    assert!(
        failures.is_empty(),
        "MIR diverge do interpretador:\n{}",
        failures.join("\n")
    );
    eprintln!("\n{} casos, todos equivalentes.\n", passes.len());
}

/// Programas GENUINAMENTE fora do subset compilável: a MIR tem de conter `Unsupported` e
/// `eval_mir` tem de RECUSAR (fallback). Prova a distinção honesta "dinâmico mas suportado"
/// (`Dynamic` → AyValue) vs "fora do subset" (`Unsupported` → fallback).
#[test]
fn fallback_programs_lower_to_unsupported_and_eval_refuses() {
    // NOTA (Fase 4, fatia AyValue): strings simples, interpolação de escalares/strings, listas
    // escalares homogéneas E AGORA os valores DINÂMICOS/HETEROGÉNEOS (listas mistas/de strings,
    // index/len/for/push sobre `List(Dynamic)`) JÁ NÃO são fallback — entram no subset. Estes
    // casos cobrem o que CONTINUA genuinamente fora: lista vazia (tipo desconhecido), Result/`?` e um tipo nomeado desconhecido.
    let cases: &[(&str, &str)] = &[
        (
            "lista vazia (tipo desconhecido)",
            "fn main() -> int { let xs = []  return xs.len() }\n",
        ),
        (
            "Result + ?",
            "fn safe(n: int) { if n < 0 { return Err(\"neg\") } return Ok(n) }\nfn main() -> int { let r = safe(7)?  return r }\n",
        ),
    ];

    let mut report = Vec::new();
    for (name, src) in cases {
        let program = to_mir(src);
        // o verify continua a aceitar a MIR (os nós Unsupported são estruturalmente válidos).
        verify(&program).unwrap_or_else(|e| panic!("verify failed for `{name}`: {e}"));

        assert!(
            program.has_unsupported(),
            "`{name}` deveria conter Unsupported (fora do subset)"
        );
        let res = eval_mir(&program);
        assert!(
            res.is_err(),
            "`{name}` deveria ser recusado por eval_mir (fallback), mas deu {res:?}"
        );
        report.push(format!("PASS  {name:40} → Unsupported + eval_mir recusa"));
    }
    eprintln!("\n=== Casos de fallback (Unsupported localizado) ===");
    for r in &report {
        eprintln!("{r}");
    }
}

/// Erros de runtime (overflow, divisão por zero) têm de bater entre MIR e interp:
/// AMBOS erram (a regra de ouro: nunca um resultado nativo errado).
#[test]
fn runtime_errors_match() {
    let cases: &[(&str, &str)] = &[
        (
            "divisão por zero",
            "fn main() -> int { let z = 0  return 10 / z }\n",
        ),
        (
            "overflow na multiplicação",
            "fn main() -> int { let mut x = 1  let mut i = 0  while i < 100 { x = x * 10  i = i + 1 }  return x }\n",
        ),
        (
            "índice de lista fora de limites (E0502)",
            "fn main() -> int { let xs = [1, 2]  return xs[5] }\n",
        ),
        (
            "atribuição indexada fora de limites (E0502)",
            "fn main() -> int { let mut xs = [1, 2]  xs[99] = 1  return 0 }\n",
        ),
        ("bytes: índice fora de limites (E0502)", "fn main() -> int { return b\"ab\"[2] }\n"),
        ("bytes: fatia fora de limites (E0502)", "fn main() { return b\"ab\"[1..3] }\n"),
        ("bytes: ordem com uma string (E0510)", "fn main() { for x in [b\"a\"] { print(x < \"a\") } }\n"),
        (
            // campo inexistente num struct capturado (base Dynamic → DynField → E0541).
            "campo inexistente num struct dinâmico (E0541)",
            "type U { age: int }\nfn main() { let u = U { age: 30 }  let bad = fn() => u.weight  print(bad()) }\n",
        ),
    ];
    for (name, src) in cases {
        let program = to_mir(src);
        verify(&program).unwrap_or_else(|e| panic!("verify `{name}`: {e}"));
        let mir = eval_mir(&program);
        let interp = ayize_interp::try_run(src);
        assert!(
            mir.is_err() && interp.is_err(),
            "`{name}`: ambos deveriam errar — mir={mir:?} interp={interp:?}"
        );
    }
}

/// Genéricos (F5): apagados no interpretador, sem monomorfização no backend nativo —
/// qualquer declaração genérica tem de forçar o fallback. Em particular, um `T` com o
/// nome de um struct do utilizador NÃO pode ser baixado como esse struct.
#[test]
fn genericos_forcam_fallback_para_o_interpretador() {
    let progs = [
        "fn id<T>(x: T) -> T { return x }\nfn main() { print(id(41) + 1) }",
        "struct T { a: int }\nfn id<T>(x: T) -> T { return x }\nfn main() { print(id(1)) }",
        "struct Caixa<T> { v: T }\nimpl Caixa<T> { fn um(self) -> int { return 1 } }\nfn main() { let c = Caixa { v: 2 }\n print(c.um()) }",
    ];
    for src in progs {
        assert!(to_mir(src).has_unsupported(), "devia cair no interpretador:\n{src}");
    }
}

/// Os números de tamanho fixo não têm representação na MIR (F5 do AEP-0043): escritos em qualquer
/// anotação, o programa cai no interpretador. Tratá-los como `int`/`float` calava o E0521.
#[test]
fn numeros_de_tamanho_fixo_forcam_fallback() {
    let mut srcs: Vec<String> = Vec::new();
    for t in ["i8", "i16", "i32", "u8", "byte", "u16", "u32", "u64", "uint", "usize"] {
        srcs.push(format!("fn main() {{ let b: {t} = 100\n print(b + b) }}"));
    }
    for main in [
        "let a: f32 = 0.1\n print(a + a)",
        "let xs: list<u8> = [200, 100]\n print(xs[0] + xs[1])",
        "let xs: [f32] = [0.1]\n print(xs[0])",
        "let t: (u8, int) = (200, 1)\n print(t[0] + 100)",
        "let o: ?u8 = 200\n print(o)",
        "let m: map<string, u8> = {\"a\": 200}\n print(m[\"a\"] + 100)",
        "let s: set<u8> = set{200}\n for x in s { print(x + 100) }",
        "let r: Result<u8, string> = Ok(200)\n print(r)",
        "let f = fn() { let b: u8 = 200\n print(b + 100) }\n f()",
        "let f = fn(x: u8) => x + 100\n print(f(200))",
        "let f = fn(x) -> u8 => x\n print(f(200))",
        "let (a, b): (u8, int) = (200, 1)\n print(a + b)",
        "if true { let b: u8 = 200\n print(b + 100) }",
        "print(u8(200))",
        "print(18446744073709551615)",
    ] {
        srcs.push(format!("fn main() {{ {main} }}"));
    }
    for prog in [
        "fn f(a: u8) { print(a) }\nfn main() { f(200) }",
        "fn f() -> u8 { return 200 }\nfn main() { print(f()) }",
        "fn f() -> Result<u8, string> { return Ok(200) }\nfn main() { print(f()) }",
        "fn f(r: Result<f32, string>) { print(r) }\nfn main() { f(Ok(0.1)) }",
        "struct P { r: u8 }\nfn main() { let p = P { r: 200 }\n print(p.r) }",
        "struct P { r: list<f32> }\nfn main() { let p = P { r: [0.1] }\n print(p.r) }",
        "struct P { n: int }\nimpl P { fn f(self, a: u8) -> int { return 1 } }\nfn main() { let p = P { n: 1 }\n print(p.f(2)) }",
        "enum E { A(u8), B }\nfn main() { let e = A(200)\n match e { A(x) => print(x), B => print(0) } }",
    ] {
        srcs.push(prog.to_string());
    }
    for src in &srcs {
        assert!(to_mir(src).has_unsupported(), "devia cair no interpretador:\n{src}");
    }
    // `i64` e `f64` são o `int` e o `float`: continuam a compilar.
    for src in [
        "fn main() { let a: i64 = 200\n let b: f64 = 0.5\n print(a + a)\n print(b) }",
        "enum E { A(int), B }\nfn main() { let e = A(200)\n match e { A(x) => print(x), B => print(0) } }",
    ] {
        assert!(!to_mir(src).has_unsupported(), "devia compilar:\n{src}");
    }
}

/// Getters/setters (`@property`) não têm caminho nativo: o programa inteiro tem de cair
/// no interpretador, em vez de baixar `c.area` como um acesso a um campo que não existe.
#[test]
fn propriedades_forcam_fallback_para_o_interpretador() {
    let src = "struct C { r: int }\nimpl C {\n@property\nfn d(self) -> int { return self.r * 2 }\n}\nfn main() -> int { let c = C { r: 3 }\nreturn c.d }\n";
    assert!(to_mir(src).has_unsupported());
    let plain = "struct C { r: int }\nimpl C {\nfn d(self) -> int { return self.r * 2 }\n}\nfn main() -> int { let c = C { r: 3 }\nreturn c.d() }\n";
    assert!(!to_mir(plain).has_unsupported(), "sem propriedades, o mesmo programa compila");
}

/// Argumentos nomeados que o lowering não sabe ligar como o interpretador caem no interpretador
/// (antes eram passados pela ordem da fonte, ignorando os nomes).
#[test]
fn argumentos_nomeados_nao_resolvidos_forcam_fallback() {
    // Um nome dado duas vezes, `f(a: 1, a: 2)`, já não chega aqui: é E0581 no parser.
    for src in [
        "fn f(a: int) -> int { return a }\nfn main() -> int { return f(b: 1) }\n",
        "fn f(a: int, b: int) -> int { return a }\nfn main() -> int { return f(a: 1) }\n",
        "fn um() -> int { return 1 }\nfn f(a: int, b: int) -> int { return a - b }\nfn main() -> int { return f(b: um(), a: um() + 1) }\n",
    ] {
        assert!(to_mir(src).has_unsupported(), "devia cair no interpretador: {src}");
    }
}

/// AEP-0039 F4: uma função sem anotação de retorno cujos `return` o typeck provou baixa com
/// esse primitivo (antes: `Dynamic`, um `AyValue` em caixa).
#[test]
fn side_table_da_o_retorno_das_funcoes_sem_anotacao() {
    let src = "fn fact(n: int) { if n <= 1 { return 1 } return n * fact(n - 1) }\n\
               fn eco(s: string) { return s + \"!\" }\n\
               fn dyn_(x) { return x }\n\
               fn main() -> int { return fact(5) }\n";
    let mir = to_mir(src);
    let ret = |n: &str| mir.functions[mir.func_idx[n] as usize].ret.clone();
    assert_eq!(ret("fact"), ayize_compiler::mir::Ty::I64);
    assert_eq!(ret("eco"), ayize_compiler::mir::Ty::Str);
    assert_eq!(ret("dyn_"), ayize_compiler::mir::Ty::Dynamic);
    assert!(!mir.has_unsupported());
}

/// AEP-0039 F4: em nenhum programa do repositório (conformance, exemplos, benchmarks) o tipo que o
/// lowering dá a um `let` contradiz o facto certo da side-table do typeck.
#[test]
fn side_table_sem_divergencias_no_corpus() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in [
        "conformance",
        "conformance/neg",
        "examples",
        "examples/stdlib",
        "examples/tests",
        "../docs/language-engineering/benchmarks/az",
        "../docs/language-engineering/evidence/conc-probes",
    ] {
        if let Ok(rd) = std::fs::read_dir(root.join(dir)) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "az") {
                    files.push(p);
                }
            }
        }
    }
    assert!(files.len() > 100, "corpus pequeno demais: {}", files.len());
    let mut bad = Vec::new();
    for p in &files {
        let Ok(src) = std::fs::read_to_string(p) else { continue };
        let Ok(toks) = tokenize(&src) else { continue };
        let Ok(prog) = Parser::new(toks).with_src(&src).parse_program() else { continue };
        for d in lower_to_mir(&prog).type_divergences {
            bad.push(format!("{}: {d}", p.display()));
        }
    }
    assert!(bad.is_empty(), "divergências typeck × lowering:\n{}", bad.join("\n"));
}

/// Um `decimal` (AEP-0074) em qualquer sítio do programa manda-o para o interpretador: aqui o literal já seria um
/// `float`, e a conta deixava de ser exacta sem ninguém dar por isso.
#[test]
fn um_decimal_nunca_passa_por_float() {
    for src in [
        "fn main() { let a: decimal = 1.10 print(a) }",
        "fn main() { let xs: list<decimal> = [0.1, 0.2] print(xs.sum()) }",
        "fn main() { let o: ?decimal = 0.10 print(o) }",
        "fn main() { let m: map<string, decimal> = {\"a\": 0.10} print(m) }",
        "fn main() { let mut t: decimal = 0 t += 0.10 print(t) }",
        "fn f(x: decimal) -> decimal { return x * 0.1 } fn main() { print(f(0.10)) }",
        "fn f() -> Result<decimal, string> { return Ok(0.10) } fn main() { print(f()) }",
        "struct P { v: decimal } fn main() { print(P { v: 0.10 }.v) }",
        "fn main() { print(\"1.10\".to_decimal()) }",
        "fn main() { print(10.to_decimal() / 4) }",
        "fn main() { print(2.5.to_decimal(dp: 2)) }",
    ] {
        assert!(to_mir(src).has_unsupported(), "devia cair no interpretador: {src}");
    }
}
