# Especificação da linguagem Ayize

Especificação **normativa** do Ayize: a gramática léxica e sintática (EBNF), a
semântica operacional do núcleo, e o sistema de tipos. É a fonte de verdade que separa a **linguagem** da sua
*implementação de referência* ([`ARCHITECTURE.md`](ARCHITECTURE.md)). Onde esta spec e
a implementação divergirem, **a spec é a norma** e a divergência é um *bug*.

Convenções: `EBNF` com `{X}` = zero-ou-mais, `[X]` = opcional, `|` = alternativa,
`'x'` = terminal literal. Os juízos de semântica usam a forma small-step `e → e'`.
Versão da spec: **1.0** (corresponde à linguagem da série 0.1.x).

---

## 1. Estrutura léxica

```ebnf
program      = { item } ;
comment      = line_comment | block_comment | doc_comment ;
line_comment = '//' { ¬newline } ;
block_comment= '/*' { any } '*/' ;          (* não-aninhado *)
doc_comment  = '///' { ¬newline } ;          (* anexa-se ao item seguinte *)

ident        = (letter | '_') { letter | digit | '_' } ;
int_lit      = digits | '0x' hex { hex | '_' } | '0o' octal { octal | '_' } | '0b' bit { bit | '_' } ;
digits       = digit { digit | '_' } ;
float_lit    = digits '.' digits [ exponent ] | digits exponent ;
char_lit     = "'" ( char | escape ) "'" ;    (* o mesmo que a string de um carácter *)
string_lit   = '"' { string_char | interpolation } '"' ;
bytes_lit    = 'b"' { ascii_char | '\' ('n'|'t'|'r'|'0'|'\'|'"'|"'"|'x' hex hex) } '"' ;
interpolation= '${' expr '}' ;               (* interpolação de expressões *)
bool_lit     = 'true' | 'false' ;
nil_lit      = 'nil' ;
```

**Palavras-chave reservadas.** `fn let mut if else for in while loop break continue
return match defer spawn select contract enum type import extern pipeline with is
true false nil tensor chan dyn list set dict`. Uma palavra-chave pode, ainda assim,
ser usada como **nome de membro** depois de `.` (ex.: `args.set(...)`).

**Operadores e pontuação.** `-> <- => == != <= >= && || ..= .. :: |> ** @ + - * / %
= += -= *= < > ! . , ; : ( ) { } [ ]`.

---

## 2. Gramática sintática

```ebnf
item        = fn_decl | type_decl | enum_decl | import_decl | contract_decl ;

import_decl = 'import' ident [ 'as' ident ] ;
fn_decl     = [ doc_comment ] 'fn' ident '(' [ params ] ')' [ '->' type ] ( block | '=>' expr ) ;
params      = param { ',' param } ;
param       = [ 'mut' ] ident [ ':' type ] ;
type_decl   = 'type' ident '{' { field | method } '}' ;
field       = ident ':' type ;
method      = fn_decl ;
enum_decl   = 'enum' ident '{' variant { ',' variant } '}' ;
variant     = ident [ '(' type { ',' type } ')' ] ;

name        = [ ident '.' ] ident ;                    (* `lib.P`: o tipo, contrato ou variante de um módulo importado *)
type        = name [ '<' type { ',' type } '>' ]   (* genéricos *)
            | '[' type ']'                            (* lista *)
            | '?' type                                (* opcional *)
            | '(' [ type { ',' type } ] ')'           (* tuplo; `(T)` só agrupa *)
            | 'fn' '(' [ type { ',' type } ] ')' [ '->' type ]   (* função *)
            | 'dyn' ;

block       = '{' { ';' | stmt } '}' ;   (* ';' é separador/terminador OPCIONAL *)
program     = { ';' | item } ;
stmt        = let_stmt | assign_stmt | expr_stmt | return_stmt
            | if_stmt | while_stmt | loop_stmt | for_stmt | match_stmt
            | 'break' | 'continue' | 'defer' expr | spawn_stmt | select_stmt
            | fn_decl ;   (* local: vê-se a si própria *)

let_stmt    = 'let' ( [ 'mut' ] ident | pattern ) [ ':' type ] '=' expr ;   (* o padrão casa sempre: E0624 *)
assign_stmt = lvalue ( '=' | '+=' | '-=' | '*=' ) expr ;
return_stmt = 'return' [ expr ] ;
for_stmt    = 'for' pattern 'in' expr block ;
while_stmt  = 'while' expr block ;
loop_stmt   = 'loop' block ;
if_stmt     = 'if' expr block [ 'else' ( if_stmt | block ) ] ;
match_stmt  = 'match' expr '{' { match_arm } '}' ;
match_arm   = pattern [ 'if' expr ] '=>' ( expr | block ) [ ',' ] ;
pattern     = simple_pat { '|' simple_pat } ;
simple_pat  = '_' | ident | literal | 'nil' | tuple_pat | list_pat | struct_pat | ctor_pat ;
tuple_pat   = '(' pattern ',' [ pattern { ',' pattern } ] ')' ;
list_pat    = '[' [ ( pattern | '..' [ ident ] ) { ',' ( pattern | '..' [ ident ] ) } ] ']' ;   (* um só '..' *)
struct_pat  = name '{' [ ident [ ':' pattern ] { ',' ident [ ':' pattern ] } ] [ ',' '..' ] '}' ;
ctor_pat    = name [ '(' pattern { ',' pattern } ')' ] ;   (* Ok(x), Variante(a,b) *)
```

