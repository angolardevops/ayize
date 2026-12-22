# Auditoria do estado actual da Ayize

> **Data:** 2026-12-21 · **Commits analisados:** `ac0fbf7` (front-end, memória, toolchain) e
> `bf392ab` (compilador, concorrência; difere de `ac0fbf7` só em `ayize-compiler/src/llvm.rs`,
> +26/−6) · **Binário instalado:** `~/.ayize/bin/ayize` 0.51.0, sem a feature `jit` · **Build JIT
> local:** `cargo build --release -p ayize-cli --features jit` a partir de `bf392ab`, LLVM 18.1.8.
>
> Regra aplicada: uma capacidade só é IMPLEMENTED com código **e** execução verificada. A
> documentação foi tratada como hipótese a verificar, nunca como evidência.
>
> **Evidência detalhada** (ficheiro, símbolo, linhas, programas-sonda e saídas):
> [front-end](evidence/audit-frontend.md) · [memória](evidence/audit-memory.md) ·
> [concorrência](evidence/audit-concurrency.md) e as [sondas](evidence/conc-probes/) ·
> [compilador](evidence/audit-compiler.md) · [toolchain, stdlib, CI](evidence/audit-toolchain.md) ·
> [benchmarks](AYIZE_BENCHMARK_RESULTS.md)

---

## 1. O que a Ayize é hoje

**Uma linguagem híbrida, com tipagem gradual, gestão de memória por contagem de referências e
três tiers de execução sobre uma semântica normativa única:**

| Tier | Comando | Estado | Evidência |
|---|---|---|---|
| Interpretador *tree-walking* (**referência normativa**) | `ayize run` | IMPLEMENTED; é o único tier no binário distribuído | `ayize-interp` (18,6 kLOC); conformance 44/44 |
| JIT LLVM (subset) | `ayize run --jit` | EXPERIMENTAL. Funciona em `bf392ab`; antes dava SIGSEGV em release com thin-LTO | `llvm.rs:2716-2724`; corrida desta auditoria |
| AOT LLVM (subset) | `ayize build --native` | EXPERIMENTAL e **não distribuível**: exige `--features jit`, LLVM 18, `cc` e as staticlibs do `target/` do checkout | `native_link.rs:35, 255-267` |
| Bundle self-contained | `ayize build` | IMPLEMENTED: o runtime interpretador com o programa embebido | `ayize-cli/src/pkg/payload.rs` |

Não é baseada em bytecode. Não tem GC de rastreio. Não tem ownership. Não é uma linguagem de
sistemas: não há FFI para o utilizador, `unsafe` na linguagem, nem execução sem stdlib.

A identidade declarada no [ADR-0001](../adr/0001-ambito-e-declaracao.md) é *"linguagem para
escrever, treinar, afinar e servir modelos de linguagem: legível como Python, segura como Rust,
concorrente como Go"*. Esta auditoria avalia o projecto **contra essa identidade**, e usa Rust e
Go como matrizes de referência, não como alvos a copiar.

## 2. Inventário por componente

### 2.1 Bootstrap, organização e processo

| Componente | Estado | Evidência |
|---|---|---|
| Linguagem de implementação | Rust 100 % (MSRV 1.96.0, `rust-toolchain.toml`) | `ayize-lang/Cargo.toml` |
| Tamanho (`src/`, inclui testes inline) | ≈ 108 kLOC Rust; a stdlib tem 48 kLOC, o interp 18,6, o compiler 12,6 | `find … \| wc -l` (esta auditoria) |
| Crates | 14 (lexer, parser, sema, typeck, interp, stdlib, hal, compiler, driver, lsp, rt, rt-std, runtime, cli) | `ayize-lang/crates/` |
| `ayize-runtime` | Didáctico, do tutor; **não é usado** pela CLI | `ayize-runtime/src/lib.rs:1-6` |
| Self-hosting (`compiler/lexer.az`, `parser.az`) | Abandonado: nenhum dos dois passa em `ayize check` | auditoria do front-end |
| Governação | AEPs (28; os 19–25 em Draft), ADRs 0001–0011 (todos Propostos) | `docs/aep/`, `docs/adr/` |
| Branches activas | `main`, `fix/spans-interpolacao`, `fix/e0531-mensagem-captura`, `docs/spm-llama1`, `perf/sched-acordar-dirigido` (trabalho em curso no `sched.rs`, não avaliado) | `git branch -a`, `git worktree list` |
| Total de commits | 530 | `git log --oneline \| wc -l` |

