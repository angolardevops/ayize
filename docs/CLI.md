# Referência da CLI `ayize`

A `ayize` é a *toolchain* única da linguagem — o equivalente ao `cargo`/`go`:
cria, corre, analisa, formata, testa, mede, resolve dependências, constrói
executáveis e gera documentação. Esta página documenta **todos** os subcomandos
da versão **0.1.112**, com a sintaxe real, as *flags* e transcrições de execuções
reais.

```console
$ ayize --version
ayize 0.1.112
```

```console
$ ayize --help
A toolchain da linguagem Ayize

Usage: ayize <COMMAND>

Commands:
  new          Cria um novo projecto Ayize. Com --lib, cria uma biblioteca (módulo importável)
  add          Adiciona uma dependência ao projecto
  remove       Tira uma dependência do `Ayize.toml` e volta a resolver
  run          Corre um ficheiro .az (chama main()). Sem ficheiro, usa o entrypoint do Ayize.toml
  check        Analisa os `.az` (nomes, tipos, retornos e `import`) sem os correr. Sem argumento, todos os de `src/` e `tests/` do projecto
  fmt          Reescreve os `.az` na forma canónica. Sem argumento, todos os de `src/` e `tests/` do projecto. Um ficheiro com erros de sintaxe fica como estava
  test         Corre as funções `fn test_*()` de um ficheiro .az
  serve        Serve a documentação oficial num browser (`ayize serve doc`)
  completions  Imprime um script de auto-completar para o shell (`bash`, `zsh` ou `fish`)
  repl         Abre um REPL interativo (read-eval-print) com estado persistente
  debug        Depurador nativo: `ayize debug --dap` fala DAP no stdio (lançado pelo editor)
  build        Constrói um executável self-contained em `./build/<name>` (ou, com --native, um binário nativo AOT)
  install      Constrói e instala o executável em `~/.ayize/bin/<name>` (estilo `go install`)
  update       Sobe a versão mínima de cada dependência, no `Ayize.toml`, para a compatível mais alta; mostra o que mudou e actualiza o `Ayize.lock`
  clean        Apaga `build/` e `ayize_modules/` do projecto. Não toca na cache nem em `vendor/`
  ci           Corre `fmt --check`, `lint` e `test`, sempre com `--locked`, e mostra o detalhe do que falhou
  vendor       Copia as dependências git (pelo `Ayize.lock`) para `vendor/` e verifica o hash do conteúdo de cada cópia: a partir daí, `run`/`build` resolvem-nas sem `git` nem rede
  tree         Imprime o grafo de dependências resolvidas (indentado), estilo `cargo tree`
  toolchain    Instala, lista e remove o que o `ayize build --target` usa: runtimes e bibliotecas nativas
  doctor       Verifica a instalação (backend nativo, staticlibs do runtime, linker C, git, dylibs) e diz o comando para resolver o que falta
  publish      "Publica" o pacote (modelo Go): valida build+testes+manifesto e cria uma tag git `vX.Y.Z`
  bench        Corre as funções de benchmark `fn bench_*()` de um ficheiro `.az`
  lint         Linter estático: avisos de imports/variáveis não usados, código morto, shadowing. Sem argumento, em todos os `.az` de `src/` e `tests/` do projecto
  doc          Gera a referência da API (stdlib + pacote actual) em markdown e HTML
  help         Print this message or the help of the given subcommand(s)

Options:
      --edition <EDITION>  Edição da linguagem (AEP-0038). Omissa: a do `Ayize.toml` do projecto (sem campo, a mais antiga suportada) ou, fora de um projecto, a mais recente
  -h, --help               Print help
  -V, --version            Print version
```

**Edição** (`--edition`, [AEP-0038](aep/AEP-0038.md)). A flag é global (vale em qualquer
subcomando, antes ou depois dele). Sem ela, um projecto usa o `edition` do seu
`Ayize.toml` e, sem esse campo, a edição **mais antiga** suportada: actualizar a
*toolchain* nunca muda o comportamento de um projecto. Um ficheiro solto, fora de um
projecto, usa a **mais recente**. Uma edição desconhecida é um erro:

```console
$ ayize run --edition 2099 main.az
ayize: unknown edition `2099` (supported: 2026)
```

Hoje só existe a edição `2026`; a flag e o campo preparam as quebras futuras, que só
entram numa edição nova, com um aviso numa release anterior.

**Que ficheiros.** Sem argumento, `run` e `bench` usam o ficheiro de entrada do
`Ayize.toml` (chave `entry`, default `src/main.az`), na raiz do projecto. `check`,
`lint`, `fmt` e `test` vêem todos os `.az` de `src/` e `tests/`, de qualquer pasta do
projecto, e aceitam também um ficheiro ou uma pasta. Os
comandos de pacote (`add`, `update`, `tree`, `build`, `install`, `publish`,
`run` sem ficheiro) sobem a árvore à procura do `Ayize.toml`.

