# Arquitetura da Ayize — especificação

A definição arquitetural da linguagem e da sua biblioteca padrão. Para a *referência da
linguagem* ver [`LANGUAGE.md`](LANGUAGE.md); para o *estado do backend nativo/GPU* ver
[`ROADMAP.md`](ROADMAP.md); para a *taxonomia de erros* ver [`ERRORS.md`](ERRORS.md). Este
documento é a fonte de verdade sobre **como o sistema está estruturado** e **que invariantes
mantém** — e é honesto sobre a fronteira entre o que está implementado e o que é roteiro.

## 1. Princípios de design

1. **Sem dependências de terceiros.** A stdlib é construída de raiz. As únicas exceções,
   *opcionais* e ligadas por *feature*, são: `rustls` (TLS) e Arrow/Parquet (formato de
   ficheiro). A feature `sql` é opcional mas *não* arrasta dependências novas — apenas
   liga/desliga a compilação dos ~11k LOC dos drivers SQL de fio (SQLite/Postgres/MySQL),
   que de outro modo seriam sempre compilados mesmo para quem só quer o núcleo numérico/LLM.
   Tudo o resto — JSON/TOML/YAML, protobuf (ONNX), GGUF, autograd, HTTP — é
   parser/algoritmo próprio.
2. **Erros como valores.** Não há exceções. As funções devolvem `Result` (valor) com um
   código `E0xxx` (ver `ERRORS.md`); o operador `?` propaga. Nada falha em silêncio — uma
   loss `NaN`/`Inf`, um shape inválido ou um overflow são **erros**, não corrupção.
3. **Tipagem gradual.** As anotações são opcionais; o `ayize-typeck` verifica o que está
   anotado e trata o resto como `dyn`. A correção de runtime nunca depende do typechecker.
4. **Correção verificável.** O autograd é *gradient-checked* contra diferenças finitas; o
   treino reproduz a curva de loss byte-a-byte com *seed* fixa; os parsers de input hostil
   têm testes de *fuzz* (sem pânico) e limites de profundidade/alocação.
5. **Núcleo vs. produção.** Onde o item completo é infraestrutura de escala (backend LLVM,
   GPU, transporte de rede), implementa-se e testa-se o **núcleo/algoritmo**; o *runtime*
   de produção fica documentado como integração. Ver §10.

## 2. Grafo de crates

```
ayize-lexer   → tokens (logos)
ayize-parser  → AST (Pratt parser; expr.rs/stmt.rs/ast.rs)
ayize-sema    → resolução de nomes/escopos (resolver.rs)
ayize-typeck  → tipos graduais (check.rs/infer.rs/program.rs)
ayize-interp  → o motor de bytecode (vm/), operações (eval.rs), valores (value.rs),
                a cola da stdlib (modules.rs), concorrência (conc.rs/sched.rs)
ayize-stdlib  → a biblioteca padrão (~45 módulos Rust, sem deps)
ayize-cli     → o binário `ayize` (run/fmt/repl/test) + formatter (fmt.rs)
ayize-driver  → orquestração de execução de programas
ayize-runtime → paralelismo de CPU (work-stealing)
ayize-hal     → camada de abstração de hardware (CPU-only hoje; GPU é design)
ayize-decimal → o número de base 10: contas exactas e arredondamento (AEP-0074)
ayize-ffi     → chamadas a bibliotecas C: autorização e convenção de chamada (AEP-0037)
ayize-target  → os alvos: triple, CPU base, funcionalidades de cada um, pasta pessoal (AEP-0034)
ayize-compiler→ IR mínimo de demonstração (sem backend LLVM — ver ROADMAP)
ayize-lsp     → Language Server (diagnostics, hover, completion)
```

A dependência flui da esquerda para a direita: `interp` consome o AST do `parser`, a
resolução do `sema` e os tipos do `typeck`, e expõe a `stdlib` via `modules.rs`.

## 3. Pipeline de execução

