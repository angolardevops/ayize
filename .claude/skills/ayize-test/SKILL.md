---
name: ayize-test
description: Write, run, and maintain Ayize conformance tests — the executable specification of the language. Use when adding a new language feature, fixing a bug, or auditing test coverage for a specific area (concurrency, AI-native, stdlib module, error codes).
---

# ayize-test — testes de conformance da Ayize

A suite de conformance (`conformance/*.az + *.out`) é a **fonte de verdade** da linguagem.
Um comportamento só está especificado quando tem um test. Uma correcção sem test pode regredir.

## Anatomia de um teste de conformance

```
conformance/
├── 01-arithmetic.az      ← programa Ayize
├── 01-arithmetic.out     ← saída esperada (exacta, byte-a-byte)
├── 02-control.az
├── 02-control.out
└── …
```

**Regra:** o nome é `NN-tema.az`. Os números são sequenciais por área temática.

## Como correr

```bash
# Suite completa de conformance
cargo test -p ayize-cli -- conformance

# Um só teste
ayize run ayize-lang/conformance/01-arithmetic.az

# Comparar com o .out
ayize run ayize-lang/conformance/01-arithmetic.az | diff - ayize-lang/conformance/01-arithmetic.out
```

## Protocolo — adicionar um novo teste

### 1. Escolher o número e o nome

```bash
ls ayize-lang/conformance/*.az | tail -5   # ver o último número
# escolher NN = último + 1
```

### 2. Escrever o .az

O programa deve:
- Ser **mínimo**: testar uma coisa.
- Ser **executável**: `ayize run` produz saída sem erros.
- Cobrir **casos limite**: o caso normal + pelo menos um caso extremo.

```ayize
// NN-tema.az — testa X da Ayize

fn main() {
    // caso normal
    print(X(1, 2))        // → 3

    // caso limite
    print(X(0, 0))        // → 0
}
```

### 3. Gerar o .out

```bash
ayize run ayize-lang/conformance/NN-tema.az > ayize-lang/conformance/NN-tema.out
cat ayize-lang/conformance/NN-tema.out    # verificar
```

### 4. Correr a suite para confirmar

```bash
cargo test -p ayize-cli -- conformance
```

## Cobertura actual por área

```bash
# Ver todas as áreas cobertas
ls ayize-lang/conformance/*.az | sed 's/.*\/[0-9]*-//' | sed 's/\.az//'
```

## Áreas prioritárias sem cobertura completa (auditar)

| Área | Ficheiros actuais | O que falta |
|---|---|---|
| `struct` + `impl` + contracts | `16-struct-contracts` | — |
| `model` / `dataset` / `checkpoint` declarativos | `22-model-decl` | actualizar quando a demoção v0.4 aterrar (é a função do teste) |
| `train` / `infer` / `embed` (AI-native) | `11-ai-native`, `21-ai-train` | — |
| `spawn go` (paralelismo real) | `19-spawn-go` | — |
| `select` com `default` | `18-select-default` | — |
| Named arguments | `20-named-args` | nota: construção de types usa o LITERAL `Nome { ... }`, não `Nome(campo: v)` |
| Queues + tarefas cooperativas | `12-queue-coop` | — |
| Operadores de tensor + autograd | `13-tensor-ops` | broadcast no typeck (PR-B do roadmap) |
| `reflect` → TypeInfo | `17-reflect` | — |
| Frame/Column (dados) | **reservado `14-frame-columns`** | aterra com a API de Column (Track C) |
| CompoundAssign single-eval | **reservado `15-compound-assign`** | aterra com os nós AST do formatter (Track A) |
| Erros `E04xx`/`E05xx` (verificação) | unit tests em sema/interp | o runner de conformance exige exit 0 — erros ficam nos testes Rust |

## Protocolo — auditar cobertura de uma área

```bash
# 1. Listar os ficheiros da área
grep -l "spawn\|chan\|select\|close" ayize-lang/conformance/*.az

# 2. Correr só esses testes
cargo test -p ayize-cli -- conformance 2>&1 | grep -E "spawn|chan|select"

# 3. Para cada comportamento não coberto, adicionar um teste
```

## Testes de gradient checking (stdlib AI)

Estes são separados — correm dentro dos testes Rust, não dos conformance:
```bash
cargo test -p ayize-stdlib -- gradient 2>&1
```
Se falharem → o autograd está errado (BLOCKER — Raschka).

## Relatório de cobertura

Após adicionar testes:
```
Testes adicionados: <lista NN-tema>
Comportamentos cobertos: <lista>
Casos limite: <lista>
Regressões: nenhuma / <lista>
Áreas ainda sem cobertura: <lista>
```
