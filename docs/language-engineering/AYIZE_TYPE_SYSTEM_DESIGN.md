# Desenho do sistema de tipos da Ayize

> **Estado:** proposta (Fase 0). **Data:** 2026-12-21. **Commit:** `ac0fbf7`/`bf392ab`.
> **Evidência:** [audit-frontend.md](evidence/audit-frontend.md). **Decisões formais:**
> [LE-002](adr/LE-002-sistema-de-tipos.md), [LE-009](adr/LE-009-interfaces-e-traits.md),
> [LE-008](adr/LE-008-tratamento-de-erros.md).

## 1. Estado actual

O sistema é **gradual por desenho** e **dinâmico na prática**. O `ayize-typeck` tem unificação
(`infer.rs`, `Ty::Var`), mas liga todos os identificadores e chamadas a `Ty::Dyn`
(`program.rs:1-67`). Só apanha erros entre literais e anotações. As garantias reais vêm do
runtime.

| Construção | Estático (`check`) | Runtime (`run`) |
|---|---|---|
| `1 + "a"` | ✅ E0510 | — |
| `let a = 1; a + "x"` | ❌ | E0510 |
| `let t: int = "x"` | ✅ E0510 | — |
| `let ys: list<int> = ["a"]` | ❌ aceite | ❌ aceite |
| `fn g(a: int)` chamada com string | ❌ | E0554 |
| campo de struct com tipo errado | ❌ | E0556 |
| `match` de enum sem um braço | ❌ | E0547 só se o braço for atingido |
| variante inexistente `Blue =>` | ❌ aceite | E0547 |
| `fn id<T>(x: T)` | SyntaxError | — |
| `Foo<int>` (tipo de utilizador) | aceite e ignorado | — |
| `nil + 1` | ❌ | E0510 |
| reatribuir `let x` | aviso W0017 | executa |
| `p.x = 5` com `let p` | aceite | executa |
| contrato sem `impl` | estrutural, aceite | verificado no parâmetro (E0554) |
| `impl C for T` com método em falta | ✅ E0560 | — |

O compilador AOT faz **outra inferência**, a sua (`lower.rs`), e não consome o typeck.

## 2. Objectivo de desenho

> **Tipos onde ajudam, silêncio onde não há informação, nunca uma resposta errada.**

1. Código sem anotações continua a correr (REPL, scripts).
2. Onde há informação suficiente, o erro sobe de runtime para `check`.
3. Uma só inferência, partilhada pelo `check`, pelo LSP e pelo compilador.
4. Nenhum mecanismo novo se um existente servir (Pike).

## 3. Propostas, por ordem de dependência

### T1 — Propagação local de tipos (fundação)

Uma variável inicializada a partir de uma expressão com tipo conhecido passa a ter esse tipo,
em vez de `Dyn`. As funções com assinatura anotada propagam o tipo de retorno; os parâmetros
anotados são conhecidos dentro do corpo.

```ayize
let a = 1
a + "x"          // hoje: runtime E0510 → proposto: check E0510

fn g(a: int) -> int { return a + "x" }   // hoje: passa no check → proposto: E0510
```

Regra gradual: `Dyn` é compatível com tudo; um erro só é emitido quando os **dois** lados são
conhecidos e incompatíveis. É a regra *consistent-with* de Siek e Taha, que o `infer.rs` já
segue para literais.

### T2 — Uma tabela de tipos partilhada (substitui a reinferência do compilador)

Em vez de introduzir uma HIR, o typeck produz uma *side-table* `NodeId → Ty` sobre o AST. O
`lower.rs` consome-a. Uma HIR só se justifica quando o desugaring começar a divergir entre o
interpretador e o compilador. O [ADR-0011](../adr/0011-reducao-da-superficie.md) (S4/S5) reduz
nós e torna-a menos necessária.

### T3 — Exaustividade e variantes

- `match` sobre um valor de tipo `enum` conhecido: os braços em falta dão **E0xxx estático**,
  com a lista das variantes em falta (ADOPT de R26).
- Uma variante inexistente num padrão dá erro estático.
- Com o escrutinado `Dyn`, mantém-se o E0547 em runtime.
- Payloads verificados contra a declaração do enum.

### T4 — Anotações desconhecidas são erro

`x: Foo` com `Foo` inexistente e `@banana` deixam de ser aceites em silêncio. Isto aplica o
invariante 1 (sem falha silenciosa) à superfície de tipos.

### T5 — `nil` e opcionais

