# Metodologia de benchmarks — Ayize vs Rust vs Go

> **Estado:** Fase 0 (linha de base). **Data:** 2026-12-21. **Commit:** `bf392ab`.
> Resultados em [AYIZE_BENCHMARK_RESULTS.md](AYIZE_BENCHMARK_RESULTS.md). Código em
> [`benchmarks/`](benchmarks/). Regra herdada do [ADR-0010](../adr/0010-energia-medida.md):
> nenhum número aparece na documentação sem o JSON bruto e o commit ao lado.

## 1. O que esta suite mede (e o que não mede)

A pergunta da Fase 0 não é "a Ayize é mais rápida?". É: **quanto custa hoje cada camada de
execução da Ayize relativamente a Rust e Go, em workloads simples e equivalentes?** O objectivo é
fixar uma linha de base honesta para que as propostas do roadmap possam mostrar ganhos medidos.

Mede:

- custo do interpretador (`ayize run`) em chamadas, laços, floats, colecções,
  strings, canais e criação de tarefas;
- custo do JIT (`ayize run --jit`) e do AOT (`ayize build --native`) no subset compilável;
- arranque do processo (`hello`);
- pico de memória residente (RSS) do processo.

Não mede (ainda): rede, serialização, armazenamento, compilação incremental, latências de
cauda sob carga (P99/P99.9 de um serviço), energia por workload, recuperação após falhas,
cross-platform. Estão no plano da §7.

## 2. Workloads

| Workload | Exercita | Ayize | Rust | Go | Equivalência |
|---|---|---|---|---|---|
| `hello` | arranque do processo | `az/hello.az` | `rs/hello.rs` | `go/hello` | total |
| `fib` | chamadas recursivas, `fib(30)` | `az/fib.az`, `naz/fib.az` | `rs/fib.rs` | `go/fib` | total |
| `loop` | 10M iterações de `+ * %` inteiros | `az/loop.az`, `naz/loop.az` | `rs/loop.rs` | `go/loop` | total |
| `floats` | Mandelbrot 200×200, 50 iterações | `az/floats.az`, `naz/floats.az` | `rs/floats.rs` | `go/floats` | total |
| `matmul` | matmul ingénuo 120×120 sobre listas planas | `az/matmul.az` | `rs/matmul.rs` | `go/matmul` | total (mesmo algoritmo i-k-j) |
| `tensor` | matmul 512×512 | `az/tensor.az` (kernel `@` da stdlib) | `rs/tensor.rs` (ingénuo, 1 thread) | `go/tensor` (ingénuo, 1 goroutine) | **assimétrica** — ver §2.1 |
| `collections` | 200k `map[string]` insert + lookup, push + sort de 200k ints | `az/collections.az` | `rs/collections.rs` (`HashMap`) | `go/collections` | total; Ayize `sort()` devolve cópia, Rust/Go clonam antes de ordenar para igualar |
| `strings` | 100k `push` de strings, `join`, `split` | `az/strings.az` | `rs/strings.rs` | `go/strings` | total |
| `chan` | 100k inteiros por canal sem buffer entre 2 tarefas | `az/chan.az` | `rs/chan.rs` (`sync_channel(0)`, 2 OS-threads) | `go/chan` | semântica igual (rendezvous); modelo de tarefas diferente |
| `spawn` | 10k tarefas que enviam um valor | `az/spawn.az` (tarefas verdes `spawn`) | `rs/spawn.rs` (**10k OS-threads**: a std não tem tarefas verdes) | `go/spawn` (goroutines) | **assimétrica** — Rust std vs runtime; não se usou tokio para não introduzir dependências |

Todos os programas imprimem o mesmo resultado; o runner guarda o stdout e a comparação é feita
na tabela de resultados.

**Python.** Os sete programas de CPU e o `hello` têm versão em `py/` (`collections` está em
`py/collections_bench.py`, para não tapar o módulo `collections`). O `tensor` tem também uma versão numpy em
`py_numpy/`. Correm com `python3 -I`.

### 2.0 Três categorias, que nunca se misturam

O `ayize bench compare` só dá veredictos dentro de uma categoria:

| Categoria | Par | Workloads |
|---|---|---|
| interpretador | `ayize run` e Python | todos os de CPU menos o `tensor` |
| nativo | `ayize build --native` e Rust ou Go | `hello`, `fib`, `loop`, `floats` (os que o compilador aceita) |
| biblioteca | kernels e servidores das duas bibliotecas | `tensor` (o par justo é o numpy) e a suite `net` |

O arranque mede-se à parte: em cada ronda corre o programa vazio da mesma implementação, e a execução é a
diferença. O `chan` e o `spawn` não têm par na mesma categoria: ficam os tempos, sem veredicto.

### 2.1 Assimetrias declaradas

- **`tensor`** compara a forma idiomática Ayize ("batch > loops", princípio de McKinney: um
  kernel Rust multi-núcleo da stdlib) com uma implementação **ingénua** em Rust e Go. Não é uma
  comparação de linguagens; mostra o que um utilizador Ayize obtém ao escrever o código óbvio.
  A comparação justa é com o numpy (`--against numpy`); BLAS em Rust e Go fica para a Fase 7.
- **`spawn`** em Rust usa OS-threads porque a biblioteca padrão não tem tarefas leves.
  Comparar com `tokio` seria comparar com um runtime externo; fica registado como trabalho futuro.
- **`loop` em Python** corria no topo do ficheiro, onde as variáveis são globais, e levava mais do dobro do
  tempo. Está agora dentro de uma função. Os rácios contra Python medidos antes de 2026-12-25 favorecem a
  Ayize e não devem ser citados.
