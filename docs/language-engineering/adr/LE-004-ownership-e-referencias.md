# LE-004 — Ownership e referências: isolamento por cópia, ligação imutável

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Guido, Pike
- **Relacionados:** [LE-003](LE-003-modelo-de-memoria.md), [LE-005](LE-005-modelo-de-concorrencia.md), [GAP R01–R05, R24, R27](../AYIZE_RUST_GO_GAP_ANALYSIS.md)

## Contexto

A Ayize tem semântica de referência, como Python: atribuir ou passar uma lista, mapa ou struct
cria um alias que muta o original, tanto no interpretador como no AOT
([memória](../evidence/audit-memory.md), sonda `alias.az`). Entre tarefas, os valores atravessam
por **cópia** (`SendValue`/`OwnedValue`, `sched.rs:95-115`). Capturas mutadas em `spawn go` dão
E0558 e objectos não atravessáveis dão E0571.

## Problema

1. O pedido de referência propõe ownership, borrowing e lifetimes (R01–R03). A questão é se a
   Ayize precisa deles para a segurança que promete.
2. A doc diz que `let` é imutável (`docs/LANGUAGE.md:79`), mas reatribuir é só aviso (W0017) e
   mutar campos e índices é livre. É um overclaim.
3. A cópia em cada envio custa O(n) por mensagem.

## Alternativas

| Opção | Descrição | Avaliação |
|---|---|---|
| A. Ownership + borrow checker | Garantias estáticas do Rust | Exige tipos e lifetimes totalmente conhecidos; incompatível com o gradual e o REPL |
| B. Imutabilidade profunda por defeito | `let` congela o valor inteiro | Quebra o idioma `let xs = []; xs.push(…)` usado em toda a doc e conformance |
| **C. Isolamento por cópia + ligação imutável + move-on-send** | Manter o modelo; corrigir a doc; optimizar o envio | **Escolhida** |

## Evidências

- Não há estado mutável partilhado observável entre tarefas; a sonda `shared.az` mostra a cópia
  (filha 3, pai 2) ([concorrência](../evidence/audit-concurrency.md)).
- W0017 diz *"will become an error in v0.5"* (`ayize-sema/src/resolver.rs:182-196`).

## Trade-offs

Não se obtêm as garantias locais do borrow checker (por exemplo, aliasing mutável dentro de uma
tarefa continua possível). Ganha-se uma linguagem sem conceitos novos e uma garantia
concorrente equivalente à do `Send` para código `.az`.

## Decisão

1. **REJECT** de ownership, borrowing e lifetimes na superfície.
2. **Isolamento por cópia** continua a ser a regra de fronteira entre tarefas.
3. **Move-on-send:** quando o valor enviado tem `strong_count == 1`, transfere-se sem copiar.
   Optimização transparente, sem sintaxe nova; o resultado observável é idêntico.
4. **Imutabilidade da ligação:** W0017 passa a erro em v0.5, como já anunciado. A doc passa a
   dizer **"a ligação é imutável, o valor não"** (correcção P0 de doc honesta).
5. **"Atravessável"** (equivalente do `Send`) passa a ser uma propriedade inferida pelo typeck
   quando o tipo é conhecido: E0571/E0558 estáticos nesses casos, runtime nos restantes.

## Justificação

A garantia que importa para concorrência (ausência de data races em `.az`) já existe por
isolamento. Um borrow checker custaria a identidade gradual para resolver um problema que a
Ayize não tem.

## Consequências

- O FFI futuro ([LE-012](LE-012-interoperabilidade-e-abi.md)) é a única via para partilha real e
  fica marcado como capacidade explícita.
- A doc de `LANGUAGE.md` e o comentário `ast.rs:378` são corrigidos.

## Riscos

- Move-on-send com contagens erradas daria aliasing entre tarefas. Mitigação: teste de
  propriedade "o emissor nunca observa mutações do receptor".

## Estratégia de validação

- Benchmark de mensagens grandes (lista de 10⁶ ints por canal): o tempo por envio deixa de
  crescer com o tamanho quando o valor é único.
- `shared.az` e as sondas E0558/E0571 continuam a produzir o mesmo resultado.
- Programas com reatribuição de `let` rejeitados em v0.5; `ayize fix` acrescenta `mut`.

## Condições para revisão

- Se o FFI ou a GPU exigirem partilha de buffers mutáveis entre tarefas sem cópia.
