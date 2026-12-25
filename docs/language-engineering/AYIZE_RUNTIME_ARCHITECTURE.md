# Arquitectura do runtime da Ayize

> **Estado:** proposta (Fase 0). **Data:** 2026-12-21. **Commit:** `bf392ab`.
> **Evidência:** [memória](evidence/audit-memory.md), [concorrência](evidence/audit-concurrency.md),
> [compilador](evidence/audit-compiler.md). **Decisão formal:** [LE-006](adr/LE-006-runtime-e-scheduler.md).

## 1. Componentes actuais

Há **dois runtimes** que têm de ter a mesma semântica (AEP-5):

| Componente | Interpretador (`ayize-interp` + `ayize-stdlib`) | AOT (`ayize-rt`, `ayize-rt-std`) |
|---|---|---|
| Arranque | ≈ 6,4 ms até ao `hello`; RSS 17,8 MiB | ≈ binário nativo; 1,5 MiB |
| Memória | `Rc<RefCell>`, sem colector de ciclos | refcount `AyHeader`, release iterativo |
| Scheduler | OS-thread por tarefa + token global; yield a cada 1024 ticks | ausente |
| Threads | `spawn go` 1:1; `parallel.map` com `thread::scope` | `parallel.map` via ponte |
| I/O | bloqueante; `conc::blocking` larga o token | via ponte `rt-std` (embute o interpretador: ≈ 5,1 MB) |
| Timers | `sleep` apenas | — |
| Sinais | não auditado (UNKNOWN) | — |
| Pilhas | `EVAL_STACK` 1 GiB virtual por tarefa (`eval.rs:23`); limite de recursão 10 000 (E0522) | pilha do SO, **sem guarda** (SIGSEGV, B3) |
| Pânicos | interpretador: convertidos em `[E0500]` por `thread::join`; AOT: o binário aborta com SIGABRT (B6) | flag de erro thread-local; não há unwind através de FFI |
| Rastreio de recursos | sockets num registo global, sem fecho automático (B5) | contador `LIVE` para testes |
| Telemetria / profiling | nada (só `bench train` mede energia e RSS) | nada |
| Abstracção de plataforma | `cfg(target_os)` dispersos; `/dev/urandom` fixo | `native_link.rs` por SO |
| GPU | `ayize-hal`: CPU, wgpu, CUDA (fora do âmbito deste documento; ver ADR-0006) | — |

## 2. O que o runtime **tem** de ter (e o que não)

