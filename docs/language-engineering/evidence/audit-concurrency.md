# Auditoria — Concorrência e escalonamento de runtime

- **Código lido:** worktree `/Users/walterangolar/Workspace/ayize-language-engineering` @ `bf392ab` (o `sched.rs` é byte-a-byte igual ao de `ac0fbf7`).
- **Binário:** `~/.ayize/bin/ayize` 0.51.0, **sem** a feature `jit` (por isso não há `--native` nem `--jit`).
- **Máquina:** macOS (Darwin 25.5), 18 CPUs lógicos (`sysctl -n hw.ncpu`).
- **Sondas:** `docs/language-engineering/evidence/conc-probes/*.az`. A cópia de trabalho e os ficheiros de saída brutos (`semantics_out.txt`, `cpu_det_out.txt`, `bench_out.txt`) estão em `/private/tmp/claude-501/s/873069006302/scratchpad/conc/`. Esta pasta é temporária e pode ser apagada.
- **Comando base:** `cd conc-probes && ~/.ayize/bin/ayize run <f>.az`. Os tempos vêm de `/usr/bin/time -p` (CPU) ou `/usr/bin/time -l` (RSS).

## 1. Modelo de execução (resumo)

| Primitivo | Backend real | Evidência |
|---|---|---|
| `spawn f(x)` | **1 OS-thread por tarefa** (`thread::Builder`, stack virtual de 1 GiB, `EVAL_STACK`). Um token global (`Mutex<Sched>` + **um** `Condvar`) deixa correr **só uma tarefa de cada vez**. É 1:1 serializado, não green threads nem M:N, e não há work-stealing. | `sched.rs:1-7` (doc do módulo), `sched.rs:503-540` (`Scheduler::spawn`), `eval.rs:23` (`EVAL_STACK = 1 GiB`) |
| `spawn go f(x)` / `parallel.go` | **1 OS-thread por chamada** (1:1). Devolve uma `Task` com `wait()`/`done()`. Não há pool nem M:N. | `parallel.rs:529-553` (`go`), `parallel.rs:557-574` (`wait` dentro de `conc::blocking`) |
| `parallel.map(xs, f)` | `std::thread::scope` com até `available_parallelism()` workers, cada um com o seu próprio interpretador e um snapshot `SendValue` | `parallel.rs:149-178` |
| `queue` | Registo global `Mutex` + `Condvar`, thread-safe, com prioridade e FIFO | `queue.rs:1-57` |
| Runtime AOT (`ayize-rt`) | **Single-threaded**: refcount `i64` não-atómico, sem símbolos de spawn/chan | `ayize-rt/src/lib.rs:76-79` |
| `crates/ayize-runtime` | Crate didáctico do tutor ("executor paralelo simplificado"). Não é usado pela CLI. | `ayize-runtime/src/lib.rs:1-6` |

**Pontos de yield (preempção cooperativa):** `conc::maybe_yield()` corre a cada `YIELD_EVERY = 1024` back-edges de laço ou entradas de função (`conc.rs:249-276`, `eval.rs:1583, 2274, 2326, 2340, 2353`). Também há yield nas operações de canal, e nas chamadas bloqueantes (`conc::blocking`, `conc.rs:68-98`) e nativas pesadas (`heavy`, ≥ 2²¹ MACs, `conc.rs:130-136`), que largam o token (`Wait::External`). Não há preempção por tempo ou sinal.

## 2. Tabela de capacidades

