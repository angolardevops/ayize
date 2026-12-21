# Auditoria — Backend do compilador, codegen, FFI e portabilidade

- **Código lido:** worktree `/Users/walterangolar/Workspace/ayize-language-engineering`, commit `bf392ab` (o `ac0fbf7` só difere em `ayize-compiler/src/llvm.rs`: +26/−6 linhas, a correcção do segfault do JIT).
- **Binários:** instalado `~/.ayize/bin/ayize` 0.51.0 (**sem** a feature `jit`). Build jit do coordenador: `/private/tmp/claude-501/s/873069006302/scratchpad/target-jit/release/ayize` (0.51.0, `--features jit`, release com thin-LTO).
- **Sondas e saídas:** `/private/tmp/claude-501/s/873069006302/scratchpad/comp/` (`progs/*.az`, `native_matrix.txt`, `timings.txt`, `fib_O2.ll`, `test_base.log`). A pasta de scratch pode ser limpa (já foi limpa uma vez a meio desta auditoria).
- **Máquina:** macOS arm64 (Darwin 25.5), LLVM 18.1.8 do Homebrew em `/opt/homebrew/opt/llvm@18`. Não há `llvm-config` no PATH.
- **Data:** 2026-12-21.

## 1. Tabela de estado

| Item | Estado | Evidência | Notas |
|---|---|---|---|
| Pipeline lex→parse→AST→MIR→LLVM | IMPLEMENTADO (subconjunto) | `llvm.rs:137` `compile_to_native`: tokenize → `parse_program` → `lower::lower_to_mir` (`lower.rs:570`) → `verify` → `Codegen` → `emit_native` (`llvm.rs:2816`) | Não há HIR. AST → MIR directamente. |
| sema/typeck no caminho nativo | PARCIAL | `cmd_build_native` (`ayize-cli/src/main.rs:1348`) chama `analyse` (`:1365`), que corre o resolver mais `ayize_typeck::check_program` (`ayize-driver/src/lib.rs:108`) **só para diagnósticos** | O lowering faz o **seu próprio parse e a sua própria inferência**. O resultado do typeck não chega à MIR. O `analyse` usa `parse_script`; o compilador usa `parse_program`. |
| MIR (CFG + SSA tipada) | IMPLEMENTADO | `mir.rs` (1477 linhas). `Ty` em `mir.rs:49`, incluindo `Dynamic` (boxed `AyValue`, compila) e `Unsupported` (`:79`, que força fallback ou erro) | Locais usam alloca/load/store; o `mem2reg` do LLVM gera os phi. O comentário de topo de `mir.rs` está desactualizado: ainda diz que o llvm.rs "vai consumir", mas já consome. |
| `ir.rs` (SSA aritmética) | DEMO | `ir.rs` (79 linhas), `lib.rs::eval_ir` | Só para `+ - * / % **`. O diagrama da `docs/ARCHITECTURE.md` mostra `ir.rs` como a IR do pipeline. É falso: a IR real é a `mir.rs`. |
| Optimizações próprias na MIR (fold/DCE/inline) | MISSING | `grep -i "fold\|dce\|inline\|optimi"` em mir.rs/lower.rs não encontra nenhum passe | Toda a optimização é feita pelo LLVM. |
| Optimização LLVM | IMPLEMENTADO (fixa) | `run_passes("default<O2>")` no JIT (`llvm.rs:2724`) e no AOT (`:2852`). TargetMachine com `OptimizationLevel::Default` no AOT (`:2841`) e `None` no JIT (`:2716`) | Não há flag `-O`. Não há perfis de compilação na CLI. |
| Verificações de runtime | IMPLEMENTADO | `llvm.sadd/ssub/smul.with.overflow` com um flag global `@ayize_overflow` (visível em `fib_O2.ll`). Divisão por zero também é guardada | O AOT perde fidelidade: imprime `runtime error [E0521]: a runtime check failed…` sem os operandos (o interpretador mostra `9223372036854775807 + 1`). O exit code é 1. |
| Crate e versão LLVM | IMPLEMENTADO | `ayize-compiler/Cargo.toml`: `inkwell = { version = "0.5", features = ["llvm18-0"], optional = true }`. O build mostra `llvm-sys v180.0.0` | |
| LLVM como feature cargo | SIM (opt-in) | `ayize-compiler` feature `llvm`; `ayize-cli` feature `jit = ["dep:ayize-compiler","ayize-compiler/llvm"]`. O default é só `["sql"]` | **O binário instalado não tem LLVM.** `ayize build --native` responde `native build requires the 'jit' feature (rebuild with --features jit; needs LLVM 18)`. |
| LLVM estático no `ayize` | PARCIAL | `otool -L` do build jit não mostra `libLLVM` (o LLVM está ligado estaticamente), mas mostra `/opt/homebrew/opt/zstd/lib/libzstd.1.dylib` e `/opt/homebrew/opt/llvm@18/lib/libunwind.1.dylib` | Um `ayize` com jit **não é portável** para um Mac sem Homebrew. Isto viola o invariante 7 se for distribuído assim. O binário com jit tem 53 MB; o instalado sem jit tem 11 MB. |
| Linker do AOT | IMPLEMENTADO, depende do sistema | `native_link.rs:35` `resolve_linker_from`: usa `$CC` se estiver definido, senão `cc`. Com `env -i PATH=/nonexistent` → `C linker 'cc' not found. Install a C toolchain…` | Exige um toolchain C **em tempo de build** (não em runtime). Flags: `-lpthread -ldl -lm`; em macOS `-framework Security/CoreFoundation -Wl,-dead_strip_dylibs -Wl,-dead_strip -Wl,-x`; em Linux `-pie -z relro -z now -z noexecstack` (`:60-110`). |
| Localização da runtime staticlib | FRÁGIL / não distribuível | `native_link.rs:255` `staticlib_dirs`: procura no directório do exe, em `deps/` e no `target/{debug,release}` do workspace via `env!("CARGO_MANIFEST_DIR")` (`:267`), com validação por `ABI_STAMP` | As `libayize_rt*.a` **não vêm com o binário instalado**. Um `ayize` copiado para outra pasta só ligou porque encontrou `…/ayize-lang/target/debug/deps/libayize_rt-*.a` no checkout. Numa máquina sem o checkout falharia. |
| Saída `--native`: dependências | IMPLEMENTADO | `otool -L bin/fib` mostra só `libSystem.B.dylib`. `bin/stdlib` acrescenta as frameworks Security e CoreFoundation | Os executáveis gerados não precisam de toolchain para correr. Não são binários totalmente estáticos (macOS não permite). |
| Portabilidade do objecto | PARCIAL | TargetMachine com `get_host_cpu_name()` e `get_host_cpu_features()` (`llvm.rs:2839`) | O binário fica ajustado ao CPU do host e pode não correr num CPU mais antigo da mesma arquitectura. |
| Cross-compilation (`--target`) | MISSING | `ayize build --help` só tem `--native` e `-o`. O triple é sempre `get_default_triple()` | |
| Alvo WASM | MISSING | Não há ocorrências de `wasm` em `ayize-compiler/src` nem na CLI | |
| Debug info / DWARF | MISSING | Não há `DIBuilder` nem `create_debug_info_builder`. `dwarfdump --debug-info bin/fib` dá secção vazia. O link usa `-Wl,-x` | Não há debugging ao nível da fonte `.az`. O único recurso é `AYIZE_DUMP_IR=1`, que imprime o LLVM IR (`llvm.rs:2858`). |
| Builds reprodutíveis | NÃO | Dois `build --native fib.az` seguidos dão SHA-1 diferentes (`829ccdb…` vs `c84d03f…`), com 48 bytes distintos e o mesmo tamanho | Causa provável, não verificada: o objecto fica num temporário com nome único (`ObjTemp`), e esse nome entra no UUID/assinatura do ld64. |
| Compilação incremental, paralela ou cache | MISSING | Não há cache nem incremental em `ayize-compiler/src`. Compila um ficheiro único e o programa inteiro de cada vez | `build --native` demora cerca de 0,07 s com a máquina livre. |
| JIT (`run --jit`) | IMPLEMENTADO em `bf392ab` | Com a build do coordenador: `trivial.az` → `[compilado e executado via LLVM JIT] 3`, exit 0. Fora do subconjunto cai no interpretador com aviso | **Antes do `bf392ab` estava BROKEN.** Uma build jit release minha, de antes da correcção, deu SIGSEGV (exit 139) em `run --jit trivial.az`. O lldb parou em `llvm::LLVMContext::removeModule`. É exactamente o bug que o `bf392ab` corrige (o thin-LTO descartava o MCJIT e havia double free). |
| FFI .az → C | MISSING | Não há módulo `ffi` nem `dlopen` exposto à linguagem. A doc (`doc/index.html`) lista `extern` como removido: "FFI não implementado… v0.5+". O único `dlopen` está em `ayize-stdlib/src/energy.rs` (uso interno) | |
| C ABI para embeber a Ayize | MISSING (há ABI interna) | `ayize-rt/src/lib.rs` tem 133 `extern "C" fn` `ayize_rt_*`. `ayize-rt-std` exporta `ayize_rt_std_init`, `ayize_rt_call` e `ayize_rt_method` | É uma ABI **interna** entre o código gerado e a runtime, versionada por `ABI_STAMP` (`ayize-rt/src/lib.rs:93`, `ayize-rt-std/src/lib.rs:48`). Não há cabeçalho `.h`, API de embedding nem garantia de estabilidade. |
| Propriedade de memória na fronteira | IMPLEMENTADO (interno) | Cabeçalho `AyHeader{refcount,kind}`, `retain`/`release` balanceados. A ponte `rt-std` faz marshal de `AyValue`↔`Value` do interpretador (cópia) | Não há ciclos-GC. O refcount é não-atómico ("single-threaded por programa", `ayize-rt/src/lib.rs:78`). O contador `LIVE` é `AtomicI64 Relaxed`. AEP-0025 §2: listas dinâmicas mutadas atravessam a ponte por **cópia**. |
| Stdlib no nativo | IMPLEMENTADO via ponte | `stdlib.az` (math, json) e `parallel.map` compilam, mas ligam `libayize_rt_std.a`, que **embute o interpretador e a stdlib** | Resultado: binário de cerca de 5,1 MB contra 0,45 MB no caso core-only. O nativo "com stdlib" corre código do interpretador nas chamadas. |

