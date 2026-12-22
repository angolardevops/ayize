# LE-006 — Runtime e scheduler: uma semântica, dois tiers, um runtime M:N

- **Estado:** Aceite (direcção), condicionado à Estratégia de validação (2026-12-21, pelo mantenedor). Passa a Aceite pleno quando os critérios de validação passarem
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Pike, Hugunin
- **Relacionados:** [ADR-0002](../../adr/0002-modelo-de-execucao.md), [LE-003](LE-003-modelo-de-memoria.md), [LE-005](LE-005-modelo-de-concorrencia.md), [arquitectura do runtime](../AYIZE_RUNTIME_ARCHITECTURE.md)

## Contexto

O runtime do interpretador tem um escalonador com token global e `Condvar` único
(`sched.rs:442`, `notify_all`), yield cooperativo a cada 1024 ticks (`conc.rs:249-276`) e
`conc::blocking` para largar o token em I/O. O runtime AOT (`ayize-rt`) é single-threaded e não
tem guarda de recursão.

## Problema

([concorrência](../evidence/audit-concurrency.md), [memória](../evidence/audit-memory.md))

- Manada: cada troca de token acorda todas as threads (1000 tarefas: 85 s de sys).
- Pilha virtual de 1 GiB por tarefa (`eval.rs:23`).
- Sem reactor de I/O nem timers.
- Um pânico Rust aborta o **binário AOT** (SIGABRT). *Correcção de 2026-12-22:* no interpretador já
  é convertido em `[E0500]` por `thread::join` (driver, tarefas, `parallel.map`); a versão inicial
  deste ADR dizia que abortava em todo o lado.
- No AOT, a recursão infinita dá SIGSEGV (exit 139) ou pendura.
- Sem limite de memória.
- O pedido de referência sugere seis perfis de runtime (Native, Managed, Systems, Embedded,
  Cloud, WASM).

## Alternativas

| Opção | Descrição | Avaliação |
|---|---|---|
| A. Perfis de runtime múltiplos | Um runtime por perfil | Fragmentação semântica e de bibliotecas; REJECT |
| B. Tokio como runtime | Executor async externo | Exige código async; o interpretador recursivo não é async; dependência pesada |
| **C. Runtime próprio M:N stackful, um só, nos dois tiers** | Pool de workers, filas por worker com stealing, reactor e timers | **Escolhida** |

## Evidências

- Ver o Problema.
- A branch `perf/sched-acordar-dirigido` (trabalho em curso noutra sessão) parece atacar a
  manada; **não foi avaliada** nesta auditoria.

## Trade-offs

- **Stackful vs stackless.** O interpretador *tree-walking* usa a pilha Rust para recursão, por
  isso as tarefas têm de ser stackful (cada tarefa com a sua pilha).
  - Pilhas pequenas fixas mais a guarda E0522 custam pouco, mas limitam a profundidade.
  - Pilhas crescentes são mais flexíveis, mas complexas.
  - Escolha: pilha fixa configurável (omissão a medir no protótipo) com a guarda E0522.
- **Reactor.** kqueue/epoll directos ou `mio`. `mio` é uma dependência pequena e madura; entra
  com análise de impacto, porque o binário continua self-contained (invariante 7).

## Decisão

1. **Curto prazo (P0):** acordar dirigido, com um `Condvar` ou *parker* por tarefa em vez de
   `notify_all`. Avaliar a branch existente antes de recomeçar.
2. **Médio prazo (P1):** runtime M:N stackful, com:
   - pool de `AYIZE_PROCS` workers e filas locais com work-stealing;
   - reactor de I/O (kqueue/epoll via `mio`, a analisar);
   - roda de timers;
   - modo determinista ([LE-005](LE-005-modelo-de-concorrencia.md)).
3. **Fronteira de pânico:** `catch_unwind` no driver e em cada tarefa converte um pânico em erro
   com código (E05xx), traceback e exit ≠ 0.
4. **Guarda de recursão no AOT:** contador de profundidade gerado nas chamadas não-folha → E0522,
   como no interpretador.
   *Nota de implementação ([#499](https://github.com/angolardevops/ayize/pull/499)):* em vez do contador,
   o prólogo compara o endereço da frame com um limite tirado do `RLIMIT_STACK`, como no Go. Uma
   `load` e uma comparação por chamada, sem custo mensurável no `fib(38)`, e protege a pilha real.
   O pânico do AOT (ponto 3) é tratado por um hook no `ayize-rt` que dá `[E0500]` e exit 1.
5. **Limite de memória:** `AYIZE_MEMLIMIT` com erro controlado em vez de OOM; `mem.stats()`.
6. **REJECT dos perfis múltiplos:** uma semântica, dois tiers (interpretador normativo e AOT).
   WASM é um alvo de compilação do interpretador ([LE-014](LE-014-portabilidade.md)), não um
   perfil.

## Justificação

O runtime tem de servir o interpretador recursivo e o AOT com a mesma semântica. Um só runtime
próprio evita duas implementações do CSP.

## Consequências

- O `ayize-rt` ganha símbolos de escalonamento; o refcount continua não atómico porque nada
  mutável é partilhado ([LE-004](LE-004-ownership-e-referencias.md)).
- O crate didáctico `ayize-runtime` fica como material do tutor, sem uso pela CLI.

## Riscos

- O work-stealing com tarefas stackful é difícil de depurar. Mitigação: o modo determinista é um
  worker só e serve de oráculo para testes diferenciais.
- Pilhas pequenas quebram programas recursivos profundos. Mitigação: limite configurável e E0522
  com mensagem clara.

## Estratégia de validação

- **Fase curta:** `live1000.az` < 0,5 s e `live3000.az` a terminar (hoje > 110 s).
- **M:N:** os critérios de [LE-005](LE-005-modelo-de-concorrencia.md).
- **Pânico:** um teste com pânico injectado na stdlib dá exit ≠ 0, código E05xx e traceback.
- **AOT:** `no4.az` e `no5.az` dão E0522, exit 1.
- **`AYIZE_MEMLIMIT=64M`** num programa que aloca 1 GiB: erro controlado, sem SIGKILL.

## Condições para revisão

- Se o protótipo M:N custar mais de 64 KiB de RSS por tarefa ou não atingir os limiares de LE-005.
