# Avaliação de prontidão — dezembro de 2026

> **Pergunta:** a Ayize está pronta para ser *"uma linguagem para treinar LLMs de
> milhares de milhões de parâmetros, optimizada para CPU, GPU e NPU (isoladas ou em
> conjunto), com consumo de energia mínimo, sem datacenter, interpretada como Python e
> compilada"*?
>
> **Resposta curta: não.** A Ayize tem hoje uma base sólida e honesta (linguagem,
> toolchain, autograd verificado, kernels GPU validados, interop de pesos), mas a escala
> prometida exige mudanças **estruturais** no núcleo numérico, não apenas mais
> funcionalidades. As decisões para lá chegar estão nos [ADRs](adr/README.md).
>
> Base da avaliação: commit `2b3de69` (branch `fix/altos-auditoria`), binário release
> local, Apple M5 Pro. Números marcados *(medido)* foram corridos para este documento;
> os restantes são estimativas de ordem de grandeza, com a conta à vista.

---

## 1. A visão, decomposta em afirmações verificáveis

| # | Afirmação da visão | Estado hoje | Veredicto |
|---|---|---|---|
| V1 | Interpretada "como Python" (REPL, iteração rápida, tipagem gradual) | Interpretador *tree-walking*, REPL, `ayize check` com tipos graduais | ✅ **Entregue** |
| V2 | Compilada | JIT LLVM (subset numérico) + AOT `ayize build --native` (núcleo da linguagem); stdlib no nativo parcial (AEP-22) | 🟡 **Parcial** — compila o *programa hospedeiro*, não os kernels |
| V3 | "Compilada com Rust e Golang" | Implementação 100% Rust. Go só inspira: CSP (`chan`, `select`, `spawn go`), toolchain única, `go install`-style | ⚠️ **Mal formulada** — ver [ADR-0002](adr/0002-modelo-de-execucao.md) |
| V4 | O melhor de Go, Rust e Python | Go: CSP + binário único ✅. Rust: erros-como-valores, aritmética verificada, sem UB ✅. Python: REPL, baterias incluídas ✅ | ✅ **Entregue ao nível da linguagem** |
| V5 | Treinar LLMs "de alta complexidade e robustos" | Pipeline completo (tokenizer → GPT → Adam → geração → safetensors → LoRA) em modelos de **~10⁴ parâmetros** | 🟡 **Correcto, mas em escala de brinquedo** |
| V6 | "Milhares de milhões de parâmetros" | Nenhum caminho de memória para >~10⁹ (ver §3) | ❌ **Não suportado** |
| V7 | CPU | matmul f64 multi-núcleo ≈ **90–100 GFLOP/s** *(medido, 2048², M5 Pro)* | ✅ **Entregue** (sem SIMD explícito nem bf16) |
| V8 | GPU | wgpu (Vulkan/Metal/DX12) + CUDA/NVRTC; flash-attn fwd+bwd, int8 GEMM, f16/bf16 GEMM (CUDA), treino residente; kernels **f32** | 🟡 **Parcial** — kernels validados, sem tiling afinado nem armazenamento de baixa precisão |
| V9 | NPU | `Device` diz "CPU, GPU ou NPU implementam isto"; **nenhuma** implementação, nenhum SDK | ❌ **Inexistente** |
| V10 | CPU + GPU + NPU **em conjunto** | `best_device()` escolhe **um** device (CUDA → wgpu → CPU) | ❌ **Inexistente** |
| V11 | Consumo de energia minimizado | Medição desde o ADR-0010: `ayize bench train` com IOReport/RAPL; linha de base em [BENCHMARKS.md](BENCHMARKS.md) (CPU: ~40–44 mJ/token num GPT de 12 M). Sem comparação ainda | 🟡 **Medido, não optimizado** |
| V12 | Sem datacenter para modelos de milhares de milhões | Contradiz a física do problema para pré-treino do zero (ver §4) | ❌ **Reformular** |

## 2. O que já está sólido (não deitar fora)

- **Correcção verificável:** os testes `gradcheck_*` no autograd/model; conformance suite como
  fonte de verdade; kernels GPU testados contra a referência CPU e deterministas.
- **Interop real:** pesos F16/BF16, GGUF K-quants, checkpoints HF Llama (GQA), tokenizers BPE
  byte-level e SentencePiece, safetensors.
- **Arquitecturas modernas:** RMSNorm, RoPE, SwiGLU, atenção com máscara, KV-cache, paged-attention.
- **Escala — algoritmos certos, transporte parcial:** ZeRO-1 (em processo), colectivas TCP
  estrela/ring, MPI por FFI. Falta NCCL.
