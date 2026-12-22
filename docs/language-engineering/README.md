# Language Engineering — auditoria e plano de evolução da Ayize

> **Data:** 2026-12-21 · **Commits:** `ac0fbf7` / `bf392ab` · **Máquina:** Apple M5 Pro,
> macOS 26.5.1 · **Estado:** Fase 0 concluída. **Nada na linguagem, no compilador ou no runtime
> foi alterado.** Todas as decisões são **propostas** à espera de aprovação.

## Documentos

| Documento | Conteúdo |
|---|---|
| [AYIZE_CURRENT_STATE_AUDIT.md](AYIZE_CURRENT_STATE_AUDIT.md) | O que a Ayize é hoje, componente a componente, com evidência; divergências doc/código; defeitos |
| [AYIZE_RUST_GO_GAP_ANALYSIS.md](AYIZE_RUST_GO_GAP_ANALYSIS.md) | Matrizes R01–R28 e G01–G30, decisões, agrupamentos, incompatibilidades |
| [AYIZE_LANGUAGE_SPECIFICATION.md](AYIZE_LANGUAGE_SPECIFICATION.md) | A v0.3 tal como implementada (rascunho descritivo) + plano para a norma |
| [AYIZE_TYPE_SYSTEM_DESIGN.md](AYIZE_TYPE_SYSTEM_DESIGN.md) | Gradual a sério: propagação local, exaustividade, genéricos com contratos |
| [AYIZE_MEMORY_MODEL.md](AYIZE_MEMORY_MODEL.md) | Arquitecturas A/B/C/B′; protótipo P-MEM-1 |
| [AYIZE_CONCURRENCY_MODEL.md](AYIZE_CONCURRENCY_MODEL.md) | CSP único, M:N, concorrência estruturada, modo determinista |
| [AYIZE_COMPILER_ARCHITECTURE.md](AYIZE_COMPILER_ARCHITECTURE.md) | Pipeline real; backends; tornar o AOT distribuível |
| [AYIZE_RUNTIME_ARCHITECTURE.md](AYIZE_RUNTIME_ARCHITECTURE.md) | Componentes necessários; pilhas; perfis rejeitados |
| [AYIZE_STANDARD_LIBRARY_PLAN.md](AYIZE_STANDARD_LIBRARY_PLAN.md) | Inventário por categoria; fronteiras; criptografia |
| [AYIZE_TOOLCHAIN_PLAN.md](AYIZE_TOOLCHAIN_PLAN.md) | CLI, pacotes, LSP, CI |
| [AYIZE_SECURITY_MODEL.md](AYIZE_SECURITY_MODEL.md) | Garantias por camada; testes negativos; fuzzing |
| [AYIZE_BENCHMARK_METHODOLOGY.md](AYIZE_BENCHMARK_METHODOLOGY.md) · [AYIZE_BENCHMARK_RESULTS.md](AYIZE_BENCHMARK_RESULTS.md) | Suite Ayize/Rust/Go(/CPython) e linha de base |
| [AYIZE_IMPLEMENTATION_ROADMAP.md](AYIZE_IMPLEMENTATION_ROADMAP.md) | Fases 0–7 reordenadas, esforço, critérios |
| [AYIZE_SCALE_PARITY_PLAN.md](AYIZE_SCALE_PARITY_PLAN.md) | Os 11 itens que faltam para a escala de Rust/Go: ADR, AEP (30–39), estado e ondas |
| [AYIZE_PRODUCTION_READINESS.md](AYIZE_PRODUCTION_READINESS.md) | Veredicto e critérios mínimos |
| [AYIZE_DIFFERENTIATION_REPORT.md](AYIZE_DIFFERENTIATION_REPORT.md) | Diferenciações classificadas |
| [AYIZE_MEMORY_IO_NETWORK_PLAN.md](AYIZE_MEMORY_IO_NETWORK_PLAN.md) | Plano de implementação: segurança de memória ao nível do Rust, uso de memória, I/O e rede contra Go e Rust, com provas ao vivo |
| [adr/](adr/README.md) | LE-001 … LE-021 |
| [evidence/](evidence/) | Relatórios de auditoria por subsistema + sondas de concorrência |
| [benchmarks/](benchmarks/) | Código, runner, resultados brutos |

