# ADR-0009 — Escala multi-nó: NCCL, FSDP/ZeRO-3, sequência de paralelismos

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Hugunin, Raschka, Graydon
- **Portão:** G6 · **Depende de:** ADR-0003–0006 · **AEPs:** 21, 23

## Contexto

- Existe: colectivas TCP (estrela e ring) bit-idênticas ao `dist::all_reduce` em processo; MPI por
  FFI; trait `Transport`; ZeRO-1 correcto em processo; `Frame::all_gather` pela rede.
- Falta: NCCL (multi-GPU), ZeRO-2/3 com transporte real, sobreposição comunicação/computação,
  paralelismo de tensor e de pipeline, tolerância a falhas.
- Para ≥1 B parâmetros (16 B/parâmetro em bf16+master, ADR-0005) o estado não cabe numa GPU: é
  preciso particionar parâmetros, gradientes e optimizador (ZeRO-3/FSDP).

## Decisão

1. **Sequência fixa**, cada passo só depois do anterior provar escala:
   data-parallel (DDP) → **ZeRO-2** → **ZeRO-3/FSDP** → paralelismo de tensor intra-nó →
   pipeline entre nós. Não começar pelo paralelismo de tensor.
2. **NCCL por `dlopen`** como backend de `Transport` para GPU (o mesmo padrão do CUDA); RCCL
   quando houver ROCm (ADR-0006). TCP/MPI ficam para CPU e para testes.
3. **Determinismo multi-nó:** ordem de redução fixa por rank (como hoje no TCP). Onde o NCCL não
   garantir ordem bit-exacta, o modo `deterministic: true` usa ring com ordem fixa e documenta o
   custo; o modo rápido declara a tolerância.
4. **Checkpoints particionados** (cada rank grava o seu *shard* em safetensors + manifesto), com
   retoma bit-idêntica.
5. **Falhas como valores:** um rank perdido devolve erro E0537 a todos, com o passo; sem *hang*
   (timeouts explícitos).

## Alternativas rejeitadas

- **Paralelismo 3D completo de uma vez:** complexidade alta antes de haver uma linha de base de
  DDP eficiente.
- **Parameter server:** pior que all-reduce em largura de banda para este regime.

## Consequências

- "Milhares de milhões de parâmetros" fica afirmável, mas no regime certo: multi-nó.
- Custo: o maior trabalho de infraestrutura do roteiro; precisa de hardware multi-GPU na CI
  (pelo menos 2 GPUs para testes de paridade).

## Critério de aceitação

- DDP em 2 GPUs: pesos iguais aos de 1 GPU com o mesmo batch global (bit-idênticos em modo
  determinista).
- G6: pré-treino ≥1 B em ≥8 GPUs com eficiência de escala ≥80 % (tokens/s por GPU vs 1 GPU).
- Retoma de checkpoint particionado reproduz a curva de loss.
