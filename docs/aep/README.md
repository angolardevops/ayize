# AEP — Ayize Enhancement Proposals

Os **AEPs** são os documentos de desenho do Ayize: o mecanismo pelo qual mudanças
substanciais à linguagem, à biblioteca padrão e aos processos são propostas,
especificadas e adoptadas. É o equivalente do PEP (Python) / JEP (Java) / KEEP (Kotlin).

- **Como funciona o processo:** [AEP-1](AEP-0001.md).
- **Governação e o comité:** [GOVERNANCE.md](../../GOVERNANCE.md).
- **Escrever um AEP:** copia [`template.md`](template.md) e abre um PR para `docs/aep/`.

## Índice

| AEP | Título | Tipo | Estado |
|----:|---|---|---|
| [1](AEP-0001.md) | O processo AEP e a governação | Process | Active |
| [2](AEP-0002.md) | Suite de conformância executável | Process | Active |
| [3](AEP-0003.md) | Breadth numérica f64 (lstsq/pinv/rank/cond/normas) | Standards Track | Final |
| [4](AEP-0004.md) | Arquivo citável (DOI Zenodo) e relatório técnico | Process | Accepted |
| [5](AEP-0005.md) | Backend compilado (JIT LLVM) + contrato de equivalência | Standards Track | Accepted |
| [6](AEP-0006.md) | Carregar pesos de modelos reais (F16/BF16) | Standards Track | Final |
| [9](AEP-0009.md) | RMSNorm e RoPE (arquiteturas modernas) | Standards Track | Final |
| [7](AEP-0007.md) | Paralelismo multi-núcleo (`parallel.map`) | Standards Track | Aceite (parcial) |
| [8](AEP-0008.md) | K-quants do GGUF (Q2_K…Q6_K) | Standards Track | Final |
| [10](AEP-0010.md) | Execução de grafos ONNX (`onnx.run`, Fase-1) | Standards Track | Aceite (parcial) |
| [11](AEP-0011.md) | Correção de três falhas silenciosas (regex, os.exec) | Standards Track | Final |
| [12](AEP-0012.md) | Arquitetura Llama (RMSNorm+RoPE+SwiGLU) | Standards Track | Final |
| [13](AEP-0013.md) | Carregar checkpoints HuggingFace Llama (GQA, N camadas) | Standards Track | Final |
| [14](AEP-0014.md) | Tokenizer BPE byte-level (HuggingFace tokenizer.json) | Standards Track | Final |
| [15](AEP-0015.md) | Tokenizer SentencePiece (tokenizer.model — Llama-1/2, Mistral) | Standards Track | Final |
| [16](AEP-0016.md) | Builtins com foco LLM — auditoria e roadmap (uuid, sample, …) | Process | Ativo (vivo) |
| [17](AEP-0017.md) | Filas nativas (queue) — prioridade, pop bloqueante, consumo paralelo | Standards Track | Final |
| [18](AEP-0018.md) | Bases de dados (sql) — SQLite, PostgreSQL e MySQL/MariaDB, sem drivers | Standards Track | Final |
| [19](AEP-0019.md) | Backend AOT LLVM nativo (do JIT-subset ao binário nativo) | Standards Track | Draft |
| [20](AEP-0020.md) | Kernels GPU de produção (tiling, fusão, quantização, treino residente) | Standards Track | Draft |
| [21](AEP-0021.md) | Transporte distribuído (trait `Transport`; in-process/MPI/NCCL) | Standards Track | Draft |
| [22](AEP-0022.md) | Stdlib no backend nativo (ponte C-ABI; caminho para cobertura AOT total) | Standards Track | Draft |
| [23](AEP-0023.md) | Frame distribuído (scatter/gather via Arrow IPC) + Frame no backend nativo | Standards Track | Draft |
| [24](AEP-0024.md) | Generalidade n-d na GPU (broadcasting) + f16/bf16 + máscara de padding | Standards Track | Draft |
| [25](AEP-0025.md) | Completude do backend nativo (captura mutável, mutação in-place, desboxagem por tipo) | Standards Track | Draft |
| [26](AEP-0026.md) | Argumentos nomeados | Standards Track | Accepted |
| [27](AEP-0027.md) | Expressões AI-Native (train, finetune, infer, embed) | Standards Track | Accepted |
| [28](AEP-0028.md) | Evolução da linguagem — v0.3 e roadmap até v1.0 | Standards Track | Accepted |
| [29](AEP-0029.md) | Green threads para `spawn` (corrotinas, um token, carriers M) | Standards Track | Accepted (F0, F1 e F2 na `main`; `green` opt-in) |
| [30](AEP-0030.md) | Concorrência estruturada: handle de `spawn`, `task.scope`, cancelamento, timers | Standards Track | Draft |
| [31](AEP-0031.md) | Paralelismo de `spawn` (P > 1), condicionado a protótipo | Standards Track | Draft |
| [32](AEP-0032.md) | Memória previsível: colector de ciclos, fecho de handles, `AYIZE_MEMLIMIT` | Standards Track | Draft |
| [33](AEP-0033.md) | Observabilidade: `--profile`, `--trace`, `trace.span`, `runtime.stats()` | Standards Track | Draft |
| [34](AEP-0034.md) | Toolchain distribuível e multiplataforma: `build --target`, `toolchain`, `build --native` numa máquina limpa, `doctor` | Standards Track | Accepted (F1, F2, Fases 0 a 3) |
| [35](AEP-0035.md) | I/O de dados em escala: `data.scan_*` em lotes, `data.sink_*`, `s3://` | Standards Track | Draft |
| [36](AEP-0036.md) | Shuffle do Frame distribuído: `shuffle`, `group_by`/`join` distribuídos, `gather` | Standards Track | Draft |
| [37](AEP-0037.md) | FFI para C com capacidade explícita | Standards Track | Final |
| [38](AEP-0038.md) | Editions efectivas e a promessa de compatibilidade | Standards Track | Draft |
| [39](AEP-0039.md) | Tipos estáticos onde a informação existe: propagação local, exaustividade, payloads | Standards Track | Draft |
| [40](AEP-0040.md) | `http.serve` multi-núcleo: `opts.workers`, handlers isolados sobre um reactor | Standards Track | Draft |
| [41](AEP-0041.md) | O tipo `bytes`: buffers compactos com fatias sem cópia | Standards Track | Draft |
| [42](AEP-0042.md) | `task.guard`: conter um erro de execução sem perder a tarefa | Standards Track | Accepted (F1 e F2: interpretador e `--trace`) |
| [43](AEP-0043.md) | Tipagem estática com inferência e os tipos de dados de Rust e Go | Standards Track | Accepted (F1, F2, F3) |
| [44](AEP-0044.md) | Roteiro — o que falta para treinar LLMs e para serviços cloud native | Process | Draft |
| [45](AEP-0045.md) | `nn` completo: camadas, optimizadores, *clipping*, *schedules*, checkpoint de tensores | Standards Track | Draft |
| [46](AEP-0046.md) | O ciclo de treino escrito na linguagem: `data.loader`, `nn.params`, `train` configurável | Standards Track | Draft |
| [47](AEP-0047.md) | Tensores do dia-a-dia: indexação, fatias, `where`, `gather`, `cat`, `tril`, `einsum`, `no_grad` | Standards Track | Draft |
| [48](AEP-0048.md) | Ergonomia da linguagem: formatação, `const`, fatias, omissões, strings multilinha, operadores | Standards Track | Draft |
| [49](AEP-0049.md) | Stdlib de sistemas: datas e fusos, compressão, processos com pipes, `bigint` | Standards Track | Draft |
| [50](AEP-0050.md) | Serviços HTTP: (de)serialização tipada de structs e `http.router` | Standards Track | Draft |
| [51](AEP-0051.md) | Protocolos: HTTP/2, protobuf, WebSocket, sockets Unix, DNS, mTLS | Standards Track | Draft |
| [52](AEP-0052.md) | Operação em cloud: logs JSON, OTLP e `traceparent`, criptografia, credenciais, cgroups | Standards Track | Draft |
| [53](AEP-0053.md) | Ajuste fino no `train`: `from:`, `method:`, `data:`, `epochs` e `steps` | Standards Track | Accepted |
| [54](AEP-0054.md) | Tipos de função: closures anotadas e verificadas, tipos que chegam aos lambdas | Standards Track | Accepted |
| [55](AEP-0055.md) | Padrões: tuplo, struct, lista com resto, alternativa, `nil` e guardas | Standards Track | Final |
| [56](AEP-0056.md) | Funções: `fn` local, métodos como valores, `=>` com nome e o valor de um corpo | Standards Track | Accepted |
| [57](AEP-0057.md) | Dados sem mutação: `P { ..p }`, `xs + ys`, `with`/`without`, reutilização in-place | Standards Track | Accepted |
| [58](AEP-0058.md) | Pureza verificada: `@pure` por função e `@file:pure` por ficheiro | Standards Track | Accepted |
| [59](AEP-0059.md) | Chamadas em cauda garantidas, directas e mútuas | Standards Track | Accepted |
| [60](AEP-0060.md) | Combinadores: `Result`, opcionais, listas e iteradores com os mesmos nomes | Standards Track | Accepted |
| [61](AEP-0061.md) | Rede e criptografia, fase 0: `spawn` importado, fatias, ordem de strings e fecho do LE-010 | Standards Track | Accepted |
| [62](AEP-0062.md) | Rede e criptografia, fase 1: inteiros em bytes e aritmética modular | Standards Track | Accepted |
| [63](AEP-0063.md) | Rede e criptografia, fase 2: API de criptografia por tarefas, com pós-quântica | Standards Track | Accepted |
| [64](AEP-0064.md) | Rede e criptografia, fase 3: TLS pós-quântico no `net`, opções de socket e codificações | Standards Track | Accepted |
| [65](AEP-0065.md) | Rede e criptografia, fase 4: módulo `packet`, sockets raw e TUN/TAP | Standards Track | Accepted |
| [66](AEP-0066.md) | `sql` como especificação: contratos, pool, transacções e conformidade, com os drivers em pacotes | Standards Track | Accepted |
| [67](AEP-0067.md) | Correcções da toolchain: versões mínimas (MVS), `ayize test` sem `main()`, fim dos descritores `deploy`/`serve` | Standards Track | Final |
| [68](AEP-0068.md) | Gerir um projecto: `remove`, `clean`, `--offline`, `--locked`, workspaces, `ayize ci`, JSON | Standards Track | Final |
| [69](AEP-0069.md) | Contrato de modelo: `Trainable`, `Predictor`, `Generator`, `Embedder`, `Persistent`, `ayize test --model` | Standards Track | Final |
| [72](AEP-0072.md) | Operadores entre colunas, `df["coluna"]` e `Lazy` com o mesmo código | Standards Track | Final |
| [73](AEP-0073.md) | Testes: anotações com argumentos (`@cases`, `@fails`, `@timeout`…), asserções que mostram os valores, snapshots | Standards Track | Accepted |
| [74](AEP-0074.md) | `decimal` e `Monetary`: contas exactas e dinheiro em qualquer moeda | Standards Track | Accepted |
| [75](AEP-0075.md) | Tipos entre módulos: `modulo.Tipo` em anotações, literais e padrões, identidade por ficheiro, `check` para lá do `import` | Standards Track | Accepted |
| [76](AEP-0076.md) | Gráficos (`plot`) e notebook (`ayize kernel`): SVG, HTML e PNG, e Ayize no Jupyter | Standards Track | Accepted |
| [77](AEP-0077.md) | Serviços na assinatura: `needs` e `provide` | Standards Track | Draft |
| [78](AEP-0078.md) | Posse e empréstimos: `own`, `ref`, `move` e *lifetimes* inferidos | Standards Track | Draft |
| [79](AEP-0079.md) | Execução nativa por omissão: cobertura total e código para a máquina | Standards Track | Draft |
| [80](AEP-0080.md) | Tipos mais fortes com a mesma inferência: genéricos verificados, refinamentos e estreitamento | Standards Track | Draft |
| [81](AEP-0081.md) | Concorrência e paralelismo ao nível do Go: `spawn` nativo em todos os núcleos | Standards Track | Draft |
| [82](AEP-0082.md) | Baixo nível: `needs Unsafe`, módulo `mem`, disposição em memória e bibliotecas nativas | Standards Track | Draft |