```
source (.az) → tokenize → parse → resolve (sema) → typecheck (gradual) → eval (tree-walk)
```

O interpretador compila cada função para bytecode na primeira chamada (`vm/`). É determinístico e
o backend **por omissão**, onde toda a linguagem corre. Existem hoje **três** backends sobre a mesma fronteira de frontend: o
interpretador, um **JIT** LLVM (opt-in `jit`, híbrido com *fallback* para o interpretador) e um
**AOT nativo** (`ayize build --native`, AEP-0019), que liga o programa a um runtime nativo
(`ayize-rt`/`ayize-rt-std`) e emite um executável autónomo. Os dois backends compilados cobrem um
**subconjunto** da linguagem e recorrem honestamente ao interpretador (JIT) ou abortam com erro
(AOT) fora dele — ver a lista de *fallback* abaixo e o AEP-0019.

### 3.1 Fronteira frontend → IR → backend

O pipeline divide-se em três camadas com responsabilidades bem definidas. Esta separação é
a base partilhada pelos três backends — nenhum deles toca no frontend.

```
  ┌── FRONTEND ──────────────┐   ┌── IR ───────────────┐   ┌── BACKEND ─────────────────┐
  lexer → parser → sema → typeck → (lower) ir.rs (SSA)  →  { interp (default)            }
  (tokens) (AST)  (nomes) (tipos)                          { llvm.rs (JIT, opt-in)       }
                                                           { llvm.rs (AOT, --native)     }
  └──────────────────────────┘   └─────────────────────┘   └────────────────────────────┘
```

- **Frontend** (`ayize-lexer` → `ayize-parser` → `ayize-sema` → `ayize-typeck`): produz uma
  AST resolvida e (gradualmente) tipada. É **independente de backend** — não conhece nem o
  interpretador nem o LLVM. É a única camada que reporta erros de sintaxe/nome/tipo.

- **IR** (`ayize-compiler`: `ir.rs` + `lower.rs`): uma IR própria em **SSA** (cada instrução
  define um valor único `%0`, `%1`, …), e o *lowering* da AST para essa IR (`lower.rs`).
  **Honestidade:** o `lower.rs` cobre o subset numérico (aritmética/controlo de fluxo sobre
  `int`/`float`/structs numéricos), **strings + métodos de string**, **HOFs de lista**
  (`map`/`filter`/`reduce`/`sort_by`, sobre literais e valores dinâmicos), e `Set`/`Map`/closures
  na MIR. **Ainda em *fallback*** (não compilam): captura mutável de closures, mutação in-place de
  listas dinâmicas, chamadas à stdlib que devolvem handles opacos (Tensor/Frame/Gpt → E0539), e a
  camada de dados (`Frame`/`dataset`) — interpretador-only. Ver AEP-0019 para a lista canónica.

- **Backend** — três, com a mesma fronteira de entrada:
  - **`ayize-interp` (default, real):** o motor de bytecode; o backend de produção
    atual. Toda a linguagem corre aqui.
  - **`ayize-compiler/llvm.rs` (opt-in `jit`, parcial):** um **JIT** via LLVM/inkwell que
    compila o subset suportado e executa `main`; fora dele devolve `None` e o chamador **cai no
    interpretador** (modo híbrido). Validado pelo teste diferencial *compilado ≡ interpretado*
    (`jit_equivalence.rs`, AEP-5).
  - **`ayize build --native` (AOT, AEP-0019):** emite um objeto e liga-o a `libayize_rt.a` +
    `libayize_rt_std.a` → executável autónomo, sem toolchain em runtime. Fora do subset suportado,
    o que não compila **aborta com erro** em vez de cair no interpretador (não está embutido); um
    erro de runtime é verificado no fim do programa e reportado com o código `E05xx` capturado (a
    fidelidade é menor que `ayize run` — ver AEP-0019 §erros).

**Cobertura.** O trabalho que falta é **alargar a cobertura da IR/runtime nativo** (mutação de
closures, listas dinâmicas in-place, stdlib-on-native, dados) — não reescrever o frontend. Ver
`ROADMAP.md` e o AEP-0019 para o estado e os milestones de remoção do *fallback*.

