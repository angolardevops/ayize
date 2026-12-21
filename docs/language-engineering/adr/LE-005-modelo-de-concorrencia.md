# LE-005 — Modelo de concorrência: um só CSP, M:N, estruturado e com modo determinista

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Pike (dono), Graydon, McKinney
- **Relacionados:** [AEP-7](../../aep/AEP-0007.md) (paralelismo multi-núcleo), [AEP-17](../../aep/AEP-0017.md) (`queue`), [LE-004](LE-004-ownership-e-referencias.md), [LE-006](LE-006-runtime-e-scheduler.md), [modelo de concorrência](../AYIZE_CONCURRENCY_MODEL.md)

## Contexto

Hoje há **três superfícies concorrentes** ([evidência](../evidence/audit-concurrency.md)):

| Superfície | Execução real | Concorrência |
|---|---|---|
| `spawn` | uma OS-thread por tarefa, serializadas por um token global (`sched.rs:1-7, 503-540`) | `select`, canais, deadlock detectado |
| `spawn go` | uma OS-thread por chamada, em paralelo (`parallel.rs:529-574`) | `wait()`/`done()`, sem `select` |
| `parallel.map`, `queue` | `thread::scope` / registo global com `Condvar` | dados e filas |

## Problema

- `spawn` não dá paralelismo: 4 tarefas CPU demoram 4,1–4,5× uma.
- Escala de forma quadrática com tarefas vivas: 1000 tarefas, 85 s de sys; 10k tarefas, 10,9 s
  contra 12 ms em Go ([resultados](../AYIZE_BENCHMARK_RESULTS.md)).
- Duas formas para "correr isto concorrentemente" (contra Guido).
- `spawn` não devolve handle; o erro de uma filha perde-se se a main sair primeiro.
- `select` não tem timeout e não há timers; `Context` não atravessa `spawn` (E0571).
- A doc chama M:N a `spawn go`, mas é 1:1 (overclaim D1).

## Alternativas

| Opção | Descrição | Avaliação |
|---|---|---|
| A. async/await (estilo Rust) | Futures e executor | Funções coloridas; segundo modelo ao lado do CSP; REJECT |
| B. Memória partilhada + mutex/atomics | Primitivas de sincronização na superfície | Traz data races para o `.az`; contra Graydon; REJECT |
| C. Manter `spawn` serializado e `spawn go` paralelo | Estado actual, com o fix da manada | Mantém as duas formas e o défice de paralelismo |
| **D. Um só CSP sobre M:N, estruturado, com modo determinista** | Tarefas leves em pool de workers com work-stealing | **Escolhida** |

## Evidências

Ver o Contexto e o Problema; números de [audit-concurrency.md](../evidence/audit-concurrency.md)
§3 e da [suite](../AYIZE_BENCHMARK_RESULTS.md) (`chan`, `spawn`).

## Trade-offs

- O paralelismo real quebra a reprodutibilidade da ordem quando há vários produtores num canal.
  Resolve-se com um modo determinista explícito, não com a ausência de paralelismo.
- A migração custa um ciclo de deprecação de `spawn go`.

## Decisão

1. **Uma só primitiva, `spawn`,** executada em M:N: tarefas leves sobre um pool de
   `AYIZE_PROCS` workers (omissão: número de núcleos), com work-stealing
   ([LE-006](LE-006-runtime-e-scheduler.md)).
2. **`spawn go` funde-se em `spawn`:** fica deprecado um ciclo (aviso + `ayize fix`).
3. **`spawn` devolve um handle** (`t.wait()`, `t.cancel()`).
4. **Concorrência estruturada:** um bloco `scope { … }`
   - espera pelas filhas ao sair;
   - propaga o primeiro erro e cancela as restantes;
   - transporta um contexto de cancelamento e deadline herdado pelas filhas.
5. **Timers e timeouts:** `time.after(ms)` e `time.tick(ms)` devolvem canais; o `select` passa a
   ter timeouts sem sintaxe nova.
6. **Modo determinista:** `AYIZE_PROCS=1` ou `--deterministic` mantém o round-robin actual. É o
   modo por omissão em `ayize test` e na conformance (invariante 2).
7. **Partilha só por comunicação:** sem mutex nem atomics na superfície (REJECT). A cópia na
   fronteira mantém-se ([LE-004](LE-004-ownership-e-referencias.md)).
8. **REJECT de async/await.**

## Justificação

É o modelo do Go (uma primitiva, M:N, canais) com a garantia do Rust (sem partilha mutável),
mais o que nenhum dos dois tem por omissão: concorrência estruturada e um modo reprodutível.

## Consequências

- `parallel.map` e `queue` passam a correr sobre o mesmo pool.
- O AOT precisa de um runtime concorrente para suportar `spawn` (hoje cai em `poison`,
  `lower.rs:1443-1446`), o que é trabalho de [LE-006](LE-006-runtime-e-scheduler.md).
- A doc corrige D1 imediatamente, antes da implementação.

## Riscos

- Programas que dependem da ordem de execução actual mudam de comportamento com
  `AYIZE_PROCS > 1`. Mitigação: por omissão determinista nos testes; aviso na doc.
- A fairness actual (`pick_next` a partir de `me+1`, `sched.rs:793-799`) tem de ser corrigida no
  modo determinista sem perder a reprodutibilidade.

## Estratégia de validação

| Critério | Limiar |
|---|---|
| 10k tarefas vivas (`spawn.az`) | mediana ≤ 10× Go na mesma máquina (hoje 903×) |
| 100k tarefas vivas | termina com RSS < 1 GiB |
| 4 tarefas CPU | speedup ≥ 3× sobre 1 tarefa com 4 workers |
| Determinismo | `det.az` com o mesmo hash em 10 execuções com `AYIZE_PROCS=1` |
| Erros | `childerr.az` passa a exit ≠ 0 dentro de um `scope` |
| Conformance | 100 % verde em modo determinista |

## Condições para revisão

- Se o modo determinista se revelar insuficiente para a reprodutibilidade do treino distribuído
  (ADR-0009).
- Se o custo por tarefa ficar acima de 64 KiB de RSS: reavaliar tarefas stackful.
