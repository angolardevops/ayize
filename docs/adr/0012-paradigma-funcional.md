# ADR-0012 — Paradigma funcional na Ayize

- **Estado:** Aceite (2026-12-25)
- **Data:** 2026-12-25
- **Revisores:** Pike (dono), Guido, Graydon
- **AEPs:** 54 (tipos de função), 55 (padrões), 56 (funções), 57 (dados sem mutação), 58 (pureza),
  59 (chamadas em cauda), 60 (combinadores). Assenta no 43 (tipagem estática) e no 48 (fatias).

## Contexto

A Ayize já tem closures, `|>` com argumentos, `func.compose`/`partial`, iteradores preguiçosos,
construtores como funções (`xs.map(Ok)`), enums recursivos, genéricos e igualdade estrutural. Mesmo
assim, um programa inteiro sem mutação não se consegue escrever hoje, e nada verifica que uma função
não tem efeitos.

Sondas no commit `5e3d94fc` (2026-12-25), com o binário de release:

| # | Lacuna | Evidência | AEP |
|---|---|---|---|
| 1 | Não há tipo de função | `f: fn(int) -> int` dá SyntaxError na `main`; a F1 do AEP-0043 ([PR 578](https://github.com/angolardevops/ayize/pull/578)) aceita-o | 54 |
| 2 | A anotação de um lambda é descartada pelo parser | `fn(x: int) => [x]` chamada com `"a"` devolve `[a]` | 54 |
| 3 | O `check` não vê contas dentro de argumentos, listas, tuplos, interpolação e lambdas | `print(a + "x")` passa; `let b = a + "x"` já dá E0510. A PR 578 apanha os três primeiros casos | 54 |
| 4 | Um lambda não se chama a si próprio e não há `fn` local | E0425; SyntaxError | 56 |
| 5 | `p.metodo` e `P.metodo` não são valores | E0541 | 56 |
| 6 | O corpo de `fn` exige `return`, o de `if`/`match` em expressão não | E0433 | 56 |
| 7 | Só há padrões de literal, nome, `_` e construtor | SyntaxError nos restantes | 55 |
| 8 | `let` protege a ligação, não o valor | `xs.push` e `p.x = 1` mutam | 57, 58 |
| 9 | Não há `P { ..p }`, `xs + ys`, `xs[1..3]` nem compreensão de mapas | SyntaxError, E0510, E0503, SyntaxError | 57 |
| 10 | Acumular uma lista sem `push` é quadrático | 4 000 elementos: 21 ms; 16 000: 325 ms (4× os elementos, 15,7× o tempo) | 57 |
| 11–13 | `Result` só tem `is_ok`, `is_err` e `unwrap_or`; faltam combinadores em listas e iteradores | E0542, E0543, E0544 | 60 |
| 15 | Recursão em cauda, directa ou mútua | E0522 às 10 000 chamadas | 59 |
| 16 | `map`+`filter`+`reduce` sobre 1 M | 139 ms contra 59 ms do CPython 3.15 (2,33×) | Fase 3 |

Os pontos 10 e 16 são medianas de 15 rondas numa máquina em uso
([dados](../language-engineering/benchmarks/results/2026-12-25-m5pro-funcional-base.json)).

Duas descobertas que a lista inicial não tinha:

- **`@pure fn f()` já é aceite hoje e não faz nada.** O parser lê a anotação antes de uma função e
  deita-a fora (`parse_item` em `ayize-parser/src/stmt.rs`). Quem a escrever hoje julga-se protegido.
- **Um iterador gasta-se.** `it.collect()` duas vezes dá `[1, 2, 3]` e depois `[]`. É mutação
  observável, e a verificação de pureza tem de a tratar.

## Decisão

Um programa é «100 % funcional» quando cumpre cinco condições, todas verificáveis:

1. toda a lógica está em funções `@pure`, verificadas pela ferramenta;
2. não precisa de `let mut`, `for`, `while` nem de métodos que mutam;
3. uma recursão em cauda de 1 000 000 de passos corre em pilha constante;
4. as falhas são `Result` ou opcional, compostas sem `if` manual;
5. I/O, aleatoriedade, relógio e canais ficam em `main` ou em funções impuras.

Para lá chegar:

1. **A pureza é opcional e estrita** (decidido pelo mantenedor a 2026-12-25). Sem `@pure` nada muda e
   não há avisos novos. Com `@pure`, uma violação é erro no `check` e no `run`.
2. **Um mecanismo por conceito.** Os contratos continuam estruturais. Um lambda e uma `fn` local são a
   mesma closure. O padrão de um `match` é o mesmo de um `let` ou de um parâmetro.
3. **O que cabe na biblioteca não vira sintaxe.** Os combinadores são métodos e um módulo `opt`.
4. **A imutabilidade não cria tipos novos.** As operações devolvem cópias, e o motor reaproveita a
   memória quando ninguém mais a vê.
5. **Os tipos vêm do AEP-0043.** O bloco A não propõe um segundo sistema: antecipa a parte dele de que
   as funções precisam.

## O que é cada bloco

| Bloco | AEP | Depende de | Sintaxe nova |
|---|---|---|---|
| G. Combinadores | [60](../aep/AEP-0060.md) | — | não |
| A. Tipos de função | [54](../aep/AEP-0054.md) | AEP-0043 F1 | não (a do 43) |
| B. Padrões | [55](../aep/AEP-0055.md) | — | sim |
| C. Funções | [56](../aep/AEP-0056.md) | A | sim |
| D. Dados sem mutação | [57](../aep/AEP-0057.md) | B, AEP-0048 §3 | sim |
| F. Chamadas em cauda | [59](../aep/AEP-0059.md) | — | não |
| E. Pureza | [58](../aep/AEP-0058.md) | A, D, G | `@pure`, `@file:pure` |

A ordem de implementação é G, A, B, C, D, F, E, com uma PR por bloco. A pureza fica para o fim porque
precisa dos tipos (A) e de todas as funções que vai classificar (D, G).

## Alternativas rejeitadas

- **Mónadas ou efeitos algébricos.** Um conceito novo na linguagem inteira para o que `Result`, `?` e
  `@pure` já cobrem.
- **Imutabilidade profunda por omissão.** Partia `xs.push` em `let`, que é o idioma da documentação
  ([AYIZE_TYPE_SYSTEM_DESIGN, T6](../language-engineering/AYIZE_TYPE_SYSTEM_DESIGN.md)).
- **Pureza inferida, sem anotação.** Um efeito novo numa função distante mudava em silêncio o contrato
  de quem a chama. A anotação fixa a promessa onde ela é feita.
- **Currying implícito e tipos de ordem superior.** Fora de âmbito; `func.partial` e um lambda chegam.

Ficam também fora: ownership, lifetimes, async/await, macros e traits nominais. A concorrência e a
memória têm os seus AEPs (29 a 32).

## Consequências

**Ganhamos** uma forma de escrever a lógica de um programa que se testa sem *mocks* e que a ferramenta
garante. Dados e treino ficam mais fáceis de reproduzir, porque os efeitos têm um sítio.

**Pagamos:**

- mais superfície: cinco formas de padrão, `fn` local, `=>` em funções com nome, `P { ..p }`,
  compreensão de mapas, duas anotações;
- uma classificação de pureza a manter para cada função da biblioteca (um teste falha se faltar);
- tracebacks mais curtos numa cadeia de chamadas em cauda;
- uma recursão em cauda infinita deixa de dar E0522 e passa a correr para sempre, como um `loop`.

O AOT cobre menos do que o interpretador. O que ele não suportar dá um erro claro, nunca um resultado
diferente ([AEP-0005](../aep/AEP-0005.md)).

## Critério de aceitação

- `examples/funcional/` tem três programas em que toda a lógica é `@pure`: um interpretador de
  expressões, um pipeline CSV e a preparação e avaliação de um modelo. Nenhum usa `let mut`, `for`,
  `while` ou mutação.
- A recursão em cauda de 1 000 000 de passos corre no interpretador, no JIT e no AOT.
- Pelo menos 10 programas impuros são recusados por `@pure` (conformance negativa).
- `map`+`filter`+`reduce` sobre 1 M não é mais lento do que no CPython, na mesma máquina, com mediana
  de pelo menos 10 corridas e os dados publicados.
- A documentação ganha a página «Programação funcional», com os exemplos executados pelo
  `doc_examples`.
- `cargo test --workspace` verde, sem nenhum `.out` alterado sem justificação.

## Pista para a Fase 3

A mesma conta escrita como compreensão (`[x * 2 for x in xs if x % 3 == 0].sum()`) demora 23 ms, contra
139 ms da cadeia de métodos. A compreensão corre no ciclo do motor de bytecode; cada elemento de `map`,
`filter` e `reduce` passa por `eval::call`, que volta a entrar no motor. É uma hipótese forte, a
confirmar com `ayize run --profile` antes de mexer.