> Os AEPs 54–60 são os blocos do [ADR-0012](../adr/0012-paradigma-funcional.md) (paradigma funcional).

> Os AEPs 77–82 vêm do [ADR-0013](../adr/0013-linguagem-de-sistemas.md) (linguagem de sistemas), que está em `Proposto`.
> O 77, o 79, o 80 e o 81 valem mesmo que o ADR não alargue o âmbito.

> Os AEPs 30–39 vêm do [plano de paridade de escala](../language-engineering/AYIZE_SCALE_PARITY_PLAN.md),
> que liga cada um à ADR LE que o decide e ao trabalho em curso.

> *Standards Track* (mudanças de linguagem/stdlib) seguem a regra **spec-first**: a
> especificação, a implementação de referência e os testes têm de existir antes de o
> AEP passar a `Final`.

## O que está fechado e o que falta (2026-12-31)

Revisto contra o código e o histórico da `develop`. A ordem do trabalho está no [PLANO](../PLANO.md).

**Fechados nesta revisão (`Accepted` → `Final`):** 37, 55, 67, 68, 69 e 72. Todas as fases estão no código, com
testes e a especificação escrita.

**Código completo, falta a especificação:** 53, 54, 56 a 60 e 62. As fases estão todas entregues e testadas, mas o
[SPEC.md](../SPEC.md) e o [MODULES.md](../MODULES.md) ainda não as descrevem por inteiro (`@pure`, `P { ..p }`,
chamadas em cauda, `pow_mod`…). O AEP-1 exige-o para `Final`.

