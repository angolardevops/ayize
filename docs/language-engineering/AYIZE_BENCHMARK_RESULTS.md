# Resultados de benchmarks — linha de base Fase 0

> **Data:** 2026-12-21 · **Commit:** `bf392ab` · **Máquina:** Apple M5 Pro, 18 núcleos, 24 GiB,
> macOS 26.5.1 · **Método:** [AYIZE_BENCHMARK_METHODOLOGY.md](AYIZE_BENCHMARK_METHODOLOGY.md)
> · **Dados brutos:** [`benchmarks/results/2026-12-21-m5pro-run1.json`](benchmarks/results/2026-12-21-m5pro-run1.json)
> (7 amostras por célula, após 1 aquecimento; mediana do wall time do processo inteiro).

**Aviso de leitura.** A máquina **não estava parada** (outras sessões e agentes de auditoria
activos). Células com CV > 10 % estão marcadas com ⚠ e devem ser lidas como ordem de grandeza.
Todas as implementações produziram stdout idêntico em todas as células (verificado pelo runner).

## 1. Tempo (mediana)

| Workload | Rust 1.100.1 | Go 1.27.5 | Ayize interp | Ayize JIT | Ayize AOT | interp/Rust | interp/Go | AOT/Rust |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `hello` (arranque) | 3,5 ms | 3,5 ms | 6,4 ms | — | — | 1,9× | 1,8× | — |
| `fib` (fib 30) | 4,4 ms | 5,5 ms | 820 ms | 23,4 ms | 5,7 ms | 186× | 150× | 1,30× |
| `loop` (10M it.) | 30,5 ms | 30,6 ms | 2 344 ms | 58,8 ms | 30,1 ms | 77× | 77× | 0,99× |
| `floats` (Mandelbrot) | 4,4 ms | 4,8 ms | 442 ms | 23,0 ms | 4,7 ms | 101× | 93× | 1,08× |
| `matmul` (120², listas) | 4,3 ms | 4,5 ms | 1 022 ms | n/c | n/c | 239× | 230× | — |
| `tensor` (512², **assimétrico**) | 20,2 ms¹ | 50,5 ms¹ | 12,7 ms² | n/c | n/c | 0,6× | 0,3× | — |
| `collections` | 54,2 ms | 44,7 ms | 264 ms ⚠ | n/c | n/c | 4,9× | 5,9× | — |
| `strings` | 7,0 ms | 8,2 ms | 49 ms ⚠ | n/c | n/c | 7,0× | 6,0× | — |
| `chan` (100k, sem buffer) | 164 ms ⚠ | 14,5 ms | 506 ms ⚠ | n/c | n/c | 3,1× | 35× | — |
| `spawn` (10k tarefas vivas) | 1 015 ms³ ⚠ | 12,1 ms ⚠ | **10 907 ms** ⚠ | n/c | n/c | 11× | **903×** | — |

n/c = fora do subset compilável (ver [auditoria do compilador](evidence/audit-compiler.md)).
¹ matmul ingénuo i-k-j, 1 thread. ² kernel `@` da stdlib (Rust, multi-núcleo, f64): **não é uma
comparação de linguagens**, é o resultado do código idiomático de cada uma. ³ 10k OS-threads (a
std do Rust não tem tarefas leves).

JIT inclui compilar o programa com LLVM em cada execução (≈ 18–25 ms fixos).

## 2. Memória (pico de RSS do processo)

| Workload | Rust | Go | Ayize interp | Ayize JIT | Ayize AOT |
|---|---:|---:|---:|---:|---:|
| `hello` | 1,6 MiB | 4,2 MiB | 17,8 MiB | — | — |
| `fib` | 1,6 MiB | 4,2 MiB | 18,2 MiB | 78,0 MiB | 1,5 MiB |
| `loop` | 1,6 MiB | 4,3 MiB | 17,9 MiB | 78,7 MiB | 1,6 MiB |
| `matmul` | 2,2 MiB | 5,4 MiB | 21,9 MiB | — | — |
| `tensor` | 7,7 MiB | 11,0 MiB | 38,5 MiB | — | — |
| `collections` | 26,2 MiB | 26,4 MiB | 88,6 MiB | — | — |
| `strings` | 7,1 MiB | 13,2 MiB | 49,0 MiB | — | — |
| `spawn` | 160,7 MiB | 9,0 MiB | 37,2 MiB | — | — |

## 3. Tamanho de binário e tempo de compilação

| Artefacto | Tamanho | Dependências dinâmicas | Fonte |
|---|---:|---|---|
| `ayize` 0.51.0 instalado (sem `jit`) | 11 MB | só frameworks do sistema | auditoria do compilador |
| `ayize` com `--features jit` | 53 MB | **`libzstd` e `libunwind` do Homebrew** | `otool -L` (esta corrida) |
| AOT `fib` (core) | 452 KB | só `libSystem` | esta corrida |
| AOT com stdlib (embute o interpretador) | ≈ 5,1 MB | `libSystem`, Security, CoreFoundation | auditoria do compilador |
| `rs_fib` (rustc -O3) | — (não medido) | `libSystem` | — |
| `ayize build --native fib.az` | 0,05–0,07 s | — | esta corrida / auditoria |

