# LE-003 — Modelo de memória: RC gerida com colector de ciclos (B′)

- **Estado:** Aceite (direcção, com a adenda), condicionado ao protótipo P-MEM-1 (2026-12-21, pelo mantenedor). Passa a Aceite pleno quando o P-MEM-1 cumprir os limiares de Evidências
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Hugunin, Pike
- **Relacionados:** [ADR-0004](../../adr/0004-autograd-v2.md) (tape em arena), [LE-004](LE-004-ownership-e-referencias.md), [LE-006](LE-006-runtime-e-scheduler.md), [modelo de memória](../AYIZE_MEMORY_MODEL.md)

## Contexto

- **Interpretador:** os valores são `Rc<RefCell<…>>` (`ayize-interp/src/value.rs:337`,
  `env.rs:8`). Não há GC, colector de ciclos nem `Weak` no `Value`.
- **AOT:** contagem de referências não atómica com cabeçalho `AyHeader` e release iterativo
  (`ayize-rt/src/lib.rs:8-83, 3060`). O próprio código admite que os ciclos fogem.

## Problema

Os ciclos fogem, incluindo o idiomático ([evidência](../evidence/audit-memory.md)):

- `let f = fn(x) => x + i` num laço perde ≈ 1,1 KB por iteração (452 MB a 400k iterações);
- listas, mapas e structs que se contêm a si próprios perdem 0,5–0,64 KB por iteração.

Não há limite de memória nem observabilidade das alocações. Os handles de SO não são libertados
de forma determinística (`net.rs:15-29`; ver [LE-006](LE-006-runtime-e-scheduler.md) e o
[modelo de memória](../AYIZE_MEMORY_MODEL.md)).

## Alternativas

| Opção | Segurança | Previsibilidade | Aprendizagem | Custo de implementação | Avaliação |
|---|---|---|---|---|---|
| A. Ownership-first (inferência de lifetimes) | Estática, máxima | Máxima | Baixa (conceitos novos) | Muito alto; incompatível com tipagem gradual e REPL | REJECT ([LE-004](LE-004-ownership-e-referencias.md)) |
| B. GC tracing (estilo Go) | Alta, ciclos resolvidos | Pausas; libertação não determinística | Alta | Alto: reescrever o `Value` do interp e o rt; *write barriers* no AOT | Rejeitada por agora |
| C. Híbrido com regiões + referências geridas | Alta | Média | Média (regras de região) | Alto; duas disciplinas para o utilizador | Rejeitada na superfície; regiões só internas |
| **B′. RC + colector de ciclos síncrono** | Alta, ciclos recolhidos | Libertação imediata para o caso acíclico; pausas só na recolha de ciclos | Alta (invisível) | Médio: o RC já existe nos dois tiers | **Escolhida, condicional** |

## Evidências

- O RC é determinístico e já está nos dois tiers: um laço AOT de 4M iterações fica estável em
  6,4 MB de RSS ([memória](../evidence/audit-memory.md)).
- As fugas medidas são todas por ciclos; os programas acíclicos ficam estáveis (18,9 MB a
  100k e a 400k iterações no interpretador).
- Closures inline e criadas por fábrica não fogem: o ciclo nasce de `let` no scope que a
  closure captura.

## Trade-offs

- O RC custa incrementos e decrementos em cada cópia de referência, mas já é o custo actual, não
  um custo novo.
- O colector de ciclos acrescenta pausas proporcionais aos candidatos, não ao heap inteiro.
- Não resolve a fragmentação; isso fica com o alocador do sistema.

## Decisão (proposta)

1. **Manter a contagem de referências** como mecanismo principal nos dois tiers.
2. **Colector de ciclos síncrono por *trial deletion*** (Bacon–Rajan; o modelo do CPython):
   - candidatos: contentores (lista, mapa, set, struct, closure/scope) cujo contador desce sem
     chegar a zero;
   - disparo: por limiar de alocações de contentores, e explicitamente em `gc.collect()`.
3. **RAII para recursos do SO:** o fecho de sockets e handles fica ligado ao `Drop` do valor
   (padrão já usado por `ChanRef`); `defer` continua a ser a forma explícita.
4. **Arenas só internas**, por exemplo o tape do autograd (ADR-0004). Nunca na superfície.
5. **Escape analysis no AOT: DEFER.** Hoje só structs escalares e tuplos vão para `alloca`
   (`llvm.rs:668-670, 761`).
6. **Limite de memória** (`AYIZE_MEMLIMIT`) e estatísticas (`mem.stats()`) como parte do
   runtime ([LE-006](LE-006-runtime-e-scheduler.md)).

## Justificação

B′ fecha o único defeito medido (ciclos) com o menor desvio da arquitectura actual. Mantém a
libertação determinística, que o modelo de erros explícitos e o determinismo (invariante 2)
valorizam. Não exige nada do programador.

## Consequências

- O `Value` do interpretador e o `AyHeader` do rt ganham a informação de "cor" e de buffer de
  candidatos do algoritmo.
- O refcount do rt continua não atómico enquanto o AOT for single-threaded; o M:N ([LE-005](LE-005-modelo-de-concorrencia.md))
  não muda isto, porque os valores atravessam tarefas por cópia ([LE-004](LE-004-ownership-e-referencias.md)).

## Riscos

- As pausas da recolha de ciclos em heaps grandes (tensores com muitos `Var`) podem ser
  visíveis. Mitigação: os tensores são folhas (não contêm referências) e não entram como
  candidatos.
- Interacção com `RefCell` emprestado durante a recolha. Mitigação: recolher só em pontos
  seguros (yield points do escalonador ou fronteiras de instrução).

## Estratégia de validação — protótipo P-MEM-1

A decisão só passa a **Aceite** depois de um protótipo no interpretador mostrar:

| Critério | Medição | Limiar |
|---|---|---|
| Fugas fechadas | RSS dos 6 programas de ciclo da auditoria a 400k iterações | ≤ 1,2 × a linha de base acíclica (18,9 MB) |
| Sem regressão no caminho acíclico | `fib`, `loop`, `collections` da [suite](../benchmarks/) | mediana ≤ +5 % |
| Pausa | p99 da duração de cada recolha num laço de closures de 400k iterações | ≤ 10 ms |
| Correcção | conformance + `gradcheck` (25) + teste de stress de ciclos aleatórios | 100 % verde |

## Condições para revisão

- P-MEM-1 falha os limiares de pausa ou de regressão: reavaliar a opção B (GC tracing) com um
  protótipo comparável.
- O AOT passa a partilhar memória entre threads: reavaliar o refcount atómico.

## Adenda (2026-12-21): RC preciso com inferência de propriedade

Pedido do mantenedor: *"a gestão de memória segura do Rust e optimização no uso de memória"*. A
decisão B′ mantém-se (RC + colector de ciclos + RAII). Acrescenta, **no AOT**, as técnicas que
aproximam o uso de memória do Rust sem ownership na superfície:

- **RC preciso (Perceus)**, com `drop` na última utilização (Reinking et al., PLDI 2021);
- **inferência de borrowing** nos parâmetros (Ullrich & de Moura, IFL 2019, Lean 4);
- **reuse analysis**;
- **mutação in-place por unicidade** e **move-on-send**, nos dois tiers.

O colector de ciclos passa a ser o *backstop*. Critérios adicionais: pico de RSS do AOT ≤ 1,2× o
do Rust no mesmo algoritmo, e número de `retain`/`release` executados medido antes e depois.
Detalhe e sequência: [plano de memória, I/O e rede §2](../AYIZE_MEMORY_IO_NETWORK_PLAN.md).
