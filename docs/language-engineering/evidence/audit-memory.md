# Auditoria — Gestão de memória e segurança (interpretador + runtime nativo AOT)

- **Código lido:** commit `ac0fbf7` (checkout principal) e `bf392ab` (este worktree; entre os dois só muda `crates/ayize-compiler/src/llvm.rs`, +26/−6). Os números de linha são de `ac0fbf7`.
- **Binários:** `~/.ayize/bin/ayize` 0.51.0 (**sem** a feature `jit`, por isso `build --native` falha: *"native build requires the 'jit' feature"*). Para o AOT compilei um binário à parte em scratch: `LLVM_SYS_180_PREFIX=/opt/homebrew/opt/llvm@18 CARGO_TARGET_DIR=<scratch>/tgt cargo build --release --locked -p ayize-cli --features jit` (LLVM 18.1.8, ~46 s incremental).
- **Máquina:** macOS (Darwin 25.5), RSS medido como `maximum resident set size` de `/usr/bin/time -l`. Programas de teste em `<scratch>/mem/` (área temporária; foi apagada uma vez durante a sessão).
- **Linha de base de RSS do interpretador** (`fn main() { print(1) }`): **18,7 MB**.

## Tabela

| # | Item | Estado | Evidência | Notas |
|---|---|---|---|---|
| 1a | Representação no interpretador | IMPLEMENTADO | `ayize-interp/src/value.rs:337` `enum Value`: `List(Rc<RefCell<Vec>>)`, `Map(Rc<RefCell<OrderedMap>>)`, `Set(Rc<RefCell<..>>)`, `Struct{fields: Rc<RefCell<HashMap>>}`, `Str(Rc<String>)`, `Closure{env: Env}`; `env.rs:8` `type Env = Rc<RefCell<Scope>>` | Contagem de referências não atómica (`Rc`), **sem GC nem colector de ciclos**. Não há `Weak` no `Value` (só existe em `sched.rs`, para os canais). |
| 1b | Ciclos a partir de código .az | **BROKEN (fuga)** | Medido (ver abaixo): lista, mapa e struct que se contêm a si próprios, e closure ligada por `let` no scope que captura, todos crescem linearmente | `conc.rs:588` `teardown_env` só parte o ciclo env→closure→env **quando uma tarefa `spawn` termina**. Num laço normal, `let f = fn(x) => x + i` cria o ciclo scope→f→scope e perde ~1,1 KB por iteração. Os comentários de `ayize-rt/src/lib.rs:76-77` reconhecem a limitação. |
| 2 | Alocação no runtime nativo | IMPLEMENTADO (refcount) | `ayize-rt/src/lib.rs:8-83` cabeçalho `AyHeader{refcount:i64,kind}`, `alloc`/`dealloc` da std (malloc); `retain`/`release` balanceados inseridos pelo `llvm.rs`; `ayize_rt_release` (l.3060) liberta de forma iterativa, com lista de trabalho; contador `LIVE` + `ayize_rt_live_count` para testes de fugas | O contador é `i64` não atómico (código gerado single-thread). Ciclos: o próprio código diz que vazam ("Ciclos vazam … um GC é trabalho futuro"). Num laço nativo de 4M iterações o RSS ficou estável (6,4 MB). Não consegui confirmar a fuga de ciclos no nativo: um struct que se contém a si próprio e as closures ficam fora do subset compilável. |
| 3 | Semântica valor/referência | IMPLEMENTADO (referência, como Python) | `alias.az`: `b=a; b.push(3)` faz `a=[1,2,3]`; `m2=m; m2["k"]=2` muda `m`; `q=p; q.x=10` faz `p.x=10`; passar a uma fn muta o original. Strings são imutáveis. O nativo produz o mesmo resultado (`nal2.az`: 10/3/10 tanto no interpretador como no AOT) | **Não há ownership, move nem borrow.** `let` sem `mut` só impede re-atribuir o nome (W0017, *"will become an error in v0.5"*); o conteúdo continua mutável através de aliases. Mutar uma lista enquanto se itera sobre ela não dá erro (itera sobre um snapshot: `safe6.az` → 6). |
| 4a | `defer` | IMPLEMENTADO | `ayize-lexer/src/token.rs:85`, `parser/stmt.rs:411`, `interp/eval.rs:2385` `exec_block` (pilha LIFO; corre também no caminho de erro, via `defer_unwind`) | `deferok.az`: o `defer` correu antes do traceback E0502. `with` não existe (keyword removida). |
| 4b | RAII/Drop de handles (sockets, ficheiros) | **MISSING** | `ayize-stdlib/src/net.rs:15-29`: os sockets vivem em registos globais `static Mutex<Vec<Option<Arc<TcpStream>>>>`, indexados por id; o `Value::Object` só guarda o id. Não há `Drop` que feche | `sock.az` (300× `net.listen` sem `close`, com `ulimit -n 256`) → `listen: Too many open files (os error 24)`; `sock2.az` (com `l.close()`) → 300 OK. **Fuga de fd sempre que falta o `close`.** A I/O de ficheiros é só de ficheiro inteiro (`io.rs`: `read_to_string`/`write`/`append`…), sem handles abertos, por isso não há fuga aí. |
| 5 | `unsafe` | PARTIAL (justificação boa no rt, fraca no hal e na stdlib) | Contagem heurística (código de produção, sem `#[cfg(test)]`): rt 133 (≈129 com comentário SAFETY/justificação), stdlib 71 (≈35), hal 40 (≈4), rt-std 22 (≈18), compiler 14 (≈7), cli 1 (0); interp, parser, sema, typeck, lexer, lsp e driver: 0 | Categorias: **FFI/ABI C do runtime AOT** (rt, rt-std, `llvm.rs` JIT); **CUDA** (`hal/cuda_device.rs` 41); **dlopen IOReport/NVML** (`stdlib/energy.rs` 55); **MPI** (`mpi_transport.rs` 7); **DLPack** (9); `getrusage` (trainbench); `isatty` (cli); `std::env::set_var` (`stdlib/os.rs:18`, com nota de que *o chamador é responsável* pelas threads; é um risco se `os.set_env` correr com workers `parallel.*` vivos, o que não verifiquei); ponteiro cru para `MirProgram` (`eval_mir.rs:1362`, tem SAFETY). Não há `#![forbid(unsafe_code)]` em nenhum crate. |
| 6a | Bounds/overflow/div0 no interpretador | IMPLEMENTADO | `safe1`: `xs[10]` → E0502 com dica; `.get(10)` → `nil`; `safe2/7/8`: `+`, `*` e `MIN / -1` → E0521; `safe5`: E0501 | Aritmética i64 com verificação de overflow. |
| 6b | Bounds/overflow/div0 no AOT | IMPLEMENTADO | `no1/no2/no3` (AOT): `runtime error [E0521/E0502/E0501]`, exit 1 | A mensagem é genérica e manda correr `ayize run` para ver o detalhe. |
| 6c | Variáveis não inicializadas | IMPLEMENTADO (impossível pela sintaxe) | `safe3.az` `let x` → SyntaxError "missing `=`" | |
| 6d | Recursão infinita | Interpretador IMPLEMENTADO / **AOT BROKEN** | Interpretador: `safe4` → E0522 *"recursion limit exceeded (10000)"* (`eval.rs:1579`). AOT: `no5.az` (`1 + f(n+1)`) → **exit 139 (SIGSEGV, stack overflow)**; `no4.az` (recursão em cauda) ficou **pendurado** (>120 s, morto à mão) | No AOT não há guarda de profundidade. O crash viola o invariante "sem pânico, sem silêncio". |
| 6e | `unwrap/expect/panic!` em produção | PARTIAL | Contagem heurística: stdlib 37 unwrap / 52 expect / 3 panic!; cli 4/1/0; compiler 3/2/3; interp 2/4/1; hal 0/0/2; rt 0/2/0. (Os 87 `expect` do parser são o método `self.expect(Token)`, não `Option::expect`) | Não revi cada caso um a um. |
| 6f | Pânico apanhado e convertido em erro | Interpretador IMPLEMENTED / **AOT MISSING** | `catch_unwind` só aparece em testes de fuzz da stdlib, mas o interpretador converte pânicos por `thread::join`: o driver corre o pipeline numa thread (`on_big_stack`, `[E0500] internal … error`), cada tarefa tem um `FinishGuard` e o `parallel.map` faz `join` dos workers. **Correcção de 2026-12-22:** a primeira versão desta linha dizia MISSING porque só procurou `catch_unwind`. | No AOT, um pânico dentro de uma função `extern "C"` do runtime aborta com SIGABRT. No rt, os erros passam por um flag thread-local (não há unwind através de FFI). |
| 7 | Limites e observabilidade de memória | MISSING (há só instrumentação de testes) | Não há flag de limite de memória, builtin de estatísticas de memória para .az, nem profiler no CLI. Existem `ayize_rt_live_count` (só testes), `trainbench.rs:374` `peak_rss_bytes` (só no JSON do `ayize bench train`) e `zero.memory` (estimativa ZeRO, não é memória do processo) | |
| 8 | Escape analysis / stack allocation | PARTIAL (sem escape analysis) | Não há escape analysis (o grep "escap" só encontra comentários sobre callbacks). `llvm.rs:668-670`: structs **só com campos escalares** vão para uma `alloca` por valor; os que têm campos heap (`mir.rs:617` `is_heap`) vão para uma célula refcontada; tuplos são `alloca` (l.761) | O AOT preservou o aliasing de structs escalares no teste `nal2` (provavelmente as variáveis aliasadas partilham o ponteiro da `alloca`). Não verifiquei se uma struct escalar devolvida ou guardada numa lista escapa à `alloca` de forma correcta. |

