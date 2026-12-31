# Roadmap de implementação

> **Histórico.** Desde 2026-12-31, o plano em vigor é o [PLANO](../PLANO.md).

> **Estado:** proposta para aprovação (Fase 0 concluída). **Data:** 2026-12-21.
> **Base:** [auditoria](AYIZE_CURRENT_STATE_AUDIT.md), [GAP analysis](AYIZE_RUST_GO_GAP_ANALYSIS.md),
> [ADRs LE-001…018](adr/README.md).
>
> **Estimativas de esforço:** em semanas-pessoa (sp) para um engenheiro que já conheça a base de
> código. São **estimativas de ordem de grandeza**, com intervalo e sem histórico de velocidade
> do projecto que as calibre. Tratá-las como hipóteses e revê-las no fim de cada fase.
>
> **Regra de conclusão** (pedido §17): uma funcionalidade só fecha com especificação (AEP),
> implementação, testes (conformance positiva e negativa), documentação (`doc/index.html` na
> mesma PR, invariante 6), evidência de execução, regressões verdes e avaliação de impacto.

## Reordenação face ao plano do pedido

A auditoria mostrou dependências diferentes das do plano original:

1. **Os defeitos que violam invariantes vêm antes de tudo.** Há fugas silenciosas, instruções
   descartadas, SIGSEGV no AOT, overclaims na doc e CI com falso-verde. É a Fase 0.5 nova:
   barata, e desbloqueia a confiança em todas as medições seguintes.
2. **Memória antes de concorrência.** O colector de ciclos substitui o `teardown_env` das
   tarefas, e o RAII de handles é pré-requisito de um servidor com uma tarefa por ligação.
3. **A portabilidade da CI (macOS) sobe da Fase 6 para a 0.5.** O único segfault grave
   encontrado (JIT + thin-LTO) só se via fora da CI Linux.
4. **A distribuição do AOT vem antes de o alargar.** Alargar um subset que nenhum utilizador
   consegue usar não tem retorno.
5. **O LSP depende do typeck.** Hover e goto-def precisam da side-table de tipos (T2), logo a
   Fase 5 começa a meio da Fase 1.

```
Fase 0 ─► 0.5 ─┬─► 1 (fundações: spec + typeck) ─┬─► 5 (DX/LSP) ───────────┐
               │                                  └─► 2b (compilador) ─┐    │
               └─► 2a (memória) ─► 3 (concorrência/runtime) ─► 4 (stdlib net) ─► 6 (portab./FFI) ─► 7 (produção)
```

---

## Fase 0 — Discovery & baseline ✅ (este trabalho)

| | |
|---|---|
| Objectivo | Conhecer e medir o estado real |
| Entregue | auditoria com evidência, 5 relatórios, suite de benchmarks Ayize/Rust/Go/CPython, GAP analysis, 18 ADRs propostos |
| Critério | todas as afirmações com ficheiro:linha ou comando+saída ✅ |
| Em aberto | 121 testes `llvm.rs` não corridos; branch `perf/sched-acordar-dirigido` não avaliada; linha de base de `ayize check` por medir; Windows e ARM Linux por testar |

## Fase 0.5 — Honestidade e invariantes (nova)

| | |
|---|---|
| Objectivo | Zero falhas silenciosas e zero overclaims conhecidos |
| Funcionalidades | **Doc:** CONCURRENCY M:N (D1), SPEC 0.1.x (D2), ARCHITECTURE (D3), ERRORS.md gerado de `codes.rs` + verificação na CI (D4), mensagens do subset AOT (D5), LANGUAGE.md sobre `let` (D6). **Defeitos:** B4 instruções de topo (erro, não silêncio), B3 guarda de pilha no AOT, B6 `catch_unwind`, B7 erro de filha perdido, B8 `import a.b`, B11 anotação desconhecida = erro, workspaces e `edition` (erro ou aviso se usados). **CI:** runner macOS; `jit-equiv` e `aot_native` bloqueantes; testes que saltam sem a feature falham; remover ou mover o `ayize-lang/.github` inerte; verificar `LLVM_SYS_181_PREFIX` |
| Dependências | nenhuma |
| Impacto arquitectural | baixo |
| Esforço | 3–6 sp |
| Riscos | B4 como erro pode partir scripts existentes → começar por aviso, um ciclo |
| Aceitação | cada D/B com um teste que falharia antes da correcção; CI macOS verde |
| Evidência | PRs com o teste novo + execução |
| Migração | avisos W00xx um ciclo antes dos erros; `ayize fix` onde houver reescrita mecânica |

