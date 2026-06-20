---
AEP: NNNN
Título: <título curto e descritivo>
Autor: <nome <email>>
Estado: Draft
Tipo: Standards Track   # ou Process / Informational
Criado: AAAA-MM-DD
Substitui:              # (opcional) AEP que este torna obsoleto
Substituído-por:       # (opcional) preenchido se vier a ser substituído
Resolução:             # (preenchido pelo comité na decisão) link + data
---

# AEP-NNNN — <título>

## Resumo

Um parágrafo: o que muda e porquê, em linguagem simples.

## Motivação

Que problema resolve? Porque é que a solução actual é insuficiente? Quem beneficia?
Liga, se aplicável, às notas dos revisores ou a *issues*.

## Especificação

A descrição **normativa** e completa da mudança. Para mudanças de linguagem: gramática
(EBNF) e semântica (regras small-step), no estilo de [`SPEC.md`](../SPEC.md). Para a
stdlib: assinaturas exactas, tipos, erros, e o contrato de cada função/método, no estilo
de [`MODULES.md`](../MODULES.md). Precisa ser detalhado ao ponto de uma segunda
implementação poder ser escrita a partir daqui.

## Justificação

Porque é este o desenho certo? Que alternativas foram consideradas e porque foram
rejeitadas? Como respeita os pilares do Ayize (determinismo, erros-como-valores, sem
dependências, correção verificável, tipagem gradual)? Se quebra algum, justifica.

## Compatibilidade

Quebra código existente? Há caminho de migração/depreciação? Impacto na especificação
e na suite de conformância.

## Implementação de referência

Link para o PR/branch com a implementação, os testes e a entrada na especificação.
(Exigido para `Standards Track` antes de `Final` — ver a regra *spec-first* no AEP-1.)

## Alternativas consideradas

Desenhos alternativos e porque não foram escolhidos.

## Questões em aberto

O que falta decidir antes da aceitação.
