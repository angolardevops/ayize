# Ayize

[![CI](https://github.com/angolardevops/ayize/actions/workflows/ci.yml/badge.svg)](https://github.com/angolardevops/ayize/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#licença)

**Ayize** é uma linguagem de programação *LLM-native* (`.az`) — desenhada para
treinar e servir modelos de linguagem de forma legível, segura e determinística,
com uma implementação de referência em Rust.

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
  transformer, treino e geração — sem dependências de terceiros (a única é
  `rustls`, para TLS).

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

> **Reinstalar:** usa sempre `--force`. Como a versão se mantém em `0.1.0`, sem `--force` o
> `cargo install` considera-o "já instalado" e **mantém o binário antigo** (mesmo com código novo).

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
| `ayize test [ficheiro]` | corre as funções `fn test_*()` (com `assert`); exit ≠ 0 em falha |
| `ayize bench [ficheiro]` | corre as funções `fn bench_*()` e mede `ns/iter` |
| `ayize build` | constrói um executável self-contained em `./build/<nome>` |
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
fn parse_port(s) {
    if s < 0 { return Err("porta negativa") }
    return Ok(s)
}

// structs com métodos e `self`
type Conta {
    saldo: int
    fn deposita(self, x) { self.saldo = self.saldo + x  return self.saldo }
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
| [docs/SPEC.md](docs/SPEC.md) | especificação formal (gramática EBNF, semântica, tipos graduais) |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | arquitetura interna (crates, modelo de valores) |
| [docs/REPRODUCIBILITY.md](docs/REPRODUCIBILITY.md) | contrato de determinismo + validação numérica |
| [docs/PAPER.md](docs/PAPER.md) | relatório técnico citável |
| [GOVERNANCE.md](GOVERNANCE.md) · [docs/aep/](docs/aep/README.md) | governação (Ayize Steering Committee) e o processo AEP |
| [docs/ERRORS.md](docs/ERRORS.md) · [docs/ROADMAP.md](docs/ROADMAP.md) · [docs/BUILD-AN-LLM.md](docs/BUILD-AN-LLM.md) | códigos de erro · roadmap · construir um LLM |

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

Módulos disponíveis a partir de `.az`: `log`, `crypto`, `hash`, `path`, `time`,
`regex`, `random`, `math` (sqrt/exp/ln/sin/floor/abs/pow/min/max), `csv`, `json`,
`fs`, `io`, `os`, `linalg` (tensores),
`nn` (redes), `tokenizer` (char + BPE), `gpt` (nanoGPT), `http` (cliente/servidor
com TLS real). Exemplos por módulo em [`ayize-lang/examples/stdlib/`](ayize-lang/examples/stdlib/).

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

- Interpretador *tree-walking*, toolchain
  (`new/run/check/fmt/lint/test/bench/build/install/add/update/tree/publish/doc`),
  análise estática (nomes, tipos graduais, retornos, dead-code) e stdlib com 17+
  módulos chamáveis de `.az`.
- Stack de IA: tensores + autograd, nn (Linear/Embedding/LayerNorm), atenção,
  nanoGPT, tokenizer (char + BPE), Adam/SGD, safetensors (`save`/`load`), e
  **finetuning** (classificação + instrução).
- **GPU (experimental):** um device GPU portável via `wgpu` (matmul num shader de
  compute) está no HAL (feature `gpu-wgpu`). O `linalg::matmul` despacha para a GPU em
  matrizes grandes (feature `gpu` da stdlib) — e como o autograd passa por aí, o
  **treino beneficia por arrasto**. Há **tensores residentes** (`linalg::matmul_chain` e
  um `DeviceTensor` composável — `a.matmul(&b).matmul(&c)` fica na GPU). O **autograd já é
  device-aware nas duas pontas do `matmul`**: o backward funde a transposta residente na GPU,
  e cada `Var` pode reter o valor **só na GPU** (*lazy*): o resultado de um `matmul` grande
  não volta ao CPU enquanto não for preciso, e entradas já residentes não são re-enviadas. O
  `relu`, `add`, `gelu`, `softmax` e `layernorm` também correm residentes quando a entrada já
  está na GPU, por isso **um bloco transformer inteiro** (`matmul → ln → atenção/MLP → add`)
  faz o **forward e o backward** inteiramente na GPU **sem cópias por op** — todas as ops
  (`matmul`, `relu`, `gelu`, `add`, `softmax`, `layernorm`) têm forward e backward residentes,
  com o gradiente a fluir device→device. Há **dois backends GPU**: `wgpu` (portável,
  Vulkan/Metal/DX — feature `gpu`) e **CUDA** (NVIDIA, kernels nativos via NVRTC, **sem
  dependências de terceiros** — feature `gpu-cuda`). O autograd é **agnóstico ao backend**: o
  mesmo treino corre em qualquer um (`cargo … --features gpu` ou `--features gpu-cuda`), com
  CUDA a ter prioridade quando presente. Plano e detalhes em [docs/ROADMAP.md](docs/ROADMAP.md).
  Treino end-to-end na GPU a partir de `.az` (matmuls grandes despacham para o device):
  ```console
  $ cargo install --path crates/ayize-cli --features gpu-cuda --force   # ou --features gpu (wgpu)
  $ ayize run examples/stdlib/train_gpu.az                       # loss desce, treino na GPU
  ```
- **Backend compilado (experimental):** um **JIT LLVM** (via `inkwell`) compila um subset
  numérico (`int` **e `float`**, **structs** com campos numéricos + métodos, aritmética
  **verificada**, `if`/`else`, `while`/`loop`, mutação, recursão) para **código nativo** e
  corre por JIT; o resto (strings, listas, overflow, …) cai no interpretador. Tipos vêm das
  anotações, com a mesma coerção int×float. Validado: fib, factorial, `area(r: float)`,
  `Conta.deposita` (struct+método), overflow → `E0521`.
  Ligado ao CLI por `ayize run --jit ficheiro.az` (modo híbrido). Requer build com a
  feature `jit` **e LTO desligado** (interação LLVM-JIT × thin-LTO):
  ```console
  $ LLVM_SYS_181_PREFIX=/usr/lib/llvm-18 \
      CARGO_PROFILE_RELEASE_LTO=off \
      cargo install --path crates/ayize-cli --features jit --force
  $ ayize run --jit examples/fib.az
  [compilado e executado via LLVM JIT]
  Int(55)
  ```
- **Em falta / roteiro:** carregar pesos de modelos externos (ex.: GPT-2 da HF, com
  mapeamento de nomes); treino na GPU (autograd no device) + backend CUDA; backend
  compilado (LLVM/Cranelift). Plano detalhado e honesto em
  [docs/ROADMAP.md](docs/ROADMAP.md).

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
