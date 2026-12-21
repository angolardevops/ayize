# LE-019 — Runtime de rede: ligações geridas pelo runtime, um event loop por núcleo

- **Estado:** Proposto
- **Data:** 2026-12-21
- **Revisores:** Pike (dono), Graydon, McKinney
- **Relacionados:** [LE-005](LE-005-modelo-de-concorrencia.md), [LE-006](LE-006-runtime-e-scheduler.md), [LE-021](LE-021-tipo-bytes.md), [LE-020](LE-020-provas-publicas-de-desempenho.md), [plano](../AYIZE_MEMORY_IO_NETWORK_PLAN.md)

## Contexto

`http.serve` (`ayize-interp/src/modules.rs:3065-3100`) aceita uma ligação de cada vez, sem
keep-alive, num único thread. O corpo do pedido é uma `String` lossy. As tarefas `spawn` custam
uma OS-thread cada, com 1 GiB de pilha virtual, e o escalonador é O(n²) com tarefas vivas
([concorrência](../evidence/audit-concurrency.md)).

## Problema

Servir modelos é parte da identidade (ADR-0001: *"escrever, treinar, afinar e **servir**"*).
Com keep-alive e 32–256 ligações, o servidor actual não serve. Uma tarefa `.az` por ligação, à
maneira do Go, não escala com o runtime actual nem com o proposto (alvo de ≤ 64 KiB por tarefa,
[LE-005](LE-005-modelo-de-concorrencia.md); o Go fica em poucos KiB).

## Alternativas

| Opção | Memória por ligação | Débito | Dependências | Avaliação |
|---|---|---|---|---|
| A. Tarefa `.az` por ligação sobre o M:N | ≥ pilha da tarefa | limitado pelo interpretador em cada read/write | M:N (Fase 3) | Rejeitada como caminho principal; fica para TCP genérico (N7) |
| B. Thread por ligação (como o servidor Rust std da linha de base) | pilha de OS-thread | bom até centenas de ligações | nenhuma | Rejeitada: não escala para 10k+ |
| **C. Ligações como máquinas de estado em Rust, um event loop por núcleo (`SO_REUSEPORT`), handler `.az` por pedido num interpretador por worker** | buffer + estado (KiB) | limitado pelo handler | um reactor (kqueue/epoll; `mio` ou equivalente, sujeito ao `cargo-deny`) | **Escolhida** |
| D. Embeber hyper + tokio | baixa | muito alto | tokio, hyper (grandes) | Alternativa a medir no protótipo: se o parser e o event loop próprios ficarem < 90 % do hyper, adoptar hyper |

## Evidências

- Com uma ligação nova por pedido, a Ayize empata com Go e Rust std: c=32, mediana 25,4k vs
  25,1k vs 26,5k req/s, intervalos sobrepostos, 3 rondas
  ([plano §1.3](../AYIZE_MEMORY_IO_NETWORK_PLAN.md)).
- Com keep-alive em c=256: Go 159,5k e Rust std 156,6k req/s; a Ayize (sem keep-alive) fica
  em 27,0k, com p99 de 69 ms contra 5,3 ms no Go.
- O `parallel.map` já cria um interpretador por worker com snapshot `SendValue`
  (`parallel.rs:149-178`): o mecanismo de isolamento por worker existe.

## Trade-offs

- **Ganha:** memória por ligação independente das tarefas; multi-core sem tocar no modelo de
  concorrência da linguagem; isolamento preservado (não há estado mutável partilhado entre
  workers).
- **Perde:** o handler não pode guardar estado mutável global partilhado entre pedidos de
  workers diferentes; esse estado passa por canais, `queue` ou stdlib (cache, sql). É preciso
  documentá-lo. A memória base cresce com o número de workers (interpretador por worker).

## Decisão

Adoptar C. Manter a assinatura `http.serve(addr, handler)`, com argumentos nomeados `workers:`
(por omissão o número de núcleos), `max_conns:` e `keep_alive:`. Manter os limites anti-abuso
actuais. Com `workers: 1`, o comportamento é determinista para testes.

## Justificação

É a única opção que ataca o défice medido (keep-alive e multi-core) sem depender da Fase 3
(M:N) e sem introduzir memória partilhada na superfície. O handler AOT (Fase 2b) remove o custo
do interpretador do caminho quente.

## Consequências

- O `http.serve` deixa de ser single-thread: um handler com efeitos laterais em variáveis
  globais vê-os por worker. Isto é uma mudança de semântica e precisa de AEP, aviso e entrada
  na documentação.
- Nova dependência de reactor (análise de impacto obrigatória).

## Riscos

- Memória base × workers: mitigar com partilha do AST imutável (`Arc`) e medir.
- Parser HTTP próprio exposto à internet: `cargo-fuzz` obrigatório antes de ligar por omissão.

## Estratégia de validação

| Critério | Limiar |
|---|---|
| keep-alive, c=256, "hello" | mediana de req/s ≥ Go `net/http`, IC 95 % ([LE-020](LE-020-provas-publicas-de-desempenho.md)) |
| p99 com c=256 | ≤ Go |
| RSS do servidor com 10k ligações inactivas | < Go |
| Fuzz do parser | 24 h sem crash |
| Conformance + testes de `http` existentes | verdes |

## Condições para revisão

- O protótipo fica < 90 % do hyper → adoptar a opção D.
- O M:N (LE-005) atinge ≤ 4 KiB por tarefa → reconsiderar A, mais simples para o utilizador.
