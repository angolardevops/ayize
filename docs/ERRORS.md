# Códigos de diagnóstico do Ayize

Cada falha tem um **código** (`Exxxx`) e uma **mensagem que aponta a causa** — nunca
uma falha silenciosa. Erros de runtime trazem ainda um **traceback** com função e
linha. As mensagens são sempre em inglês (pilar de consistência).

- `E03xx`–`E05xx` (**estáticos**): apanhados por `ayize check`/`ayize lint`, antes de correr.
- `E04xx`–`E06xx` (**runtime**): durante `ayize run`.
- `W000x`: avisos (não bloqueiam).

> O conjunto fechado de códigos de runtime é definido em
> [`ayize-lang/crates/ayize-stdlib/src/codes.rs`](../ayize-lang/crates/ayize-stdlib/src/codes.rs)
> (uma causa por código); os estáticos vivem em `ayize-sema`/`ayize-typeck`. Esta
> página foi verificada contra essa origem e contra a saída real do `ayize 0.1.112`.

Para estratégias de diagnóstico por **família**, ver [DEBUGGING.md](DEBUGGING.md).

- [Análise estática (compile time)](#análise-estática-compile-time)
- [Runtime — os mais comuns (com exemplo)](#runtime--os-mais-comuns-com-exemplo)
- [Runtime — referência completa](#runtime--referência-completa)
- [Avisos](#avisos)

## Análise estática (compile time)

Apanhados por `ayize check` (e alguns só por `ayize lint`) antes de qualquer
execução.

| Código | Causa | Remediação |
|---|---|---|
| `E0317` | a função declara tipo de retorno mas um caminho não retorna | garante um `return` em todos os ramos (incl. o `else`) |
| `E0410` | `dropout` fora de `[0, 1)` | usa uma probabilidade válida |
| `E0411` | conjunto de treino vazio (batch/classificação/instrução) | fornece pelo menos um exemplo |
| `E0425` | nome não está em scope | declara-o com `let`/`fn`, ou corrige o typo |
| `E0431` | variável local nunca usada (`let`/`for`/`match`) — estilo Go | usa-a, remove-a, ou prefixa com `_` (`let _x = ...`) |
| `E0432` | módulo importado nunca usado — estilo Go | remove o `import`, ou usa-o (`mod.fn(...)`) |
| `E0433` | valor de uma expressão calculado e nunca usado (ex.: `fn f(x) { x * 2 }`) — estilo Go | `return <expr>`, declarar o retorno (`-> int`), ou `let` |
| `E0434` | re-atribuição (`x = ..`, `x += ..`) de uma ligação `let` declarada **sem** `mut` (até à v0.4 era o aviso `W0017`); inclui uma closure que re-atribui uma variável de fora. Sai uma vez por ligação, com o caret na declaração. Corre na análise estática (`run`/`check`/`lint`/`build --native`/LSP), ainda não no REPL, em `ayize test` nem em módulos importados | declara a ligação com `let mut x` (o LSP tem a correcção); mutar *através* da ligação (`xs.push(..)`, `p.x = ..`) não precisa de `mut` |
| `E0451` | `break`/`continue` fora de um ciclo | só dentro de `for`/`while`/`loop` |
| `E0515` | braço de `match` que nunca casa: a variante não existe no enum do alvo, o padrão tem o número de campos errado (`Rect(w)` para `Rect(float, float)`), ou é de outro tipo (`"um"` para um `int`, um tuplo de 3 para `(int, int)`). Também num `let`. Só quando o tipo do alvo é conhecido (parâmetro anotado, variável com tipo propagado, construtor); a mensagem lista as variantes (AEP-0039 F2) | corrige o nome da variante, ou o número de campos (`Rect(_, _)`) |
| `E0510` | operação inválida entre tipos (ex.: `1 + "x"`, ou `a + "x"` depois de `let a = 1`: o tipo de uma variável inicializada com um tipo conhecido propaga-se, AEP-0039 F1), ou `let t: int = nil` | corrige os tipos dos operandos |
| `E0513` | *shape mismatch* de tensores (formas incompatíveis em `@`, detetado em compile time) | anota/ajusta as dimensões |
| `E0514` | tipo infinito / recursivo não resolúvel | quebra a recursão de tipos |
| `E0530` | valor anotado como não chamável é chamado | confirma que é uma função |
| `E0560` | o tipo não satisfaz um contrato: falta um método | implementa o método em falta |
| `E0561` | contrato desconhecido referido num `type`, num `impl C for T` ou no bound de um genérico (`fn f<T: C>`) | corrige o nome do contrato; um bound tem de ser um `contract` do módulo, ou `modulo.Contrato` de um importado |
| `E0613` | parâmetro de tipo inválido: sombreia um tipo embutido (`fn f<int>`) ou `impl S<…>` não repete os parâmetros do `struct S` | usa nomes como `T`/`K`/`V`; repete os parâmetros do struct pela mesma ordem |
| `E0617` | tipo desconhecido numa anotação (`x: Foo`, `x: Int`), ou um `map` cuja chave não é `string` | corrige o nome (a dica sugere-o), declara o tipo, ou usa `dyn` |
| `E0624` | um padrão que pode não casar num `let`, parâmetro, `for` ou compreensão (`let [a, b] = xs`). Uma lista pode sempre falhar (AEP-0055) | usa `match`, com um braço para os outros casos |
| `E0625` | nomes de um padrão: o mesmo nome duas vezes, ou alternativas de `\|` que não ligam os mesmos nomes com o mesmo tipo (AEP-0055) | dá nomes diferentes, ou usa `_` |

Exemplo (`E0317`):

```ayize
fn f(n: int) -> int {
    if n > 0 { return n }      // falta o caminho n <= 0
}
fn main() { print("${f(1)}") }
```

```console
$ ayize check noret.az
[E0317] error: function `f` may finish without returning a value
```

Exemplo (`E0431` — variável local nunca usada, estilo Go):

```ayize
fn main() {
    let x = 1      // declarada mas nunca usada → erro
    return 0
}
```

```console
$ ayize check unused.az
[E0431] error: variable `x` is never used (prefix with `_` if intentional)
```

A escotilha de fuga é o prefixo `_`: `let _x = 1` (ou `for _step in 0..10`)
declara a ligação como **intencionalmente** não usada e não dispara o erro.
**Parâmetros** de funções/lambdas não usados são tolerados (apenas aviso
`W0001`), tal como em Go.

Exemplo (`E0432` — import nunca usado):

```ayize
import math       // importado mas `math.` nunca aparece → erro
fn main() { return 0 }
```

```console
$ ayize check unused_import.az
[E0432] error: imported module `math` is never used
```

## Runtime — os mais comuns (com exemplo)

### `E0501` — divisão ou resto por zero

Causa: `a / 0` ou `a % 0` (em inteiros). Remediação: valida o divisor e devolve um
`Err`, ou usa floats se `inf`/`nan` for aceitável.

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

### `E0521` — overflow de inteiros

Causa: um valor não cabe no seu tipo (a aritmética é **verificada** — sem *wrap-around*
silencioso). Vale para o `int` (64 bits) e para os de tamanho fixo: uma conta, um literal
(`let x: u8 = 300`), uma conversão (`u8(300)`), ou um deslocamento maior do que o tipo (`1 << 64`).
Remediação: um tipo mais largo, `float` para grandezas grandes, `T.try_from(x)` para tratar o caso,
ou `wrapping_add`/`T.wrapping(x)` se queres mesmo dar a volta.

```ayize
fn main() {
    let big = 9223372036854775807
    print("${big + 1}")
}
```

```console
$ ayize run overflow.az
error running 'overflow.az': [E0521] integer overflow: 9223372036854775807 + 1
  traceback (most recent call last):
    main (line 3)
```

### `E0502` — índice fora do alcance

Causa: `xs[i]` com `i` fora dos limites de uma lista/tuplo/string. Remediação: testa
`i < len(xs)`, ou usa o acesso seguro `xs.get(i)` (devolve `nil`).

```ayize
fn main() {
    let xs = [1, 2, 3]
    print("${xs[5]}")
}
```

```console
$ ayize run index.az
error running 'index.az': [E0502] index 5 out of range: the list has 3 elements
  traceback (most recent call last):
    main (line 3)
```

### `E0522` — limite de recursão excedido

Causa: recursão demasiado profunda (provável recursão infinita — anti-DoS, em vez de
um *stack overflow* que abortaria o processo). Remediação: adiciona um caso base, ou passa a
chamada para a posição de cauda, que não gasta pilha nem conta para o limite. A nota diz o que
falta fazer ao resultado da chamada. O traceback mostra a mesma função repetida — o sinal claro.

```ayize
fn conta(n) {
    return 1 + conta(n + 1)     // sem caso base
}
fn main() {
    return conta(0)
}
```

```console
$ ayize run recursion.az
error running 'recursion.az': [E0522] recursion limit exceeded (10000); possible infinite recursion
  note: this call to `conta` is not a tail call: `+` still needs its result
  traceback (most recent call last):
    main (line 5)
    conta (line 2)
    conta (line 2)
    ... (repetido até ao limite)
```

Uma recursão infinita **em cauda** (`return conta(n + 1)`) não dá este erro: corre sem parar, como
`while true`.

Num binário de `ayize build --native`, a mesma recursão dá `runtime error [E0522]: recursion too
deep: the native stack limit was reached` e exit 1. O limite é a pilha real da thread principal
(`ulimit -s`), e não 10000 chamadas; o binário não mostra traceback, por isso corre o ficheiro com
`ayize run` para o ver.

### `E0547` — match não-exaustivo

Causa: nenhum braço do `match` casou e não há `_`. Remediação: acrescenta um braço
`_` (ou cobre todas as variantes). Quando o alvo é um enum de tipo conhecido, o
`ayize check` já avisa antes de correr (`W0025`, com as variantes em falta).

```ayize
fn main() {
    let n = 5
    match n {
        0 => print("zero"),
        1 => print("one"),
    }
}
```

```console
$ ayize run match.az
error running 'match.az': [E0547] no match arm matched the value (add a `_` arm)
  traceback (most recent call last):
    main (line 3)
```

### `E0523` — `?` num valor que não é `Result`

Causa: o operador `?` foi aplicado a algo que não é `Ok(_)`/`Err(_)`. Remediação:
garante que a função devolve sempre um `Result`.

```ayize
fn get(flag) {
    if flag { return Ok(1) }
    return 99                  // não é Result quando flag=false
}
fn main() {
    let x = get(false)?
    print("${x}")
}
```

```console
$ ayize run try.az
error running 'try.az': [E0523] `?` applied to a non-Result value (got integer)
  traceback (most recent call last):
    main (line 6)
```

### `E0550` — asserção falhou

Causa: um `assert(cond, msg)` com `cond` falsa, ou outra asserção que não se verificou (`assert_eq`,
`assert_close`, `test.expect(…)`). É o erro que `ayize test` reporta numa falha. Remediação: a mensagem mostra os
valores comparados (ver [TESTING.md](TESTING.md)).

Um teste que chama `test.expect(x)` sem comparar nada (falta o `.to_equal(…)`) também falha com
este código: não verificou coisa nenhuma.

```ayize
fn main() {
    assert(1 + 1 == 3, "math is broken")
}
```

```console
$ ayize run assert.az
Traceback (most recent call last):
  File "assert.az", line 2, in main
        assert(1 + 1 == 3, "math is broken")
        ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
[E0550] assertion failed: math is broken
  1 + 1 == 3
  left:  2
  right: 3
```

### `E0576` — deadlock

Causa: todas as tarefas estão bloqueadas sem progresso possível (a Ayize deteta-o em
vez de pendurar). Remediação: revê quem **fecha** cada canal e a ordem de
envio/receção (ver [CONCURRENCY.md](CONCURRENCY.md)).

```ayize
fn main() {
    let c = chan()
    let v = <- c          // ninguém envia
    print("${v}")
}
```

```console
$ ayize run deadlock.az
error running 'deadlock.az': E0576: the main task is blocked with no progress
```

## Runtime — referência completa

Conjunto fechado, com a causa única de cada código. Núcleo da execução:

| Código | Causa | Remediação |
|---|---|---|
| `E0420` | nome não definido em runtime | declara-o antes de usar |
| *(sem código)* | erro de sintaxe num módulo importado: `SyntaxError: …` com o ficheiro do módulo, e `imported from` com a linha do `import` | corrige o módulo; o `ayize check` do programa também o apanha |
| `E0526` | o programa não tem `fn main` | acrescenta `fn main() { … }`, ou escreve o ficheiro em modo script (instruções no topo) |
| `E0426` | módulo desconhecido, ou atribuição a nome não declarado | usa `let`; confirma o nome do módulo |
| `E0427` | import circular de um módulo: a mensagem mostra o caminho (`a.az -> b.az -> a.az`). O `check` e o `lint` também o dão, no `import` que leva ao ciclo | passa o que os dois módulos partilham para um terceiro; se o ficheiro se importa a si próprio (`tests/calc.az` com `import calc`), muda-lhe o nome |
| `E0500` | erro interno do interpretador (ou do runtime de um binário `build --native`) | é um **bug** — reporta com o exemplo |
| `E0501` | divisão ou resto por zero | valida o divisor |
| `E0502` | índice ou fatia fora do alcance (lista/tuplo/string/bytes) | testa o índice / usa `.get(i)` |
| `E0503` | índice de mapa não é uma string, ou fatia com limites que não são inteiros ou de um valor que não se corta | usa uma chave string / limites inteiros |
| `E0504` | não dá para desempacotar nesse nº de nomes | iguala a aridade do destructuring |
| `E0505` | a condição (de `if`/`while`) não é um booleano | usa uma expressão `bool` |
| `E0510` | operação inválida entre dois tipos | corrige os tipos |
| `E0511` | operador unário (`-`/`!`) no tipo errado | aplica ao tipo certo |
| `E0512` | expoente negativo numa potência inteira | usa floats (`2.0 ** -1.0`) |
| `E0521` | um número que não cabe no seu tipo | um tipo mais largo, `T.try_from(x)` ou `wrapping_*` |
| `E0522` | limite de recursão excedido | adiciona caso base / passa a chamada para a cauda |
| `E0523` | `?` num valor que não é `Result` | devolve sempre `Result` |
| `E0524` | um `Err` propagou para fora do programa | trata o `Err` no topo (`match`/`unwrap_or`) |
| `E0530` | valor não é chamável (não é função) | chama apenas funções |
| `E0581` | nº de argumentos errado numa função, argumentos que um método embutido não usa, um nome dado duas vezes (numa chamada ou num bloco `train`), ou uma chave que o `train` não tem | passa o nº certo, cada nome uma vez |

Structs, mapas, métodos e módulos:

| Código | Causa | Remediação |
|---|---|---|
| `E0540` | acesso a campo num valor que não é struct | confirma que é uma struct |
| `E0541` | a struct não tem esse campo; ou um padrão de struct não menciona todos os campos nem tem `..` | corrige o nome do campo |
| `E0542` | o tipo não tem esse método | confirma o método ([MODULES.md](MODULES.md)) |
| `E0543` | chamada de método inválida sobre o valor | método certo para o tipo |
| `E0544` | o módulo não tem esse membro | confirma o nome ([MODULES.md](MODULES.md)) |
| `E0545` | `len` num tipo não suportado, ou com argumentos | usa `len(x)` em lista/string/tuplo/mapa |
| `E0546` | argumento inválido a um método de lista/coleção | corrige o argumento |
| `E0547` | match não-exaustivo (sem `_`) | adiciona um braço `_` |
| `E0548` | chaves de mapa têm de ser strings | usa chaves string |
| `E0551` | valor não é tuplo nem lista (destructuring) | desempacota só tuplos/listas |
| `E0552` | aridade errada no destructuring | iguala nº de nomes ao tamanho |
| `E0553` | chave/coluna ausente num mapa/frame | testa com `.contains(k)` / `.get(k)` |
| `E0554` | argumento não corresponde ao tipo anotado do parâmetro (verificado em runtime quando a análise estática não o sabe) | passa um valor do tipo anotado, ou corrige a anotação |
| `E0555` | o valor devolvido não corresponde ao tipo de retorno anotado | corrige o `return`, ou a anotação |
| `E0556` | literal de `struct` ou atribuição `p.x = …` não corresponde à declaração (campo desconhecido, em falta ou de tipo errado, ou `P { ..base }` com uma base que não é um `P`) | usa os campos e tipos declarados |
| `E0557` | membro `_`-prefixado de um módulo é privado (não exportado) | expõe uma função pública no módulo |
| `E0559` | limite de alocação excedido: `repeat` acima de 1 GiB, ou um intervalo grande demais | produz os dados por partes, ou percorre o intervalo sem o guardar numa lista |
| `E0566` | o valor não corresponde ao tipo anotado em `let x: T = …` (verificado em runtime quando a análise estática não o sabe) | corrige o valor ou a anotação |
| `E0616` | a função é grande demais (mais de 65 535 instruções, constantes ou registos) | parte-a em funções mais pequenas |

Funções nativas, I/O e formatos:

| Código | Causa | Remediação |
|---|---|---|
| `E0531` | tipo de argumento errado a uma função nativa | passa o tipo esperado |
| `E0533` | falta um argumento a uma função nativa (aridade) | fornece todos os argumentos |
| `E0534` | argumento fora do intervalo/domínio válido | usa um valor no domínio |
| `E0535` | valor não serializável para JSON (uma função, bytes, um infinito ou `NaN`) | remove-o ou converte-o; usa `nil` para escrever `null` |
| `E0536` | erro de leitura/escrita de ficheiro (I/O) | confirma caminho/permissões |
| `E0537` | erro de transporte distribuído/rede (connect/bind/accept/timeout) | confirma que o rank 0 está a escutar, a porta livre, e os peers acessíveis |
| `E0538` | erro de serving / KV-cache paginado (vLLM): sem blocos, sequência inválida, dimensão errada | aumenta `num_blocks`, confirma o `seq_id`/`head_dim` |
| `E0539` | um handle de objecto opaco (Tensor/Var/Gpt/Frame/…) não pode cruzar para código nativo/compilado (AEP-0022 Fase 2) | corre com `ayize run`, ou mantém o handle no interpretador |
| `E0563` | erro de parse/formato (CSV/JSON/safetensors) | valida o ficheiro de entrada |
| `E0564` | pedido HTTP inválido (URL/host/body) | corrige o pedido |
| `E0610` | erro de interop parquet/arrow | confirma o ficheiro/esquema |
| `E0611` | declaração inválida de propriedade num `impl`: `@property fn x(self)` com parâmetros além de `self`, `@setter` sem getter ou sem o parâmetro do valor, dois getters/setters com o mesmo nome, um campo ou método com o mesmo nome, ou uma anotação de método que não é `@property`, `@setter` ou `@pure` | corrige a declaração; renomeia o campo/método em conflito |
| `E0612` | mau uso de uma propriedade: atribuir uma só de leitura (sem `@setter`), chamá-la como método (`x.p()`), ou o setter devolveu `Err` (uma atribuição não tem onde o devolver) | lê-a sem parênteses (`x.p`); acrescenta o `@setter`; para erros que quem chama deve tratar, usa um método (`x.set_p(v)?`) |
| `E0614` | `ffi.open` de uma biblioteca nativa que não foi autorizada | acrescenta-a a `[ffi] allow` no `Ayize.toml`, ou corre com `--allow-ffi=<nome>` |
| `E0615` | uma biblioteca ou função nativa que não existe ou não se consegue carregar, ou uma assinatura não suportada | confirma o nome; para uma biblioteca fora das pastas do sistema usa o caminho, com `/` |
| `E0618` | uma anotação `@nome` desconhecida, ou num sítio onde não tem efeito (um `enum`, um `type`, …) | remove-a; `struct`, `model` e `dataset` aceitam `@model`, `@distributed` e `@checkpoint`, uma `fn` aceita `@pure`, uma `fn test_*` também `@serial`, e uma `fn` sem parâmetros também `@model` |
| `E0619` | duas `fn test_*` com o mesmo nome no mesmo ficheiro: só a última corria | muda o nome de uma delas |
| `E0620` | o processo acabou a meio de um teste: um `os.exit`, um sinal ou uma biblioteca nativa que rebentou | para testar um programa que sai, corre-o com `os.exec` |
| `E0621` | um teste acabou e deixou tarefas `spawn` bloqueadas para sempre, ou ainda a correr 5 s depois | fecha o canal em que esperam, espera por elas com `wait()` ou cancela-as com `cancel()` |
| `E0622` | um teste demorou mais do que o `--timeout` do `ayize test` | vê em que espera (um ciclo sem fim, um canal, a rede), ou aumenta o limite |
| `E0623` | uma função `@pure` que altera um valor, tem um efeito, usa uma função ou um método que não é puro, ou de que não se sabe o tipo | segue a dica: faz um valor novo, passa o efeito para o `main`, marca a outra função, ou escreve o tipo |
| `E0629` | `const` inválido: o valor não é constante (uma lista, uma chamada), o nome volta a ligar-se num `let`, parâmetro ou `for`, depende de si próprio, ou é um `float` num padrão de `match` | usa um literal ou uma conta de literais e outras `const`; dá outro nome à variável local; num `match` com `float`, compara com `==` |
| `E0630` | um `infer` sobre um modelo que tem `predict` e `generate`: não se sabe qual chamar | chama o método, ou declara o tipo do modelo: `m: Predictor` ou `m: Generator` |
| `E0631` | o `train`, o `predict`, o `generate` ou o `embed` de um modelo devolveu um `Err` sem código | a mensagem é a do modelo; para tratar o erro, chama o método ou usa `task.guard` |
| `E0632` | um modelo não faz o que o contrato dele promete, numa verificação do `ayize test --model` | a mensagem diz o que se esperava e o que veio; se for o `ModelCase` a estar incompleto, diz que campo falta |
| `E0640` | um resultado ou um literal que não cabe num `decimal` (28 algarismos) sem arredondar | escolhe onde arredondar: `x.mul(y, dp: 10)`, `x.div(y, dp: 10)`, `x.pow(n, dp: 10)`; ou escreve menos algarismos |
| `E0600`–`E0606` | erros de imagem PPM (cabeçalho/dimensões/maxval/dados truncados) | usa um P6 binário de 8 bits válido |
| `E0590`–`E0599` | erros de compilação de regex (carácter inesperado, `(`/`[` desequilibrado, `\` final, backreferences não suportadas, …) | corrige o padrão |
| `E0588` | regex: o orçamento de passos esgotou-se (um padrão que volta a percorrer o texto vezes sem conta) | simplifica o padrão, ou aplica-o a textos mais curtos |

Treino/tensores:

| Código | Causa | Remediação |
|---|---|---|
| `E0549` | *loss* não-finita (NaN/Inf): o treino divergiu | baixa o learning rate / normaliza dados |
| `E0562` | shape mismatch de tensor/frame | confere as dimensões |
| `E0589` | erro da GPU: falta de memória, falha do kernel ou do driver, ou dispositivo inutilizável depois de um erro fatal | reduz o tamanho do lote ou do modelo; depois de um erro fatal, reinicia o programa |

Concorrência (ver [CONCURRENCY.md](CONCURRENCY.md)):

| Código | Causa | Remediação |
|---|---|---|
| `E0570` | uma op de concorrência precisa de um programa a correr; também dentro de um handler de `http.serve` com `opts.workers`, que corre isolado fora do escalonador | usa `ayize run` (não o REPL); num handler com `workers`, partilha estado por uma `queue` em vez de canais |
| `E0571` | o valor não atravessa um canal (uma função, um buffer), ou é um `struct` com um recurso que já mudou de tarefa | envia dados ou structs; usa o valor na tarefa que o recebeu |
| `E0558` | a função dada a `parallel.go`/`parallel.map` altera uma variável capturada; a mudança perdia-se, porque corre sobre uma cópia | devolve o resultado, ou envia-o por uma `queue` |
| `E0572` | envio num canal já fechado | não envies depois de `close` |
| `E0565` | `close` chamado duas vezes no mesmo canal | fecha-o num só sítio: quem envia |
| `E0573` | esperava-se um canal | passa um canal |
| `E0574` | capacidade de canal inválida | usa uma capacidade ≥ 0 |
| `E0575` | o `spawn` falhou: função desconhecida, ou o SO recusou a tarefa (falta de memória virtual para a stack; com `AYIZE_SCHED=threads`, o tecto de threads por processo; em Linux, o limite de mapeamentos `vm.max_map_count`) | confirma o nome da função; com muitas tarefas, corre sem `AYIZE_SCHED=threads` (sem tecto de threads) ou mantém menos vivas ao mesmo tempo (ex.: um pool fixo de workers a ler de um canal); se a mensagem nomear o `vm.max_map_count`, sobe-o com `sudo sysctl -w vm.max_map_count=262144` |
| `E0576` | deadlock: todas as tarefas bloqueadas | revê quem fecha/envia |
| `E0577` | `close` espera um canal | passa um canal a `close` |
| `E0578` | um caso de envio do `select` não tem valor | dá um valor ao envio |
| `E0579` | aridade errada num construtor de enum. Quando a variante é conhecida, o `ayize check` já o dá antes de correr (AEP-0039 F3) | usa o nº certo de campos |
| `E0580` | `return`/`break`/`continue` num ramo de `if`/`match` usado como expressão | usa `if`/`match` como statement |
| `E0582` | `recv_ok` espera um canal | passa um canal |
| `E0583` | uma ou mais tarefas `spawn` falharam (erro não tratado ou pânico interno) | corrige o erro da tarefa, que vem na mensagem, ou contém-no com `task.guard` |
| `E0584` | `ayize test --leaks`: o teste passou mas deixou contentores em ciclos (inalcançáveis; só o colector os liberta) | parte o ciclo (p.ex. `n.next = nil` no fim) ou guarda a closure fora do escopo que ela captura |
| `E0585` | o programa passou o limite de memória de `AYIZE_MEMLIMIT` | processa os dados por lotes (`data.scan_*`) em vez de os carregar inteiros, ou sobe o limite |
| `E0586` | a tarefa foi cancelada (`t.cancel()`, ou o seu `task.scope` parou) | se era esperado, trata o cancelamento em quem espera pela tarefa |
| `E0587` | o prazo do `task.scope` passou | aumenta o prazo, ou divide o trabalho |

## Avisos

Não bloqueiam a execução (alguns só aparecem com `ayize lint`).

| Código | Significado | Remediação |
|---|---|---|
| `W0001` | **parâmetro** de função/lambda nunca usado (estilo Go: não bloqueia) | prefixa com `_` se intencional (variáveis locais são `E0431`, erro) |
| `W0002` | código inalcançável (depois de `return`, `break` ou `continue`) | remove o código morto |
| `W0004` | uma variável faz *shadow* de uma ligação anterior (de um escopo exterior ou re-`let` no mesmo escopo) | renomeia uma das ligações, ou usa `_` se o descarte for intencional |
| `W0005` | auto-atribuição sem efeito (`x = x`, `a.f = a.f`, `a[i] = a[i]`) | remove a atribuição, ou corrige o lado direito |
| `W0006` | comparação redundante de um valor consigo próprio (`e == e` só é falso com NaN; `e < e` é sempre falso; etc.) | compara valores diferentes, ou remove a comparação; para detectar NaN, usa `math.is_nan(e)` |
| `W0007` | braço de `match` inalcançável (depois de um curinga `_`/ligação, ou literal duplicado) | remove o braço, ou reordena os braços |
| `W0008` | resultado `Result` de uma função do utilizador, ou do `task.guard`, é ignorado (analogia ao errcheck do Go) | trata-o, liga-o (`let r = f()`), usa `?`, ou descarta com `_ = f()` |
| `W0009` | variável declarada `mut` mas nunca re-atribuída — em Ayize a mutação de contentores (`xs.push(..)`, `m[k] = v`) passa por `Rc<RefCell>` e **não** exige `mut`; só a re-atribuição da ligação (`x = ..`) o exige | troca `let mut x` por `let x` |
| `W0010` | divisão ou módulo por zero literal (`a / 0`, `a % 0`) — com inteiros falha em runtime (`E0501`); a divisão de decimais dá `inf` ou `NaN` e não dispara (`1.0 / 0`, `a / 0.0`) | corrige o divisor, ou trata o zero antes da operação |
| `W0011` | condição constante (`if true`/`if false`, `while false`) — ramo redundante ou ciclo morto (`while true` é o ciclo infinito idiomático e **não** dispara) | remove o `if`/ciclo, ou usa uma condição real |
| `W0012` | comparação com um literal booleano (`x == true`, `x != false`, …) | simplifica para `x` ou `!x` |
| `W0013` | alias de import redundante (`import x as x` é igual a `import x`) | remove o `as x` |
| `W0014` | `else` desnecessário após um ramo `if` que diverge (`return`/`break`/`continue`) | tira o corpo do `else` (segue direto a seguir ao `if`) |
| `W0015` | operando booleano literal redundante (`x && true`, `x || false`, `!true`) | simplifica (`x`, ou o literal) |
| `W0016` | chave duplicada num literal de mapa, ou elemento duplicado em `set{...}` | remove o duplicado (o último valor ganha / o elemento é ignorado) |
| `W0026` | o interior de um enum ou de um `Result` contradiz a declaração, com tipos conhecidos: um campo de construtor (`Circulo("s")` para `Circulo(float)`), um `Ok(..)`/`Err(..)` numa função `-> Result<T, E>` (`return Ok("x")` em `-> Result<int, string>`), ou um conflito tirado do `T` de um `?` sobre uma chamada `-> Result<T, E>`. O runtime não verifica o interior de enums nem de `Result`, por isso o programa corre: aviso na edição 2026, erro na seguinte (AEP-0039 F3). Um `int` serve um `float`; um campo genérico (`Algum(T)`) aceita tudo | corrige o valor, ou a anotação |
| `W0027` | `nil` atribuído a uma variável `let mut` de tipo conhecido não-opcional (`let mut a = 1` e depois `a = nil`). Só um `?T` (ou `dyn`) deve guardar `nil` (GAP R11, AEP-0039 F3); aviso na edição 2026, erro na seguinte | declara `let mut a: ?int = 1`, ou usa outro valor |
| `W0028` | uma forma que devolve uma **lista** de bytes, com par no tipo `bytes` (AEP-0041 F3): `s.bytes()`, `bytes(s)`, `io.read_bytes(p)`. Só avisa quando é certo: `x.bytes()` exige que `x` seja um literal ou um nome de tipo `string` conhecido e nunca reatribuído (`QTensor.bytes()` é outro método). `conn.recv` e `r["bytes"]` têm par mas não avisam, porque o tipo do receptor não se conhece. Aviso na edição 2026, erro numa seguinte | `ayize fix` reescreve as duas primeiras; `io.read_bytes` passa à mão para `bytes.read`. |
| `W0029` | instruções fora de `fn main()` num ficheiro que a tem: só o `main` corre, e elas são ignoradas. Um aviso por ficheiro, na primeira. Uma chamada solta a `main()` também conta: o `main` já corre sozinho | passa-as para dentro de `fn main()`, ou tira o `fn main()` para o ficheiro correr como script |
| `W0030` | **`finetune` deprecado**: `finetune m { ... }` é a grafia antiga de `train m { ... }`, com as mesmas chaves e o mesmo resultado (AEP-0053); sai da linguagem na edição seguinte | `ayize fix <ficheiro>` troca a palavra |
| `W0025` | `match` sobre um tipo conhecido sem cobrir todos os casos, nem `_` nem uma ligação; a mensagem dá exemplos do que falta (`(true, Verde)`, `[_]`). Um braço com um campo refutável, `Circulo(0)`, cobre só em parte, e um braço com guarda não conta. O programa corre enquanto esses casos não chegarem ao `match` (aí é `E0547`); aviso na edição 2026, erro na seguinte (AEP-0038, AEP-0039 F2, AEP-0055) | acrescenta os braços em falta, ou `_ =>` |
| `W0024` | um `let mut` com tipo conhecido (propagado do valor, AEP-0039 F1, ou anotado) é reatribuído com um valor de **outro** tipo conhecido (`let mut x = 0` e depois `x = "s"`). `int` ↔ `float` não conta (o runtime alarga). Depois do aviso a variável é `dyn`. É aviso na edição 2026; passa a erro na edição seguinte (AEP-0038) | usa uma ligação nova (`let s = "s"`), ou declara `let mut x: dyn = 0` se a mudança de tipo é de propósito |
| `W0021` | **`type` de registo deprecado** — um `type N { campos … métodos }` (com campos e/ou métodos inline). O `struct`+`impl` atingiu paridade total (contratos, proxy estático, JIT/AOT, LSP); **em v0.5 o `type` de registo passa a erro** | `ayize fix <ficheiro>` reescreve `type` em `struct N { campos }` + `impl N { métodos }` (+ um `impl C for N {}` por contrato) automaticamente |
| `W0022` | **keyword AI inerte deprecada** — `graph`/`dataset`/`checkpoint` avaliam para structs `__kind__`-tagged sem semântica real (o `graph` até descarta os args dos nós); **removidas em v0.5**. (O `model` **não** é demovido — mantém-se como struct de configuração.) | compõe pipelines com `\|>`; usa `data.dataset(...)` e `checkpoint.save(model, path)`/`checkpoint.load(...)` da stdlib |

### Lints estilo `go vet`

`W0002`, `W0004`–`W0016` são *lints* avançados (estilo `go vet`): construções
legais mas suspeitas, reportadas como **avisos** — nunca bloqueiam `ayize run`;
aparecem em `ayize lint` e `ayize check`. São computados sobre a AST (sem
inferência de tipos completa), por isso são fiáveis e sem ruído.

`W0004` — *shadowing*:

```ayize
fn main() {
    let x = 1
    if x > 0 {
        let x = 2      // faz shadow do `x` exterior → aviso
        print("${x}")
    }
    return x
}
```

```console
$ ayize lint shadow.az
shadow.az:4: [W0004] warning: variable `x` shadows an earlier binding
```

`W0005` — auto-atribuição:

```ayize
fn main() {
    let mut x = 1
    x = x              // sem efeito → aviso
    return x
}
```

```console
$ ayize lint selfassign.az
selfassign.az:3: [W0005] warning: self-assignment of `x` has no effect
```

`W0006` — comparação consigo próprio:

```ayize
fn check(x) {
    if x == x { return 1 }   // só é falso com NaN → aviso
    return 0
}
```

```console
$ ayize lint selfcompare.az
selfcompare.az: [W0006] warning: comparison `x == x` is true unless NaN is involved (to test for NaN use `math.is_nan`)
```

(Operandos com chamadas — `g() == g()` — são ignorados: podem ter efeitos.)

`W0007` — braço de `match` inalcançável:

```ayize
fn classify(x) {
    return match x {
        _ => 0
        1 => 1            // inalcançável: o `_` já casou tudo → aviso
    }
}
```

```console
$ ayize lint deadarm.az
deadarm.az: [W0007] warning: unreachable match arm (a previous arm always matches)
```

`W0008` — `Result` ignorado (errcheck): só dispara em chamadas a funções **do
utilizador** anotadas `-> Result<...>` cujo valor é descartado em posição de
statement. Chamadas de stdlib (sem anotação visível) não disparam — conservador —,
excepto o `task.guard`: largar o resultado dele calava um erro de execução.

```ayize
fn save(n) -> Result<int, string> { return Ok(n) }
fn main() {
    save(1)            // resultado ignorado → aviso
    return 0
}
```

```console
$ ayize lint errcheck.az
errcheck.az: [W0008] warning: result of `save` is ignored — handle it, bind it, or use `?` (prefix `_` to discard intentionally)
```

A escotilha de fuga é o descarte explícito: `let _ = save(1)` ou `_ = save(1)`
(ou `save(1)?` / `let r = save(1)`) não disparam.

`W0009` — `mut` desnecessário: uma ligação `let mut` que nunca é **re-atribuída**.
Em Ayize, mutar um contentor (`xs.push(..)`, `m[k] = v`, `r.shuffle(d)`) passa por
`Rc<RefCell>` e **não** exige `mut`; só re-atribuir a própria ligação (`x = ..`,
ou o compound `x += ..`) o exige. O `_`-prefixo silencia o aviso.

```ayize
fn main() {
    let mut total = 0     // nunca re-atribuído (só lido) → aviso
    return total
}
```

```console
$ ayize lint mut.az
mut.az:2: [W0009] warning: variable `total` is declared `mut` but never reassigned (use `let`)
```

`W0010` — divisão/módulo por zero literal: apanha estaticamente o que de outra
forma seria o erro de runtime `E0501`.

```ayize
fn main() {
    let n = 10
    return n / 0          // divisão por zero → aviso (`n` é inteiro: falha em runtime)
}
```

```console
$ ayize lint divzero.az
divzero.az: [W0010] warning: division by zero (fails at runtime unless the dividend is a float)
```

`W0011` — condição constante: `if true`/`if false` (ramo redundante) e `while false`
(ciclo morto). O `while true` é o ciclo infinito idiomático e **não** dispara.

```ayize
fn main() {
    if false { print("nunca corre") }   // condição constante → aviso
    return 0
}
```

```console
$ ayize lint constcond.az
constcond.az:2: [W0011] warning: condition is always false
```

`W0012` — comparação com um literal booleano: `x == true`/`x != false` é o próprio
`x`; `x == false`/`x != true` é `!x`.

```ayize
fn check(x) {
    if x == true { return 1 }   // redundante → aviso
    return 0
}
```

```console
$ ayize lint boolcmp.az
boolcmp.az: [W0012] warning: comparison with a bool literal — simplify to `x`
```

`W0013` — alias de import redundante: `import x as x` é idêntico a `import x`.
Detectado por varredura de tokens (a AST sozinha não distingue `import x` de
`import x as x`); um `import x` simples **nunca** dispara.

```ayize
import math as math       // alias redundante → aviso
fn main() { return math.floor(3.7) }
```

```console
$ ayize lint alias.az
alias.az:1: [W0013] warning: redundant import alias — `import math as math` is the same as `import math`
```

`W0017` foi **promovido a erro**: é agora o `E0434` (ver a tabela acima); o
código `W0017` deixou de ser emitido.

```ayize
fn main() {
    let total = 0
    total = total + 1     // re-atribuição sem `mut`
    print(total)
}
```

```console
$ ayize run total.az
[E0434] error: cannot assign to immutable binding `total`
  hint: declare it with `let mut total`; containers still mutate without `mut` (`xs.push(..)`, `xs[0] = ..`, `p.x = ..`)
```

---

> Alguns códigos são reutilizados em contextos próximos (a mensagem distingue
> sempre o caso concreto). O **shape mismatch** tem dois códigos consoante onde é
> detetado: `E0513` (estático, pelo verificador de tipos com formas anotadas) e
> `E0562` (runtime). Um `Err` não tratado que sai do programa corresponde a `E0524`;
> na CLI, o valor é impresso como `Err(...)` com o conteúdo do erro.
</content>
