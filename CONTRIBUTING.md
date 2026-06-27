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

## Como a linguagem é construída — guia técnico para contribuidores

Esta secção explica a arquitectura interna do Ayize de forma suficientemente
detalhada para que um contribuidor consiga adicionar uma nova feature à linguagem
de ponta a ponta, seguindo o mesmo padrão das features existentes.

### Pipeline do compilador

```
.az source
    │
    ▼
ayize-lexer     — tokenização (logos DFA)
    │
    ▼
ayize-parser    — AST (Pratt parser)
    │
    ├──▶ ayize-sema    — resolução de nomes + lints
    ├──▶ ayize-typeck  — verificação de tipos (gradual)
    │
    ▼
ayize-interp    — avaliador tree-walking (caminho primário)
    │
    └──▶ ayize-compiler / ayize-driver   — backend nativo (subset compilável)
```

O interpretador (`ayize-interp`) é o caminho primário — cobre 100% da linguagem.
O backend nativo (`ayize-compiler`) cobre um subset e faz *fallback* ao
interpretador quando encontra uma expressão fora do subset.

### Adicionar uma nova keyword

1. **`crates/ayize-lexer/src/token.rs`** — adicionar `#[token("nova")] Nova,`
   ao enum `Token`. Os tokens têm prioridade sobre identificadores (maximal munch).

2. **`crates/ayize-parser/src/expr.rs`** — adicionar a nova keyword a
   `keyword_text()` para que possa ser usada como nome de membro depois de `.`
   (ex.: `obj.nova()`).

### Adicionar uma nova expressão (`Expr`)

**Exemplo de referência:** `Expr::Train` / `Expr::Infer` (AEP-0027)

**Ficheiros a modificar (ordem recomendada):**

| Ficheiro | O que fazer |
|----------|------------|
| `ayize-parser/src/ast.rs` | Adicionar o novo variante ao enum `Expr` |
| `ayize-parser/src/expr.rs` | Parsear o novo token em `parse_primary` |
| `ayize-interp/src/eval.rs` | Avaliar o novo `Expr` em `eval_expr` |
| `ayize-sema/src/resolver.rs` | Resolver variáveis livres — `resolve_expr` |
| `ayize-sema/src/lints.rs` | Analisar em `walk_expr` (lints, dead-code, etc.) |
| `ayize-lsp/src/lib.rs` | Recolher usos em `collect_uses_expr` |
| `ayize-typeck/src/program.rs` | Recolher nomes em `collect_names_expr` |
| `ayize-interp/src/parallel.rs` | Analisar capturas em `walk_expr` |
| `ayize-compiler/src/lower.rs` | `free_in_expr` + `assigned_names_in_expr` + `lower_expr` (poison se fora do subset) |
| `ayize-cli/src/fmt.rs` | Formatar em `fmt_expr` |

A Rust exige exaustividade nos `match` — o compilador vai dizer-te exactamente
quais ficheiros ficam a faltar.

**Padrão para walkers (sema/lints/lsp/typeck/parallel/compiler):**

```rust
// Para expr com subexpressões internas:
Expr::NovaExpr { inner1, inner2 } => {
    walk_expr(inner1, ...);
    walk_expr(inner2, ...);
}
// Para expr com lista de pares (config blocks):
Expr::TrainLike { model, config } => {
    walk_expr(model, ...);
    for (_, e) in config { walk_expr(e, ...); }
}
```

### Adicionar um novo `CallArg` (args nomeados em stdlib)

Para que uma função nativa aceite args nomeados, usa os helpers em `modules.rs`:

```rust
fn minha_funcao(args: &[Value]) -> Result<Value, String> {
    let (pos, kw) = extract_kwargs(args);
    let n    = kw_int(&kw, "num_classes", pos, 0, "minha_funcao")?;
    let lr   = kw_float(&kw, "lr", pos, 1, Some(0.01), "minha_funcao")?;
    // ...
}
```

`extract_kwargs` separa os args posicionais do map de kwargs (último arg se for
`Value::Map`). `kw_int` e `kw_float` procuram primeiro no map, depois na posição
posicional — retrocompatibilidade garantida.

### Adicionar um novo método a um tipo stdlib

Os tipos nativos (ex.: `Gpt`, `Classifier`) são geridos em
`crates/ayize-interp/src/modules.rs` na função `call_method`:

```rust
"Gpt" => data.downcast_ref::<ayize_stdlib::gpt::Gpt>()
    .map(|g| gpt_method(g, method, args)),
```

Adicionar um novo método é só adicionar um braço ao `match method` em
`gpt_method` (ou o equivalente para outro tipo). Para devolver um struct tipado
(como `TrainResult`), usa `make_struct`:

```rust
Ok(make_struct("TrainResult", vec![
    ("accuracy", Value::Float(acc)),
    ("loss",     Value::Float(loss)),
    ("epochs",   Value::Int(epochs as i64)),
]))
```

O struct é acessível em `.az` via `result.accuracy` (field access em `Value::Struct`).

### Registar um novo módulo stdlib

Em `modules.rs`, na função `resolve_module`:

```rust
"meu_modulo" => Some(module("meu_modulo", &[
    ("funcao_a", funcao_a),
    ("funcao_b", funcao_b),
])),
```

Adicionar também à lista `KNOWN_MODULES` (linha ~20) para que o LSP e o
*organize-imports* reconheçam o módulo.

### Convenções de código

- **Mensagens de erro**: usar `crate::codes::err(Code::Exxxx, "mensagem em inglês")`.
  Escolher um código livre em `docs/ERRORS.md`.
- **Testes de integração**: adicionar a `crates/ayize-driver/src/lib.rs` um teste
  que corra `.az` real e verifique stdout. Ver testes existentes como modelo.
- **Sem `unwrap()`** em código de produção — usar `?`, `.ok_or_else(||...)` ou
  tratar o erro explicitamente.
- **Zero avisos de clippy** — a CI falha em qualquer aviso.

### Processo AEP para features novas

Qualquer nova sintaxe ou semântica começa com um AEP (Ayize Enhancement Proposal)
em `docs/aep/`. O template está em `docs/aep/AEP-0001.md`. O processo é:

1. **Issue de discussão** — proposta de alto nível, motivação, alternativas.
2. **AEP Draft** — especificação completa: sintaxe, semântica, exemplos,
   retrocompatibilidade, impacto no compilador/runtime.
3. **Review** — steering committee e comunidade.
4. **Accepted** → implementação.
5. **Final** — após implementação completa e testes.

O número do AEP é atribuído por ordem de criação (próximo livre: AEP-0028).

## Código de conduta

Ao participar, concordas com o [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
