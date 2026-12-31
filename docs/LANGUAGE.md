# A linguagem Ayize — referência

Do básico ao avançado. Todos os exemplos correm com `ayize run`. Para a teoria de
*como* cada peça é implementada, ver o curso em [`../partes/`](../partes/).

- [Programa mínimo](#programa-mínimo)
- [Comentários](#comentários)
- [Valores e tipos](#valores-e-tipos)
- [Variáveis](#variáveis)
- [Operadores](#operadores)
- [Strings e interpolação](#strings-e-interpolação)
- [Coleções](#coleções)
- [Controlo de fluxo](#controlo-de-fluxo)
- [Funções](#funções)
- [Structs e métodos](#structs-e-métodos)
- [Contratos](#contratos)
- [Tipos-soma (enum)](#tipos-soma-enum)
- [Erros como valores](#erros-como-valores)
- [Concorrência](#concorrência)
- [Destructuring](#destructuring)
- [defer](#defer)
- [Módulos](#módulos)
- [Tensores e o operador `@`](#tensores-e-o-operador-)
- [Argumentos nomeados](#argumentos-nomeados)
- [Expressões AI-nativas](#expressões-ai-nativas)
- [Tipos](#tipos)
- [REPL](#repl)
- [Testes](#testes)

## Programa mínimo

A execução começa em `fn main()`.

```ayize
fn main() {
    print("Olá, Ayize!")
}
```

`print` é um *builtin* (sempre disponível, sem `import`).

## Comentários

```ayize
// comentário de linha
/// doc-comment (documenta a declaração seguinte)
```

## Separação de statements

Os statements separam-se por **nova linha** — não é preciso `;`. O ponto-e-vírgula é,
ainda assim, um separador/terminador **opcional**: podes pôr vários statements na mesma
linha (`a = a + 1; b = b + 1`), terminar um statement com `;`, ou tê-lo a mais — é sempre
um no-op. Útil para quem cola código habituado a `;`.

```ayize
fn main() {
    let mut a = 0; a = a + 1   // dois statements, uma linha
    print(a);                  // ; final opcional
}
```

## Valores e tipos

| Tipo | Exemplos | Notas |
|---|---|---|
| `int` | `42`, `-7` | inteiro de 64 bits, aritmética **verificada** (overflow → `E0521`) |
| `float` | `3.14`, `0.001` | vírgula flutuante de 64 bits |
| `i8` `i16` `i32`, `u8` `u16` `u32` `u64` | `let x: u8 = 200` | inteiros de tamanho fixo, também verificados |
| `f32` | `let p: f32 = 0.5` | vírgula flutuante de 32 bits |
| `decimal` | `let p: decimal = 19.90` | número exacto de base 10, com 28 algarismos |
| `bool` | `true`, `false` | |
| `string` | `"olá"` | suporta interpolação `${...}` e escapes `\n \t \" \\` |
| `nil` | `nil` | valor de um opcional ausente (`?T`); só se usa via `if let` |
| `list [T]` | `[1, 2, 3]` | lista homogénea, indexável, iterável |
| tuplo | `(1, "a", true)` | heterogéneo, tamanho fixo |
| map | `{ "k": "v" }` | chaves string, ordem de inserção preservada |
| `type` | `User { ... }` | struct com campos e métodos |

### Números de tamanho fixo

Um literal toma o tipo do contexto (anotação, campo, parâmetro, o outro operando); sem contexto é
`int` ou `float`, e acima do máximo do `int` é `u64`. Dois tipos diferentes não se misturam numa conta:

```ayize
let a: u8 = 200
print(a + 50)               // 250
print(int(a) + 1000)        // 1200
print(u8.try_from(300))     // Err(...): não cabe
print(u8.wrapping(300))     // 44: fica com os 8 bits de baixo
print(a.wrapping_add(100))  // 44
print(u16(443).to_be())     // b"\x01\xbb": os bytes, com o de maior peso primeiro (`to_le` inverte)
print(u16.from_be(b"\x01\xbb", at: 0))  // 443
print(a.mul_mod(a, 251))    // 91: módulo 251, sem passar do limite (`add_mod`, `sub_mod`, `pow_mod`)
print(a.rotate_left(1), a.count_ones(), a.leading_zeros(), a.trailing_zeros())  // 145 3 0 3
```

`u8(300)` e `a + 100` são o erro `E0521`. Aliases: `i64`/`isize` = `int`, `f64` = `float`,
`byte` = `u8`, `uint`/`usize` = `u64`. Operadores de bits, só em inteiros: `& | ^ ~ << >>`. Literais:
`0xFF`, `0o17`, `0b1010`, `1_000` e `'a'` (o mesmo que `"a"`; `u32('a')` é o código dele).

Os extremos de um intervalo e quase toda a stdlib pedem `int` ou `float`: converte com `int(n)` ou
`float(x)`. O backend nativo ainda não compila estes tipos ([AEP-0043](aep/AEP-0043.md), F5).

### Números exactos: `decimal`

Para dinheiro e outras contas que têm de bater certo ([AEP-0074](aep/AEP-0074.md)). O literal lê-se do texto,
sem passar por `float`:

```ayize
let price: decimal = 19.90
print(price * 3)                                  // 59.70
print(price.mul(0.14, dp: 2, mode: "half_up"))    // 2.79
print("19.90".to_decimal()?)                      // 19.90
```

`+`, `-` e `*` são exactos, ou dão o erro `E0640` se o resultado não couber em 28 algarismos. `/` arredonda
(`half_even`) à última casa que cabe; `mul`, `div`, `pow` e `round` arredondam onde se pedir, com `dp:`. Mistura-se
com inteiros; com um `float` é o erro `E0510`, até no `==`. Ainda não entra em JSON, SQL, CSV ou `Frame`, nem
compila para nativo.

## Variáveis

`let` declara um nome que não se reatribui (`E0434`); `let mut` permite reatribuir. A
protecção é da ligação, não do valor: com `let xs = [1]`, `xs.push(2)` é permitido, e com
`let p = P { x: 0 }`, `p.x = 1` também.

```ayize
let x = 10
let mut total = 0
total = total + x        // ok (mut)
let nome: string = "Ana" // anotação de tipo opcional
```

Reatribuir a um nome não declarado é um **erro** (`E0426`), não um no-op silencioso.

À imagem do Go, uma **variável local nunca usada é um erro de compilação**
(`E0431`) — `ayize run` e `ayize check` recusam-se a prosseguir. Isto vale para
`let`, variáveis de `for`, e ligações de `match`/`if let`. A escotilha de fuga é
o prefixo `_`: `let _x = ...` (ou `for _step in 0..10`) marca a ligação como
intencionalmente não usada. **Parâmetros** de funções/lambdas não usados são
tolerados (apenas um aviso), como em Go.

```ayize
let x = 1     // erro E0431: `x` nunca é usado
let _y = 1    // ok: prefixo `_` = intencionalmente não usado
```

Do mesmo modo, um `import` nunca usado é um erro (`E0432`) — ver Módulos/Erros.

E uma **expressão cujo valor se perde** é um erro (`E0433`), como `x * 2 is not used`
em Go. A última expressão de um corpo é o seu valor num lambda, numa função com `->` e nos
ramos de um `if`/`match` usado como expressão. Numa função sem `->` perde-se. Só disparam expressões sem
efeitos (literais, nomes, aritmética, comparações, campos, índices, literais de
lista/mapa/struct); chamadas, `|>`, `&&`/`||`, `<-` e `?` nunca disparam.

```ayize
fn f(x: int) { x * 2 }              // erro E0433: o valor de `x * 2` nunca é usado
fn g(x: int) -> int { x * 2 }  // ok: devolve a última expressão
fn h(x: int) -> int => x * 2               // ok: a forma concisa
let k = fn(x: int) { x * 2 }        // ok: um lambda devolve-a sempre
```

Uma chamada em **posição de cauda** (o resultado dela é, sem mais nada, o da função) não gasta pilha, seja à
própria função, a outra, a um método ou a uma closure. É uma garantia nos três motores (AEP-0059):

```ayize
fn soma(n: int, acc: int) -> int {
    if n == 0 { acc } else { soma(n - 1, acc + n) }   // um milhão de passos, pilha constante
}
```

## Operadores

```text
aritméticos   + - * / %   ** (potência)
comparação    == != < > <= >=
lógicos       && ||  ! (not)   (&& e || curto-circuitam)
atribuição    =   += -= *= /= %=   (composta: x += e ≡ x = x + e)
pipe          |>          (encadeia: x |> f |> g)
tensor        @           (multiplicação de matrizes — ver Tensores)
propagação    ?           (sufixo, em Result — ver Erros)
```

Duas strings comparam-se com `<`, `<=`, `>` e `>=` por ponto de código, a mesma ordem do `sort`: `"Z" < "a"` e
`"z" < "é"` são verdade. Não depende da língua.

`&&` e `||` **curto-circuitam**, como em qualquer linguagem mainstream: o lado
direito só é avaliado quando o esquerdo não decide o resultado.

- `a && b`: avalia `a`; se `a` for `false`, o resultado é `false` e **`b` não é
  avaliado**.
- `a || b`: avalia `a`; se `a` for `true`, o resultado é `true` e **`b` não é
  avaliado**.

Isto torna os guardas seguros — `b` pode depender de `a`:

```ayize
if x != 0 && 10 / x > 1 { ... }   // x == 0 ⇒ `10 / x` nunca corre (sem erro)
```

Ambos os operandos têm de ser `bool`. A semântica é idêntica nos três motores
(interpretador, MIR e JIT).

## Strings e interpolação

`${expr}` avalia a expressão e converte para texto. Aspas e chamadas funcionam
dentro de `${...}`, que leva **uma** expressão: `"${x y}"` é erro de sintaxe. Ainda não há
especificações de formato, e `"${x:.2f}"` é erro em vez de ignorar o `:.2f` (o
[AEP-0048](aep/AEP-0048.md) propõe-nas):

```ayize
let m = { "lang": "Ayize" }
fn saud(n: string) -> string { return "olá, ${n}" }

fn main() {
    let v = 1
    print("map: ${m["lang"]} v${v}")   // map: Ayize v1
    print("call: ${saud("mundo")}")    // call: olá, mundo
}
```

Métodos de string: `upper`/`lower`/`trim`, `contains`/`starts_with`/`ends_with`,
`replace(de, para)`, `split(sep)` → lista, `chars()` → lista, e `to_int()`/`to_float()`
que devolvem um **Result** (parse seguro, compõe com `?`). Listas têm `join(sep)` → string:

```ayize
let s = "a,b,c".split(",").map(fn(x) => x.upper()).join("-")   // "A-B-C"
let n = unwrap_or("42".to_int(), 0)                            // 42  ("x".to_int() → Err)
```

## Coleções

```ayize
let xs = [10, 20, 30]
print("${xs[1]}")          // 20  (indexação; xs[-1] = último = 30)
print("${"ayize"[0]}")     // a   (strings também se indexam, por carácter)
print("${3 in xs}")        // true (operador `in`: pertença em lista/string/mapa)
for x in xs { print("${x}") }

let par = (1, "um")        // tuplo
let mapa = { "a": 1, "b": 2 }
print("${mapa["a"]}")      // 1
print("${mapa.keys()}")    // [a, b]   (também .values(), .contains(k), .get(k), .get(k, omissão))

let s = set{1, 2, 2, 3}    // conjunto (elementos únicos; a keyword `set` desambigua do mapa)
print("${2 in s}")         // true     (.add(x)/.remove(x)/.contains(x)/.len()/.union/.inter/.diff)
```

Atribuição por índice muta a coleção: `xs[i] = v` (lista, índice válido) e `m[k] = v`
(mapa, insere se nova). Funciona com atribuição composta:

```ayize
let mut m = { "a": 1 }
m["a"] += 1                 // 2   (lê e escreve)
m["b"] = 9                  // insere a chave nova
let mut xs = [10, 20, 30]
xs[1] = 99                  // [10, 99, 30]
```

Mais métodos de string: `index_of(sub)`/`rfind(sub)` (−1 se ausente), `count(sub)`,
`repeat(n)`, `slice(start, end)` (por caracteres; `start > end` é erro), `trim`/`trim_start`/`trim_end`,
`upper`/`lower`/`capitalize`, `pad_start(w, [ch])`/`pad_end(...)`, `lines()`, `reverse()`,
`is_empty()`, `chars()`/`bytes()`, `split`/`replace`/`contains`/`starts_with`/`ends_with`,
`to_int()`/`to_float()` (→ Result).

`str(x)` converte qualquer valor na sua string de display; `s.to_bytes()` dá os bytes UTF-8 (tipo
`bytes`); `bytes(s)` e `s.bytes()` dão-nos numa lista de inteiros, com o aviso `W0028`.

**Bytes** — `b"GET\r\n\xff"` é um valor do tipo `bytes`: imutável e compacto (só ASCII e escapes no
literal; sem interpolação). `b[i]` → `int`; `b[a..c]` → fatia sem cópia (E0502 fora dos limites);
`+`, `==`, `<`, `in`, `for x in b`. Métodos: `len()`, `is_empty()`, `slice(a, c)` (satura), `copy()`,
`contains`/`index_of`/`starts_with`/`ends_with` (de `bytes` ou de um `int`), `to_str()` → `Result`
(UTF-8 estrito), `to_list()`, `hex()`, `base64()`. `s.to_bytes()` converte uma string.

`len(x)` (ou `x.len()`) dá o tamanho de uma lista, string, tuplo ou mapa. Listas têm
métodos que mutam/consultam:

```ayize
let mut xs = []
for i in 0..3 { xs.push(i * i) }   // [0, 1, 4]   (push muta a lista)
print("${len(xs)}")                 // 3
print("${xs.contains(4)}")          // true
print("${xs.get(9)}")               // nil  (get: acesso seguro, nil fora dos limites)
let ultimo = xs.pop()               // 4   (remove e devolve; nil se vazia)
```

Mais métodos de lista (os transformadores devolvem uma **nova** lista — encadeáveis):
`map(f)`, `filter(f)`, `reduce(f, init)`, `find(f)`, `position(f)`, `sort()`, `sort_by(f)`,
`sort_desc()`, `reverse()`, `unique()`, `flatten()`, `flat_map(f)`, `try_map(f)` (`f` devolve
`Result`; pára no primeiro `Err`), `group_by(f)` (pares `(chave, elementos)`), `partition(f)`, `zip(other)`,
`enumerate()`, `slice(a, b)`/`take(n)`/`drop(n)`, `index_of(v)`/`count(v)`, `contains(v)`,
`is_empty()`, `sum()`/`min()`/`max()`/`mean()`, `join(sep)`. Mutam: `push`/`pop`/`insert(i, v)`/
`remove_at(i)`/`extend(other)`/`clear()`.

`sort()` e `sort_desc()` ordenam uma lista só de números, só de strings ou só de `bytes`, e as chaves
de `sort_by(f)` seguem a mesma regra; o resto (misturas, tuplos, booleanos, `nil`) dá `E0546`.

```ayize
let r = [5, 3, 8, 1].filter(fn(x) => x > 2).sort().reverse()   // [8, 5, 3]
print("${[1, 2, 3, 4].sum()}")                                  // 10
let pessoas: list<map<string, dyn>> = [{"n": "Bo", "idade": 20}, {"n": "Ana", "idade": 30}]
let mais_novo = pessoas.sort_by(fn(p) => p["idade"]).first()    // {n: Bo, …}
for (i, x) in ["a", "b"].enumerate() { print("${i}: ${x}") }    // 0: a / 1: b
```

**Sem mudar o original:** `xs + ys`, `xs.with(i, v)`, `xs.without(i)`, `xs[a..b]`, `m.with(k, v)`,
`m.without(k)`, `m.with_all(outro)`, `s.with(v)`, `s.without(v)`, `P { ..p, x: 1 }` e
`{k: v for (k, v) in m}` dão um valor novo. Só se copia se mais alguém vir o valor antigo, por isso
`acc = acc + [x]` num ciclo é linear. `ayize run --profile` mostra as linhas que mais copiam.

Mapas: `keys()`, `values()`, `entries()` (lista de tuplos), `get(k)`, `contains(k)`,
`remove(k)`, `merge(other)`, `is_empty()`.

## Controlo de fluxo

```ayize
if n < 0 {
    print("neg")
} else if n == 0 {
    print("zero")
} else {
    print("pos")
}

// if let: desempacota um opcional (?T) com segurança — a única forma de o usar
if let v = talvez_valor() {
    print("tinha ${v}")
}

for x in xs { ... }            // itera uma lista
for i in 0..n { ... }          // intervalo [0, n)  (e 0..=n inclui n)
for (a, b) in pares { ... }    // destructuring de tuplos/pares
for (k, v) in mapa { ... }     // itera um mapa como pares (chave, valor)
while cond { ... }             // repete enquanto verdadeiro
loop { ... break }             // repete para sempre; sai com break
// break / continue só dentro de ciclos (senão E0451)

// match: despacha pelo valor. Padrões: literais (int/string/bool), `_` (curinga),
// ou um nome (liga o valor). Sem braço a casar é erro E0547 (usa `_`).
match n {
    0 => print("zero"),
    1 => print("um"),
    x => print("outro: ${x}"),   // `x` liga o valor
}
```

`if` e `match` também são **expressões** — produzem um valor (o da última expressão de
cada ramo). Útil para inicializações sem variável mutável:

```ayize
let sinal = if n > 0 { "pos" } else if n < 0 { "neg" } else { "zero" }
let area  = match forma {
    Circle(r)  => 3.14159 * r * r
    Rect(w, h) => w * h
    Empty      => 0.0
}
// um ramo pode ter statements antes do valor final:
let y = if pronto { let t = calcula()  t + 1 } else { 0 }
```

Num ramo usado como expressão **não** se pode `return`/`break`/`continue` (erro
`E0580`); para isso, usa `if`/`match` como statement.

## Funções

```ayize
fn soma(a: int, b: int) -> int { return a + b }
fn mostra(n: int) { print(n) }          // sem `->`: não devolve nada
```

Cada parâmetro tem um tipo (`E0626`). Se uma função declara tipo de retorno, **todos os caminhos têm de retornar**
(senão `E0317`, em compile time).

### Funções anónimas (closures)

`fn(params) => expr` (forma concisa) ou `fn(params) { ... }` (bloco; o valor é a última expressão) é um
**valor**: captura o ambiente onde é criada e pode ser passada, devolvida ou guardada.
Pode ter anotações, `fn(x: int) -> int => x + 1`, verificadas em cada chamada como as de uma
função com nome. O seu tipo escreve-se `fn(int) -> int`.

Uma `fn nome(...)` declarada dentro de outra função é também uma closure, e pode chamar-se a si
própria. Um método sem parênteses é um valor: `p.norma` tem o `p` ligado, `Ponto.norma` recebe-o.

```ayize
let base = 100
let soma = fn(x) => x + base          // captura `base`
print("${soma(5)}")                    // 105

// ordem superior: map/filter recebem uma função
let r = [1, 2, 3, 4, 5]
    .filter(fn(x) => x % 2 == 0)
    .map(fn(x) => x * x)
print("${r}")                          // [4, 16]
```

### Funções puras (`@pure`)

`@pure` antes de um `fn` promete que a função só calcula: o resultado depende só dos argumentos, e chamá-la não
muda mais nada. A promessa é verificada antes de correr, no `check` e no `run`; se não se cumprir, o erro é o
`E0623`, com o caminho até à operação impura.

```ayize
@pure
fn total(precos: [float]) -> float => precos.sum()
```

Uma função pura não escreve, não lê ficheiros, relógio ou canais, não sorteia números e não altera uma lista, um
mapa ou um campo. Pode religar uma `let mut` sua. Uma função que recebe outra é tão pura como a que recebe.
`@file:pure`, no topo, vale para todas as funções do ficheiro. A marca é opcional.

## Structs e métodos

```ayize
struct Conta {
    owner: string
    balance: int
}

impl Conta {
    /// Deposita e devolve o novo saldo.
    fn deposit(self, amount: int) -> int {
        self.balance = self.balance + amount
        return self.balance
    }
}

fn main() -> int {
    let a = Conta { owner: "Ana", balance: 100 }
    a.deposit(50)
    return a.deposit(25)   // 175
}
```

## Contratos

Interfaces estruturais (estilo Go). `: Stringer` pede ao compilador para
**verificar** a conformância (`E0560` se faltar um método).

```ayize
contract Stringer {
    fn to_string(self) -> string
}

struct User {
    name: string
}

impl User {
    fn to_string(self) -> string { return self.name }
}

impl Stringer for User {}
```

Satisfazer um contrato é ter os métodos dele, com o mesmo número de argumentos: não é preciso declará-lo. Os
valores da biblioteca também servem (`contract Medivel { fn len(self) -> int }` aceita uma lista).

O contrato pode ser de outro módulo: `impl lib.Stringer for User`, `x: lib.Stringer`, `fn f<T: lib.Stringer>(x: T)`.
O mesmo para structs e enums. Os tipos da biblioteca não levam nome de módulo (`TcpStream`).

## Tipos-soma (enum)

Um `enum` é um tipo cujo valor é **uma de várias variantes**, cada uma com (ou sem)
campos. As variantes constroem-se pelo nome e destruturam-se com `match`.

```ayize
enum Shape {
    Circle(float),
    Rect(float, float),
    Empty
}

fn area(s: Shape) -> float {
    match s {
        Circle(r)  => { return 3.14159 * r * r }
        Rect(w, h) => { return w * h }   // liga w e h aos campos
        Empty      => { return 0.0 }     // variante nulária
    }
}

fn main() -> float {
    return area(Rect(3.0, 4.0))   // 12
}
```

Os padrões de construtor também funcionam com o `Result` embutido — `Ok(v)` e `Err(e)`
destruturam-se diretamente:

```ayize
match parse(linha) {
    Ok(n)  => print("ok: ${n}"),
    Err(e) => print("erro: ${e}"),
}
```

Convenção: variantes/construtores são **PascalCase** (`Circle`, `Empty`); um nome
**snake_case** num padrão é uma ligação. Se nenhum braço casar (e não houver `_`),
é erro (`E0547`) — nunca um resultado errado em silêncio.

Há também padrões de tuplo, lista com resto, struct, `nil`, alternativa (`|`) e guardas (`if`):

```ayize
match (a, b) {
    ([], ys) => ys,
    ([x, ..], [y, ..]) if x == y => [x],
    (_, [_, ..resto]) => resto,
    _ => [],
}
let Ponto { x, .. } = p                     // também em parâmetros, `for` e compreensões
pares.map(fn((k, v)) => "${k}=${v}")
```

Com o tipo do alvo conhecido, um caso por cobrir é erro (`E0627`).

## Erros como valores

Não há exceções. Um `Result` é `Ok(v)` ou `Err(e)`. O operador sufixo `?`
desempacota um `Ok` ou **propaga** o `Err` para o chamador.

```ayize
fn parse_port(s: int) -> Result<int, string> {
    if s < 0 { return Err("porta negativa") }
    return Ok(s)
}

fn setup(p: int) -> Result<int, string> {
    let port = parse_port(p)?     // se Err, setup retorna esse Err já
    return Ok(port + 1)
}

fn main() -> int {
    return unwrap_or(setup(8080), 0 - 1)   // 8081
}
```

Builtins de erro: `Ok`, `Err`, `is_ok`, `is_err`, `unwrap_or`, `assert`, `assert_eq`, `assert_ne`,
`assert_err`, `assert_close`. Métodos de `Result`: `map(f)`, `and_then(f)`, `map_err(f)`, `is_ok()`, `is_err()`, `unwrap_or(d)`.

## Concorrência

A Ayize tem concorrência **CSP** (estilo Go) na linguagem, com um escalonador
**cooperativo e determinista**: só uma tarefa corre de cada vez e a ordem é
reprodutível. Pelos canais viajam **dados** (não memória partilhada) — *"share by
communicating"*.

- `chan()` / `chan(n)` — cria um canal (opcionalmente com buffer `n`).
- `spawn f(args)` — corre a função de topo `f` numa tarefa concorrente. `spawn m.f(args)` corre a de um
  módulo `.az` importado.
- `c <- v` — envia `v` para o canal `c` (bloqueia se cheio).
- `<- c` — recebe do canal `c` (bloqueia até haver valor; `nil` se fechado).
- `close(c)` — fecha o canal.
- `for v in c` — itera o canal como um **stream**, até fechar.

```ayize
fn produtor(c: chan<int>, n: int) {
    for i in 0..n { c <- i * i }
    close(c)
}

fn main() -> int {
    let c = chan(2)
    spawn produtor(c, 5)
    let mut soma = 0
    for v in c { soma += v }    // stream até fechar
    return soma                  // 0+1+4+9+16 = 30
}
```

`select` espera pelo **primeiro canal pronto** (escolha determinista, pela ordem dos
casos). Com `default`, não bloqueia (sondagem):

```ayize
select {
    case v = <- a:  print("a: ${v}"),
    case b <- x:    print("enviei para b"),
    default:        print("nada pronto"),
}
```

Dados, structs e canais atravessam um canal; uma função é erro (`E0571`). Um struct com um socket ou um ponteiro
dentro muda de dono (ver [CONCURRENCY.md](CONCURRENCY.md#o-que-pode-atravessar-um-canal)). Um *deadlock* (todas as tarefas
bloqueadas) é detetado e reportado (`E0576`), nunca pendura.

### Paralelismo real: `spawn go`

`spawn f()` é **concorrência cooperativa** (CSP determinista, um núcleo de cada vez).
Para **paralelismo real** (vários núcleos ao mesmo tempo, estilo Go), use **`spawn go`**:

- `spawn go f(args)` — corre `f` numa **OS-thread real** (M:N, escalonada pelo SO) e
  devolve uma **`Task`**. A função é **isolada**: as variáveis livres que captura são
  copiadas por *snapshot* (não partilha `Rc` com a thread-mãe — o modelo *"share by
  communicating"*). A comunicação faz-se por `queue`/sockets.
- `t.wait()` — bloqueia, junta a tarefa e devolve o seu resultado (ou propaga o erro).
- `t.done()` — `true` se já terminou (não bloqueia).

```ayize
fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}

fn main() -> int {
    let a = spawn go fib(30)        // corre em paralelo...
    let b = spawn go fib(31)        // ...com esta
    return a.wait() + b.wait()      // 832040 + 1346269
}
```

`spawn go f()` é açúcar para `parallel.go(fn() => f())` (não precisa de `import`). Os
*workers* têm a mesma profundidade de recursão da thread principal, e funções recursivas
(incl. mutuamente recursivas) são capturadas corretamente.

### Uma superfície CSP, dois backends

Os operadores de comunicação são **os mesmos** nos dois backends. A diferença está só no
backend (e no determinismo): um `chan` é cooperativo e determinista; uma `queue` (de
`import queue`) é o canal do paralelismo real M:N. Uma `queue` aceita exatamente os
operadores de um canal:

- `q <- v` — envia (igual a `c <- v`; erro se a fila estiver fechada).
- `<- q` — recebe, bloqueando (igual a `<- c`; `nil` se fechada e vazia).
- `close(q)` — fecha a fila.
- `for v in q` — faz *stream* da fila até fechar (igual a `for v in c`).

```ayize
import queue

fn produz(q: Queue, n: int) {
    for i in 0..n { q <- i * i }    // mesmos operadores de um canal...
    close(q)
}

fn main() -> int {
    let q = queue.new()
    let t = spawn go produz(q, 5)   // ...mas o produtor corre em PARALELO (OS-thread)
    let mut soma = 0
    for v in q { soma += v }        // a main consome em stream (cooperativa)
    t.wait()
    return soma                      // 30
}
```

Além dos operadores, a `queue` mantém os métodos `q.push(item, prio)` (com prioridade),
`q.try_pop()` (não-bloqueante), `q.peek()`, `q.len()`, `q.is_closed()`.

**Diferença irredutível (intencional):** um `chan` **não** atravessa a fronteira M:N. O
determinismo do `chan` assenta em "uma tarefa de cada vez" (token do escalonador
cooperativo); uma thread M:N corre verdadeiramente em paralelo, fora desse token, e ficaria
invisível à deteção de deadlock e à ordem reprodutível. Por isso a comunicação com `spawn
go` usa a `queue` (registo global *thread-safe*), e o `select` é exclusivo do `chan` (para
sondar uma `queue` sem bloquear usa-se `q.try_pop()`).

## Destructuring

Desempacota um tuplo ou lista em vários nomes (a aridade tem de bater, senão
`E0552`):

```ayize
fn minmax(xs: list<int>) -> (int, int) { ... return (lo, hi) }

let (lo, hi) = minmax([3, 1, 4])
let (a, b, c) = [10, 20, 30]
```

## defer

Adia uma expressão para o fim do bloco (ordem LIFO; corre mesmo em erro).

```ayize
fn main() {
    defer print("fecho")
    print("trabalho")
}   // imprime "trabalho" depois "fecho"
```

## Módulos

```ayize
import json        // módulo da stdlib → usa-se por json.parse(...)
import utils       // ficheiro local utils.az → usa-se por utils.fn(...)

fn main() {
    let d = json.parse("{\"n\": 1}")?   // parse devolve Result; `?` desempacota
    print("${d["n"]}")
}
```

Um tipo é o do ficheiro que o declara (`utils.P`, num módulo): dois módulos podem declarar um `P` cada um, e são
tipos diferentes. Vale para `struct`, `type` e `enum`.

De fora, escreve-se com o nome do módulo: `fn f(p: lib.P)`, `lib.P { x: 1 }`, `lib.Tom(4)`, `impl lib.Fala for Q`,
`fn g<T: lib.Fala>(x: T)`. Num `match`, `Tom(n)` é a variante deste ficheiro e `lib.Tom(n)` a de `lib`. Um campo
`_x` só se usa no módulo que o declara (`E0557`), e só esse módulo dá métodos aos seus tipos. Os tipos da biblioteca
não têm prefixo: `Frame`, e não `data.Frame`.

Módulos da stdlib (catálogo completo, com cada função e método, em
[`MODULES.md`](MODULES.md) — a referência canónica). Por domínio:

- **Núcleo/sistema:** `math`, `stats`, `random`, `crypto`, `uuid`, `hash`, `encoding`,
  `time`, `regex`, `complex`, `text`, `collections`, `vec`, `sample`.
- **Ficheiros/dados/config:** `io`, `fs`, `path`, `os`, `flags`, `csv`, `json`, `toml`,
  `yaml`, `log`, `error`, `context`.
- **Bases de dados (sem driver externo):** `sql` (SQLite leitura+escrita+SELECT,
  PostgreSQL, MySQL/MariaDB — todos com auth/TLS). Os três clientes partilham os **mesmos
  verbos**: `query(sql [, params])` → `list[map]`, `rows(sql [, params])` → `list[list]`,
  `exec(sql [, params])` → `int`, `close()`. Para o SQLite, `read_table(name)` despeja uma
  tabela inteira e `tables()`/`columns(t)` fazem introspeção. Os parâmetros usam a sintaxe
  nativa de cada backend (`?` no SQLite/MySQL, `$1` no Postgres) e são ligados de forma
  **segura** (à prova de injeção).
- **Rede:** `net`, `http`, `chat`.
- **Concorrência:** `parallel` (`parallel.map`/`parallel.go`), `queue`, `retry`.
- **Tensores/dados analíticos:** `linalg`, `data`/`frame` (`data.from_rows(list[map])`
  faz a ponte SQL→Frame; `data.from_cols`, `data.frame`, `data.column`;
  `frame.to_rows`/`to_csv`/`to_json` exportam), `dataset`, `image`, `sci`.
- **LLMs/treino:** `nn`, `gpt`, `llama`, `tokenizer`, `bpe`, `spm`, `quant`, `kvcache`.
- **Formatos/interop de modelos:** `gguf`, `onnx`, `dlpack`.
- **Escala/distribuído:** `dist`, `zero`, `vllm`.

`math` traz `sqrt`/`exp`/`ln`/`log10`/`sin`/`cos`/`tan`, `floor`/`ceil`/`round` (→ int),
`abs` (preserva int/float), `pow(b, e)`, `min`/`max`. (`**` já é o operador de potência.)
Exemplos em [`../ayize-lang/examples/stdlib/`](../ayize-lang/examples/stdlib/).

## Tensores e o operador `@`

`@` é multiplicação de matrizes. Com formas anotadas, a compatibilidade é
verificada em compile time (`E0513` em *shape mismatch*).

```ayize
import linalg

fn main() {
    // matrix(linhas, colunas, [valores em row-major]) — devolve Result
    let a = linalg.matrix(2, 2, [1.0, 2.0, 3.0, 4.0])?
    let b = linalg.matrix(2, 2, [5.0, 6.0, 7.0, 8.0])?
    let c = a @ b
    print("${c.to_list()}")     // [19, 22, 43, 50]
}
```

## Argumentos nomeados

Qualquer chamada de função, método ou construtor aceita `label: valor` em vez de
posição. Os nomes tornam o código auto-documentado e eliminam a ambiguidade em APIs
com muitos parâmetros numéricos.

```ayize
// Sem nomes — opaco: qual é vocab? qual é heads?
let m = gpt.new(4, 16, 3, 32, 2, 42)

// Com nomes — legível como uma configuração declarativa
let base = gpt.model(
    vocab_size:    4,
    seq_len:       3,
    embedding_dim: 16,
    hidden_dim:    32,
    heads:         2,
    layers:        2
)
```

Podem misturar-se posicionais e nomeados na mesma chamada — os posicionais vêm
primeiro, os nomeados a seguir:

```ayize
// posicional + nomeado
gen.generate("Explain LoRA", max_tokens: 200, temperature: 0.7)
```

Para funções definidas em Ayize, os args nomeados ligam-se pelo nome do parâmetro.
Para funções nativas da stdlib, são recolhidos num map e acessíveis via
`extract_kwargs` — garantindo compatibilidade total com a API posicional existente.

## Expressões AI-nativas

Ayize trata IA como um conceito de primeira classe da linguagem — assim como SQL
tem `SELECT`/`INSERT`/`UPDATE` como construtos da linguagem (não chamadas de
método), Ayize tem `train`, `infer` e `embed`.

### `train` — treinar um modelo

```ayize
import gpt
import data

fn main() {
    let ds = data.dataset([
        data.example(input: [0, 2, 2], label: 0),
        data.example(input: [0, 3, 2], label: 0),
        data.example(input: [1, 2, 2], label: 1),
        data.example(input: [1, 3, 2], label: 1),
    ])

    let base = gpt.model(
        vocab_size: 4, seq_len: 3, embedding_dim: 16,
        hidden_dim: 32, heads: 2, layers: 2
    )
    let clf = base.classifier(num_classes: 2)

    // train é um construto da linguagem, não uma chamada de método.
    // Devolve um TrainResult tipado — sem r["accuracy"].
    let result = train clf {
        data:   ds,
        epochs: 400,
        lr:     0.02
    }

    print("accuracy = ${result.accuracy}")
    print("loss     = ${result.loss}")
}
```

O bloco `{ ... }` é uma **configuração de treino** — não um mapa nem um struct
literal, mas um construto dedicado da linguagem. O compilador/formatter produz a
forma canónica com `ayize fmt`. O treino parte dos pesos que o modelo já tem.

| Chave | O que é | Por omissão |
|---|---|---|
| `data` | os dados de treino | obrigatória |
| `epochs` | voltas completas aos dados | uma de `epochs` e `steps`, e só uma |
| `steps` | passos do optimizador | idem |
| `lr` | taxa de aprendizagem, finita e > 0 | `0.01`; no classificador, `0.02` |
| `from` | outro modelo, de onde copiar os pesos antes de treinar | os pesos actuais |
| `method` | `gpt.full()` ou `gpt.lora(rank:, alpha:, dropout:, seed:)` | o que o modelo tem activo |
| `val` | dados de validação, com a forma de `data`, medidos no fim | sem validação |
| `seed` | semente do acaso do treino (o *dropout*) | `1234` |

O tipo do modelo e a forma do primeiro elemento de `data` decidem o treino:

| Modelo | `data` | Treino | Passos por época |
|---|---|---|---|
| `Gpt`, `Llama` | lista de ids | próximo token | um por janela de `block_size + 1` tokens |
| `Gpt`, `Llama` | pares `(prompt, resposta)`, em ids | instruções: só a resposta conta na loss | 1 |
| `Classifier` | pares `(ids, rótulo)` | classificação | 1 |

Uma lista de pares pode ser um `data.dataset` de `data.example(input:, label:)`. O método com nomes,
`m.train(data: ..., epochs: ...)`, aceita as mesmas chaves.

Uma configuração inválida é erro antes do primeiro passo, e o modelo fica como estava. O `ayize check`
vê as chaves e os literais errados; com o tipo do modelo conhecido, vê também a forma dos dados escritos
no bloco e o `from:` de outro tipo. O resto é o mesmo erro, em execução.

#### Ajuste fino

`from:` copia os pesos de um modelo com a mesma arquitectura, que não muda. `gpt.lora(...)` congela os
pesos copiados e treina só os adaptadores:

```ayize
let r = train m {
    from:   base,
    method: gpt.lora(rank: 8, alpha: 16),
    data:   pares,      // [(prompt_ids, resposta_ids), ...]
    val:    pares_val,
    epochs: 3,
    lr:     2e-4
}
```

O LoRA existe no `Gpt` e no `Classifier` (onde a cabeça também treina), não no `Llama`. Não há ainda
forma de fundir os adaptadores nos pesos base.

`finetune m { ... }` é a grafia antiga do mesmo treino. Dá o aviso `W0030`, e `ayize fix` troca a
palavra ([AEP-0053](aep/AEP-0053.md)).

### `infer` — inferência nativa

```ayize
// `predict` num classificador, `generate` num gerador.
let pred   = infer clf on [1, 2, 2]
let tokens = infer gen on tok.encode("Explain transformers")
```

Um modelo com `predict` e `generate` é ambíguo (`E0630`), a não ser que o tipo declarado só prometa um:
`fn f(m: Predictor)`.

Funciona em pipelines com `|>` e em closures:

```ayize
let preds = inputs.map(fn(x) => infer clf on x)

// Pipeline completo: tokenizar → inferir → imprimir
texts |> fn(t) { tok.encode(t) } |> fn(ids) { infer clf on ids }
```

### `embed` — extração de embeddings

```ayize
let vec = embed emb on tok.encode("Ayize is AI-native")
print(vec.len())   // 16  (dimensão do modelo)
```

### Um modelo teu

`train`, `infer` e `embed` aceitam qualquer valor com os métodos certos
([AEP-0069](aep/AEP-0069.md)). Os contratos existem sem `import`:

| Contrato | Métodos |
|---|---|
| `Trainable` | `train(self, data, config)` |
| `Predictor` | `predict(self, input)` |
| `Generator` | `generate(self, prompt, max_tokens, temperature, seed)` |
| `Embedder` | `embed(self, input)` |
| `Persistent` | `save(self, path)`, `load(self, path)`, `config(self)` |

```ayize
struct Mean { value: list<float> }

impl Mean {
    fn train(self, data: list<float>, _config: TrainConfig) -> TrainResult {
        self.value[0] = data.sum() / float(data.len())
        return TrainResult { loss: 0.0, first_loss: 0.0, final_loss: 0.0, steps: 1, epochs: 1 }
    }
    fn predict(self, _input: dyn) -> float { return self.value[0] }
}

let m = Mean { value: [0.0] }
train m { data: [1.0, 2.0, 6.0], epochs: 1 }
print(infer m on nil)   // 3.0
```

O `config` é um `TrainConfig` já verificado: `steps` ou `epochs` (o outro é `nil`), `lr` (`nil` se não
foi escrito), `seed` e `val`. Um método pode devolver o valor ou um `Result`; um `Err` pára o programa com
a mensagem do modelo.

Os modelos da biblioteca cumprem os mesmos contratos. Um modelo teu grava os pesos com
`checkpoint.save_tensors(path, nn.state(self))` e lê-os com `checkpoint.load_tensors(path)?`.

Uma função `@model` que devolva um `ModelCase` põe o `ayize test` a verificar se o modelo cumpre os contratos
([TESTING.md](TESTING.md#testar-um-modelo)).

### `TrainResult` — resultado tipado

`train` devolve um struct `TrainResult`, sempre com os mesmos campos. O que não se aplica é `nil`:

```ayize
let r = train clf { data: ds, epochs: 100, lr: 0.01 }
print(r.loss)          // float   média da última volta aos dados (também `final_loss`)
print(r.first_loss)    // float   loss do primeiro passo
print(r.steps)         // int     passos do optimizador
print(r.epochs)        // int     voltas completas aos dados
print(r.accuracy)      // ?float  exactidão nos dados de TREINO; só no classificador
print(r.val_loss)      // ?float  com `val:`
print(r.val_accuracy)  // ?float  com `val:`; só no classificador
```

### `data.dataset` e `data.example`

Abstrações semânticas sobre listas — indicam que os dados são para treino
supervisionado, não listas genéricas:

```ayize
let ds = data.dataset([
    data.example(input: [0, 2, 2], label: 0),
    data.example(input: [1, 3, 2], label: 1),
])
```

`data.example(input: v, label: l)` é equivalente ao tuplo `(v, l)` —
compatível com a API `clf.finetune` existente.

### Cabeças de tarefa como métodos do modelo-base

O modelo-base (`gpt.model(...)`) e a cabeça de tarefa são separados, permitindo
reutilizar o mesmo backbone para diferentes tarefas:

```ayize
let base = gpt.model(vocab_size: 32000, seq_len: 2048,
                     embedding_dim: 768, hidden_dim: 3072,
                     heads: 12, layers: 12)

let clf = base.classifier(num_classes: 3)   // classificação
let gen = base.generator()                   // geração de texto
let emb = base.embedder()                    // extração de embeddings
```

## Tipos

As funções com nome, os métodos e os campos de `struct` dizem os seus tipos (senão `E0626`); sem `->`, uma
função não devolve nada. Dentro das funções os tipos deduzem-se: `let a = 1` é `int`, e `a + "x"` é `E0510`.
Uma variável guarda sempre o mesmo tipo. `ayize fix` escreve as assinaturas que consegue deduzir.

`int` e `float` não se misturam: `n * 0.5` escreve-se `float(n) * 0.5`, e um `float` pede `5.0`.

`dyn` aceita qualquer valor, e aí o erro só aparece a correr.

O tipo de um valor flui por listas, tuplos, índices, campos, métodos e `for`: depois de
`let xs = [1, 2]`, `xs[0]` é `int` e `xs.push("a")` é `E0510`. Um nome de tipo que não existe é
`E0617`. Tipos compostos:

| Anotação | Valor |
|---|---|
| `[int]`, `list<int>`, `set<int>` | lista, conjunto |
| `map<string, int>` | mapa (as chaves são sempre `string`) |
| `(int, string)` | tuplo |
| `fn(int) -> int` | função |
| `?int` | `int` ou `nil` |
| `()` | sem valor (só como retorno: dispensa o `return`) |

As funções e os métodos da biblioteca têm assinaturas, e cada chamada é verificada contra a sua:
`math.sqrt("4")` é `E0510`, `fs.existe(p)` é `E0544`, `"a".upperr()` é `E0542`, e um argumento a mais ou
um nome que a função não tem é `E0581`. Os argumentos também se passam por nome
(`stats.var(xs, sample: true)`). São `dyn` os resultados que só se conhecem a correr, como o de
`json.parse`. `ayize doc` escreve todas as assinaturas.

O tipo de `let xs = []` ou de `chan()` vem da primeira coisa que se faz com eles. Se nada o disser, ou se
houver valores de tipos diferentes, é `E0628`: o `dyn` só aparece quando alguém o escreve. Um `?T` não se usa
como um `T` sem ver primeiro se é `nil`:

```ayize
fn dobro_do_maior(xs: [int]) -> int {
    let m = xs.max()             // ?int
    if m == nil { return 0 }
    return m * 2                 // aqui, m é um int
}
```

Dentro de uma função genérica, um valor de tipo `T` só se verifica a correr ([AEP-0043](aep/AEP-0043.md)).

## REPL

`ayize repl` abre um *read-eval-print loop* interativo, com estado persistente entre
linhas. Declarações (`let`/`fn`/`type`/`enum`/`import`) acumulam; uma expressão é
avaliada e o resultado impresso. Entrada multilinha continua enquanto houver chavetas
por fechar. `:help`, `:quit` (ou Ctrl-D).

```console
$ ayize repl
ayize> let x = 21
ayize> fn dobro(n: int) -> int { return n * 2 }
ayize> dobro(x)
42
```

Um erro não derruba a sessão — mostra-se e o estado mantém-se.

## Testes

Funções chamadas `test_*` com `assert` correm via `ayize test`:

```ayize
fn dobro(n: int) -> int { return n * 2 }

fn test_dobro() {
    assert(dobro(3) == 6, "dobro de 3")
}
```

```console
$ ayize test mytests.az
✓      test_dobro

1 test(s) in 0 ms: 1 passed
```
