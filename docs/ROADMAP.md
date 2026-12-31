# Roteiro — backend compilado (LLVM) e GPU

> A ordem do trabalho, com o que está em curso e o que falta, está no [PLANO](PLANO.md).

Este documento é honesto sobre o **estado actual** e sobre o **trabalho real** que
falta. Mantém a moldura **núcleo vs. produção** da [`ARCHITECTURE.md`](ARCHITECTURE.md)
§10: implementado e testado é o **algoritmo/subset**; o *runtime de produção* (binário
nativo, kernels GPU de topo, transporte de rede) é o plano.

## Roadmap da plataforma nativa — os quatro AEPs

O trabalho de produção do backend nativo está agora especificado em **quatro AEPs** de
desenho (estado `Draft`), que consolidam e substituem as notas vagas de "roteiro" deste
documento. Cada um é concreto ao ponto de um engenheiro poder arrancar a fase 1:

- **[AEP-19 — Backend AOT LLVM nativo](aep/AEP-0019.md).** Do JIT-subset de hoje
  (`crates/ayize-compiler/src/llvm.rs`: escalares + structs numéricos) a strings/listas/
  tuplos/enums/closures; uma **IR tipada de nível médio** (CFG/SSA) que substitui o
  `ir.rs` aritmético; **AOT** (`ayize build --native`: objecto + binário); um **runtime
  nativo** com contagem de referências a espelhar o `Rc`/`RefCell` do interpretador; e
  ABI/C-interop. Os *milestones* removem o *fallback* ao interpretador incrementalmente.
  O núcleo da linguagem está fechado (dez fatias); o último grande bloco — **chamadas à
  stdlib em código compilado** — é o [AEP-22](aep/AEP-0022.md).
- **[AEP-22 — Stdlib no backend nativo](aep/AEP-0022.md).** O caminho para a **cobertura
  AOT total**, depois do AEP-19. Uma **ponte de *marshalling* C-ABI única**
  (`ayize_rt_call`/`ayize_rt_method`) que **reutiliza a stdlib Rust já existente**
  (`ayize-stdlib` + o despacho de `crates/ayize-interp/src/modules.rs`): marshalla
  `AyValue ↔ Value`, invoca o MESMO `load_module`/`call_method` que o interpretador, e
  re-empacota — uma só ponte destrava a stdlib INTEIRA. Inclui os **handles `Object`**
  (Tensor/Var/Gpt/Frame) por *Rc-bridge* e o **trampolim** de closures
  (`parallel.map`). Hoje, um programa que chame a stdlib cai no interpretador (JIT) / dá
  erro de build (AOT); este AEP fecha esse gap.
- **[AEP-20 — Kernels GPU de produção](aep/AEP-0020.md).** Sobre os kernels wgpu+CUDA já
  validados: **tiling autosintonizado** (vs os blocos fixos 8×8 wgpu / 16×16 CUDA),
  **kernels fundidos** (matmul+bias+act; flash-attention; softmax+cross-entropy), **GEMM
  int8**, *batched*, acumulação de gradiente no kernel, **treino device-resident** (loop
  `gpt`, não só inferência) e o **kernel de paged-attention** do `vllm` (hoje só há gestão
  de memória).
- **[AEP-21 — Transporte distribuído](aep/AEP-0021.md).** Um trait **`Transport`** que
  abstrai as colectivas hoje *hard-coded* em memória no `dist.rs`/`zero.rs`; *backends*
  in-process (hoje), **MPI** (FFI `libmpi`) e **NCCL** (FFI `libnccl`, multi-GPU); ring
  all-reduce, sobreposição comm/compute, bootstrap de ranks, data-parallel + ZeRO
  multi-nó. A aceitação eleva os testes de equivalência a **multi-processo**.

## Onde estamos hoje

- A linguagem corre num **interpretador de bytecode** (`ayize-interp`) — correto,
  determinístico, mas não rápido como código nativo.