### Estrutura proposta para testes e benchmarks (a reutilizar o que existe)

```
ayize-lang/conformance/            # existente: positivos (.az + .out), oráculo byte a byte
ayize-lang/conformance/neg/        # NOVO: programas que têm de ser rejeitados (.az + .err com o código esperado)
ayize-lang/crates/*/fuzz/          # NOVO: alvos cargo-fuzz dos parsers não confiáveis
ayize-lang/crates/ayize-cli/tests/ # existente: jit_equivalence, aot_native (tornar bloqueantes)
docs/language-engineering/benchmarks/  # NOVO (este trabalho): suite comparativa; mudar para
                                   # ayize-lang/benches/lang/ quando entrar na CI
docs/benchmarks/                   # existente: JSON do `bench train` (ADR-0010)
```

---

# Relatório executivo

### 1. O que é actualmente o Ayize LP?
Uma linguagem **híbrida e de tipagem gradual**, implementada em Rust (≈ 108 kLOC, 14 crates).
O interpretador *tree-walking* é a referência normativa; há um JIT e um AOT LLVM para um
subset. A memória é gerida por contagem de referências. A concorrência é CSP com isolamento por
cópia. A identidade é uma linguagem para ML e dados com IA como construção da linguagem. A
suite está verde: 1287 testes, gradcheck 25, conformance, clippy. **Não é uma linguagem de
sistemas e não está pronta para produção.**

### 2. Que características do Rust já estão presentes?
- Erros como valores com `?` (R11).
- Ausência de UB e verificação de bounds, overflow e divisão por zero (R04), com overflow
  verificado também em release.
- Enums com payload (R09).
- Dynamic dispatch (R16).
- Diagnósticos com código e hint (R25, parcial).
- Isolamento entre tarefas equivalente ao `Send` para código `.az` (R08/R27), verificado em
  runtime.

### 3. Que características do Go já estão presentes?
- Canais e `select` (G03).
- Interfaces implícitas e estruturais (G09/G10).
- `defer` (G14).
- Toolchain única: fmt, test, lint, doc (G19–G21, G30).
- Pacotes descentralizados por git (G22, parcial).
- Binário self-contained do interpretador (G07, parcial).

### 4. Que características estão ausentes?
- Genéricos (R13/G23).
- Exaustividade estática (R26).
- Tarefas M:N baratas (G02/G04).
- Recolha de ciclos (G05).
- Timers no `select`.
- Profiling e trace (G17/G18).
- Cross-compilation (G08).
- WASM (R21).
- FFI (R19).
- Compilação condicional (R28).
- Macros (R23).
- Promessa de compatibilidade (G25).
- Depurador.

### 5. Que capacidades existem só parcialmente?
- Typeck (só literais e anotações).
- Pattern matching (sem tuplos, guards nem structs).
- Imutabilidade (só da ligação, e como aviso).
- RAII (memória sim, handles não).
- `context` (por polling).
- Gestor de pacotes (sem MVS, checksums nem workspaces).
- LSP (sem hover, goto-def nem rename).
- `bench` e `fuzz` sem estatística nem shrinking.
- AOT (subset, não distribuível).
- Plataformas (só Linux x86_64 na CI).

### 6. Que características não devem ser adoptadas?
- Ownership, borrowing e lifetimes na superfície (R01–R03).
- `async`/`await` (R17).
- Traits nominais (R12).
- `no_std`/embedded (R20).
- Macros na v1 (R23).
- Race detector (G16, desnecessário com isolamento).
- Mutex e atomics na superfície.
- Perfis de execução Systems/Embedded/Cloud.
- Backend próprio ou GCC.
- Um perfil que desligue as verificações de segurança.

### 7. Que decisões arquitecturais precisam de revisão?
1. Duas superfícies de tarefas (`spawn` vs `spawn go`) e a execução por OS-thread serializada.
2. Duas inferências de tipos (typeck vs `lower.rs`) e dois parsers de entrada.
3. Distribuição do AOT (feature opcional, staticlibs no `target/`, dylibs do Homebrew).
4. Ausência de colector de ciclos.
5. Registo global de sockets sem `Drop`.
6. Criptografia escrita à mão.
7. CI só Linux, com jobs não bloqueantes e um workflow inerte.
8. `docs/SPEC.md` como "norma" desactualizada.

