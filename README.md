# Ayize

[![CI](https://github.com/angolardevops/ayize/actions/workflows/ci.yml/badge.svg)](https://github.com/angolardevops/ayize/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#licença)

**Ayize** (`.az`) é uma linguagem para escrever, treinar, afinar e servir modelos de
linguagem — **legível como Python, segura como Rust, concorrente como Go**. O mesmo
programa corre interpretado para iterar e compilado para distribuir, em CPU ou GPU,
com resultados reprodutíveis e erros que nunca são silenciosos. Implementação de
referência em Rust.

> Estado: implementação de referência funcional (interpretador + toolchain + stdlib
> com stack de IA). Ver [estado e roteiro](#estado).

```ayize
fn main() {
    print("Olá, Ayize!")
}
```

```console
$ ayize run hello.az
Olá, Ayize!
```

---

## Porquê

A maioria do treino de LLMs vive em Python colado com C++/CUDA. O Ayize parte de
quatro pilares não-negociáveis:

- **O erro aponta sempre a causa raiz** — nunca uma falha silenciosa. `10 / 0` é
  `[E0501] division by zero`, não `0`. Cada erro de runtime traz um **traceback**
  com função e linha.
- **Determinismo** — mesmo programa, mesma saída (incl. inicialização de pesos e
  amostragem com seed explícita).
- **Segurança por omissão** — aritmética inteira verificada (sem overflow
  silencioso), limite de recursão (anti-DoS), e rede com guarda anti-SSRF.
- **Bateria de IA incluída** — tensores com autograd reverse-mode, atenção,
  transformer, treino e geração, num binário self-contained (sem Python, sem
  runtime externo; as dependências Rust limitam-se a TLS, CLI e REPL).

## Instalar

**Rápido — binário pré-compilado (uma linha, sem Rust):**

```console
$ curl --proto '=https' --tlsv1.2 -sSf \
    https://raw.githubusercontent.com/angolardevops/ayize-releases/main/install.sh | sh
```

Descarrega o binário `ayize` (Linux x86_64) para `~/.ayize/bin` e diz-te como o pôr no
`PATH`. Depois: `ayize --help` · documentação interativa: `ayize serve doc`.

**A partir da fonte** (outras plataformas, ou para ativar o JIT LLVM / GPU CUDA·wgpu) —
precisas de [Rust](https://rustup.rs):

```console
$ git clone https://github.com/angolardevops/ayize.git
$ cd ayize/ayize-lang
$ cargo install --path crates/ayize-cli --force
```

Isto instala o binário `ayize`. Confirma com `ayize --help`.

> **Reinstalar:** usa sempre `--force`. Sem ele, o `cargo install` considera o pacote "já
> instalado" enquanto a versão não mudar e **mantém o binário antigo** (mesmo com código novo).

## Construir para outras plataformas

O `ayize build --target` gera, a partir de qualquer máquina, um executável que corre no alvo sem instalar
mais nada:

```console
$ ayize toolchain add linux-arm64
$ ayize build --target linux-arm64     # → build/linux-arm64/<nome>
```

Com `--native`, gera código nativo em vez de juntar o interpretador. Os alvos de Linux geram-se em macOS e em
Linux, sem linker instalado; os de macOS, só num Mac; os de Windows, ainda não; `wasm` só tem o interpretador:

```console
$ ayize toolchain add linux-arm64 --native
$ ayize build --native fib.az --target linux-arm64
```

> **Ainda não há pacotes publicados:** até à primeira release que os traga, o `toolchain add` dá erro.

| Alvo | Plataforma | Tier | A CI gera e corre |
|---|---|---|---|
| `linux-x64` | Linux x86-64, estático (musl) | 1 | [![linux-x64](https://github.com/angolardevops/ayize/actions/workflows/target-linux-x64.yml/badge.svg?branch=main)](https://github.com/angolardevops/ayize/actions/workflows/target-linux-x64.yml) |
| `linux-arm64` | Linux arm64, estático (musl) | 1 | [![linux-arm64](https://github.com/angolardevops/ayize/actions/workflows/target-linux-arm64.yml/badge.svg?branch=main)](https://github.com/angolardevops/ayize/actions/workflows/target-linux-arm64.yml) |
| `macos-arm64` | macOS Apple Silicon | 1 | [![macos-arm64](https://github.com/angolardevops/ayize/actions/workflows/target-macos-arm64.yml/badge.svg?branch=main)](https://github.com/angolardevops/ayize/actions/workflows/target-macos-arm64.yml) |
| `macos-x64` | macOS Intel | 2 | [![macos-x64](https://github.com/angolardevops/ayize/actions/workflows/target-macos-x64.yml/badge.svg?branch=main)](https://github.com/angolardevops/ayize/actions/workflows/target-macos-x64.yml) |
| `windows-x64` | Windows x86-64 | 2 | [![windows-x64](https://github.com/angolardevops/ayize/actions/workflows/target-windows-x64.yml/badge.svg?branch=main)](https://github.com/angolardevops/ayize/actions/workflows/target-windows-x64.yml) |
| `wasm` | WebAssembly com WASI (`wasm32-wasip1`), sem rede nem tarefas | 3 | [![wasm](https://github.com/angolardevops/ayize/actions/workflows/target-wasm.yml/badge.svg?branch=main)](https://github.com/angolardevops/ayize/actions/workflows/target-wasm.yml) |

O distintivo é a prova: só fica verde se a CI gerar a conformance para esse alvo e a **correr nele**, com o
mesmo stdout. Nos alvos com código nativo, prova também o `--native`. Tier 1 gera-se em cada um dos três hosts Tier 1; Tier 2 e 3, só em Linux. O `wasm` corre num
runtime WASI, como o [`wasmtime`](https://wasmtime.dev), e a CI corre nele a conformance que não usa rede nem tarefas. Se não estiver verde, conta com esse alvo como não suportado. Detalhes em [docs/CLI.md](docs/CLI.md#build).

## Primeiro projecto

```console
$ ayize new ola
$ cd ola
$ ayize run            # descobre o entrypoint pelo Ayize.toml
Olá, Ayize!
```

Um projecto tem um `Ayize.toml` (com a chave `entry`, default `src/main.az`), tal
como o `cargo` usa o `Cargo.toml`.

> **Novo por aqui?** Começa pelo [tour da linguagem](docs/GETTING-STARTED.md) — o
> passo intermédio entre este README e a referência completa, com cada exemplo a
> correr, em 15–20 minutos.

## A toolchain

| Comando | O que faz |
|---|---|
| `ayize new <nome>` | cria um projecto (`Ayize.toml` + `src/main.az`); com `--lib`, cria uma biblioteca |
| `ayize run [ficheiro]` | corre o programa (chama `main`) |
| `ayize check [ficheiro]` | análise estática (nomes, tipos, retornos) sem correr |
| `ayize fmt [ficheiro]` | formata o código (`--check` só verifica) |
| `ayize lint [ficheiro]` | avisos: imports/variáveis não usados, código morto, shadowing |
| `ayize test [ficheiro\|pasta]` | corre os testes de `src/` e `tests/` (sem a `main()`); exit ≠ 0 em falha |
| `ayize bench [ficheiro]` | corre as funções `fn bench_*()` e mede `ns/iter` |
| `ayize bench train` | benchmark de treino de referência: tokens/s, MFU, memória e J/token em JSON; presets `tiny`, `small` e `gpt2-124m` ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)) |
| `ayize build` | constrói um executável self-contained em `./build/<nome>`; com `--target <alvo>`, para outra plataforma |
| `ayize toolchain` | instala, lista e remove os runtimes e as bibliotecas nativas que o `build --target` usa |
| `ayize install` | constrói e instala em `~/.ayize/bin/<nome>` (estilo `go install`) |
| `ayize add <nome> …` | adiciona uma dependência local (`--path`) ou git (`--git …@<tag>`) |
| `ayize update` · `ayize tree` · `ayize publish` | re-resolve deps · grafo de deps · publica (tag git) |
| `ayize doc` | gera a referência da API (stdlib + pacote) em markdown e HTML |
| `ayize repl` · `ayize serve doc` · `ayize completions <shell>` | REPL · docs no browser · auto-completar |

Sem ficheiro, os comandos descobrem o entrypoint via `Ayize.toml`. Gestão de pacotes
(`add`/`update`/`tree`/`publish`) em detalhe em [docs/PACKAGES.md](docs/PACKAGES.md).

## A linguagem em 30 segundos

```ayize
// tipos: int, float, bool, string, list [T], tuplos, maps, structs (type)
fn classifica(n: int) -> string {
    if n < 0 { return "negativo" }
    if n == 0 { return "zero" }
    return "positivo"
}

// erros como valores: Result + o operador `?`
fn parse_port(s: int) -> Result<int, string> {
    if s < 0 { return Err("porta negativa") }
    return Ok(s)
}

// structs com métodos e `self`
struct Conta {
    saldo: int
}

impl Conta {
    fn deposita(self, x: int) -> int { self.saldo = self.saldo + x  return self.saldo }
}

fn main() {
    let xs = [3, 1, 4, 1, 5]
    for x in xs { print("x = ${x}") }          // interpolação de strings
    let (a, b) = (10, 20)                       // destructuring
    let port = unwrap_or(parse_port(8080), 0)  // 8080
    print("a=${a} b=${b} port=${port}")
}
```

Tour guiado: [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md). Referência
completa: [docs/LANGUAGE.md](docs/LANGUAGE.md). Códigos de erro:
[docs/ERRORS.md](docs/ERRORS.md).

### Documentação

| Documento | Conteúdo |
|---|---|
| [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md) | **tour da linguagem** (começa aqui) — runnable, ~15 min |
| [docs/INSTALL.md](docs/INSTALL.md) | instalar a *toolchain* e a extensão do VSCode |
| [docs/LANGUAGE.md](docs/LANGUAGE.md) | referência da linguagem |
| [docs/CONCURRENCY.md](docs/CONCURRENCY.md) · [docs/DEBUGGING.md](docs/DEBUGGING.md) · [docs/TESTING.md](docs/TESTING.md) | concorrência CSP · diagnóstico · testes & benchmarks |
| [docs/MODULES.md](docs/MODULES.md) | apêndice: todos os módulos *builtin* e as suas funções |
| [docs/PACKAGES.md](docs/PACKAGES.md) | criar um módulo do zero, `ayize add`, usar |
| [docs/SPEC.md](docs/SPEC.md) | especificação formal (gramática EBNF, semântica, tipos) |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | arquitetura interna (crates, modelo de valores) |
| [docs/REPRODUCIBILITY.md](docs/REPRODUCIBILITY.md) | contrato de determinismo + validação numérica |
| [docs/PAPER.md](docs/PAPER.md) | relatório técnico citável |
| [GOVERNANCE.md](GOVERNANCE.md) · [docs/aep/](docs/aep/README.md) | governação (Ayize Steering Committee) e o processo AEP |
| [docs/ERRORS.md](docs/ERRORS.md) · [docs/ROADMAP.md](docs/ROADMAP.md) · [docs/BUILD-AN-LLM.md](docs/BUILD-AN-LLM.md) | códigos de erro · roadmap · construir um LLM |
| [docs/PRONTIDAO-2026-12.md](docs/PRONTIDAO-2026-12.md) · [docs/adr/](docs/adr/README.md) · [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | avaliação de prontidão face à visão · decisões de arquitectura (ADRs) · benchmarks de treino medidos |

## Biblioteca padrão

Importa um módulo com `import nome` e usa-o por `nome.funcao(...)`:

```ayize
import json
import nn

fn main() {
    let dados = json.parse("{\"lr\": 0.001}")?   // parse devolve Result
    print("lr = ${dados["lr"]}")
}
```

Há cerca de 60 módulos importáveis — utilitários (`json`, `csv`, `fs`, `regex`, `http`
com TLS, `sql`, …), dados (`data`/Frame, Arrow) e IA (`linalg`, `nn`, `gpt`, `tokenizer`,
`gguf`, …). Lista completa em [docs/MODULES.md](docs/MODULES.md); exemplos por módulo
em [`ayize-lang/examples/stdlib/`](ayize-lang/examples/stdlib/).

## Construir um LLM

A stack de IA é real e testada (autograd reverse-mode verificado por *gradient
checking*) e cobre a pipeline "Build an LLM from scratch" de Sebastian Raschka —
preparação de dados, atenção causal multi-head, arquitetura transformer (LayerNorm,
GELU, MLP, residuais), pré-treino, training loop (Adam), avaliação/geração,
**gravar/carregar pesos** (safetensors: `model.save`/`.load`) e **finetuning**
(classificação + instrução). O nanoGPT treina e gera texto a partir de `.az`:

```console
$ ayize run ayize-lang/examples/stdlib/nanogpt.az
```

Guia passo-a-passo (estilo Raschka, *aprender-fazendo*):
[docs/BUILD-AN-LLM.md](docs/BUILD-AN-LLM.md).

## O curso (tutor)

O diretório [`partes/`](partes/) é um curso de 16 capítulos que **constrói o
compilador e o interpretador do zero** (lexer → parser → tipos → semântica →
interpretador → LLVM → runtime → bootstrap → toolchain → LSP → stdlib/IA). É a
documentação profunda de *como o Ayize é feito*. Abre `index.html` num browser.

> Para *aprender a usar* a linguagem, começa por este README e por
> [docs/LANGUAGE.md](docs/LANGUAGE.md). O curso em `partes/` é para quem quer
> perceber a implementação.

## Layout do repositório

```
ayize/
├── README.md            ← estás aqui
├── docs/                ← referência da linguagem e dos erros
├── index.html, partes/  ← o curso (construir o compilador)
└── ayize-lang/          ← a implementação em Rust (workspace cargo)
    ├── crates/          ← lexer, parser, sema, typeck, interp, driver, cli, stdlib…
    └── examples/        ← programas .az (incl. examples/stdlib/)
```

## Estado

| Área | Hoje | Limite actual |
|---|---|---|
| **Linguagem e toolchain** | interpretador de referência, REPL, tipos estáticos com inferência, CSP, `new/run/check/fmt/lint/test/bench/build/install/add/doc` | — |
| **Compilação** | JIT LLVM (`ayize run --jit`, subset numérico) e AOT (`ayize build --native`, núcleo da linguagem) com o contrato de equivalência do [AEP-5](docs/aep/AEP-0005.md) | chamadas à stdlib no nativo parciais ([AEP-22](docs/aep/AEP-0022.md)) |
| **Stack de IA** | autograd reverse-mode com *gradient checking*, GPT/Llama (RMSNorm, RoPE, SwiGLU, GQA), Adam, LoRA, KV-cache; pesos HF/safetensors/GGUF; tokenizers BPE e SentencePiece | núcleo tensorial em `f64` no host; modelos treinados até hoje na ordem de 10⁴ parâmetros |
| **GPU** | wgpu (Vulkan/Metal/DX12) e CUDA (NVRTC, sem SDK); flash-attention fwd+bwd, int8 e f16/bf16 GEMM, treino residente — features `gpu` / `gpu-cuda` | kernels `f32` sem tiling afinado; sem treino em precisão mista |
| **Escala** | colectivas TCP (estrela e ring), MPI, ZeRO-1 | sem NCCL nem ZeRO-2/3 |
| **Energia** | `ayize bench train` mede J/token (IOReport em macOS; RAPL e NVML em Linux) — [linha de base](docs/BENCHMARKS.md) | NVML (GPUs NVIDIA) implementado mas não validado em hardware; só o CPU tem linha de base |
| **NPU, execução CPU+GPU conjunta** | — | não implementado |

O que falta para treinar modelos de centenas de milhões a milhares de milhões de parâmetros — e
porquê — está na [avaliação de prontidão](docs/PRONTIDAO-2026-12.md); as decisões para lá chegar
estão nos [ADRs](docs/adr/README.md); o detalhe por backend em [docs/ROADMAP.md](docs/ROADMAP.md).

Treino na GPU a partir de `.az`:

```console
$ cargo install --path crates/ayize-cli --features gpu-cuda --force   # ou --features gpu (wgpu)
$ ayize run examples/stdlib/train_gpu.az
```

JIT LLVM (requer LLVM 18):

```console
$ LLVM_SYS_181_PREFIX=/usr/lib/llvm-18 \
    cargo install --path crates/ayize-cli --features jit --force
$ ayize run --jit examples/fib.az
```

## Contribuir

Issues e PRs são bem-vindos — ver [CONTRIBUTING.md](CONTRIBUTING.md) e o
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). Antes de submeter: `cargo test` e
`cargo clippy --workspace --all-targets -- -D warnings` (a árvore mantém 0 avisos),
a partir de `ayize-lang/`. A CI corre as duas em cada PR.

**Mudanças substanciais** (nova sintaxe/semântica, novo módulo, quebras de
compatibilidade) seguem o processo **[AEP](docs/aep/AEP-0001.md)** — especificadas e
aprovadas pelo [Ayize Steering Committee](GOVERNANCE.md) antes da implementação
(*spec-first*). Roteiro: **lançamento académico em ago/2026**, **abertura open-source
em 2027** com comité de assentos eleitos.

## Citar

<!-- DOI: substituir pelo badge do Zenodo quando o concept DOI for emitido (ver AEP-4):
[![DOI](https://zenodo.org/badge/DOI/10.5281/zenodo.XXXXXXX.svg)](https://doi.org/10.5281/zenodo.XXXXXXX) -->

Se usares o Ayize em trabalho académico, cita-o via [CITATION.cff](CITATION.cff)
(o GitHub mostra um botão *"Cite this repository"*). Descrição técnica citável em
[docs/PAPER.md](docs/PAPER.md); especificação formal em [docs/SPEC.md](docs/SPEC.md).
A política de arquivo citável (DOI por *release* via Zenodo) está em
[AEP-4](docs/aep/AEP-0004.md) — falta apenas a ativação do Zenodo (ação de conta).

## Licença

Licenciado sob qualquer uma das seguintes, à tua escolha:

- Apache License 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

`SPDX: MIT OR Apache-2.0`. Salvo indicação em contrário, qualquer contribuição
submetida por ti para inclusão no projeto será duplamente licenciada assim, sem
termos adicionais.
