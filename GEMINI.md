# Ayize — contexto para Gemini Code Assist

> Referência completa em `AGENTS.md`. Este ficheiro contém o essencial para o Gemini.

## Projecto

**Ayize** é uma linguagem de programação AI-native escrita em Rust. Dois eixos:
- `ayize-lang/` — o produto (interpretador, compilador, stdlib, CLI)
- `partes/*.html` — o tutor que ensina Rust construindo a Ayize

Binário: `~/.ayize/bin/ayize` · Docs: `ayize serve doc` (linguagem) / `ayize serve dev --az` (Rust internals)

## Os 6 princípios de design

1. **Simplicity** (Pike) — poucos primitivos ortogonais; menos features, mais composição
2. **Readability** (Guido) — uma forma óbvia; erros `E0xxx` com causa raiz
3. **Safety** (Graydon) — `Result<T,E>` como valores; sem pânico, sem silêncio
4. **Data ergonomics** (McKinney) — batch > loops; `Frame`, `Tensor`, interop Arrow/CSV/Parquet
5. **Numeric core** (Hugunin) — arrays n-d de 1ª classe; broadcasting; `@` diferenciável
6. **ML correctness** (Raschka) — math verificada por gradient checking; doc honesta

## Invariantes que NUNCA quebram

- `cargo test -p ayize-cli -- conformance` passa sem regressões
- `cargo test -p ayize-stdlib -- gradcheck` passa, com mais de 0 testes (`-- gradient` corre zero)
- Toda mudança de API → exemplo executável em `doc/index.html` na mesma PR
- Zero dependências externas para o utilizador final

## Crates principais

```
ayize-interp/src/
  value.rs     — enum Value (todos os tipos de runtime)
  sched.rs     — scheduler CSP cooperativo (Arc/Mutex/Condvar)
  vm/          — motor de bytecode (corre todas as funções)
  eval.rs      — operações sobre valores
  modules.rs   — ponte stdlib→Value (~7 kloc)

ayize-stdlib/src/
  autograd.rs  — reverse-mode autograd (gradient-checked)
  gpt.rs       — transformer multi-camada (QKV separados v0.3)
  linalg.rs    — Tensor n-d + broadcasting

ayize-compiler/src/
  mir.rs       — IR tipada (Ty::Dynamic vs Ty::Unsupported)
  lower.rs     — lowering AST→MIR

ayize-hal/src/
  lib.rs       — trait Device (CPU/wgpu/CUDA)

ayize-cli/src/
  main.rs      — toolchain: run/repl/fmt/test/serve/completions
  doc/index.html — docs da linguagem (embebido no binário)
  doc/dev.html   — internals Rust (embebido no binário)
```

## Comandos essenciais

```bash
cargo test --workspace                          # suite completa
cargo test -p ayize-cli -- conformance          # conformance end-to-end
cargo build --release -p ayize-cli              # build release
ayize serve doc                                 # docs da linguagem
ayize serve dev --az                            # internals com .az side-by-side
```

## Plano e ramos

- O plano em vigor é `docs/PLANO.md`; o estado de cada AEP está em `docs/aep/README.md`
- O trabalho junta-se na `develop`; a `main` segue-a. `push` só com ordem do mantenedor
- Nunca `cargo fmt`: o repositório não o segue

## Estilo

- **Rust:** `Result<T, String>` em funções de stdlib; sem `unwrap()` em produção; `clippy::all`
- **Ayize:** named args em construtores ≥3 params; `train/infer/embed` (não `.train()`); `?` para erros
- **HTML:** keywords v0.3 no regex do highlighter; exemplos nunca comentados
