# LE-016 — Engenharia de desempenho: medir, depois optimizar o interpretador

- **Estado:** Aceite (direcção) com ajuste, condicionado à Estratégia de validação (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Hugunin (dono), Pike, Raschka
- **Relacionados:** [ADR-0010](../../adr/0010-energia-medida.md) (este ADR complementa-o), [ADR-0002](../../adr/0002-modelo-de-execucao.md), [LE-007](LE-007-backend-do-compilador.md), [metodologia](../AYIZE_BENCHMARK_METHODOLOGY.md), [resultados](../AYIZE_BENCHMARK_RESULTS.md)

## Contexto

O ADR-0010 tornou medidos o desempenho e a energia do treino. Faltava uma linha de base para a
**linguagem**; a suite de [`benchmarks/`](../benchmarks/) fornece-a.

## Problema

O interpretador está muito abaixo das referências em código escalar:

| Workload | vs Rust/Go | vs CPython 3.15 | Ayize | CPython |
|---|---|---|---:|---:|
| `fib` | 186× / 150× | **15×** | 820 ms | 54 ms |
| `loop` | 77× | **3,6×** | 2 344 ms | 649 ms |

A promessa "interpretada como Python" cumpre-se na ergonomia, não no desempenho. Cada variável é
procurada por nome num `HashMap<String, Value>` por scope, subindo a cadeia de pais
(`ayize-interp/src/env.rs:10-24`). A contribuição de cada factor não foi perfilada.

## Alternativas

| Opção | Ganho esperado | Custo | Avaliação |
|---|---|---|---|
| A. AOT para tudo | Grande (paridade com Rust) | O subset ainda exclui canais e tensores; não ajuda o REPL | Complementar (LE-007), não substituto |
| B. Bytecode + VM | Grande | Reescrever o avaliador e manter dois contratos | Avaliar com protótipo |
| C. *Closure compilation* (AST → closures Rust) | Médio-grande | Menor do que B; reutiliza o AST | Avaliar com protótipo |
| **D. Primeiro, slots resolvidos; depois B vs C com protótipo** | Médio já, grande depois | Incremental | **Escolhida** |

## Evidências

Ver o Problema; dados brutos em `benchmarks/results/2026-12-21-m5pro-run1.json`.

## Trade-offs

Optimizar o interpretador compete por atenção com o núcleo tensorial (ADR-0002 §3). Justifica-se
porque o laço de controlo de todo o programa `.az` corre aqui, e o REPL também.

## Decisão

1. **Perfilar primeiro** (`perf`/Instruments sobre `fib` e `loop`) e publicar a repartição.
2. **Slots resolvidos:** o resolver atribui a cada variável um índice de frame; o avaliador deixa
   de usar `HashMap` por nome.
3. **Protótipo B vs C** sobre `fib`, `loop`, `floats` e `matmul`; escolher pelo ganho medido e
   pelo custo de manutenção do contrato do AEP-5.
4. **Objectivo mensurável:** paridade com CPython em `fib` e `loop` na mesma máquina (hoje 15× e
   3,6× atrás).
5. **A suite é a fonte de verdade.** Um número só entra na doc com o JSON e o commit.
6. **Gates de regressão** só em hardware dedicado, nunca em runners partilhados
   ([metodologia §6](../AYIZE_BENCHMARK_METHODOLOGY.md)).
   **Ajuste aceite:** enquanto os runners dedicados estiverem adiados
   ([LE-020](LE-020-provas-publicas-de-desempenho.md#ajuste-aceite-runners-dedicados-adiados)),
   o gate de regressão é a corrida manual de `ayize bench compare` no M5 Pro antes de cada
   release, sobre os mesmos JSON versionados do LE-020. Os runners partilhados continuam
   excluídos.

## Justificação

É o caminho incremental com o maior ganho por esforço, e mede antes de escolher a arquitectura
grande.

## Consequências

- A extensão da suite (rede, serialização, compilação) entra no roadmap Fase 7.

## Riscos

- Os slots partem a semântica de scopes dinâmicos (closures a capturar por referência).
  Mitigação: a conformance, e o teste de fugas de [LE-003](LE-003-modelo-de-memoria.md).

## Estratégia de validação

- `fib` ≤ 2× CPython depois dos slots; paridade depois de B ou C.
- Nenhuma regressão de > 5 % na mediana de nenhum workload.
- Conformance e `gradcheck` verdes.

## Estado

| Passo | Estado |
|---|---|
| 1. Perfilar | feito (2026-12-23) |
| 2. Slots resolvidos | feito, com outra forma (ver abaixo); **a meta do `fib` não foi atingida** |
| 3. Protótipo B vs C | feito (2026-12-23); **escolhido: B, bytecode** |
| 4. Pôr o motor escolhido no lugar do avaliador | aceite pelo mantenedor (2026-12-23); feito; desenho e resultados das fases abaixo |

**O perfil** (`sample`, macOS, antes do passo 2), em percentagem do tempo de CPU:

| | `fib` | `loop` |
|---|---:|---:|
| Alocar e libertar memória | 29 % | 35 % |
| Procurar nomes (hash, comparação, `env`) | 24 % | 27 % |
| Avaliador | 35 % | 34 % |

**O que se fez.** Os nomes de variáveis do AST são internados (`ayize-parser/src/name.rs`): comparar dois
nomes é comparar dois ponteiros. Um escopo local é uma lista curta guardada no próprio escopo, e passa a mapa
acima de 32 variáveis. Um bloco sem `let` corre no escopo de fora, e cada volta de um ciclo reutiliza o seu se
nenhuma closure ficou com ele. Uma closure passa a ser partilhada, em vez de copiada em cada leitura.

**Porque não um índice de frame**, como a decisão dizia. Um índice fixo obriga a resolver cada nome antes de
correr, e o REPL, o depurador, as cópias do `parallel.map` e as funções construídas no primeiro uso procuram
por nome no escopo vivo. A lista com ponteiros tira os dois custos do perfil sem mudar essa semântica. O que
ela ainda gasta (subir os escopos) só vale a pena tirar com o passo 3.

**Resultado**, mediana do tempo de CPU em 9 amostras intercaladas
([dados](../benchmarks/results/2026-12-23-m5pro-slots-ab.json)):

| | Antes | Depois | CPython 3.15 | Depois / CPython |
|---|---:|---:|---:|---:|
| `fib` | 860 ms | 324 ms | 54 ms | **6,0×** (meta: ≤ 2×) |
| `loop` | 2 463 ms | 798 ms | 660 ms | 1,21× |

O `fib` é quase só chamadas, e cada chamada ainda aloca um escopo e percorre a árvore. É o que o protótipo do
passo 3 tem de atacar.

### Passo 3: bytecode contra closures

O protótipo foi apagado na fase 3 do passo 4; está no histórico (#569).
Partilham a resolução de nomes para lugares fixos no frame e o `Value`, e pagam as obrigações do avaliador:
ceder a vez, limite de memória e de profundidade, linha para o traceback, anotações verificadas. A saída é igual
à do avaliador nos quatro programas.

Mediana do tempo de CPU, 9 amostras intercaladas
([dados](../benchmarks/results/2026-12-23-m5pro-prototipo.json)):

| | Avaliador | B, bytecode | C, closures | CPython 3.15 | B / CPython |
|---|---:|---:|---:|---:|---:|
| `fib` | 324 ms | **77 ms** | 88 ms | 55 ms | 1,4× |
| `loop` | 823 ms | **230 ms** | 286 ms | 710 ms | 0,32× |
| `floats` | 174 ms | **52 ms** | 57 ms | — | — |
| `matmul` | 354 ms | 115 ms | **105 ms** | — | — |

| | Avaliador | B | C |
|---|---:|---:|---:|
| Memória por chamada em recursão | 2 833 B | **141 B** | 793 B |
| Linhas do motor (sem a parte comum) | — | 523 | **423** |

**Recomendação: B.** A diferença de tempo entre os dois é pequena; decidem as outras duas razões:

- **Uma chamada não usa a pilha do Rust.** As tarefas `green` ficam mais pequenas, e a recursão funda deixa de
  depender de uma pilha de 1 GiB.
- **O estado de uma tarefa são dados** (registos, frames, próxima instrução), que o depurador, o perfil e o colector
  podem ler. Em C está espalhado por frames do Rust.

O preço é o compilador para bytecode, mais longo e com mais formas de errar do que o de closures.

**Limites da medição.** O protótipo só cobre o que os quatro programas usam. Faltam, e vão custar tempo:
variáveis capturadas por closures, `defer`, `?`, `match`, métodos de `struct`, o depurador e largar os valores
de um bloco quando ele acaba. A medição é um tecto do ganho, não uma promessa. O `fib` cumpre a meta de 2× da
validação, mas ainda não a paridade do objectivo.

**Como substituir o avaliador** (passo 4), sem manter dois contratos para sempre:

1. O motor novo corre uma função se souber compilá-la toda; senão, corre-a o avaliador actual. A fronteira é a
   chamada, que já passa por `Value::Closure`.
2. A conformance corre nos dois, e tem de dar a mesma saída e os mesmos códigos de erro.
3. A cobertura cresce por construção da linguagem, medida em funções da conformance que o motor compila.
4. Com 100 %, o avaliador de árvore é apagado.

### Passo 4: desenho

**A mesma operação, um só código.** O avaliador mistura avaliar os operandos com aplicar a operação. Separam-se: a
parte que recebe valores (indexar, ler e escrever campos, despachar um método, `match`, atribuição composta) passa a
funções que os dois motores chamam. As mensagens e os códigos de erro ficam num sítio só. O bytecode tem código
próprio apenas para os caminhos rápidos de `int`, `float` e listas.

**Quando se compila.** Por closure, dentro da tarefa a que pertence: o código pode então guardar `Value`s e as
verificações de tipo já resolvidas. Uma função com um ciclo compila-se na primeira chamada, as outras ao fim de
algumas. Uma lambda criada e chamada uma vez por volta, ou o corpo de uma tarefa `spawn` curta, não paga a compilação.

**O que corre no avaliador.** Uma função que o compilador não saiba tratar por inteiro corre como hoje. Com o
depurador ligado, todas. A fronteira é a chamada, nos dois sentidos.

**Nomes de fora.** As variáveis locais têm um registo fixo. As outras (funções de topo, módulos, capturas) procuram-se
no ambiente da closure, como hoje. Uma função que cria closures fica no avaliador na fase 1, porque as locais dela
podem ser capturadas.

**O que não pode mudar, e como se garante:**

| Obrigação | No bytecode |
|---|---|
| Um valor morre no fim do bloco (fecha um ficheiro, larga um canal) | o fim do bloco e cada volta limpam os registos do bloco; um temporário é movido, não copiado |
| Colector de ciclos | os registos contam como donos de fora: retém de mais, nunca liberta de mais |
| Traceback com linha e coluna | a posição escreve-se antes de qualquer operação que possa falhar ou sair do motor |
| Ceder a vez, `AYIZE_MEMLIMIT`, perfil | em cada chamada e em cada volta; a memória também antes de sair do motor |
| E0522 aos 10 000 níveis | o contador é o mesmo, também quando os motores se chamam um ao outro |

**Fases:**

1. Motor com variáveis, aritmética, ciclos, chamadas, listas, mapas, campos, métodos, `match`, `if let` e `?`.
2. Closures que capturam locais, `defer`, `spawn`, `select` e compreensões.
3. Depurador e expressões de IA. Com a conformance toda compilada, apaga-se o avaliador de árvore e o protótipo.

**Gate de cada fase:** a conformance dá a mesma saída e os mesmos erros nos dois motores; nenhum benchmark piora mais
de 5 %; mede-se a percentagem de funções da conformance que o motor compila.

### Passo 4: resultado da fase 1

O motor está em `ayize-interp/src/vm/`. Compila 192 das 258 funções da conformance (74 %). As outras correm no
avaliador, por causa de `spawn` (28), closures (25), `select` (8), expressões de IA (2), `defer` (2) e
compreensões (1).

Mediana do tempo de CPU, o mesmo binário nos dois motores, 9 amostras intercaladas
([dados](../benchmarks/results/2026-12-23-m5pro-bytecode.json)):

| | Avaliador | Com bytecode | Ganho | CPython 3.15 |
|---|---:|---:|---:|---:|
| `fib` | 335 ms | **115 ms** | 2,9× | 54 ms |
| `loop` | 794 ms | **164 ms** | 4,8× | 661 ms |
| `floats` | 169 ms | **54 ms** | 3,1× | — |
| `matmul` | 330 ms | **91 ms** | 3,6× | — |
| `resultados` (`Result`, `?`, `match`) | 108 ms | **51 ms** | 2,1× | — |
| `palavras` (mapas) | 82 ms | **52 ms** | 1,6× | — |
| `metodos` (campos e métodos) | 112 ms | **82 ms** | 1,4× | — |
| `collections` | 152 ms | **111 ms** | 1,4× | — |
| `strings` | 35 ms | **29 ms** | 1,2× | — |
| `chan` | 612 ms | 618 ms | 1,0× | — |
| `spawn` | 522 ms | 529 ms | 1,0× | — |

Uma chamada em recursão ocupa 425 B, contra 3 490 B no avaliador.

**O `fib` fica a 2,1× do CPython**, logo acima da meta de 2×, e mais lento do que o protótipo (77 ms). O protótipo não
largava os valores no fim de cada bloco nem partilhava as operações com o avaliador. O `loop` já é 4× mais rápido
do que o CPython. Canais e `spawn` não ganham: o tempo deles é do scheduler.

**Como se garante a igualdade.** `AYIZE_ENGINE=tree` corre tudo no avaliador, e `AYIZE_ENGINE=bytecode` compila na
primeira chamada. `ayize-cli/tests/engines.rs` corre a conformance e mais de cem casos difíceis nos dois, e compara
saída, erros com posição e código de saída. `ayize-interp/src/vm/tests.rs` compara o momento em que cada valor morre.

**Numa tarefa `spawn`**, também uma função com um ciclo só se compila ao fim de quatro chamadas: cada tarefa tem as suas
closures, e uma tarefa curta não recuperaria o custo. Um ciclo longo escrito directamente no corpo de uma tarefa fica,
por isso, no avaliador; dentro de uma função chamada várias vezes, não.

### Passo 4: resultado da fase 2

O motor compila agora 256 das 258 funções da conformance (99 %). As duas que faltam usam expressões de IA, que são da
fase 3.

**Closures.** O compilador vê que nomes as closures de uma função usam. Só essas variáveis vão para um escopo; as
outras ficam em registos. As closures criadas no mesmo sítio partilham o código e a contagem de chamadas: uma lambda
dentro de um ciclo compila-se uma vez, e não uma por volta.

**`defer`.** O código dos `defer` de um bloco escreve-se uma vez, no fim dele, e todas as saídas passam por lá: o fim
normal, `return`, `break`, `continue`, `?` e um erro. Um `defer` que usa uma variável declarada depois dele no mesmo
bloco deixa a função no avaliador.

Mediana do tempo de CPU, nas condições da fase 1 ([dados](../benchmarks/results/2026-12-24-m5pro-bytecode-fase2.json)):

| | Avaliador | Com bytecode | Ganho |
|---|---:|---:|---:|
| `closures` (closures, compreensões, `defer`) | 134 ms | **52 ms** | 2,5× |
| `fib` | 347 ms | **114 ms** | 3,1× |
| `loop` | 822 ms | **159 ms** | 5,2× |
| `floats` | 179 ms | **43 ms** | 4,1× |
| `chan` | 602 ms | 527 ms | 1,1× |
| `spawn` | 532 ms | 526 ms | 1,0× |

Contra o binário da fase 1, nenhum benchmark piora. O `closures` passa de 115 para 53 ms. Uma chamada em recursão
ocupa 461 B (425 B na fase 1).

**O que muda em relação ao avaliador, de propósito:**

- Uma closure deixa de segurar as variáveis que não usa: morrem no fim do bloco delas. `let f = fn(x) => x + i` já não
  é um ciclo à espera do colector, porque a `f` não está no escopo que a closure usa. `ayize test --leaks` compila
  tudo na primeira chamada, para o veredicto não depender de quantas vezes uma função correu.
- Um erro dentro de um `defer` aponta para a linha do `defer`, nos dois motores. Antes apontava para a última linha
  que tinha corrido.

### Passo 4: resultado da fase 3, primeira parte

Todas as funções correm em bytecode, e também o depurador, as expressões de IA, o REPL e os valores de topo. O
avaliador de árvore só corre com `AYIZE_ENGINE=tree`. Apagá-lo é uma alteração à parte.

**Compila-se na primeira chamada.** O aquecimento de quatro chamadas desapareceu. Medido com o binário da fase 2,
compilar logo custa 1 a 2 % no `spawn`, que lança 10 000 tarefas e compila em cada uma, e nada nos outros. Em troca, uma
função deixa de mudar de motor a meio do programa.

**Depurador.** Com ele ligado, todas as variáveis vivem em escopos, como no avaliador, e cada statement começa por uma
instrução que pergunta se é para parar. Um programa percorrido passo a passo dá as mesmas 80 paragens, com as mesmas
variáveis e avaliações, que na fase 2.

**Funções enormes.** Os saltos passam a longos quando a função não cabe nos curtos, e um literal grande não gasta um
registo por elemento. Fica um limite de 65 535 statements, constantes ou registos por função, e de 254 argumentos por
chamada (E0616). O avaliador não o tinha.

**O que muda de propósito:** o nome num `defer` é o que valia quando ele se escreveu. No avaliador, se o bloco declarasse
depois outra variável com esse nome, o `defer` via a nova; a análise estática já o lia como o bytecode.

**Desempenho:** contra o binário da fase 2 (13 a 15 amostras intercaladas), nenhum benchmark piora mais de 5 %. O pior é o
`chan`, com 2 %. O `fib` e o `matmul`, que noutra medição tinham parecido
perder 5 % na fase 2, foram repetidos com a máquina parada (41 amostras, nas duas ordens) e não perderam.

### Passo 4: resultado da fase 3, segunda parte

O avaliador de árvore e o protótipo foram apagados, e com eles a variável `AYIZE_ENGINE`. Se o bytecode tiver um erro, já
não há outro motor para onde fugir: só uma versão anterior.

**O que fica no lugar da comparação.** `ayize-cli/tests/bytecode.rs` corre os mesmos casos difíceis contra
`bytecode.txt`: a saída, os erros com a posição e o código de saída. `vm/tests.rs` faz o mesmo ao momento em que cada
valor morre (`mortes.txt`). Os dois ficheiros foram gravados com o avaliador, e o bytecode deu o mesmo.

**Desempenho:** contra a fase 2, nenhum benchmark piora mais de 5 %. O `floats` perde o que tinha ganho na primeira parte
(37 ms, contra 43 ms agora e 42 ms na fase 2). O ciclo dele não mudou: muda a forma como o compilador Rust arruma a
função do motor.

**Memória por tarefa parada**, em Linux arm64 com `green`: 10,8 KiB num `recv` e 11,0 KiB num `for`, contra 10,1 e 10,3
na fase 2 (diferença entre 20 000 e 60 000 tarefas). O aumento é o código compilado, que cada tarefa tem para si; já vem
da primeira parte. O critério do AEP-0029 é 12 KiB.

## Condições para revisão

- Se o perfil mostrar que a verificação de overflow ou o `RefCell` dominam, e não o lookup de
  nomes.