## 2. Subconjunto compilável (AOT), testado

Fonte de verdade: `native_matrix.txt`. Todos os programas aceites produzem a mesma saída que `ayize run`.

| Programa (construto) | `build --native` | `run --jit` |
|---|---|---|
| fib recursivo (`int`), `main -> int` | OK (451 520 B) | JIT |
| closure com captura imutável `fn(x) => x + k` | OK | JIT |
| struct + mutação de campo | OK | JIT |
| enum com payload `A(int)` + `match` | OK | JIT |
| enum com payload `float` e parâmetro anotado `f: Forma` (`conformance/06-enums.az`) | **REJEITADO** | fallback |
| map literal + `m["c"] = 3` | OK | JIT |
| concatenação de strings `"a" + "b"` | OK | JIT |
| `len(s)` sobre string | **REJEITADO** | fallback |
| `Result`, `?`, `unwrap_or` | OK | JIT |
| `import math`/`json` (stdlib) | OK (5,1 MB) | JIT |
| `xs.map(fn…)`, `parallel.map` | OK (5,1 MB) | JIT |
| `chan(1)`, `<-`, `spawn`, `queue` | **REJEITADO** | fallback |
| `linalg.matrix` + `@` (Tensor) | **REJEITADO** | fallback |
| overflow `i64::MAX + 1` | OK; em runtime dá E0521 sem operandos, exit 1 | erro, re-executado no interpretador |

