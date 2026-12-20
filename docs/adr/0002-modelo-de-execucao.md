# ADR-0002 — Modelo de execução: interpretar, compilar, e o papel de Go

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Pike, Graydon, Hugunin
- **AEPs relacionados:** 5 (JIT + contrato de equivalência), 19 (AOT), 22 (stdlib no nativo), 25

## Contexto

- A Ayize tem **três tiers**: interpretador *tree-walking* (`ayize-interp`), JIT LLVM de um subset
  (`ayize run --jit`) e AOT (`ayize build --native`), com o contrato de equivalência do AEP-5.
- Num treino de LLM, >95 % do tempo está em matmul/atenção — **kernels da stdlib em Rust/CUDA/WGSL**,
  não no código `.az`. Compilar o `.az` acelera o *laço de controlo*, não o treino.
- A visão pede "compilada com Rust e Golang". Introduzir Go traria um segundo runtime com GC, um
  segundo modelo de concorrência e uma dependência de toolchain — contra os invariantes 2
  (determinismo) e 7 (zero dependências).

## Decisão

1. **Uma semântica, três tiers.** O interpretador é a **referência normativa**; JIT e AOT têm de
   produzir o mesmo stdout/erros (AEP-5). Isto não muda.
2. **Rust é a única linguagem de implementação.** Go é **inspiração de desenho** (CSP, toolchain,
   binário único), não código nem dependência. A expressão "compilada com Rust e Golang" sai de
   toda a documentação.
3. **O caminho quente é a stdlib, não o compilador.** A prioridade de desempenho é:
   kernels (ADR-0006) > núcleo tensorial (ADR-0003) > autograd (ADR-0004) > AOT do `.az`.
   O AOT continua (AEP-19/22/25) para *distribuição* (binário self-contained, arranque rápido,
   servir modelos), não como alavanca de treino.
4. **Sem geração de kernels a partir de `.az` por agora.** Um DSL de kernels (estilo Triton) só se
   o ADR-0010 mostrar que os kernels escritos à mão são o gargalo e não o fecham.

## Alternativas rejeitadas

- **Reescrever partes em Go** (scheduler, servidor HTTP). Rejeitada: o scheduler CSP em Rust já é
  determinista e testado; Go acrescentaria GC e FFI cgo.
- **Tracing JIT de todo o `.az`** (estilo PyPy). Rejeitada por agora: custo alto, ganho marginal no
  treino (ver ponto 3).

## Consequências

- Mensagem clara: "interpreta para iterar, compila para distribuir".
- O esforço de compilador mantém-se focado em cobertura AOT (AEP-22/25), sem competir com o núcleo
  numérico por atenção.

## Critério de aceitação

- `grep -ri "golang" docs README.md` só devolve referências de inspiração ("estilo Go").
- Benchmark G0 publica a fracção do tempo de treino gasta fora dos kernels; se for >10 %, reabrir o
  ponto 3.