| Item | Estado | Evidência | Notas |
|---|---|---|---|
| Paralelismo de `spawn` | **MISSING (por desenho)** | `cpu1`: 0,65 s. `cpu4`: 2,69-2,95 s (≈4,1-4,5×) | Intercalado, um núcleo de cada vez |
| Paralelismo de `spawn go` | IMPLEMENTED | `go1`: 0,69 s. `go4`: 0,87-1,31 s real, user 3,4-4,4 s | Ganho real ≈3,2× em 4 tarefas |
| "M:N" anunciado para `spawn go` | **BROKEN (overclaim na doc)** | `docs/CONCURRENCY.md` diz "paralelismo real M:N"; `parallel.rs:538` cria uma thread por chamada | É 1:1; não há scheduler M:N |
| Yield cooperativo em laços | IMPLEMENTED | conformance `43-sched-preempt-loop`; `det.az`: troca de tarefa nas posições 1022/1023/2047/2048 | De 1024 em 1024 ticks |
| Determinismo | IMPLEMENTED | `det.az` corrido 3×: `switches=12 hash=334870613` nas 3 execuções | Reprodutível |
| Justiça (fairness) | **PARTIAL** | `pick_next` procura a partir de `me+1` (`sched.rs:793-799`). Em `det.az`, a tarefa 2 só aparece na posição 4022 e as tarefas 1-3 ficam em fome | Quando a main bloqueia, ganha sempre o id seguinte. É determinista mas injusto |
| Canal com buffer / sem buffer | IMPLEMENTED | `Channel`, `cap 0 = rendezvous` (`sched.rs:167-210`) | `chan()` / `chan(n)` |
| Recv em canal fechado | IMPLEMENTED | `chsem.az`: depois de `close`, recebe `1` e depois `nil` | Não distingue `nil` enviado de canal fechado (só o `for v in c` usa `recv_opt`) |
| Send em canal fechado | IMPLEMENTED | `chsem.az` → `[E0572] send on a closed channel`, exit 1 | Erro como valor, sem pânico |
| Duplo `close` | IMPLEMENTED | `dclose.az` → `[E0565]` | |
| `select` + `default` | IMPLEMENTED | `chsem.az`: send em canal unbuffered sem receptor → `default` | Escolhe pela ordem da fonte, não ao acaso (`sched.rs:828+`) |
| `select` com timeout | **MISSING** | Não há `time.after`/`tick`/`timer` nos módulos (grep em `modules.rs`) | Só dá para fazer polling com `default` |
| `select` sobre `queue` | MISSING (documentado) | `CONCURRENCY.md` ("`select` exclusivo do `chan`") | |
| Detecção de deadlock | IMPLEMENTED | `dead.az` → `E0576` na filha e na main, exit 1, 0,00 s | Só cobre o caso "todas bloqueadas em canais" |
| Livelock / spin com main bloqueada | Não detectado (UNKNOWN→esperado) | `busy.az`: pendurou até `timeout 5` (exit 124) | Como no Go. Não há watchdog |
| Fim de `main` com tarefas vivas | IMPLEMENTED (semântica Go) | `leak.az` / `goleak.az`: "main exits", exit 0, as filhas nunca imprimem | As tarefas são abandonadas; não há join implícito |
| Erro numa filha `spawn` | **PARTIAL** | `childerr2.az` → mensagem + `E0583`, exit 1. `childerr.az` (a main nunca cede) → exit 0 e a filha **nunca correu** | A falha só é vista se a filha chegar a correr antes de a main sair |
| Erro numa `spawn go` | IMPLEMENTED | `goerr.az`: `t.wait()` → `E0531` com o traceback da filha | O erro propaga-se no `wait` |
| Concorrência estruturada (scopes, nursery, join de grupo) | **MISSING** | Não há API. `spawn` não devolve handle | Só `spawn go` tem `wait()` individual |
| Cancelamento / deadlines | **PARTIAL** | `context.background/with_timeout`, `cancel/is_done/err` (`modules.rs:1594-1616`). `ctx2.az`: `false`, `true`, `context deadline exceeded` | Só por polling. **Um `Context` não pode ir para um `spawn`**: `ctx.az` → `E0571 object cannot cross a channel`. Não está ligado ao `select` |
| Supervisão / restart | MISSING | Não há API | |
| Estado mutável partilhado | Não é possível (por desenho) | `shared.az`: a lista passada a `spawn` é copiada (filha `3`, pai `2`). `spawn go` com a captura `n` mutada → `E0558` | Os valores são `Rc<RefCell>` não-`Send`; só passam cópias `OwnedValue`/`SendValue` (`sched.rs:95-115`) |
| Mutex / atomics para o utilizador | MISSING | Não aparecem em nenhum módulo exposto | Consistente com "share by communicating" |
| Data races | Não observáveis no código `.az` | Pelo modelo de cópia acima | Não há `unsafe` aqui; não auditei os FFI |
| `async`/`await` | MISSING | Não são keywords no lexer nem no parser (grep) | |
| I/O bloqueante numa tarefa | IMPLEMENTED (largo o token) | `sleepblock.az`: a tarefa rápida responde em 0 ms; a do `sleep` em 1001 ms | `conc::blocking` envolve sleep/fs/net/exec. Se uma chamada nativa não for envolvida, bloqueia tudo (não auditei uma a uma) |
| Concorrência no AOT nativo | **MISSING** | `lower.rs:1443-1446`: `Stmt::Spawn/Send/Select` caem em `_ => ctx.poison()`. `ayize-rt` é single-threaded. `ayize build --native aot_spawn.az` → "requires the 'jit' feature" | Não deu para executar (o binário não tem `jit`). Pelo código, um programa com `spawn` fica fora do subset compilável |
| Escalabilidade com muitas tarefas vivas | **BROKEN** | `live100`: 0,04 s. `live1000`: **5,66 s real / 85 s sys**. `live3000`: >110 s (morto pelo timeout) | Manada (thundering herd): há um só `Condvar` com `notify_all` (`sched.rs:442, 573, 605, 634, …`), por isso cada troca de token acorda todas as threads. Custo ≈O(n²) |
| `.expect` em produção | Achado menor | `parallel.rs:160` `.expect("spawn parallel.map worker")` | Viola o invariante "sem pânico" |