### 2.2 Front-end

| Componente | Estado | Evidência-chave |
|---|---|---|
| Lexer | IMPLEMENTED: `logos` (DFA), 39 keywords | `ayize-lexer/src/token.rs:64, 72-133` |
| Parser | IMPLEMENTED: Pratt nas expressões, descida recursiva nas instruções | `ayize-parser/src/expr.rs:59, 135`; `stmt.rs` |
| AST | IMPLEMENTED (716 linhas) | `ayize-parser/src/ast.rs` |
| HIR | MISSING. Sema e typeck correm sobre o AST | — |
| Análise semântica | IMPLEMENTED: nomes, retornos, contratos, lints, dead code | `ayize-driver/src/lib.rs:54-115` |
| Type checker | PARTIAL: gradual, mas identificadores e chamadas ficam `Ty::Dyn`, por isso só apanha erros entre literais e anotações | `ayize-typeck/src/program.rs:1-67` |
| Especificação formal | DOCUMENTED_ONLY e **desactualizada** (descreve 0.1.x; lista keywords removidas e construções que o parser rejeita) | `docs/SPEC.md:11` |
| Bug: instruções de topo descartadas em silêncio quando há `fn main` | **BROKEN** | `ayize-parser/src/stmt.rs:491-532` |
| Bug: `import a.b` liga só `a` | **BROKEN** | `ast.rs:631` |

### 2.3 Middle/back-end

| Componente | Estado | Evidência-chave |
|---|---|---|
| MIR tipada (CFG + SSA) | IMPLEMENTED | `ayize-compiler/src/mir.rs` (1477 linhas) |
| Lowering AST→MIR | IMPLEMENTED (subset). Faz parse e inferência **próprios**; não usa o resultado do typeck | `lower.rs:570`; `ayize-cli/src/main.rs:1348-1365` |
| `ir.rs` | Demo aritmética; a `docs/ARCHITECTURE.md` apresenta-a, por engano, como a IR do pipeline | `ir.rs` (79 linhas) |
| Optimizações próprias | MISSING. Só `default<O2>` do LLVM | `llvm.rs:2724, 2852` |
| Codegen LLVM | IMPLEMENTED (inkwell 0.5, LLVM 18) | `llvm.rs` (4570 linhas) |
| Linker | Depende de `cc` no sistema em tempo de build | `native_link.rs:35` |
| Debug info (DWARF) | MISSING | `dwarfdump` vazio |
| Cross-compilation / WASM | MISSING | `get_default_triple()` apenas |
| Builds reprodutíveis | NÃO: dois builds do mesmo ficheiro dão hashes diferentes | auditoria do compilador |
| Cache / incremental | MISSING | — |

### 2.4 Runtime

