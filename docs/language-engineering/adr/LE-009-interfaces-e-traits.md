# LE-009 — Interfaces e traits: contratos estruturais como mecanismo único

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Pike (dono), Guido, Graydon
- **Relacionados:** [ADR-0011](../../adr/0011-reducao-da-superficie.md), [AEP-28](../../aep/AEP-0028.md), [LE-002](LE-002-sistema-de-tipos.md)

## Contexto

`contract` é uma interface **estrutural**, como no Go (`ast.rs:535`, `sema/contracts.rs`).
- Uma struct satisfaz um contrato sem `impl` explícito.
- Com `impl Shape for Sq`, um método em falta é apanhado estaticamente (E0560).
- Um parâmetro tipado por contrato é verificado em runtime (E0554).
- O dispatch é por nome no interpretador ([front-end](../evidence/audit-frontend.md)).

## Problema

O pedido pergunta se traits nominais (Rust) e interfaces implícitas (Go) podem coexistir. Ter
os dois seria duas formas óbvias de exprimir a mesma abstracção.

## Alternativas

| Opção | Descrição | Avaliação |
|---|---|---|
| A. Traits nominais com coerência (Rust) | `impl Trait for T` obrigatório, orphan rules | Mais garantias, mas conceitos novos e incompatível com a satisfação implícita já usada |
| B. Os dois mecanismos | Contratos + traits | Duas formas óbvias; contra Pike e Guido |
| **C. Só contratos estruturais, com `impl` opcional verificado** | Modelo do Go mais um `impl` declarativo | **Escolhida** |

## Evidências

Ver o Contexto; a sonda `c1.az` mostra a satisfação estrutural e `c2.az` o E0560.

## Trade-offs

Sem coerência nominal pode haver satisfação acidental (um tipo com `area()` satisfaz `Shape` sem
querer). Mitigação: `impl` explícito, opcional, que transforma a intenção em verificação.

## Decisão

1. **Contratos estruturais** são o único mecanismo de abstracção. REJECT de traits.
2. `impl C for T` é **opcional**; quando presente, é verificado estaticamente (já é).
3. A verificação de parâmetros tipados por contrato passa a estática quando o tipo do argumento é
   conhecido ([LE-002](LE-002-sistema-de-tipos.md)).
4. **No AOT, dispatch estático** quando o tipo concreto é conhecido; tabela de métodos quando não.
5. Os contratos servem de **bounds dos genéricos** quando estes existirem ([LE-002](LE-002-sistema-de-tipos.md)).

## Justificação

O Go mostrou que interfaces implícitas desacoplam sem cerimónia. O `impl` opcional dá ao Guido a
explicitação quando ela importa.

## Consequências

- Sem orphan rules, sem `dyn`, sem `where`.
- O `reflect(T)` mantém-se para introspecção.

## Riscos

- Colisões de nomes de métodos entre contratos. Mitigação: E0560 quando um `impl` explícito é
  ambíguo.

## Estratégia de validação

- Testes negativos: argumento de tipo conhecido que não satisfaz o contrato rejeitado no `check`.
- Benchmark AOT de chamada por contrato com tipo conhecido igual à chamada directa (±5 %).

## Condições para revisão

- Se os genéricos exigirem associações de tipos (*associated types*) que os contratos
  estruturais não exprimam.
