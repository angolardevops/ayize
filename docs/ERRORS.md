# Códigos de diagnóstico do Ayize

Cada falha tem um **código** (`Exxxx`) e uma **mensagem que aponta a causa** — nunca
uma falha silenciosa. Erros de runtime trazem ainda um **traceback** com função e
linha. As mensagens são sempre em inglês (pilar de consistência).

- `E03xx`–`E05xx` (estáticos): apanhados por `ayize check`, antes de correr.
- `E05xx` (runtime): durante `ayize run`.
- `W000x`: avisos (não bloqueiam).

## Análise estática (compile time)

| Código | Significado |
|---|---|
| `E0308` | tipos incompatíveis (*mismatched types*) |
| `E0317` | a função declara tipo de retorno mas um caminho não retorna |
| `E0425` | nome não está em scope |
| `E0451` | `break`/`continue` fora de um ciclo (`for`/`while`/`loop`) |
| `E0510` | operação inválida entre tipos (ex.: `1 + "x"`) ou `let t: int = nil` |
| `E0513` | *shape mismatch* de tensores (formas incompatíveis em `@`) |
| `E0560` | o tipo não satisfaz um contrato: falta um método |
| `E0561` | contrato desconhecido referido num `type` |
| `W0001` | variável nunca usada (prefixa com `_` se intencional) |
| `W0002` | código inalcançável (depois de `return`) |
| `W0003` | módulo importado nunca usado (reportado por `ayize lint`) |

## Runtime

| Código | Significado |
|---|---|
| `E0420` | nome não definido em runtime |
| `E0426` | atribuição a nome não declarado (usa `let`), ou `import` de módulo desconhecido |
| `E0427` | import circular de um módulo |
| `E0500` | erro interno do interpretador (isto é um bug — reporta) |
| `E0501` | divisão ou resto por zero |
| `E0502` | índice fora do alcance da lista (diz o índice e o tamanho) |
| `E0503` | indexação inválida (valor não indexável, ou índice de tipo errado) |
| `E0505` | a condição (de `if`/`while`) não é um booleano |
| `E0512` | expoente negativo numa potência inteira (usa floats) |
| `E0521` | *overflow* de inteiros (aritmética verificada) |
| `E0522` | limite de recursão excedido (anti-DoS) |
| `E0523` | `?` aplicado a um valor que não é `Result` |
| `E0524` | um `Err` propagado por `?` saiu do programa sem ser tratado |
| `E0530` | valor não é chamável (não é função) |
| `E0531` | erro genérico de uma função nativa de módulo (stdlib) |
| `E0540` | acesso a campo num valor que não é struct |
| `E0541` | a struct não tem esse campo |
| `E0542` | o tipo / map / string não tem esse método |
| `E0543` | chamada de método inválida sobre o valor |
| `E0544` | o módulo não tem esse membro |
| `E0545` | `len` não aceita argumentos |
| `E0546` | falta um argumento (posicional ou de chave) à chamada |
| `E0547` | chave não encontrada no map |
| `E0548` | as chaves de um map têm de ser strings |
| `E0549` | a *loss* não é finita (NaN/Inf) — guarda de determinismo no treino |
| `E0550` | `assert` falhou |
| `E0551` | não é possível desempacotar (o valor não é tuplo nem lista) |
| `E0552` | *destructuring* com aridade errada (nº de nomes ≠ tamanho do valor) |

> Esta lista cobre os códigos principais. Alguns são reutilizados em contextos
> próximos (ex.: `E0426` para nome não declarado e import desconhecido) — a
> mensagem distingue sempre o caso concreto.