- **Linguagem:** erros-como-valores, determinismo, CSP, toolchain única — o diferencial real.

## 3. Os bloqueadores estruturais (por ordem de impacto)

### B1 — O tensor é `Vec<f64>` no host
`linalg::Tensor { shape: Vec<usize>, data: Vec<f64> }`. Consequências:

| Estado por parâmetro (Adam) | Hoje (f64 em tudo) | Alvo (bf16 + master f32) |
|---|---|---|
| pesos | 8 B | 2 B (+4 B master) |
| gradientes | 8 B | 2 B |
| momentos Adam (m, v) | 16 B | 8 B |
| **total** | **32 B** | **16 B** |
| modelo de 1 B parâmetros | **32 GB** antes das activações | 16 GB |
| modelo de 7 B parâmetros | 224 GB | 112 GB → exige ZeRO-3/offload |

Sem *strides*, cada `transpose`/`permute` copia. Sem *dtype*, não há bf16/int4 no treino.
Os kernels GPU são f32, por isso cada fronteira host↔device converte f64↔f32.
→ [ADR-0003](adr/0003-nucleo-tensorial.md), [ADR-0005](adr/0005-precisao-mista-e-quantizacao.md).

### B2 — O autograd é `Rc<RefCell<Node>>`
Um grafo de nós com contagem de referências, `!Send`. Não paraleliza entre threads, aloca por
operação, e não há recomputação de activações (*activation checkpointing*) — o factor que decide
se um modelo cabe na memória. → [ADR-0004](adr/0004-autograd-v2.md).

### B3 — O HAL é uma trait de duas funções síncronas
`Device { add(&[f32],&[f32]) -> Vec<f32>; matmul(...) -> Vec<f32> }`: devolve `Vec` do host, sem
buffers persistentes, sem *streams*, sem alocador, sem consulta de capacidades por op. Os caminhos
residentes existem, mas ao lado da trait, não através dela. Não há como acrescentar NPU ou
execução heterogénea sobre esta abstracção. → [ADR-0006](adr/0006-hal-v2.md).

### B4 — Nenhuma medição de energia nem de MFU
Sem números de *tokens/s*, MFU (*model FLOPs utilization*) ou J/token, qualquer afirmação de
eficiência é *overclaiming* (invariante 5 do `AGENTS.md`). → [ADR-0010](adr/0010-energia-medida.md).

### B5 — Escala multi-nó incompleta
Sem NCCL, sem ZeRO-2/3 com transporte real, sem paralelismo de tensor/pipeline.
→ [ADR-0009](adr/0009-escala-multi-no.md).

## 4. A conta que delimita a promessa

Custo de pré-treino ≈ `6 · N · D` FLOPs (N = parâmetros, D = tokens; regra de Kaplan/Chinchilla,
com D ≈ 20·N para treino *compute-optimal*).

| Modelo | D (tokens) | FLOPs | 1 CPU a 0,1 TFLOP/s | 1 GPU de consumo a ~50 TFLOP/s efectivos* |
|---|---|---|---|---|
| 10 M | 200 M | 1,2·10¹⁶ | ~1,4 dias | ~4 min |
| 124 M (GPT-2 small) | 2,5 B | 1,8·10¹⁸ | ~210 dias | ~10 h |
| 1 B | 20 B | 1,2·10²⁰ | ~38 anos | ~28 dias |
| 7 B | 140 B | 5,9·10²¹ | — | ~4 anos |

\* Ordem de grandeza: GPU de consumo moderna em bf16 com ~40–50 % de MFU. Não medido.