## 4. Modelo de valores (`ayize-interp/src/value.rs`)

`Value` é o tipo central do runtime:

| Variante | Notas |
|---|---|
| `Int(i64)`, `Float(f64)`, `Bool`, `Str(Rc<String>)`, `Nil` | escalares |
| `List(Rc<RefCell<Vec<Value>>>)` | lista mutável partilhada |
| `Set(Rc<RefCell<Vec<Value>>>)` | conjunto **first-class** (literal `set{…}`, único por igualdade) |
| `Tuple(Rc<Vec<Value>>)` | tuplo imutável |
| `Map(Rc<RefCell<Vec<(String, Value)>>>)` | mapa com ordem de inserção |
| `Struct{type_name, fields}` | instância de `type` |
| `Result(bool, Rc<Value>)` | `Ok`/`Err` como valor |
| `Closure{…}`, `Native`, `NativeFn` | funções (de utilizador / nativas) |
| `Object{type_name, data: Rc<dyn Any>}` | handle **opaco** da stdlib (Tensor, Var, Gpt, Frame, DlCapsule, …) |
| `Channel(id)`, `Enum{…}`, `EnumCtor{…}`, `Module{…}` | canais, tipos-soma, módulos |

O `Object` é a *escape hatch* para tipos que o núcleo não precisa de compreender; os tipos
que o núcleo **manipula** (itera, compara, conta, imprime) são variantes próprias (`Set` é
o exemplo: foi promovido de `Object` a variante).

## 5. Sistema de tipos (`ayize-typeck`)

Gradual. `Type` (sintaxe) → `Ty` (interno). Conhece os primitivos (`int`/`float`/`bool`/
`string`/`char`), `list<T>`, `set<T>` (tratado como `dyn`), `tensor<T>[dims]`, `chan<T>`,
`?T` (optional) e `dyn`. O `Ty::Dyn` unifica com qualquer coisa — é o que torna a tipagem
gradual: sem anotação, não há erro estático.

## 6. Modelo de erros

- Códigos `E0xxx` por família (parse `E05xx`, runtime, IO `E0536`, …) — catálogo em
  `ERRORS.md`.
- As funções da stdlib devolvem `Result<Value, String>` onde a `String` traz o código; a
  fronteira converte-a num erro de runtime com *traceback*.
- Os erros de parse de config (`json`/`toml`/`yaml`) trazem `linha:coluna`.

## 7. Concorrência (CSP)

Modelo estilo Go com **uma só superfície CSP** e **dois backends de execução**. Os
operadores de comunicação são os mesmos em ambos os backends — `c <- v` (send), `<- c`
(recv), `close(c)`, `for v in c` (stream até fechar):

| | Backend | `spawn`/lançamento | Comunicação | Determinismo |
|---|---|---|---|---|
| **`chan`** | escalonador cooperativo (`sched.rs`) | `spawn f(args)` | `chan` / `chan(n)` | **determinista** (uma tarefa de cada vez) |
| **`queue`** | threads do SO, paralelo M:N (`parallel.rs`) | `spawn go f(args)` → `Task` (`.wait()`/`.done()`) | `queue.new()` (`import queue`) | não-determinista (paralelo real) |

A fronteira `Value`↔`OwnedValue` (`conc.rs`) move valores entre tarefas cooperativas; a
fronteira `Value`↔`SendValue` (`parallel.rs`) tira um *snapshot* `Send` por cópia para
cruzar a fronteira de OS-thread. Em ambos viajam só **dados** (nunca `Rc` partilhado):
"não comunicar partilhando memória; partilhar memória comunicando."

