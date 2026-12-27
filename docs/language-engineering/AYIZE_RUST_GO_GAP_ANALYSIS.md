# GAP analysis — Ayize face ao Rust e ao Go

> **Data:** 2026-12-21 · **Base:** [auditoria do estado actual](AYIZE_CURRENT_STATE_AUDIT.md) e
> os relatórios em [`evidence/`](evidence/). Referências: Rust Reference e Book (edição 2024,
> rustc 1.100), Go spec e memory model (go1.27). As decisões são **propostas** para o Steering
> Committee, não decisões tomadas.
>
> **Actualizado a 2026-12-25** (commit `5e3d94fc`), só em dois pontos: genéricos (R13, G23) e
> desempenho do interpretador face ao CPython (§4.5). O resto continua a ser o retrato de 2026-12-21.

## 0. Como ler

**Estado Ayize:** IMPLEMENTED · PARTIAL · EXPERIMENTAL · DOCUMENTED_ONLY · MISSING · BROKEN ·
UNKNOWN · NOT_APPLICABLE. **Decisão:** ADOPT (trazer como está) · ADAPT (trazer com outra forma)
· IMPROVE (já existe, melhorar) · REPLACE (substituir a abordagem actual) · DEFER (adiar com
condição) · REJECT (não trazer). **Prioridade:**

- **P0:** viola um invariante (sem falha silenciosa, doc honesta). Corrigir primeiro.
- **P1:** fundação da qual outras capacidades dependem.
- **P2:** valor alto, sem dependentes bloqueados.
- **P3:** oportunista ou condicionado.

**Critério de decisão (o filtro de identidade).** A Ayize declara-se *"legível como Python,
segura como Rust, concorrente como Go"*, para programas de ML e dados ([ADR-0001](../adr/0001-ambito-e-declaracao.md)).
Um mecanismo só entra se:

1. servir essa identidade;
2. passar o teste de Pike (*"não se exprime com o que já existe"*);
3. a garantia que dá não puder ser obtida por um mecanismo mais simples.

Por isso várias capacidades centrais do Rust (ownership, lifetimes, `no_std`) aparecem como
REJECT. Não por serem más, mas porque a Ayize já obtém a garantia relevante por outra via
(isolamento por cópia, contagem de referências) ou porque o caso de uso (sistemas embebidos)
não é o dela.

## 1. Matriz Rust (R01–R28)