**Erro para construtos não suportados** (`llvm.rs:150-166`): o mesmo texto longo para todos os casos, começando por `native build: this program uses features outside the compiled subset (…)`. A mensagem **não diz qual construto nem em que linha** falhou. Também tem dois problemas de exactidão:

- Diz que `parallel.map` "stays in fallback", mas `parallel.map` compilou.
- A outra mensagem (`llvm.rs` ~185) diz "closures and Result/? are not yet supported natively", mas ambos compilam.

Concorrência CSP (canais/spawn) e tensores ficam totalmente fora do nativo.

## 3. Medições

Comandos executados em `…/scratchpad/comp/progs`, com mediana de 5 execuções (script Python `perf_counter`).

| Medição | Máquina livre (1.ª série, build jit própria) | Máquina carregada (2.ª série, build do coordenador a compilar em paralelo) |
|---|---|---|
| `./bin/fib` (fib(30), AOT) | 0,004 s | 0,006 s |
| `./bin/fib32p` (fib(32)) | 0,007 s | 0,009 s |
| `~/.ayize/bin/ayize run fib.az` (interpretador) | 0,768 s | 5,785 s |
| `ayize run fib32p.az` | 2,002 s | 11,208 s |
| `ayize run --jit fib.az` / fib32p | (BROKEN na build antiga) | 0,054 s / 0,111 s |
| `ayize build --native fib.az` (tempo de compilação) | 0,071 s | 0,202 s |
| `build --native stdlib.az` | — | 0,261 s |

- **Comparação AOT vs interpretador:** na série livre, cerca de 190× (fib30) e cerca de 285× (fib32). Na série carregada os números absolutos não são fiáveis.
- **Tamanhos:** `fib` 451 520 B, `closure` 491 528 B, `stdlib`/`parallel`/`listmap` cerca de 5 144 000 B.
- **Dependências:** `otool -L bin/fib` mostra apenas `/usr/lib/libSystem.B.dylib`.
- **IR:** `AYIZE_DUMP_IR=1` produz 4 `define` em `fib_O2.ll`. As verificações de overflow sobrevivem ao O2.

