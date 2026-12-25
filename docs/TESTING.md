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
- [Quando uma asserção falha](#quando-uma-asserção-falha)
- [Organizar testes e fixtures](#organizar-testes-e-fixtures)
- [`ayize bench`: medir desempenho](#ayize-bench-medir-desempenho)
- [Correr em CI](#correr-em-ci)

## `ayize test`: descoberta e asserções

`ayize test ficheiro.az` corre **todas** as funções cujo nome começa por `test_`.
Cada teste usa o builtin `assert(condição, mensagem)`: se a condição for `false`, o
teste falha com a mensagem (código `E0550`).

```ayize
fn add(a, b) { return a + b }
fn mul(a, b) { return a * b }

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
fn test_parse() {
    let n = "abc".to_int()?        // Err: o teste pára aqui
    assert(n == 42, "n should be 42")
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
- Um projecto sem testes sai com `0`. Um ficheiro ou uma pasta pedidos à mão sem testes saem com `1`.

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

## Quando uma asserção falha

A função de teste é marcada `FAIL`, com a mensagem do `assert` e um traceback. O
processo termina com **código de saída ≠ 0** (para a CI reprovar o build).

```ayize
fn add(a, b) { return a + b }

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
      traceback (most recent call last):
        test_add_wrong (line 8)

2 test(s) in 0 ms: 1 passed, 1 failed
```

> A mensagem do `assert` deve dizer **o que** era esperado — é o que aparece no
> relatório de falha. Prefere `"sum of empty list is 0"` a `"assertion"`.

## O que reprova por não verificar nada

Estes erros davam `✓` sem o teste ter corrido ou verificado alguma coisa:

| No ficheiro | O que acontece |
|---|---|
| `test.expect(x)` sem comparação, como `.to_equal(…)` | o teste falha com `E0550` e a linha do `expect` |
| duas `fn test_x()` com o mesmo nome | erro `E0619`: só a última corria |
| `@test`, `@ignore` ou outra anotação numa `fn` | erro `E0618`: não têm efeito; o nome `test_*` é que faz o teste |

O `E0618` e o `E0619` são erros de sintaxe: o ficheiro não corre, nem com `ayize run`, e o `ayize fmt`
deixa-o como está. Um `test.expect` por comparar dentro de uma tarefa `spawn`, ou no topo do ficheiro
fora de um teste, ainda não se detecta.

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

Não há um runner separado nem anotações: um teste é só uma função `test_*` no mesmo
ficheiro do código (ou num ficheiro de teste dedicado que importa o módulo). Para
preparar dados reutilizáveis (*fixtures*), escreve uma função auxiliar normal — não
começa por `test_`, por isso não é corrida como teste — e chama-a dentro dos testes.

```ayize
fn add(a, b) { return a + b }

// fixture: dados reutilizáveis por vários testes (não começa por `test_`)
fn sample_data() {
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

`ayize bench ficheiro.az` corre as funções `fn bench_*()` e reporta o tempo médio
por iteração (`ns/iter`). É a forma de medir o custo de uma função sem cronometragem
manual.

```ayize
fn add(a, b) { return a + b }

fn bench_add() {
    add(2, 3)
}

fn bench_loop_sum() {
    let mut s = 0
    for i in 0..1000 { s += i }
}
```

```console
$ ayize bench calc_bench.az
  bench_add  443 ns/iter  (1000 iters)
  bench_loop_sum  169085 ns/iter  (1000 iters)
```

> Os tempos absolutos variam entre máquinas e execuções; usa-os para **comparar**
> variantes (antes/depois de uma otimização), não como números fixos. Para resultados
> estáveis, corre num ambiente sem carga e compara médias.

Uma função de benchmark deve fazer o trabalho a medir e **não** depender de I/O
externo nem de aleatoriedade sem seed (o determinismo da Ayize ajuda aqui).

## Correr em CI

Como `ayize test` devolve **exit ≠ 0** quando algum teste falha, integra-se
diretamente num pipeline. Exemplo (passo de CI):

```bash
# corre todos os testes do projecto; falha o build se algum reprovar
ayize test
# (opcional) regista benchmarks como artefacto, sem reprovar o build
ayize bench bench/hot_path.az | tee bench-report.txt
```

Combina com `ayize check` (análise estática) e `ayize lint` (avisos) no mesmo
pipeline para apanhar problemas antes mesmo de correr os testes — ver
[DEBUGGING.md](DEBUGGING.md).

Ver também: [GETTING-STARTED.md](GETTING-STARTED.md) ·
[LANGUAGE.md → Testes](LANGUAGE.md#testes) · [ERRORS.md](ERRORS.md).
</content>
