# LE-024 — Processamento distribuído de dados: shuffle por hash sobre o `Transport`, sem scheduler distribuído

- **Estado:** Proposto
- **Data:** 2026-12-22
- **Revisores:** McKinney (dono), Raschka, Graydon
- **Relacionados:** [ADR-0009](../../adr/0009-escala-multi-no.md), [AEP-21](../../aep/AEP-0021.md), [AEP-23](../../aep/AEP-0023.md), [LE-023](LE-023-io-de-dados-em-escala.md), [plano de paridade](../AYIZE_SCALE_PARITY_PLAN.md), [AEP-0036](../../aep/AEP-0036.md)

## Contexto

O [AEP-23](../../aep/AEP-0023.md) já entregou `df.shard(rank, world)` e `Frame::all_gather` pela
rede (TCP estrela e ring, AEP-21). Isso cobre o padrão SPMD: cada rank lê a sua parte, calcula, e
junta-se o resultado. Não cobre a operação que define o processamento distribuído: **reparticionar
por chave** (*shuffle*) para um `group_by` ou um `join` cujas chaves estão espalhadas por todos os
ranks. O [ADR-0009](../../adr/0009-escala-multi-no.md) trata do treino distribuído (DDP, ZeRO), não
de dados.

## Problema

Sem shuffle, um `group_by` distribuído só é correcto se os dados já vierem particionados pela
chave, ou se tudo for para um nó (`all_gather`), o que não escala. É a primeira coisa que uma
equipa de dados pede a algo que substitua Spark ou um pipeline Go sobre Kafka.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Motor estilo Spark: DAG de estágios, scheduler central, retry de tarefas, especulação, spill para disco | REJECT: é um sistema inteiro; contra Pike e o âmbito (LE-001) |
| B. **Primitivas SPMD: `shuffle` por hash + `group_by`/`join` distribuídos sobre `Transport`** | **ADOPT** |
| C. Integrar com um motor externo (Ray, Dask, Spark) | DEFER: possível por pacote, depois de FFI |

## Decisão

1. **Modelo SPMD**, como hoje: o mesmo programa corre em `world` processos com `rank`. Sem
   coordenador que reparta trabalho; o lançamento é o mesmo do AEP-21.
2. **`df.shuffle(by: chave)`**: cada rank particiona as suas linhas por `hash(chave) % world`
   com um hash **fixo e documentado** (não o `HashMap` do Rust), envia cada partição ao seu
   rank por um *all-to-all* novo no `Transport` (`all_to_all_bytes`), e recebe as suas. A ordem das
   linhas recebidas é determinista: por rank de origem, depois pela ordem original.
3. **`group_by` e `join` distribuídos** são `shuffle` + a operação local que já existe. Não há
   planeador de consultas.
4. **`frame.gather(root)`** (falta do AEP-23) entra aqui: recolha só no coordenador.
5. **Falhas como valores:** um rank perdido dá E0537 a todos, com timeout explícito (ADR-0009 §5).
   **Sem retry automático** nem recomputação de partições.
6. **Memória:** o shuffle trabalha com os lotes do [LE-023](LE-023-io-de-dados-em-escala.md); sem
   spill para disco na fase 1. Se uma partição recebida não couber, `AYIZE_MEMLIMIT` dá erro
   controlado.
7. **Determinismo:** com o mesmo `world` e os mesmos dados, o resultado é bit-idêntico.

## Justificação

Com `shard`, `all_gather` e `shuffle`, as operações relacionais distribuídas (filtro, projecção,
agregação por chave, join por chave) ficam todas expressas, e é o que o MPI faz há décadas. O
motor estilo Spark resolve problemas de clusters partilhados e longos (retry, especulação) que
não são da linguagem.

## Consequências

- `Transport` ganha `all_to_all_bytes` (TCP primeiro; MPI tem `MPI_Alltoallv`).
- Um hash estável passa a fazer parte do contrato (mudar o hash é uma quebra, LE-015).

## Riscos

- Desequilíbrio de chaves (*skew*): documentar; sem mitigação automática na fase 1.
- O all-to-all por TCP com muitos ranks é O(world²) ligações: limitar o TCP a `world ≤ 64` e
  dizê-lo; acima disso, MPI.

## Estratégia de validação

- `group_by` + `sum` distribuído com `world` 1, 2, 4 dá o mesmo resultado que o local, bit a bit.
- `join` distribuído contra o local, com chaves repetidas e ausentes.
- Um rank morto a meio dá E0537 em todos os outros dentro do timeout.

## Condições para revisão

- Spill para disco se os casos reais excederem a memória de um nó.
- Reabrir A (ou C) se aparecer um pedido de retry por um utilizador real com evidência.