- `ayize-compiler` tem um **JIT LLVM real** (feature `llvm`/`jit`, `inkwell`,
  `src/llvm.rs`) que compila um **subset numérico** — `i64`/`f64`, aritmética verificada,
  controlo de fluxo, recursão, structs numéricos, métodos — e cai no interpretador fora
  do subset (modo híbrido, [AEP-5](aep/AEP-0005.md)). O `ir.rs`/`lower.rs` próprios
  continuam mínimos (aritméticos); unificá-los numa IR tipada é a fase 2 do
  [AEP-19](aep/AEP-0019.md). O **AOT** (`ayize build --native`) e a **MIR tipada** já
  existem, e o backend cobre todo o núcleo da linguagem (escalares, controlo de fluxo,
  strings, listas, mapas, conjuntos, tuplos, enums + `match`, `Result`/`?`, closures,
  structs). **Falta a stdlib no nativo** — uma chamada a `math`/`json`/`linalg`/… cai no
  interpretador (JIT) ou dá erro de build (AOT); é o [AEP-22](aep/AEP-0022.md).
- `ayize-hal` tem **GPU real em dois backends**: wgpu/WGSL (`gpu-wgpu`) e CUDA/NVRTC
  (`gpu-cuda`, FFI zero-dep), com matmul/add/relu/gelu/transpose/softmax/layernorm +
  *backward*; `best_device()` tenta CUDA→wgpu→CPU. Os kernels são **funcionais mas
  ingénuos** (blocos fixos, sem fusão) — a produção é o [AEP-20](aep/AEP-0020.md).
- `ayize-runtime` faz **paralelismo de CPU** (work-stealing com `std::thread`).
- A stack de IA (`linalg`, `nn`, `autograd`, `gpt`) é **real e testada**; o autograd é
  **device-aware** (forward+backward de um bloco transformer correm residentes na GPU). O
  núcleo é `f64`; os kernels GPU são `f32` (conversão na fronteira — ver AEP-20 §dtype).
- A escala (`dist`/`zero`/`vllm`) é **algoritmicamente correcta mas em-processo**: o
  transporte de rede é o [AEP-21](aep/AEP-0021.md).

O tutor reflecte tudo isto com notas de honestidade — não há sobre-promessa.

## Duas frentes independentes

É importante: **o backend LLVM e a aceleração GPU são, em larga medida,
independentes**, e servem objetivos diferentes.

### Frente A — backend compilado (LLVM/Cranelift)

Acelera **programas `.az` em geral** (a lógica que o utilizador escreve).

O obstáculo: a Ayize é **dinâmica** (valores `Rc<RefCell>`, closures, tipagem
gradual). Compilar isto para nativo não é trivial — é preciso uma representação de
valores, gestão de memória (Rc/GC) e *deopt* para o que não se consegue tipar.

Milestones realistas (caminho híbrido, como o JVM/V8):
1. ✅ **Subset numérico JIT** — funções `int` com aritmética (`+ - *`), comparações,
   `if`/`else`, `let` e **recursão** compilam para **código nativo** via LLVM
   (inkwell) e correm por JIT; o resto (strings, listas, floats, `/`, …) devolve
   `None` → cai no interpretador. Validado contra o interpretador (fib → 55,
   factorial → 720). Feature opcional `llvm`.
   - **Ligado ao CLI:** `ayize run --jit ficheiro.az` tenta o JIT e cai no
     interpretador se fora do subset (modo híbrido). Build: feature `jit` (funciona com o
     thin-LTO do perfil release: o `jit_engine` liga o MCJIT explicitamente — antes o LTO
     descartava-o e o caminho de erro do inkwell dava double free/SIGSEGV).