- `?T` já existe. Com tipo conhecido, atribuir `nil` a `T` (não opcional) já é erro estático.
  Estende-se a parâmetros, campos e retornos.
- Usar um `?T` como `T` sem `if let`, `?` ou `unwrap_or` dá um aviso; passa a erro numa edição
  futura ([LE-015](adr/LE-015-compatibilidade-retroactiva.md)).

### T6 — Imutabilidade (definição honesta)

- **A ligação é imutável, o valor não.** `let x` não pode ser reatribuído (W0017 passa a erro
  em v0.5, como já anunciado). `xs.push(…)` e `p.x = …` continuam válidos, porque a semântica é
  de referência partilhada e o idioma está na documentação (`LANGUAGE.md:213`).
- Imutabilidade profunda: **REJECT** por agora (incompatível com o código existente). Pode
  aparecer depois como valor congelado (`freeze(x)`, verificado em runtime) se houver procura.
- `docs/LANGUAGE.md:79` tem de ser corrigido nesse sentido.

### T7 — Genéricos paramétricos (depois de T1–T3)

```ayize
fn primeiro<T>(xs: list<T>) -> ?T {
    return if len(xs) > 0 { xs[0] } else { nil }
}

fn maior<T: Ord>(a: T, b: T) -> T {   // o bound é um contrato existente
    return if a > b { a } else { b }
}
```

- Os bounds são **contratos** (o mecanismo estrutural que já existe). Não há traits nem
  coerência (ver [LE-009](adr/LE-009-interfaces-e-traits.md)).
- Os tipos genéricos de utilizador (`struct Par<A, B>`) são verificados, não ignorados.
- **Interpretador:** os genéricos são apagados (*type erasure*); o custo em runtime é zero.
- **AOT:** começa por *boxing* (`Ty::Dynamic`, que já compila); monomorfização só se o
  benchmark o justificar (R14 DEFER).
- Fora de âmbito: tipos de ordem superior, tipos associados, especialização, variância
  declarada.

### T8 — Pattern matching

ADAPT de R10, por ordem: padrões de tuplo (prometidos na SPEC e hoje SyntaxError), guards
(`x if x > 0 =>`) e padrões de struct (`Ponto { x, y: 0 } =>`). Ranges e bindings `@` ficam
adiados. Cada padrão novo vem com a regra de exaustividade correspondente.

### T9 — "Atravessável" (o Send da Ayize), inferido

Uma propriedade calculada pelo typeck: um tipo é atravessável se só contém dados (int, float,
bool, string, nil, lista, tuplo, mapa, canal), que é a regra actual de runtime
(`LANGUAGE.md:456`). Com tipo conhecido, passar um não-atravessável a `spawn` ou a um canal dá
erro estático em vez de E0571/E0558 em runtime. Não há sintaxe nova.

## 4. O que não entra (e porquê)

| Proposta | Porque não |
|---|---|
| Traits nominais com coerência | Um segundo mecanismo ao lado dos contratos estruturais |
| Lifetimes e borrow checking | Incompatíveis com a tipagem gradual (GAP §5) |
| Tipos dependentes / refinamento | A complexidade não paga o ganho no domínio actual; as shapes de tensor já têm um shape-check dedicado no typeck (`ayize-typeck/src/check.rs:152-170`, `shape::matmul_shape`/`broadcast_dims`) |
| Macros | Legibilidade; adiado até haver `reflect` + compile-time |
| Sobrecarga de funções | Duas formas de resolver uma chamada; os contratos cobrem o polimorfismo |
| Subtipagem de structs / herança | Fora do modelo Go que a Ayize adoptou |
| Compile-time evaluation (`const`, `comptime`) | DEFER: um `const` de módulo simples (literais e aritmética) pode entrar com o AEP certo; o `comptime` geral não |

## 5. Critérios de aceitação

1. T1: todas as sondas de "runtime E0510/E0554" da [auditoria](evidence/audit-frontend.md) com
   tipos conhecidos passam a ser rejeitadas por `check`. Nenhum programa da conformance
   (44/44) passa a ser rejeitado, porque a regra é gradual.
2. T2: `lower.rs` sem inferência própria; a suite diferencial interp ↔ AOT continua verde.
3. T3: diagnóstico de braços em falta com spans e com a lista de variantes.
4. Para cada regra nova: um programa válido e um inválido no directório de testes negativos
   (ver [modelo de segurança](AYIZE_SECURITY_MODEL.md)).
5. O tempo de `ayize check` sobre a conformance não sobe mais de 20 % (a medir; hoje não há
   linha de base, que é a primeira tarefa).
