# LE-015 — Compatibilidade retroactiva: editions efectivas e política escrita

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Guido (dono), Pike, Raschka
- **Relacionados:** [AEP-1](../../aep/AEP-0001.md), [AEP-28](../../aep/AEP-0028.md) §"Compatibilidade retroactiva", [ADR-0011](../../adr/0011-reducao-da-superficie.md), [LE-018](LE-018-especificacao-da-linguagem.md)

## Contexto

Não há promessa de estabilidade. `edition = "2026"` é escrito em cada manifesto e nunca é lido
(`manifest.rs:132`). As deprecações fazem-se por avisos (W0017, W0021, W0022) e com `ayize fix`
([toolchain](../evidence/audit-toolchain.md)).

## Problema

Os utilizadores não sabem o que pode partir entre versões. O ADR-0011 planeia remoções em v0.5
sem um enquadramento de política.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Promessa Go 1 já | Prematura: a linguagem ainda está a reduzir superfície |
| B. Nenhuma política | O estado actual; os utilizadores não podem planear |
| **C. Política v0.x explícita + editions efectivas + promessa ao estilo Go 1 a partir de 1.0** | **Escolhida** |

## Evidências

Ver o Contexto.

## Trade-offs

As editions acrescentam um eixo de teste (cada edição na conformance), em troca de permitir
evoluir sem partir código antigo.

## Decisão

1. **Política v0.x:** uma quebra exige um AEP e um ciclo de deprecação (aviso com código). Quando
   for mecânica, `ayize fix` faz a migração.
2. **`edition` passa a ser lida.** Gates de edição para mudanças sintácticas (por exemplo, W0017
   como erro na edição 2027).
3. **A conformance suite é o contrato:** um `.az` que passa na edição N continua a passar na
   edição N em todas as versões futuras.
4. **A partir de 1.0:** promessa ao estilo Go 1 por edição.

## Justificação

Dá previsibilidade agora sem congelar a linguagem antes da redução de superfície.

## Consequências

- A conformance passa a ter directórios por edição.

## Riscos

- A proliferação de edições. Mitigação: no máximo uma por ano.

## Estratégia de validação

- Um teste em que o mesmo ficheiro corre com `edition = "2026"` (aviso) e `"2027"` (erro).
- Um CHANGELOG com a secção "Quebras" ligada a AEPs.

## Condições para revisão

- No lançamento da 1.0.
