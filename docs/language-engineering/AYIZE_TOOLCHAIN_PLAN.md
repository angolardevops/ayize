# Plano da toolchain e da experiência de desenvolvimento

> **Data:** 2026-12-21 · **Commit:** `bf392ab` · **Base:** [auditoria](AYIZE_CURRENT_STATE_AUDIT.md),
> [evidência: toolchain](evidence/audit-toolchain.md), [evidência: compilador](evidence/audit-compiler.md),
> [GAP analysis](AYIZE_RUST_GO_GAP_ANALYSIS.md) · **ADRs:** [LE-011 (pacotes)](adr/LE-011-gestor-de-pacotes.md),
> [LE-017 (DX)](adr/LE-017-developer-experience.md) · **Estado:** Proposta.
>
> As estimativas de esforço são **estimativas** em pessoa-semana (p-s), dadas como intervalo, para
> uma pessoa que conheça a codebase. Não foram validadas.

## 1. Princípio

A toolchain da Ayize já é das partes mais completas do projecto: 18 subcomandos, formatter
idempotente, lint, testes, doc, pacotes git e `install` ao estilo `go install`. A regra deste
plano é **não duplicar comandos**: só se acrescenta um subcomando quando nenhum dos existentes
o pode absorver com uma flag.

## 2. A lista desejada contra os 18 subcomandos reais

Subcomandos reais (`ayize --help`): `new`, `add`, `run`, `check`, `fmt`, `fix`, `test`,
`serve`, `completions`, `repl`, `build`, `install`, `update`, `tree`, `publish`, `bench`,
`lint`, `doc`.

| Desejado | Hoje | Decisão | Justificação | Esforço | Prio |
|---|---|---|---|---|---|
| `new` | IMPLEMENTED (`new <n> [--lib]`) | Manter | | — | — |
| `init` | **Feito** (AEP-0068): `ayize new .` | **Fundir:** `ayize new .` inicializa no directório actual | Um comando a menos, como `cargo init` vs `cargo new` sem a duplicação | 0,5 p-s | P3 |
| `build` | PARTIAL: bundle; `--native` exige `--features jit` | **Melhorar:** AOT distribuível ([compilador](AYIZE_COMPILER_ARCHITECTURE.md)); perfis `--profile dev\|release` só quando houver perfis reais | O AOT existe mas não chega aos utilizadores | ver LE-007 | P1 |
| `run` | IMPLEMENTED (`--jit` com fallback) | Manter; acrescentar `--profile`/`--trace` (ver `profile`/`trace`) | | — | — |
| `check` | IMPLEMENTED | Manter | | — | — |
| `test` | IMPLEMENTED; não corre `main()` e descobre `src/` e `tests/` (AEP-0067) | **Feito** | Efeito lateral inesperado; o `go test` não corre `main` | 0,5 p-s | **P1** |
| `bench` | PARTIAL (1000 iterações fixas) | **Melhorar** (§5) | | 1–2 p-s | P2 |
| `fuzz` | Módulo `.az` sem subcomando, sem shrinking | **Não acrescentar subcomando:** `ayize test` já corre os casos `fuzz`; acrescentar shrinking e `--fuzz-time` | Evita um comando duplicado | 1–2 p-s | P2 |
| `fmt` | IMPLEMENTED, idempotente | Manter | | — | — |
| `lint` | IMPLEMENTED | Manter | | — | — |
| `vet` | — | **Rejeitar:** é o `lint` | Duplicado | — | — |
| `doc` | IMPLEMENTED (+ `serve doc\|dev`) | Manter | | — | — |
| `add` | IMPLEMENTED (path, git tag, rev) | Manter | | — | — |
| `remove` | **Feito** (AEP-0068) | **Acrescentar** | Completa o ciclo `add`/`update`; editar o TOML à mão é propenso a erros | 0,5 p-s | P2 |
| `update` | IMPLEMENTED | Manter | | — | — |
| `publish` | PARTIAL (tag git anotada, `--push`) | Manter o modelo Go (sem registo) | §3 | — | — |
| `audit` | MISSING | **DEFER** | Precisa de uma base de advisories para pacotes `.az`, que não existe | — | P3 |
| `profile` | MISSING | **Flag, não comando:** `ayize run --profile out.folded` (amostragem de pilha `.az`; formatos folded/pprof) | O que se perfila é uma execução | 2–4 p-s | P2 |
| `trace` | MISSING | **Flag:** `ayize run --trace out.json` (eventos do escalonador: spawn, bloqueio, troca de token, canal; formato Chrome/Perfetto) | idem | 2–3 p-s | P2 |
| `debug` | MISSING | **DEFER** (§4.2) | | — | P3 |
| `clean` | **Feito** (AEP-0068); não toca na cache | **Acrescentar** (mínimo): remove `./build/` e a cache de git do projecto | Barato e esperado | 0,2 p-s | P3 |
| `version` | Só `--version` | **Fundir em `doctor`** | Um `version` que só imprime a versão duplica `--version` | — | — |
| `doctor` | MISSING | **Acrescentar:** versão; features compiladas (`jit`, `gpu`, `sql`); LLVM disponível; `cc` no PATH; staticlibs do runtime encontradas e compatíveis (`ABI_STAMP`); backends GPU detectados | Hoje o `build --native` falha com mensagens que obrigam o utilizador a adivinhar (`requires the 'jit' feature`, `C linker 'cc' not found`) | 1–2 p-s | **P1** |
| (extras) `fix`, `tree`, `install`, `repl`, `completions`, `serve` | IMPLEMENTED | Manter | | — | — |

