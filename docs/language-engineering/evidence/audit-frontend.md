# Evidência — front-end e sistema de tipos

> Auditoria realizada a 2026-12-21 sobre o commit `ac0fbf7` (binário instalado 0.51.0).
> Método: leitura de código + ~30 programas-sonda corridos com `ayize check` e `ayize run`.
> "Estático" = rejeitado por `check`; "runtime" = só falha em `run`.

**Pipeline.** `ayize run` corre a análise estática completa antes de interpretar: `cmd_run`
(`ayize-cli/src/main.rs:714-746`) → `ayize_driver::analyse` (`ayize-driver/src/lib.rs:54-115`):
resolver de nomes, E0432 (import não usado), `check_function` (retornos), lints, contratos,
`ayize_typeck::check_program`. Erros bloqueiam a execução; avisos são impressos.

| Item | Estado | Evidência | Notas |
|---|---|---|---|
| Tipagem estática vs gradual | PARTIAL | `typeck/program.rs:1-8,28-67` — identificadores e chamadas ligados a `Ty::Dyn` | Apanha: literal-vs-literal (`1+"a"` E0510), `let t:int="hello"`, retorno incompatível, tipo de retorno declarado de chamadas directas. Não apanha: `let a=1; a+"x"` (runtime E0510); `add(s,2)` com `s` string (runtime E0554); `let ys:list<int>=["a"]` (aceite silenciosamente). Parâmetros anotados e campos verificados só em runtime (E0554, E0556). |
| Inferência | PARTIAL | `typeck/infer.rs` (unificação, `Ty::Var`), `ty.rs:7-35` | Unificação só sobre literais e anotações; variáveis são `Dyn`. |
| Genéricos | MISSING | `ast.rs:708` `Function` sem parâmetros de tipo | `fn id<T>(x:T)` → SyntaxError. `list<T>`, `set<T>`, `chan<T>`, `tensor<T>` são formas built-in. `Foo<int>` parseado e ignorado. Sem monomorfização. |
| ADTs / enums com payload | IMPLEMENTED (dinâmico) | `ast.rs:684-700` `EnumDecl`/`EnumVariant` | Tipos do payload não verificados estaticamente. |
| Structs | IMPLEMENTED | `ast.rs:548` `StructDecl`; `type`-registo deprecado (W0021, `ayize fix`) | Campos verificados em runtime (E0556). Tipo desconhecido em anotação aceite. |
| Pattern matching | PARTIAL | `ast.rs:457-468` `Pattern` = Int, Str, Bool, `_`, Binding, Ctor | Sem tuplos (a SPEC lista-os), guards, ranges ou structs. `if let` para opcionais (`ast.rs:380`). |
| Exaustividade | MISSING (estática) | nada em sema/typeck; runtime E0547 (`stdlib/codes.rs:65`) | Variante inexistente `Blue =>` aceite. Só o lowering do compilador verifica (`compiler/lower.rs:2262`). |
| Option/Result e `?` | IMPLEMENTED (dinâmico) | `Ok`/`Err` built-in, tipo `?T`, `IfLet` | Propagação com `?` correcta. |
| `nil` | EXISTE | token `Nil` (`lexer/token.rs:126`) | `nil + 1` → runtime E0510; `let t:int=nil` apanhado estaticamente. |
| Imutabilidade por defeito | PARTIAL | `sema/resolver.rs:182-196` W0017 | Reatribuir `let` é aviso ("erro em v0.5"). `p.x = 5` com `let p` aceite sem diagnóstico; `xs[i] = v` idem. |
| `set` | — | token `Set` | É a colecção hash-set (`set<T>`, `set{1,2}`), não atribuição. |
| Contratos / `impl` | IMPLEMENTED (estrutural, dispatch dinâmico) | `ast.rs:535`; `sema/contracts.rs`; `type_satisfies` no driver | Satisfação estrutural sem `impl`; com `impl` explícito, método em falta → E0560 estático; parâmetro tipado por contrato verificado em runtime. |
| Visibilidade | PARTIAL (convenção) | runtime E0557 | Prefixo `_` = privado; sem `pub`. |
| Instruções soltas no topo | **BROKEN** | `parser/stmt.rs:491-532` `parse_script` | Com `fn main`, instruções de topo são descartadas em silêncio (`print("TOP")` e um nome indefinido passam `check`). |
| Módulos / imports | IMPLEMENTED (básico) | `ast.rs:628` `Import`; E0432 (driver:79-90) | `import mod.util` liga só `mod` (`ast.rs:631`) → `util.helper()` dá E0425. |
| Reflexão | IMPLEMENTED (mínima) | builtin `reflect` | `reflect(Sq)` → `TypeInfo`; `reflect(int)` → E0425. |
| Avaliação em compile-time | MISSING | sem `const`/`comptime` | Só divisão por zero literal (W0010). |
| Macros | MISSING | — | |
| Compilação condicional | MISSING | — | |
| `@annotations` | PARTIAL / quase DOCUMENTED_ONLY | `stmt.rs:584-596` recolhe `Vec<String>`; só `fmt.rs` lê | `@banana_inexistente`, `@inline` aceites sem efeito. |
| Overflow inteiro | IMPLEMENTED (verificado, runtime) | E0521 | Nunca faz wrap. |
| Limites de array | IMPLEMENTED (runtime) | E0502 | Índices negativos contam do fim. |
| Divisão por zero | IMPLEMENTED | int runtime E0501; literal W0010 (sem span) | float → `inf`. |
| Diagnósticos | PARTIAL / bons | caret estilo Python, `[E0xxx]`, hints, `AYIZE_LANG=pt` | 82 entradas em `stdlib/codes.rs`; 117 códigos distintos no código; 22 em falta em ERRORS.md; E0308 documentado mas inexistente. Sem "did-you-mean". Variável não usada (E0431) é **erro**, mas o hint diz "warning". |
| Gramática formal | DOCUMENTED_ONLY, desactualizada | EBNF em `docs/SPEC.md` ("spec 1.0 … série 0.1.x") | Lista keywords removidas (`extern pipeline with is dict`); faltam `struct impl model …`; lista tuple patterns e `is`, ambos rejeitados. |
| Keywords | 39 | `lexer/token.rs:72-133` | |
| Técnica de parsing | Pratt (expr) + descida recursiva | `parser/expr.rs:59` `infix_bp`, `:135` | Lexer `logos` (DFA). |
| AST | `ayize-parser/src/ast.rs` (716 linhas) | | |
| HIR separada | MISSING | | Sema/typeck sobre AST; MIR tipada só em `ayize-compiler/src/mir.rs`. |
| `compiler/lexer.az`, `parser.az` (self-hosting) | EXPERIMENTAL, não usados | `check` falha em ambos | Não referenciados pelo build ou testes. |
