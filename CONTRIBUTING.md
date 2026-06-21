# Contribuir para o Ayize

Obrigado pelo interesse! O Ayize é uma linguagem *LLM-native* com uma implementação
de referência em Rust. Issues e pull requests são bem-vindos.

## Mudanças pequenas vs. substanciais

- **Pequenas** (correções de *bug*, docs, testes, refactors internos, exemplos,
  desempenho sem mudança observável): abre um PR diretamente.
- **Substanciais** (nova sintaxe/semântica, novo módulo ou mudança da sua superfície
  pública, quebra de compatibilidade, mudança de processo): seguem o processo
  **[AEP](docs/aep/AEP-0001.md)** — uma proposta especificada e aprovada pelo
  [Ayize Steering Committee](GOVERNANCE.md) **antes** da implementação (regra
  *spec-first*). Começa por uma *issue* de discussão.

## Começar

```console
$ git clone https://github.com/angolardevops/ayize.git
$ cd ayize/ayize-lang
$ cargo build
$ cargo test
```

A estrutura do repositório e da linguagem está no [README](README.md); a referência
da linguagem em [docs/LANGUAGE.md](docs/LANGUAGE.md).

## Antes de submeter um PR

A CI corre as verificações abaixo numa matriz de *features* — corre as essenciais
localmente primeiro (a partir de `ayize-lang/`):

```console
$ cargo test --workspace --all-targets
$ cargo clippy --workspace --all-targets -- -D warnings   # a árvore mantém 0 avisos
$ cargo bench --no-run --workspace                         # os benches têm de compilar
```

A matriz de CI tem ainda: `conformance` (AEP-2), `jit-equiv` (AEP-5, com LLVM 18),
`fuzz-smoke` (testes `fuzz_*` de input hostil) e `cargo-deny` (licenças/advisories/
*supply-chain*; ver `deny.toml`). O *toolchain* está fixo em `rust-toolchain.toml`
(MSRV = canal estável pinado), com `rustfmt.toml`/`clippy.toml` no mesmo nível.

> **Features opcionais (GPU/JIT):** `gpu-wgpu` (em `ayize-hal`) e `llvm`/`jit`
> (backend compilado) são opcionais e fora do build base/CI. O backend JIT requer o
> LLVM 18 e **LTO desligado** ao construir (o JIT do LLVM segfaulta com thin-LTO):
> `LLVM_SYS_181_PREFIX=/usr/lib/llvm-18 CARGO_PROFILE_RELEASE_LTO=off cargo install
> --path crates/ayize-cli --features jit`.

> **Formatação:** o `cargo fmt` **não** está enforçado na CI por agora. Alguns
> ficheiros têm alinhamento manual deliberado (ex.: o `enum Token` em
> `crates/ayize-lexer/src/token.rs`); correr `cargo fmt` no workspace inteiro
> reformata-os e gera ruído. Formata apenas os ficheiros que tocaste e segue o
> estilo do código à volta. (Normalizar a formatação é um trabalho futuro.)

## Princípios (não-negociáveis)

Qualquer contribuição deve respeitar os pilares da linguagem:

- **O erro aponta a causa raiz** — nunca uma falha silenciosa. Erros de runtime têm
  um código (`Exxxx`) e uma mensagem clara; erros novos seguem
  [docs/ERRORS.md](docs/ERRORS.md) (usa um código livre, não reutilizes).
- **Mensagens de erro em inglês** — o tutor e os docs podem ser em PT, mas toda a
  mensagem que o compilador/runtime emite é em inglês (consistência).
- **Determinismo** — mesmo input, mesma saída (incl. inicialização e amostragem com
  seed explícita).
- **Segurança por omissão** — sem overflow silencioso, com limites contra DoS, e
  nunca cripto à mão.
- **Honestidade** — exemplos na documentação e no tutor têm de **correr de verdade**
  e bater certo com a fonte.

## Estilo de commits

- Um branch + um PR por tópico fechado; *squash-merge* para `main`.
- Mensagens de commit descritivas (o quê e porquê).

## Testes

Cada funcionalidade nova traz um teste. Para código de linguagem, prefere um teste
de integração no `ayize-driver` que corra `.az` real (ver os testes em
`crates/ayize-driver/src/lib.rs`). Para a stdlib, um teste unitário no crate.

## Código de conduta

Ao participar, concordas com o [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