**Entregues, mas ainda em `Draft`.** O código está na `main`; falta o comité aceitar o documento:

| AEP | Entregue | Fora do âmbito, ou por fazer |
|---:|---|---|
| 30 — concorrência estruturada | F1 a F3 | — |
| 33 — observabilidade | F1 a F4 | — |
| 35 — I/O de dados em escala | F1 a F4 | — |
| 41 — `bytes` | F1 a F4 | — |
| 45 — `nn` completo | F1 a F3 | — |
| 40 — `http.serve` com `opts.workers` | o reactor | paragem limpa, TLS e 24 h de *fuzzing* antes de ser o modo por omissão |

**Em curso, com fases por fazer:**

| AEP | Feito | Falta |
|---:|---|---|
| 19 a 25 — backend nativo, GPU, dados distribuídos | ver a tabela seguinte | ver a tabela seguinte |
| 29 — green threads | F0 a F3 | nada no plano; `Final` depois de uma versão publicada com `green` por omissão |
| 31 — `spawn` em vários núcleos | F0, F1 | F2 (filas locais, só se as medições o pedirem), F3 (núcleos por omissão) |
| 32 — memória previsível | F1 a F4 | F5: colector no runtime nativo |
| 34 — toolchain multiplataforma | fases 0 a 3 | publicar: chave de assinatura, `toolchain-keys.txt`, versão |
| 36 — shuffle do `Frame` | F1, F2 por TCP | F3: MPI |
| 38 — editions | F1, F2 | F3: a primeira regra por edição; F4: rever o `COMPATIBILITY.md` |
| 42 — `task.guard` | F1, F2 | F3: JIT e AOT |
| 43 — tipagem estática | F1 a F3 | **F4: escrita no ramo `feat/tipagem-estatica-f4`, por refazer sobre a `develop`**; F5, F6 |
| 46 — ciclo de treino | F1, F2 | F3 (confirmar o que o 69 já deu), F4 |
| 47 — tensores do dia-a-dia | F1 | F2, F3 |
| 48 — ergonomia | F1 a F3 | F4 a F6 |
| 49 — stdlib de sistemas | F1a | F1b, F2 a F4 |
| 50 — serviços HTTP | F1, F2 | F3, F4 |
| 61 — rede e cripto, fase 0 | tudo menos o DNS, que passou para o 64 | `Final` com o 64 F2 |
| 63 — criptografia | todas as PRs | revisão externa: até lá a API é experimental |
| 66 — `sql` como especificação | fases 1 e 2 | 3 (`sql`), 5 (conformidade), 4 (pacotes) |
| 73 — testes | PR 1 | PRs 2 a 5 |
| 74 — `decimal` e `Monetary` | F1 | F2 a F5 |
| 75 — tipos entre módulos | F1, F2 | F3 (depois do 43 F4), F4 |
| 76 — gráficos e notebook | F1 | F2 a F5 |

