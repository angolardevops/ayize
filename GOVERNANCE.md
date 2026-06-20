# Governação do Ayize

Este documento define **quem decide** a evolução do Ayize e **como**. O mecanismo das
decisões técnicas é o processo [AEP](docs/aep/AEP-0001.md) (*Ayize Enhancement
Proposal*); este documento define o órgão que o aprova — o **Ayize Steering Committee** —
e o calendário de abertura à comunidade.

## Princípios

A governação existe ao serviço dos **pilares** do Ayize, que nenhuma decisão pode erodir:
determinismo reprodutível, erros-como-valores (nunca falhar em silêncio), correção
verificável, sem dependências de terceiros, e tipagem gradual. Toda a mudança
substancial é **especificada antes de adoptada** (regra *spec-first* do AEP-1).

## O Ayize Steering Committee

O comité é o guardião dos pilares e o aprovador final dos AEPs.

**Responsabilidades**
- Aprovar/recusar/adiar AEPs, com justificação escrita no próprio AEP.
- Zelar pela coerência da linguagem e da especificação.
- Nomear os **editores de AEP** e manter este documento.
- Resolver disputas técnicas que a comunidade não consiga resolver por consenso.

**Composição e mandato**
- **Fase fundadora (até 2027):** um núcleo fundador pequeno (mantenedores actuais).
- **A partir de 2027:** 5 a 7 assentos, com **mandato de 1 ano**, parcialmente
  **eleitos** pelos contribuidores activos (ver *Calendário*). Limite de assentos por
  afiliação/empregador para evitar captura.

**Regra de decisão**
- Procura-se **consenso**. Não havendo consenso ao fim de um período de discussão
  razoável (≥ 2 semanas para *Standards Track*), decide-se por **maioria simples** dos
  membros do comité; empates são *Deferred* (adiados, não aprovados).
- **Conflito de interesses:** um membro que seja autor ou tenha interesse directo num
  AEP declara-o e abstém-se da votação desse AEP.
- Toda a decisão é **pública** e registada no campo `Resolução` do AEP.

## Como uma mudança acontece

```
ideia → issue de discussão → AEP (Draft) → Review pública
      → decisão do comité (Accepted/Rejected/Deferred)
      → implementação + testes + especificação (spec-first)
      → AEP Final
```

Mudanças **não-substanciais** (bugs, docs, refactors, exemplos, desempenho sem mudança
observável) seguem o fluxo normal de PR e **não** precisam de AEP — ver
[CONTRIBUTING.md](CONTRIBUTING.md) e a tabela do [AEP-1](docs/aep/AEP-0001.md).

## Calendário de abertura

| Fase | Quando | O que muda |
|---|---|---|
| **Implementação de referência** | até ago/2026 | O processo AEP entra em vigor; o comité é o núcleo fundador; consolida-se a especificação e a suite de conformância. |
| **Lançamento académico** | **agosto 2026** | Primeiro lançamento público para a **comunidade científica e académica**. A partir daqui, toda a mudança *Standards Track* exige um AEP `Final`. *Releases* com DOI citável (ver [CITATION.cff](CITATION.cff)). |
| **Abertura open-source** | **2027** | Contribuições externas abertas; propostas sem padrinho obrigatório; o comité passa a ter **assentos eleitos** pelos contribuidores activos; cadência de *releases* e RFCs públicas. |

## Editores de AEP

Os editores são os guardiões do *processo* (não do mérito técnico): atribuem números,
verificam o formato, fundem *drafts* e mantêm o [índice de AEPs](docs/aep/README.md).

## Código de conduta

A participação rege-se pelo [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). O comité é o órgão
de recurso para a sua aplicação.

## Alterar este documento

Mudanças à governação fazem-se por um AEP do tipo *Process* (como o AEP-1), aprovado
pelo comité.
