# ADR-0005 — Precisão mista e quantização no treino

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Raschka (dono), Hugunin
- **Portões:** G1, G3 · **Depende de:** ADR-0003, 0004 · **AEPs:** novo; estende 8, 24

## Contexto

- Hoje: treino em f64 (CPU) / f32 (GPU); GEMM f16/bf16 existe em CUDA (AEP-24) mas só como
  operação, não como regime de treino; `quant.rs` faz int8 simétrico por linha para inferência;
  GGUF K-quants desquantizam para carregar.
- Afinar um modelo de 7 B numa GPU de 24 GB só é possível com a base em 4 bits e adaptadores LoRA
  treináveis (regime QLoRA). A `gpt.rs`/`model.rs` já têm LoRA.

## Decisão

1. **Regime de treino por omissão em GPU: bf16 com pesos-mestre f32.** Forward/backward em bf16,
   acumulação de matmul em f32, optimizador sobre cópia f32. Sem *loss scaling* em bf16.
2. **f16 só com *loss scaling* dinâmico**, e detecção de overflow que **salta o passo e reporta**
   (erro como valor, nunca NaN silencioso — princípio de Graydon).
3. **CPU mantém f32** (bf16 no CPU só se o ADR-0010 provar ganho no hardware alvo).
4. **QLoRA:** base congelada num dtype de blocos de 4 bits (NF4 ou Q4 do GGUF, a escolher no AEP com
   base em perplexidade medida), desquantizada *no kernel*; adaptadores LoRA em bf16/f32.
5. **Reprodutibilidade:** o dtype e o regime fazem parte do *fingerprint* de reprodutibilidade
   (`docs/REPRODUCIBILITY.md`); mesmo seed + mesmo regime + mesmo device ⇒ mesmos pesos.
6. **Honestidade numérica:** cada regime novo publica a diferença de loss de validação contra f32
   no mesmo orçamento de tokens.

## Alternativas rejeitadas

- **fp8 já:** hardware alvo de consumo limitado e numérica mais frágil. Reavaliar após G3.
- **Quantização dinâmica de activações no treino:** ganho incerto, risco de correcção alto.

## Consequências

- Memória por parâmetro com Adam: 32 B (hoje) → 16 B (bf16 + master f32).
- QLoRA 7 B: base ~4 GB + adaptadores + activações → cabe em 24 GB.
- Custo: kernels bf16/f16/Q4 nos dois backends GPU (ADR-0006) e um conjunto de testes de
  paridade de precisão.

## Critério de aceitação

- GPT de referência treinado em bf16: loss de validação a ≤ 2 % da de f32 com os mesmos tokens.
- Teste de f16 que força overflow devolve erro/aviso explícito e o passo não é aplicado.
- G3: QLoRA de um modelo 7–8 B numa GPU de 24 GB; avaliação antes/depois publicada.