**Por aprovar:** 77 a 82, escritos a 2026-12-31, sem código.

**Por começar:** 51, 52 (a parte de `crypto` veio pelo 63), 64 e 65. O 44 é o roteiro que liga os AEPs 45 a 52. O 39
foi substituído pelo 43. Os números 70 (pacote de modelo) e 71 (servir e fazer deploy) estão reservados, sem documento.

## Estado de implementação por AEP — roteiro de backend / numérico / dados (19–25)

Os AEPs 19–25 estão em `Draft` mas têm **entregas parciais já lançadas e testadas**. Esta tabela é a
fonte do *entregue vs falta* por AEP (cada item entregue tem PR + testes; ver os AEPs para
detalhe). Versões: ver [CHANGELOG.md](../../CHANGELOG.md).

| AEP | Entregue (✓ testado) | Falta (roteiro) |
|----:|---|---|
| **19** — AOT nativo | subset numérico/controlo/structs/tuplos/strings+métodos, listas (HOFs + métodos de valor + `pop` dinâmico + desboxagem por tipo de elemento), Set/Map/closures, Result/`?`, `ayize build --native`, **erro AOT com código E05xx real** | captura **mutável** de closures (upvalue-cells, AEP-25 f3), `pop` escalar, IR tipada de médio nível, C-ABI |
| **20** — kernels GPU produção | matmul+bias+act fundido, flash-attn fwd+**backward**, softmax+CE, int8 GEMM (+packed), paged-attn, **bmm batched**; treino residente; **guardas de overflow/OOB** (int8-k, grid-z, alvo do CE); **gradcheck causal f64 do backward GPU ao nível autograd** (`dO` não-trivial, validado em hardware) | tiling auto-afinado |
| **21** — transporte distribuído | colectivas TCP **estrela + ring**, MPI (FFI); códigos de erro E0537 | NCCL multi-GPU |
| **22** — stdlib no nativo | ponte C-ABI genérica (math/json/io/fs/net/sql…), trampolim de callbacks (HOFs), handles de objecto (Tensor/Frame/…), **E0539** handle-na-fronteira | cobertura AOT total |
| **23** — Frame distribuído + nativo | **Frame construível no nativo** (`data.from_cols/from_rows/frame/column`) + pipelines encadeáveis; **`df.shard(rank,world)`** (alinhado com `dataset.shard`); **f2 — `Frame::all_gather` pela rede** (`Transport::all_gather_bytes` + `Frame::to_bytes`/`from_bytes`/`concat`, inverso de `shard`, testado end-to-end por TCP) | `frame.gather(root)` (recolha só no coordenador); byte-allgather NCCL/MPI; expor os colectivos de Frame no `.az` |
| **24** — n-d GPU + precisão mista | **CPU n-d geral** (bmm broadcasting NumPy, matmul/attention rank>2); **f16/bf16 GEMM CUDA validado em hardware** (RTX 2000 Ada) + fallback CPU, **exposto no `.az`** (`a.matmul_f16/bf16`, incl. **rank>2**); **máscara de padding alcançável no autograd** (`ag::attention_masked` + `model::causal_attention_masked`/`multi_head_attention_masked`, grad-zero nas chaves mascaradas) + **guarda de linha-zero** (sem NaN) no núcleo partilhado | expor a máscara no `.az` (builtin) e no GPT de produção; máscara no caminho **GPU** + backward; kernel GPU `bmm` com strides de difusão (perf); armazenamento f16 (largura de banda); wgpu `shader-f16` |
| **25** — completude do nativo | **f1** desboxagem por tipo de elemento (sum/min/max/mean/first/last/get escalares); **f2** mutação in-place de dinâmicos (`pop`) | **f3** captura mutável de closures (upvalue-cells); mutação in-place de listas escalares via dinâmico |

