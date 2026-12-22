# Especificação da linguagem Ayize — v0.3, tal como implementada

> **Estado:** rascunho descritivo (Fase 0). **Data:** 2026-12-21. **Commit:** `bf392ab`.
> **Decisão de processo:** [LE-018](adr/LE-018-especificacao-da-linguagem.md).
>
> **Natureza deste documento.** O `docs/SPEC.md` actual declara-se "spec 1.0 … série 0.1.x" e
> já não descreve a linguagem (D2 na [auditoria](AYIZE_CURRENT_STATE_AUDIT.md)). Este rascunho
> descreve **o que o parser e o interpretador de `bf392ab` fazem**, verificado no código
> (`ayize-lexer`, `ayize-parser`) e por programas-sonda
> ([evidence/audit-frontend.md](evidence/audit-frontend.md)). Não é ainda normativo. Passa a
> sê-lo quando substituir o `SPEC.md` por AEP, com a gramática como artefacto testado (§9).
> Onde o comportamento é um defeito conhecido, está marcado **[defeito]** e não deve ser lido
> como intenção.

## 1. Léxico

- **Codificação:** UTF-8. O lexer é um DFA gerado por `logos` (`ayize-lexer/src/token.rs:64`).
- **Comentários:** `//` até ao fim da linha. São preservados pelo formatter.
- **Separação de instruções:** newline ou `;`. Duas instruções na mesma linha sem `;` são
  aceites em alguns contextos (observado: `a.push(x) b.push(y)` dentro de um bloco); o
  comportamento exacto não está especificado.
- **Keywords (39)** (`token.rs:72-133`):

  | Grupo | Keywords |
  |---|---|
  | Núcleo | `fn let mut if else for in while loop break continue return match defer spawn select contract enum type import` |
  | IA (AEP-27) | `train infer finetune embed on` |
  | v0.3 (AEP-28) | `struct impl model graph dataset checkpoint` |
  | Literais | `true false nil` |
  | Tipos | `tensor chan dyn list set` |

  `go` em `spawn go` não é keyword. `reflect` é um builtin, não uma keyword. `type` com campos
  está deprecado (W0021). `graph`, `dataset` e `checkpoint` estão deprecados (W0022, ADR-0011).
- **Operadores e pontuação:** `-> <- => == != <= >= && || ..= .. :: |> ** @ + - * / % = += -= *= /= %= < > ! ? . ( ) { } [ ] , ; : |`.
- **Literais:**
  - inteiros (i64);
  - floats (f64), por exemplo `3.14`;
  - strings `"…"` com escapes `\n \t \r \0 \\ \" \'`. Um escape desconhecido mantém o carácter
    (`expr.rs`, `unescape`);
  - interpolação `"${expr}"`;
  - `true`, `false`, `nil`.

## 2. Tipos e valores

| Tipo | Literal / construção | Semântica |
|---|---|---|
| `int` | `42` | i64; overflow é erro E0521 (nunca faz wrap) |
| `float` | `3.0` | f64 IEEE-754; `1.0/0.0` → `inf` |
| `bool` | `true` | — |
| `string` | `"a"` | imutável; partilhada (`Rc<String>`) |
| `nil` | `nil` | valor de ausência; `?T` designa opcional |
| `list<T>` | `[1, 2]` | mutável, por referência; índice negativo conta do fim; fora dos limites → E0502 |
| tuplo | `(1, "a")` | imutável |
| mapa | `{"a": 1}` | mutável, por referência, ordem de inserção |
| `set<T>` | `set{1, 2}` | mutável, por referência |
| `chan<T>` | `chan()`, `chan(n)` | canal CSP |
| `tensor<T>` | `linalg.*`, `@` | stdlib numérica |
| struct | `struct P { x: int }`, `P { x: 1 }` | nominal, por referência; campos verificados em runtime (E0556) |
| enum | `enum F { Circle(float), Rect(float, float) }` | soma com payloads |
| `Result` | `Ok(v)`, `Err(e)` | erro como valor |
| função / closure | `fn(x) => x * 2`, `fn(x) { … }` | captura o ambiente por referência |

**Semântica de atribuição:** listas, mapas, sets e structs são **partilhados por referência**
(como em Python). Atribuir ou passar cria um alias (`alias.az`). Os valores que atravessam para
uma tarefa (`spawn`, canal) são **copiados**. Só tipos de dados atravessam; os restantes dão
E0571/E0558.

**Tipagem:** gradual. Anotações opcionais (`x: int`, `-> int`, `list<int>`, `?T`). O `check`
rejeita incompatibilidades entre literais e anotações. As restantes são verificadas em runtime
(ver [tipos](AYIZE_TYPE_SYSTEM_DESIGN.md) §1). Genéricos de utilizador: não suportados
(`fn f<T>` dá SyntaxError; `Foo<int>` é aceite e ignorado **[defeito]**).

## 3. Expressões

Precedência, da mais fraca para a mais forte (`ayize-parser/src/expr.rs:59-72`):

| Nível | Operadores | Associatividade |
|---|---|---|
| 1 | `\|>` | esquerda |
| 2 | `..` `..=` | esquerda |
| 3 | `\|\|` | esquerda |
| 4 | `&&` | esquerda |
| 5 | `== != < > <= >= in` | esquerda |
| 6 | `+ -` | esquerda |
| 7 | `* / % @` | esquerda |
| 8 | `**` | **direita** |

