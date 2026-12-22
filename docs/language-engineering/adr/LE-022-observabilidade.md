# LE-022 — Observabilidade: perfil, traço e métricas operacionais exportados, sem ferramenta própria

- **Estado:** Proposto
- **Data:** 2026-12-22
- **Revisores:** Pike (dono), Graydon, McKinney
- **Relacionados:** [LE-006](LE-006-runtime-e-scheduler.md), [LE-010](LE-010-biblioteca-padrao.md), [LE-016](LE-016-engenharia-de-desempenho.md), [LE-020](LE-020-provas-publicas-de-desempenho.md), [plano de paridade](../AYIZE_SCALE_PARITY_PLAN.md), [AEP-0033](../../aep/AEP-0033.md)

## Contexto

Não há forma de saber onde um programa `.az` gasta o tempo, porque uma tarefa está parada, ou
quanta memória o runtime tem. O módulo `metrics` é de ML (`accuracy`, `f1`, `perplexity`); o
`log` escreve linhas. A GAP analysis marca G17 (pprof) e G18 (runtime trace) como MISSING, e o
[LE-010](LE-010-biblioteca-padrao.md) já decidiu acrescentar um módulo `trace` com spans, sem o
especificar.

## Problema

Um serviço em produção falha primeiro na latência, não na correcção. Sem perfil nem traço, a
única ferramenta é o `perf`/Instruments sobre o binário Rust, que mostra o avaliador
(`eval_expr`, `call`) e não as funções `.az`. O Go resolve-o com `pprof` e `runtime/trace`
embutidos; o Rust com o ecossistema `tracing` + `perf`. Uma equipa de SRE não aceita uma
linguagem onde isto não exista.

## Alternativas

| Opção | Custo | Avaliação |
|---|---|---|
| A. Ferramenta própria (UI, servidor de perfis) | alto, e duplica ferramentas maduras | REJECT |
| B. Exportar para formatos existentes: *folded stacks* / pprof (perfil), Chrome Trace / Perfetto (traço), texto Prometheus (métricas) | baixo: só produzir ficheiros | **ADOPT** |
| C. OpenTelemetry SDK completo na stdlib | dependências grandes, protocolo em evolução | DEFER: um pacote pode traduzir os spans do B para OTLP |
| D. Só documentar o `perf` sobre o binário | zero | insuficiente: não vê frames `.az` |

## Decisão

1. **Perfil por amostragem** (`ayize run --profile[=ficheiro]`): um temporizador amostra a pilha
   `.az` da tarefa que tem o token (o `FRAMES` que já existe para os tracebacks, hoje no
   `TaskCtx` do AEP-0029). Sai em *folded stacks* (`f;g;h N`), que `flamegraph.pl`, `inferno` e
   `speedscope` lêem; pprof é a segunda fase. Sem instrumentar cada chamada.
2. **Traço de eventos** (`ayize run --trace[=ficheiro]`): o escalonador regista criação, troca,
   bloqueio (com o motivo: canal, `select`, `Wait::External`), fim e erro de cada tarefa, e os
   spans do utilizador. Formato Chrome Trace JSON, que o Perfetto e o `chrome://tracing` abrem.
   O buffer é por tarefa e limitado; quando enche, conta os eventos perdidos em vez de bloquear.
3. **Spans do utilizador:** `trace.span(nome) { … }` não é sintaxe nova — é `trace.span(nome,
   fn() { … })` e `defer`. Sem `--trace`, custa uma verificação de booleano.
4. **Métricas operacionais** num módulo `runtime` (não no `metrics` de ML): `runtime.stats()`
   devolve um mapa (tarefas vivas, trocas, memória do [AEP-0032](../../aep/AEP-0032.md), tempo
   de CPU). Exportar para Prometheus é uma função de texto (`runtime.prometheus()`), que o
   `http.serve` do utilizador serve numa rota; a stdlib não abre portas sozinha.
5. **Determinismo:** o perfil e o traço **observam**, nunca mudam a ordem do escalonador. O traço
   em modo determinista é reprodutível excepto nos tempos.
6. **Só o interpretador na fase 1.** O AOT ganha DWARF ([LE-007](LE-007-backend-do-compilador.md))
   e usa o `perf` nativo, que já vê as funções `.az` compiladas.

## Justificação

O B dá a capacidade inteira do pprof e do trace do Go a custo de dois escritores de ficheiro,
porque as ferramentas de visualização já existem. Usa estruturas que o runtime já mantém
(`FRAMES`, os estados `Wait` do `Sched`). Passa o teste de Pike: não se exprime com o que existe
(não há como ler a pilha de outra tarefa a partir do `.az`).

## Consequências

- Um temporizador de amostragem por processo; o sinal ou thread de amostragem tem de ler o
  `TaskCtx` da tarefa corrente sem corrida com a troca (o token já dá a exclusão).
- `runtime.stats()` passa a ser API estável; nomes das chaves no catálogo.
- O `metrics` de ML fica como está.

## Riscos

- Custo da amostragem no avaliador (alvo: < 2 % a 100 Hz, medido com `bench compare`).
- Ficheiros de traço grandes em programas longos: limite por omissão e aviso.

## Estratégia de validação

- Teste: `--profile` sobre um programa com uma função quente atribui-lhe > 80 % das amostras.
- Teste: `--trace` sobre um pipeline produtor/consumidor tem os eventos de bloqueio em canal,
  com o par certo de tarefas, e abre no Perfetto (validação de esquema JSON).
- `bench compare` com e sem `--profile`.

## Condições para revisão

- Se o custo da amostragem passar 5 %, trocar por instrumentação à entrada de funções só com
  `--profile`.
- Reabrir C (OTLP) quando houver um pedido concreto de integração.
