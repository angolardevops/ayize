# Filosofia do Ayize — referência canónica

> Este documento é a fonte de verdade para decisões de design.
> Qualquer AI que trabalhe na Ayize deve ler e respeitar estes princípios.

---

## A ideia central

O Ayize é para a inteligência artificial o que o SQL foi para as bases de dados:
**trata a IA como conceito de primeira classe da linguagem**, não como uma biblioteca acoplada.

Tal como o SQL tem `SELECT`, `INSERT`, `UPDATE` como construtos da gramática,
o Ayize tem `train`, `infer` e `embed` como expressões da própria sintaxe.

```ayize
// Em SQL: SELECT * FROM tabela WHERE condição
// Em Ayize: train modelo com dados
let r = train clf { data: ds, epochs: 400, lr: 0.02 }
let p = infer clf on [1, 2, 2]
```

---

## Os 6 princípios (um por revisor)

### 1. Simplicity — Rob Pike
*"Complexity must earn its keep."*

- Poucos primitivos ortogonais que compõem melhor do que muitos que se sobrepõem.
- Uma feature só entra se não pode ser expressa com as existentes.
- O pipeline `|>` compõe; a concorrência CSP é estrutura, não parallelism.
- O formatter é canónico: uma forma de escrever, sem knobs.

**Aplicação:** antes de adicionar qualquer keyword, verifica se `|>` + uma função stdlib resolve.
Antes de adicionar um módulo stdlib, verifica se `json.parse` + lógica em `.az` não resolve.

### 2. Readability — Guido van Rossum
*"There should be one—and preferably only one—obvious way to do it."*

- O código deve ser previsível: a sintaxe deve revelar o comportamento.
- Erros `E0xxx` apontam à causa raiz com uma sugestão.
- O REPL é uma ferramenta de pensamento: deve preservar estado, não cair por um erro.
- Named args em construtores com ≥3 parâmetros: legibilidade > brevidade.

**Aplicação:** se dois programadores lêem o mesmo código e discordam sobre o que faz, há um problema de legibilidade. A sugestão de erro deve conter a solução.

### 3. Safety — Graydon Hoare
*"A wrong answer is worse than no answer."*

- Erros são valores: `Result(bool, Rc<Value>)` em Rust; `?` em `.az`. **Nunca silêncio.**
- O operador `?` desempacota `Ok` e propaga `Err` — nunca esconde.
- Sem `null` solto: `nil` só via `if let` ou um braço `nil` de `match` (opcional `?T`).
- Determinismo: seeds explícitas, round-robin no scheduler, ordem de inserção nos mapas.
- Sem `unsafe` sem justificação explícita. Sem `unwrap()` em código de produção.

**Aplicação:** qualquer nova função de stdlib devolve `Result<Value, String>` se pode falhar.
O scheduler usa `Arc/Mutex/Condvar` e o `FinishGuard` garante que o token é libertado mesmo em pânico.

### 4. Data ergonomics — Wes McKinney
*"The API should make the easy thing one line and the hard thing possible."*

- Batch > loops: `df.filter(…).group_by(…).to_csv()` em vez de `for row in df`.
- Interop: CSV → JSON → Arrow → Parquet com o mesmo `Frame`.
- Valores em falta (`null`) tratados explicitamente, não ignorados.
- A ponte dados↔ML é o `data.dataset([data.example(input:, label:)])`.

**Aplicação:** um novo módulo de dados deve ser encadeável (métodos devolvem o mesmo tipo)
e batch-first (operação sobre todos os elementos, não elemento-a-elemento em `.az`).

### 5. Numeric core — Jim Hugunin
*"The n-dimensional array should be a clean, first-class, general type."*

- `Tensor` é n-dimensional, não apenas 2D para ML.
- Broadcasting com regras NumPy: `[2,3] + [1,3]` → `[2,3]`.
- O operador `@` é `matmul` e é diferenciável (`Var @ Var` → autograd).
- Shapes são parte do tipo quando anotados: `tensor<f32>[2,3]` verificado em compile-time.
- Dequantização honesta: Q8/Q4 com shape reversal do GGUF.

**Aplicação:** qualquer kernel numérico novo vai para `linalg.rs` (Tensor) ou `autograd.rs` (Var).
Não duplicar entre os dois. Gradient checking é obrigatório para qualquer op nova no autograd.

### 6. ML correctness — Sebastian Raschka
*"Build it from scratch, verify it from scratch."*

- A math tem de estar certa: atenção causal, multi-head, LayerNorm, cross-entropy estável.
- Gradient checking: cada op do autograd é validada contra diferenças finitas.
- Reprodutibilidade: seed explícita = resultado idêntico byte-a-byte.
- Scope honesto: a doc diz o que o código faz, não o que gostaríamos que fizesse.
- LoRA: a base congela byte-a-byte; só os adaptadores A e B treinam.

**Aplicação:** qualquer mudança em `gpt.rs` ou `autograd.rs` tem de passar o gradient check.
Qualquer afirmação na doc ("treina um GPT real") tem de ser verificável no código.

---

## Invariantes absolutos

Estes não são negociáveis. Uma PR que viola qualquer um é rejeitada:

| # | Invariante | Como verificar |
|---|---|---|
| 1 | Erros como valores — sem pânico, sem silêncio | `grep -r "unwrap()\|panic!" crates/` — zero em produção |
| 2 | Conformance verde | `cargo test -p ayize-cli -- conformance` |
| 3 | Gradient check verde | `cargo test -p ayize-stdlib -- gradient` |
| 4 | Doc em sincronia com o código | exemplos nunca comentados; API sempre correcta |
| 5 | Zero dependências externas para o utilizador | binário self-contained |
| 6 | Scope honesto na doc | sem overclaim; roadmap distingue feito vs. planeado |

---

## Tensões e como as resolver

### Pike vs. McKinney: "cortar features" vs. "batteries included"

Pike quer poucos módulos; McKinney quer dados completos.

**Resolução:** a stdlib inclui o que resolve 80% dos casos de dados reais numa linha.
Operações de nicho ficam fora ou em módulos opcionais. O critério é: "um cientista de dados
consegue fazer o trabalho comum sem pip install?"

### Guido vs. Graydon: "legível" vs. "explícito"

Guido quer código limpo; Graydon quer erros explícitos.

**Resolução:** o operador `?` é o equilíbrio. Propaga o erro explicitamente mas é conciso.
`unwrap_or(r, 0)` é para os casos onde o default é semanticamente correcto (não para esconder erros).

### Hugunin vs. Raschka: "geral" vs. "específico para LLMs"

Hugunin quer um array n-d geral; Raschka quer um transformer correcto.

**Resolução:** o `Tensor` é geral; o `gpt.rs` usa-o. O autograd é geral; o GPT usa-o.
Nunca adicionar uma op ao `gpt.rs` que devia estar no `linalg.rs` ou `autograd.rs`.

---

## O que o Ayize NÃO é

- **Não é Python com AI:** a sintaxe é diferente, os erros são valores, sem excepções.
- **Não é Go:** sem goroutines nativas ao nível do OS — CSP cooperativo determinista.
- **Não é Rust:** a tipagem é gradual; não há ownership nem borrow checker para o utilizador.
- **Não é uma linguagem de ML apenas:** é propósito geral, com IA na gramática.
- **Não é uma wrapper de PyTorch:** o autograd é próprio, gradient-checked, sem dependências.