## 3. Números medidos

Os comandos correram a partir de `conc-probes/`. A tabela mostra uma execução representativa; nas linhas com intervalo houve 3 execuções.

| Benchmark | Comando | Resultado |
|---|---|---|
| Base: laço de 1M iterações | `/usr/bin/time -l ayize run loop1m.az` | 0,15 s, RSS 18,8 MB |
| 1 tarefa CPU (`spawn`) | `/usr/bin/time -p ayize run cpu1.az` | 0,64-0,65 s |
| 4 tarefas CPU (`spawn`) | `… cpu4.az` | 2,69-2,95 s real, user 2,6-2,8 s, sys 0,18-0,24 s |
| 1 tarefa CPU (`spawn go`) | `… go1.az` | 0,69 s |
| 4 tarefas CPU (`spawn go`) | `… go4.az` | 0,87-1,31 s real, user 3,4-4,4 s |
| 100k `spawn` sequenciais (1 viva de cada vez) | `/usr/bin/time -l ayize run spawn100k.az` | 2,24 s (≈22 µs/spawn; sys 1,82 s), RSS 19,2 MB |
| 100 tarefas vivas em simultâneo | `… live100.az` | 0,04 s, RSS 22,0 MB |
| 1000 tarefas vivas | `… live1000.az` | **5,66 s**, sys 85,2 s, RSS 47,3 MB |
| 3000 tarefas vivas | `timeout 110 … live3000.az` | não terminou em 110 s |
| 1M ints, `chan(1024)`, 2 tarefas | `… thru.az` | 0,82 s (≈1,2 M msg/s, inclui ≈0,15 s de laço), RSS 19,0 MB |
| 100k ints, `chan()` sem buffer | `… thru_unbuf.az` | 0,51 s (≈5 µs/msg, troca de OS-thread) |
| 1M ints, `queue` + `spawn go` | `… thru_queue.az` | 0,72 s real, user 1,11 s, RSS 25,1 MB |

Não testei 100k tarefas vivas em simultâneo: com 1000 a curva já é proibitiva.

## 4. Achados principais

1. **`spawn` não dá paralelismo.** Cada tarefa é uma OS-thread completa, serializada por um token. Isto junta o custo das threads do SO (≈22 µs por spawn, 1 GiB de stack virtual cada) à ausência de paralelismo. O paralelismo real só existe em `spawn go`/`parallel.map`/`queue`, que são outra superfície e não têm `select`.
2. **Escalabilidade quadrática com tarefas vivas.** Com um só `Condvar` e `notify_all`, 1000 tarefas bloqueadas custam 85 s de CPU de sistema. É o achado mais grave para um uso estilo servidor (uma tarefa por ligação). Na altura da leitura, a branch `perf/sched-acordar-dirigido` do checkout principal tinha edits por commitar no `sched.rs`; não os li nem os avaliei.
3. **Overclaim na doc:** `CONCURRENCY.md` chama M:N ao `spawn go`, mas é 1:1.
4. **Justiça:** o round-robin "a partir de `me+1`" põe as tarefas de id alto em fome quando a main bloqueia com frequência. É determinista, mas não é justo.
5. **Faltam:** concorrência estruturada (não há handle de `spawn` nem scope), timeouts no `select`, um `Context` que possa passar para tarefas, supervisão, e `async`.
6. **AOT:** pelo código, não há concorrência no binário nativo (`poison` → fora do subset). Não o verifiquei a correr porque o binário não tem `jit`.
7. **Pontos fortes verificados:** detecção de deadlock (E0576), erros explícitos para send/close em canal fechado (E0572/E0565), determinismo reprodutível, yield em laços, I/O bloqueante que não pára as outras tarefas, e isolamento de memória por cópia (não há data races no código `.az`).