## Fase 1 — Fundações da linguagem

| | |
|---|---|
| Objectivo | O `check` passa a dar garantias reais; uma só gramática e uma só inferência |
| Funcionalidades | Spec v0.3 + gramática EBNF testada (LE-018); T1 propagação local de tipos; T2 side-table consumida pelo `lower.rs`; T3 exaustividade e variantes; T4 anotações; T6 W0017 → erro (v0.5); redução de superfície do ADR-0011 (S1/S2 removidos, S3 reduzido); política de compatibilidade e editions efectivas (LE-015); `ayize test` sem correr `main` |
| Dependências | Fase 0.5 |
| Impacto | alto no front-end; nenhum no runtime |
| Esforço | 10–18 sp |
| Riscos | falsos positivos do T1 partirem programas válidos (mitigação: regra gradual estrita + conformance 44/44 + corpus de exemplos da doc); a remoção de superfície exige AEP |
| Aceitação | critérios de [tipos §5](AYIZE_TYPE_SYSTEM_DESIGN.md); gramática com teste; `lower.rs` sem inferência própria |
| Evidência | sondas da auditoria do front-end movidas para a conformance negativa |
| Migração | editions: `edition = "2026"` mantém o comportamento actual; `"2027"` liga os erros novos; `ayize fix` |

## Fase 2a — Memória

| | |
|---|---|
| Objectivo | Sem fugas em código seguro; recursos libertados de forma previsível |
| Funcionalidades | P-MEM-1 (colector de ciclos no interpretador) → decisão LE-003 → colector no `ayize-rt`; handles com `Drop` (B5); `mem.stats()`; `ayize test --leaks`; `AYIZE_MEMLIMIT` |
| Dependências | Fase 0.5 |
| Impacto | médio (`Value` ganha um cabeçalho; `ayize-rt` ganha o colector) |
| Esforço | 6–12 sp |
| Riscos | regressão de tempo > 5 %; pausas longas em heaps grandes → plano B: tracing (LE-003) |
| Aceitação | [memória §5](AYIZE_MEMORY_MODEL.md) |
| Evidência | JSON de benchmarks antes e depois no mesmo hardware |
| Migração | transparente para o utilizador |

## Fase 2b — Compilador distribuível

| | |
|---|---|
| Objectivo | O AOT chega aos utilizadores |
| Funcionalidades | binário distribuído com jit e sem dylibs externas; staticlibs em `~/.ayize/lib`; `ayize doctor`; builds reprodutíveis; diagnóstico de subset com span; DWARF básico; baseline de CPU por alvo |
| Dependências | 0.5 (CI macOS); T2 da Fase 1 para o lowering tipado |
| Impacto | médio (empacotamento + `native_link.rs`) |
| Esforço | 5–9 sp |
| Riscos | tamanho do binário (11 → 53 MB); licença e tamanho do LLD se for embebido |
| Aceitação | `ayize build --native` numa máquina limpa (macOS e Linux, sem Homebrew nem checkout) produz o mesmo stdout que `ayize run`; dois builds com o mesmo hash |
| Migração | nenhuma |

## Fase 3 — Concorrência e runtime

| | |
|---|---|
| Objectivo | Um modelo de tarefas, barato, estruturado e paralelo |
| Funcionalidades | acordar dirigido (avaliar a branch existente); `spawn` com handle; timers + `select` com timeout; `task.scope` + cancelamento; sinais; P-SCHED-1 (M:N + pilhas fixas); modo determinista; deprecação de `spawn go` |
| Dependências | Fase 2a (colector substitui `teardown_env`; handles com `Drop`) |
| Impacto | **alto** (novo scheduler) |
| Esforço | 12–24 sp |
| Riscos | nova dependência `mio` para o reactor (sujeita a análise de impacto e `cargo-deny`, LE-006); migração de tarefas com `Rc` entre workers (`!Send`) pode exigir `unsafe` justificado ou roubo só de tarefas não iniciadas; o determinismo com `AYIZE_PROCS > 1` exige comunicação clara |
| Aceitação | [concorrência §6](AYIZE_CONCURRENCY_MODEL.md); limiares do [LE-005](adr/LE-005-modelo-de-concorrencia.md): 10k tarefas vivas com mediana ≤ 10× o Go; ≤ 64 KiB de RSS por tarefa inactiva; sem crescimento quadrático entre 1k, 10k e 100k |
| Evidência | `spawn` e `chan` da suite contra Go no mesmo hardware; sondas `cpu4`/`live1000` |
| Migração | `spawn` sem handle continua válido; `spawn go` → `spawn` via `ayize fix` |