Resultado: **+3 subcomandos** (`remove`, `clean`, `doctor`) e **+2 flags** (`--profile`,
`--trace`). Não entram `init`, `vet`, `version`, `fuzz` nem `audit` como comandos.

## 3. Gestor de pacotes

Estado: [evidência](evidence/audit-toolchain.md#gestor-de-pacotes-ayize-clisrcpkg-1544-loc).
Modelo descentralizado ao estilo Go (git/path), lockfile com SHA de commit, semver só `^`.

| Item | Hoje | Decisão | Prio |
|---|---|---|---|
| Registo central | MISSING (por desenho) | **REJECT por agora.** Mantém-se o modelo Go. Reavaliar quando houver ≥ 50 pacotes públicos | — |
| Resolução de versões | **Feito** ([AEP-0067](../aep/AEP-0067.md)): MVS | **ADAPT:** Minimal Version Selection. É determinista, simples e não precisa de SAT, alinhada com o invariante 2 | P2 |
| Semver | `^` apenas (`semver.rs:60`) | **Feito** ([AEP-0067](../aep/AEP-0067.md)): só versões mínimas, sem operadores | — |
| Verificação de conteúdo | Lock só com SHA de commit | **ADOPT:** hash do conteúdo da árvore no `Ayize.lock` (análogo ao `go.sum`); erro se não bater | P2 |
| Offline | Feito: `--offline` e `--locked` (AEP-0068 §3) | **ADOPT:** `--offline` falha com um erro claro em vez de tentar a rede | P3 |
| Workspaces | **BROKEN:** `[workspace] members` parseado e ignorado (`manifest.rs:118`) | **P0:** dar erro se a secção for usada ("não suportado"). Implementação real (≈ `go.work`) em P2 | P0 / P2 |
| `edition` | Parseado, nunca lido (`manifest.rs:132`) | Ligar à política de compatibilidade da [LE-015](adr/LE-015-compatibilidade-retroactiva.md) | P1 |
| Dependência de `git` no sistema | `require_git` (`git.rs:44`) | Manter (o `go get` também precisa de git), mas reportado no `doctor` | — |
| Assinatura de pacotes | MISSING | **DEFER** (tags git assinadas como primeiro passo, sem infra nova) | P3 |
| SBOM | MISSING | **DEFER:** gerar CycloneDX a partir do `Ayize.lock` mais o `Cargo.lock` do binário | P3 |
| `audit` | MISSING | **DEFER** (§2) | P3 |

## 4. IDE: LSP e depuração

### 4.1 LSP (`ayize-lsp`, JSON-RPC artesanal, 1292 LOC)

Hoje: diagnósticos (sync completo), completion e code actions (`main.rs:371-449`).

| Ordem | Capacidade | Pré-requisito | Esforço | Prio |
|---|---|---|---|---|
| 1 | `textDocument/formatting` | Chamar o formatter existente | 0,5 p-s | P2 |
| 2 | `documentSymbol` | AST com spans (existe) | 0,5–1 p-s | P2 |
| 3 | `definition` | Resolver com tabela de definições por span. Hoje o resolver não a expõe (UNKNOWN quanto ao custo exacto) | 1–2 p-s | P2 |
| 4 | `hover` (tipo e doc) | Typeck que propague tipos de locais ([tipos](AYIZE_TYPE_SYSTEM_DESIGN.md)); sem isso o hover mostra quase sempre `dyn` | 1 p-s depois do typeck | P2 |
| 5 | `references` e `rename` | Item 3, mais índice inverso; rename entre ficheiros exige o grafo de imports | 2–3 p-s | P2 |
| 6 | `signatureHelp` | Item 3 | 0,5 p-s | P3 |
| 7 | Sync incremental | Só se a latência medida com ficheiros grandes o justificar (UNKNOWN) | 1 p-s | P3 |

### 4.2 Depurador / DAP

**DEFER.** Hipótese, não verificada: num interpretador *tree-walking*, *stepping* ao nível da
fonte `.az` é barato (um gancho antes de cada `Stmt`, com spans já disponíveis). Pré-requisitos:
o gancho no avaliador com custo zero quando desligado (medir com a [suite de benchmarks](AYIZE_BENCHMARK_METHODOLOGY.md))
e uma API de inspecção de scopes. O AOT só terá depuração ao nível da fonte depois de emitir
DWARF ([compilador](AYIZE_COMPILER_ARCHITECTURE.md)).

### 4.3 Sugestões e correcções automáticas

- `ayize fix` já existe (migra `type` → `struct` + `impl` preservando spans). É o veículo certo
  para todas as migrações futuras (W0017 → erro, keywords deprecadas do ADR-0011).
- **Did-you-mean** para E0425 (nome desconhecido): distância de edição sobre os nomes em scope.
  Hoje `retrun` dá E0425 simples ([front-end](evidence/audit-frontend.md)). 0,5–1 p-s, P1.
- Corrigir o hint de E0431, que diz "warning" quando é erro. P1, trivial.
- Spans em falta (W0010, E0560). P2.

## 5. Testes, benchmarks e fuzzing

| Item | Hoje | Proposta | Prio |
|---|---|---|---|
| `ayize test` corre `main()` | corrigido (AEP-0067) | **Feito** (`tests/test_runner.rs`) | P1 |
| `ayize bench` | 1000 iterações fixas, um ns/iter | Calibração ao estilo `testing.B` (aumentar N até ≥ 1 s), mediana, CV, `--count`, saída JSON compatível com `bench train` | P2 |
| Fuzz `.az` | sem shrinking, seed fixa | Shrinking para listas, strings e inteiros; seed impressa na falha; `--fuzz-time` | P2 |
| Fuzz Rust | 13 testes LCG artesanais | `cargo-fuzz` nos parsers não confiáveis ([segurança](AYIZE_SECURITY_MODEL.md#6-fuzzing)) | P1 |
| Testes negativos | dispersos | Directório `conformance-neg/` ([segurança](AYIZE_SECURITY_MODEL.md#5-plano-de-testes-negativos)) | P1 |
| Suites que saltam em silêncio | `aot_native.rs` e `jit_equivalence.rs` passam "ok" sem a feature `jit` | Marcar com `#[ignore]` e uma razão, ou falhar quando `AYIZE_REQUIRE_JIT=1` (definido na CI) | **P0** (falso verde) |
| Conformance dependente de features | `45-linalg-gpu-threshold` muda com as features do binário | Tornar o `.out` independente (fixar o limiar no teste) ou separá-lo numa suite por feature | P1 |
| Numeração da conformance | lacunas e dois ficheiros "46" | Renumerar sem mudar o conteúdo | P3 |

## 6. CI

Estado: [evidência](evidence/audit-toolchain.md#ci). Hoje só corre em ubuntu x86_64.

| # | Acção | Porquê | Prio |
|---|---|---|---|
| C1 | Remover ou mover o `ayize-lang/.github/workflows/ci.yml` aninhado (inerte), portando para a raiz os jobs que valham a pena (MSRV, release) | Nunca corre e contém `-- gradient`, que é um falso verde | P0 |
| C2 | `jit-equiv` e `clippy-jit` a bloquear (tirar `continue-on-error: true`) | O segfault do JIT com thin-LTO (corrigido em `bf392ab`) não foi apanhado | P1 |
| C3 | Job `aot_native` (com LLVM 18) | Não existe | P1 |
| C4 | Runner macOS ARM64: testes, conformance, jit-equiv | É a plataforma de desenvolvimento e não tem CI | P1 |
| C5 | Verificar `LLVM_SYS_181_PREFIX` vs `LLVM_SYS_180_PREFIX` (o `llvm-sys 180` lê a segunda) | Possível desalinhamento, **não verificado** | P1 |
| C6 | Contagem mínima de testes no `gradcheck` (falhar se forem 0) | Protege contra a armadilha do filtro do AGENTS.md (invariante 4) | P1 |
| C7 | `cargo fmt --check` a bloquear (hoje só avisa) | Coerência com o `ayize fmt` canónico | P3 |
| C8 | Runner Windows (build + conformance) | Só depois do S4 do [plano da stdlib](AYIZE_STANDARD_LIBRARY_PLAN.md) (CSPRNG) | P2 |
| C9 | Benchmarks em hardware dedicado, por release, sem gate até haver histórico | [Metodologia](AYIZE_BENCHMARK_METHODOLOGY.md) §6 | P2 |
| C10 | Miri nos crates sem FFI que usem `unsafe` (rt) e sanitizers (ASan) nos testes do rt | Os 133 `unsafe` do rt são a fronteira mais densa | P2 |

## 7. Ordem e esforço

| Fase | Conteúdo | Estimativa |
|---|---|---|
| T0 (P0) | C1, suites com falso verde, erro em `[workspace]` | 0,5–1 p-s |
| T1 (P1) | `doctor`, `test` sem `main`, did-you-mean, C2–C6, cargo-fuzz nos parsers, `conformance-neg/` | 4–7 p-s |
| T2 (P2) | LSP 1–5, `bench` com estatística, fuzz com shrinking, `remove`, MVS e hash no lock, `--profile`, `--trace`, C8–C10 | 12–20 p-s |
| T3 (P3) | `new .`, `clean`, `--offline`, signatureHelp, sync incremental, SBOM, assinatura, DAP | por decidir |

## 8. Critérios de aceitação

- `ayize doctor` numa máquina sem LLVM nem `cc` diz exactamente o que falta para `build --native`.
- `ayize test` num ficheiro com `main()` que imprime não mostra essa saída.
- `cargo test --workspace` na CI falha se um teste diferencial JIT/AOT for saltado com `AYIZE_REQUIRE_JIT=1`.
- LSP: goto-def e rename verificados por testes de integração JSON-RPC no `ayize-lsp`.
- `ayize bench` reporta mediana e CV; duas corridas seguidas no mesmo hardware ficam dentro de 3 × CV.