**Workspaces.** Na raiz de um workspace, `check`, `lint`, `fmt`, `test`, `ci`, `update`, `tree` e `clean` são de
todos os membros, e `run` e `build` do único que é um programa. Com `-p <membro>`, os comandos `run`, `build`, `check`,
`lint`, `fmt`, `test`, `ci`, `add`, `remove` e `update` trabalham nesse membro, a partir de qualquer pasta do workspace;
o `-p` e um ficheiro ou pasta não se juntam. As regras estão no [`PACKAGES.md` §6](PACKAGES.md#6-workspaces).

```console
$ ayize run
ayize: this workspace has several programs: app, gen
  hint: choose one with `-p app`
$ ayize run -p app
3.6
```

> **Convenção:** os exemplos abaixo são transcrições **reais** corridas com a
> `ayize` 0.1.112. As mensagens da CLI estão em inglês (a prosa do manual está
> em português, por convenção do projecto).

Índice:

- **Projecto:** [`new`](#new) · [`clean`](#clean)
- **Desenvolver:** [`run`](#run) · [`check`](#check) · [`fmt`](#fmt) · [`lint`](#lint) · [`test`](#test) · [`ci`](#ci) · [`bench`](#bench) · [`repl`](#repl) · [`debug`](#debug)
- **Dependências:** [`add`](#add) · [`remove`](#remove) · [`update`](#update) · [`tree`](#tree)
- **Distribuir:** [`build`](#build) · [`install`](#install) · [`publish`](#publish) · [`toolchain`](#toolchain) · [`doctor`](#doctor)
- **Documentação & shell:** [`doc`](#doc) · [`serve`](#serve) · [`completions`](#completions)
- **Comandos teus:** [extensões](#extensões)

---

## Projecto

### `new`

Cria a estrutura de um projecto. Sem `--lib`, gera um **binário** (`src/main.az`
com `fn main`); com `--lib`, gera uma **biblioteca** importável (`src/<nome>.az`).

```
Usage: ayize new [OPTIONS] <CAMINHO>

Arguments:
  <CAMINHO>  A pasta do projecto (`.` é a actual). O nome é o último segmento do caminho

Options:
      --lib   Cria uma biblioteca (`src/<nome>.az`) em vez de um binário
  -h, --help  Print help
```

```console
$ ayize new greet --lib
library 'greet' created  (entry: src/greet.az)

$ cat greet/Ayize.toml
[package]
name = "greet"
version = "0.1.0"
edition = "2026"
lib = "src/greet.az"

# Dependências: `ayize add <nome> --git <url>` ou `ayize add <nome> --path <dir>`.
[dependencies]
```

Um binário fica com `entry = "src/main.az"` e corre com `ayize run`. Cada
projecto leva também um `.gitignore` que ignora `build/`, `ayize_modules/` e `.ayize/`. Detalhes do
manifesto e do modelo de pacotes em [`PACKAGES.md`](PACKAGES.md).

- `ayize new .` cria o projecto na pasta actual, com o nome dela.
- A pasta pode já ter ficheiros, e nenhum é alterado. Se existir um `Ayize.toml` ou o ficheiro de entrada, é
  erro. Se já houver um `.gitignore`, o comando diz que linhas faltam.
- O nome de uma biblioteca é um identificador, e não o de um módulo da stdlib: é o que se escreve no `import`.
  O de um programa pode ter também `-`.

```console
$ ayize new meu-pacote --lib
ayize new: `meu-pacote` cannot be imported: a library name is an identifier
  hint: ayize new meu_pacote --lib
```

### `clean`

Apaga `build/` e `ayize_modules/`, que o `ayize` volta a criar. A cache (`~/.ayize/cache`) é comum a todos os
projectos e o `vendor/` pode ser a única cópia sem rede: nenhum dos dois é tocado. As baselines do `ayize bench`
(`.ayize/`) também ficam.

```console
$ ayize clean
removed build, ayize_modules  (11.2 MB)
```

---

## Desenvolver

### `run`

Corre um programa `.az`: faz análise estática primeiro (recusa correr se houver
**erros**; avisos não bloqueiam) e chama `fn main()`. Sem ficheiro, corre o
`entry` do `Ayize.toml` — resolvendo as dependências (lock + cache) antes.

```
Usage: ayize run [OPTIONS] [FICHEIRO]

Arguments:
  [FICHEIRO]

Options:
      --jit   Tenta o backend compilado (JIT LLVM) para o subset numérico; cai no
              interpretador se o programa estiver fora do subset. (Requer build `--features jit`.)
      --profile[=<SAIDA>]  Mede onde o programa gasta o tempo e escreve as pilhas em SAIDA
                           (omissão: perfil.folded, ou perfil.pb com pprof)
      --profile-format <FORMATO>  `folded` (omissão) ou `pprof`
      --profile-hz <HZ>    Amostras por segundo do `--profile` (omissão: 100, de 1 a 1000)
      --trace[=<SAIDA>]    Regista o que cada tarefa fez ao longo do tempo, em JSON para o
                           Perfetto (omissão: traco.json)
      --time               No fim, escreve o tempo, o CPU, a memória e o tempo do colector
      --allow-ffi=<BIBLIOTECA>  Autoriza uma biblioteca nativa para o `ffi.open`, além das do
                           `[ffi] allow` do Ayize.toml. Várias: `--allow-ffi=z,./libgeo.so`
  -h, --help  Print help
```

```console
$ ayize run
hello, world, from greet!
HELLO, AYIZE!
```

**Limite de memória.** Com `AYIZE_MEMLIMIT=512MiB` (ou `2GiB`, `2GB`, um número de bytes) no ambiente,
um programa que passe o limite acaba com o erro `E0585` e exit ≠ 0, em vez de ser morto pelo sistema.
Vale para todos os comandos que correm `.az` e para os binários de `ayize build`, mas não para os de
`ayize build --native`.

O valor de retorno de `main` é impresso quando não é `nil` (útil para
`fn main() -> int { return ... }`):

```console
$ ayize run examples/fib.az
55
```

**`--jit`** tenta o backend compilado (JIT LLVM) para o subconjunto numérico e
cai no interpretador fora dele. O binário instalado não traz a *feature* `jit*`,
por isso cai sempre no interpretador — mas o resultado é o mesmo:

```console
$ ayize run --jit fib.az
[jit: binário sem suporte JIT (rebuild com `--features jit`) — a interpretar]
55
```

**`--profile`** escreve um perfil por amostragem das funções `.az`, uma linha por pilha, que o
`flamegraph.pl`, o `inferno-flamegraph` e o [speedscope](https://www.speedscope.app) abrem:

```console
$ ayize run --profile app.az
profile: 231 samples at 100 Hz → perfil.folded
$ cat perfil.folded
main;carrega 12
main;processa;parse 219
```

Com `--profile-format=pprof`, o ficheiro é o que o `go tool pprof` lê, com as mesmas pilhas:

```console
$ ayize run --profile --profile-format=pprof app.az
profile: 231 samples at 100 Hz → perfil.pb
$ go tool pprof -top perfil.pb           # ou -http=:8080, para o ver no browser
```

Conta o tempo em que cada tarefa corre, não o que passa parada (canais, `sleep`, I/O). O ficheiro é
criado antes de o programa começar e escrito no fim, também depois de um erro ou de `os.exit`; um processo
morto por um sinal não o escreve. Não se combina com `--jit`. Ver o [AEP-0033](aep/AEP-0033.md).

**`--trace`** regista cada mudança de tarefa: quando correu, quando parou, à espera de quê (canal,
`select`, `queue`, I/O) e em que linha, e os `trace.span` do programa. Abre-se no
[Perfetto](https://ui.perfetto.dev) ou em `chrome://tracing`. Sai nas mesmas condições do perfil, e os dois
podem ligar-se ao mesmo tempo:

```console
$ ayize run --trace app.az
trace: 1204 events → traco.json
```

**`--time`** escreve um resumo em `stderr` quando o programa acaba, também depois de um erro ou de `os.exit`:

```console
$ ayize run --time app.az
time:      140.2 ms = startup 3.1 ms + run 137.2 ms
cpu:       31.1 ms (0.22 cores on average)
memory:    11.8 MiB at the peak
collector: 14.4 ms in 200 runs
```

- `startup` é o que vem antes da `main`: dependências, leitura, análise, compilação e imports. O tempo que o
  sistema demora a carregar o `ayize` não conta, nem no `time` nem no `cpu`; o `bench cmd` mede-o.
- `memory` é o pico residente do processo inteiro.
- `collector` é o colector de ciclos, somado em todas as threads.
- Um programa recusado pela análise estática, morto por um sinal, ou parado a meio de uma alocação pelo
  `AYIZE_MEMLIMIT` não tem resumo. Não se combina com `--jit`.

### `check`

Análise estática (nomes, tipos, retornos, `import`, e a sintaxe dos módulos importados) **sem correr**. Sem
argumento, vê todos os `.az` de `src/` e `tests/` do projecto, pela ordem do caminho, também os que nenhum
programa importa. Um ficheiro com erros não pára os outros. Sai com 1 se algum tiver erros; os avisos não contam.

```
Usage: ayize check [OPTIONS] [FICHEIRO|PASTA]

Options:
      --format <FORMATO>  `text` (omissão) ou `json`: um objecto por linha no stdout, com um resumo no fim
      --offline           Não usa a rede para as dependências
      --locked            Falha em vez de alterar o `Ayize.lock`
  -p, --package <MEMBRO>  O membro do workspace a analisar
```

```console
$ ayize check src/main.az
✓ src/main.az: no problems
```

Num projecto:

```console
$ ayize check
  File "src/cart.az", line 1
    import stok
    ^^^^^^^^^^^
[E0426] error: module `stok`: not found (looked for `stok.az` next to the file and `ayize_modules/stok/src/stok.az`; did you run `ayize add stok`?)

src/cart.az: 1 error(s) — static analysis failed.

3 files: 1 error(s), 0 warning(s)
$ echo $?
1
```

- Cada `import` é procurado pelas regras do `run`: a stdlib, a pasta do ficheiro, `src/` (para os de `tests/`)
  e as dependências. Um módulo que não existe é `E0426`, e um
  `import` circular é `E0427`. Um nome que o módulo não tem só dá erro a correr.
- As dependências do projecto onde se está são resolvidas primeiro, como no `run`: pode escrever o `Ayize.lock` e
  usar a rede. O [`--offline` e o `--locked`](#--offline-e---locked) impedem-no.
- Ficam de fora `vendor/`, `ayize_modules/`, `build/`, as pastas escondidas e as ligações simbólicas.
- Uma pasta sem nenhum `.az` é um erro, e não «sem problemas».
- `ayize run` e `ayize build` continuam a analisar só o que o programa alcança.

**`--format json`** (também no `lint`) é para editores e CI. O stdout tem um objecto por linha, e mais nada:

```console
$ ayize check --format json
{"type":"diagnostic","file":"src/a.az","severity":"error","code":"E0425","message":"name `b` is not in scope","line":2,"column":11,"end_line":2,"end_column":12,"hint":null}
{"type":"summary","schema":1,"command":"check","ok":false,"files":7,"errors":1,"warnings":0}
```

- `line` e `column` começam em 1, a coluna conta caracteres, e `end_line`/`end_column` são exclusivos. Os quatro
  são `null` quando não há posição.
- `severity` é `error` ou `warning`. `hint` é a sugestão, ou `null`.
- Decide pelo `code`: o texto de `message` pode mudar. Um erro de sintaxe, ou um ficheiro que não se consegue
  ler, tem `code` `null`, salvo os poucos erros de sintaxe com código (`E0618`, `E0619`).
- Saem todos os diagnósticos; o formato de texto mostra no máximo 50 por ficheiro.
- O resumo é sempre a última linha. Se faltar, o comando não chegou ao fim (por exemplo, as dependências não se
  resolveram): a causa está no stderr.
- Os códigos de saída são os do formato de texto.
- `schema` só sobe quando um campo muda de sentido ou desaparece. Acrescentar um campo não o muda.

### `fmt`

Formatador **canónico** (sem opções de estilo): reparseia para a AST e
reimprime-a. **Reescreve os ficheiros**: sem argumento, todos os `.az` de `src/` e `tests/` do projecto. Com
`--check` não altera nada e falha se algo não estiver formatado (para CI).

Um ficheiro com erros de sintaxe fica como estava, conta como erro e não pára os outros. Com vários ficheiros,
só são nomeados os que mudaram.

```
Usage: ayize fmt [OPTIONS] [FICHEIRO|PASTA]

Options:
      --check  Não escreve: falha se algum ficheiro não estiver formatado
  -h, --help
```

```console
$ cat messy.az
fn  add(a:int,b:int)->int{return a+b}
fn main(){print(add(2,3))}

$ ayize fmt messy.az
formatted: messy.az

$ cat messy.az
fn add(a: int, b: int) -> int {
    return a + b
}

fn main() {
    print(add(2, 3))
}
```

`--check` em ficheiros já formatados sai com `0`; em ficheiros por formatar,
escreve para *stderr* e sai com `1`:

```console
$ ayize fmt --check messy.az
$ echo $?
0
```

### `lint`

A mesma análise do `check`, sobre os mesmos ficheiros e com as mesmas flags, com um diagnóstico por linha no
*stdout*: `ficheiro:linha: [código] error|warning: mensagem`. Os que não têm posição saem sem a linha.
Sai com 1 se houver erros; os avisos não contam.

```
Usage: ayize lint [OPTIONS] [FICHEIRO|PASTA]
```

```console
$ ayize lint src/main.az
✓ src/main.az: no lint findings
```

Com um erro e um aviso:

```console
$ ayize lint dirty.az
dirty.az:4: [W0009] warning: variable `total` is declared `mut` but never reassigned (use `let`)
dirty.az:1: [E0432] error: imported module `math` is never used

dirty.az: 1 error(s), 1 warning(s)
```

### `test`

Corre os testes: as funções `fn test_*()` e as suites `test.describe`/`test.it` do topo do ficheiro.
Sem argumento, os de todos os ficheiros de `src/` e `tests/` do projecto. A `fn main()` não corre. Sai com
código ≠ 0 se um teste falhar ou um ficheiro não carregar. As regras estão no
[TESTING.md](TESTING.md#que-ficheiros-correm).

```
Usage: ayize test [OPTIONS] [FICHEIRO|PASTA]...

Options:
      --filter <TEXTO>   Só os testes cujo nome, com os `describe`, tenha este texto (repetível)
      --tag <ETIQUETA>   Só os testes com esta etiqueta (repetível)
      --shard <I/N>      Só a parte I de N
      --model            Só os casos `@model`: as verificações do contrato de um modelo. É um erro não haver nenhum
  -j, --jobs <N>         Ficheiros ao mesmo tempo; por omissão, tantos quantos os núcleos
      --timeout <TEMPO>  Reprova um teste que demore mais (`500ms`, `30s`, `2m`); por omissão, não há limite
      --fail-fast        Pára no primeiro teste que falhe
      --retries <N>      Repete até N vezes um teste que falhe; se passar, conta como instável (flaky)
      --watch            Volta a correr os testes quando um ficheiro muda
      --leaks            Falha um teste que deixe contentores vivos em ciclos (E0584)
      --procs <N>        Corre até N tarefas `spawn` ao mesmo tempo, dentro de cada ficheiro
      --allow-ffi=…      Autoriza uma biblioteca nativa, além das do `Ayize.toml`
      --allow-empty      Não encontrar nenhum teste deixa de ser um erro
  -p, --package <MEMBRO> O membro do workspace a testar
      --offline          Não usa a rede para as dependências
      --locked           Falha se o `Ayize.lock` não corresponder ao `Ayize.toml`
```

Os ficheiros correm em paralelo; o de um teste marcado com `@serial` corre sozinho. As opções estão explicadas
em [TESTING.md](TESTING.md#escolher-que-testes-correm).

Cada ficheiro corre num processo só para ele, e cada teste só acaba quando acabam as tarefas que criou
(ver [TESTING.md](TESTING.md#cada-teste-é-isolado)).

`--leaks` recolhe os ciclos antes e depois de cada teste e falha o que deixou contentores
inalcançáveis (ver [TESTING.md](TESTING.md#fugas-de-memória-ayize-test---leaks)).

```console
$ ayize test calc.az
✓      test_add_positive
✓      test_add_zero

2 test(s) in 0 ms: 2 passed
```

Sem testes, ou se o `--filter` e o `--tag` não escolherem nenhum, diz porquê e sai com `1`, para que um caminho errado ou uma pasta apagada não
passem por sucesso na CI. Com `--allow-empty`, sai com `0`.

Na raiz de um workspace, corre os testes de cada membro na pasta dele, com o nome antes. Um membro sem testes não é erro, desde que
outro tenha. Um que falha não pára os outros, e no fim diz-se quais falharam:

```console
$ ayize test
core:
tests/price.az
✓      test_price

1 test(s) in 0 ms: 1 passed
app: no tests
gen: no tests
```

Na raiz de um workspace:

- `--filter` e `--tag` só falham se não escolherem nenhum teste em nenhum membro.
- `--fail-fast` pára no primeiro membro que falhe, e diz quais ficaram por correr.
- `--watch` vigia todos os membros, e volta a correr todos quando um ficheiro muda.
- `--jobs` é por membro: os membros correm um de cada vez.

### `ci`

Corre `ayize fmt --check`, `ayize lint --locked` e `ayize test --locked`, por esta ordem. Os três correm sempre,
mesmo que um falhe. Só se mostra o detalhe dos que falharam, e a saída é `1` se algum falhar.

```
Usage: ayize ci [OPTIONS]

Options:
      --offline            Não usa a rede para as dependências
  -p, --package <MEMBRO>   O membro do workspace a verificar
```

```console
$ ayize ci
fmt    ok
lint   ok
test   FAILED

── test ──
tests/dobro.az
✗      test_dobro

── Failures ──────────────────────────────────────────

  FAIL test_dobro
    [E0550] assertion failed: dobro(3)
      traceback (most recent call last):
        test_dobro (line 4)

1 test(s) in 10 ms: 0 passed, 1 failed

ayize ci: 1 of 3 steps failed
```

- Um aviso do `lint` não faz falhar, e não aparece: `ayize lint` mostra-o.
- Um projecto sem testes falha, como no `ayize test`.
- Não há ficheiro de configuração. Quem precisar de outros passos, ou de outras opções, chama os comandos.

### `bench`

Mede as funções `fn bench_*` de um ficheiro. Guia com exemplos:
[TESTING.md](TESTING.md#ayize-bench-medir-desempenho).

```
Usage: ayize bench [FICHEIRO] [--filter TEXTO] [--sizes 100,1000,10000] [--rounds N] [--target-ms N]
                   [--out F] [--save-baseline NOME] [--baseline NOME] [--base-ayize BINARIO] [--threshold PCT]
```

| Flag | Efeito |
|---|---|
| `--filter TEXTO` | só os benchmarks cujo nome contém o texto; se nenhum contiver, é um erro |
| `--sizes a,b,c` | tamanhos para os benchmarks que recebem um (por omissão `100,1000,10000`) |
| `--rounds N` | processos por benchmark (por omissão 10; mínimo 3) |
| `--target-ms N` | milissegundos medidos por benchmark em cada processo (por omissão 100) |
| `--out F` | grava o JSON em `F`, com as amostras brutas (schema `ayize.bench/1`) |
| `--save-baseline NOME` | guarda o resultado em `.ayize/bench/NOME.json`, a partir do directório actual |
| `--baseline NOME` | compara com o resultado guardado; exit 1 se algum benchmark piorou |
| `--base-ayize BINARIO` | corre os mesmos benchmarks noutro `ayize`, uma ronda de cada à vez, e compara; exit 1 se algum piorou. Não se combina com as duas de cima |
| `--threshold PCT` | quanto pode piorar em relação à baseline ou ao outro `ayize` (por omissão 5 %) |

**Medição.** Cada ronda é um processo novo, que aquece, escolhe as iterações para durar `--target-ms`,
reparte-as por 20 lotes e contribui com o tempo do lote mais rápido: o resto da máquina só acrescenta
tempo. Trabalho mais raro do que um lote, como algumas recolhas de ciclos, pode por isso não aparecer. A ordem dos benchmarks roda de ronda para ronda. O resultado é a
mediana desses valores, com o intervalo de confiança de 95 % por bootstrap (seed fixa) e o coeficiente
de variação. As alocações contam-se à parte, depois de medir o tempo.

**Comparação.** Um benchmark piorou quando os dois intervalos não se sobrepõem **e** a mediana subiu
mais do que o limite. Uma baseline de outra máquina (plataforma, CPU ou número de núcleos) é recusada. Uma corrida em que
algo falhou ou piorou não substitui a baseline.

**Avisos.** Máquina com carga acima de metade dos núcleos, nesta corrida ou na da baseline; portátil a bateria; frequência do CPU variável
(em macOS, só o modo de pouca energia; em Linux, um governador que não seja `performance`); medição instável (cv acima de 10 %); corpo
que custa menos do dobro da chamada a uma função vazia, medida no mesmo processo.

**JSON.** O `meta` é igual em `bench`, `bench compare` e `bench cmd`: comando, versão do `ayize`, commit (e se havia
alterações por guardar), data, sistema, CPU, núcleos, carga, alimentação e frequência. O que o sistema não diz
fica a `null`.

**Exit 1:** um benchmark falhou ou piorou, o ficheiro não carregou, ou uma opção não se aplica (as de
`compare`, `train` e `claims` são recusadas aqui, e vice-versa).

### `bench train`

Benchmark de treino de referência ([ADR-0010](adr/0010-energia-medida.md)): treina um GPT com
configuração e seed fixas e mede tokens/s, latência por passo, MFU, pico de memória e energia.
O JSON vai para o stdout; o resumo legível vai para o stderr.

```
Usage: ayize bench train [--preset tiny|small|gpt2-124m] [--steps N] [--peak-tflops X] [--out FICHEIRO]
```

| Flag | Efeito |
|---|---|
| `--preset` | `tiny` (137 k parâmetros, para a CI; default), `small` (12,3 M parâmetros) ou `gpt2-124m` (forma do GPT-2 small, 124 439 808 parâmetros com a cabeça partilhada; ~17 s e ~12 GiB por passo no CPU) |
| `--steps N` | passos cronometrados (o passo de aquecimento não conta) |
| `--peak-tflops X` | pico do device em TFLOP/s; sem ele, `mfu` é `null` |
| `--out F` | grava também o JSON em `F` |

```console
$ ayize bench train --preset small --out r.json
bench train [small] 12271616 params · 814 tokens/s · p50 626.0 ms/step · MFU n/a · energy 43.730 mJ/token
```

Campos principais do JSON (schema `ayize.bench.train/1`): `commit`, `backend`, `dtype`,
`config`, `params`, `tokens_s`, `step_ms_p50`/`p95`, `flops_per_token` (fórmula em
`flops_formula`), `achieved_flops_s`, `mfu`, `peak_rss_bytes`, `joules`, `joules_per_token`,
`energy` (fonte, âmbito e joules por domínio), `loss_first`/`loss_last`.

**Energia.** O medidor junta todas as fontes que existirem na máquina:

- **IOReport** (macOS/Apple Silicon, sem `sudo`): CPU, GPU, ANE e DRAM do SoC;
- **RAPL** (Linux, `/sys/class/powercap`): pacotes de CPU e DRAM. Muitas distribuições só deixam
  ler estes contadores a root;
- **NVML** (Linux, GPUs NVIDIA Volta ou mais recentes): um domínio `gpuN` por placa, lido do
  `libnvidia-ml` que vem com o driver.

Numa máquina Linux com GPU NVIDIA, `energy.source` é `rapl+nvml` e a soma inclui CPU e GPUs.
Fontes ou GPUs presentes mas não medíveis aparecem em `energy.unavailable` com a razão (ex.:
"no total-energy counter (needs Volta or newer)"). Sem nenhum sensor, `energy` e
`joules_per_token` são `null` e `energy_note` diz porquê — nunca uma estimativa. Os contadores
cobrem o pacote, o SoC ou a placa inteiros, por isso incluem outros processos. Resultados de
referência: [BENCHMARKS.md](BENCHMARKS.md).

### `bench compare`

Corre os mesmos programas na Ayize, em Rust, em Go e em Python, e diz quais das diferenças são reais. No
repositório da Ayize usa a suite
[`docs/language-engineering/benchmarks/suite.toml`](language-engineering/benchmarks/suite.toml)
([LE-020](language-engineering/adr/LE-020-provas-publicas-de-desempenho.md)); num projecto teu, a que o
[`bench init`](#bench-init) cria.

```
Usage: ayize bench compare [--suite cpu,conc,net|all] [--against rust,go,python,numpy] [--python P] [--workloads a,b] [--rounds N] [--dir D] [--out F]
```

| Flag | Efeito |
|---|---|
| `--suite` | `cpu` (fib, loop, floats, matmul, tensor, collections, strings, hello), `conc` (chan, spawn), `net` (servidor HTTP `hello`) ou `all`; por omissão todas |
| `--against` | referências: `rust` (`rustc -C opt-level=3`), `go` (`go build`), `python` (`python3 -I`) e `numpy`; por omissão as três primeiras. É erro pedir uma que não existe, ou que nenhum workload escolhido tem |
| `--python P` | o interpretador de `python` e `numpy` (por omissão `python3`); serve para usar um ambiente virtual com numpy |
| `--workloads` | só estes workloads |
| `--rounds N` | rondas por implementação (por omissão 10; mínimo 3) |
| `--dir D` | directório da suite; sem ele, procura `bench/suite.toml` e depois `docs/language-engineering/benchmarks/suite.toml`, a subir a partir do directório actual |
| `--out F` | grava o JSON em `F` (sem ele, o JSON vai para o stdout) |

**Categorias.** Só há veredicto entre pares do mesmo tipo:

| Categoria | Par |
|---|---|
| interpretador contra interpretador | `ayize run` e Python |
| nativo contra nativo | `ayize build --native` e Rust ou Go |
| biblioteca contra biblioteca | workloads com `category = "library"`, e a suite `net` |

Os outros pares são medidos e ficam no JSON, sem veredicto. Uma referência listada em `asymmetric` não faz
o mesmo tipo de trabalho: o resultado sai marcado `ASYMMETRIC`, com a nota que diz porquê.

**Regras.**

- Uma corrida de aquecimento por implementação. Em cada ronda a ordem das implementações roda.
- O tempo total é o do processo inteiro. Em cada ronda corre também o programa vazio de cada linguagem
  (`[startup]` na suite): o `startup` é o tempo dele, e o `run` é a diferença. Se o `run` não se distinguir
  de zero, não tem veredicto.
- O RSS é o pico do processo.
- Mediana com intervalo de confiança de 95 % por bootstrap (seed fixa). `better` e `worse` só quando os dois
  intervalos não se sobrepõem; o resto é `tie`.
- As saídas têm de ser iguais. Se não forem, ou se um programa falhar, não há veredicto e o comando sai com 1.

A variante `ayize-aot` só existe num build com `--features jit`. O relatório diz que programas saltou e
porquê. As versões do Rust, do Go, do Python (e se o JIT dele está ligado) e do numpy ficam no JSON.

**Suite `net`.** Em cada ronda, cada servidor arranca de novo numa porta livre e tem de responder
`200 hello` antes de receber carga. Depois leva 1 s de aquecimento e os segundos definidos na
`suite.toml` de carga medida, em cada modo `keepalive:<ligações>`. O gerador de carga é o mesmo
para todos: Go, só com a biblioteca padrão, na mesma máquina. Mede pedidos por segundo (mais é
melhor), p50 e p99 de latência e o pico de RSS do servidor. Uma ronda com erros (ligação, timeout
ou estado ≠ 200) torna a medição inválida. A referência Rust é só a std, com uma thread por
ligação, e não o tecto do Rust (tokio/hyper).

### `bench init`

Cria `bench/` com uma `suite.toml` e um exemplo pronto a correr em Ayize, Python, Rust e Go. Se algum dos
ficheiros já existir, é erro e nada muda. `--dir D` escolhe outra pasta.

```console
$ ayize bench init
created bench/suite.toml and an example  (run: ayize bench compare)
```

### `bench cmd`

Compara comandos quaisquer: duas versões de um programa, ou dois programas diferentes.

```
Usage: ayize bench cmd "COMANDO" ["COMANDO" …] [--rounds N] [--out F]
```

```console
$ ayize bench cmd "sleep 0.05" "sleep 0.1"
2 commands, 10 rounds

                      time         95% interval    cv      cpu   memory
  [1] sleep 0.05   57.2 ms    55.4 ms – 58.2 ms  2.7%  1.40 ms  1.5 MiB  ██████████▋
  [2] sleep 0.1   107.4 ms  106.2 ms – 107.6 ms  1.0%  1.33 ms  1.5 MiB  ████████████████████

`better`/`worse` only when the 95% intervals do not overlap (ratio below 1 = [1] uses less)
  [1] vs [2]  time better (0.53×)  cpu tie (1.05×)  rss tie (1.00×)
```

- Cada comando corre uma vez para aquecer e depois `--rounds` vezes (por omissão 10; mínimo 3), em ordem
  rotativa. O tempo é o do processo inteiro, arranque incluído.
- O primeiro compara-se com cada um dos outros. Com um só comando, mede-o sem veredicto.
- Os comandos correm **sem shell**, para o tempo dela não se somar ao deles. As aspas funcionam; `|`, `>`, `$` e
  `*` são um erro que sugere `sh -c '…'`. Para uma variável de ambiente: `env NOME=valor comando`.
- Um comando que não saia com 0 é um erro. As saídas não se comparam: se os dois deviam dar o mesmo, confirma-o
  antes.
- `--out` grava o JSON com todas as amostras. CPU e memória não existem em Windows.

### `bench report`

Mostra um JSON gravado com `--out`, de qualquer modo do `bench` excepto o `train`. Com dois, compara-os.

```
Usage: ayize bench report RESULTADO.json [MAIS-NOVO.json] [--format text|markdown|html] [--out F]
```

```console
$ ayize bench report r.json --format html --out r.html
report → r.html
```

- O relatório não mede nada: mostra o que está no ficheiro, com a máquina, o commit e o comando que o
  reproduz. As derrotas, as falhas e as notas aparecem sempre.
- As barras começam em zero e mostram a mediana. Só se comparam dentro da mesma tabela.
- O HTML é um ficheiro só, sem scripts, e abre sem rede.
- Dois ficheiros têm de vir do mesmo modo e da mesma máquina; senão, é um erro. `better` e `worse` só quando os
  intervalos não se sobrepõem. Ao contrário do `--baseline`, não há limite de 5 % nem exit 1 se piorar.

### `bench claims`

Verifica as afirmações de desempenho de [`docs/claims.toml`](claims.toml) contra os JSON de
`bench compare` que cada uma cita. Uma afirmação falha se os resultados forem de outra plataforma
ou de outra versão do `ayize`, se tiverem sido medidos com a árvore suja, se a medição for inválida
ou se o limiar não se verificar. A CI corre este comando: uma afirmação que deixa de ser verdade
faz a CI falhar até ser re-medida ou retirada da documentação.

```console
$ ayize bench claims
PASS aot-fib-rss-vs-go — better: rss ayize-aot … vs go …
```

Relações: `better` (o IC da Ayize fica todo abaixo do da referência), `not_worse` (os IC
sobrepõem-se ou a Ayize é melhor), `ratio_le` e `ratio_ge` (mediana da Ayize ÷ mediana da
referência ≤ ou ≥ `ratio`). Métricas: `time` e `rss` (CPU), e `rps`, `p50_us`, `p99_us` e `rss`
(rede). Em `rps` mais é melhor; nas outras, menos.

### `repl`

REPL interativo (read-eval-print) com estado persistente entre linhas
(variáveis, funções, imports). Entrada multilinha automática enquanto houver
chavetas/parênteses por fechar. `:help` para ajuda, `:quit` (ou Ctrl-D) para sair.

```
Usage: ayize repl
```

```console
$ ayize repl
Ayize 0.1.112 — REPL.  Escreve uma expressão ou statement.  :help · :quit
ayize> let x = 21
ayize> x * 2
42
ayize> fn dobro(n: int) -> int { return n * 2 }
ayize> dobro(x)
42
ayize> :quit
```

### `debug`

Depurador nativo sobre o *Debug Adapter Protocol*. `ayize debug --dap` fala DAP no
stdin/stdout. Quem o lança é o editor: a extensão VSCode/Antigravity regista o tipo
`ayize`, e F5 num `.az` depura o ficheiro actual. Tens breakpoints de linha (também em
módulos importados), step in/over/out, pause, a pilha, as variáveis locais expansíveis e a
avaliação de expressões. Cada tarefa `spawn` aparece como uma thread. O modelo é all-stop.
O stdout/stderr do programa chega à Debug Console.

```
Usage: ayize debug --dap
```

Configuração (`launch.json`):

```json
{ "type": "ayize", "request": "launch", "name": "Ayize: depurar", "program": "${file}", "stopOnEntry": false }
```

Limites: só macOS/Linux, e o programa lê um stdin vazio. Só pára em statements, por isso
um breakpoint numa linha sem statement nunca dispara. Não há breakpoints condicionais nem
paragem em excepções. As variáveis e a avaliação só existem na tarefa parada. Os workers
de `parallel.*` e o `spawn go` nunca param. Corre sempre no interpretador.

---

## Dependências

> Modelo de ecossistema completo (manifesto, lockfile, cache git, publicação) em
> [`PACKAGES.md`](PACKAGES.md). Aqui ficam só a sintaxe e a saída dos comandos.

### `--offline` e `--locked`

São aceites por `run`, `test`, `check`, `lint`, `build`, `install`, `vendor`, `tree` e `bench`, e podem usar-se
juntas. Numa CI, usa `--locked`: o que se testa é o que está no repositório.

| Flag | Garante | Falha quando |
|---|---|---|
| `--offline` | o gestor de pacotes não usa a rede | falta um commit em `vendor/` e na cache |
| `--locked` | o `Ayize.lock` não muda | não existe, ou não corresponde ao `Ayize.toml` |

```console
$ ayize run --offline
ayize: dependency resolution failed: `greet` v1.2.0 is not in the cache, and --offline does not use the network
  hint: run `ayize vendor` once with network access, and commit vendor/

$ ayize run --locked
ayize: dependency resolution failed: Ayize.lock is out of date, and --locked does not change it:
  greet  v1.2.0 → v1.5.0
  hint: run `ayize run` without --locked, and commit Ayize.lock
```

- Sem dependências, um projecto sem lock passa no `--locked`: não há nada para fixar.
- O `--locked` sozinho pode usar a rede, para descarregar os commits que o lock fixa.
- O `run` e o `bench` com um ficheiro explícito e o `build --native` só resolvem as
  dependências quando recebem uma destas flags. Verificam então as do projecto onde se está.
- `ayize add --offline` aceita `--path`, ou uma versão que já esteja na cache; sem `--tag` nem `--rev` é erro.
  `ayize update --offline` é sempre erro: procurar versões novas é o seu trabalho.
- `add`, `remove` e `update` não aceitam `--locked`: existem para mudar o lock.
- Nenhuma das duas impede o **programa** de usar a rede.

### `add`

Adiciona uma dependência ao `Ayize.toml` e resolve o grafo, escrevendo o
`Ayize.lock` e materializando `ayize_modules/`. Quatro formas: só o endereço
(`github.com/u/axum[@v1.2.0]`, e o nome vem do `Ayize.toml` do pacote), local (`--path`),
git por *flags* (`--git` + `--tag`|`--rev`) e git por *spec* curto (`<url>@<tag>`).

```
Usage: ayize add [OPTIONS] <NOME> [SPEC]

Arguments:
  <NOME>  O nome da dependência, ou o endereço do repositório (`github.com/u/axum[@v1.2.0]`)
  [SPEC]  `<url>@<tag>` (forma curta para uma dependência git), em alternativa às flags

Options:
      --path <PATH>  Caminho local para o pacote (uma directoria com `Ayize.toml`)
      --git <GIT>    URL git da dependência
      --tag <TAG>    Tag git (semver), ex.: `v1.2.0`
      --rev <REV>    Commit git exacto (full ou short SHA)
      --offline      Não usa a rede: a versão pedida tem de já estar na cache
  -p, --package <MEMBRO>  O membro do workspace que a passa a ter
  -h, --help         Print help
```

```console
$ ayize add greet file:///tmp/ayize-pkg-demo/greet@v0.1.0
added 'greet'  (git = "file:///tmp/ayize-pkg-demo/greet", tag = "v0.1.0")  →  import greet
```

Uma versão que não existe ou um conflito deixam o `Ayize.toml` e o lock como estavam, e as outras
dependências não mudam de versão. Um `--git` sem `--tag` nem `--rev` escreve a versão estável mais alta.

As formas equivalentes:

```console
$ ayize add file:///tmp/ayize-pkg-demo/greet@v0.1.0
$ ayize add greet --git file:///tmp/ayize-pkg-demo/greet --tag v0.1.0
$ ayize add utils --path ../utils
```

### `update`

Sobe a versão mínima de cada dependência directa com `tag`, no `Ayize.toml`, para a versão compatível
mais alta, e actualiza o `Ayize.lock`. As dependências com `rev` ou `path` não mudam. As regras de
compatibilidade estão no [`PACKAGES.md` §2.1](PACKAGES.md#21-que-versão-se-usa).

```
Usage: ayize update [-p <MEMBRO>]
```

```console
$ ayize update
greet  v1.2.0 → v1.5.3
json2  v0.3.1 (up to date; v0.4.0 exists, not compatible)
```

### `remove`

Tira uma dependência do `Ayize.toml`, volta a resolver e actualiza o `Ayize.lock`. O resto do manifesto fica
igual, com os comentários. Se algum ficheiro de `src/` ou `tests/` ainda a importa, avisa:

```console
$ ayize remove greet
removed `greet`
warning: src/main.az still imports it
```

### `vendor`

Copia as dependências git fixadas no `Ayize.lock` para `vendor/<nome>/`, verifica
o hash do conteúdo (`checksum`) de cada cópia e escreve `vendor/modules.txt`. Com
o lock presente, a resolução passa a usar as cópias sem chamar o `git`. As
dependências `path` não são copiadas. Ver [`PACKAGES.md` §3.1](PACKAGES.md).

```
Usage: ayize vendor [--offline] [--locked]
```

```console
$ ayize vendor
vendored 1 git dependency(ies) into vendor/ (content hashes verified)
```

Se a cache ou uma cópia em `vendor/` mudar depois do lock:

```console
$ ayize run
ayize: dependency resolution failed: checksum mismatch for dependency `greet`: Ayize.lock pins sha256:…, but the vendor/ copy at …/vendor/greet hashes to sha256:…. …
```

### `tree`

Imprime o grafo de dependências resolvidas (indentado), com o SHA fixado de cada
dependência git, estilo `cargo tree`.

```
Usage: ayize tree [--offline] [--locked]
```

```console
$ ayize tree
app
  greet@f15dcfc3482d
```

---

## Distribuir

### `toolchain`

Gere o que o [`build --target`](#build-target) usa: um runtime por alvo e, para o
[`build --native --target`](#build---native---target), as bibliotecas nativas dele.

```
Usage: ayize toolchain add <ALVO> [--native]
       ayize toolchain add --file <PACOTE>
       ayize toolchain list
       ayize toolchain remove <ALVO>
```

> **Ainda não há pacotes publicados.** A v0.54.0 não os traz, e falta a chave que os assina. Até à primeira
> release que os inclua, o `toolchain add` dá erro.

`add <alvo>` descarrega da release desta versão do `ayize`. `add --file` instala um pacote `.aytc` já
descarregado, sem rede. Fica em `~/.ayize/lib/<triple>/`, em `runtime.aytc` ou `native.aytc`. Com `--native`,
descarrega as bibliotecas nativas em vez do runtime. `remove` tira os dois.

```console
$ ayize toolchain list
linux-x64    x86_64-unknown-linux-musl    not installed
linux-arm64  aarch64-unknown-linux-musl   installed, ayize 0.54.0
```

Cada pacote é assinado (Ed25519) e verificado ao instalar **e em cada `build`**. É recusado se foi alterado, se
não foi assinado pela chave das releases, ou se é de outra versão do `ayize`. Não há opção para saltar a
verificação. Um `ayize` compilado da fonte só aceita os runtimes da release com a mesma versão.

### `doctor`

Verifica o que esta instalação consegue fazer e, para o que falta, mostra o comando que o
resolve. Não muda nada. Verifica:

- a versão, o alvo e as features com que o `ayize` foi compilado;
- se o backend nativo (LLVM) está no binário;
- onde estão as staticlibs do runtime e se têm o carimbo de ABI certo;
- o linker C (`$CC` ou `cc`);
- o `git`, para as dependências git;
- se o próprio `ayize` só liga bibliotecas do sistema, ou se depende de dylibs de
  `/opt/homebrew`, `/usr/local` ou de outro sítio que não existe numa máquina limpa.

```
Usage: ayize doctor
```

```console
$ ayize doctor
✓ ayize 0.52.0 (aarch64-apple-darwin) — features: jit, sql
✓ native backend: LLVM 18 linked into this binary
✓ runtime libayize_rt.a: /Users/me/.ayize/lib/aarch64-apple-darwin/libayize_rt.a
✓ runtime libayize_rt_std.a: /Users/me/.ayize/lib/aarch64-apple-darwin/libayize_rt_std.a
✓ C linker: cc (Apple clang version 21.0.0 (clang-2100.1.1.101))
✓ git: git version 2.56.1 (git dependencies in Ayize.toml)
✓ self-contained: ~/.ayize/bin/ayize links only system libraries
```

`✓` está bem, `!` é um aviso e `✗` é uma peça em falta para uma funcionalidade compilada.
Só um `✗` faz o `doctor` sair com erro (exit 1). Um `!` funciona nesta máquina, mas não
noutra, ou é uma funcionalidade opcional que falta. Por baixo de cada `!` e `✗` vem uma linha
`fix:` com o comando a correr.

### `build`

Constrói um executável **self-contained** em `./build/<name>`: embebe o programa,
os módulos irmãos e as dependências resolvidas (lock + cache), cada uma com os seus
ficheiros internos. O binário corre sem o código-fonte e sem a `ayize` instalada, e os
`import` resolvem-se como no `ayize run`.

```
Usage: ayize build [-p <MEMBRO>] [--target <ALVO> | --all-targets]
```

```console
$ ayize build
built app → /tmp/ayize-pkg-demo/app/build/app

$ ./build/app
hello, world, from greet!
HELLO, AYIZE!
```

O binário é portável — copia-o para outro lado e corre na mesma:

```console
$ cp build/app /tmp/app-standalone
$ /tmp/app-standalone
hello, world, from greet!
HELLO, AYIZE!
```

O programa lê-se da memória: o executável não escreve em disco, e corre num contentor só de leitura. Só
importa os módulos que traz.

#### `build --target`

Gera o executável para outra plataforma, com o runtime dela instalado pelo [`toolchain`](#toolchain):

```console
$ ayize toolchain add linux-arm64
$ ayize build --target linux-arm64
built app for linux-arm64 → /tmp/ayize-pkg-demo/app/build/linux-arm64/app
```

- Alvos: `linux-x64`, `linux-arm64`, `macos-arm64`, `macos-x64`, `windows-x64`, `wasm`, ou o triple. O estado de cada um
  está no [README](../README.md#construir-para-outras-plataformas).
- O resultado fica em `build/<alvo>/<nome>`, com `.exe` em Windows e `.wasm` em WebAssembly.
- `--all-targets` gera um por cada alvo instalado. Se um falhar, os outros geram-se na mesma, e o comando sai
  com erro e diz quais falharam.
- O mesmo projecto dá os mesmos bytes, seja qual for a máquina que o constrói.
- **Linux:** o executável é estático (musl) e corre em qualquer distribuição. Por isso não carrega bibliotecas
  nativas: um projecto com `[ffi]` é recusado. HTTPS precisa dos certificados do sistema, que uma imagem
  `scratch` não tem: copia-os, ou indica o ficheiro em `SSL_CERT_FILE`.
- **macOS:** a assinatura é ad-hoc. Chega para correr, mas um programa descarregado pelo browser é bloqueado
  até o assinares com o teu Developer ID (`codesign -f -s …`) e o notarizares.
- **Windows:** o executável não vem assinado. O `signtool` pode assiná-lo depois. `[ffi]` também é recusado, e
  `os.signal` tem `INT` (Ctrl-C) e `TERM` (fecho da janela da consola).
- **WebAssembly:** ver [`build --target wasm`](#build---target-wasm).
- Com `--native`, gera código nativo: ver [`build --native --target`](#build---native---target).

#### `build --target wasm`

Gera um módulo WebAssembly (`wasm32-wasip1`), que corre num runtime WASI como o `wasmtime`:

```console
$ ayize toolchain add wasm
$ ayize build --target wasm
$ wasmtime run build/wasm/app.wasm
$ wasmtime run --dir=. --env MODO=teste build/wasm/app.wasm um dois   # com a pasta actual, ambiente e argumentos
```

- **Ficheiros:** o programa só vê as pastas que lhe deres com `--dir`. O que escreve em ficheiros temporários usa
  `$TMPDIR` ou `/tmp`, que também tens de dar.
- **Não há** rede, processos, sinais, `[ffi]` nem tarefas (`spawn`, `parallel.go`, `time.after`). Usá-los dá um
  erro que diz o que falta, p. ex. ``[E0575] … is not available on wasm32-wasip1``. O `parallel.map` funciona, em
  sequência.
- **Recursão:** as chamadas normais têm o limite de sempre (10 000). As que passam por um callback (um `map` cuja
  função volta a chamar `map`) têm 128, porque gastam a stack do runtime WASI.
- **SQLite:** o módulo não vê o lock de um `ayize` nativo. Não escrevas na mesma base de dados com os dois ao
  mesmo tempo.
- **Desempenho:** num Apple M5 Pro, com o `wasmtime` 52, um `fib(32)` levou 1,7 vezes o tempo do executável nativo
  e um ciclo de escritas num mapa 1,2 vezes. A primeira corrida demora mais cerca de um segundo, a compilar o
  módulo; as seguintes usam a cache do `wasmtime`.
- O módulo tem cerca de 8 MB, porque leva o interpretador.

#### `build --native` (AOT)

Com `--native`, compila um `.az` para um **binário nativo** (AOT, AEP-0019 Fase 3) via
ficheiro-objecto LLVM + um linker (o `cc` do sistema, para a própria máquina) — um executável (ELF em Linux, Mach-O em macOS)
que corre sem qualquer toolchain Ayize.

```
Usage: ayize build --native [FICHEIRO] [-o OUT] [--cpu base|native]
       ayize build --native [FICHEIRO] --target <ALVO> [-o OUT]
       ayize build --native [FICHEIRO] --all-targets
```

```console
$ ayize build --native fib.az -o fib
built native binary → fib
$ ./fib
6765
```

Desde a **Fase 4** (1.ª fatia), `--native` também suporta **strings** e **`print`** — um
hello-world compila para nativo. O binário liga contra um runtime mínimo (`libayize_rt.a`,
refcount + alocador) que é embebido no executável; corre standalone (só libc + runtime):

```console
$ cat hello.az
fn main() { print("hello, " + "world") }
$ ayize build --native hello.az -o hello
built native binary → hello
$ ./hello
hello, world
$ ayize run hello.az            # interpretador — MESMA saída
hello, world
```

A saída do binário é EXACTAMENTE a do interpretador (`ayize run`) e a do JIT (`ayize run
--jit`) — incluindo a formatação de floats (forma curta de round-trip; `print(0.1 + 0.2)` →
`0.30000000000000004`).

**Limitação (subset compilável):** compila uma parte da linguagem: números, strings, `bytes`, listas, mapas,
conjuntos, structs, closures, `Result`/`?` e grande parte da stdlib, incluindo o `ffi`. Ficam de fora, por
exemplo, tarefas e canais, `assert`, `print` com vários argumentos, os números de tamanho fixo (`u8`,
`i32`, `f32`, …), os operadores de bits, `P { ..p }`, as compreensões de mapa e `with`/`without` fora das
listas de `int` ou `float`. O `main` pode devolver um número, um
`bool`, um `Result` (um `Err` sai com `E0524` e código 1) ou nada. Um programa fora do subset dá um **erro
claro** e NÃO produz binário (o AOT é *opt-in*, sem fallback silencioso):

A mensagem diz que função sai do subset e em que linha:

```console
$ ayize build --native uses_channels.az
ayize build --native: native build: this function is outside the compiled subset:
  `main`, line 2: let c = chan(1)
The native backend does not compile this yet (docs/CLI.md, `build --native`, lists what it does); `ayize run` runs the program as it is.
```

Uma função com nome usada como valor (`http.serve(addr, handler)`, `xs.map(dobro)`) compila: é
tratada como a closure que lhe passa os argumentos.

**Erros no binário nativo.** Uma verificação de runtime que falha (overflow, divisão por zero,
índice fora de limites, erro de tipo dinâmico) pára o programa nesse ponto com o código
`E05xx` e exit 1, como o interpretador. Há mais dois casos:

- **Recursão demasiado funda:** o binário sai com `[E0522]` e exit 1, em vez de *stack
  overflow* (SIGSEGV). O limite é a pilha real da thread principal (`ulimit -s`, 8 MiB por
  omissão, menos 1 MiB de folga), por isso a profundidade máxima depende do tamanho das
  frames. Uma função escalar simples passa largamente os 10 000 níveis em que o interpretador
  pára. A verificação custa uma comparação por chamada e não tem custo mensurável no `fib`.
  As chamadas em posição de cauda não gastam pilha, como no interpretador (AEP-0059).
- **Erro interno do runtime** (um bug nosso): o binário sai com `[E0500]` e exit 1, em vez de
  abortar com SIGABRT.

Nos dois casos não há traceback no binário. Corre o mesmo ficheiro com `ayize run` para o ver.

**Para que CPU.** Por omissão (`--cpu=base`), o binário só usa instruções que todas as máquinas da mesma
arquitectura têm: `x86-64` e ARMv8-A em Linux, M1 em macOS arm64. Com `--cpu=native` usa as desta máquina:
código numérico pode ficar mais rápido, mas o binário pode não arrancar numa CPU mais antiga.

```console
$ ayize build --native fib.az --cpu=native
```

**Builds reprodutíveis.** O mesmo código dá o mesmo ficheiro, byte a byte, seja qual for a pasta de
trabalho, o nome em `-o`, a pasta temporária ou a pasta onde o `ayize` está instalado. A garantia
vale para o mesmo `ayize` (com as suas staticlibs), o mesmo linker C e, em macOS, o mesmo SDK: o
linker faz parte do resultado. Com `--cpu=native`, a CPU também.

```console
$ ayize build --native fib.az -o a
$ ayize build --native fib.az -o b
$ cmp a b    # sem saída: são iguais
```

**Numa máquina sem o checkout.** O `--native` precisa de duas coisas fora do programa: um
`ayize` com o backend LLVM (feature `jit`) e as staticlibs do runtime (`libayize_rt.a`,
`libayize_rt_std.a`). A instalação feita por `tools/release/install-native.sh` traz as duas:
o LLVM fica ligado estaticamente ao binário e as staticlibs ficam em
`~/.ayize/lib/<triple>/` (ou `$AYIZE_HOME/lib/<triple>/`), onde o `ayize` as procura primeiro.
Na máquina que **constrói** só é preciso um linker C (`cc`: as Command Line Tools em macOS,
`build-essential` em Linux); o binário produzido não precisa de nada na máquina que o **corre**.
Só se liga uma staticlib com o carimbo de ABI do compilador que a usa: uma de outra versão é
saltada, e a procura continua no `target/` do checkout. Se o `--native` falhar, o
[`ayize doctor`](#doctor) diz qual das peças falta.

Um `ayize` sem a feature `jit` recusa o `--native` de forma limpa.

#### `build --native --target`

Gera código nativo para outra plataforma, com as bibliotecas dela instaladas pelo [`toolchain`](#toolchain):

```console
$ ayize toolchain add linux-arm64 --native
$ ayize build --native fib.az --target linux-arm64
built native binary for linux-arm64 → build/linux-arm64/fib
```

| Alvo | Gera-se em | Linker |
|---|---|---|
| `linux-x64`, `linux-arm64` | macOS e Linux | nenhum: o `lld` vem dentro do `ayize` |
| `macos-arm64`, `macos-x64` | só num Mac, de qualquer dos dois tipos | o `cc` das Command Line Tools, com o SDK da Apple |
| `windows-x64` | ainda não | |
| `wasm` | não: só o interpretador, com `build --target wasm` | |

- **Linux:** o executável é estático (musl) e corre em qualquer distribuição. Um projecto com `[ffi]` é recusado.
- **macOS:** corre a partir do macOS 11.0 (Apple Silicon) ou 10.12 (Intel).
- Onde o nativo não chega, o `build --target` sem `--native` gera para todos os alvos a partir de qualquer máquina.
- Usa sempre a CPU base do alvo; o `--cpu=native` é recusado.
- Um projecto dá os mesmos bytes com o mesmo `ayize`. Entre máquinas diferentes não se garante: a versão do LLVM
  com que cada `ayize` foi compilado pode não ser a mesma.

### `install`

Igual ao `build`, mas instala em `~/.ayize/bin/<name>` (estilo `go install`).
Aceita opcionalmente o caminho de um projecto.

```
Usage: ayize install [PATH]

Arguments:
  [PATH]  Caminho de um projecto a instalar (default: o projecto actual)
```

```console
$ ayize install
installed app → /home/<user>/.ayize/bin/app
```

### `publish`

"Publicação" estilo Go (sem registo central): valida o pacote e cria uma **tag git
anotada** `vX.Y.Z`. Com `--push`, faz `git push --tags`. Recusa criar a tag se:

- algum ficheiro de `src/` ou `tests/` tiver erros de sintaxe ou de análise;
- `ayize test` falhar;
- houver alterações por submeter, que a tag não incluiria;
- a `--tag` não for a `version` do manifesto;
- o pacote for membro de um workspace: a tag é do repositório inteiro.

```
Usage: ayize publish [OPTIONS]

Options:
      --tag <TAG>  A tag a criar (default: `v<version>` do manifesto)
      --push       Empurra as tags para o remote (`git push --tags`)
  -h, --help       Print help
```

```console
$ ayize publish
created annotated tag v0.1.0
no git remote configured; add one and `git push --tags` to publish
```

Com um remote configurado, indica o passo final; com `--push`, empurra logo.
Outros consomem a tua biblioteca com `ayize add <nome> <url>@v0.1.0`.

---

## Documentação & shell

### `doc`

Gera a referência da API (stdlib + pacote actual) em **markdown** e **HTML**, com a
assinatura de cada função e método: as mesmas que o `ayize check` usa.
Default de saída: `./doc`.

```
Usage: ayize doc [OPTIONS]

Options:
      --out <OUT>  Diretório de saída (default: `./doc`)
  -h, --help       Print help
```

```console
$ ayize doc
generated API reference: doc/reference.md and doc/reference.html

$ head -8 doc/reference.md
# Ayize — Standard Library Reference

Generated by `ayize doc` (ayize 0.54.0).

## Global functions

```ayize
Err<E>(error?: E) -> Result<dyn, E>
```

A referência é sempre a da versão instalada. Ver também [`MODULES.md`](MODULES.md), o catálogo curado com
assinaturas e exemplos.

### `serve`

Serve a documentação oficial (embebida no binário) num servidor HTTP local;
mantém-se a correr até Ctrl-C. Atualmente só `doc`.

```
Usage: ayize serve [OPTIONS] <WHAT>

Arguments:
  <WHAT>  O que servir (atualmente: `doc`)

Options:
      --port <PORT>  Porta do servidor local (default 8099)
  -h, --help         Print help
```

```console
$ ayize serve doc
Ayize docs em  http://127.0.0.1:8099/   (Ctrl-C para parar)
```

```console
$ ayize serve doc --port 9000
Ayize docs em  http://127.0.0.1:9000/   (Ctrl-C para parar)
```

### `completions`

Imprime um script de auto-completar para `bash`, `zsh` ou `fish` no *stdout*.

```
Usage: ayize completions <SHELL>
```

```console
$ ayize completions bash | head -4
# ayize bash completion.  Ativar:  source <(ayize completions bash)
_ayize() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    local subs="new add run repl check fmt test bench lint doc build install update tree publish serve completions help"
```

Activação:

```bash
# bash (sessão actual)
source <(ayize completions bash)
# zsh: guardar como _ayize num diretório do $fpath
# fish:
ayize completions fish > ~/.config/fish/completions/ayize.fish
```

---

## Extensões

Se `foo` não é um comando do `ayize`, `ayize foo a b` corre o executável `ayize-foo` do `PATH` com os argumentos
`a b`. A saída e o código de saída são os dele, e a variável `AYIZE` traz o caminho do `ayize` que o chamou.

```console
$ cat ~/bin/ayize-ola
#!/bin/sh
echo "olá, $1"
$ ayize ola Ana
olá, Ana
```

- Os comandos do `ayize` ganham sempre a uma extensão com o mesmo nome.
- As entradas relativas ou vazias do `PATH` não contam: nem o projecto nem as dependências acrescentam comandos.
- O nome só tem letras e algarismos ASCII, `-` e `_`. No Windows, o ficheiro acaba em `.exe`, `.cmd` ou `.bat`.
- As flags vêm depois do nome. `ayize --edition 2026 foo` é erro, porque a extensão não a receberia.

---

Ver também: [`PACKAGES.md`](PACKAGES.md) (modelo de pacotes git + lockfile),
[`MODULES.md`](MODULES.md) (catálogo da stdlib), [`MODELS.md`](MODELS.md)
(carregar um modelo e gerar), [`INSTALL.md`](INSTALL.md) (instalar a *toolchain*)
e [`LANGUAGE.md`](LANGUAGE.md) (a linguagem).
