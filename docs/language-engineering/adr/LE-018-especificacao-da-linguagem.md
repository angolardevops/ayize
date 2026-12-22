# LE-018 — Especificação da linguagem: reescrever a partir do parser, testada

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Guido (dono), Pike, Graydon
- **Relacionados:** [AEP-1](../../aep/AEP-0001.md) (spec-first), [AEP-2](../../aep/AEP-0002.md) (conformance), [LE-015](LE-015-compatibilidade-retroactiva.md), [especificação](../AYIZE_LANGUAGE_SPECIFICATION.md)

## Contexto

O `docs/SPEC.md` diz "Versão da spec: 1.0 (corresponde à linguagem da série 0.1.x)" e afirma que
"a spec é a norma" ([front-end](../evidence/audit-frontend.md)).

## Problema

A spec está desactualizada e contradiz o parser:

- lista keywords removidas (`extern`, `pipeline`, `with`, `is`, `dict`);
- faltam-lhe as da v0.3 (`struct`, `impl`, `model`, …);
- descreve tuple patterns e o operador `is`, que o parser rejeita;
- não há ficheiro de gramática testado;
- a norma real é, de facto, o interpretador mais a conformance.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Especificação formal (semântica operacional, Coq/K) | Desproporcionada antes da redução de superfície (ADR-0011) |
| B. Manter o SPEC.md à mão | Já falhou: desactualizou-se |
| **C. Spec reescrita a partir do parser, com gramática EBNF testada e a conformance como norma** | **Escolhida** |

## Evidências

Ver o Problema.

## Trade-offs

Uma gramática testada é menos expressiva do que uma semântica formal, mas não se desactualiza em
silêncio.

## Decisão

1. **Reescrever o `SPEC.md` para v0.3** a partir de `ayize-parser`; a base é a
   [especificação](../AYIZE_LANGUAGE_SPECIFICATION.md) desta auditoria.
2. **Gramática como artefacto testado:** `docs/grammar.ebnf` mais um teste que:
   - extrai os exemplos aceites e rejeitados de cada produção;
   - verifica que o parser aceita e rejeita os mesmos.
3. **A conformance é normativa** para a semântica. A spec descreve; a conformance decide.
4. **Spec-first** para mudanças (AEP-1): nenhuma mudança de sintaxe sem a produção EBNF e o
   exemplo correspondente.
5. **Versão da spec = versão da linguagem** (v0.3).

## Justificação

Liga a spec ao código por testes, a única forma demonstrada de a manter honesta.

## Consequências

- As incoerências passam a ser bugs: os tuple patterns ou são implementados ou saem da spec.

## Riscos

- Fixar na spec comportamentos acidentais (por exemplo, as instruções de topo descartadas).
  Mitigação: os defeitos da [auditoria](../AYIZE_CURRENT_STATE_AUDIT.md) §4 ficam listados como
  "não normativos" até serem corrigidos.

## Estratégia de validação

- Um teste de CI da gramática; um PR que muda o parser sem mudar a gramática falha.
- Zero keywords listadas na spec que não existam em `token.rs:72-133`, e vice-versa.

## Condições para revisão

- Na 1.0, reavaliar a semântica formal de um núcleo (expressões e CSP).