## 4. Resultados de outras sondas (auditorias)

| Medição | Valor | Fonte |
|---|---|---|
| 4 tarefas CPU com `spawn` vs 1 | 4,1–4,5× mais lento (sem paralelismo) | [concorrência](evidence/audit-concurrency.md) |
| 4 tarefas CPU com `spawn go` vs 1 | ≈ 1,3–1,9× wall, user 3,4–4,4 s (paralelismo real ≈ 3,2×) | idem |
| 100k `spawn` sequenciais | 2,24 s (≈ 22 µs/spawn) | idem |
| 1000 tarefas vivas | 5,66 s wall, **85 s sys** | idem |
| 3000 tarefas vivas | não terminou em 110 s | idem |
| `chan(1024)`, 1M ints | 0,82 s (≈ 1,2 M msg/s) | idem |
| Fuga por closure `let` num laço | ≈ 1,1 KB/iteração (452 MB a 400k) | [memória](evidence/audit-memory.md) |
| Laço AOT de 4M iterações (listas/strings/structs) | RSS estável 6,4 MB | idem |
| Treino GPT `small` (12 M parâmetros), CPU | 808–814 tokens/s, 40–44 mJ/token | [BENCHMARKS.md](../BENCHMARKS.md) |

## 5. O que estes números dizem (e não dizem)

1. **O AOT empata com Rust e Go** em código escalar (`fib`, `loop`, `floats`: 0,99–1,30× do Rust).
   É uma **vantagem demonstrada de paridade** no subset compilável, não de superioridade. O
   subset ainda exclui canais, tensores e `len(string)`.
2. **O interpretador está 77–239× abaixo** de Rust/Go em código escalar, e **também abaixo do
   CPython**. Medição de referência, mesma máquina, mediana de 5, `python3 -I`, Python 3.15.3,
   fontes em [`benchmarks/py/`](benchmarks/py/): `fib` 54 ms contra 820 ms na Ayize (**15×**);
   `loop` 649 ms contra 2 344 ms (**3,6×**). A promessa "interpretada como Python" (ADR-0001)
   cumpre-se na ergonomia, **não no desempenho do interpretador**. O custo vem do *tree-walking*
   sobre `Rc<RefCell<Value>>`, sem bytecode: cada variável é procurada por nome num
   `HashMap<String, Value>` por scope, subindo a cadeia de pais (`ayize-interp/src/env.rs:10-24`).
   A contribuição de cada factor não foi perfilada. Define onde o código quente tem de viver hoje: na stdlib ou no AOT.
3. **Colecções e strings ficam a 5–7×.** O trabalho real é feito em Rust na stdlib. O modelo
   "batch > loops" funciona.
4. **`tensor`**: o código óbvio em Ayize é mais rápido do que o código óbvio em Rust ou Go,
   porque chama um kernel multi-núcleo. É um argumento de **ergonomia**, não de linguagem.
5. **A concorrência é o maior défice medido.** Com 10k tarefas vivas a Ayize fica três ordens de
   grandeza abaixo do Go. A causa é estrutural: uma OS-thread por tarefa, um só `Condvar` e
   `notify_all`. A branch `perf/sched-acordar-dirigido`, em curso noutra sessão e não avaliada
   aqui, parece atacar exactamente isto.
6. **Memória:** o interpretador custa ≈ 18 MiB de base. É ≈ 4× o Go e ≈ 11× o Rust, aceitável
   para uma ferramenta. O AOT fica igual ao Rust.

## 7. Rede (HTTP "hello")

3 rondas × 5 s, ordem rotativa, pausa de 35 s para o `TIME_WAIT`. Detalhe, tabela completa e
discussão no [plano de memória, I/O e rede §1.3](AYIZE_MEMORY_IO_NETWORK_PLAN.md). Dados:
[`results/2026-12-21-m5pro-net-3rounds.jsonl`](benchmarks/results/2026-12-21-m5pro-net-3rounds.jsonl).
Reprodução: `benchmarks/net/run_net.sh` + `summarize.py`.

| Modo | Ayize | Go `net/http` | Rust std |
|---|---:|---:|---:|
| close, c=32 (req/s, mediana) | 25 410 | 25 148 | 26 542 |
| keep-alive, c=256 (req/s, mediana) | 26 998 (sem keep-alive) | 159 465 | 156 614 |
| keep-alive, c=256 (p99) | 69 ms | 5,3 ms | 4,2 ms |
| RSS do servidor | 18,5 MiB | até 32,5 MiB | até 8,2 MiB |

Não há tokio/hyper nesta linha de base (dependências externas); entram no
[LE-020](adr/LE-020-provas-publicas-de-desempenho.md) como tecto do Rust.

## 6. Reprodução

```console
$ cd docs/language-engineering/benchmarks
$ ./build.sh /tmp/bin /caminho/ayize-jit
$ python3 run.py /tmp/bin ~/.ayize/bin/ayize /caminho/ayize-jit 7 > results/novo.json
```