Prefixos: `-`, `!`, `<-` (recepção). Pós-fixos: chamada `f(…)`, índice `x[i]`, campo e método
`x.f`, `?` (propagação de `Err`). Argumentos nomeados: `f(a: 1)` (AEP-26). `if` e `match` são
também expressões. A profundidade de aninhamento é limitada (`MAX_NESTING`).

Expressões de IA (AEP-27): `train m { … }`, `finetune …`, `infer m on x`, `embed m on x`. São
açúcar de métodos do modelo; o ADR-0011 propõe reduzi-las.

## 4. Instruções

| Forma | Notas |
|---|---|
| `let x = e`, `let mut x = e`, `let (a, b) = e` | reatribuir um `let` sem `mut` dá aviso W0017, que passará a erro em v0.5 |
| `x = e`, `x op= e`, `x[i] = e`, `x.f = e` | o lugar é avaliado uma só vez (conformance 25) |
| `if`, `while`, `loop`, `for x in xs`, `for i in 0..n`, `for (k, v) in m` | `break`, `continue` |
| `match e { pat => e … }` | padrões: literais int/str/bool, `_`, binding, construtor `C(p…)`. Tuplos, guards, structs e ranges **não** existem |
| `if let` | para opcionais |
| `return e` | — |
| `defer e` | LIFO no fim do bloco; corre também no caminho de erro |
| `spawn f(x)` | tarefa cooperativa (ver [concorrência](AYIZE_CONCURRENCY_MODEL.md)) |
| `spawn go f(x)` | tarefa paralela; devolve `Task` |
| `c <- v` | envio; E0572 se o canal estiver fechado |
| `select { … default => … }` | ordem da fonte; sem timeout |
| `import m` | módulo da stdlib ou ficheiro irmão; `import a.b` liga só `a` **[defeito]** |

## 5. Declarações

`fn`, `struct`, `impl T { … }`, `impl C for T { … }`, `contract C { fn m(…) }`, `enum`,
`model` (AEP-28), `type` (deprecado), anotações `@nome` (recolhidas mas sem efeito, excepto no
formatter **[defeito]**). Visibilidade: nomes começados por `_` não são exportados (E0557 em
runtime); não há `pub`.

Programa: o ponto de entrada é `fn main()`. **[defeito]** Quando existe `fn main`, as
instruções soltas no topo do ficheiro são descartadas em silêncio (`stmt.rs:491-532`).

## 6. Contratos (interfaces)

Os contratos são **estruturais**: um tipo satisfaz `C` se tiver os métodos exigidos, com ou sem
`impl C for T`. Com `impl` explícito, um método em falta dá erro estático (E0560). Um parâmetro
tipado por contrato é verificado em runtime (E0554). O dispatch é dinâmico.

## 7. Erros

- **Erros recuperáveis:** valores `Result`. `?` propaga.
- **Erros de runtime:** códigos `E05xx` com traceback, caret e hint. Exemplos: E0501 divisão
  por zero, E0502 índice, E0510 tipos, E0521 overflow, E0522 recursão, E0547 match não
  exaustivo, E0572 send em canal fechado, E0576 deadlock.
- **Erros estáticos:** `E04xx`/`E05xx` emitidos pelo `check` (por exemplo E0431 variável não
  usada, que é **erro**; E0432 import não usado). Avisos: `W00xx`.
- **Mensagens:** EN por omissão, PT com `AYIZE_LANG=pt`.
- **Fonte de verdade dos códigos:** `ayize-stdlib/src/codes.rs` (82 entradas). O `ERRORS.md`
  está desalinhado (D4).

## 8. Concorrência e determinismo

- `spawn`: execução intercalada, uma tarefa de cada vez, com yield a cada 1024 ticks de laço ou
  de chamada, nos canais e em I/O bloqueante. O escalonamento é determinista.
- Quando a `main` termina, o programa termina e as tarefas vivas são abandonadas.
- Deadlock global → E0576.
- Canais: `chan()` é rendezvous; `chan(n)` tem buffer de n.
- Recepção de canal fechado → `nil`. Não se distingue de um `nil` enviado, excepto em
  `for v in c`.

## 9. Do rascunho à norma (plano)

1. Gramática EBNF num ficheiro próprio (`docs/grammar/ayize.ebnf`) gerada a partir do parser,
   revista à mão.
2. Teste que, para cada produção, analisa exemplos válidos e rejeita exemplos inválidos
   anotados. A gramática passa a ser um artefacto verificado, não prosa.
3. Cada **[defeito]** acima vira uma issue e um caso de conformance negativa.
4. Semântica normativa: o interpretador continua a ser a implementação de referência (AEP-5).
   Esta especificação descreve-o, e a conformance é o oráculo.
5. Substituir o `docs/SPEC.md` por AEP *Standards Track*, com a versão da spec igual à versão
   da linguagem (0.3).
6. Fora de âmbito da v0.3: especificação formal (semântica operacional mecanizada). Classificada
   como hipótese de longo prazo; não se declara nenhuma garantia formal.
