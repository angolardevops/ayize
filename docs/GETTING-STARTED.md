# Tour da linguagem Ayize

Este é o passo intermédio entre o [README](../README.md) (30 segundos) e a
[referência completa](LANGUAGE.md) (590 linhas). Em 15–20 minutos constróis um
modelo mental da linguagem: valores, variáveis, funções, controlo de fluxo, erros
como valores, structs, enums, coleções, módulos — e terminas com o que torna a
Ayize *LLM-native*: um tensor com autograd e um tokenizer.

**Cada bloco de código aqui corre tal como está.** Grava-o num ficheiro `.az` e
corre com `ayize run ficheiro.az`. A execução começa sempre em `fn main()`.

> Convenção do projeto: a prosa é em português, mas **todo o código, nomes e
> mensagens de erro são em inglês**.

- [Olá, Ayize](#olá-ayize)
- [Valores e tipos](#valores-e-tipos)
- [Variáveis: `let` e `let mut`](#variáveis-let-e-let-mut)
- [Funções e closures](#funções-e-closures)
- [Controlo de fluxo](#controlo-de-fluxo)
- [Erros como valores: `Result` e `?`](#erros-como-valores-result-e-)
- [Structs e métodos](#structs-e-métodos)
- [Enums e pattern matching](#enums-e-pattern-matching)
- [Coleções](#coleções)
- [Módulos e `import`](#módulos-e-import)
- [O propósito: tensores, autograd e um tokenizer](#o-propósito-tensores-autograd-e-um-tokenizer)
- [Próximos passos](#próximos-passos)

## Olá, Ayize

```ayize
fn main() {
    print("Olá, Ayize!")
}
```

```console
$ ayize run hello.az
Olá, Ayize!
```

`print` é um *builtin* — está sempre disponível, sem `import`.

## Valores e tipos

Os tipos base são `int` (inteiro de 64 bits, com aritmética **verificada** — sem
overflow silencioso), `float`, `bool` e `string`. Strings suportam **interpolação**
com `${...}`, que avalia a expressão e converte-a em texto.

```ayize
fn main() {
    let n = 42                 // int
    let pi = 3.14              // float
    let ok = true              // bool
    let nome = "Ayize"         // string
    print("n=${n} pi=${pi} ok=${ok} nome=${nome}")
    print("idade: ${str(n)}")
    print("tipos juntos: ${n} e ${pi} dão ${float(n) + pi}")
}
```

```console
$ ayize run valores.az
n=42 pi=3.14 ok=true nome=Ayize
idade: 42
tipos juntos: 42 e 3.14 dão 45.14
```

Repara no `float(n)`: um `int` e um `float` não se somam sem o dizer. Misturar tipos
incompatíveis (`1 + "x"`) é um **erro** (`E0510`), não um resultado errado em
silêncio.

## Variáveis: `let` e `let mut`

`let` declara uma variável que não se pode reatribuir. Para poder reatribuir, usa
`let mut`. As anotações de tipo (`: int`) são opcionais.

```ayize
fn main() {
    let x = 10              // não se reatribui
    let mut total = 0       // reatribui-se
    total = total + x
    total += 5              // atribuição composta: total = total + 5
    print("total = ${total}")
}
```

```console
$ ayize run vars.az
total = 15
```

Atribuir a um nome que nunca foi declarado é um erro (`E0426`), nunca um no-op
silencioso.

O `let` protege a ligação entre o nome e o valor, não o conteúdo do valor. Listas,
mapas, conjuntos e structs continuam a poder mudar por dentro:

```ayize
fn main() {
    let xs = [1, 2]
    xs.push(3)              // permitido: muda a lista, não a ligação
    print(xs)
}
```

```console
$ ayize run lista.az
[1, 2, 3]
```

Dois nomes ligados à mesma lista vêem a mesma mudança. Os métodos `sort`, `reverse`,
`map` e `filter` devolvem uma lista nova e não mudam a original.

## Funções e closures

`fn nome(x: int) -> int { ... }` declara uma função, com os tipos escritos. Se houver tipo de retorno
(`-> int`), o compilador exige que **todos os caminhos retornem** (senão `E0317`).

Funções anónimas (*closures*) são **valores**: `fn(x) => expr` (forma concisa) ou
`fn(x) { ... return ... }` (bloco). Capturam o ambiente onde foram criadas, e
podem ser passadas a `map`/`filter`/etc.

```ayize
fn double(n: int) -> int { return n * 2 }

fn main() {
    print("${double(21)}")
    let base = 100
    let add_base = fn(x) => x + base       // closure: captura `base`
    print("${add_base(5)}")
    let r = [1, 2, 3, 4, 5]
        .filter(fn(x) => x % 2 == 0)
        .map(fn(x) => x * x)
    print("${r}")
}
```

```console
$ ayize run funcoes.az
42
105
[4, 16]
```

## Controlo de fluxo

`if`/`else if`/`else`, `for` (sobre intervalos `a..b` ou coleções), `while`,
`loop`, e `match`. Tanto `if` como `match` também são **expressões** — produzem o
valor do ramo escolhido.

```ayize
fn classify(n: int) -> string {
    if n < 0 {
        return "negativo"
    } else if n == 0 {
        return "zero"
    } else {
        return "positivo"
    }
}

fn main() {
    print(classify(-3))
    print(classify(0))
    print(classify(7))

    let sign = if 5 > 0 { "pos" } else { "neg" }   // if como expressão
    print(sign)

    for i in 0..3 { print("i=${i}") }              // intervalo [0, 3)
    let mut sum = 0
    for x in [10, 20, 30] { sum += x }
    print("sum=${sum}")

    let day = 3
    match day {
        1 => print("segunda"),
        3 => print("quarta"),
        _ => print("outro dia"),    // `_` apanha o resto
    }
}
```

```console
$ ayize run fluxo.az
negativo
zero
positivo
pos
i=0
i=1
i=2
sum=60
quarta
```

Num `match`, se nenhum braço casar e não houver `_`, é um erro (`E0547`) — nunca um
resultado silenciosamente errado.

## Erros como valores: `Result` e `?`

A Ayize **não tem exceções**. Uma função que pode falhar devolve um `Result`:
`Ok(v)` em sucesso, `Err(e)` em falha. O operador sufixo `?` desempacota um `Ok`
ou **propaga** o `Err` para quem chamou — sem `if err != nil` repetido.

```ayize
fn parse_port(s: int) -> Result<int, string> {
    if s < 0 { return Err("negative port") }
    return Ok(s)
}

fn setup(p: int) -> Result<int, string> {
    let port = parse_port(p)?      // propaga o Err se houver
    return Ok(port + 1)
}

fn main() {
    print("${unwrap_or(setup(8080), 0 - 1)}")     // 8081
    print("${unwrap_or(setup(0 - 5), 0 - 1)}")    // -1 (Err → default)
    print("${is_ok(setup(80))}")                  // true
}
```

```console
$ ayize run result.az
8081
-1
true
```

Builtins úteis: `Ok`, `Err`, `is_ok`, `is_err`, `unwrap_or(r, default)`, `assert`, `assert_eq`.
Para diagnóstico mais profundo, ver [DEBUGGING.md](DEBUGGING.md).

## Structs e métodos

`type` define uma struct com campos e métodos. O primeiro parâmetro de um método é
`self` (a instância).

```ayize
struct Account {
    owner: string
    balance: int

}

impl Account {
    fn deposit(self, amount: int) -> int {
        self.balance = self.balance + amount
        return self.balance
    }
}

fn main() {
    let a = Account { owner: "Ana", balance: 100 }
    a.deposit(50)
    print("${a.owner} tem ${a.deposit(25)}")
}
```

```console
$ ayize run struct.az
Ana tem 175
```

A Ayize também tem **contratos** (interfaces estruturais, estilo Go) — ver
[LANGUAGE.md → Contratos](LANGUAGE.md#contratos).

## Enums e pattern matching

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
        Rect(w, h) => { return w * h }    // liga w e h aos campos da variante
        Empty      => { return 0.0 }
    }
}

fn main() {
    let shapes = [Circle(2.0), Rect(3.0, 4.0), Empty]
    for s in shapes {
        print("área = ${area(s)}")
    }
}
```

```console
$ ayize run enums.az
área = 12.56636
área = 12.0
área = 0.0
```

O próprio `Result` é um enum embutido: `Ok(v)` e `Err(e)` destruturam-se em `match`
exatamente da mesma forma.

## Coleções

Listas (`[T]`), tuplos (heterogéneos, tamanho fixo), mapas (chaves string) e
conjuntos (`set{...}`).

```ayize
fn main() {
    let xs = [10, 20, 30]
    print("${xs[0]} .. ${xs[-1]}")        // primeiro .. último (-1 = último)
    print("${3 in [1, 2, 3]}")            // operador `in`: pertença

    let m = { "lang": "Ayize", "year": "2026" }
    print("${m["lang"]} (${m.keys()})")

    let t = (1, "um", true)               // tuplo heterogéneo
    let (a, b, c) = t                       // destructuring
    print("${a} ${b} ${c}")

    let s = set{1, 2, 2, 3}               // conjunto (elementos únicos)
    print("tamanho do set = ${s.len()}")

    let total = [1, 2, 3, 4].sum()
    print("sum=${total}")
}
```

```console
$ ayize run colecoes.az
10 .. 30
true
Ayize ([lang, year])
1 um true
tamanho do set = 3
sum=10
```

Listas têm dezenas de métodos encadeáveis (`map`/`filter`/`reduce`/`sort`/`sum`/…)
e mutadores (`push`/`pop`/…). O catálogo completo está em
[LANGUAGE.md → Coleções](LANGUAGE.md#coleções).

## Módulos e `import`

`import nome` traz um módulo (da stdlib ou um ficheiro local `nome.az`); usa-se por
`nome.funcao(...)`. Muitas funções da stdlib devolvem `Result`, por isso compõem
com `?`.

```ayize
import json
import math

fn main() {
    let cfg = json.parse("{\"lr\": 0.01}")?
    print("lr = ${cfg["lr"]}")
    print("sqrt(2) = ${math.sqrt(2.0)}")
}
```

```console
$ ayize run modulos.az
lr = 0.01
sqrt(2) = 1.4142135623730951
```

O catálogo completo da biblioteca padrão (`math`, `json`, `regex`, `nn`, `linalg`,
`tokenizer`, `http`, `sql`, …) está em [MODULES.md](MODULES.md), com exemplos
corríveis por módulo em
[`../ayize-lang/examples/stdlib/`](../ayize-lang/examples/stdlib/).

## O propósito: tensores, autograd e um tokenizer

A Ayize é uma linguagem *LLM-native*: a stack de IA é parte da linguagem, não uma
biblioteca de terceiros. Um **tensor** é um valor de primeira classe, `@` é
multiplicação de matrizes, e o **autograd** (diferenciação automática
reverse-mode) está em `nn`. Aqui está o ciclo de treino completo — aprender `W` tal
que `X @ W ≈ T` por descida do gradiente:

```ayize
import nn
import linalg

fn main() {
    // Um tensor é um valor de primeira classe; `@` faz multiplicação de matrizes.
    let a = linalg.matrix(2, 2, [1.0, 2.0, 3.0, 4.0])?
    let b = linalg.matrix(2, 2, [5.0, 6.0, 7.0, 8.0])?
    print("a @ b = ${(a @ b).to_list()}")

    // Autograd: aprender W tal que X @ W ≈ T  (regressão y = 2x + 1)
    let x = nn.param(linalg.matrix(4, 2, [1.0,1.0, 1.0,2.0, 1.0,3.0, 1.0,4.0])?)
    let t = linalg.matrix(4, 1, [3.0, 5.0, 7.0, 9.0])?
    let w = nn.param(linalg.matrix(2, 1, [0.0, 0.0])?)
    let opt = nn.sgd([w], 0.02)

    for step in 0..400 {
        opt.zero_grad()
        let pred = nn.matmul(x, w)
        let loss = nn.mse(pred, t)
        nn.backward(loss)            // preenche os gradientes
        opt.step()                   // W -= lr * dW
    }
    print("W aprendido ≈ ${w.value().to_list()}")   // ≈ [1, 2]
}
```

```console
$ ayize run autograd.az
a @ b = [19.0, 22.0, 43.0, 50.0]
W aprendido ≈ [0.9740604152421496, 2.008822622064058]
```

O `W` converge para `≈ [1, 2]` — o intercepto e o declive de `y = 2x + 1`. É o
mesmo autograd que treina o nanoGPT em `.az`.

E a porta para treinar sobre **texto** é o tokenizer (texto ↔ ids):

```ayize
import tokenizer

fn main() {
    let corpus = "ayize trains llms"
    let tok = tokenizer.char(corpus)
    print("vocab size = ${tok.vocab_size()}")
    let ids = tok.encode("ayize")
    print("encode(ayize) = ${ids}")
    print("decode → ${tok.decode(ids)}")
}
```

```console
$ ayize run tokenizer.az
vocab size = 12
encode(ayize) = [1, 10, 3, 11, 2]
decode → ayize
```

A pipeline completa "Build an LLM from scratch" (atenção multi-head, transformer,
pré-treino, geração, finetuning) está no guia
[BUILD-AN-LLM.md](BUILD-AN-LLM.md).

## Próximos passos

- [LANGUAGE.md](LANGUAGE.md) — a referência completa da linguagem.
- [CONCURRENCY.md](CONCURRENCY.md) — concorrência CSP (`spawn`, `chan`, `select`).
- [DEBUGGING.md](DEBUGGING.md) — ler tracebacks e reagir a cada família de erro.
- [TESTING.md](TESTING.md) — `ayize test` e `ayize bench`.
- [ERRORS.md](ERRORS.md) — cada código de diagnóstico com causa e remediação.
- [MODULES.md](MODULES.md) — o catálogo da biblioteca padrão.
- [BUILD-AN-LLM.md](BUILD-AN-LLM.md) — construir um LLM do zero, em `.az`.
</content>
