# ADR — Architecture Decision Records

Os **ADRs** registam decisões de **rumo** da Ayize: *que caminho seguimos e porquê*, com as
consequências aceites. Complementam os [AEPs](../aep/README.md), que são a **especificação
normativa** de uma mudança.

| | ADR | AEP |
|---|---|---|
| Responde a | "qual caminho, e porquê?" | "o que exactamente muda, ao byte?" |
| Granularidade | decisão arquitectural, transversal | uma mudança de linguagem/stdlib/processo |
| Exige implementação de referência | não | sim, para `Final` (*spec-first*, AEP-1) |
| Quando | antes do AEP, para fixar a direcção | depois do ADR aceite, para cada fatia |

Regra: um ADR que mude a **superfície** da linguagem ou da stdlib só é implementado através de
um ou mais AEPs *Standards Track*. ADRs internos (núcleo tensorial, HAL, autograd) podem avançar
por PRs normais, desde que a conformance e o `gradcheck` passem.

**Estados:** `Proposto` → `Aceite` → (`Substituído por ADR-NNNN` | `Rejeitado`).
Decisão pelo Ayize Steering Committee ([GOVERNANCE.md](../../GOVERNANCE.md)).

Contexto que motiva este conjunto: [avaliação de prontidão de 2026-12](../PRONTIDAO-2026-12.md).

## Índice

**Estado** é a decisão, que é do comité. **No código** é o que existe na `develop` a 2026-12-31. O que fazer a seguir
está no [PLANO](../PLANO.md).

### Fechado

| ADR | Título | Estado | No código | AEPs |
|----:|---|---|---|---|
| [0012](0012-paradigma-funcional.md) | Paradigma funcional na Ayize | Aceite | os sete blocos entregues; falta medir o desempenho (fase 3) e a parte da especificação | 54 a 60 (+ 43, 48) |

### Em curso

| ADR | Título | Estado | No código | Portão | AEPs |
|----:|---|---|---|---|---|
| [0010](0010-energia-medida.md) | Energia e desempenho como métricas medidas | Proposto | `ayize bench train` e a [linha de base](../BENCHMARKS.md) num Mac; faltam máquinas Linux e CUDA | G0 | — |
| [0011](0011-reducao-da-superficie.md) | Redução da superfície da linguagem | Proposto · fusão do `finetune` aceite (2026-12-25) | o `finetune` fundiu-se no `train`, e `infer` ambíguo é erro; `graph`, `dataset` e `checkpoint` ainda se lêem, com aviso | — | 27, 28, 53, 69 |

### Por decidir

Nenhum destes começou. Precisam da decisão do comité antes de haver código.

| ADR | Título | Estado | Portão | AEPs |
|----:|---|---|---|---|
| [0001](0001-ambito-e-declaracao.md) | Âmbito e declaração da Ayize | Proposto | — | — |
| [0002](0002-modelo-de-execucao.md) | Modelo de execução: interpretar, compilar, e o papel de Go | Proposto | — | 5, 19, 22, 25 |
| [0003](0003-nucleo-tensorial.md) | Núcleo tensorial: dtype, strides, armazenamento no device | Proposto | G1 | novo + 24 |
| [0004](0004-autograd-v2.md) | Autograd v2: tape em arena, `Send`, recomputação | Proposto | G1 | — |
| [0005](0005-precisao-mista-e-quantizacao.md) | Precisão mista e quantização no treino | Proposto | G1, G3 | novo + 8, 24 |
| [0006](0006-hal-v2.md) | HAL v2: buffers, streams, alocador e backends nativos | Proposto | G2 | 20, 24 |
| [0007](0007-npu.md) | NPU: alvo de inferência por export, não de treino | Proposto | G4 | 10 |
| [0008](0008-execucao-heterogenea.md) | Execução heterogénea: colocação estática + offload | Proposto | G5 | — |
| [0009](0009-escala-multi-no.md) | Escala multi-nó: NCCL, FSDP/ZeRO-3, sequência de paralelismos | Proposto | G6 | 21, 23 |
| [0013](0013-linguagem-de-sistemas.md) | A Ayize também como linguagem de sistemas (altera o 0001, o 0002, o LE-001 e o LE-004) | Proposto | S0 a S4 | 77 a 82 |

As decisões sobre a linguagem (tipos, memória, concorrência, ferramentas) estão nos
[ADR LE-001 a LE-024](../language-engineering/adr/README.md).

## Ordem de execução

```
G0 (0010: medir) ─┬─> G1 (0003 tensor → 0004 autograd → 0005 precisão) ─> G2 (0006 HAL) ─┬─> G3 (QLoRA)
                  │                                                                        ├─> G5 (0008 offload)
0011 (superfície) │  — independente, pode correr em paralelo                               ├─> G4 (0007 NPU)
                  └────────────────────────────────────────────────────────────────────────└─> G6 (0009 multi-nó)
```

Medir primeiro (G0): sem a linha de base, nenhum ADR seguinte prova que melhorou alguma coisa.

## Formato

Copiar a estrutura de qualquer ADR: **Contexto** (factos, com ficheiros), **Decisão**,
**Alternativas rejeitadas**, **Consequências** (o que ganhamos e o que pagamos),
**Critério de aceitação** (medível) e **Revisores**.