| Componente | Necessário? | Decisão |
|---|---|---|
| Memory manager | sim | RC + colector de ciclos ([memória](AYIZE_MEMORY_MODEL.md)) |
| Task scheduler | sim | M:N com work-stealing ([concorrência](AYIZE_CONCURRENCY_MODEL.md)) |
| Thread manager | sim, interno ao scheduler | pool fixo (`AYIZE_PROCS`) + pool de blocking |
| I/O reactor | sim, para o servidor HTTP e o `net` escalarem | kqueue/epoll via uma dependência pequena (ex.: `mio`, a analisar com o `cargo-deny`); IOCP quando o Windows for Tier 2 |
| Timers | sim (o `select` com timeout depende deles) | roda de timers no scheduler |
| Signal handling | sim, mínimo | SIGINT/SIGTERM → cancelar o scope raiz → `defer`s correm → exit com código; SIGPIPE ignorado |
| Stack management | sim | ver §3 |
| Panic handling | sim | interpretador: `thread::join` no driver, nas tarefas e nos workers (já existe); AOT: hook de pânico no `ayize-rt` → `[E0500]`, exit 1 ([#499](https://github.com/angolardevops/ayize/pull/499)) |
| Resource tracking | sim | handles com `Drop`; `mem.stats()` |
| Telemetry / profiling | sim (G17/G18) | amostragem de pilha `.az` + traço de eventos do scheduler, desligados por defeito |
| Platform abstraction | sim | um módulo `ayize-stdlib::sys` único para RNG, fs, net e processo (hoje disperso) |
| GC de rastreio | não | ver memória §3 |
| JIT em runtime (tiering automático) | não por agora | `--jit` explícito; tiering automático só com dados |

## 3. Pilhas das tarefas

As chamadas entre funções Ayize já não gastam pilha do Rust, mas um callback da stdlib (`map`, `sort`, …) volta a
entrar no motor, por isso cada tarefa ainda precisa da sua pilha nativa.

| Opção | Memória por tarefa | Custo | Risco |
|---|---|---|---|
| OS-thread por tarefa (hoje) | 1 GiB virtual, residente mínimo | ≈ 22 µs por spawn; não escala | O(n²) com o `Condvar` actual |
| Pilhas fixas pequenas (ex. 256 KiB) + guarda de profundidade | 256 KiB virtual | baixo | recursão profunda legítima falha mais cedo: ajustar o limite E0522 ao tamanho da pilha |
| Pilhas crescíveis (segmentadas ou por cópia) | dinâmica | troca de contexto em assembly por plataforma; `unsafe` | complexidade e portabilidade |
| Stackless (CPS / máquina de estados) | mínima | reescrever o avaliador | enorme |

**Proposta:** pilhas fixas, configuráveis (`AYIZE_TASK_STACK`), com a guarda de profundidade já
existente (E0522) calibrada ao tamanho. A troca de contexto pode usar uma crate de corrotinas
*stackful* auditada (ex.: `corosensei`, a avaliar) em vez de assembly próprio. O mesmo mecanismo
de guarda resolve o B3 no AOT.

## 4. Perfis de execução

O pedido propõe seis perfis candidatos (Native, Managed, Systems, Embedded, Cloud, WASM).

| Perfil | Decisão | Razão |
|---|---|---|
| Native | já existe (AOT) | — |
| Managed | já existe (interpretador) | — |
| Systems | **REJECT** | fora do âmbito (ADR-0001); exigiria `unsafe`/FFI de baixo nível na superfície |
| Embedded | **REJECT** | a stdlib é o produto; não há `no_std` |
| Cloud | **REJECT como perfil** | não é um modelo de execução. São capacidades da stdlib e do runtime (reactor, sinais, cgroups, `MEMLIMIT`, tracing) que servem os dois tiers |
| WASM | **DEFER** | o interpretador para `wasm32-wasip1`, sem threads (`AYIZE_PROCS=1` forçado) |

**Princípio:** *uma semântica, dois tiers*. Um perfil que mudasse a semântica (outro modelo de
memória, sem verificações) fragmentaria as bibliotecas, contra o pedido (§11) e contra o
contrato de equivalência do AEP-5.

## 5. Requisitos de comportamento em produção

| Requisito | Hoje | Alvo | Medição |
|---|---|---|---|
| Arranque | 6,4 ms (interp), ≈ Rust (AOT) | manter < 10 ms | `hello` da suite |
| Shutdown | main sai e abandona tarefas | scope raiz cancelado, `defer`s corridos, exit em < 100 ms | teste novo |
| Memória limitada | não | `AYIZE_MEMLIMIT` → erro controlado | teste de stress |
| Cancelamento por sinal | não | SIGTERM → cancelamento ordenado | teste novo |
| Erros internos | abort no AOT (o interpretador já converte) | erro com código + relatório | fuzz com `catch_unwind` + teste de pânico em processo filho |
| Observabilidade | nada | `--profile`, `--trace`, `mem.stats()` | — |

## 6. Sequência

1. Fronteira de pânico + guarda de pilha no AOT. Baixo custo, fecha B3 e B6.
2. Acordar dirigido (correcção O(n²)).
3. Handles com `Drop` (B5) + colector de ciclos (P-MEM-1).
4. Timers + sinais.
5. M:N + pilhas fixas (protótipo P-SCHED-1, ver [concorrência](AYIZE_CONCURRENCY_MODEL.md) §6).
6. Reactor de I/O (depende de 5).
7. Profiling e trace.
8. Runtime de concorrência no AOT (depende de 5).
