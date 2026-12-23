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

> O ponto 2 descreve a linha de base. Desde 2026-12-23 o interpretador é 2,7 a 3,1 vezes mais rápido em `fib` e
> `loop`: ver a [§9](#9-interpretador-depois-dos-nomes-internados-2026-12-23).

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

Esta ronda é anterior ao keep-alive do `http.serve`; a medição depois dele está no [§8.1](#81-rede---suite-net).
Não há tokio/hyper nesta linha de base (dependências externas); entram no
[LE-020](adr/LE-020-provas-publicas-de-desempenho.md) como tecto do Rust.

## 8. `ayize bench compare` (2026-12-23)

Corrida do runner do [LE-020](adr/LE-020-provas-publicas-de-desempenho.md) com a ayize
0.53.0: 10 rondas, ordem rotativa, aquecimento, mediana com IC de 95 % por bootstrap.
M5 Pro, macOS, rustc 1.100.1 (20ddd0171 2026-11-25), go version go1.27.5 darwin/arm64. Build com o
perfil release do projecto (thin-LTO) e `--features jit`, commit `31587886`, árvore limpa. Nenhum
`cargo` nem `rustc` correu durante a medição (amostra a cada 2 s).
Dados brutos: [`results/2026-12-23-m5pro-compare.json`](benchmarks/results/2026-12-23-m5pro-compare.json).
A ronda anterior, com a 0.52.0, está em
[`results/2026-12-22-m5pro-compare.json`](benchmarks/results/2026-12-22-m5pro-compare.json).
Reprodução: `ayize bench compare --suite all --out resultado.json`.

**Tempo** (ms, mediana [IC 95 %], processo inteiro):

| Workload | Rust | Go | Ayize interp | Ayize AOT |
|---|---:|---:|---:|---:|
| hello | 1.4 [1.3–1.5] | 1.8 [1.6–1.9] | 10.4 [10.1–11.7] | — |
| fib | 2.7 [2.5–2.9] | 3.8 [3.7–3.9] | 829.0 [822.0–835.0] | 3.7 [3.4–4.0] |
| loop | 26.0 [25.6–26.4] | 26.4 [26.3–26.9] | 2369.3 [2353.4–2377.9] | 25.9 [25.7–26.1] |
| floats | 2.3 [2.1–2.8] | 2.8 [2.7–2.9] | 454.8 [452.2–459.9] | 2.5 [2.2–2.8] |
| matmul | 2.0 [1.6–2.1] | 2.4 [2.3–2.7] | 961.7 [955.3–971.0] | — |
| tensor | 17.1 [16.9–17.7] | 38.6 [38.1–39.0] | 15.7 [15.3–16.0] | — |
| collections | 26.2 [25.8–26.5] | 31.0 [30.9–31.5] | 227.0 [224.3–230.2] | — |
| strings | 4.3 [4.0–4.7] | 5.9 [5.8–6.1] | 53.3 [52.3–54.6] | — |
| chan | 139.9 [135.8–154.2] | 11.7 [11.5–11.9] | 490.4 [479.9–501.8] | — |
| spawn | 308.9 [307.4–311.1] | 5.2 [5.1–5.3] | 270.7 [262.4–285.1] | — |

**Pico de RSS** (MiB, mediana):

| Workload | Rust | Go | Ayize interp¹ | Ayize AOT |
|---|---:|---:|---:|---:|
| hello | 1.6 | 4.1 | 71.8 | — |
| fib | 1.6 | 4.1 | 72.0 | 1.6 |
| loop | 1.6 | 4.1 | 71.9 | 1.6 |
| floats | 1.6 | 4.1 | 72.1 | 1.6 |
| matmul | 2.2 | 5.3 | 75.9 | — |
| tensor | 7.7 | 10.9 | 92.4 | — |
| collections | 24.5 | 23.5 | 150.8 | — |
| strings | 7.1 | 10.4 | 101.1 | — |
| chan | 1.7 | 4.2 | 72.1 | — |
| spawn | 160.6 | 8.7 | 90.3 | — |

¹ O RSS do interpretador vem do binário com `--features jit`, que carrega o LLVM (≈ 70 MiB). O
binário instalado sem jit fica em ≈ 18 MiB ([§2](#2-memória-pico-de-rss-do-processo)). Por isso
não há afirmações de memória sobre o interpretador.

**`spawn`:** tinha descido de 10 907 ms (2026-12-21) para ≈ 370 ms (2026-12-22) com o acordar
dirigido do escalonador ([#495](https://github.com/angolardevops/ayize/pull/495), ponto 1 do
LE-006), e está agora em ≈ 270 ms: 0,88× das OS-threads do Rust, mas ainda ≈ 52× atrás das
goroutines do Go. É o backend por omissão (`threads`); esta suite não mede o `green`.

**Afirmações verificadas** ([`docs/claims.toml`](../claims.toml), `ayize bench claims`): 11, todas
sobre o binário AOT de `fib`, `loop` e `floats`:
- pico de RSS menor do que o do Go (0,38–0,39×);
- pico de RSS até 1,2× o do Rust (0,96–0,98×);
- tempo até 1,3× o do Rust em `loop` (1,00×) e `floats` (1,13×), que é o alvo do LE-007;
- tempo não pior do que o do Go (0,92–0,98×).

**Retirada a 2026-12-22:** o tempo do `fib` até 1,3× o do Rust. Com a 0.51.0 deu 1,26×, com a
0.52.0 1,33× e com a 0.53.0 1,37×. O `fib` corre em ≈ 3 ms, onde o arranque do processo pesa e
0,1 ms muda o rácio.

Não há afirmações sobre o interpretador nem sobre o `tensor`, que é uma comparação assimétrica.

### 8.1 Rede (`--suite net`)

10 rondas × 5 s por servidor e modo, com um servidor fresco em cada ronda e 1 s de aquecimento.
O gerador de carga é Go e corre na mesma máquina. Zero erros em todas as medições. O binário
`ayize` é o 0.53.0 sem jit nem gpu, com o perfil release do projecto, commit `31587886`. Dados:
[`results/2026-12-23-m5pro-net.json`](benchmarks/results/2026-12-23-m5pro-net.json).

| | Ayize `http.serve` | Go `net/http` | Rust std |
|---|---:|---:|---:|
| keep-alive, c=32: req/s (mediana [IC 95 %]) | 90 707 [90 313–91 278] | 112 480 [111 894–112 790] | 146 709 [146 532–147 041] |
| keep-alive, c=32: p99 | 0,66 ms | 0,71 ms | 0,40 ms |
| keep-alive, c=32: RSS do servidor | 18,8 MiB | 24,6 MiB | 2,7 MiB |
| keep-alive, c=256: req/s (mediana [IC 95 %]) | 83 590 [83 035–83 937] | 145 797 [145 649–145 928] | 152 693 [152 499–153 122] |
| keep-alive, c=256: p99 | 5,44 ms | 3,79 ms | 2,67 ms |
| keep-alive, c=256: RSS do servidor | 27,0 MiB | 31,5 MiB | 8,1 MiB |

- **Com c=32, perto do Go:** 0,81× o débito do Go e 0,62× o do Rust std. O p99 (656 µs) é **menor**
  do que o do Go (706 µs), sem sobreposição dos IC, mas a margem é pequena (7 %).
- **Com c=256, continua atrás:** 0,57× o Go e 0,55× o Rust std, e p99 pior do que os dois. Com a
  máquina parada as rondas ficaram entre 82 800 e 84 100 req/s. Com carga de fundo variam muito mais.
  Ver [§8.2](#82-a-queda-de-débito-com-256-ligações).
- **Memória:** o servidor usa menos do que o Go (0,76× com c=32 e 0,86× com c=256), mas muito mais
  do que o Rust std (≈ 3,3–7,0×).

**Perda desde a #509.** O commit `d91e05d1` (o `main` depois da
[#509](https://github.com/angolardevops/ayize/pull/509), que não entrou na tag v0.52.0) foi
compilado com as mesmas opções e medido a seguir, na mesma máquina parada
([dados](benchmarks/results/2026-12-23-m5pro-net-controlo-0.52.0.json)):

| Ayize `http.serve` | `d91e05d1` | 0.53.0 | diferença |
|---|---:|---:|---:|
| c=32: req/s | 97 931 [97 490–98 372] | 90 707 [90 313–91 278] | −7.4 % |
| c=32: p99 | 629 µs | 656 µs | +4.3 % |
| c=32: RSS | 17,8 MiB | 18,8 MiB | +5.4 % |
| c=256: req/s | 89 355 [88 670–89 709] | 83 590 [83 035–83 937] | −6.5 % |
| c=256: p99 | 5236 µs | 5436 µs | +3.8 % |
| c=256: RSS | 27,9 MiB | 27,0 MiB | −3.2 % |

O débito do servidor desceu ≈ 7 % entre os dois commits. **Parte da causa é o alocador que conta**
(#522): as ligações lêem e analisam os pedidos em várias threads, e todas somavam no mesmo contador.
Com um contador por thread também no `http.serve`, o débito sobe **3,0 %** (c=32; mediana de 12
rondas válidas, subiu em 11; uma ronda só conta se o binário de controlo, medido antes e depois,
passar de 86 000 req/s). O p99 não mudou. O resto da perda não está explicado.

**Corridas rejeitadas.** Uma primeira série usou binários com `LTO=off`, que não são os do release, e
não conta. Nela, a primeira corrida falhou a afirmação do p99 (793 µs contra 752 µs do Go), com
o Rust e o Go também perturbados. Quatro das cinco repetições foram rejeitadas por essa razão: o
p99 do Rust ou do Go passou de 1,5× o valor da ronda anterior enquanto outros programas
compilavam. O p99 com c=32 só se reproduz com a máquina parada.

**Afirmações verificadas:** 5.
- O RSS é menor do que o do Go nos dois modos.
- O p99 com c=32 é menor do que o do Go.
- O débito é pelo menos 0,6× o do Go com c=32 e 0,3× com c=256. São chãos contra regressões, não
  vantagens.

### 8.2 A queda de débito com 256 ligações

Investigada a 2026-12-22, com rondas isoladas e o `wait4` do servidor:
- **Onde vai a CPU:** ≈ 20 µs de CPU de sistema por pedido, contra ≈ 9 µs em espaço de
  utilizador, e ≈ 2,3 trocas de contexto involuntárias por pedido. O `sample` do macOS mostra o
  tempo nas esperas e nos acordares de `Condvar` do escalonador, e quase nada no interpretador.
- **Porquê:** só a tarefa com o token corre `.az`. Cada pedido larga o token para ler e para
  escrever, e retomá-lo obriga o kernel a acordar uma thread. Se essa thread demora a ganhar um
  núcleo, o servidor inteiro pára à espera dela.
- **Sensibilidade à carga de fundo:** em rondas intercaladas com o mesmo ruído (outra sessão a
  correr testes a 15–690 % de CPU), o Go ficou entre 144 000 e 149 000 req/s, e a Ayize variou
  entre 37 000 e 63 000.
- **Uma experiência confirma o tecto:** escrever a resposta sem largar o token, quando o socket
  aceita os bytes de imediato, elimina uma das duas trocas por pedido. Com c=256 deu
  67 830 → 89 632 req/s (+32 %) e p99 7,6 → 3,5 ms; com c=32, 71 622 → 97 021 req/s (+35 %).
  Entrou na [#509](https://github.com/angolardevops/ayize/pull/509); o §8.1 já a inclui.
- **O que fica:** a troca na leitura, que só desaparece com um reactor (opção C do LE-019). Por
  isso, com c=256, o débito continua variável e sensível à carga da máquina.

### 8.3 O reactor: `http.serve` com `opts.workers` (AEP-0040)

O mesmo `hello` no modo multi-núcleo (`{"workers": 4}`): N event loops em Rust e o handler em N
interpretadores isolados ([AEP-0040](../aep/AEP-0040.md), opção C do LE-019). Medido a 2026-12-22,
10 rondas × 5 s, com a mesma metodologia do §8.1, na mesma corrida que um novo `http-hello`. O
binário mediu a árvore da PR antes do commit (base `aa5f606b`, por isso `dirty: true`). A carga de
fundo da máquina foi **alta**: load average de 10 a 36 durante a corrida. Dados:
[`results/2026-12-22-m5pro-net-reactor.json`](benchmarks/results/2026-12-22-m5pro-net-reactor.json).

| | Ayize, `workers: 4` | Ayize, por omissão | Go `net/http` | Rust std |
|---|---:|---:|---:|---:|
| keep-alive, c=32: req/s (mediana [IC 95 %]) | 154 034 [151 635–155 717] | 22 314 [18 283–33 548] | 111 254 [109 975–113 040] | 143 626 [137 186–145 936] |
| keep-alive, c=32: p99 | 0,43 ms | 3,1 ms | 0,71 ms | 0,42 ms |
| keep-alive, c=256: req/s (mediana [IC 95 %]) | 121 893 [100 049–157 561] | 82 809 [49 001–89 322] | 142 444 [121 998–151 191] | 142 466 [125 894–149 178] |
| keep-alive, c=256: p99 | 17,8 ms | 4,4 ms | 5,0 ms | 7,9 ms |
| RSS do servidor (c=256) | 18,5 MiB | 28,0 MiB | 30,4 MiB | 8,2 MiB |

As colunas "por omissão" e Go/Rust de c=32 e c=256 vêm de corridas diferentes da mesma sessão (cada
workload corre as suas três implementações); a coluna "por omissão" ficou muito abaixo do §8.1 por
causa da carga da máquina, o que mostra a sensibilidade descrita no §8.2.

- **c=32:** o reactor é **melhor do que o Go (1,39×) e do que o Rust std (1,07×)** em débito, e o p99
  é menor do que o do Go, sem sobreposição dos IC. É uma corrida só, numa máquina carregada.
- **c=256:** **empate** com o Go e o Rust std (0,86×, IC sobrepostos). O p99 mediano é pior (17,8 ms
  contra 5,0 ms), com IC sobrepostos: as rondas variaram muito com a carga de fundo.
- **Ainda não há afirmações novas** no `claims.toml`: esperam por uma medição sem `dirty` e com a
  máquina em silêncio.

**Memória com 10 000 ligações keep-alive inactivas.** Cada ligação faz um pedido e fica aberta;
mede-se o pico de RSS do servidor (`ru_maxrss` via `wait4`). O cliente fecha com RST
(`SO_LINGER=0`) para não esgotar as portas efémeras com `TIME_WAIT`. A Ayize corre com
`idle_ms: 600000`, porque o Go não tem prazo de inactividade por omissão. 3 rondas; script:
[`net/idle_rss.py`](benchmarks/net/idle_rss.py), servidor [`net/idle_hello.az`](benchmarks/net/idle_hello.az).

| 10 000 ligações inactivas | ligações abertas | pico de RSS (3 rondas) |
|---|---:|---:|
| Ayize, `workers: 4` | 10 000 | 26,3 / 26,4 / 27,0 MiB |
| Go `net/http` | 10 000 | 199,8 / 199,9 / 200,4 MiB |
| Rust std (thread por ligação) | morre a 6 143 | — |
| Ayize, por omissão (tarefa por ligação) | ≈ 6 100 ao fim de 10 min | ≈ 137 MiB nesse ponto (parcial) |

- O reactor usa **≈ 7,5× menos memória do que o Go** com 10 000 ligações inactivas. É o critério de
  memória do LE-019 (< Go), cumprido nesta máquina.
- O Rust std e o modo por omissão da Ayize batem no limite de threads por processo do macOS
  (`kern.num_taskthreads` = 6144): uma thread por ligação não chega às 10 000. A medição do modo por
  omissão foi interrompida, por isso a linha dele é parcial.

## 6. Reprodução

```console
$ cd docs/language-engineering/benchmarks
$ ./build.sh /tmp/bin /caminho/ayize-jit
$ python3 run.py /tmp/bin ~/.ayize/bin/ayize /caminho/ayize-jit 7 > results/novo.json
```

## 9. Interpretador depois dos nomes internados (2026-12-23)

O passo 2 do [LE-016](adr/LE-016-engenharia-de-desempenho.md#estado). `ayize bench compare --suite cpu`, 10 rondas,
mediana do tempo do processo, no commit `af15c1c1`. A máquina não estava parada.

| Workload | Ayize interp | vs Rust | vs Go |
|---|---:|---:|---:|
| `fib` | 320 ms | 109× | 84× |
| `loop` | 796 ms | 31× | 30× |
| `floats` | 170 ms | 70× | 65× |
| `matmul` | 332 ms | 174× | 136× |
| `collections` | 154 ms | 5,8× | 4,9× |
| `strings` | 35 ms | 8,0× | 6,0× |

Contra o CPython 3.15, em tempo de CPU: `fib` 6,0× mais lento, `loop` 1,21×. Dados brutos:
[`compare`](benchmarks/results/2026-12-23-m5pro-slots-compare.json) e
[`antes/depois/CPython`](benchmarks/results/2026-12-23-m5pro-slots-ab.json).