**A única diferença irredutível** é o tipo de comunicação ligado a cada backend, e é
intencional. Um `chan` é um *id* no escalonador cooperativo cujo determinismo depende de
**uma só tarefa correr de cada vez** (token); a deteção de deadlock e a ordem reprodutível
são calculadas apenas sobre as tarefas cooperativas. Uma thread M:N corre verdadeiramente
em paralelo, fora desse token — se pudesse `send`/`recv` num `chan`, ficaria invisível ao
escalonador e **quebraria silenciosamente o determinismo e a deteção de deadlock**. Por
isso o backend M:N usa a `queue` (registo global, *thread-safe*), e não se força um colapso
inseguro. O que **está** unificado é a *API*: a `queue` aceita exatamente os mesmos
operadores do canal (`q <- v`, `<- q`, `close`, `for v in q`), em vez de uma API de métodos
à parte — uma `queue` partilhada entre um `spawn go` (produtor M:N) e a `main` cooperativa
usa o mesmo código que um `chan` entre dois `spawn`. Os métodos `queue.push(item, prio)` /
`.try_pop()` / `.peek()` continuam disponíveis para prioridade e *pop* não-bloqueante.
`select` é exclusivo do `chan` (a sua prontidão é a do escalonador cooperativo; para sondar
uma `queue` sem bloquear usa-se `.try_pop()`).

O registo global das tarefas M:N (`parallel.rs`) é um `HashMap<id, JoinHandle>`: `wait`
**remove** a entrada após o `join`, por isso a memória volta à linha de base (antes era um
`Vec` que só crescia — tarefas terminadas vazavam).

## 8. Catálogo da stdlib por domínio

### Sistema & rede (Parte 14)
`io` · `fs` · `os` · `path` · `net` · `http` · `netsec` (eBPF/netfilter) · `crypto` · `hash`
· `log` · `image` · `time` · `context` · `flags`
· `error` · `regex`.

### Dados & analytics (Parte 15)
- **`frame`** — DataFrame colunar: `from_csv`, `select`, `filter`, `group_by` (multi-chave),
  `join` (inner/left/right/outer), `pivot`, `fill_null`/`drop_null`, modo `lazy` (estilo Polars).
- **`linalg`** — `Tensor` n-dimensional: `arange`/`zeros`/`ones`/`full`/`reshape`/`permute`,
  *broadcasting* (regras NumPy), *ufuncs*, reduções por eixo, `@` (matmul), `bmm`.
- **`stats`** — `mean`/`median`/`var`/`std`/`quantile` (R-7)/`corr` (Pearson).
- **interop** — `json`/`toml`/`yaml` (árvore `Json` partilhada, com `Int(i64)` exacto e
  guardas NaN/Inf; erros com `linha:coluna`; *fuzz*-testados), `csv`, `arrow_io`
  (Arrow/Parquet, opcional), `complex`, `random` (com *seed*), **`dlpack`** (ABI C de
  interop zero-copy).

### IA / ML (Parte 16)
- **motor** — `autograd` (reverse-mode, *gradient-checked*), `nn`/`model` (Linear,
  LayerNorm, Embedding, atenção causal multi-head, **LoRA**, `seq_logprob`, **`dpo_loss`**),
  `optim` (SGD/Adam). As ops elemento-a-elemento (`add`/`sub`/`mul`/`div`) suportam
  **broadcasting NumPy** — o backward soma-reduz o gradiente de volta à forma original de
  cada operando (eixos de tamanho 1/ausentes), *gradient-checked*. Ops de **view** com
  gradientes (`reshape`/`permute`/`transpose`) reinterpretam o layout no forward e aplicam
  a operação inversa ao gradiente no backward.
- **modelos** — `gpt` (nanoGPT: treina + gera; LoRA via `enable_lora`), `tokenizer`
  (char/BPE), `dataset` (text/lines/jsonl/split).
- **pesos** — `safetensors`, `checkpoint`, `quant` (Q4), **`gguf`** (ler F32/F16 + dequant
  dos quants de bloco lineares Q8_0/Q4_0/Q4_1/Q5_0/Q5_1 **e dos K-quants Q2_K…Q6_K**
  — super-blocos de 256, *bit-a-bit* validados contra a referência ggml; dims revertidas de
  ggml para row-major), **`onnx`** (parser de protobuf próprio: grafo + pesos), `kvcache`.
