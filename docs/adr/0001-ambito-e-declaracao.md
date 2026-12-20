# ADR-0001 — Âmbito e declaração da Ayize

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Raschka (doc honesta), Guido (clareza), Pike (simplicidade)

## Contexto

A visão de trabalho do projecto diz que a Ayize é *"uma linguagem para treinar modelos LLM de
alta complexidade e robustos com milhares de parâmetros, optimizada para CPU, GPU e NPU de forma
isolada ou em conjunto, com consumo de energia minimizado, sem grandes datacenters para treinar
um modelo de milhares de milhões de parâmetros, interpretada como Python e compilada com Rust e
Golang"*.

A frase tem quatro problemas:

1. **Escala contraditória** — "milhares de parâmetros" e "milhares de milhões" na mesma frase.
   Hoje o nanoGPT de exemplo tem ~10⁴ parâmetros.
2. **Fisicamente impossível tal como está** — pré-treinar 1 B parâmetros custa ~1,2·10²⁰ FLOPs
   (`6·N·D`, D = 20·N): ~4 semanas numa GPU de consumo a ~50 TFLOP/s efectivos, ~38 anos no CPU
   actual. Ver [PRONTIDAO §4](../PRONTIDAO-2026-12.md#4-a-conta-que-delimita-a-promessa).
3. **Mecanismo no lugar de objectivo** — "compilada com Golang" descreve implementação (e é
   falso: a implementação é 100% Rust).
4. **Afirmações não medidas** — NPU, execução conjunta e energia mínima não têm implementação nem
   medição. O invariante 5 (`AGENTS.md`) proíbe *overclaiming*.

## Decisão

### Declaração pública (substitui todas as variantes no README, PAPER e site)

> **A Ayize é uma linguagem para escrever, treinar, afinar e servir modelos de linguagem —
> legível como Python, segura como Rust, concorrente como Go.** O mesmo programa corre
> interpretado para iterar e compilado para distribuir, em CPU ou GPU, com resultados
> reprodutíveis e erros que nunca são silenciosos.

### Âmbito de escala (alvo, não afirmação)

| Tarefa | Alvo | Hardware | Portão |
|---|---|---|---|
| Pré-treino do zero | até ~10⁸–10⁹ parâmetros | 1 nó, 1–8 GPUs | G2 |
| Afinação (LoRA/QLoRA) | 10⁹–10¹⁰ parâmetros | 1 GPU de consumo (24 GB) | G3 |
| Inferência quantizada | 10⁹–10¹⁰ parâmetros | CPU, GPU ou NPU | G4 |
| Pré-treino do zero | ≥10⁹ parâmetros | multi-nó (≥8 GPUs) | G6 |

### O que cada linguagem de inspiração contribui (definição operacional)

| De | Trazemos | Onde está |
|---|---|---|
| **Python** | REPL, tipagem gradual, baterias incluídas, legibilidade | `ayize repl`, `ayize-typeck`, stdlib |
| **Rust** | erros como valores, sem UB, aritmética verificada, sem `null` solto | `Result`/`?`, E05xx, `ayize-sema` |
| **Go** | CSP (`chan`, `select`, `spawn go`), binário único, toolchain única | `sched.rs`, `ayize build/install` |

### Regra de evolução da declaração

Uma frase só entra na declaração pública quando o portão correspondente (ver
[README dos ADRs](README.md)) estiver verde **e** houver um benchmark reprodutível ligado.

## Alternativas rejeitadas

- **Manter a visão como "estrela-guia" sem números.** Rejeitada: invariante 5; e a frase
  "milhares de milhões sem datacenter" faz um revisor técnico descartar o projecto inteiro.
- **Prometer só inferência.** Rejeitada: o diferencial da Ayize (autograd verificado,
  determinismo) é para treino.

## Consequências

- README, `docs/PAPER.md`, `index.html` e `doc/index.html` passam a usar a declaração acima.
- A visão ambiciosa não desaparece: fica como portões G0–G6, cada um com critério medível.
- Custo: o pitch fica menos espectacular até G3 passar. É o preço da credibilidade.

## Critério de aceitação

Nenhum documento público afirma NPU, execução conjunta, eficiência energética ou escala ≥10⁹
sem o portão respectivo verde (verificável por `grep` na revisão de cada release).
