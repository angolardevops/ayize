# LE-002 — Sistema de tipos: gradual, mas real

- **Estado:** Substituído pelo [AEP-0043](../../aep/AEP-0043.md) (2026-12-24, pelo mantenedor): tipagem estática com inferência. Aceite a 2026-12-21
- **Data:** 2026-12-21
- **Revisores:** Guido (dono), Graydon, Pike
- **Relacionados:** [ADR-0011](../../adr/0011-reducao-da-superficie.md), [LE-009](LE-009-interfaces-e-traits.md), [LE-007](LE-007-backend-do-compilador.md), [desenho do sistema de tipos](../AYIZE_TYPE_SYSTEM_DESIGN.md)

## Contexto

A Ayize anuncia tipagem gradual. O `ayize run` corre o typeck antes de interpretar
(`ayize-driver/src/lib.rs:54-115`), e erros de tipo bloqueiam a execução.

## Problema

Na prática a linguagem é dinâmica: identificadores e chamadas ficam `Ty::Dyn`
(`ayize-typeck/src/program.rs:1-67`), por isso o typeck só apanha conflitos entre literais e
anotações. Consequências medidas na [auditoria do front-end](../evidence/audit-frontend.md):

- `let a = 1; a + "x"` passa o `check` e falha em runtime (E0510);
- `let ys: list<int> = ["a"]` é aceite em silêncio;
- `match` sobre `enum` sem uma variante passa o `check` e falha em runtime (E0547); uma
  variante inexistente é aceite;
- anotações de tipos desconhecidos (`x: Foo`) e `Foo<int>` são aceites e ignoradas;
- não há genéricos de utilizador (`fn id<T>` dá SyntaxError, `ast.rs:708`);
- o compilador refaz o parse e a inferência (`lower.rs:570`) em vez de usar o typeck.

## Alternativas

| Opção | Descrição | Avaliação |
|---|---|---|
| A. Tipagem estática total (estilo Rust/Go) | Todos os tipos conhecidos em compile-time | Mata o REPL e a iteração rápida (identidade "como Python") |
| B. Manter dinâmica com anotações decorativas | Estado actual | Promessa de "segura como Rust" vazia; overclaim |
| **C. Gradual real** | Propagação local de tipos, erros estáticos onde o tipo é conhecido, `Dyn` só onde não é | **Escolhida** |

## Evidências

Ver o Problema; todas as observações vêm de programas-sonda corridos com `ayize check` e `ayize
run` ([evidência](../evidence/audit-frontend.md)).

## Trade-offs

Mais programas são rejeitados antes de correr (o que é o objectivo), à custa de trabalho no typeck
e de possíveis quebras em código que hoje corre por acaso.

## Decisão

1. **Propagação local:** uma variável inicializada a partir de uma expressão com tipo conhecido
   (literal, chamada a função anotada, construtor de struct/enum) deixa de ser `Dyn`.
2. **Exaustividade estática** de `match` sobre `enum` conhecido; variante inexistente = erro.
3. **Anotação de tipo desconhecido e `@annotation` desconhecida = erro** (hoje aceites em
   silêncio).
4. **Genéricos:** paramétricos, com bounds expressos por contratos (LE-009). **DEFER** até os
   pontos 1–3 estarem implementados e medidos; nada de monomorfização no interpretador.
5. **Sem HIR por agora.** O typeck produz uma *side-table* de tipos indexada por nó do AST, que o
   lowering AST→MIR consome em vez de refazer a inferência. Reabrir se a side-table ficar
   insuficiente (por exemplo, para genéricos).
6. Erros novos entram como **aviso durante um ciclo**, depois erro (política de [LE-015](LE-015-compatibilidade-retroactiva.md)).

## Justificação

Respeita a identidade gradual e entrega garantias onde a informação existe. A side-table evita
uma camada nova (Pike) e elimina a divergência entre o typeck e o compilador.

## Consequências

- O AOT passa a herdar os tipos do typeck: menos rejeições "fora do subset" por inferência fraca.
- A conformance ganha casos negativos (programas que têm de ser rejeitados pelo `check`).

## Riscos

- Falsos positivos em código gradual válido. Mitigação: o ciclo de aviso e um corpus de programas
  reais (conformance, `examples/`, tutor) que tem de continuar a passar.

## Estratégia de validação

- Os 7 programas-sonda da auditoria que hoje passam indevidamente o `check` passam a ser
  rejeitados (testes negativos em `conformance/`).
- 100 % da conformance actual continua verde.
- Contagem de nós `Dyn` após o typeck em `examples/` e na conformance publicada antes e depois.

## Condições para revisão

- Se a taxa de falsos positivos no corpus real passar de 1 % dos ficheiros.
- Quando os genéricos forem desenhados (AEP próprio).
