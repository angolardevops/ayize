# ADR-0011 — Redução da superfície da linguagem

- **Estado:** Proposto. Só a fusão do `finetune` no `train` (parte do S3) está aceite, desde
  2026-12-25; ver [Decisão parcial](#decisão-parcial-2026-12-25)
- **Data:** 2026-12-20
- **Revisores:** Pike (dono), Guido, Graydon
- **AEPs:** 27 (expressões AI-native) e 28 (struct/impl/model/…) — este ADR propõe revê-los;
  a remoção de sintaxe exige um AEP *Standards Track* novo.

## Contexto

Princípios 1 e 2: *poucos primitivos ortogonais* e *uma forma óbvia*. A análise do AST
(`crates/ayize-parser/src/ast.rs`) e do avaliador encontrou cinco sobreposições:

| # | Sobreposição | Evidência |
|---|---|---|
| S1 | `type N { campos; métodos }` **e** `struct N {}` + `impl N {}` | já deprecado: `W0021`, `ayize fix` reescreve |
| S2 | `graph`, `dataset`, `checkpoint` | avaliam para structs `__kind__` sem semântica (`ayize-interp/src/lib.rs`); já deprecados: `W0022` |
| S3 | `train`, `finetune`, `infer`, `embed` | `eval_ai_train` chama o método `train`/`finetune`; `eval_ai_infer` **tenta** `predict` e depois `generate`; `eval_ai_embed` tenta `embed` e depois `features` (`ayize-interp/src/eval.rs`). São açúcar de métodos — e `m.train(...)` continua válido, logo há duas formas |
| S4 | `Stmt::If`/`Stmt::Match` **e** `Expr::If`/`Expr::Match` | o parser escolhe pela posição; duas regras de avaliação, dois caminhos no typeck, no lowering e no formatter |
| S5 | `Let`/`LetTuple`; `Assign`/`CompoundAssign`/`SetField`/`SetIndex` | seis nós para dois conceitos (ligar um padrão; atribuir a um lugar) |

O S3 tem também um problema de **semântica**: `infer` escolhe o método por tentativa. Um modelo que
tenha `predict` **e** `generate` executa sempre `predict`, e o leitor não consegue saber pelo código
qual corre — contra Guido (*a sintaxe revela o comportamento*).

## Decisão

1. **S1 e S2 — remover em v0.5, como já anunciado** (`W0021`/`W0022` passam a erro). `ayize fix`
   continua a migrar S1 automaticamente; para S2, o erro aponta `data.dataset(...)` e
   `checkpoint.save/load`.
2. **S3 — de quatro keywords para duas:**
   - `train m { ... }` mantém-se; `finetune` funde-se nele: `train m { from: pesos, method: lora(rank: 8), ... }`.
     A presença de `from:` é o que distingue afinar de treinar do zero — explícito no código.
   - `infer m on x` mantém-se, com **despacho pelo tipo declarado do modelo** (classificador →
     `predict`, gerador → `generate`, embedder → `embed`), decidido estaticamente quando o tipo é
     conhecido e com erro claro quando é ambíguo — nunca por tentativa.
   - `embed m on x` passa a `infer` sobre um embedder (ou ao método `m.embed(x)`).
   - `finetune` e `embed` ficam deprecados um ciclo (`W0023`), com reescrita em `ayize fix`.
   - Mantém-se a ideia central da [filosofia](../reference/PHILOSOPHY.md) — IA como construção da
     linguagem — com o mínimo de verbos: **treinar** e **inferir**.
3. **S4 — `if` e `match` só como expressões.** O statement passa a `Stmt::Expr(Expr::If …)`. É
   refactor interno (sem mudança de sintaxe): uma regra de avaliação, um caminho no typeck/lowering/
   fmt/LSP. Não precisa de AEP, só da conformance verde.
4. **S5 — dois nós:** `Stmt::Let { pattern, ty, value }` (o tuplo é um padrão) e
   `Stmt::Assign { place, op: Option<BinOp>, value }` com `Place = Ident | Field | Index`.
   Também interno, sem mudança de sintaxe.

Fica **fora** deste ADR, como questão em aberto: a assimetria `spawn f()` (statement, cooperativo,
sem handle) vs `spawn go f()` (expressão, paralelo, devolve `Task`).

## Decisão parcial (2026-12-25)

O dono do projecto aceitou **a fusão do `finetune` no `train`**, e só ela:

- a forma única é `train m { from: ..., method: ..., data: ..., ... }`;
- `finetune` funciona durante um ciclo, com aviso de deprecação, e `ayize fix` reescreve-o;
- não volta a ser proposto como construto com semântica própria.

A especificação está no [AEP-0053](../aep/AEP-0053.md) (aceite a 2026-12-25), que fixa a semântica de cada chave e
o código do aviso: o `W0023` indicado acima já é usado por `[workspace]` no `Ayize.toml`.

O despacho do `infer` ficou decidido no [AEP-0069](../aep/AEP-0069.md) (aceite a 2026-12-27): pelo contrato, com
erro de ambiguidade. O `embed` **fica**, ao contrário do que o S3 propunha: um `Gpt` gera texto e dá embeddings, e
`infer` seria sempre ambíguo nele.

Continuam **propostos**: S1, S2, S4 e S5.

## Alternativas rejeitadas

- **Remover todas as keywords AI** (só métodos): mais simples, mas contraria a decisão de produto
  registada na filosofia e no AEP-27. Fica como opção se o S3 reduzido não provar valor.
- **Manter as quatro keywords e documentar a ordem de tentativa:** documenta o problema em vez de o
  resolver.

## Consequências

- Keywords de topo: removem-se `graph`, `dataset`, `checkpoint`, `finetune`, `embed` (5).
- AST: `Stmt` perde `If`, `Match`, `LetTuple`, `CompoundAssign`, `SetField`, `SetIndex` (6 variantes).
- Custo: actualizar `doc/index.html` (invariante 6), `PHILOSOPHY.md`, `AGENTS.md` (secção de
  estilo: "`train`, `infer`" em vez de "`train`, `infer`, `embed`"), o highlighter da extensão
  VSCode, e a conformance `21-ai-train`/`22-model-decl`.

## Critério de aceitação

- Conformance verde; nenhum `.out` muda nos refactors internos S4/S5.
- `ayize fix` migra todos os exemplos de `examples/` com S1/S3 sem intervenção manual.
- Um modelo com `predict` e `generate` usado em `infer` sem tipo declarado dá erro de ambiguidade
  com sugestão.
