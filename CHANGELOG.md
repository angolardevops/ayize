# Changelog

Todas as mudanças notáveis da Ayize. Formato baseado em [Keep a Changelog](https://keepachangelog.com);
versionamento [SemVer](https://semver.org). Prosa em português; código e mensagens de erro em inglês.

## [Por lançar]

### Language — tipagem estática, assinaturas (AEP-0043, F4)

**Muda:** quase todos os programas. `ayize fix` faz a maior parte da migração.

- Uma função com nome, um método e um campo de `struct` têm de dizer os seus tipos (`E0626`). Sem `->`, uma
  função não devolve nada.
- `int` e `float` já não se misturam numa conta, numa comparação ou num argumento: escreve `5.0` ou `float(n)`.
- Uma variável guarda sempre o mesmo tipo, e `nil` só entra num `?T`. O interior de um `Result` e os campos de um
  enum também se verificam. Eram os avisos `W0024`, `W0026` e `W0027`; agora são `E0510`.
- Um `match` incompleto sobre um tipo conhecido é `E0627` (era o aviso `W0025`).
- O `dyn` só existe onde alguém o escreve. O tipo de `let xs = []`, `{}`, `nil` e `chan()` vem do que se faz com a
  variável; se nada o disser, se os valores forem de tipos diferentes (`[1, "a"]`) ou se ninguém disser o que uma
  closure recebe, é `E0628`.
- Um `?T` da biblioteca (`xs.max()`, `os.env(…)`) já não é `dyn`: verifica-se antes de usar. `if x != nil`,
  `if x == nil { return }`, `&&`, `||`, `while` e `assert` contam.
- `spawn f(x)` é uma `Task<Result<T, …>>`, e `Iter<T>` sabe o tipo dos seus elementos.
- `ayize fix` escreve as assinaturas que consegue deduzir, `list<dyn>`, `5.0` e `float(n)`, e diz quantas ficam por escrever.
- O nativo compila `float(n)`, `dyn` e assinaturas com enums, funções e `?T`.

### Fixed — structs e enums nos métodos das listas, no código compilado

- Com `ayize run --jit` e `ayize build --native`, `[1, 2, 3].map(make)` dava `E0539` quando `make` devolvia um struct
  ou um enum. O mesmo acontecia com `flat_map`, `try_map`, `group_by` e o `map` de um `Result`. Agora dão o mesmo que
  o interpretador, e a lista guarda o próprio struct, e não uma cópia.

### Fixed — structs devolvidos por uma função, no código compilado

- `ayize run --jit` e `ayize build --native` davam números ao acaso quando uma função ou um método devolvia um
  struct só com campos `int`, `float` e `bool`, como em `p = passo(p, 1)`. O struct ficava na pilha da função que
  acabava. Agora quem chama reserva o lugar do struct devolvido, que continua na pilha e não custa uma alocação.
  Devolver um struct que a função recebeu continua a dar o mesmo struct, e não uma cópia. O tipo só vai para o heap
  se um ciclo guardar um número sem limite dos structs devolvidos, se o `main` o devolver, ou se ele for argumento de
  uma chamada em cauda que faça parte de um ciclo.
  Num binário nativo (M5 Pro), contra a versão que punha esses tipos no heap: criar um struct por chamada 872 → 33 ms
  (10 milhões), devolver um por volta 770 → 32 ms (10 milhões), ler campos 889 → 283 ms (100 milhões).

### Fixed — structs partilhados e structs em ciclos, no código compilado

- Com `ayize run --jit` e `ayize build --native`, um struct só com campos `int`, `float` e `bool` era copiado ao
  entrar numa lista, num mapa, numa closure ou numa função com `dyn`: `let xs = [a]  a.x = 9` não mudava `xs[0].x`.
  Um struct que o programa muta e partilha assim passa a viver no heap.
- Criar um desses structs em cada volta de um ciclo longo esgotava a pilha: o JIT abortava e o binário dava `E0522`.
  Cada `P { … }` passa a usar sempre os mesmos lugares da pilha: um, ou até quatro se o ciclo ainda usar os structs
  das voltas anteriores, como em `old = p`. Sem um limite para esses, o tipo vai para o heap.

### Language — structs entre tarefas (AEP-0066, F2)

- Um `struct`, um `enum`, um `set` e um `Result` atravessam um canal, os argumentos de um `spawn` e o resultado de
  `t.wait()`, por cópia.
- Um `struct` com um socket ou um ponteiro do C dentro muda de dono: usá-lo depois de o enviar dá `E0571`, que diz
  o campo. Um envio que não acontece não tira nada a quem envia.

### Language — tipos de outros módulos (AEP-0075, F2)

- `lib.P` escreve-se em anotações, literais, padrões, `impl lib.Fala for Q` e limites de genéricos, e as variantes de
  um enum em `lib.Tom(4)` e `lib.Verde`. O `check` confirma que o nome e os campos existem.
- **Muda:** num `match`, `Tom(n)` é só a variante de um enum deste ficheiro. A de um módulo escreve-se
  `lib.Tom(n)`; sem o prefixo, o `check` dá `E0515` e diz o nome certo.
- **Muda:** um campo `_x` de um struct é privado ao módulo: usá-lo de fora dá `E0557`.
- **Muda:** `impl X { … }` sobre um tipo que o ficheiro não declara é `E0617`. Os métodos perdiam-se sem aviso.

### Fixed — `ayize fmt` e literais em condições

- `if p == (P { x: 1 }) { … }` mantém os parênteses. O `fmt` tirava-os, e o ficheiro deixava de se conseguir ler.

### Language — identidade dos tipos entre módulos (AEP-0075, F1)

- Um tipo é o do ficheiro que o declara. Dois pacotes com um `util.az` cada um já podem ser usados no mesmo
  programa: o `util.T` de um respondia pelo do outro, e um programa correcto falhava com `E0556`.
- **Muda:** o mesmo vale para os enums. O `Cor` de `lib` deixa de passar por `Cor` do programa: dá `E0554`, e não
  é igual em `==`.
- Um erro que fale de dois tipos com o mesmo nome diz o ficheiro de cada um.
- **Muda:** `reflect(v).name` de um enum dá o nome dele (`Cor`, `lib.Cor`), e não `enum`. `reflect(lib.P)` já não
  devolve os campos de um `P` homónimo do programa.

### Toolchain — `ayize add` só com o endereço

- `ayize add github.com/u/axum@v1.2.0` junta uma dependência com o nome que o pacote declara no seu `Ayize.toml`.
  Sem `@`, escreve a versão estável mais alta. Um repositório que não é uma biblioteca é erro.

### Fixed — padrões de struct em módulos

- Dentro de um módulo importado, um padrão `P { .. }` casa com o struct `P` desse módulo. Antes nunca casava, e o
  `match` caía no `_` sem aviso.

### Stdlib — gráficos (AEP-0076)

- Módulo novo `plot`: `line`, `bar`, `scatter`, `hist`, `box` e `heatmap` desenham um `Frame`. `save` grava em SVG ou
  numa página HTML que abre sem rede, com o valor de cada ponto, os dados em tabela e modo escuro.
- Uma nota no gráfico diz quantos nulos ficaram de fora, e um `x` repetido é um erro que sugere `group_by`.

### Tooling — `ayize test --model` (AEP-0069, 3/3)

- Uma função `@model` que devolva um `ModelCase` descreve um modelo a verificar. O `ayize test` vê que contratos
  ele cumpre e confere-os: a loss desce, a mesma `seed` dá o mesmo resultado bit a bit, gravar e ler não muda as
  respostas, um ficheiro estragado dá `Err`. O que falhar é o erro `E0632`.
- `ayize test --model` corre só esses casos, e falha se não houver nenhum.
- Prova o contrato, e não a qualidade do modelo.

### Linguagem — asserções que mostram os valores (AEP-0073, PR 1)

- `assert(a == b)` mostra a condição e os dois lados quando falha. Vale para `==`, `!=`, `<`, `<=`, `>` e `>=`.
- `assert_eq`, `assert_ne`, `assert_err` (devolve o erro) e `assert_close` (números, listas de números e `Tensor`),
  sem `import`. Em listas, mapas e structs, a falha diz onde está a primeira diferença.
- **Quebra, falsos verdes no `test.expect`:** um limite que não é número (`to_be_greater_than("dez")`), e
  `to_contain`, `to_be_empty` ou `to_have_length` num valor sem elementos, são `E0531`. Antes, esse limite
  contava como 0 (e no `to_be_between` não limitava nada), e `to_contain` e `to_be_empty` passavam com `not()`.
- **Quebra:** `to_equal` usa o `==` da linguagem (`1` é igual a `1.0`), e `to_match` recebe uma expressão regular.
  Para procurar um texto exacto há `to_contain`, que passa a procurar também em chaves de mapas, conjuntos e tuplos.

### Stdlib — os modelos cumprem o contrato, e gravam-se (AEP-0069, 2/3)

- `Gpt`, `Llama` e `Classifier` têm as mesmas formas: `train(data, config)`, `generate(prompt, max_tokens, …)`,
  `embed(ids)`, `save`, `load` e `config()`. O `Classifier` passa a gravar-se, e o `Llama` a dar embeddings.
- O ficheiro leva a arquitectura. `load` recusa o de outro modelo ou de outro tamanho, também quando só muda o
  número de cabeças, que antes dava respostas erradas sem avisar.
- `checkpoint.save_tensors` e `checkpoint.load_tensors` gravam e lêem os pesos de um modelo escrito em Ayize, em
  `f64`, `f32`, `bf16` ou `f16`.
- **Muda:** saem `m.train(ids, steps, lr)` e `clf.finetune(examples, steps, lr)` (usa `train m { … }`),
  `g.features` (é `g.embed`) e o `GenerationResult`: `generate` devolve sempre os ids. Um prompt vazio pára com
  `E0534`.

### Language — contrato de modelo (AEP-0069, 1/3)

- `train`, `infer` e `embed` aceitam qualquer modelo, também um `struct` do programa ou de um pacote. Os
  contratos `Trainable`, `Predictor`, `Generator`, `Embedder` e `Persistent` existem sem `import`, e o modelo
  recebe as opções do `train` num `TrainConfig` já verificado.
- `infer` escolhe o método pelo contrato. Com `predict` e `generate` no mesmo modelo dá `E0630`, a não ser que
  o tipo declarado o resolva (`m: Predictor`).
- Um `Err` devolvido pelo modelo pára o `train`, o `infer` ou o `embed`, com a mensagem dele (`E0631` se não
  trouxer código).
- Um tipo da biblioteca passa a cumprir um contrato, também os do programa (`fn f(m: Predictor)` com um
  `Classifier`).
- `ayize fmt` mantém os parênteses de `(infer m on x) == y`. Tirava-os, e o programa passava a fazer outra
  conta.
- **Muda:** a correr, um contrato também confere o número de parâmetros de cada método. Um `TrainResult`
  escrito num programa precisa de `loss`, `first_loss`, `final_loss`, `steps` e `epochs`.

### Tooling — `ayize ci` e extensões (AEP-0068)

- `ayize ci` corre `fmt --check`, `lint` e `test` com `--locked`, sempre os três, e mostra o detalhe do que falhou.
- `ayize foo` corre o `ayize-foo` do `PATH`, se `foo` não for um comando do `ayize`.

### Language — funções puras (AEP-0058)

- `@pure` antes de um `fn` promete que a função só calcula, e o `check` e o `run` confirmam-no antes de correr:
  `E0623` diz a operação impura e o caminho de chamadas até ela. `@file:pure` marca um ficheiro inteiro.
- Num `contract`, `@pure` exige um método puro a quem o cumpre.
- `ayize doc` e o editor mostram as funções da biblioteca que uma função pura pode usar.
- `examples/funcional/`: três programas com toda a lógica em funções puras.

### Language — chamadas em cauda (AEP-0059)

- Uma chamada em posição de cauda não gasta pilha nem conta para o limite de recursão: à própria função, a
  outra, a um método ou a uma closure, no interpretador, no JIT e no AOT.
- `ayize build --native` recusa, com a linha, um ciclo de chamadas em cauda que passe pelo `main`.
- **Muda:** uma recursão em cauda sem caso base corre sem parar, em vez de dar `E0522`. Os tracebacks dizem
  quantas funções saíram da pilha (`… 41736 tail calls not shown`).
- O `E0522` de uma função que se chama a si própria diz porque é que a chamada não está em posição de cauda.

### Language — dados sem mutação (AEP-0057)

- `P { ..p, x: 1 }`, `xs + ys` em listas, `with`/`without` em listas, mapas e conjuntos, `with_all` em
  mapas, e `{k: v for … in …}`.
- Estas operações só copiam se alguém mais vir o valor: `acc = acc + [x]` e percorrer uma lista com
  `[x, ..r]` são lineares. Uma lista (ou mapa, conjunto, struct, tuplo) larga-se na última leitura da
  variável, que pode vir antes do fim do bloco. `AYIZE_REUSE=0` desliga a reutilização.
- `ayize run --profile` mostra as linhas que mais bytes copiaram.

### Language — fatias (AEP-0048, F3)

- `xs[a..b]`, `xs[a..=b]`, `xs[a..]`, `xs[..b]` e `xs[..]` em listas, strings e `bytes`. Um limite fora do
  comprimento é `E0502`: não se corta em silêncio.

### Language — funções (AEP-0056)

- **Quebra:** um lambda com chavetas, e uma função com `->`, devolvem a sua última expressão. Um lambda (ou
  uma função com `-> ?T` ou `-> dyn`) que acabasse numa chamada devolvia `nil`. `ayize fix --return-nil`
  acrescenta `return nil` onde isso muda. Sem `->`, uma função continua a não devolver nada.
- `fn` dentro de outra função. Vê-se a si própria, sem ciclos de referências.
- `fn f(x: int) -> int => x + 1`, também em métodos.
- `p.metodo` e `Tipo.metodo` são valores: `ps.map(Ponto.norma)`. Ainda não no nativo.
- `E0317` aplica-se também a lambdas com `->`.

### Language — padrões (AEP-0055)

- `match` aceita padrões de tuplo, struct, lista com resto (`[x, ..r]`), alternativa (`1 | 2`), `nil` e
  guardas (`n if n > 3`).
- Os padrões que casam sempre servem em `let`, parâmetros, `for` e compreensões: `fn((k, v)) => …`.
- A cobertura do `match` verifica-se em todos os tipos conhecidos, com exemplos do que falta. Novos erros: `E0624` e `E0625`.
- Uma função cujo `match` devolve em todos os braços já não é `E0317`.
- `ayize fmt` já não tira os parênteses de `(fn(x) => x)(1)`, que mudavam o programa.

### Language — inteiros em bytes (AEP-0062)

- **`x.to_be()`** e **`x.to_le()`** dão os `bytes` de um inteiro, e **`u16.from_be(b, at: 0)`** e **`from_le`**
  lêem-no de volta. Existem em todos os tipos inteiros. Fora dos limites é `E0502`.
- **`bytes.reader(b)`** lê os campos de dados que vêm de fora, um a um, e devolve um `Result`: um pacote cortado é
  um `Err` com a posição, e não termina a tarefa.
- **Aritmética modular e bits nos inteiros:** `add_mod`, `sub_mod`, `mul_mod` e `pow_mod` contam em 128 bits e
  devolvem sempre um valor entre `0` e `m - 1`; `rotate_left`, `rotate_right`, `count_ones`, `leading_zeros` e
  `trailing_zeros` seguem a largura do tipo. Não são de tempo constante: não servem para escrever criptografia.

### Toolchain — `ayize bench` mede com rigor

- Mede em 10 processos e mostra mediana, intervalo de 95 %, dispersão e alocações por iteração. Antes eram
  1000 iterações fixas num processo, e só a média.
- **`fn bench_x(n)`** corre com vários tamanhos (`--sizes`) e estima o crescimento; `setup_x` prepara os
  dados fora do tempo medido.
- **`--save-baseline`** e **`--baseline`**: exit 1 se piorar acima de `--threshold`, fora do ruído.
- **`--filter`**, **`--rounds`**, **`--target-ms`** e **`--out`**.
- O formato do texto mudou: quem o lia deve passar a usar o JSON do `--out`.
- `ayize bench compare --against` recusa uma linguagem que não conhece, em vez de a ignorar.

### Toolchain — `ayize bench compare` contra Python

- **`--against python`** (também por omissão) e **`--against numpy`**; `--python` escolhe o interpretador.
- O relatório separa o arranque da execução e só dá veredicto entre pares do mesmo tipo: interpretador com
  Python, nativo com Rust e Go, biblioteca com biblioteca. A nota de um par assimétrico sai junto dele.
- **`ayize bench init`** cria uma suite no projecto, com um exemplo que corre logo.
- **Quebra:** o JSON passa ao schema 2: `comparisons` deixa de ter o interpretador contra Rust e Go. Uma chave
  desconhecida na `suite.toml` é um erro.

### Toolchain — `ayize run --time` e `ayize bench cmd`

- **`ayize run --time`** diz, no fim, o tempo de arranque e de execução, o CPU, o pico de memória e o tempo do
  colector de ciclos.
- **`ayize bench cmd "a" "b"`** compara comandos quaisquer em tempo, CPU e memória, com as regras do
  `bench compare`.

### Toolchain — relatórios do `ayize bench`

- **`ayize bench report r.json`** mostra um resultado em texto, Markdown ou HTML (`--format`), com barras; com
  dois ficheiros, compara-os. Resultados de máquinas diferentes são recusados.
- **`--base-ayize`** alterna as rondas entre dois binários `ayize`. A CI usa-o para comparar cada PR com a base, sem
  reprovar.
- O JSON regista também o comando, o sistema, os núcleos, a alimentação e a frequência do CPU; há um aviso a
  bateria ou com frequência variável.

### Toolchain — o executor do `ayize test`

- **Quebra:** os ficheiros de testes correm em paralelo, tantos quantos os núcleos (`--jobs N`). O de um teste
  marcado com `@serial` corre sozinho. O relatório sai pela ordem dos ficheiros. 200 ficheiros com 2 000 testes:
  2,5 → 0,3 s, em 18 núcleos.
- `--filter`, `--tag` e `--shard I/N` escolhem os testes, e o comando aceita vários ficheiros e pastas. Não
  escolher nenhum teste é um erro. As etiquetas dão-se com `tags:` em `test.it`, `test.describe`, `e2e.it` e
  `fuzz.run`.
- `--timeout` reprova um teste preso (`E0622`), `--fail-fast` pára no primeiro que falhe, `--retries N` repete os
  que falham e marca como instáveis os que passam, e `--watch` volta a correr tudo quando um ficheiro muda.
- O tempo do sumário passa a ser o que o comando demorou, e não a soma dos testes.

### Toolchain — WebAssembly (AEP-0034, Fase 3)

- `ayize build --target wasm` gera um módulo que corre num runtime WASI, como o `wasmtime`. Sem rede, processos,
  sinais nem tarefas: usá-los dá um erro que diz o que falta. O `parallel.map` corre em sequência.
- Um pânico interno do módulo escreve um erro `E0500` e sai com 1.

### Language — ordem entre strings (AEP-0061)

- **`<`, `<=`, `>` e `>=`** comparam duas strings por ponto de código, a mesma ordem do `sort()`. Antes davam
  `E0510`, e o `ayize check` não avisava.

### Stdlib — JSON sem perdas em silêncio (AEP-0061)

- **Quebra:** `json.to_string`, `json.jq` e o `body` de uma resposta HTTP recusam um infinito ou `NaN` com
  `E0535`. Antes escreviam `null`. Quem quer `null` põe `nil` no valor.

### Diagnósticos — módulos importados (AEP-0061)

- Um erro de sintaxe num módulo importado mostra o ficheiro e a linha do módulo e o `import` que o pediu, em
  vez de `[E0500] … <source>`.
- **`ayize check`** e `ayize lint` analisam os módulos importados. Antes diziam «no problems».
- Os dois dão `E0427` num `import` circular, que antes só falhava a correr. A mensagem mostra o caminho
  (`a.az -> b.az -> a.az`) e, num ficheiro que se importa a si próprio, sugere mudar-lhe o nome.
- Um módulo inexistente é `[E0426]` e um ciclo é `[E0427]`, em vez de `[E0500] E0426: …`.

### Toolchain — código nativo para outras plataformas (AEP-0034, Fase 2)

- `ayize build --native --target <alvo>` e `--all-targets`. Os alvos de Linux geram-se em macOS e em Linux, sem
  linker instalado (o `lld` vem no `ayize`), e dão um executável estático. Os de macOS geram-se só num Mac; os de
  Windows, ainda não.
- `ayize toolchain add <alvo> --native` instala as bibliotecas nativas do alvo, assinadas como os runtimes.
- Um binário nativo de macOS corre a partir do macOS 11.0 (Apple Silicon) ou 10.12 (Intel). Antes pedia a versão
  da máquina que o compilou.
- Compilar o `ayize` com a feature `jit` passa a precisar das bibliotecas do `lld` 18 (`liblld-18-dev` em
  Debian e Ubuntu; o `llvm@18` do Homebrew já as traz).

### Toolchain — `ayize test` sem falsos verdes

- Cada ficheiro de testes corre num processo próprio: `os.exit` ou a morte do processo reprovam o teste que
  corria (`E0620`), e os que faltavam correm na mesma.
- Um teste só acaba quando acabam as tarefas `spawn` que criou. Uma que falhe (`E0583`), fique bloqueada ou não
  acabe em 5 s (`E0621`) reprova esse teste.
- **Quebra:** não encontrar nenhum teste é um erro, também num projecto; `--allow-empty` aceita-o. O
  `ayize publish` continua a aceitar um pacote sem testes.
- `test.expect(x)` sem comparação também se detecta em tarefas e no topo do ficheiro.

### Runtime — a `main` como corrotina (AEP-0029)

- Com `AYIZE_SCHED=green`, a `main` também é uma corrotina: trocar mensagens entre ela e uma tarefa deixa de
  acordar uma thread do sistema (100 000 mensagens sem buffer: 494 → 55 ms de CPU).
- Escolher a próxima tarefa já não depende de quantas estão paradas. A ordem é a mesma. 100 000 mensagens com
  2 000 tarefas paradas, em `green`: 374 → 50 ms de CPU. Com poucas tarefas, cada troca custa 5 a 8 % mais.
- Em `green`, cada troca entre tarefas gasta menos 27 % de CPU, e menos 30 % com `AYIZE_PROCS=4`.
- Um programa corrido dentro de outro (só pela API em Rust) já não tira a corrotina ao de fora.

### Language — `spawn` de uma função importada (AEP-0061)

- **`spawn m.f(args)`** e **`s.spawn(m.f, args)`** correm uma função de topo de um módulo `.az` importado.
  Antes davam `E0575`.
- Dentro de um módulo, `spawn f(args)` corre a função desse módulo. Antes procurava-a no programa principal: dava
  `E0575`, ou corria outra com o mesmo nome.

### Rede — HTTP com fuzzing (AEP-0061)

- **`http.stream`**: um evento de várias linhas `data:` já não se parte, nem perde o resto, quando a leitura
  acaba entre elas.
- **Cliente HTTP**: um servidor hostil já não o põe em ciclo infinito com um tamanho de chunk enorme. As respostas
  `100` e `103` são saltadas; antes eram tomadas pela resposta. Cabeçalhos cortados a meio e um chunk sem CRLF no
  fim são um erro.
- **`http.serve`** recusa com `400` um cabeçalho com CR, LF ou NUL solto no valor.
- Os pedidos e as respostas HTTP passam a ter alvos de fuzzing, todas as noites na CI.

### Stdlib — criptografia por crates mantidos (LE-010)

- **`hash`** usa os crates RustCrypto em vez de código escrito à mão. A API e os resultados são os mesmos, e o
  SHA-256 fica cerca de 9 vezes mais rápido em Apple Silicon.
- **`crypto`** pede os bytes aleatórios ao sistema pelo `getrandom`, em vez de abrir `/dev/urandom`.

### Runtime — `green` por omissão (AEP-0029, F3)

- As tarefas `spawn` passam a ser corrotinas, e não threads do sistema. A ordem, o output e os erros são os
  mesmos; acaba o tecto de ~6 000 tarefas vivas em macOS. `AYIZE_SCHED=threads` volta ao modo anterior.

### Windows

- `uuid.v4`, `uuid.v7` e `crypto.*` passam a funcionar: a aleatoriedade vem do sistema, e não de `/dev/urandom`.
- O prazo e o cancelamento de um contexto passam a valer em `http.get` e nos outros pedidos, e nas ligações
  paradas de um `http.serve` com `ctx`. Eram ignorados.
- Uma ligação MySQL com TLS mantém o tempo máximo de leitura pedido.

### Language — ajuste fino no `train` (AEP-0053)

- **`train m { ... }`** ganha `from:` (pesos de partida), `method:` (`gpt.full()` ou `gpt.lora(...)`),
  `steps:`, `seed:` e `val:`, e aceita pares (prompt, resposta). Serve o `Gpt`, o `Llama` e o `Classifier`.
- **`finetune m { ... }`** fica deprecado (`W0030`): é o mesmo que `train`. `ayize fix` troca a palavra.
- **`epochs`** são voltas aos dados. Para contar passos do optimizador, `steps`.
- **`TrainResult`** tem sempre os mesmos campos; o que não se aplica é `nil`.
- O `dropout` do `gpt.lora` passa a aplicar-se.
- `ayize check` apanha as chaves e os literais errados do bloco, e, com o modelo conhecido, os dados.

### Stdlib — erros com causa

- **`objstore.*`**, **`uuid.v4`** e **`uuid.v7`** devolvem `Result` (junta `?`).
- **`checkpoint.save`/`load`** levam os adaptadores LoRA, como `Gpt.save`; carregá-los exige `.lora(rank)` antes.
- **`dataset.text`**, **`lines`** e **`jsonl`** devolvem `Result`, como a documentação já dizia (junta `?`).
- `Dataset.shuffle` e `split` recusam um `seed` ou um `shuffle` do tipo errado, e `shuffle(seed: 7)` passa a
  usar o `seed`. Argumentos a mais em `dataset.*`, `metrics.*` e nos métodos do `Dataset` são erro.
- As mensagens de erro da stdlib e do lexer que estavam em português passam a inglês.
- Formas, tamanhos e números inválidos em `nn`, `quant`, `kvcache`, `linalg`, `math`, `sample` e `gpt` dão um
  erro com a causa, e não `E0500`.
- `nn.mse` com formas diferentes, `metrics.confusion` com rótulos negativos, argumentos a mais em `path.*` e
  `fs.*`, e um item de `Dataset.to_frame` que não cabe numa célula são erros; antes davam um resultado errado.
- `Prompt.fill` lê o modelo uma só vez: um valor com `{{outra}}` fica como está.

### Stdlib — chaves secretas (AEP-0063, experimental)

- **`crypto.seal_key`** devolve uma `SealKey`: não se imprime, o `json` recusa-a e a memória é apagada no fim. Só
  `export_secret()` dá o conteúdo.
- **`crypto.equal(a, b)`** compara em tempo constante. `==` entre duas chaves é `E0510`.
- **`crypto.seal` e `crypto.open`** cifram com autenticação (XChaCha20-Poly1305), sempre com um nonce novo.
- **`crypto.kdf`** deriva chaves por HKDF-SHA256, uma por `info`.
- **`crypto.kem_keypair`** combina um segredo entre duas pessoas com o X-Wing (X25519 e ML-KEM-768), e
  **`crypto.derive`** tira dele uma `SealKey`.
- **`crypto.sign_keypair`** assina e confere com ML-DSA-65 e Ed25519 juntos (RFC 10073), ou só com um deles.
- **`crypto.password_hash` e `crypto.password_verify`** guardam e conferem passwords com Argon2id.
- **`hash.sha3_256`, `hash.sha3_512` e `hash.blake3`**, e as formas `_hex`.
- Tudo isto corre também no `run --jit` e no `build --native`.
- Exemplo novo, `examples/chat-pq`: um chat cifrado sem FFI, com seis testes de ataque.

## [0.2.0] — 2026-06-26

**Ayize AI-Native** — marco que define a identidade da linguagem: IA é agora um conceito
de primeira classe da linguagem, não apenas uma biblioteca. Cobre AEP-0026 (named args)
e AEP-0027 (expressões AI-nativas).

### Language — AI-native expressions (AEP-0027)

- **`train <model> { data: ds, epochs: n, lr: f }`** — novo construto da linguagem para
  treino de modelos. Devolve `TrainResult` tipado com `.accuracy` e `.loss` acessíveis
  como campos de struct — sem `r["accuracy"]`.
- **`finetune <model> { data: ds, epochs: n, lr: f }`** — ajuste fino de modelos
  pré-treinados. (Esta entrada anunciava `method: lora(rank:8)`, que esta versão não tinha.)
- **`infer <model> on <input>`** — inferência nativa. O runtime despacha para `.predict()`
  (classificadores), `.generate()` (geradores) ou `.embed()` (embedders) consoante o tipo
  do modelo.
- **`embed <model> on <input>`** — extração de vetores de embedding.
- Novas keywords no léxico: `train`, `finetune`, `infer`, `embed`, `on`.
- Formatter (`ayize fmt`) produz a forma canónica das expressões AI.

### Language — Named arguments (AEP-0026)

- **`f(label: value, ...)`** — argumentos nomeados em chamadas de função, método e
  construtor. O parser reconhece `Ident ':' Expr` dentro de `(...)` como `CallArg::Named`.
- Para funções nativas: os args nomeados são recolhidos num `Map` final e acessíveis via
  `extract_kwargs()` — sem quebrar a API posicional existente.
- `gpt.model(vocab_size: 4, seq_len: 3, embedding_dim: 16, hidden_dim: 32, heads: 2, layers: 2)` funciona.
- `base.classifier(num_classes: 2)`, `.generator()`, `.embedder()` — cabeças de tarefa
  como métodos do modelo-base.
- `clf.train(data: ds, epochs: 400, lr: 0.02)` — treino com args nomeados.
- `data.example(input: [0,2,2], label: 0)` e `data.dataset([...])` — abstrações de dataset.

### stdlib — gpt module

- `gpt.model(vocab_size:, seq_len:, embedding_dim:, hidden_dim:, heads:, layers:)` — cria
  modelo-base com args nomeados.
- `Gpt.classifier(num_classes:)` / `.generator()` / `.embedder()` — cabeças de tarefa.
- `Classifier.train(data:, epochs:, lr:)` — devolve `TrainResult` struct tipado.
- `Classifier.finetune(...)` (API legada) mantido — zero regressões.
- `Gpt.hidden()` — acesso à dimensão oculta do MLP.
- `Gpt.heads` agora `pub` — necessário para `Classifier::from_gpt`.
- `Classifier::from_gpt(base, num_classes, rng)` — construtor a partir de modelo-base.

### stdlib — data module

- `data.example(input: v, label: l)` — cria um exemplo de treino supervisionado.
- `data.dataset([...])` — valida e devolve uma lista de exemplos como dataset semântico.

### tooling — VS Code extension 0.2.0

- Syntax highlighting para `train`, `finetune`, `infer`, `embed`, `on` como keywords AI.
- Novos snippets: `train`, `infer`, `finetune`, `embed`, `gpt-model`, `ai-pipeline`.
- Scope dedicado `keyword.ai.ayize` para coloração distinta das keywords AI.

### docs

- AEP-0026: Named Arguments.
- AEP-0027: AI-Native Expressions.
- `docs/BUILD-AN-LLM.md` — guia completo de treino de LLMs em Ayize (tokenizer → GPT → LoRA → distribuído).
- `docs/LANGUAGE.md` — secção "Expressões AI-nativas".
- `CONTRIBUTING.md` — guia estruturado para contribuidores da linguagem.

---

## [0.43.0] — 2026-06-25

AEP-0023 f2 — **gather de `Frame` pela rede** (o inverso de `shard`, fecha o lado distribuído).

- **`Transport::all_gather_bytes(&[u8]) -> Vec<Vec<u8>>`** — all-gather sobre blobs opacos (cada rank
  recebe o blob de todos, por ordem de rank). Implementado no `TcpTransport` (estrela) + `SingleRank`
  (world=1) novo; backends sem suporte devolvem E0537 explícito (nunca silêncio).
- **`Frame::to_bytes`/`from_bytes`** — serialização binária compacta e **sem dependências** (não usa
  Arrow IPC; o `Cell` a nível de byte, LE; buffer truncado → E0537).
- **`Frame::all_gather(t)`** + **`Frame::vconcat`** — cada rank serializa o seu shard, troca-os e
  reconstrói o Frame COMPLETO por ordem de rank (inverso exato de `shard`). API Rust (mesmo tier que
  `train_batch_distributed`). Testes: round-trip dos 5 tipos, `vconcat`=inverso-de-`shard`, e
  end-to-end pela REDE (`tcp_frame_all_gather_reconstroi_o_dataset`, 3 ranks, só TCP loopback).

## [0.42.2] — 2026-06-25

Limpeza da taxonomia de falha-silenciosa do CUDA (Pike — fonte única). A lógica "avisa alto + respeita
`AYIZE_REQUIRE_CUDA`" estava copiada em três sítios (`cuda_defect`, a verificação do `cuInit` e o
`get_function`). Extraída para **uma** fonte — `cuda_defect_warn()` (aviso+estrito) e `strict_cuda()`
(leitura do env) — e o `get_function` passa a **encaminhar** por ela em vez de duplicar o corpo. Sem
mudança de semântica FFI/`unsafe`; só roteamento de erro. `compile_ptx`, `cuModuleLoadData` e
`get_function` partilham agora exatamente o mesmo caminho de defeito-pós-`cuInit`.

## [0.42.1] — 2026-06-25

Re-review de confirmação (Graydon 9.1→**9.4**, Hugunin 9.0→**9.2**, Raschka **9.5** — MAJORs todos
confirmados FECHADOS). Fecha os dois achados residuais novos:

- **Doc understatement (Hugunin + Raschka MINOR):** o AEP-0024 e o `docs/aep/README.md` ainda listavam
  a ligação da máscara ao autograd/`model.rs` em "Falta", contradizendo o código que v0.42.0 entregou.
  Movido para **Entregue (v0.42.0)**; "Falta" agora só lista o que falta mesmo (builtin `.az`, GPT de
  produção, caminho GPU).
- **`get_function` silencioso (Graydon MINOR):** um símbolo de kernel ausente *após* compilar/carregar
  o módulo (defeito de build) devolvia `None` em silêncio, contornando o aviso e o `AYIZE_REQUIRE_CUDA`.
  Agora `get_function` avisa alto e respeita o modo estrito — completa a taxonomia da falha-silenciosa.

## [0.42.0] — 2026-06-25

Resposta ao **re-review do painel** sobre o arco tail-green — fechar os achados novos (Pike 9.6,
Guido 9.0, Graydon 9.1, McKinney 9.3, Hugunin 9.0, Raschka 9.5).

### Robustez do backend CUDA (Graydon MAJOR + Guido MAJOR)
- A correção do NVRTC de v0.41.0 ainda degradava em **silêncio** quando os headers não eram
  encontrados (caía no mesmo `nvrtcCompileProgram(prog, 0, null)`). Agora: o `compile_ptx`/`try_new`
  distingue **ausência de driver** (skip legítimo) de **driver presente mas kernels não compilam**
  (DEFEITO) — neste caso **avisa ALTO** (uma linha clara a apontar a causa e a remediação) em vez de
  cair para CPU mudo. Novo modo estrito **`AYIZE_REQUIRE_CUDA=1`** torna qualquer falha pós-`cuInit`
  (e a ausência de driver) num **erro duro** — p/ CI em runners com GPU não mascarar regressões.
- `cuda_include_dir()` exige **ambos** `cuda_fp16.h` **e** `cuda_bf16.h` (antes só fp16 → um `-I`
  "plausível" mas incompleto deixava o NVRTC falhar no segundo include).

### Máscara de padding alcançável na ML (Hugunin MAJOR, +Pike/Guido/McKinney)
- A máscara de chaves deixou de ser um primitivo Rust órfão: novo **`ag::attention_masked`** (op de
  autograd, forward+backward CPU f64, **gradiente zero** nas chaves mascaradas; caminho GPU saltado
  com máscara) + invólucros **`model::causal_attention_masked`** e **`multi_head_attention_masked`**.
  Gradchecks: `attention_masked_gradcheck` (dq/dk/dv vs diferenças finitas + grad-zero exato nas
  chaves mascaradas) e `causal_attention_masked_ignora_padding`.

### Honestidade de docs (Raschka MAJOR + Hugunin/Raschka)
- A afirmação "validados em hardware" no bloco v0.33–0.38 do CHANGELOG era um **falso-verde** —
  anotada/retificada no ponto da afirmação. AEP-0024 ganhou nota de honestidade no ponto e corrigiu o
  "a guarda cobre todo o caminho de atenção" (a guarda só dispara com máscara; o caminho ML ainda não
  a aceitava — agora aceita via `ag::attention_masked`).

### Limpeza + testes (Pike/McKinney/Raschka MINOR)
- `matmul_mixed`: o map de arredondamento f16/bf16 é agora **um** helper (`rounded`), sem duplicação;
  a assimetria de precisão rank>2 (round-then-`bmm`, sem kernel half dedicado) está documentada no
  código e no MODULES.md. Teste de **valor** para o caminho rank>2 f16 (não só forma). Gradchecks GPU
  passam a usar tolerância **mista** `atol + rtol·|want|` (bound relativo mais forte que `2e-2` puro).

## [0.41.0] — 2026-06-25

Sprint "tail-green" (cont.) — uma correção de **falha silenciosa** crítica no backend CUDA e o
fecho do gap do Raschka (gradcheck causal do backward GPU).

### Correção crítica — backend CUDA estava silenciosamente desativado (Graydon)
- **NVRTC sem caminho de includes:** depois de os kernels f16/bf16 passarem a `#include <cuda_fp16.h>`/
  `<cuda_bf16.h>`, o `compile_ptx` continuava a chamar `nvrtcCompileProgram` com **zero opções** — sem
  headers built-in, a compilação do módulo INTEIRO falhava (`could not open source file
  "cuda_fp16.h"`), `CudaDevice::try_new()` devolvia `None` e **toda a GPU CUDA desativava-se em
  silêncio**. Os testes `gpu-cuda` passavam por **saltarem** (`sem GPU CUDA — teste saltado`), não por
  validarem — a afirmação "validado em hardware" era um falso-verde.
- **Correção:** `compile_ptx` localiza um diretório de includes do CUDA toolkit (`CUDA_HOME`/
  `CUDA_PATH`/`CUDA_ROOT`, depois `/usr/local/cuda/include`, `/usr/include`) que contenha
  `cuda_fp16.h` e passa `-I<dir>` ao NVRTC. Com a correção, os **17 testes `ayize-hal` + 380 testes
  `ayize-stdlib` correm de facto em hardware** (RTX 2000 Ada, sm_89) — **0 saltados**.

### AEP-0024/0020 — gradcheck causal do backward GPU ao nível autograd (Raschka)
- Novo `attention_backward_gpu_causal_do_nao_trivial_igual_ao_cpu`: valida o backward da
  flash-attention no device no caso **CAUSAL com `dO` não-trivial** (`loss = Σ out⊙w`) contra o
  backward analítico CPU f64 (tol `2e-2`). Corre em hardware. Fecha o gap que só cobria
  não-causal/`dO=1`.

## [0.40.0] — 2026-06-25

Sprint "tail-green" do painel — fechar os achados em aberto do AEP-0024 (precisão mista n-d e máscara
de padding). Releases privados em `angolardevops/ayize`.

### AEP-0024 — precisão mista n-d + máscara de padding
- **matmul_f16/bf16 rank>2 (Hugunin):** `a.matmul_f16(b)`/`matmul_bf16` deixam de parar em rank-2 —
  arredondam as entradas a half/bfloat16 e difundem o lote por NumPy via `bmm` (acumulação f32 no
  kernel CUDA, f64 no fallback CPU). Exposto no `.az` (exemplo `aep0024_nd_mixed_precision.az`).
- **Máscara de padding + guarda de linha-zero (Hugunin, "NaN factory"):** novo `attention_masked(q,k,v,
  scale,causal,mask)` no `linalg`; o núcleo `attention_2d` salta chaves mascaradas no softmax e emite
  uma **linha de zeros** quando todas as chaves estão mascaradas (`sum == 0`) em vez de dividir por
  zero. A guarda protege todo o caminho de atenção (autograd/nn partilham o núcleo).

## [0.33.0–0.38.0] — 2026-06-25

Arco de revisão do painel (v0.32.0) + roteiro de backend/numérico/dados. Releases privados em
`angolardevops/ayize`; ver `REPORT-REVIEW.md` para os scores e `docs/aep/README.md` (estado por AEP).

### Painel: bugs e gaps fechados (v0.33.0/0.33.1)
- **Segurança (Graydon):** buraco de aridade de callback nativo no caminho **paralelo** (ABI errada
  numa worker) fechado — `arity` atravessa a fronteira e é revalidada (E0581); leak de VRAM CUDA em
  desenrolamento de pânico (guarda RAII `DevBuf`, free-on-unwind).
- **Erros (Guido):** o abort do AOT imprime agora o **código E05xx capturado**; `E0598`/`E0539`
  separados; erros de forma do `linalg` com `Code::E0562`.
- **Numérico (Hugunin):** overflow de offset u32 no `bmm` wgpu; asserts de batch (grid-z ≤ 65535),
  acumulador i32 do int8 (k ≤ 131071), índice-alvo do cross-entropy.
- **Dados (McKinney):** `to_tensor` null/empty seam; Arrow erra em tipo não suportado.
- **Honestidade (Raschka/Pike):** ARCHITECTURE/REPRODUCIBILITY/AEP-0020 reconciliados.

### AEP-0025 — completude do backend nativo (0.34.0, 0.35.0)
- **f1:** métodos de valor de listas escalares (`sum`/`min`/`max`/`mean`/`first`/`last`/`get`)
  desboxam ao tipo do elemento → usáveis em contexto tipado.
- **f2:** `xs.pop()` in-place em listas dinâmicas compila para nativo.

### AEP-0023 — Frame nativo + data-parallel (0.34.0)
- **Frame construível em código nativo** (`data.from_cols/from_rows/frame/column`) com pipelines
  encadeáveis; `df.shard(rank, world)` (alinhado com `dataset.shard`).

### AEP-0024 — generalidade n-d + precisão mista (0.35.0–0.38.0)
- **CPU n-d geral:** `bmm` difunde dims de lote (NumPy), `matmul`/`attention` rank>2.
- **Precisão mista f16/bf16:** kernels GEMM CUDA (arredondam a half/bfloat16, acumulam f32),
  ~~**validados em hardware** (RTX 2000 Ada)~~ — **RETIFICADO em v0.41.0:** esta afirmação era um
  *falso-verde*. Os kernels NÃO compilavam (NVRTC sem `-I` para `cuda_fp16.h`), `CudaDevice::try_new()`
  devolvia `None` e os testes gpu-cuda **saltavam** (skip-pass), não validavam. A validação genuína em
  hardware só passou a acontecer em **v0.41.0** (ver entrada). Fallback CPU. **Exposto no `.az`:**
  `a.matmul_f16(b)` / `a.matmul_bf16(b)`. Reprodutível por (classe de device, dtype).

## [0.7.0] — 2026-06-23

### Backend nativo — AEP-0022 Fase 4 (módulos com efeitos)
- **Programas REAIS compilam para nativo** (JIT + AOT): os módulos com efeitos `io`, `fs`, `os`,
  `net`, `http` e `sql` passam pela mesma ponte (a stdlib Rust ligada faz o IO em *run time*).
  Suportado: io (read/write/append/lines/bytes), fs (exists/size/read_dir/create_dir_all/remove*/
  walk), os (env/set_env/args/cwd/exec/exit), http (get/post/put/delete/request + handlers
  síncronos), sql (sqlite/sqlite_exec/sqlite_query/postgres/mysql por caminho). (#343)
- **Equivalência provada** (mesmo output E mesmo efeito, com IO determinista): `fs.write`+`fs.read`;
  `os.env`; **SQLite CREATE+INSERT+SELECT → ficheiro `.db` byte-a-byte idêntico** (mesmo sha256) +
  mesmas linhas; um ELF nativo standalone a fazer fs+sqlite reais; `http.serve` respondeu a `curl`
  igual ao interpretador.
- *Fallback* (documentado): métodos de socket que devolvem tuplos (`AyValue` ainda sem tag de
  tuplo), `db.query` num Object de ligação, e `parallel.*` multi-thread.
- **Contrato AOT para efeitos**: "mesmo efeito dado o mesmo ambiente"; o binário nativo faz o IO ao
  CORRER, não ao compilar. Programas auto-contidos (sem *callbacks* `parallel.*` multi-thread) são
  agora compiláveis para nativo de ponta a ponta.

## [0.6.0] — 2026-06-22

### Backend nativo — AEP-0022 Fase 3 (callbacks através da fronteira)
- **Funções de ordem superior da stdlib compilam para nativo** (JIT + AOT): uma *closure* nativa
  pode ser passada a uma função da stdlib que a chama de volta. Suportado (same-thread,
  `native ≡ interpretador`): list `map`/`filter`/`reduce`/`find`/`position`/`sort_by`/`flat_map`
  e `retry.run` — incluindo *closures* que capturam o ambiente. (#340)
- **Trampolim**: `AyValue::Closure → Value::NativeClosure` — o thunk marshala os argumentos
  `Value→AyValue`, chama a *closure* nativa por aridade, propaga erros da *callback*, e devolve o
  resultado; a célula da *closure* é libertada uma vez no `Drop` (leak-free, sem use-after-free).
- **`parallel.map`/`parallel.go` ficam em *fallback*** (interpretador) **de propósito**: o ambiente
  da *closure* nativa tem *refcount* não-atómico, inseguro em threads de trabalho — correção acima
  de cobertura. Multi-thread seguro é uma fatia futura.

## [0.5.0] — 2026-06-22

### Backend nativo — AEP-0022 Fase 2 (handles de objecto)
- **Handles opacos (Tensor/Var/Gpt/Frame/Regex/Rng/…) atravessam a fronteira nativa**, pelo que o
  stack **ML/dados** compila para nativo (JIT + AOT): `linalg`, `autograd`, `nn`/`model`, `regex`,
  `random`, `complex`, `sci`, `time`, `tokenizer`, `dataset`, `quant`, `kvcache`. Ex.:
  `linalg.arange(6).reshape([2,3]).shape()` → `[2,3]` em nativo = interpretador. (#337)
- `AyValue` ganha o tag `Object` → célula `AyObject{drop_fn, payload}` (o `ayize-rt` mantém-se sem
  dependências: ponteiro opaco + callback de *drop*); o `ayize-rt-std` faz o *marshalling*
  `Value::Object ↔ AyValue::Object` (boxa o `Value` preservando o tipo + `Rc`; `Rc::clone` ao cruzar
  para o interpretador; Objects dentro de colecções tratados recursivamente). Aliasing partilhado
  correcto; leak-free.
- Continuam em *fallback* (próximas fases): chamadas com *callbacks* (`parallel.map`, `optim` —
  Fase 3) e módulos com efeitos (`io`/`fs`/`net`/`http`/`sql` — Fase 4).

## [0.4.0] — 2026-06-22

Início do projecto **stdlib no backend nativo** (AEP-0022): chamadas à stdlib começam a compilar
para nativo, reutilizando a stdlib Rust existente — o caminho para a cobertura AOT total.

### Backend nativo — AEP-0022 Fase 1 (módulos value-pure)
- **Chamadas a módulos *value-pure* compilam para nativo** (JIT + AOT): `math`, `stats`, `json`,
  `toml`, `yaml`, `csv`, `encoding`, `hash`, `crypto`, `text`, `uuid`. Ex.: `math.sqrt(16.0)`,
  `json.parse/to_string`, `stats.mean`, `encoding.base64_*`, `hash.sha256_hex` — todos
  `native ≡ interpretador`. (#334)
- **Ponte C-ABI de *marshalling*** (`ayize-rt-std`): `ayize_rt_call`/`ayize_rt_method` roteiam pela
  **mesma dispatch que o interpretador** (`modules.rs`), com conversão `AyValue ↔ Value` — uma só
  ponte reutiliza toda a stdlib (sem reimplementar). *Allow-list* de funções value-pure em tempo
  de compilação; o resto continua em *fallback* (interpretador) / erro claro no `build --native`,
  nunca um resultado errado.
- O binário AOT que usa a stdlib liga a `libayize_rt_std.a` (≈46 MB) — programas só-núcleo
  continuam a ligar a pequena `libayize_rt.a` (≈6 MB). A selecção de módulos por build (para
  reduzir tamanho) é a Fase 5 da AEP-0022.

> Continuam em *fallback* (próximas fases): módulos que devolvem *handles* opacos (`linalg`/`nn`/
> `gpt`/`frame`/`regex`/`random`/`time` — Fase 2), *callbacks* através da fronteira (`parallel.map`
> — Fase 3), e módulos com efeitos (`io`/`fs`/`net`/`http`/`sql` — Fase 4).

## [0.3.1] — 2026-06-22

### Backend nativo (AEP-0019 Fase 4)
- **Closures que capturam structs** agora compilam para nativo: acesso a campo (`u.age`) sobre um
  valor `Dynamic`/struct capturado passou a ser suportado (`ayize_rt_dyn_field` por nome; mutação
  de campo de struct heap através de uma captura com semântica de referência). Fechou a interação
  cruzada mais comum. Continuam em *fallback*: chamada de método sobre valor dinâmico, struct
  aninhada como campo, e chamadas à stdlib. (#331)

## [0.3.0] — 2026-06-22

Marco do backend nativo: a **Fase 4 do AEP-0019** trouxe **todos os tipos de valor do núcleo**
para a compilação AOT/JIT — cada um compila para binário nativo (`native ≡ interpretador`,
leak-free, verificado por equivalência), construídos sobre um valor *tagged* (`AyValue`) e o
runtime `ayize-rt` (refcount + malloc, sem dependências de terceiros).

### Backend nativo — Fase 4 completa (núcleo da linguagem)
- **Valor *tagged* `AyValue`** — torna o `Dynamic` compilável: valores dinâmicos e **coleções
  heterogéneas** (`[1, "a", true]`) compilam para nativo (antes caíam para o interpretador). (#324)
- **`Result` + `?`** (Ok/Err, propagação, is_ok/is_err/unwrap_or, `match Ok/Err`). (#325)
- **Maps e Sets** — ordenados por inserção (a casar com o `Rc<RefCell<Vec>>` do interpretador):
  literais, index, `for`, `.len`, `.contains`, `union/inter/diff`, etc. (#326)
- **Enums** (tipos-soma) + `match` com binding de payload e exaustividade. (#327)
- **Closures** + chamadas de ordem superior (captura por *snapshot*; *fallback* se uma captura
  for reatribuída, para casar com a ligação viva do interpretador). (#328)
- **Structs com campos heap** (string/list/map/…): literais, acesso/mutação de campo com
  aliasing partilhado, métodos. (#329)
- Listas escalares **mutáveis** (`.push`/`x[i]=v`) com aliasing correto. (#322)
- Tudo *leak-free* (refcount balanceado, `release` no fim de escopo; provado por contagem de
  objectos vivos a regressar ao baseline em 100k+ iterações).

> **Cobertura honesta.** Todos os tipos do núcleo compilam para nativo. Continuam a usar o
> interpretador (por *fallback* automático no `run`, ou erro claro no `build --native`): as
> **chamadas à stdlib** (`http`/`gpt`/`sql`/… — a stdlib ainda não está ligada nativamente — é o
> teto real para "100% de qualquer programa"), e algumas **interações cruzadas** (closure que
> captura uma struct, struct aninhada como campo de struct, captura viva mutável). Nunca um
> resultado errado: o que não compila corre no interpretador.

### Outras
- O binário é construído com `--features jit` (LLVM estaticamente ligado), portanto
  `ayize build --native` funciona de raiz, sem LLVM em runtime.

## [0.2.1] — 2026-06-22

### Backend nativo (AEP-0019 Fase 4)
- **Listas de escalares agora são mutáveis** no backend compilado (JIT + AOT): `xs.push(v)` e
  `xs[i] = v`, com **aliasing correto** (`let ys = xs; ys.push(3)` faz `xs` ver a mudança, como o
  `Rc<RefCell>` do interpretador). O `AyList` passou a *handle* fixo + buffer crescível separado (o
  *handle* nunca se move); `release` liberta buffer + *handle*; leak-free incluindo o realloc. (#322)

## [0.2.0] — 2026-06-22

Marco maior: a Ayize ganha um **backend nativo** (compilação AOT para binário ELF), uma **toolchain
ao nível do cargo/go** com ecossistema de pacotes git, e **rigor estático estilo Go**. O núcleo
LLM-native e a stdlib mantêm-se; tudo o que segue é aditivo ou corrige comportamento, com a
equivalência *compilado ≡ interpretado* como contrato.

### Backend nativo compilado (AEP-0019) — o destaque

- **IR tipada de nível médio (MIR)** entre a AST e o LLVM (`ayize-compiler/src/mir.rs`): CFG/SSA com
  tipos (`I64/F64/Bool/Str/List/Tuple/Struct/…/Dynamic`); `Dynamic` localiza a decisão de *fallback*
  num único ponto. Verificador + interpretador da MIR, validados por equivalência MIR ≡ interpretador.
  (#311)
- **O backend LLVM passa a compilar a partir da MIR** (deixa de ler a AST): fonte única de verdade
  para o *fallback* e para a geração de código; ~265 linhas de duplicação removidas. (#312)
- **`ayize build --native`** — compilação **AOT** para um **binário ELF nativo** real (emite
  ficheiro-objecto via LLVM + liga com `cc`); programa fora do subset → erro claro, nunca *fallback*
  silencioso. (#316)
- **Runtime nativo `ayize-rt`** (crate novo, sem dependências de terceiros): cabeçalho de *refcount* +
  alocador sobre `malloc`. (#317)
- **Tuplos** (#304), **strings + `print`** (#317), **interpolação `"${…}"`** (#319) e **listas
  homogéneas de escalares** (literal/indexação/`.len()`/`for`) (#320) compilam para nativo —
  todos `native ≡ interpretador`, incluindo floats *shortest-round-trip*.
- **Gestão de memória leak-free**: `retain`/`release` balanceados emitidos no fim de escopo
  (provado por contagem de objectos vivos a regressar ao baseline em 100k iterações; o JIT corre
  *in-process*, logo um *double-free* rebentaria os testes). (#318)
- Planos de implementação: **AEP-0019** (AOT LLVM), **AEP-0020** (kernels GPU de produção),
  **AEP-0021** (transporte NCCL/MPI). (#292)

> O backend compilado é *opt-in* de build (`--features jit`, requer LLVM 18). Subset actual:
> aritmética int/float, control-flow, recursão, structs+métodos, tuplos, strings (concat/interp/print)
> e listas de escalares imutáveis. Mutação de listas, listas heterogéneas, `Result`/`?`, enums e
> closures no backend são trabalho futuro da Fase 4.

### Toolchain & ecossistema (nível cargo/go) (#293, #294)

- Ecossistema **estilo Go (git, descentralizado)**: `Ayize.toml` com dependências git/path e
  `[workspace]`; **`Ayize.lock`** com o SHA exacto (reprodutível); semver + *resolver* transitivo;
  cache de git content-addressed.
- Comandos novos: **`build`** (binário self-contained), **`install`** (`~/.ayize/bin`), **`add`**
  (git/path/`url@tag`), **`update`**, **`tree`**, **`publish`** (modelo git-tag), **`bench`**,
  **`lint`**, **`doc`**.
- Os drivers SQL passam a estar atrás de uma *feature* opcional `sql` (binário ~10% mais pequeno
  sem eles). (#288)

### Linguagem

- **`&&` e `||` agora curto-circuitam** (interpretador + MIR + JIT) — o idioma `x != 0 && 10/x > 1`
  deixa de rebentar quando `x == 0`. (#313, #314)
- **`;` é um separador/terminador opcional** de statements (antes qualquer `;` dava erro de parse).
  (#297)
- **Declarações não usadas são erros de compilação, estilo Go**: variável local não usada (**E0431**)
  e import não usado (**E0432**) abortam `run`/`check`; parâmetros não usados continuam aviso;
  escape com prefixo `_`. (#301)
- **Lints estilo `go vet`/clippy** (avisos, não bloqueiam) — `W0004`–`W0016`: shadowing, auto-
  atribuição, comparação redundante, braço de `match` inalcançável, `Result` ignorado (errcheck),
  `mut` desnecessário, divisão por zero literal, condição constante, comparação com booleano literal,
  alias de import redundante, `else` desnecessário, operando booleano redundante, chave/elemento
  duplicado; e o código morto (`W0002`) passou a ser detectado de facto (estava implementado mas
  nunca ligado) e cobre `break`/`continue`. (#305, #307, #309)

### SQL — *beta-gate* fechado (#283, #284, #285)

- **API unificada** `query/rows/exec(sql[, params])` + `close()` nos três clientes (SQLite/Postgres/
  MySQL); o *dump* de tabela do SQLite passou a `read_table`.
- **Queries parametrizadas no SQLite** (ligadas ao nível do token — à prova de injeção).
- **Postgres `sslmode` não-silencioso**: aviso único quando a ligação fica não-autenticada.
- Ponte **`data.from_rows`/`from_cols`** + `frame.to_csv`/`to_json` (SQL → DataFrame).
- **Durabilidade do *writer* SQLite** (fsync + nome de temporário único). (#283)

### Numérico / ML

- **Broadcasting + operações de *view*** no autograd (add/sub/mul/div com *backward* por sum-reduce;
  reshape/permute/transpose), *gradient-checked*. (#287)

### Concorrência (#289)

- **Uma só superfície CSP** sobre os dois backends (cooperativo + M:N): a `queue` aceita os mesmos
  operadores `<-`/`close`/`for v in` que `chan`.
- Corrigido o *leak* do registo global de tarefas de `parallel.go` (passa a encolher após `wait`).

### Editor — VSCode & LSP (#302)

- **Highlight de `spawn go`**; **code actions** no LSP: remover import não usado (organize-imports
  automático ao salvar, estilo gopls) e prefixar variável não usada com `_`.

### Documentação & estrutura

- Guias novos: **tour/getting-started**, concorrência, *debugging*, modelos (carregar GGUF/safetensors),
  testes, referência do CLI; `PACKAGES.md` reescrito para o ecossistema git; `ERRORS.md` com causa +
  remediação por código. (#295, #296)
- *Toolchain* fixado (MSRV), `rustfmt`/`clippy`/`deny.toml`, **matriz de CI**, benchmarks `criterion`;
  fronteira *frontend → IR → backend* documentada. (#291)

### Correcções

- **`ayize fmt` sem perdas**: deixou de apagar `import`s e de transformar floats em ints (`3.0`→`3`).
  (#299)
- Estabilidade do *frame* de `eval_expr` (o limite de recursão E0522 volta a disparar antes de um
  stack overflow). (#314)

[0.7.0]: https://github.com/angolardevops/ayize/releases/tag/v0.7.0
[0.6.0]: https://github.com/angolardevops/ayize/releases/tag/v0.6.0
[0.5.0]: https://github.com/angolardevops/ayize/releases/tag/v0.5.0
[0.4.0]: https://github.com/angolardevops/ayize/releases/tag/v0.4.0
[0.3.1]: https://github.com/angolardevops/ayize/releases/tag/v0.3.1
[0.3.0]: https://github.com/angolardevops/ayize/releases/tag/v0.3.0
[0.2.1]: https://github.com/angolardevops/ayize/releases/tag/v0.2.1
[0.2.0]: https://github.com/angolardevops/ayize/releases/tag/v0.2.0