| ID | Capacidade | Rust | Go | Ayize actual | Evidência | GAP | Decisão | Prio |
|---|---|---|---|---|---|---|---|---|
| R01 | Ownership | Estático, afim | — (GC) | MISSING | `value.rs:337`: semântica de referência partilhada | Total, mas a garantia de isolamento entre tarefas existe por cópia (R08) | **REJECT** na superfície; ver [modelo de memória](AYIZE_MEMORY_MODEL.md) | — |
| R02 | Borrowing | `&`/`&mut`, borrow checker | — | MISSING | — | Total | **REJECT** | — |
| R03 | Lifetimes | Anotadas/elididas | — | MISSING | — | Total | **REJECT** (sem referências, nada a validar) | — |
| R04 | Memory safety | Garantida em safe Rust | Garantida (GC + bounds), excepto races | IMPLEMENTED no `.az` (sem ponteiros; bounds, overflow, div0 verificados). Fugas por ciclos (B1) | E0502/E0521/E0501 no interp e no AOT | Fugas não são UB, mas violam a previsibilidade; o AOT faz SIGSEGV na recursão (B3) | **IMPROVE** (colector de ciclos + guarda de pilha) | P0 |
| R05 | Move semantics | Por defeito | — | MISSING. Envio para tarefas por **cópia profunda** (`SendValue`) | `sched.rs:95-115` | Cópia custa O(n) por mensagem | **ADAPT:** *move-on-send* transparente quando o valor é único (`strong_count == 1`), sem sintaxe nova | P2 |
| R06 | RAII | `Drop` determinístico | — (`defer`, finalizers) | PARTIAL. A memória é libertada deterministicamente pelo refcount; handles de rede **não** | `net.rs:15-29` (registo global) | Fuga de fds (B5) | **ADOPT** para handles: fecho no `Drop` do valor; `defer` continua a ser a forma explícita | P0 |
| R07 | Zero-cost abstractions | Sim (mono + inlining) | Parcial | AOT: paridade com Rust em código escalar. Interp: 77–239× mais lento | [resultados](AYIZE_BENCHMARK_RESULTS.md) §1 | O interpretador é a referência e é lento | **ADAPT:** "custo previsível", não "custo zero". Ver [compilador](AYIZE_COMPILER_ARCHITECTURE.md) | P2 |
| R08 | Prevenção de data races | `Send`/`Sync` estáticos | Detector dinâmico | IMPLEMENTED por **isolamento**: nada mutável é partilhado entre tarefas; violações dão E0558/E0571 em runtime | [concorrência](evidence/audit-concurrency.md) | A garantia é igual para `.az`, mas verificada em runtime | **IMPROVE:** verificação estática quando o tipo é conhecido (R27); mutex e atomics continuam **fora** da superfície (LE-005) | P2 |
| R09 | ADTs | `enum` com payload | — (interfaces) | IMPLEMENTED (dinâmico) | `ast.rs:684-700` | Tipos de payload não verificados | **IMPROVE** via typeck | P1 |
| R10 | Pattern matching | Completo (tuplos, structs, guards, ranges, `@`) | `switch` | PARTIAL: literais, `_`, binding, construtor | `ast.rs:457-468` | Sem tuplos (prometidos na SPEC), structs, guards | **ADAPT:** tuplos + guards; sem `@`/ranges por agora | P2 |
| R11 | Result/Option | Tipos no sistema | `(T, error)` | IMPLEMENTED (`Ok/Err`, `?`, `?T`), dinâmico; `nil` existe | `e3.az` | `nil` livre enfraquece "sem null" | **IMPROVE:** `nil` só em `?T` quando o tipo é conhecido (W→E gradual) | P2 |
| R12 | Traits | Nominais, coerência | — | Os contratos são **estruturais** (estilo Go) e `impl` explícito é opcional | `ast.rs:535`, `sema/contracts.rs` | — | **REJECT** traits; manter contratos como mecanismo único (ver G09) | — |
| R13 | Genéricos | Paramétricos + bounds | Paramétricos + constraints | PARTIAL: `fn`, `struct`, `enum` e `impl` genéricos, com bounds por contrato, apagados em runtime (#503) | `conformance/59-generics.az` | Os argumentos de tipo não são verificados: `Caixa { v: "a" }` passa onde se pede `Caixa<int>` | **IMPROVE:** verificar os argumentos no typeck; ver [tipos](AYIZE_TYPE_SYSTEM_DESIGN.md) | P2 |
| R14 | Monomorfização | Sim | GC-shape stenciling | MISSING | — | — | **DEFER:** só no AOT, depois de R13 | P3 |
| R15 | Static dispatch | Por defeito | Funções concretas | AOT: chamadas directas. Interp: lookup por nome | `env.rs:10-24` | — | **IMPROVE:** resolução de slots no interpretador | P2 |
| R16 | Dynamic dispatch | `dyn Trait` | Interfaces | IMPLEMENTED (contratos) | `type_satisfies` | — | **IMPROVE** (manter) | — |
| R17 | async/await | Sim (funções coloridas) | — (goroutines) | MISSING | sem keywords | — | **REJECT:** o CSP cobre o caso sem colorir funções | — |
| R18 | Fronteiras unsafe | `unsafe` | `unsafe` pkg, cgo | A linguagem não tem `unsafe`. No Rust: 281 blocos, documentação desigual (hal ≈ 4/40 justificados) | [memória](evidence/audit-memory.md) §5 | Fronteira interna mal documentada | **ADAPT:** o FFI futuro como capacidade explícita; `clippy::undocumented_unsafe_blocks` | P1 (Rust), P2 (FFI) |
| R19 | FFI | C ABI, `extern` | cgo | MISSING para o utilizador (`extern` removido). ABI C interna não estável | `ayize-rt/src/lib.rs` (133 `extern "C"`) | Total | **DEFER → ADAPT:** módulo `ffi` sobre C ABI com tipos limitados; ver [ADR-LE-012](adr/LE-012-interoperabilidade-e-abi.md) | P2 |
| R20 | `no_std` | Sim | — | NOT_APPLICABLE | — | — | **REJECT:** fora do âmbito (ADR-0001) | — |
| R21 | WebAssembly | Tier 2 | `GOOS=wasip1` | PARTIAL | — | — | o interpretador em `wasm32-wasip1`, sem rede nem tarefas (AEP-0034, Fase 3) | P3 |
| R22 | Cargo | Manifesto, lock, registo, workspaces | — | PARTIAL: `Ayize.toml`/`Ayize.lock`, git/path, semver `^` | `pkg/` | Workspaces stub, sem checksums, sem `remove` | **IMPROVE** | P2 |
| R23 | Macros | `macro_rules!`, proc | — (`go generate`) | MISSING | — | — | **REJECT** na v1 (contra legibilidade); reavaliar com `reflect` + `comptime` | — |
| R24 | Imutável por defeito | `let` vs `let mut`, profundo | — | PARTIAL: reatribuir `let` = aviso W0017; conteúdo sempre mutável | `resolver.rs:182-196` | Promessa da doc mais forte do que o código (D6) | **ADAPT:** imutabilidade **da ligação** (W0017 → erro em v0.5, já anunciado); doc corrigida para "a ligação é imutável, o valor não" | P0 (doc), P1 (erro) |
| R25 | Diagnósticos | Referência na indústria | Bons, curtos | PARTIAL/bons: `[E0xxx]`, caret, hint, PT/EN | 82 códigos em `codes.rs` | 22 códigos sem doc; sem did-you-mean; alguns sem span | **IMPROVE** | P1 |
| R26 | Exaustividade | Estática | — | MISSING estática (só runtime E0547) | auditoria do front-end | Total | **ADOPT** para `match` sobre `enum` conhecido | P1 |
| R27 | Send/Sync | Auto-traits | — | IMPLEMENTED implicitamente (cópia `SendValue`; E0571/E0558 em runtime) | `sched.rs:95-115` | Verificação só em runtime | **ADAPT:** "atravessável" como propriedade inferida pelo typeck, sem sintaxe | P2 |
| R28 | Compilação condicional | `#[cfg]` | build tags | MISSING; `@annotations` ignoradas | `stmt.rs:584-596` | — | **DEFER:** `@target(os=…)` só quando houver um 2.º alvo real; até lá, anotação desconhecida = erro (P1) | P3 |

## 2. Matriz Go (G01–G30)

| ID | Capacidade | Rust | Go | Ayize actual | Evidência | GAP | Decisão | Prio |
|---|---|---|---|---|---|---|---|---|
| G01 | Simplicidade sintáctica | ≈ 50 keywords | 25 keywords | 39 keywords; 5 sobreposições (ADR-0011) | `token.rs:72-133` | Superfície maior do que o necessário | **IMPROVE:** executar o [ADR-0011](../adr/0011-reducao-da-superficie.md) | P1 |
| G02 | Goroutines | — (threads/tokio) | ≈ 2 KB de pilha, milhões | PARTIAL: `spawn` = OS-thread serializada (1 GiB de pilha virtual), ≈ 22 µs/spawn | `sched.rs:503-540` | 10k vivas: 10,9 s contra 12 ms no Go | **REPLACE** pela implementação M:N; ver [concorrência](AYIZE_CONCURRENCY_MODEL.md) | P1 |
| G03 | Channels | crossbeam/std | Nativos | IMPLEMENTED (com e sem buffer, close, `select` + `default`) | `sched.rs:167-210` | Sem timeout no `select` | **IMPROVE** (timers) | P1 |
| G04 | M:N scheduling | tokio | Sim, work-stealing | MISSING (a doc afirma o contrário, D1) | `parallel.rs:538` | Total | **ADOPT** (com modo determinista) | P1 |
| G05 | GC | — | Tracing concorrente | Refcount sem colector de ciclos | `value.rs:337` | Ciclos fogem | **ADAPT:** RC + colector de ciclos síncrono | P0 |
| G06 | Compilação rápida | Lenta | Muito rápida | `build --native` de um ficheiro: 0,05–0,07 s; programas grandes não medidos | auditoria do compilador | UNKNOWN em escala | **DEFER** até haver programas grandes | P3 |
| G07 | Binários estáticos | Quase (glibc) | Sim | `build`: bundle self-contained IMPLEMENTED. `--native`: só libSystem, mas a **toolchain** não é distribuível | `native_link.rs` | O AOT não chega aos utilizadores | **IMPROVE:** distribuir as staticlibs, LLVM estático, `ayize doctor` | P1 |
| G08 | Cross-compilation | `--target` + toolchains | `GOOS/GOARCH` | MISSING | `llvm.rs:2710, 2833` | Total | **ADAPT:** `--target` para os triples que a CI testar | P3 |
| G09 | Interfaces implícitas | — | Sim | IMPLEMENTED (contratos estruturais) | `ast.rs:535` | — | **ADOPT** (já adoptado): mecanismo único de abstracção | — |
| G10 | Typing estrutural | Nominal | Interfaces estruturais, tipos nominais | Igual ao Go: contratos estruturais, structs nominais | idem | — | **ADOPT** (manter o modelo do Go) | — |
| G11 | Stdlib abrangente | Mínima | Ampla | 61 módulos; muito forte em ML/dados; sem DNS, tracing, timers | `modules.rs:18-27` | Lacunas de sistema | **IMPROVE**; ver [plano da stdlib](AYIZE_STANDARD_LIBRARY_PLAN.md) | P2 |
| G12 | Networking | crates | net, net/http, crypto/tls | PARTIAL: TCP, UDP, cliente e servidor HTTP/1.1, TLS (rustls) | auditoria da toolchain | O servidor herda o défice do escalonador | **IMPROVE** depois de G04 | P2 |
| G13 | Context | — | `context.Context` | PARTIAL: `context.with_timeout`/`cancel` por polling; não atravessa `spawn` (E0571) | `modules.rs:1594-1616` | Não integrado no `select` nem nas tarefas | **ADAPT:** cancelamento como parte do *scope* de tarefas | P1 |
| G14 | `defer` | (RAII) | Sim | IMPLEMENTED, incluindo no caminho de erro | `eval.rs:2385` | — | **ADOPT** (manter) | — |
| G15 | Erros explícitos | `Result` | `error` | IMPLEMENTED (`Result` + `?`, estilo Rust) | conformance `04-result` | — | **ADOPT** (manter o Rust, não o Go) | — |
| G16 | Race detector | — | `-race` | NOT_APPLICABLE: sem memória partilhada mutável | auditoria de concorrência | — | **REJECT**; o isolamento torna-o desnecessário. Reavaliar se o FFI introduzir partilha | — |
| G17 | pprof | perf/flamegraph | Nativo | MISSING | — | Total | **ADAPT:** `ayize run --profile` (amostragem de pilha `.az`, formato pprof/folded) | P2 |
| G18 | Runtime trace | tracing | `runtime/trace` | MISSING | — | Total | **ADAPT:** traço de eventos do escalonador (`--trace`, formato Chrome/Perfetto) | P2 |
| G19 | gofmt | rustfmt | gofmt | IMPLEMENTED, idempotente, sem knobs | `ayize fmt` | — | **ADOPT** (manter) | — |
| G20 | go test | cargo test | go test | IMPLEMENTED; **também corre `main()`** | `main.rs:528` | Efeito lateral inesperado | **IMPROVE** | P1 |
| G21 | go vet | clippy | vet | IMPLEMENTED (`ayize lint`) | — | — | **IMPROVE** | P3 |
| G22 | Go modules | — | MVS + sumdb | PARTIAL: git/path, MVS, lock com SHA e checksum ([AEP-0067](../aep/AEP-0067.md)); sem sumdb | `pkg/resolve.rs` | Sem base pública de checksums | **Feito:** MVS + hash de conteúdo no lock | P2 |
| G23 | Genéricos | — | Sim (1.18+) | PARTIAL | = R13 | | = R13 | P2 |
| G24 | Workspaces | Cargo | `go.work` | BROKEN: `[workspace]` parseado e ignorado | `manifest.rs:118` | Promessa silenciosa | **IMPROVE ou remover** (P0: erro se usado) | P0 |
| G25 | Promessa de compatibilidade | Editions | Go 1 compat | MISSING; `edition` parseado e ignorado | `manifest.rs:132` | Total | **ADAPT:** editions efectivas + política escrita | P1 |
| G26 | Scavenging | (allocator) | Devolve ao SO | UNKNOWN: o RC liberta logo; a devolução ao SO depende do alocador do sistema | — | Não medido | **DEFER:** medir primeiro | P3 |
| G27 | GOMEMLIMIT/GOGC | — | Sim | MISSING | — | Total | **ADAPT:** `AYIZE_MEMLIMIT` → erro E05xx controlado em vez de OOM | P2 |
| G28 | Benchmarks integrados | criterion | `testing.B` | PARTIAL: `bench_*` com 1000 iterações fixas, sem estatística | `main.rs:1598` | Sem rigor | **IMPROVE:** calibração + mediana/CV, como `testing.B` | P2 |
| G29 | Fuzzing | cargo-fuzz | `go test -fuzz` | PARTIAL: módulo `fuzz` sem shrinking; smoke Rust artesanal | `modules.rs:7806` | Sem cobertura guiada | **IMPROVE:** shrinking + `cargo-fuzz` nos parsers não confiáveis | P1 (parsers) |
| G30 | Doc integrada | rustdoc | godoc | IMPLEMENTED (`ayize doc`, `serve doc`) | — | — | **ADOPT** (manter) | — |

## 3. Tabela consolidada por domínio

| Domínio | Rust | Go | Ayize actual | Decisão-síntese | Prio |
|---|---|---|---|---|---|
| Memória | Ownership estático | GC tracing | RC, ciclos fogem | RC + colector de ciclos; RAII em handles ([memória](AYIZE_MEMORY_MODEL.md)) | P0 |
| Concorrência | threads + `Send`/`Sync` + async | goroutines M:N + canais | CSP com isolamento por cópia, mas OS-thread por tarefa | Manter o CSP e o isolamento; substituir a execução por M:N; concorrência estruturada ([concorrência](AYIZE_CONCURRENCY_MODEL.md)) | P1 |
| Tipos | Estáticos fortes | Estáticos simples | Gradual, na prática dinâmico | Tornar o typeck real para locais, exaustividade, argumentos de genéricos ([tipos](AYIZE_TYPE_SYSTEM_DESIGN.md)) | P1 |
| Abstracção | Traits nominais | Interfaces estruturais | Contratos estruturais | Manter o modelo Go | — |
| Erros | `Result` | `error` | `Result` + `?` dinâmico | Manter; tipar | P2 |
| Compilação | LLVM, lenta | Própria, rápida | Interp + LLVM AOT (subset) não distribuível | Tornar o AOT distribuível antes de o alargar ([compilador](AYIZE_COMPILER_ARCHITECTURE.md)) | P1 |
| Toolchain | Cargo | go tool | Muito completa; LSP fraco | LSP (hover, goto-def, rename) e `doctor` ([toolchain](AYIZE_TOOLCHAIN_PLAN.md)) | P2 |
| Observabilidade | externa | pprof, trace | nada | profile + trace do escalonador | P2 |
| Estabilidade | editions | Go 1 compat | nenhuma | política + editions efectivas | P1 |

## 4. Agrupamentos pedidos

### 4.1 Equivalência funcional já existente
- Erros como valores e propagação `?` (R11/G15).
- Verificação de bounds, overflow e divisão por zero (R04, parte).
- `defer` (G14).
- Canais com e sem buffer, `select` + `default`, close (G03).
- Interfaces implícitas estruturais (G09/G10).
- Formatter canónico (G19), testes integrados (G20), lint (G21), doc integrada (G30).
- Dynamic dispatch (R16).
- Pacotes descentralizados via git (G22, parcial).

### 4.2 Vantagens demonstráveis (com evidência)
- **Detecção de deadlock** com erro de código (E0576) e diagnóstico de send/close em canal
  fechado como erro-valor, não pânico. O Go detecta "all goroutines are asleep" mas aborta com
  `fatal error`.
- **Overflow inteiro verificado por defeito em release**, no interpretador e no AOT (E0521). O
  Rust só verifica em debug; o Go faz wrap.
- **Escalonador determinista e reprodutível** (mesmo hash em 3 execuções). Nem Go nem Rust
  oferecem isto por defeito.
- **Código ML idiomático mais rápido do que o código ingénuo** em Rust/Go (`tensor` 512²:
  12,7 ms contra 20 e 50 ms). Vantagem de ergonomia e de stdlib, não de linguagem (§2.1 da
  metodologia).
- **AOT com paridade com Rust** em código escalar (0,99–1,30×).

### 4.3 Abaixo do Rust
Tipagem estática (R13, R24, R26, R27), pattern matching (R10), FFI (R19), diagnósticos com
sugestões (R25), unsafe documentado (R18), monomorfização (R14).

### 4.4 Abaixo do Go
Goroutines baratas e M:N (G02/G04), timers e contexto integrados (G03/G13), profiling e trace
(G17/G18), cross-compilation (G08), módulos com verificação (G22), promessa de compatibilidade
(G25).

### 4.5 Abaixo de ambos
- Desempenho do interpretador em chamadas: `fib(30)` demora 1,85× o tempo do CPython 3.15 (era 15× em
  2026-12-21). No `loop` a Ayize já é mais rápida (0,24×). Tempo de CPU, mediana de 12 corridas, no
  commit `5e3d94fc`, com a máquina em uso:
  [dados](benchmarks/results/2026-12-25-m5pro-interp-cpython.json).
- Verificação dos argumentos de tipo nos genéricos (R13/G23).
- Recolha de ciclos (G05 vs R01: ambos evitam fugas, a Ayize não).
- Fecho determinístico de recursos (R06 vs `defer`/finalizers).
- WASM (R21).
- Distribuição de binários nativos (G07).
- Workspaces (G24).
- CI multiplataforma.

### 4.6 Abordagem original
- **IA como construção da linguagem** (`train`, `infer`, `model`), com autograd verificado por
  gradcheck na stdlib.
- **Isolamento por cópia como modelo de segurança concorrente.** É a garantia do `Send` do Rust
  obtida com a simplicidade de partilhar comunicando do Go, sem borrow checker.
- **Três tiers com contrato de equivalência** (AEP-5), em que o interpretador é a norma.
- **Diagnósticos bilingues** PT/EN.

### 4.7 Evidência insuficiente (UNKNOWN)
- Velocidade de compilação em escala (G06).
- Devolução de memória ao SO (G26).
- Plataformas ARM Linux e Windows.
- Latências de cauda (P99/P99.9) de um serviço HTTP.
- Consumo energético fora do `bench train`.
- Efeito do trabalho em curso na branch `perf/sched-acordar-dirigido`.

## 5. Incompatibilidades identificadas

| Par | Porque é incompatível | Resolução proposta |
|---|---|---|
| Ownership/borrowing (R01–R03) × tipagem gradual + REPL | Um borrow checker exige tipos e lifetimes totalmente conhecidos; num programa gradual não há informação para o verificar | REJECT do ownership; isolamento por cópia |
| Paralelismo real de `spawn` (G04) × determinismo (invariante 2) | Com vários workers, a ordem de recepção de canais com vários produtores deixa de ser reprodutível | Modo determinista explícito (`AYIZE_PROCS=1` / `--deterministic`), por defeito nos testes ([LE-005](adr/LE-005-modelo-de-concorrencia.md)) |
| async/await (R17) × CSP (G02/G03) | Dois modelos concorrentes = duas formas óbvias (contra Guido) e funções coloridas | REJECT do async |
| Traits nominais (R12) × contratos estruturais (G09) | Dois mecanismos para o mesmo conceito | Só contratos |
| `no_std`/embedded (R20) × stdlib-como-produto | A identidade é baterias incluídas para ML | REJECT |
| Imutabilidade profunda (R24) × idioma `xs.push` em `let` | Quebraria a maior parte do código e da doc existentes | Imutabilidade da ligação; a doc diz isso |
| Zero dependências externas (invariante 7) × AOT via LLVM + `cc` | Um AOT LLVM precisa de um linker | Ver [LE-007](adr/LE-007-backend-do-compilador.md): embeber `lld` ou distribuir as staticlibs e exigir `cc` só no build, documentado |