### 8. Que modelo de memória é mais adequado e porquê?
**B′: contagem de referências (já existe nos dois tiers) + colector de ciclos síncrono + RAII
para handles + arenas internas.** Mantém a libertação determinística e a ausência de pausas
globais, que importam para tensores grandes. Não exige nada do programador. É compatível com a
tipagem gradual, ao contrário do ownership. Custa muito menos do que um GC de rastreio nos dois
runtimes. **Condicionado ao protótipo P-MEM-1**, com critérios de aceitação definidos (RSS
constante nas sondas de ciclos, ≤ 5 % de regressão, pausa < 10 ms com 10⁶ objectos).

### 9. Que modelo de concorrência é mais adequado e porquê?
**Um único CSP:** `spawn` + `chan` + `select`, com isolamento por cópia (a garantia que já
existe), executado em **M:N com work-stealing**. Acrescenta **concorrência estruturada**
(`task.scope`, `spawn` com handle, primeiro erro cancela as irmãs), timers e cancelamento, e um
**modo determinista explícito** (`AYIZE_PROCS=1`, por defeito nos testes). Preserva as garantias
fortes (sem data races, deadlock global detectado, erros explícitos), elimina a segunda
superfície e ataca o maior défice medido (10k tarefas: 10,9 s contra 12 ms no Go).

### 10. Que capacidades são incompatíveis entre si?
- Ownership × tipagem gradual e REPL.
- Paralelismo × determinismo, resolvido com o modo explícito.
- `async` × CSP.
- Traits × contratos.
- Imutabilidade profunda × idioma `xs.push` em `let`.
- Zero dependências × AOT com `cc`, resolvido com doc + `doctor` ou LLD embebido.

