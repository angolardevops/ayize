# Ayize — instruções para GitHub Copilot

## O que é este projecto

**Ayize** é uma linguagem de programação AI-native escrita em Rust. O repositório tem:
- `ayize-lang/` — o compilador/interpretador/stdlib/CLI (o produto)
- `partes/*.html` — tutor que ensina Rust construindo a Ayize

## Princípios de design (os 6 revisores)

Antes de sugerir qualquer código, verifica se passa no filtro dos 6 revisores:

| Revisor | Princípio | Aplica a |
|---|---|---|
| Rob Pike | Simplicity — menos features, mais composição | CSP, `spawn`/`chan`/`select`, `|>` |
| Guido van Rossum | Readability — uma forma óbvia; erros claros | ergonomia, mensagens `E0xxx` |
| Graydon Hoare | Safety — `Result<T,E>` como valores; sem pânico | eval, scheduler, parsers |
| Wes McKinney | Data — batch > loops; APIs encadeáveis | Frame, linalg, csv/json/parquet |
| Jim Hugunin | Numeric — arrays n-d; broadcasting; `@` | Tensor, autograd, GGUF |
| Sebastian Raschka | ML — math correcta; scope honesto | GPT, treino, LoRA, docs |

## Regras de estilo — Rust

```rust
// ✓ erros como Result
pub fn parse_x(s: &str) -> Result<Value, String> {
    let n: i64 = s.parse().map_err(|e| format!("parse_x: {e}"))?;
    Ok(Value::Int(n))
}

// ✗ nunca fazer
s.parse::<i64>().unwrap()   // pânico silencioso
```

- `clippy::all` deve passar
- Comentários de módulo (`//!`) explicam o PORQUÊ
- Sem `unsafe` sem justificação inline

## Regras de estilo — Ayize (.az)

```
// ✓ named args (≥3 parâmetros)
let m = gpt.model(vocab_size: 4, seq_len: 3, embedding_dim: 16,
                  hidden_dim: 32, heads: 2, layers: 2)

// ✓ expressões AI-native
let r = train clf { data: ds, epochs: 400, lr: 0.02 }
let p = infer clf on [1, 2, 2]

// ✓ erros como valores
let n = s.to_int()?   // propaga Err; nunca ignora
```

## Ficheiros críticos — ler antes de editar

| Ficheiro | Papel |
|---|---|
| `ayize-interp/src/value.rs` | enum Value — todos os tipos de runtime |
| `ayize-interp/src/sched.rs` | scheduler CSP (Arc/Mutex/Condvar) |
| `ayize-interp/src/modules.rs` | ponte stdlib→interpretador (~7 kloc) |
| `ayize-stdlib/src/autograd.rs` | autograd reverse-mode (gradient-checked) |
| `ayize-cli/src/main.rs` | toolchain CLI |
| `ayize-cli/doc/index.html` | docs da linguagem (embebido no binário) |

## Invariantes

1. `cargo test -p ayize-cli -- conformance` — verde, sem regressões
2. `cargo test -p ayize-stdlib -- gradcheck` — verde, com mais de 0 testes (`-- gradient` corre zero)
3. Mudança de API → exemplo executável em `doc/index.html` na mesma PR
4. Binário self-contained: zero dependências externas para o utilizador
5. Assinaturas da stdlib em `ayize-parser/src/stdlib/*.azi`, com `@pure` ou `@impure`
6. Nunca `cargo fmt`: o repositório não o segue

O plano em vigor é `docs/PLANO.md`.
