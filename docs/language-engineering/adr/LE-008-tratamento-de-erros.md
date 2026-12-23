# LE-008 — Tratamento de erros: `Result` + `?`, códigos únicos, pânico na fronteira

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Guido
- **Relacionados:** invariante 1 (`AGENTS.md`), [LE-006](LE-006-runtime-e-scheduler.md), [LE-015](LE-015-compatibilidade-retroactiva.md)

## Contexto

A Ayize usa erros como valores, como o Rust: `Ok`/`Err`, `?`, `unwrap_or` e o tipo `?T`.
Os erros de runtime têm código `[E0xxx]`, caret, hint e mensagens em PT/EN
([front-end](../evidence/audit-frontend.md)).

## Problema

- **O catálogo está dessincronizado:**
  - `stdlib/codes.rs` tem 82 entradas;
  - há 117 códigos distintos no código;
  - 22 estão em uso sem documentação em `ERRORS.md`;
  - E0308 está documentado mas não existe;
  - E0510 serve para erros estáticos e de runtime.
- **Um pânico Rust aborta o processo** em vez de virar erro (sem `catch_unwind` fora dos testes,
  [memória](../evidence/audit-memory.md)).
- **No AOT, o E0521 perde os operandos** ([compilador](../evidence/audit-compiler.md)).
- **Algumas mensagens contradizem-se:** o hint de E0431 diz "warning" para um erro.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Excepções (estilo Python) | Contra o invariante 1 e a identidade "segura como Rust" |
| B. `(valor, err)` estilo Go | Mais verboso; perde `?` |
| **C. Manter `Result` + `?` e endurecer o catálogo e as fronteiras** | **Escolhida** |

## Evidências

Ver o Problema.

## Trade-offs

Um catálogo gerado restringe a liberdade de criar códigos ad hoc, que é precisamente o
objectivo.

## Decisão

1. `Result` + `?` continuam a ser o único mecanismo de erro recuperável. Sem excepções.
2. **Fonte única:** `codes.rs` é o catálogo. O `ERRORS.md` é gerado a partir dele e a CI falha se
   um código usado no código não estiver no catálogo.
3. **Um código, um significado:** separar os usos estáticos e de runtime de E0510.
4. **Pânico na fronteira:** convertido em erro com código ([LE-006](LE-006-runtime-e-scheduler.md)).
5. **Paridade AOT:** os erros de runtime do AOT incluem os mesmos operandos e a mesma linha que o
   interpretador (contrato do AEP-5).
6. **Diagnósticos:** "did-you-mean" para nomes desconhecidos (distância de edição) e span em
   todos os diagnósticos (W0010 e E0560 hoje não têm).
7. **Fronteira explícita** (acrescentado a 2026-12-23, com a [AEP-0042](../../aep/AEP-0042.md)): um erro de execução pode ser convertido em `Result` com `task.guard`, para isolar uma falha. Não
   substitui o `Result` para erros esperados, e continua a não haver excepções.

## Justificação

O modelo está certo; o que falha é a disciplina à volta dele. Um catálogo gerado e verificado
pela CI é a forma mais barata de manter a doc honesta.

## Consequências

- O `ERRORS.md` passa a ser um artefacto de build.
- O teste diferencial interpretador vs AOT passa a comparar o stderr, não só o stdout.

## Riscos

- Renumerar códigos quebra quem os filtra. Mitigação: só se acrescentam códigos novos; os antigos
  ficam como aliases durante um ciclo.

## Estratégia de validação

- Job de CI que extrai os códigos com `grep -o 'E0[0-9]\{3\}\|W0[0-9]\{3\}'` e falha se algum
  faltar no catálogo.
- O teste de pânico injectado de [LE-006](LE-006-runtime-e-scheduler.md).
- `retrun` passa a sugerir `return`.

## Condições para revisão

- Se a Ayize introduzir tipos de erro estruturados definidos pelo utilizador (`enum` de erros
  com contrato `Error`).
