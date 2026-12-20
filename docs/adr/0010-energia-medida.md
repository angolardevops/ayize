# ADR-0010 — Energia e desempenho como métricas medidas

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Raschka (doc honesta), Hugunin, McKinney
- **Portão:** G0 (primeiro de todos)

## Contexto

- A visão promete "consumo de energia minimizado e barato". Não há nenhuma medição de energia no
  código (nem NVML, nem RAPL, nem IOReport/`powermetrics`).
- Também não há benchmark público de tokens/s, MFU ou pico de memória por passo de treino. O único
  número disponível nesta avaliação foi medido à mão: matmul f64 2048² ≈ 90–100 GFLOP/s no CPU de
  um M5 Pro.
- Sem linha de base, os ADRs 0003–0009 não conseguem provar ganho.

## Decisão

1. **`ayize bench train`** — benchmark de referência, versionado no repositório, com configurações
   fixas (GPT de ~10 M e 124 M, seq 256/1024, seed fixa) e saída em JSON:
   `tokens_s`, `mfu`, `peak_mem_bytes`, `step_ms_p50/p95`, `joules_per_token`, `device`, `dtype`,
   `commit`.
2. **Telemetria de energia por plataforma**, carregada em runtime e opcional:
   NVML (NVIDIA), RAPL via `powercap` (Linux x86), IOReport (macOS, Apple Silicon). Quando não há
   sensor, o campo é `null` — **nunca estimado em silêncio**.
3. **MFU calculado com a fórmula publicada** (`6·N` FLOPs/token + termo de atenção), com o pico do
   device declarado no `Caps` (ADR-0006) e a fonte do pico citada.
4. **Regra de documentação:** um número de desempenho ou energia só aparece em docs com o JSON do
   benchmark e o commit ao lado. Comparações com outros frameworks só no mesmo hardware, com a
   mesma configuração e os scripts publicados.
5. **Alavancas de energia** são avaliadas por J/token, não por intuição: precisão mista
   (ADR-0005), fusão de kernels e tiling (ADR-0006), recomputação vs memória (ADR-0004),
   inferência em NPU (ADR-0007).

## Estado de implementação (2026-12-20)

| Ponto | Estado |
|---|---|
| 1. `ayize bench train` + JSON | ✅ presets `tiny`/`small`/`gpt2-124m` (124 439 808 parâmetros, cabeça partilhada; medido no CPU: 60 tokens/s, 0,60 J/token, ~12 GiB), schema `ayize.bench.train/1` (`crates/ayize-stdlib/src/trainbench.rs`) |
| 2. Telemetria de energia | ✅ IOReport (macOS) validado em hardware · 🟡 RAPL implementado e testado com sysfs simulado · 🟡 NVML (Linux, Volta+) implementado, compila e passa clippy para Linux, por validar numa GPU NVIDIA. As fontes combinam-se (ex.: RAPL + NVML) e as indisponíveis ficam listadas com a razão |
| 3. MFU | ✅ fórmula `6·N + 12·L·d·T`; ⬜ pico no `Caps` do HAL (ADR-0006): hoje é passado por `--peak-tflops` |
| CI | ✅ job `bench-train (tiny)`: build release, corre o preset `tiny`, verifica o contrato do JSON (um `null` de energia tem de vir com a razão), publica o resumo e o JSON como artefacto. Não é um portão de desempenho (runners partilhados) |
| 4. Regra de documentação | ✅ [BENCHMARKS.md](../BENCHMARKS.md) com JSON e commit |
| Critério G0 | 🟡 CPU medido com energia (Apple M5 Pro); faltam as corridas wgpu e CUDA e a validação de RAPL/NVML em hardware |

## Alternativas rejeitadas

- **Estimar energia por TDP × tempo:** erro grande e enviesado; só aceitável rotulado como
  estimativa e nunca em comparações.

## Consequências

- A frase "eficiente em energia" só volta à declaração com números J/token publicados.
- Custo baixo comparado com o resto; por isso é o primeiro portão.

## Critério de aceitação

- G0: `ayize bench train` corre em CPU, wgpu e CUDA e produz o JSON; resultados do commit de
  referência publicados em `docs/` com o hardware descrito.
- Em pelo menos uma plataforma, `joules_per_token` medido (não `null`).