### Expressões (precedência, da menor para a maior)

```ebnf
expr        = pipe ;
pipe        = ternary { '|>' ternary } ;                 (* x |> f  ≡  f(x) *)
ternary     = or [ 'if' or 'else' or ] ;                 (* if/match também são expr *)
or          = and { '||' and } ;
and         = cmp { '&&' cmp } ;
cmp         = range { ('==' | '!=' | '<' | '<=' | '>' | '>=' | 'is') range } ;
range       = bit_or [ ( '..' | '..=' ) bit_or ] ;
bit_or      = bit_xor { '|' bit_xor } ;
bit_xor     = bit_and { '^' bit_and } ;
bit_and     = shift { '&' shift } ;
shift       = add { ('<<' | '>>') add } ;
add         = mul { ('+' | '-') mul } ;
mul         = unary { ('*' | '/' | '%' | '@') unary } ;   (* '@' = matmul *)
unary       = ('!' | '-' | '~') unary | go_expr | power ;
go_expr     = 'spawn' [ 'go' ] unary ;                   (* → Task; com 'go', paralela M:N *)
power       = postfix [ '**' unary ] ;                    (* associativo à direita *)
postfix     = primary { call | index | field | method } ;
call        = '(' [ args ] ')' ;
index       = '[' ( expr | slice ) ']' ;
slice       = [ expr ] '..' [ expr ] | [ expr ] '..=' expr ;  (* lista, string ou bytes; E0502 fora dos limites *)
field       = '.' ident ;
method      = '.' ident '(' [ args ] ')' ;
primary     = literal | ident | '(' expr ')' | list_lit | map_lit | set_lit
            | tuple_lit | lambda | if_expr | match_expr | block ;
lambda      = 'fn' '(' [ params ] ')' [ '->' type ] ( '=>' expr | block ) ;
list_lit    = '[' [ expr { ',' expr } ] ']'
            | '[' expr 'for' pattern 'in' expr [ 'if' expr ] ']' ; (* comprehension *)
set_lit     = 'set' '{' [ expr { ',' expr } ] '}' ;
map_lit     = '{' [ entry { ',' entry } ] '}'
            | '{' entry 'for' pattern 'in' expr [ 'if' expr ] '}' ;
entry       = expr ':' expr ;
```

---

## 3. Modelo de valores

```
v ::= n            (inteiro i64)        | r  (float f64)   | b (bool)
    | n:T          (T em i8 i16 i32 u8 u16 u32 u64)        | r:f32
    | d:decimal    (m · 10⁻ˢ, com |m| < 2⁹⁶ e 0 ≤ s ≤ 28)
    | s (string)   | nil                | b"…" (bytes: imutável)
    | [v…]         (lista)              | (v…) (tuplo)     | {k:v…} (map)
    | set{v…}      | Ok(v) | Err(v)
    | ⟨λ, ρ⟩       (closure: corpo + ambiente)
    | struct       | enum               | obj            (objecto da stdlib)
```

`int` é um `i64` e `float` um IEEE-754 `f64`; os de tamanho fixo têm a largura do nome. Toda a
**aritmética inteira é verificada**, e não há conversões implícitas entre larguras. A
igualdade estrutural compara valores por forma e conteúdo. Listas/maps/structs têm
**semântica de referência** partilhada (mutação visível através de aliases).

---

## 4. Semântica operacional (small-step, núcleo)

Configuração: `⟨e, ρ, σ⟩` — expressão, ambiente `ρ` (nome → endereço), *store* `σ`
(endereço → valor). Reduções `→` sobre o núcleo. (`E[·]` = contexto de avaliação;
avaliação **estrita**, esquerda-para-direita.)

**Variáveis e let.**
```
⟨x, ρ, σ⟩ → ⟨σ(ρ(x)), ρ, σ⟩
⟨let x = v, ρ, σ⟩ → ⟨nil, ρ[x↦a], σ[a↦v]⟩         (a fresco)
```

**Aritmética verificada (a marca do Ayize).**
```
n₁ + n₂ → n        se n = n₁ + n₂ não transborda i64
n₁ + n₂ → Err(E0521)  se transborda                  (nunca *wrap* silencioso)
a:T + b:T → Err(E0521)  se a + b não cabe em T        (idem para as outras larguras)
a:T + b:U → Err(E0510)  se T ≠ U                      (um literal toma o tipo do outro operando)
d₁ ⊕ d₂ → d | Err(E0640)  com ⊕ em + − *                (exacto ou erro; um inteiro alarga para decimal)
d₁ / d₂ → d                                          (exacto se couber; senão, half_even à última casa)
d ⊕ r:float → Err(E0510)                             (também em == e <)
n / 0  → Err(E0501)                                  (divisão por zero é erro)
```