## Fase 4 — Biblioteca padrão

| | |
|---|---|
| Objectivo | Lacunas de sistema fechadas e código sensível substituído |
| Funcionalidades | hashes → RustCrypto; `getrandom`; DNS; servidor HTTP sobre o reactor; tracing e métricas operacionais; fuzz (`cargo-fuzz`) dos parsers não confiáveis; avaliar mover os clientes SQL wire para pacote opcional ([plano](AYIZE_STANDARD_LIBRARY_PLAN.md)) |
| Dependências | Fase 3 para rede e HTTP; a criptografia pode avançar já |
| Esforço | 8–14 sp |
| Aceitação | vectores de teste oficiais; fuzz 24 h sem crash por parser; HTTP com P50–P99.9 medidos |

## Fase 5 — Toolchain e DX

| | |
|---|---|
| Objectivo | Ferramentas ao nível de Cargo e go tool onde importam |
| Funcionalidades | LSP: hover, goto-def, references, rename, formatting; did-you-mean; `ayize remove`, `clean`, `doctor`; bench com estatística; fuzz com shrinking; `--profile`, `--trace`; MVS + hash de conteúdo no lock ([plano](AYIZE_TOOLCHAIN_PLAN.md)) |
| Dependências | T2 (tipos) para o LSP; Fase 3 para o trace do scheduler |
| Esforço | 8–14 sp |
| Aceitação | cada capacidade LSP com teste de protocolo; `ayize bench` com CV reportado |

## Fase 6 — Portabilidade e interoperabilidade

| | |
|---|---|
| Objectivo | Tier 2 de plataformas e FFI mínimo |
| Funcionalidades | Linux ARM64 e Windows x86_64 na CI; `--target` para triples testados; módulo `ffi` sobre C ABI (LE-012); interpretador em `wasm32-wasip1` (experimental) |
| Dependências | 2b, 3 |
| Esforço | 8–16 sp |
| Riscos | Windows: caminhos, sinais, IOCP; FFI introduz `unsafe` na fronteira do utilizador |
| Aceitação | conformance verde em cada alvo Tier 2; testes negativos do FFI |

## Fase 7 — Desempenho e prontidão para produção

| | |
|---|---|
| Objectivo | Desempenho medido e estabilidade |
| Funcionalidades | interpretador mais rápido (nomes internados e protótipo: feitos; depois o bytecode no lugar do avaliador; alvo: paridade com CPython em `fib`/`loop`, hoje 6,0× e 1,21× abaixo); benchmarks de rede, serialização, storage, stress e recuperação; gates de regressão em hardware dedicado; fuzzing contínuo; política 1.0 |
| Dependências | todas |
| Esforço | 12–20 sp |
| Aceitação | [prontidão](AYIZE_PRODUCTION_READINESS.md) |

## Totais (estimativa)

| Fase | sp (intervalo) |
|---|---|
| 0.5 | 3–6 |
| 1 | 10–18 |
| 2a | 6–12 |
| 2b | 5–9 |
| 3 | 12–24 |
| 4 | 8–14 |
| 5 | 8–14 |
| 6 | 8–16 |
| 7 | 12–20 |
| **Total** | **72–133 sp** (≈ 1,5–3 anos-pessoa; com paralelismo entre 1/2a/2b e 4/5, menos em calendário) |

## O que fica inalterado

O interpretador como referência normativa (AEP-5) · o CSP e o isolamento por cópia · `Result`
+ `?` e os códigos E0xxx · os contratos estruturais · o formatter canónico · o modelo de pacotes
descentralizado (git) · o determinismo como invariante · a stdlib ML e o autograd com gradcheck
· o LLVM como backend de release · o Rust como única linguagem de implementação (ADR-0002).