Comandos-chave:

```
otool -L ~/.ayize/bin/ayize                       # sem LLVM; só frameworks do sistema
J=/private/tmp/claude-501/s/873069006302/scratchpad/target-jit/release/ayize
otool -L $J                                       # libzstd + libunwind do Homebrew
$J build --native fib.az -o bin/fib && ./bin/fib  # 832040
env -i PATH=/nonexistent $J build --native fib.az -o x   # erro: C linker `cc` not found
for i in a b; do $J build --native fib.az -o bin/fib_$i; done; shasum bin/fib_*   # hashes diferentes
lldb --batch -o run -o bt -- <build pré-bf392ab> run --jit trivial.az   # SIGSEGV em LLVMContext::removeModule
```

## 4. Testes

| Suite | Contagem | Resultado |
|---|---|---|
| `cargo test -p ayize-compiler` (sem `llvm`), executado (`CARGO_TARGET_DIR=…/comp/target-base`, ~70 s) | 12 unit + 3 `tests/mir_equivalence.rs` | **ok: 15 passed, 0 failed** |
| Testes `#[test]` sob a feature `llvm` em `llvm.rs` | 121 | NÃO executado. Precisaria de outra build jit, que o coordenador pediu para não iniciar. |
| `native_link.rs` | 7 (alguns exigem `cc` e as staticlibs) | incluídos nos 12 acima |
| `ayize-rt` / `ayize-rt-std` | 84 / 31 | não executados |
| `ayize-cli/tests/aot_native.rs` / `jit_equivalence.rs` | 8 / 1 (diferencial) | **saltam em silêncio** sem `--features jit` (`if !cfg!(feature = "jit")`): falso-verde possível |

**CI (`.github/workflows/ci.yml`):**

- `jit-equiv` e `clippy-jit` correm em ubuntu-24.04 com `continue-on-error: true`, ou seja, não bloqueiam.
- `aot_native` não tem job.
- Não há job em macOS. O segfault do JIT em release+thin-LTO não foi apanhado pelo CI.
- O CI define `LLVM_SYS_181_PREFIX`, mas o inkwell `llvm18-0` usa o `llvm-sys 180`, que lê `LLVM_SYS_180_PREFIX`. Possível desalinhamento, não verificado no CI.

## 5. Divergências da documentação

1. `docs/ARCHITECTURE.md` diz "ayize-compiler → IR mínimo de demonstração (sem backend LLVM)". É falso: existem `llvm.rs` (4570 linhas), JIT e AOT. O próprio ficheiro, mais abaixo, contradiz-se.
2. O diagrama da ARCHITECTURE põe `typeck → ir.rs (SSA)`. Na realidade a IR é a `mir.rs`, e o typeck não alimenta o lowering.
3. A ARCHITECTURE diz que o AOT gera um "executável autónomo, sem toolchain em runtime". É verdade, mas omite três coisas: em **build** são precisos `cc`, LLVM 18 e as staticlibs do `target/` do cargo; e o binário distribuído (0.51.0) não tem `--native` funcional.
4. `ayize build --help` diz: "Só o subset compilável (numérico/controlo/struct/tuplo) com `main` a devolver um escalar". Está desactualizado no sentido conservador: também compila `main` unit, strings, maps, closures, Result e stdlib.
5. As mensagens de erro do AOT são imprecisas (ver §2).

## 6. Conclusão

O backend nativo é **real e funciona para um subconjunto amplo**: escalares, controlo de fluxo, structs, enums simples, strings, maps, closures imutáveis, Result/`?` e stdlib via ponte. Tem verificações de overflow e de divisão por zero, e ganhos medidos de duas ordens de grandeza em código numérico recursivo.

**Não é distribuível hoje** (EXPERIMENTAL para utilizadores finais):

- o binário instalado não traz LLVM;
- uma build com jit depende de dylibs do Homebrew;
- o AOT procura as runtime staticlibs no `target/` do workspace e exige `cc`.

**Faltam:**

- cross-compilation, WASM, DWARF, reprodutibilidade e cache;
- FFI e uma API de embedding;
- concorrência CSP e tensores no nativo.

**Riscos principais:**

- o JIT esteve partido em release até ao `bf392ab`;
- as suites jit/aot saltam em silêncio e são opcionais no CI;
- o nativo-com-stdlib embute o interpretador (5 MB) e marshala por cópia.