2. ✅ **Mais do subset** — `while`/`loop` (+`break`/`continue`), **mutação** (allocas),
   **aritmética verificada** (`+`/`-`/`*` overflow `E0521`; `/`/`%` divisão-por-zero
   e `MIN/-1` `E0501` — flag global → fallback fiel), e **`float`** (codegen tipado
   `i64`/`f64`; tipos pelas anotações; coerção int×float igual ao interpretador; `main`
   pode devolver float). Validado: fib/factorial, somas iterativas, `area(r:float)`,
   `1 + 0.5 = 1.5`, `17/5=3`, `10/0` → fallback `E0501`.
   - ✅ **structs** no JIT (campos numéricos): construção, leitura/escrita de campos,
     **métodos com `self`** (mutam o struct por referência, como o `Rc`), e structs como
     parâmetro. Structs com campos não-numéricos (ex.: `string`) caem no interpretador.
     Validado no CLI: `Conta{saldo}.deposita` compilado == interpretado (175).
   - ✅ **booleanos** `&&`/`||` (com **curto-circuito** via basic blocks + phi) e `!` —
     fiéis ao interpretador (o lado direito de `&&`/`||` só corre se necessário, por isso o
     flag de overflow não dispara à toa). Validado: `x != 0 && (10/x) > 1` com `x=0` não
     avalia a divisão.
   - ✅ **`match`** (inteiros/bool com catch-all `_`/ligação) → cadeia de comparações + saltos
     no JIT; padrões string, scrutinee não-inteiro ou sem catch-all caem no interpretador.
     Validado: `match n { 0=>…, 1=>…, _=>… }` compilado; sem `_` → fallback.
   - ✅ **`for i in start..end`** (e `..=`): a linguagem ganhou intervalos (`Expr::Range`,
     parser/sema/typeck/fmt/interp); no JIT compilam para um **loop contador** (com
     `break`/`continue`). Validado: soma de `0..10` = 45; pares com break/continue. (No
     interpretador o range materializa-se numa lista, logo `for x in [lista]` e `0..n` partilham
     o mesmo caminho.)
3. ✅ **Otimização (mem2reg + pipeline `O2`)** — antes do JIT, o módulo passa pelo pipeline
   padrão do LLVM (`module.run_passes("default<O2>", …)`): o `mem2reg` promove as allocas das
   variáveis a registos SSA (eliminando as cópias load/store do modelo de allocas) e seguem-se
   `instcombine`/`gvn`/etc. → código nativo mais rápido. Os 21 testes do JIT (fib, factorial
   iterativo, structs, float, overflow→fallback, …) continuam corretos **com O2 ligado**.
4. ⬜ Dinâmico completo (closures, valores `Rc`) fica sempre com *fallback* ao
   interpretador — é o limite natural do caminho compilado.

Decisão tomada: **inkwell (LLVM)**. Geração de código de topo; a dependência é pesada
(exige LLVM no sistema), por isso é **opcional** (feature `llvm`, fora do build base e
da CI). LLVM 18 chega para o desenvolvimento.
(Alternativa não escolhida: **Cranelift** — pure-Rust, sem LLVM no sistema.)

> Estado: o milestone 1 está feito como **primeiro corte** (JIT do subset numérico,
> testado). O caminho até ao dinâmico completo é longo; o valor incremental vem de
> alargar o subset (passo 2).

### Frente B — GPU (o verdadeiro lever para o pitch "LLM trainer")

Para **treinar LLMs**, o gargalo NÃO é a velocidade do `.az` — é o **throughput de
matmul/atenção**, que hoje vive na **stdlib em Rust**. Por isso a GPU é mais
diretamente valiosa para o pitch enterprise **e não precisa do backend LLVM
primeiro**: acelera-se a stdlib, não a linguagem.

Milestones realistas:
1. ✅ **Device GPU real no HAL** — `WgpuDevice` (feature `gpu-wgpu`); `best_device()`
   tenta a GPU e cai no CPU se não houver adapter.
2. ✅ **Matmul na GPU** — shader de compute WGSL, **testado** contra o CPU (corre num
   adapter por software, Lavapipe, quando não há GPU física → validável sem hardware).