| Componente | Estado | Evidência-chave |
|---|---|---|
| Memória (interpretador) | `Rc<RefCell<…>>`, **sem colector de ciclos**: ciclos fogem, incluindo o idiomático `let f = fn…` num laço | `ayize-interp/src/value.rs:337`, `env.rs:8` |
| Memória (AOT) | Refcount não atómico com `AyHeader` e release iterativo; estável em 4M iterações | `ayize-rt/src/lib.rs:8-83, 3060` |
| Scheduler `spawn` | Uma OS-thread por tarefa, serializada por token global; yield cooperativo a cada 1024 ticks; **custo O(n²)** com tarefas vivas | `sched.rs:1-7, 442, 503-540` |
| `spawn go` / `parallel.map` | Paralelismo real 1:1 (sem pool) e `thread::scope` | `parallel.rs:149-178, 529-574` |
| Concorrência no AOT | MISSING (`lower.rs:1443-1446` → `poison`) | — |
| I/O reactor / timers | MISSING. A I/O bloqueante larga o token (`conc::blocking`) | `conc.rs:68-98` |
| Captura de pânicos | Interpretador IMPLEMENTED (`thread::join` → `[E0500]`: `ayize-driver` `on_big_stack`, `FinishGuard` em `sched.rs`, workers do `parallel.map`); AOT MISSING (SIGABRT) (corrigido a 2026-12-22: a evidência original só procurou `catch_unwind` e não viu a fronteira por `thread::join`) | `ayize-driver/src/lib.rs:23-44`, `sched.rs:300-318` |
| Guarda de recursão | Interpretador: E0522 aos 10 000 níveis. AOT: **SIGSEGV** | `eval.rs:1579`; sonda `no5.az` |
| Limites / estatísticas de memória | MISSING | — |

### 2.5 Toolchain, stdlib, qualidade

| Componente | Estado | Evidência-chave |
|---|---|---|
| CLI | 18 subcomandos (new, add, run, check, fmt, fix, test, serve, completions, repl, build, install, update, tree, publish, bench, lint, doc) | `ayize --help` |
| Package manager | IMPLEMENTED (git/path, lockfile com SHA, semver `^`), sem registo nem checksums. Workspaces e `edition` parseados mas **ignorados** | `ayize-cli/src/pkg/` |
| Formatter | IMPLEMENTED, idempotente | `ayize fmt` corrido 2× |
| LSP | PARTIAL: diagnósticos, completion, code actions. Sem hover, goto-def, rename | `ayize-lsp/src/main.rs:371-449` |
| Depurador / DAP | MISSING | — |
| Stdlib | 61 módulos registados, fortemente orientados a ML/dados. TLS via rustls. **Hashes criptográficos escritos à mão**. CSPRNG só via `/dev/urandom` | `modules.rs:18-27`, `hash.rs`, `crypto.rs:18` |
| Testes | `cargo test --workspace`: **1287 passaram, 0 falharam** (37 binários de teste, 55 s); `gradcheck`: **25 passaram**; conformance: **ok**; `clippy -D warnings`: limpo | corrida desta auditoria |
| Fuzzing | Smoke artesanal (13 testes LCG); sem cargo-fuzz nem corpus | auditoria da toolchain |
| CI | Só ubuntu x86_64. `jit-equiv` com `continue-on-error`. O `ayize-lang/.github/workflows/ci.yml` aninhado **nunca corre** | `.github/workflows/ci.yml` |
| Plataformas | Linux x86_64 (CI), macOS ARM64 (local). Windows não testado e com CSPRNG partido. RISC-V/WASM ausentes | auditoria da toolchain |

## 3. Divergências documentação ↔ código encontradas

O invariante 5 (*doc honesta*) torna estes achados prioritários. Nenhum foi corrigido nesta
fase, conforme as restrições do pedido.