## Medições de RSS — interpretador (`~/.ayize/bin/ayize run`)

| Programa (corpo do `while`) | N=100k | N=400k | Conclusão |
|---|---|---|---|
| sem ciclos: listas aninhadas + struct→struct | 18,9 MB | 18,9 MB | estável |
| `xs = [1,2,3,i]; xs.push(xs)` | 69,4 MB | 220,9 MB | **fuga ~0,50 KB/iter** |
| `m = {"v": i}; m["self"] = m` | 83,3 MB | 276,8 MB | **fuga ~0,64 KB/iter** |
| `n = Node{next:nil,v:i}; n.next = n` | 69,3 MB | 220,5 MB | **fuga ~0,50 KB/iter** |
| `f = fn(x) => ... f(x-1)` (auto-recursiva) | 220,5 MB | 825,5 MB | **fuga ~2 KB/iter** |
| `let f = fn(x) => x + i; f(1)` (**não** recursiva) | 127,3 MB | 452,2 MB | **fuga ~1,1 KB/iter** (ciclo scope→f→scope) |
| closure inline `[1,2].map(fn(x) => x+i)` | 19,0 MB | 19,0 MB | estável |
| `mk(i)(1)` e `let g = mk(i)` (fábrica numa fn) | 18,9 MB | 18,9 MB | estável |