- **AOT/JIT** só correm `fib`, `loop` e `floats`: o subset compilável exige `main` a devolver um
  escalar e não suporta strings, listas dinâmicas, mapas nem canais (ver
  [auditoria do compilador](evidence/audit-compiler.md)). O binário AOT imprime o valor de retorno
  de `main`, que coincide com o `print` das outras versões.
- Os limites de `fib`/`loop` em Rust e Go dependem de `argv` para impedir que o compilador dobre o
  resultado em compile-time; o valor efectivo é o mesmo.

## 3. Ambiente controlado

| Variável | Valor |
|---|---|
| Hardware | Apple M5 Pro, 18 núcleos, 24 GiB |
| SO | macOS 26.5.1 (25F80) |
| Ayize (interpretador) | `~/.ayize/bin/ayize` 0.51.0, build release distribuído (sem `jit`) |
| Ayize (JIT/AOT) | `ayize` 0.51.0 construído a partir de `bf392ab` com `cargo build --release -p ayize-cli --features jit` (LLVM 18.1.8, Homebrew) |
| Perfil release Ayize | `opt-level=3`, `lto="thin"`, `codegen-units=1` (`ayize-lang/Cargo.toml`) |
| Rust | `rustc 1.100.1 (20ddd0171 2026-11-25)`, `-C opt-level=3`, sem LTO, sem `target-cpu=native` |
| Go | `go1.27.5 darwin/arm64`, `go build` com as flags por omissão (`GOGC=100`, `GOMAXPROCS`=núcleos) |
| Dependências externas nos benchmarks | nenhuma (só bibliotecas padrão) |
| Threads | por omissão de cada runtime (o interpretador Ayize corre tarefas `spawn` num só thread; ver [auditoria de concorrência](evidence/audit-concurrency.md)) |

### Limitações do ambiente

- **A máquina não estava parada.** Durante a corrida estavam activas outras sessões e agentes de
  auditoria (compilações e programas-sonda). Os coeficientes de variação (CV) vêm no JSON. Um
  resultado com CV > 10 % deve ser lido como ordem de grandeza.
- Sem fixação de frequência nem de afinidade de CPU (o macOS não expõe isso). Núcleos de
  performance e de eficiência misturados.
- RSS de `/usr/bin/time -l` é o pico do processo filho; para `ayize run` inclui o próprio
  interpretador e a stdlib carregada.

## 4. Procedimento

```console
$ cd docs/language-engineering/benchmarks
$ ./build.sh /tmp/ayize-bench-bin /caminho/para/ayize-com-jit   # Rust, Go e AOT
$ python3 run.py /tmp/ayize-bench-bin ~/.ayize/bin/ayize /caminho/para/ayize-com-jit 7 \
      > results/AAAA-MM-DD-maquina.json 2> results/AAAA-MM-DD-maquina.txt
```

Por cada par (workload, implementação):

1. uma corrida de aquecimento (page cache, `dyld`), descartada;
2. `REPS` corridas (7 nesta linha de base), cada uma um processo novo;
3. medição de wall time com `time.perf_counter()` à volta do processo inteiro — **inclui o
   arranque**, o que é deliberado: para um utilizador, `ayize run f.az` é a unidade de custo;
4. pico de RSS via `/usr/bin/time -l`;
5. registo de mediana, p95, mínimo, máximo, CV e todas as amostras brutas.

A métrica principal é a **mediana**. Rácios são calculados mediana/mediana. Com 7 amostras, o
"p95" é uma interpolação e não deve ser lido como latência de cauda de serviço.

## 5. Regras de honestidade

- Não se escolheram workloads em que a Ayize ganha; incluíram-se os que expõem o custo do
  interpretador.
- As versões Rust e Go são código idiomático directo, sem micro-optimizações nem
  desoptimizações deliberadas.
- Quando a equivalência não é total, a diferença está escrita na §2.1 e repetida junto do número.
- Nenhuma conclusão "Ayize supera X" é tirada destes dados.

## 6. Critérios de regressão propostos

A CI actual corre `bench-train (tiny)` e, em cada PR, `bench base vs PR` (`tools/bench/base-vs-pr.sh`):
compila a base e a PR e alterna as rondas das duas no mesmo runner. Nenhum dos dois é um gate, porque os
runners são partilhados; um benchmark mais lento aparece no resumo do job e confirma-se numa máquina
parada. Proposta, a validar com dados:

- correr esta suite em hardware dedicado (ou num runner auto-hospedado) por cada release;
- gate de regressão só quando houver ≥ 3 releases de histórico no mesmo hardware, com tolerância
  = max(5 %, 3 × CV observado) sobre a mediana;
- nunca usar os runners partilhados do GitHub como gate de performance.

## 7. Extensões planeadas (Fase 7 do roadmap)

| Grupo | Cenário | Pré-requisito |
|---|---|---|
| Networking | servidor HTTP eco, cliente TCP, P50–P99.9 com `wrk`/`oha` | servidor `http` com concorrência real |
| Serialização | `json.parse`/`json.stringify` de 10 MB | — (já viável) |
| Storage | escrita/leitura sequencial e aleatória | — (já viável) |
| Compilação | `ayize check` e `build --native` frio/quente | cache de compilação (inexistente) |
| Runtime | arranque, shutdown, 1M tarefas | scheduler com tarefas baratas |
| Memória | RSS estável vs pico, memória devolvida ao SO, ciclos | ver [AYIZE_MEMORY_MODEL.md](AYIZE_MEMORY_MODEL.md) |
| Stress / recuperação | saturação CPU/RAM, comportamento sob limite de memória | limites de memória (inexistentes) |
| Kernels | matmul com BLAS/`gonum`/`ndarray` vs kernel Ayize | — |
| Energia | `ayize bench train` já mede (IOReport/RAPL) | estender a esta suite |