| # | Documento | Afirmação | Realidade |
|---|---|---|---|
| D1 | `docs/CONCURRENCY.md` | `spawn go` é "paralelismo real M:N" | 1:1 (`parallel.rs:538`) |
| D2 | `docs/SPEC.md` | "spec 1.0 … série 0.1.x", tuple patterns, operador `is` | A linguagem é v0.3; o parser rejeita os dois |
| D3 | `docs/ARCHITECTURE.md` | "ayize-compiler → IR mínimo (sem backend LLVM)"; `typeck → ir.rs` | Há backend LLVM; a IR é `mir.rs` e não recebe nada do typeck |
| D4 | `docs/ERRORS.md` | catálogo de erros | 22 códigos em uso não documentados; E0308 documentado e inexistente |
| D5 | mensagens do `build --native` | "closures/Result não suportados", "`parallel.map` fica em fallback" | compilam |
| D6 | `docs/LANGUAGE.md:79` | `let` é imutável | Reatribuir dá só aviso W0017; mutar campos e índices é livre |
| D7 | `ast.rs:378` (comentário) | "sem null solto" | `nil` é um valor livre |
| D8 | `ayize-lang/.github/workflows/ci.yml` | jobs MSRV, mir-equiv, release | ficheiro inerte |
| D9 | AGENTS.md | 24 testes `gradcheck_*` | O filtro `-- gradcheck` casou e passou 25 testes; o grep por `fn gradcheck_` encontrou 22. A diferença não foi investigada |

## 4. Defeitos encontrados (candidatos a issues; nenhum corrigido)

| ID | Severidade | Defeito | Evidência |
|---|---|---|---|
| B1 | Alta | Fuga de memória com closures ligadas por `let` (≈ 1,1 KB/iteração) e com qualquer ciclo | [memória](evidence/audit-memory.md) |
| B2 | Alta | Escalonador O(n²) com tarefas vivas (1000 tarefas: 85 s de sys) | [concorrência](evidence/audit-concurrency.md) |
| B3 | Alta | AOT: recursão infinita dá SIGSEGV ou pendura | sonda `no5.az` |
| B4 | Alta | Instruções de topo descartadas em silêncio quando há `fn main` | `stmt.rs:491-532` |
| B5 | Média | Sockets sem fecho automático (fuga de fds) | `net.rs:15-29` |
| B6 | Média | **Só no AOT:** um pânico do runtime aborta o binário nativo com SIGABRT. No interpretador já é convertido em `[E0500]` (corrigido a 2026-12-22: a evidência original só procurou `catch_unwind` e não viu a fronteira por `thread::join`) | funções `extern "C"` do `ayize-rt` sem fronteira |
| B7 | Média | Erro numa filha `spawn` perde-se se a main sair primeiro (exit 0) | sonda `childerr.az` |
| B8 | Média | `import a.b` liga o nome errado | `ast.rs:631` |
| B9 | Média | Exaustividade de `match` só verificada em runtime; variante inexistente aceite | E0547 |
| B10 | Média | Fairness: tarefas de id alto em fome | `sched.rs:793-799` |
| B11 | Baixa | `@annotations` desconhecidas aceites sem efeito | `stmt.rs:584-596` |
| B12 | Baixa | CSPRNG falha em Windows | `crypto.rs:18` |
| B13 | Baixa | AOT não reprodutível; staticlibs procuradas no `target/` | `native_link.rs:255-267` |
| B14 | Baixa | Suites JIT/AOT saltam em silêncio sem a feature (falso-verde) | `aot_native.rs`, `jit_equivalence.rs` |

## 5. Pontos fortes verificados (a preservar)

- **Erros como valores de ponta a ponta:** overflow, índices e divisão por zero verificados no
  interpretador e no AOT. Send e close em canal fechado dão E0572/E0565. Deadlock detectado
  (E0576). `defer` corre também no caminho de erro.
- **Determinismo:** o escalonador produziu o mesmo hash em 3 execuções. Seeds explícitas.
- **Isolamento de memória entre tarefas:** os valores atravessam canais e `spawn` por cópia.
  Não há estado mutável partilhado observável em `.az`, logo não há data races no código do
  utilizador.
- **AOT com paridade Rust/Go** no código escalar (0,99–1,30× do Rust).
- **Qualidade de engenharia:** 1287 testes, gradcheck, conformance diferencial, clippy limpo,
  cargo-deny, TLS com rustls, guarda SSRF.
- **Diagnósticos:** formato consistente `[E0xxx]` com caret, hint e i18n PT/EN.
- **Toolchain única** (fmt, lint, test, doc, LSP, pacotes git, `install` estilo `go install`).
