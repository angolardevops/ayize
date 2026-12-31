# Diagnosticar e depurar na Ayize

A Ayize foi desenhada para **nunca falhar em silêncio**: cada erro tem um código
(`Exxxx`), uma mensagem que aponta a causa raiz, e — em runtime — um **traceback**
com função e linha. Este guia mostra como ler esses diagnósticos, depurar por
`print`, tratar erros como valores (`Result`/`?`/`error`/`context`), e como reagir a
cada **família** de erro.

A lista completa de códigos, com causa e remediação, está em
[ERRORS.md](ERRORS.md). Todos os exemplos aqui correm com `ayize run`.

- [Ler um traceback](#ler-um-traceback)
- [`ayize check`: apanhar erros antes de correr](#ayize-check-apanhar-erros-antes-de-correr)
- [Depuração por `print`](#depuração-por-print)
- [Erros como valores: tratar em vez de rebentar](#erros-como-valores-tratar-em-vez-de-rebentar)
- [Encadear contexto: o módulo `error`](#encadear-contexto-o-módulo-error)
- [Reagir a cada família de erro](#reagir-a-cada-família-de-erro)

## Ler um traceback

Quando um programa falha em runtime, a Ayize imprime o código, a mensagem e a pilha
de chamadas — **a mais recente em cima** (logo a seguir a `main`).

```ayize
fn inner(xs: list<int>, i: int) -> int {
    return xs[i]            // E0502 se i fora dos limites
}
fn outer(xs: list<int>) -> int {
    return inner(xs, 10)
}
fn main() {
    let data = [1, 2, 3]
    print("${outer(data)}")
}
```

```console
$ ayize run traceback.az
error running 'traceback.az': [E0502] index 10 out of range: the list has 3 elements
  traceback (most recent call last):
    main (line 9)
    outer (line 5)
    inner (line 2)
```

Lê-se assim: `main` (linha 9) chamou `outer` (linha 5), que chamou `inner`
(linha 2), onde `xs[10]` rebentou numa lista de 3 elementos. A causa raiz é a linha
2; o índice errado veio de `outer` na linha 5.

> Em recursão infinita (`E0522`), o traceback mostra muitas repetições da mesma
> função — é o sinal claro de que falta um caso base.

Uma função que acaba a chamar outra em posição de cauda (`return outra(x)`) sai da pilha nessa altura, e por
isso não aparece. O traceback diz quantas saíram, no sítio onde estavam:

```console
    main (line 6)
    … 41736 tail calls not shown
    passo (line 2)
```

Para as ver todas enquanto procuras um erro, guarda o resultado numa variável antes do `return`. O mesmo vale para
o `--profile`: o tempo fica na função que está a correr, por baixo de quem fez a primeira chamada.

## `ayize check`: apanhar erros antes de correr

Muitos erros são **estáticos** (`E03xx`/`E04xx`/`E05xx` de análise): `ayize check`
apanha-os sem correr o programa — nomes fora de scope, tipos incompatíveis,
caminhos sem `return`, `break` fora de ciclo, `import` de um módulo que não existe.
Num projecto, sem argumentos, vê todos os ficheiros. Corre-o cedo e em CI.

Como em Go, **variáveis locais não usadas (`E0431`) e imports não usados
(`E0432`) são erros** que tanto o `ayize check` como o `ayize run` recusam —
prefixa a ligação com `_` (`let _x = ...`) se for intencional. Parâmetros não
usados não bloqueiam (só avisam).

```ayize
fn main() {
    print("${y}")          // `y` nunca foi declarado
}
```

```console
$ ayize check undef.az
[E0425] error: name `y` is not in scope
```

O `ayize lint` faz a mesma análise, com um diagnóstico por linha (`ficheiro:linha: …`). Ver o
[README](../README.md#a-toolchain) para a lista de comandos.

### Lints estilo `go vet`

O `ayize lint` (e o `ayize check`) inclui ainda um conjunto de *lints* estilo
`go vet` — construções legais mas suspeitas, reportadas como **avisos** que
**não** bloqueiam `ayize run`:

- `W0002` — código inalcançável (após `return`, `break` ou `continue`);
- `W0004` — variável que faz *shadow* de uma ligação anterior;
- `W0005` — auto-atribuição sem efeito (`x = x`, `a.f = a.f`, `a[i] = a[i]`);
- `W0006` — comparação de um valor consigo próprio (`x == x`, que só muda de resultado com NaN);
- `W0007` — braço de `match` inalcançável (após um curinga ou literal duplicado);
- `W0008` — resultado `Result` ignorado (analogia ao errcheck do Go): trata-o,
  liga-o, usa `?`, ou descarta com `_ = f()`;
- `W0009` — variável `let mut` nunca re-atribuída (mutar contentores não exige `mut`);
- `W0010` — divisão/módulo por zero literal (`a / 0`, `a % 0`; a divisão de decimais dá `inf` e não dispara);
- `W0011` — condição constante (`if true`/`if false`, `while false`);
- `W0012` — comparação com um literal booleano (`x == true` → `x`);
- `W0013` — alias de import redundante (`import x as x`);
- `W0014` — `else` desnecessário após um ramo `if` que diverge;
- `W0015` — operando booleano literal redundante (`x && true`, `!true`);
- `W0016` — chave/elemento duplicado num literal de mapa ou `set{...}`.

```console
$ ayize lint app.az
app.az: [W0006] warning: comparison `x == x` is true unless NaN is involved (to test for NaN use `math.is_nan`)
app.az: [W0008] warning: result of `save` is ignored — handle it, bind it, or use `?` (prefix `_` to discard intentionally)
```

Ver [ERRORS.md](ERRORS.md#lints-estilo-go-vet) para a causa, remediação e um
exemplo de cada.

## Depuração por `print`

A técnica mais rápida: imprimir valores intermédios. `print` aceita interpolação,
por isso podes anotar cada iteração:

```ayize
fn main() {
    let mut acc = 0
    for i in 1..4 {
        acc += i
        print("debug: i=${i} acc=${acc}")
    }
    print("final = ${acc}")
}
```

```console
$ ayize run printdebug.az
debug: i=1 acc=1
debug: i=2 acc=3
debug: i=3 acc=6
final = 6
```

`str(x)` dá a representação textual de qualquer valor (útil para listas/mapas/structs
dentro de uma mensagem). Para um *log* estruturado e com níveis, ver o módulo `log`
em [MODULES.md](MODULES.md).

## Erros como valores: tratar em vez de rebentar

A forma idiomática de **não** deixar um programa rebentar é devolver `Result` e
tratar a falha. Em vez de deixar `10 / 0` disparar `E0501`, valida e devolve um
`Err` que o chamador pode tratar:

```ayize
fn safe_div(a: int, b: int) -> Result<int, string> {
    if b == 0 { return Err("division by zero") }
    return Ok(a / b)
}

fn main() {
    print("${unwrap_or(safe_div(10, 0), 0 - 1)}")    // -1 (tratado)
    print("${unwrap_or(safe_div(10, 2), 0 - 1)}")    // 5
}
```

```console
$ ayize run safediv.az
-1
5
```

Padrões úteis para reagir a um `Result`:

- `unwrap_or(r, default)` — extrai o `Ok` ou usa o default.
- `is_ok(r)` / `is_err(r)` — testa sem desempacotar.
- `match r { Ok(v) => ..., Err(e) => ... }` — trata os dois casos.
- `r?` — propaga o `Err` para o chamador (encadeamento sem ruído).

> Cuidado: `?` só se aplica a um `Result`. Aplicá-lo a outro valor é `E0523` (ou
> `E0510` se o verificador estático o detetar antes).

## Encadear contexto: o módulo `error`

Quando um erro sobe pela pilha, queres **acrescentar contexto sem perder a causa
raiz**. O módulo `error` faz exatamente isso (estilo `errors.Wrap` do Go):

```ayize
import error

fn read_config() -> Result<dyn, Error> {
    return Err(error.new("file not found"))
}

fn start() -> Result<dyn, Error> {
    match read_config() {
        Ok(c)  => { return Ok(c) }
        Err(e) => { return Err(error.wrap("while starting service", e)) }
    }
}

fn main() {
    match start() {
        Ok(_)  => { print("ok") }
        Err(e) => {
            print("error : ${e.to_string()}")
            print("root  : ${e.root().message()}")
        }
    }
}
```

```console
$ ayize run wraperr.az
error : while starting service: file not found
root  : file not found
```

`e.chain()` dá a cadeia inteira (do exterior à raiz), `e.root()` a causa raiz, e
`e.is(substr)` testa se algum elo contém um texto. O módulo `context` complementa
com cancelamento e prazos. Exemplo completo em
[`../ayize-lang/examples/stdlib/errors_context.az`](../ayize-lang/examples/stdlib/errors_context.az).

## Reagir a cada família de erro

| Família | Códigos | Sintoma típico | Como reagir |
|---|---|---|---|
| **Aritmética** | `E0501` (div/mod por zero), `E0521` (overflow), `E0512` (expoente negativo) | rebenta numa operação `/`, `%`, `+`, `**` | valida o divisor/limites antes (ver `safe_div` acima); para potências negativas usa `float` (`2.0 ** -1.0`) |
| **Índices/acessos** | `E0502` (índice fora do alcance), `E0553` (chave ausente no mapa), `E0541` (campo inexistente) | `xs[i]`, `m["k"]`, `p.campo` falham | testa antes (`i < len(xs)`, `m.contains(k)`); ou usa acesso seguro `xs.get(i)` / `m.get(k)` (devolvem `nil`) |
| **Tipos** | `E0510` (operação inválida entre tipos), `E0531` (tipo de argumento errado a função nativa) | `1 + "x"`, `math.sqrt("nope")` | corrige o tipo; anota parâmetros para o `check` apanhar mais cedo |
| **Result/`?`** | `E0523` (`?` em não-Result), `E0524` (Err saiu do programa) | `?` num valor que não é `Result`; um `Err` não tratado | garante que a função devolve sempre `Result`; trata o `Err` no topo com `match`/`unwrap_or` |
| **Pattern matching** | `E0547` (match não-exaustivo) | nenhum braço casou | acrescenta um braço `_` |
| **Métodos/membros** | `E0542` (método inexistente), `E0544` (membro de módulo inexistente), `E0530` (valor não chamável) | `xs.frobnicate()`, `mod.bar()` | confirma o nome em [MODULES.md](MODULES.md) / [LANGUAGE.md](LANGUAGE.md) |
| **Recursão** | `E0522` (limite de recursão) | traceback com a mesma função repetida | adiciona um caso base; ou passa a chamada para a posição de cauda |
| **Tensores/treino** | `E0562` (shape mismatch), `E0549` (loss não-finita NaN/Inf) | `@` com formas incompatíveis; treino diverge | confere as dimensões das matrizes; baixa o learning rate / normaliza os dados |
| **Concorrência** | `E0571` (valor não transferível), `E0576` (deadlock), `E0570` (sem programa a correr) | enviar uma closure por canal, ou usar um struct com um socket depois de o enviar; todas as tarefas bloqueadas; canal fora de `ayize run` | envia dados ou structs; revê quem fecha cada canal; corre via `ayize run` (ver [CONCURRENCY.md](CONCURRENCY.md)) |
| **Assert** | `E0550` | uma asserção de teste falhou | a mensagem do `assert` diz o quê (ver [TESTING.md](TESTING.md)) |

Exemplo de uma divisão por zero não tratada (e como o traceback aponta a causa):

```ayize
fn main() {
    let x = 10
    let y = 0
    print("${x / y}")
}
```

```console
$ ayize run divzero.az
error running 'divzero.az': [E0501] division by zero: 10 / 0
  traceback (most recent call last):
    main (line 4)
```

A remediação completa, código a código, está em [ERRORS.md](ERRORS.md).
</content>