**Medido (2026-12-20):** o preset `gpt2-124m` do `ayize bench train` corre a 60 tokens/s e
0,60 J/token no CPU de um Apple M5 Pro. A esse ritmo, o treino do 124M levaria ~480 dias e
~420 kWh: a coluna do CPU acima é optimista por um factor de ~2. Ver
[BENCHMARKS.md](BENCHMARKS.md#gpt-2-124m-gpt2-124m).

**Conclusão honesta:** nenhuma linguagem — nem com kernels perfeitos — pré-treina do zero um modelo
de milhares de milhões de parâmetros num só computador pessoal em tempo útil. O que **é** alcançável
sem datacenter, e é a promessa que a Ayize pode cumprir:

1. **Pré-treinar do zero até ~10⁸–10⁹ parâmetros** num nó com 1–8 GPUs.
2. **Afinar (LoRA/QLoRA) modelos de 10⁹–10¹⁰ parâmetros** numa única GPU de consumo — a base
   quantizada em 4 bits ocupa ~0,5 B/parâmetro (7 B → ~4 GB), e só os adaptadores treinam.
3. **Servir/inferir** esses modelos em CPU, GPU ou NPU, com quantização.
4. **Pré-treinar 10⁹+ do zero em multi-nó** (dezenas a centenas de GPUs) — já não é "sem
   datacenter", é "sem um framework de datacenter".

## 5. Declaração revista (proposta)

A declaração original mistura objectivo, mecanismo e uma afirmação fisicamente impossível. Proposta
(detalhada em [ADR-0001](adr/0001-ambito-e-declaracao.md)):

> **A Ayize é uma linguagem para escrever, treinar, afinar e servir modelos de linguagem —
> legível como Python, segura como Rust, concorrente como Go.** O mesmo programa corre
> interpretado para iterar e compilado para distribuir, em CPU ou GPU, com resultados
> reprodutíveis e erros que nunca são silenciosos.

Removido, por não ser verificável ou ser falso hoje: *"milhares de milhões de parâmetros sem
datacenter"*, *"NPU"*, *"em conjunto"*, *"energia mínima"*, *"compilada com Golang"*. Cada um volta
à declaração **quando o critério de aceitação do ADR correspondente passar**.

## 6. Portões de entrega (gates)

Cada portão é medível e desbloqueia uma frase na declaração pública.

| Portão | Critério de aceitação | ADRs | Desbloqueia |
|---|---|---|---|
| **G0** | Benchmark de referência publicado: tokens/s, MFU, pico de memória, J/token (CPU, wgpu, CUDA) | 0010 | qualquer número de desempenho |
| **G1** | Tensor com dtype/strides/device; autograd v2; testes `gradcheck` verdes em f32 e bf16 | 0003, 0004, 0005 | "treino em precisão mista" |
| **G2** | GPT-2 124M: logits iguais aos de referência (HF) ±1e-3 em f32; treino numa GPU até à loss de referência publicada, ≥30 % MFU. *Logits: ✅ 3,6·10⁻⁴ contra a referência f32 e 3,8·10⁻¹³ contra a f64, com o núcleo `f64` ([VALIDACAO.md](VALIDACAO.md)). Treino: ⬜* | 0003–0006 | "treina modelos de centenas de milhões de parâmetros" |
| **G3** | QLoRA de um modelo de 7–8 B numa GPU de 24 GB, com avaliação antes/depois | 0005, 0006, 0008 | "afina modelos de milhares de milhões de parâmetros numa GPU" |
| **G4** | Export para um runtime NPU (Core ML ou ONNX → QNN/OpenVINO) com paridade de logits; J/token medido | 0007, 0010 | "infere em NPU" |
| **G5** | Offload CPU↔GPU (estado do optimizador no CPU) com resultado bit-idêntico ao não-offload | 0008 | "CPU e GPU em conjunto" |
| **G6** | Pré-treino ≥1 B em 8+ GPUs via NCCL, eficiência de escala ≥80 % | 0009 | "pré-treina milhares de milhões em multi-nó" |

## 7. Redução da superfície da linguagem

A análise encontrou excesso de formas para a mesma coisa — contra o princípio *"uma forma óbvia"*
(Guido) e *"poucos primitivos ortogonais"* (Pike). Resumo; decisão em
[ADR-0011](adr/0011-reducao-da-superficie.md):

| Excesso | Hoje | Proposta |
|---|---|---|
| `type N { campos; métodos }` **e** `struct` + `impl` | duas formas de declarar registos | remover `type` de registo em v0.5 (já `W0021`) |
| `graph`, `dataset`, `checkpoint` | keywords que só criam structs inertes | remover em v0.5 (já `W0022`) |
| `train` / `finetune` / `infer` / `embed` | 4 keywords que são açúcar de `m.train()`, `m.finetune()`, `m.predict()`/`m.generate()`, `m.embed()`; `infer` escolhe o método **por tentativa** | 2 keywords: `train` (com `from:` cobre o *finetune*) e `infer` (despacho pelo tipo declarado, não por tentativa) |
| `Stmt::If`/`Stmt::Match` **e** `Expr::If`/`Expr::Match` | duas regras de avaliação para a mesma construção | uma só forma (expressão); o statement é `Stmt::Expr` |
| `Let` / `LetTuple`; `Assign` / `CompoundAssign` / `SetField` / `SetIndex` | 6 nós para 2 conceitos | `Let { pattern }` e `Assign { place, op }` |