3. 🟡 **Matmul da stdlib na GPU** — `linalg::matmul` despacha para o device GPU (via
   HAL) quando a matriz é grande (feature `gpu`, threshold `m·n·k ≥ 2^18`); como
   `ag::matmul` (autograd) passa por aqui, o **treino beneficia por arrasto**. Testado:
   GPU bate o CPU (tolerância ULP).
   - ✅ **Primitivo de residência** no HAL: `WgpuDevice::{upload, matmul_into, read,
     matmul_chain}` — buffers que ficam na GPU entre matmuls (resultado de uma é entrada
     da seguinte **sem round-trip CPU**).
   - ✅ **Consumidor na stdlib:** `linalg::matmul_chain(&[Tensor])` (feature `gpu`)
     multiplica uma cadeia `A0@A1@…@An` com os intermédios residentes (um só round-trip
     para toda a cadeia); fallback CPU sequencial sem GPU. Testado == sequencial.
   - ✅ **`DeviceTensor` (fase-1 do device-aware):** um tensor residente **composável**
     no HAL — `dev.tensor(data, r, c)` e `a.matmul(&b).matmul(&c).to_vec()`; cada passo
     devolve um tensor que fica na GPU. É o bloco sobre o qual o autograd vai assentar.
   - 🟡 **autograd device-aware** (o passo GRANDE, faseado):
     1. ✅ `DeviceTensor` tem `matmul`/`add`/`relu`/`transpose`/`softmax`/`layernorm`
        (shaders WGSL próprios, todos residentes e encadeáveis) — **todas as ops de um
        forward de transformer**. O forward de uma camada (`relu(x@w + b)`) e o backward
        de matmul (transposta) correm no device. (layernorm sem gamma/beta por agora.)
     2. 🟡 **Backward do `matmul` no device (1ª fatia):** `linalg::matmul_nt` (G@Bᵀ) e
        `matmul_tn` (Aᵀ@G) — os dois gradientes do `matmul` — fundem a transposta com o
        produto **residente na GPU** (a transposta nunca volta ao CPU). `ag::matmul` usa-os
        no backward. Validado: os *gradient checks* do autograd passam no caminho `gpu`, e
        `matmul_nt/tn` batem a referência CPU. Falta a residência **entre** ops (já a seguir).
     3. 🟡 **`Var` guarda um `DeviceTensor`, lazy:** cada nó do autograd pode ter o valor
        **só na GPU** (`value = None`) — o resultado de um `matmul` grande **não volta ao
        CPU** enquanto não for preciso. No forward, as entradas já residentes não são
        re-enviadas e o resultado fica residente; o download só acontece quando alguém chama
        `value()` (ex.: a loss final), e o backward descarrega as entradas sob procura. O
        `value` (CPU), quando presente, é a fonte de verdade (invalidado em `set_value`).
        Validado: `(A@B)@C` mantém o intermédio **lazy** na GPU (`value=None`), forward == CPU
        e backward com gradientes corretos.
        - ✅ **Todas as ops do bloco transformer residentes:** `relu`, `add`, `gelu`, `softmax`
          e `layernorm` correm na GPU quando a entrada já lá está (shaders próprios no
          `DeviceTensor` — `gelu` e `layernorm` afim com `γ`/`β`/`eps` ganharam shader) e
          devolvem resultados lazy. Regra: nunca puxar ao CPU só para uma op. O backward
          recalcula a partir do input descarregado sob procura (o gradiente analítico do
          `layernorm` é igual ao do caminho CPU). Resultado: **`matmul → ln → attn/mlp → add`
          corre forward+backward sem cópias por op** — o ganho real de treino. Validado == CPU.
        - ✅ **Backward do `matmul` 100% no device:** o gradiente passou a poder viver
          **residente** (`Grad::Dev`) e flui pela cadeia de `matmul`s **sem voltar ao CPU**.
          Cada nó tem um `backward_dev` opcional (só o `matmul` o define); o driver prefere-o
          quando o gradiente está residente. `dA=G@Bᵀ`/`dB=Aᵀ@G` calculam-se e acumulam-se no
          device (`accumulate_dev`), sem download/upload por aresta. Validado: os gradientes
          batem a referência CPU **e** o intermédio fica `Grad::Dev`. As entradas continuam
          residentes do forward.
        - ✅ **Backward 100% no device:** `matmul`, `relu`, `gelu`, `add`, `softmax` e
          `layernorm` têm todos `backward_dev` — quando o gradiente chega residente, propaga-se
          device→device sem voltar ao CPU. O `layernorm` calcula `dx` num shader por linha e
          `dγ`/`dβ` via `ones[1,n] @ (·)` (soma de colunas por `matmul`). Validado: todos os
          gradientes batem a referência CPU e os intermédios ficam `Grad::Dev`. **Um passo de
          treino de um bloco transformer corre forward+backward inteiramente na GPU**, sem
          cópias por operação — o ganho real de treino. (Fallback CPU em cada op se o gradiente
          ou a entrada não estiverem residentes.)
