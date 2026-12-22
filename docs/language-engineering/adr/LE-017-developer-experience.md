# LE-017 — Developer Experience: completar o que existe, sem comandos duplicados

- **Estado:** Proposto
- **Data:** 2026-12-21
- **Revisores:** Guido (dono), Pike
- **Relacionados:** [ADR-0011](../../adr/0011-reducao-da-superficie.md), [LE-007](LE-007-backend-do-compilador.md), [LE-011](LE-011-gestor-de-pacotes.md), [plano da toolchain](../AYIZE_TOOLCHAIN_PLAN.md)

## Contexto

A CLI tem 18 subcomandos. O formatter é idempotente e o `lint` funciona. O LSP só tem
diagnósticos, completion e code actions (`ayize-lsp/src/main.rs:371-449`). Não há depurador
([toolchain](../evidence/audit-toolchain.md)).

## Problema

- **LSP:** sem hover, goto-definition, rename nem formatting, que são o mínimo de um IDE moderno.
- **`ayize test` também corre `main()`**, um efeito lateral inesperado.
- **`bench`** usa 1000 iterações fixas, sem estatística.
- **`fuzz`** não tem shrinking.
- **Faltam:** `doctor`, `remove`, `clean`, profiling e trace.
- **A lista do pedido** inclui comandos que duplicariam outros já existentes.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Implementar os 23 comandos da lista do pedido | Duplica `lint`/`vet`, `new`/`init`; contra Pike |
| B. Só LSP | Deixa os defeitos de `test` e `bench` |
| **C. LSP primeiro + corrigir o que existe + 3–5 comandos novos com valor demonstrado** | **Escolhida** |

## Evidências

Ver o Problema.

## Trade-offs

O DAP fica para depois do DWARF ([LE-007](LE-007-backend-do-compilador.md)); até lá, a
depuração continua a ser traceback, `print` e erros como valores (o que `DEBUGGING.md` já diz
com honestidade).

## Decisão

1. **LSP (P2):** hover (tipo do typeck e doc), goto-definition, references, rename e formatting
   (via `ayize fmt`).
2. **`ayize test` não corre `main()`** (P1).
3. **`ayize bench`:** calibração automática, mediana, CV e aquecimento, como o `testing.B`.
4. **`fuzz`:** shrinking e seeds reproduzíveis.
5. **Comandos novos:**
   - `doctor`: toolchain, LLVM, `cc`, staticlibs;
   - `remove`;
   - `clean`: caches e `build/`;
   - `run --profile` e `run --trace` ([GAP G17/G18](../AYIZE_RUST_GO_GAP_ANALYSIS.md)).
6. **REJECT de duplicados:**
   - `vet` = `lint`;
   - `init` = `new .`;
   - `version` fica `--version`.
7. **DAP: DEFER** até haver DWARF e um modo de passo no interpretador.

## Justificação

Cada comando novo resolve uma lacuna medida, e nenhum duplica outro.

## Consequências

- A extensão VSCode ganha as capacidades sem mudar a sua arquitectura (o LSP é hand-rolled e sem
  dependências).

## Riscos

- O rename precisa de resolução de nomes entre ficheiros; a resolução de imports actual tem o bug
  `import a.b` (`ast.rs:631`). Corrigir primeiro.

## Estratégia de validação

- Testes LSP com pedidos JSON-RPC gravados para cada capacidade.
- `ayize test` sobre um ficheiro com `main()` que imprime: nada é impresso.
- `ayize bench`: o CV é reportado e é < 5 % num benchmark estável.

## Condições para revisão

- Se surgirem pedidos recorrentes de depuração passo a passo antes do DWARF.
