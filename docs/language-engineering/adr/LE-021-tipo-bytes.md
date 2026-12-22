# LE-021 — Tipo `bytes`: buffers compactos com fatias sem cópia

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** McKinney (dono), Graydon, Pike
- **Relacionados:** [LE-003](LE-003-modelo-de-memoria.md), [LE-019](LE-019-runtime-de-rede.md), [LE-010](LE-010-biblioteca-padrao.md), [plano](../AYIZE_MEMORY_IO_NETWORK_PLAN.md)

## Contexto

Os bytes são uma `list` de `Value::Int`. `s.bytes()` sobre uma string de 8 MiB leva o RSS do
processo a **484 MiB** (medido com `/usr/bin/time -l`; base do interpretador 17,8 MiB), ou seja,
≈ 54 B de memória por byte. As APIs de I/O, rede, hash e crypto recebem e devolvem estas listas
(`hash.sha256_hex("abc".bytes())`; E0531 "expected a byte list").

## Problema

I/O e rede eficientes em memória são impossíveis com 50× de sobrecusto por byte. Cada
travessia stdlib ↔ `.az` converte entre `Vec<u8>` e `Vec<Value>`.

## Alternativas

| Opção | Memória | Superfície | Avaliação |
|---|---|---|---|
| A. Manter `list<int>` | ≈ 54 B/byte | nenhuma mudança | Rejeitada |
| B. Especialização transparente da `list` para bytes (`Vec<u8>` por baixo, enquanto só contiver 0–255) | ≈ 1 B/byte | nenhuma | Possível, mas esconde um custo: um `push(300)` converte a lista inteira |
| **C. Tipo `bytes` imutável e explícito: `Rc<[u8]>` + intervalo; fatias `b[a..c]` sem cópia; `bytes.builder()` para construir** | ≈ 1 B/byte | um tipo novo (+ literal `b"…"`) | **Escolhida** |

## Decisão

- `bytes` é um tipo de dados atravessável (passa canais e workers, com move-on-send quando é
  único).
- Indexação → `int`. Fatias sem cópia. `len`, `==`, iteração, `to_str()` → `Result` (UTF-8
  estrito, sem perda), `hex()`, `base64()`.
- `"…".bytes()` passa a devolver `bytes`. Para migrar código que use a `list` resultante, há
  `list(b)`, um aviso de edição e `ayize fix`.
- A stdlib (io, net, http, hash, crypto, encoding) aceita e devolve `bytes`. A `list<int>` é
  aceite durante um ciclo de deprecação.
- O corpo do pedido HTTP passa a `bytes` (com `req.text()` → `Result`), o que acaba com a
  conversão lossy actual.

## Justificação

É o maior ganho de memória por esforço identificado na auditoria (≈ 50×). É explícito, por isso
o custo é visível (princípio de Guido). Tem paralelos directos: `bytes` em Python, `Bytes` na
crate `bytes` do Rust, `[]byte` em Go.

## Consequências

- Mudança de superfície: AEP *Standards Track* + entrada em `doc/index.html` (invariante 6).
- O tipo `bytes` entra no subset do AOT (representação natural: ponteiro + comprimento).

## Riscos

- Código existente que faz `push` na lista de bytes. Mitigação: o aviso de edição e o
  `ayize fix`.

## Estratégia de validação

| Critério | Limiar |
|---|---|
| RSS de `s.bytes()` para 8 MiB | ≤ 2× (base + 8 MiB) |
| Débito de `fs` read→write de 1 GB | ≥ 95 % do `std::io` do Rust |
| `hash.sha256` sobre 1 GB | ≥ 90 % do Rust com a mesma crate |
| Conformance | verde, com casos novos para fatias e UTF-8 estrito |

## Implementação

[AEP-0041](../../aep/AEP-0041.md). A F1 só acrescenta: `"…".bytes()` continua a devolver uma lista, porque o
AEP-0038 não deixa uma edição mudar o significado de um programa válido.

## Condições para revisão

Se a especialização transparente (B) se mostrar suficiente e o AEP de C não for aceite.
