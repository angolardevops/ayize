# Prontidão para produção

> **Data:** 2026-12-21 · **Commit:** `bf392ab` · Complementa a
> [avaliação de prontidão de 2026-12](../PRONTIDAO-2026-12.md), que trata a escala de treino de
> LLMs. Este documento trata a **linguagem e o runtime** como plataforma de software.

## Veredicto

**A Ayize não está pronta para produção** como linguagem de uso geral nem como runtime de
serviços. Isto é uma conclusão por evidência, não uma questão de maturidade percebida:

- há fugas de memória no idioma comum (closures em laços);
- o escalonador tem custo quadrático com tarefas vivas;
- há falhas que abortam o processo (pânicos Rust; SIGSEGV no AOT);
- não há promessa de compatibilidade;
- a CI é só Linux x86_64;
- o backend nativo não é distribuível.

**Pronta hoje, com as reservas indicadas**, para: scripts e experimentação de ML/dados num só
processo, ensino (o tutor), e programas de curta duração em que as fugas por ciclos e o número
de tarefas não importam.

## Lista de verificação

Legenda: ✅ cumprido com evidência · ⚠️ parcial · ❌ não cumprido · ❓ não medido.

### Correcção e segurança

| Requisito | Estado | Evidência / falta |
|---|---|---|
| Sem UB em código seguro | ✅ | sem ponteiros no `.az`; bounds, overflow e div0 verificados |
| Sem falha silenciosa | ❌ | B4 (instruções descartadas), B7 (erro de filha), B11 (anotações), workspaces e `edition` ignorados |
| Sem abort do processo em erro | ⚠️ interpretador sim; AOT não | B6 (pânico no AOT), B3 (SIGSEGV no AOT) |
| Sem fugas em código seguro | ❌ | B1 (ciclos), B5 (fds) |
| Garantias estáticas do tipo | ⚠️ | só entre literais e anotações |
| Testes negativos sistemáticos | ❌ | só sondas ad hoc nesta auditoria |
| Fuzzing de entradas não confiáveis | ⚠️ | smoke artesanal; sem `cargo-fuzz` |
| Código criptográfico auditado | ❌ | hashes escritos à mão |
| Cadeia de fornecimento | ⚠️ | `cargo-deny` na CI; sem checksums no `Ayize.lock` |

### Desempenho e recursos

| Requisito | Estado | Evidência / falta |
|---|---|---|
| Linha de base reprodutível | ✅ | [resultados](AYIZE_BENCHMARK_RESULTS.md) + JSON |
| Gate de regressão | ❌ | sem hardware dedicado |
| Concorrência escalável | ❌ | 10k tarefas: 10,9 s (Go: 12 ms) |
| Limites de memória | ❌ | — |
| Latências de cauda de serviço | ❓ | não medidas |
| Devolução de memória ao SO | ❓ | não medida |

### Operação

| Requisito | Estado | Evidência / falta |
|---|---|---|
| Binário self-contained | ✅ (interpretador) / ❌ (AOT) | `ayize build` vs `--native` |
| Plataformas testadas | ⚠️ | Linux x86_64 na CI; macOS manual |
| Profiling / tracing | ❌ | — |
| Shutdown ordenado / sinais | ❌ | — |
| Logging estruturado | ⚠️ | módulo `log`; níveis e formato não auditados |
| Depuração ao nível da fonte | ❌ | sem DWARF nem DAP |

### Estabilidade

| Requisito | Estado | Evidência / falta |
|---|---|---|
| Política de compatibilidade | ❌ | — |
| Editions | ❌ | parseadas e ignoradas |
| Especificação actual | ❌ | SPEC.md descreve 0.1.x |
| Conformance como contrato | ✅ | 44 casos + runner byte a byte |
| Deprecações com migração | ✅ | W0021/W0022 + `ayize fix` |

## Critérios mínimos para declarar "pronta para produção" (proposta)

Todos têm de estar verdes com evidência ligada:

1. Zero defeitos P0 abertos da [auditoria](AYIZE_CURRENT_STATE_AUDIT.md) §4.
2. Colector de ciclos e RAII de handles: sondas de fuga com RSS constante.
3. Escalonador M:N: 100k tarefas vivas em menos de 10× o Go no mesmo hardware; sem crescimento
   quadrático (medido em 1k, 10k e 100k).
4. Nenhum pânico Rust escapa ao utilizador: fuzz de 24 h por parser; fronteira de pânico nos
   dois tiers (o interpretador já a tem; o AOT em [#499](https://github.com/angolardevops/ayize/pull/499)).
5. CI bloqueante em Linux x86_64, Linux ARM64 e macOS ARM64; Windows como Tier 2.
6. AOT distribuível e reprodutível.
7. Política de compatibilidade publicada; edition efectiva; spec v0.3 normativa com gramática
   testada.
8. Serviço de referência (servidor HTTP em `.az`) com P50, P99 e P99.9, RSS estável em 24 h e
   recuperação após um pico de carga medidos e publicados.
9. Criptografia sobre implementações auditadas.

Estimativa para chegar lá: as Fases 0.5 a 4 do [roadmap](AYIZE_IMPLEMENTATION_ROADMAP.md),
≈ 44–83 sp (estimativa).