- **escala** (núcleos) — **`dist`** (all_reduce/all_gather/broadcast; data-parallel ≡
  full-batch), **`vllm`** (KV-cache paginado + continuous batching), **`zero`**
  (sharding do optimizador estilo DeepSpeed; ZeRO-1 ≡ Adam, 1/N memória).

## 9. A pilha de IA (camadas)

```
autograd (Var, backward, gradient-checked; broadcasting + view backward)
  └─ nn / model (camadas treináveis: Linear, LayerNorm, atenção, LoRA, dpo_loss)
       └─ gpt (embedding + blocos pre-norm + head)  ──→ train() / generate()
            └─ interop: safetensors / gguf / onnx / dlpack
            └─ especialização: LoRA (PEFT), dpo_loss (TRL)
            └─ escala (núcleos): dist / vllm / zero
```

O caminho **sem LoRA** é byte-idêntico ao original (o nanoGPT reproduz a mesma geração); a
LoRA é opt-in e congela a base.

## 10. Fronteira núcleo vs. produção (honesto)

Implementado e testado é o **algoritmo**; o *runtime* de produção é integração:

| Domínio | Núcleo (implementado + testado) | Produção (roteiro) |
|---|---|---|
| Execução | interpretador de bytecode **+ JIT LLVM (subset, testado `jit_equivalence`) + AOT `ayize build --native` (subset, == `ayize run`)** | backend LLVM nativo de **cobertura total** (`ayize-compiler`) — ver §3 e AEP-0019 para o subset já entregue vs o que falta |
| Numérico | CPU `f64` (dupla precisão) **+ kernels GPU `f32` reais (wgpu+CUDA): matmul+bias+act, flash-attn (fwd **+ backward**), softmax+CE, int8 GEMM (plain+4×packed), paged-attn, batched matmul (`bmm` n-d)** | tiling autosintonizado; f16/bf16 |
| Distribuído | colectivas (`dist`), data-parallel ≡ full-batch, **transporte por sockets TCP (estrela+ring) e MPI (FFI)** | NCCL multi-GPU |
| Serving | KV-cache paginado + escalonador + **`PagedAttention` (KV físico + decode incremental sobre os blocos == atenção contígua, testado)** + kernel `flash_attention_paged` no HAL | batching contínuo multi-sequência no `decode` |
| ZeRO | sharding + modelo de memória (`zero`) | scatter/gather entre nós |
| ONNX | leitor (grafo + pesos) | execução completa de todos os ops |
| GGUF | F32/F16 + quants lineares (Q8_0…Q5_1) + **K-quants Q2_K…Q6_K** (bit-a-bit vs ggml) | — |
| Config | JSON/TOML/YAML | YAML avançado (âncoras, escalares de bloco, multi-doc) |

## 11. Invariantes mantidos

- **Sem deps** (exceto rustls/parquet opcionais). A feature `sql` é opcional sem deps novas
  (gate de compilação dos drivers); está no *default* do CLI, removível com `--no-default-features`.
- **Sem pânico em input não-confiável**: `gguf`/`toml`/`yaml`/`json`/`onnx` têm *fuzz* +
  limites de profundidade (`MAX_DEPTH`) e de alocação (caps; aritmética `checked_*`).
- **Inteiros lossless**: JSON/TOML/YAML preservam `i64` (variante `Json::Int`); floats
  redondos mantêm o ponto; NaN/Inf → sentinela válida do formato (em JSON, que não a tem, é `E0535`).
- **Reprodutibilidade**: *seeds* explícitos; o treino é determinístico.
- **Correção numérica**: cada op do autograd (incl. `dpo_loss`, broadcasting e as ops de
  view `reshape`/`permute`/`transpose`) é *gradient-checked* contra diferenças finitas.
- **CI verde + clippy 0** em cada release.