**Condição estritamente booleana** (não há coerção para `false`):
```
⟨if e b₁ else b₂⟩ → ⟨b₁⟩   se ⟨e⟩ →* true
⟨if e b₁ else b₂⟩ → ⟨b₂⟩   se ⟨e⟩ →* false
⟨if e …⟩          → Err(E0505)   se ⟨e⟩ →* v ∧ v∉{true,false}
```

**Curto-circuito.** `e₁ && e₂`: avalia `e₂` **apenas** se `e₁ →* true` (idem `||`
com `false`). Logo um efeito/erro em `e₂` não ocorre se `e₁` o curto-circuitar.

**Propagação de erros (`?`).** Para `e?`:
```
Ok(v)?  → v
Err(w)? → return Err(w)            (propaga, abandonando o corpo da função)
```

**Aplicação.** Closures verificam **aridade** antes de ligar (nunca truncam):
```
⟨(⟨λ,ρ'⟩)(v₁…vₖ)⟩ → Err(E0581)            se aridade(λ) ≠ k
⟨(⟨λx₁…xₖ.e, ρ'⟩)(v₁…vₖ)⟩ → ⟨e, ρ'[xᵢ↦aᵢ], σ[aᵢ↦vᵢ]⟩   caso contrário
```

**Pipe.** `x |> f` ≡ `f(x)`; `x |> f(a)` ≡ `f(x, a)`.

**Determinismo.** Para todo `e` fechado, a relação `→*` é **uma função** (no máximo
um valor normal): mesmo programa + mesmas *seeds* ⇒ mesmo resultado. Ver
[`REPRODUCIBILITY.md`](REPRODUCIBILITY.md).

---

## 5. Sistema de tipos

Tipos: `τ ::= int | float | i8 | i16 | i32 | u8 | u16 | u32 | u64 | f32 | decimal | bool | string | bytes | nil | [τ] | set<τ> | map<string, τ> | (τ…) |
fn(τ…) -> τ | ?τ | Nome | dyn`. `()` é o tuplo vazio: o retorno de quem não devolve valor. O
tipo desconhecido `dyn` é **consistente** (`~`) com qualquer tipo:

```
τ ~ τ        dyn ~ τ        τ ~ dyn        [τ]~[σ] se τ~σ        (compatibilidade)
```

**Assinaturas.** Uma função com nome e um método declaram o tipo de cada parâmetro e o do retorno; sem `->`,
o retorno é `()`. Um campo de `struct` declara o seu. O que faltar é `E0626`. Na `main`, um `?` não obriga a
um `->`.

**Inferência.** Um `let`, um parâmetro de uma função anónima e um argumento de tipo genérico têm o tipo que
o valor ou o contexto dão. Se o valor não o diz por inteiro (`[]`, `{}`, `nil`, `chan()`), diz-o o uso que se faz
da variável. Um tipo que fica por saber, ou um literal com valores de tipos diferentes, é `E0628`: `dyn` nunca é
inferido. Uma variável tem um só tipo: atribuir-lhe um valor de outro é `E0510`.

**Sem conversões implícitas.** Os dois operandos de `+ - * / % **` e das comparações de ordem têm o mesmo
tipo; `int` com `float` é `E0510`. Um literal inteiro não é um `float`. `==` compara valores de qualquer tipo.

**Cobertura.** Um `match` sobre um tipo conhecido cobre todos os valores dele (`E0627`).

**Opcionais.** Um `?T` não serve onde se pede um `T` (`E0510`). Uma variável `?T` é um `T` onde a condição o
garante: no ramo de `x != nil`, à direita de `x != nil &&` e de `x == nil ||`, e depois de um `if x == nil` que
não chega ao fim. Uma atribuição desfaz a garantia, e uma closure não a tem para uma variável `mut`.

**Fronteira com `dyn`.** Um valor `dyn` passa na análise e é verificado em execução, quando entra num sítio com
tipo (`E0554`, `E0555`, `E0556`, `E0566`) ou numa operação. Uma incompatibilidade é sempre um erro explícito.

**Por cumprir.** A implementação de referência só verifica em execução um valor de tipo `T` dentro de uma função
genérica, um valor visto por um contrato, e o de um tipo de outro módulo ([AEP-0043](aep/AEP-0043.md)).

---

## 6. Conformância

Uma implementação é **conforme** se aceita exatamente os programas desta gramática e
reproduz a semântica do §4–§5. A *suite de conformância* **executável** vive em
`ayize-lang/conformance/` (programas `.az` + a saída exacta `.out`); qualquer
implementação tem de a reproduzir byte-a-byte. Ver [AEP-2](aep/AEP-0002.md). A par
disso, os testes da implementação de referência (`cargo test`) e os exemplos em
`examples/` verificam o comportamento. Os códigos de erro `E0xxx` referidos aqui estão
catalogados em [`ERRORS.md`](ERRORS.md).

---

Ver também: [`LANGUAGE.md`](LANGUAGE.md) (referência informal com exemplos),
[`ARCHITECTURE.md`](ARCHITECTURE.md) (implementação), [`PAPER.md`](PAPER.md)
(relatório técnico).
