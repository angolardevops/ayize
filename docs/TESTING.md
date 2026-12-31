# Testes e benchmarks na Ayize

A *toolchain* da Ayize traz duas ferramentas de qualidade sem dependências
externas: `ayize test` (descobre e corre os testes do projecto) e `ayize bench`
(descobre e mede as funções `fn bench_*()`, novo na 0.1.112). Este guia mostra como
organizar testes, escrever asserções, usar fixtures, medir desempenho e correr tudo
em CI.

Os exemplos correm tal como estão — grava cada bloco num ficheiro `.az`.

- [`ayize test`: descoberta e asserções](#ayize-test-descoberta-e-asserções)
- [Que ficheiros correm](#que-ficheiros-correm)
- [Suites com `test.describe`](#suites-com-testdescribe)
- [Escolher que testes correm](#escolher-que-testes-correm)
- [Vários ficheiros ao mesmo tempo](#vários-ficheiros-ao-mesmo-tempo)
- [Limites, repetições e `--watch`](#limites-repetições-e---watch)
- [Cada teste é isolado](#cada-teste-é-isolado)
- [Quando uma asserção falha](#quando-uma-asserção-falha)
- [Organizar testes e fixtures](#organizar-testes-e-fixtures)
- [`ayize bench`: medir desempenho](#ayize-bench-medir-desempenho)
- [Correr em CI](#correr-em-ci)

## `ayize test`: descoberta e asserções

`ayize test ficheiro.az` corre **todas** as funções cujo nome começa por `test_`.
Cada teste usa o builtin `assert(condição, mensagem)`: se a condição for `false`, o
teste falha com a mensagem (código `E0550`).

```ayize
fn add(a: int, b: int) -> int { return a + b }
fn mul(a: int, b: int) -> int { return a * b }

fn test_add() {
    assert(add(2, 3) == 5, "2 + 3 should be 5")
    assert(add(0, 0) == 0, "0 + 0 should be 0")
}

fn test_mul() {
    assert(mul(3, 4) == 12, "3 * 4 should be 12")
}
```

```console
$ ayize test calc.az
✓      test_add
✓      test_mul

2 test(s) in 0 ms: 2 passed
```

Um teste passa se **todas** as suas asserções passarem e não houver erro de runtime.
Cada `test_*` pode ter várias asserções — todas têm de passar.

Um teste que termina com um `Err` também falha, seja por um `?` que o propagou ou por um
`return Err(...)`: as asserções a seguir ao `?` não chegaram a correr.

```ayize
fn test_parse() -> Result<(), string> {
    let n = "abc".to_int()?        // Err: o teste pára aqui
    assert(n == 42, "n should be 42")
    return Ok()
}
```

O relatório mostra `uncaught Err(...)` com o valor do erro, e o código de saída é ≠ 0. O mesmo
vale para os callbacks de `test.it`, `e2e.it`, `test.describe`, `test.before_each`,
`test.after_each` e `fuzz.run`, para as instruções de topo do ficheiro de testes e para as funções
`bench_*` do `ayize bench`. Para testar que uma função **devolve** um erro, guarda o resultado
sem `?`: `assert(is_err("abc".to_int()), "should fail")`.

## Que ficheiros correm

| Comando | Ficheiros |
|---|---|
| `ayize test` | todos os `.az` de `src/` e de `tests/` do projecto, e das suas subpastas |
| `ayize test <pasta>` | todos os `.az` da pasta |
| `ayize test <ficheiro>` | esse ficheiro |
| `ayize test a.az tests/ …` | todos os pedidos, cada um uma só vez |

```console
$ ayize test
src/calc.az
✓      test_add
tests/calc_test.az
  ✓      zeros

2 test(s) in 0 ms: 2 passed
```

- A `fn main()` **nunca corre**: é o programa, não um teste.
- Um ficheiro de `tests/` importa os módulos de `src/` pelo nome (`import calc`), como se lá estivesse.
- Um ficheiro que não carrega conta como falha, e os outros correm na mesma.
- Ficam de fora `vendor/`, `ayize_modules/`, `build/`, as pastas escondidas e as ligações simbólicas.
- Não encontrar nenhum teste é um erro, com saída `1`; `--allow-empty` aceita-o. Conta o total: um ficheiro
  sem testes ao lado de outros que os têm não é erro.
- Um ficheiro que importa `test`, `e2e` ou `fuzz`, tem instruções de topo ou `main()` e não regista nenhum
  teste é sempre um erro, também com `--allow-empty`.

## Suites com `test.describe`

Num ficheiro que importa `test`, `e2e` ou `fuzz`, as instruções de topo também correm. É aí que se
registam as suites:

```ayize
import test

test.describe("add", fn() {
    test.it("zeros", fn() { test.expect(0 + 0).to_equal(0) })
})
```

Também podem ir dentro de uma `fn test_*()`. Dentro de `fn main()` não correm, e o `ayize test` avisa.

## Escolher que testes correm

| Opção | Que testes correm |
|---|---|
| `--filter TEXTO` | os que têm este texto no nome completo, com os `describe` (`add › zeros`) |
| `--tag ETIQUETA` | os que têm esta etiqueta |
| `--shard I/N` | a parte `I` de `N`, para dividir os testes por várias máquinas |
| `--model` | só as verificações dos casos `@model` ([Testar um modelo](#testar-um-modelo)) |

`--filter` e `--tag` podem repetir-se: basta que uma das vezes sirva. Usados juntos, o teste tem de servir aos
dois. O `--filter` distingue maiúsculas de minúsculas.

A etiqueta dá-se com `tags:` em `test.it`, `e2e.it`, `fuzz.run` ou `test.describe`. Os testes herdam as do seu
`describe`. Uma `fn test_*()` ainda não tem forma de receber etiquetas.

```ayize
import test

test.describe("add", fn() {
    test.it("zeros", fn() { test.expect(0 + 0).to_equal(0) })
    test.it("muitos", fn() { test.expect(1 + 1).to_equal(2) }, tags: ["slow"])
}, tags: ["math"])
```

```console
$ ayize test add_test.az --tag slow
  ✓      muitos

1 test(s) in 0 ms: 1 passed, 1 not selected
```

- Se nenhum teste servir, é um erro, com saída `1`: um nome mal escrito não dá sucesso na CI.
- As instruções de topo correm sempre, porque é nelas que os testes se registam. Se falharem, vê-se.
- Um `test.it` dentro de uma `fn test_*()` corre com ela: escolhe-se pelo nome da função.
- As partes do `--shard` não se sobrepõem, e juntas são todos os testes. A parte de um teste só depende do nome
  dele e do nome do ficheiro, por isso um teste novo não muda os outros de parte. Uma parte sem testes não é um
  erro.

## Vários ficheiros ao mesmo tempo

Os ficheiros correm em paralelo, tantos quantos os núcleos da máquina, ou `--jobs N` (`-j N`). Dentro de um
ficheiro, os testes correm um a um, pela ordem em que estão. O relatório e o que os programas escrevem saem
pela ordem dos ficheiros, com qualquer `--jobs`.

Dois ficheiros que usem a mesma porta, ou o mesmo ficheiro em disco, atrapalham-se. Marca o teste com `@serial`,
e o ficheiro dele corre sozinho, depois dos outros:

```ayize
import io

@serial
fn test_escreve() -> Result<(), string> {
    io.write("/tmp/ayize-serial.txt", "x")?
    assert(io.read_to_string("/tmp/ayize-serial.txt")? == "x", "lê o que escreveu")
    return Ok(())
}
```

O `@serial` só se aceita numa `fn test_*()` ou numa função `@model`. Com `--jobs 1`, os ficheiros correm um a um, e o que os programas
escrevem aparece logo. Com vários, aparece quando o ficheiro acaba, e o stdin deles está vazio.

## Testar um modelo

Uma função `@model` descreve um caso pequeno de um modelo, e o `ayize test` corre as verificações dos contratos
que ele cumpre (AEP-0069 §7):

```ayize
import linreg

@model
fn linear() -> ModelCase {
    return ModelCase {
        create: fn(seed: int) => linreg.new(1, seed),
        data: [([1.0], 3.0), ([2.0], 5.0), ([3.0], 7.0)],
        config: TrainConfig { steps: 50, seed: 1 },
        input: [4.0],
    }
}
```

```console
$ ayize test --model
linear
  ✓      contract  linreg.Linear: Trainable, Predictor, Persistent
  ✓      training result
  ✓      loss goes down  49.7783 -> 0.4630
  ✓      same seed, same result
  ✓      predict
  ✓      save and load
  ✓      config
  ✓      broken file
  ✓      bad input
```

- `contract` diz que contratos o modelo cumpre e o que falta aos que ficaram a meio (``not Persistent: it has no
  `config` ``). Um modelo que não cumpra nenhum falha.
- Cada verificação recebe um `ModelCase` novo, por isso um modelo que altere os dados não estraga as outras. O
  primeiro modelo treinado é partilhado; `same seed, same result` treina um segundo.
- Se o treino falhar, as verificações seguintes não correm: falhavam pela mesma razão.
- As respostas comparam-se bit a bit. Servem números, texto, listas, tuplos, mapas, structs, tensores, `Column` e
  `Frame`; outro objecto dá `E0632` a dizê-lo.
- `--model` corre só estes casos, e falha se não houver nenhum. Sem ela, correm com os outros testes.
- Passar prova o contrato, e não a qualidade: um modelo que passa pode responder mal.

O que cada verificação pede está em `ayize serve doc`, na página dos testes.

## Limites, repetições e `--watch`

| Opção | O que faz |
|---|---|
| `--timeout 30s` | reprova com `E0622` um teste que demore mais (`500ms`, `30s`, `2m`). Os seguintes correm num processo novo. Sem esta opção não há limite |
| `--fail-fast` | pára no primeiro teste que falhe. Os outros ficheiros que estavam a correr são interrompidos |
| `--retries N` | repete até `N` vezes, num processo novo, cada teste que falhe |
| `--watch` | volta a correr os testes quando muda um `.az` ou o `Ayize.toml`. Ctrl-C para sair |

Um teste que falha e passa ao repetir é **instável** (*flaky*). Não reprova a corrida, mas aparece marcado, com a
primeira falha:

```console
$ ayize test rede_test.az --retries 2
⚠      flaky, passed on attempt 2: test_liga

── Flaky ─────────────────────────────────────────────

  FLAKY test_liga
    [E0550] assertion failed: connection refused

1 test(s) in 31 ms: 1 passed (1 flaky)
```

As instruções de topo não se repetem: se pararam a meio, há testes que não chegaram a registar-se. Também não se
repete um `test.it` que falhe dentro de uma `fn test_*()`.

## Cada teste é isolado

**O processo.** Cada ficheiro corre num processo só para ele. Se um teste chamar `os.exit`, ou se o processo
morrer (uma biblioteca nativa que rebenta, um sinal), esse teste falha com `E0620` e os que faltavam correm
num processo novo:

```ayize
import os

fn test_a() { assert(1 == 2, "visto") }
fn test_b() { os.exit(0) }
fn test_c() { assert(true, "corre na mesma") }
```

```console
$ ayize test sai.az
✗      test_a
✗      test_b
✓      test_c

── Failures ──────────────────────────────────────────

  FAIL test_a
    [E0550] assertion failed: visto
      traceback (most recent call last):
        test_a (line 3)

  FAIL test_b
    [E0620] `os.exit(0)` ended the process in the middle of the test

3 test(s) in 0 ms: 1 passed, 2 failed
```

No processo novo, as instruções de topo que ainda não tinham acabado correm outra vez, mas os `test.it` que
já têm resultado não se repetem. Para testar um programa que sai, corre-o com `os.exec`.

**As tarefas.** Um teste só acaba quando acabam as tarefas `spawn` que criou, também as criadas por outras
tarefas. O que correr mal nelas reprova esse teste:

| A tarefa | O teste |
|---|---|
| falha, e ninguém leu o erro com `wait()` | falha com `E0583` |
| fica bloqueada para sempre (p.ex. num canal que ninguém fecha) | falha com `E0621` |
| ainda corre 5 segundos depois de o corpo do teste acabar | falha com `E0621`, e os testes seguintes correm num processo novo |

As tarefas criadas nas instruções de topo pertencem ao resultado `top level`, que só aparece se falhar.
Um servidor lançado numa tarefa tem de ser parado pelo teste, por exemplo com `t.cancel()`.

## Quando uma asserção falha

A função de teste é marcada `FAIL`, com a mensagem do `assert`, os dois lados da comparação e um traceback. O
processo termina com **código de saída ≠ 0** (para a CI reprovar o build).

```ayize
fn add(a: int, b: int) -> int { return a + b }

fn test_add_ok() {
    assert(add(2, 3) == 5, "2 + 3 should be 5")
}

fn test_add_wrong() {
    assert(add(2, 2) == 5, "intentionally wrong")
}
```

```console
$ ayize test failing.az
✓      test_add_ok
✗      test_add_wrong

── Failures ──────────────────────────────────────────

  FAIL test_add_wrong
    [E0550] assertion failed: intentionally wrong
      add(2, 2) == 5
      left:  4
      right: 5
      traceback (most recent call last):
        test_add_wrong (line 8)

2 test(s) in 0 ms: 1 passed, 1 failed
```

> A mensagem do `assert` diz **o que** se está a verificar: os valores já aparecem. Prefere
> `"sum of empty list is 0"` a `"assertion"`.

## Asserções

São globais, como o `assert`, e falham com `E0550`. Uma função do programa com o mesmo nome substitui a embutida.

| Asserção | Passa se |
|---|---|
| `assert(cond, message?)` | `cond` for `true` |
| `assert_eq(actual, expected, message?)` | `actual == expected` |
| `assert_ne(actual, unexpected, message?)` | `actual != unexpected` |
| `assert_err(result, contains?)` | `result` for um `Err` e o texto do erro tiver `contains`. Devolve o erro |
| `assert_close(actual, expected, rel: 1e-9, abs: 0.0, message: "…")` | os números estiverem perto (a regra do `math.isclose` do Python) |

```ayize
struct Item { name: string, price: int }

fn test_price() {
    assert_eq([Item { name: "tea", price: 1 }], [Item { name: "tea", price: 2 }])
}
```

```console
  FAIL test_price
    [E0550] assertion failed
      actual:   [Item { name: "tea", price: 1 }]
      expected: [Item { name: "tea", price: 2 }]
      at [0].price: 1 != 2
```

- A igualdade é a do `==`: `assert_eq(1, 1.0)` passa, e dentro de uma lista `1` e `1.0` são diferentes.
- Dois `Tensor`, `Frame` ou funções nunca são iguais com `==`, e a falha di-lo. Os números de dois `Tensor`
  comparam-se com `assert_close`.
- Em textos com várias linhas, a falha mostra as linhas que saem (`-`, do esperado) e as que entram (`+`).
- Um valor com mais de 2 000 caracteres é cortado.
- `assert_close` com `0.0` precisa de `abs`. NaN nunca está perto de nada.

Os métodos de `test.expect` estão em `ayize serve doc`, na página «Testes». Uma pergunta sem resposta, como
`test.expect(5).to_be_greater_than("dez")` ou `test.expect(5).not().to_contain(1)`, é um erro `E0531`.

## O que reprova por não verificar nada

Estes erros davam `✓` sem o teste ter corrido ou verificado alguma coisa:

| No ficheiro | O que acontece |
|---|---|
| `test.expect(x)` sem comparação, como `.to_equal(…)` | o teste falha com `E0550` e a linha do `expect` |
| duas `fn test_x()` com o mesmo nome | erro `E0619`: só a última corria |
| `@test`, `@ignore` ou outra anotação numa `fn` | erro `E0618`: não têm efeito; o nome `test_*` é que faz o teste. As excepções são `@serial`, num teste, e `@model`, que descreve um modelo a verificar |

O `E0618` e o `E0619` são erros de sintaxe: o ficheiro não corre, nem com `ayize run`, e o `ayize fmt`
deixa-o como está. Um `test.expect` por comparar numa tarefa `spawn` reprova o teste que a criou; no topo
do ficheiro, fora de um teste, aparece como `top level`.

## Fugas de memória: `ayize test --leaks`

A Ayize liberta a memória por contagem de referências, e um ciclo (um nó que se aponta, uma
closure guardada no escopo que captura) só sai com o colector de ciclos
([AEP-0032](aep/AEP-0032.md)). Com `--leaks`, cada teste recolhe os ciclos antes e depois de
correr; um teste que passou mas deixou contentores em ciclos falha com **E0584**:

```console
$ ayize test --leaks grafo_test.az
✓      test_soma
✗      test_lista_circular
  …
    [E0584] leak: 2 container(s) were left in reference cycles when the test ended (unreachable; only the cycle collector frees them)

2 test(s) in 0 ms: 1 passed, 1 failed
```

O colector liberta estes ciclos de qualquer forma; a flag serve para os encontrar em código que
deve funcionar sem ele (o colector ainda não existe no AOT, [AEP-0032](aep/AEP-0032.md) F5) ou
onde o custo das recolhas importa. Conta também os ciclos das closures: `let f = fn(x) => x + k`
dentro de um teste fica num ciclo com o escopo do teste. Não vê os ciclos que passam por objectos
opacos da stdlib (só `deque` e `heap` são percorridos), o escopo global, nem os ciclos criados
dentro de tarefas `spawn` (cada tarefa tem o seu registo; só se conta a do teste). `--leaks` liga o
colector mesmo com `AYIZE_GC=0`.

## Organizar testes e fixtures

Não há um runner separado: um teste é só uma função `test_*` no mesmo
ficheiro do código (ou num ficheiro de teste dedicado que importa o módulo). Para
preparar dados reutilizáveis (*fixtures*), escreve uma função auxiliar normal — não
começa por `test_`, por isso não é corrida como teste — e chama-a dentro dos testes.

```ayize
fn add(a: int, b: int) -> int { return a + b }

// fixture: dados reutilizáveis por vários testes (não começa por `test_`)
fn sample_data() -> list<int> {
    return [1, 2, 3, 4]
}

fn test_sum() {
    let xs = sample_data()
    assert(xs.sum() == 10, "sum of sample is 10")
}

fn test_len() {
    let xs = sample_data()
    assert(len(xs) == 4, "sample has 4 items")
}
```

```console
$ ayize test fixtures.az
✓      test_sum
✓      test_len

2 test(s) in 0 ms: 2 passed
```

Para testar uma **biblioteca** própria, coloca os testes em `tests/`, com `import <nome>`, e corre
`ayize test` na pasta do projecto.

## `ayize bench`: medir desempenho

`ayize bench ficheiro.az` mede as funções `fn bench_*` e mostra quanto demora cada iteração.

```ayize
fn setup_ordena(n: int) -> list<int> { return (0..n).map(fn(i) => (i * 7919) % n) }
fn bench_ordena(xs: list<int>) -> list<int> { return xs.sort() }

fn bench_soma() {
    let mut s = 0
    for i in 0..1000 { s += i }
}
```

```console
$ ayize bench ordena.az
ordena.az: 10 processes, 100 ms per benchmark in each
                        time/iter         95% interval    cv    allocs/iter
  bench_ordena n=100      3.92 µs    3.84 µs – 4.04 µs  3.5%    4 (3.2 KiB)  ▏
  bench_ordena n=1000     52.4 µs    51.5 µs – 54.1 µs  3.2%   5 (62.6 KiB)  █▌
  bench_ordena n=10000   726.9 µs  719.0 µs – 743.6 µs  2.4%  5 (625.1 KiB)  ████████████████████
  bench_soma              6.41 µs    5.90 µs – 6.52 µs  5.4%           none  ▏

  bench_ordena: time grows about as n^1.13 from 100 to 10000
```

Como ler uma linha:

- **`time/iter`**: o tempo por iteração, a mediana de 10 processos. Cada um contribui com o mais rápido de 20 lotes;
- **`95% interval`**: o intervalo de confiança dessa mediana. Dois benchmarks só são diferentes se os
  intervalos não se sobrepuserem;
- **`cv`**: a dispersão entre processos. Acima de 10 % há um aviso, e o número é uma ordem de grandeza;
- **`allocs/iter`**: quantas alocações de memória faz cada iteração, e quantos bytes pede;
- **`n^k`**: como o tempo cresce com o tamanho. Perto de 1 é linear, perto de 2 é quadrático.

### Tamanhos e preparação

| Escreves | O que corre |
|---|---|
| `fn bench_x()` | o corpo, sem argumentos |
| `fn bench_x(n: int)` | uma vez por tamanho de `--sizes` (por omissão 100, 1000 e 10000) |
| `fn setup_x(n)` e `fn bench_x(v)` | `setup_x` prepara o valor para cada tamanho, fora do tempo medido |
| `fn setup_x()` e `fn bench_x(v)` | igual, com um só valor |

O valor preparado é o mesmo em todas as iterações. Um benchmark que o altere falha, porque cada iteração
mediria outra coisa: trabalha sobre uma cópia. A verificação compara o valor escrito como texto, por
isso não vê uma mudança num objecto que se escreve sempre da mesma maneira.

O corpo é sempre executado, mesmo que ninguém use o resultado. O que o programa escreve no ecrã não
aparece. `spawn` e canais ainda não correm num benchmark (`E0570`).

### Antes e depois

```bash
ayize bench ordena.az --save-baseline antes
# ... muda o código ...
ayize bench ordena.az --baseline antes
```

O segundo comando sai com 1 se algum benchmark piorar mais de 5 % (`--threshold`) **e** os intervalos não
se sobrepuserem. A baseline só vale na máquina onde foi medida. Mede as duas vezes com a máquina parada e
ligada à corrente: uma carga que dure a medição inteira muda a mediana, e nenhuma estatística a tira.
O ensaio que mede os falsos alarmes e a deteção de um atraso de 10 % na tua máquina é o
[`aceita_bench.py`](language-engineering/benchmarks/aceita_bench.py).

Num Mac parado, o ensaio não deu falsas diferenças em 60 comparações e detetou 59 de 60 atrasos. No mesmo
Mac, com outros testes a correr, deu diferença em 19 de 60 comparações do mesmo código e detetou só 38 de
60 atrasos. Não uses o exit 1 como porta de CI numa máquina partilhada.

### Relatórios

```bash
ayize bench ordena.az --out r.json
ayize bench report r.json --format html --out r.html
ayize bench report antes.json depois.json --format markdown
```

O primeiro grava o resultado, o segundo faz uma página com tabelas e barras, e o terceiro compara dois
resultados da mesma máquina, para colar numa PR. Detalhes em [CLI.md](CLI.md#bench-report).

### Contra Python, Rust e Go

```bash
ayize bench init
ayize bench compare --against python
```

O primeiro comando cria `bench/`, com um exemplo que podes trocar pelo teu programa. O segundo corre-o nas
duas linguagens. Para a comparação ser justa:

- usa o mesmo algoritmo em todas, escrito como quem conhece a linguagem o escreveria. Em Python, põe o código
  numa função: no topo do ficheiro as variáveis são globais, e um laço leva mais do dobro do tempo;
- compara o `run` para saber o que custa o programa, e o `total` para saber o que espera quem o corre;
- um laço em Python contra uma função nativa da Ayize não compara linguagens. Marca-o com `asymmetric` e uma
  `note`, ou compara com numpy (`--against numpy`).

Todas as opções: [CLI.md](CLI.md#bench).

## Correr em CI

[`ayize ci`](CLI.md#ci) corre os testes, o `fmt --check` e o `lint` num só passo, e chega para a maior parte dos
projectos. Para escolher as opções dos testes, chama o `ayize test`.

Como `ayize test` devolve **exit ≠ 0** quando algum teste falha, integra-se
diretamente num pipeline. Exemplo (passo de CI):

```bash
# corre todos os testes do projecto; falha o build se algum reprovar ou ficar preso
ayize test --timeout 2m
# dividido por quatro máquinas, cada uma com o seu número
ayize test --timeout 2m --shard 1/4
# (opcional) regista benchmarks como artefacto, sem reprovar o build
ayize bench bench/hot_path.az --out bench.json
```

Para comparar duas versões do próprio `ayize`, `ayize bench f.az --base-ayize <binário>` alterna as rondas das duas
na mesma máquina. É o que a CI da Ayize faz em cada PR, com
[`tools/bench/base-vs-pr.sh`](../ayize-lang/tools/bench/base-vs-pr.sh): o resultado vai para o resumo do job e não o
reprova, porque o runner é partilhado.

Combina com `ayize check` (análise estática) e `ayize lint` (avisos) no mesmo
pipeline para apanhar problemas antes mesmo de correr os testes — ver
[DEBUGGING.md](DEBUGGING.md).

Ver também: [GETTING-STARTED.md](GETTING-STARTED.md) ·
[LANGUAGE.md → Testes](LANGUAGE.md#testes) · [ERRORS.md](ERRORS.md).
</content>