## Documentação organizada por AEP

Onde ler sobre cada área (a doc canónica + os AEPs que a regem):

| Área | Documento(s) | AEPs |
|---|---|---|
| **Construção do projecto** (crates, fronteira frontend→IR→backend, 3 tiers de execução) | [ARCHITECTURE.md](../ARCHITECTURE.md), [ROADMAP.md](../ROADMAP.md) | 5, 19, 22 |
| **Backend compilado** (JIT + AOT nativo) | [ARCHITECTURE.md §3](../ARCHITECTURE.md), AEP-0005/0019/0022/0025 | 5, 19, 22, 25 |
| **Linguagem** (gramática, semântica) | [SPEC.md](../SPEC.md), [LANGUAGE.md](../LANGUAGE.md) | 1, 2, 11 |
| **Stdlib / API** (Tensor, Frame, módulos) | [MODULES.md](../MODULES.md) | 3, 6, 17, 18, 23, 24 |
| **Numérico / ML** (n-d, precisão mista, GPU, treino) | [MODULES.md](../MODULES.md), AEP-0020/0024 | 9, 12, 20, 24 |
| **Dados** (Frame, Arrow, distribuído) | [MODULES.md](../MODULES.md), AEP-0023 | 18, 23 |
| **Reprodutibilidade / precisão** | [REPRODUCIBILITY.md](../REPRODUCIBILITY.md) | 20, 24 |
| **Erros** (catálogo E05xx) | [ERRORS.md](../ERRORS.md) | 11, 22, 24 |
| **Toolchain / pacotes** | [PACKAGES.md](../PACKAGES.md), [CLI.md](../CLI.md) | 4 |
| **Pesos / interop de modelos** | AEP-0006/0008/0010/0013/0014/0015 | 6, 8, 10, 13, 14, 15 |

## Estados

`Draft` → `Review` → `Accepted` → `Final` · ou `Rejected` / `Withdrawn` / `Deferred` /
`Superseded`. AEPs de processo em vigor contínuo ficam `Active`.