4. ✅ **Restantes ops no device** — softmax, layernorm, gelu, e o `backward` de todas
   (ver acima). Forward+backward de um bloco transformer correm 100% na GPU.
5. 🟡 **Backend CUDA** (`gpu-cuda`) — `CudaDevice` na mesma trait `Device`, por **FFI direto
   à driver API + NVRTC** (compila os kernels CUDA C em runtime), **sem dependências de
   terceiros**. `matmul` e `add` validados contra o CPU numa **RTX 2000 Ada real**.
   `best_device()` tenta CUDA → wgpu → CPU. 🟡 `CudaTensor` **residente** (contraparte do
   `DeviceTensor`): `dev.tensor()`, `matmul` encadeável (`a.matmul(&b).matmul(&c)` fica na GPU),
   `to_vec`, buffer libertado no `Drop`. Testado na RTX real (cadeia residente == CPU).
   `CudaTensor` tem **paridade total (forward + backward)** com o `DeviceTensor` do wgpu:
   `matmul`/`add`/`relu`/`gelu`/`transpose`/`softmax`/`layernorm_affine` (forward) e
   `mul`/`copy`/`relu_grad`/`gelu_grad`/`softmax_grad`/`ln_xhat`/`ln_grad_x` (backward) —
   kernels CUDA C via NVRTC, todos validados na RTX real contra a referência CPU.
   ✅ **Autograd ligado ao CUDA:** o tensor/device residente é escolhido por `cfg`
   (`GpuTensor`/`GpuDev`, CUDA tem prioridade) — o autograd e o `linalg` ficam **agnósticos
   ao backend** (as APIs dos dois tensores são idênticas). `cargo test --features gpu-cuda`
   corre **todo o forward+backward residente do autograd na RTX via CUDA** (177 testes, ==CPU);
   `--features gpu` corre o mesmo via wgpu/Vulkan. Feature interna `gpu-resident` liga o
   caminho; `best_device()` e os aliases preferem CUDA quando presente.
6. ⬜ **Determinismo** — reduções em GPU têm de ser reproduzíveis (pilar da Ayize).
   Nota: GPU e CPU podem diferir ao nível do ULP (FMA da GPU), por isso o determinismo
   é **por-classe-de-device** (correr sempre no mesmo tipo).

> Estado: passos 1–3 feitos como primeiro corte (matmul GPU portável e integrado na
> stdlib/autograd, testado). O ganho real de treino vem do passo 3-resident (tensores
> no device) — o trabalho grande a seguir — e o backend CUDA (passo 5).

Decisão de arquitetura (a tua):
- **wgpu (Vulkan/Metal/DX)** — portável, pure-Rust, corre em qualquer GPU; ideal
  para um OSS multi-plataforma. Menos pico de performance que CUDA.
- **cudarc / CUDA** — performance máxima em NVIDIA, mas exige o toolkit CUDA e prende
  a NVIDIA. (Nota: o ambiente de desenvolvimento actual tem GPU NVIDIA mas **sem
  toolkit CUDA**, por isso kernels CUDA não são testáveis aqui sem o instalar.)

## Recomendação

Para o objetivo declarado — **uma linguagem com potencial para empresas que adotam
LLM trainers** — a ordem de maior ROI é:

1. **GPU matmul na stdlib** (Frente B, passos 1–2) — é o que move o ponteiro do
   treino, e é independente do backend.
2. **Autograd no device** (Frente B, passos 3–4) — treino real acelerado.
3. **Backend Cranelift para o subset numérico** (Frente A) — acelera o `.az` à volta
   do treino, com builds leves.

O backend LLVM completo é necessário-mas-não-suficiente para o pitch; a GPU é o
bloqueador real. Ambas as frentes são grandes e precisam das decisões de dependência
acima antes de arrancar.

O **plano concreto** de cada frente vive agora nos AEPs de desenho: a Frente A em
[AEP-19](aep/AEP-0019.md) (AOT LLVM nativo) e [AEP-22](aep/AEP-0022.md) (stdlib no
nativo — o caminho para a cobertura AOT total), a Frente B em [AEP-20](aep/AEP-0020.md)
(kernels GPU de produção), e o transporte distribuído (a peça que falta ao `dist`/`zero`)
em [AEP-21](aep/AEP-0021.md).