## AOT nativo (binário compilado com `--features jit`)

- Laço com lista + `push`, concatenação de strings e struct escalar mutado (`nl_N.az`): RSS **6,36 / 6,44 / 6,37 MB** para N = 100k / 1M / 4M. **Sem fugas.** O interpretador fica em 18,9 MB constantes no mesmo programa. Tempo de user: nativo 0,83 s contra interpretador 4,98 s a 4M (o wall-clock foi inflacionado pela carga da máquina).
- **Fora do subset compilável** (o build recusa com o erro genérico): closures, mapas, `len(s)`, `[..].map(fn...)`, e struct com campo `any`. A mensagem de erro diz que "sets/maps/closures" compilam, mas casos simples como `let f = fn(x) => x + n` e `m["b"] = 2` foram recusados. Isto é um possível **overclaim da mensagem** (Raschka/doc honesta).

## Comandos principais

```
/usr/bin/time -l ~/.ayize/bin/ayize run <scratch>/mem/cyclist_400000.az
<scratch>/tgt/release/ayize build --native nl_4000000.az -o bin_nl_4000000 && /usr/bin/time -l ./bin_nl_4000000
(ulimit -n 256; ayize run sock.az)      # -> os error 24
./bin_no5; echo $?                      # -> 139
python3 -I cnt.py crates/               # contagem heurística de unsafe/unwrap
```

## Prioridades para o roadmap

1. **Fuga de closures ligadas por `let`.** É a forma idiomática de escrever código, por isso é a mais grave. Opções: guardar o env como `Weak` para os nomes que a própria closure define, um colector de ciclos (trial deletion à la CPython), ou um teardown por frame igual ao do `spawn`.
2. **Handles de sockets sem RAII.** Ligar o fecho ao `Drop` do `Value::Object` (o handle refcontado já existe para os canais via `ChanRef`, e serve de padrão).
3. **Stack overflow e recursão infinita no AOT.** Acrescentar um contador de profundidade, ou uma guard page com handler, que gere E0522.
4. **`catch_unwind` na fronteira do driver/interpretador**, para que um pânico vire um erro com código.
5. Exigir `// SAFETY:` em `hal` e na stdlib (`clippy::undocumented_unsafe_blocks`), e rever `os.set_env` sob `parallel.*`.
6. Corrigir a mensagem do subset AOT, para não anunciar closures e maps que o build recusa.