Detalhe em [GAP §5](AYIZE_RUST_GO_GAP_ANALYSIS.md#5-incompatibilidades-identificadas).

### 11. Qual o custo estimado das alterações?
**≈ 72–133 semanas-pessoa** no conjunto das Fases 0.5–7 (estimativa de ordem de grandeza, sem
histórico de velocidade). Até aos critérios mínimos de produção (Fases 0.5–4): ≈ 44–83 sp.
Detalhe por fase no [roadmap](AYIZE_IMPLEMENTATION_ROADMAP.md).

### 12. Que funcionalidades apresentam maior risco?
1. Escalonador M:N: migração de tarefas com `Rc` não-`Send` e preservação do determinismo.
2. Colector de ciclos: regressão de tempo e pausas.
3. Typeck a sério: falsos positivos em programas válidos.
4. Distribuição do AOT: tamanho do binário de 11 para 53 MB e dependência de linker.
5. FFI: introduz `unsafe` na fronteira do utilizador.

### 13. Onde pode o Ayize apresentar diferenciação?
- IA como linguagem.
- Erros nunca silenciosos, incluindo em concorrência e aritmética.
- Determinismo reprodutível.
- Concorrência sem data races e sem borrow checker.
- Do REPL ao binário nativo com uma semântica.

Ver o [relatório](AYIZE_DIFFERENTIATION_REPORT.md).

### 14. Onde já apresenta vantagens comprovadas?
- **Paridade** com Rust no AOT escalar (0,99–1,30×), com overflow verificado.
- Código ML idiomático mais rápido do que o código ingénuo em Rust/Go (`tensor` 12,7 ms contra
  20 e 50 ms). É assimétrico e assim declarado.
- Deadlock e uso incorrecto de canais como erros com código.
- Escalonamento determinista.

**Nenhuma superioridade geral sobre Rust ou Go foi demonstrada.**

### 15. Que requisitos faltam para utilização em produção?
- Zero falhas silenciosas e zero aborts.
- Sem fugas (colector de ciclos + RAII).
- Escalonador escalável.
- Fuzzing dos parsers.
- Criptografia auditada.
- CI multiplataforma bloqueante.
- AOT distribuível e reprodutível.
- Política de compatibilidade + spec normativa.
- Um serviço de referência com latências de cauda medidas.

Ver a [prontidão](AYIZE_PRODUCTION_READINESS.md).

### 16. Qual deve ser a sequência de implementação?
0.5 (honestidade e invariantes) → em paralelo 1 (spec + typeck), 2a (memória) e 2b (AOT
distribuível) → 3 (concorrência e runtime) → 4 (stdlib e rede) com 5 (DX/LSP, que começa
depois do T2) → 6 (portabilidade e FFI) → 7 (desempenho e produção).

### 17. Que componentes devem permanecer inalterados?
- O interpretador como referência normativa (AEP-5).
- O CSP e o isolamento por cópia.
- `Result` + `?` e os códigos E0xxx.
- Os contratos estruturais.
- O formatter canónico.
- Os pacotes git descentralizados.
- O determinismo como invariante.
- A stdlib ML com gradcheck.
- O LLVM no release.
- O Rust como única linguagem de implementação.

---

## Tabela final

| Capacidade | Rust | Go | Ayize actual | Ayize proposto | Evidência | Custo (sp, est.) | Risco |
|---|---|---|---|---|---|---|---|
| Segurança de memória | ownership | GC | sem UB; **fugas por ciclos** | RC + colector + RAII | [memória](evidence/audit-memory.md) | 6–12 | Médio |
| Concorrência | threads + `Send`/async | goroutines M:N | CSP isolado, OS-thread serializada, O(n²) | CSP M:N estruturado + modo determinista | [concorrência](evidence/audit-concurrency.md) | 12–24 | **Alto** |
| Tipos | estáticos fortes | estáticos | gradual, na prática dinâmico | propagação local, exaustividade, genéricos com contratos | [front-end](evidence/audit-frontend.md) | 10–18 (com spec) | Médio |
| Abstracção | traits | interfaces estruturais | contratos estruturais | manter | idem | — | Baixo |
| Erros | `Result` | `error` | `Result` + `?` | tipar; `catch_unwind` | idem | 1–2 | Baixo |
| Backend | LLVM | próprio | LLVM, subset, não distribuível | LLVM distribuível, reprodutível, DWARF | [compilador](evidence/audit-compiler.md) | 5–9 | Médio |
| Desempenho do interpretador | — | — | 77–239× abaixo de Rust; 3,6–15× abaixo do CPython | slots → avaliador MIR/bytecode (protótipo) | [resultados](AYIZE_BENCHMARK_RESULTS.md) | 6–12 (parte da Fase 7) | Médio |
| Stdlib de sistema | mínima + crates | ampla | forte em ML; criptografia à mão; sem DNS/timers/tracing | RustCrypto, getrandom, timers, DNS, tracing | [toolchain](evidence/audit-toolchain.md) | 8–14 | Baixo |
| Toolchain / LSP | Cargo + RA | go tool + gopls | 18 comandos; LSP parcial | LSP completo, doctor, MVS | idem | 8–14 | Baixo |
| Portabilidade | muitos alvos | muitos alvos | Linux x86_64 (CI), macOS (manual) | Tier 1/2/3 com CI | idem | 4–8 | Médio |
| FFI | C ABI | cgo | nenhum | módulo `ffi` sobre C ABI | [compilador](evidence/audit-compiler.md) | 4–8 | Alto |
| Estabilidade | editions | Go 1 compat | nenhuma | editions efectivas + política | [toolchain](evidence/audit-toolchain.md) | 1–2 | Baixo |
| Observabilidade | externa | pprof/trace | nenhuma | profile, trace, `mem.stats` | — | 3–6 | Baixo |
| Doc honesta | — | — | 9 divergências (D1–D9) | corrigidas + verificação na CI | [auditoria §3](AYIZE_CURRENT_STATE_AUDIT.md) | 1–2 | Baixo |

## Fontes externas consultadas (por memória técnica, não por consulta em linha nesta sessão)

As referências de comportamento do Rust e do Go nas matrizes vêm do conhecimento das
especificações oficiais nas versões usadas nos benchmarks: rustc 1.100.1 (2026-11-25), edição
2024; go1.27.5. São elas a Rust Reference, o Rust Book, o Nomicon, o rustc-dev-guide, a Go spec,
o Go memory model e o Go GC guide. O algoritmo de recolha de ciclos citado é o de Bacon e Rajan
("Concurrent Cycle Collection in Reference Counted Systems", ECOOP 2001), na família usada pelo
CPython. **Nenhuma página foi consultada em linha durante esta auditoria**; as afirmações sobre
Rust e Go devem ser verificadas contra as fontes listadas no pedido (§23) antes de os ADRs
passarem a Aceites.
