# Changelog

Todas as mudanças notáveis da Ayize. Formato baseado em [Keep a Changelog](https://keepachangelog.com);
versionamento [SemVer](https://semver.org). Prosa em português; código e mensagens de erro em inglês.

## [0.2.1] — 2026-06-22

### Backend nativo (AEP-0019 Fase 4)
- **Listas de escalares agora são mutáveis** no backend compilado (JIT + AOT): `xs.push(v)` e
  `xs[i] = v`, com **aliasing correto** (`let ys = xs; ys.push(3)` faz `xs` ver a mudança, como o
  `Rc<RefCell>` do interpretador). O `AyList` passou a *handle* fixo + buffer crescível separado (o
  *handle* nunca se move); `release` liberta buffer + *handle*; leak-free incluindo o realloc. (#322)

## [0.2.0] — 2026-06-22

Marco maior: a Ayize ganha um **backend nativo** (compilação AOT para binário ELF), uma **toolchain
ao nível do cargo/go** com ecossistema de pacotes git, e **rigor estático estilo Go**. O núcleo
LLM-native e a stdlib mantêm-se; tudo o que segue é aditivo ou corrige comportamento, com a
equivalência *compilado ≡ interpretado* como contrato.

### Backend nativo compilado (AEP-0019) — o destaque

- **IR tipada de nível médio (MIR)** entre a AST e o LLVM (`ayize-compiler/src/mir.rs`): CFG/SSA com
  tipos (`I64/F64/Bool/Str/List/Tuple/Struct/…/Dynamic`); `Dynamic` localiza a decisão de *fallback*
  num único ponto. Verificador + interpretador da MIR, validados por equivalência MIR ≡ interpretador.
  (#311)
- **O backend LLVM passa a compilar a partir da MIR** (deixa de ler a AST): fonte única de verdade
  para o *fallback* e para a geração de código; ~265 linhas de duplicação removidas. (#312)
- **`ayize build --native`** — compilação **AOT** para um **binário ELF nativo** real (emite
  ficheiro-objecto via LLVM + liga com `cc`); programa fora do subset → erro claro, nunca *fallback*
  silencioso. (#316)
- **Runtime nativo `ayize-rt`** (crate novo, sem dependências de terceiros): cabeçalho de *refcount* +
  alocador sobre `malloc`. (#317)
- **Tuplos** (#304), **strings + `print`** (#317), **interpolação `"${…}"`** (#319) e **listas
  homogéneas de escalares** (literal/indexação/`.len()`/`for`) (#320) compilam para nativo —
  todos `native ≡ interpretador`, incluindo floats *shortest-round-trip*.
- **Gestão de memória leak-free**: `retain`/`release` balanceados emitidos no fim de escopo
  (provado por contagem de objectos vivos a regressar ao baseline em 100k iterações; o JIT corre
  *in-process*, logo um *double-free* rebentaria os testes). (#318)
- Planos de implementação: **AEP-0019** (AOT LLVM), **AEP-0020** (kernels GPU de produção),
  **AEP-0021** (transporte NCCL/MPI). (#292)

> O backend compilado é *opt-in* de build (`--features jit`, requer LLVM 18). Subset actual:
> aritmética int/float, control-flow, recursão, structs+métodos, tuplos, strings (concat/interp/print)
> e listas de escalares imutáveis. Mutação de listas, listas heterogéneas, `Result`/`?`, enums e
> closures no backend são trabalho futuro da Fase 4.

### Toolchain & ecossistema (nível cargo/go) (#293, #294)

- Ecossistema **estilo Go (git, descentralizado)**: `Ayize.toml` com dependências git/path e
  `[workspace]`; **`Ayize.lock`** com o SHA exacto (reprodutível); semver + *resolver* transitivo;
  cache de git content-addressed.
- Comandos novos: **`build`** (binário self-contained), **`install`** (`~/.ayize/bin`), **`add`**
  (git/path/`url@tag`), **`update`**, **`tree`**, **`publish`** (modelo git-tag), **`bench`**,
  **`lint`**, **`doc`**.
- Os drivers SQL passam a estar atrás de uma *feature* opcional `sql` (binário ~10% mais pequeno
  sem eles). (#288)

### Linguagem

- **`&&` e `||` agora curto-circuitam** (interpretador + MIR + JIT) — o idioma `x != 0 && 10/x > 1`
  deixa de rebentar quando `x == 0`. (#313, #314)
- **`;` é um separador/terminador opcional** de statements (antes qualquer `;` dava erro de parse).
  (#297)
- **Declarações não usadas são erros de compilação, estilo Go**: variável local não usada (**E0431**)
  e import não usado (**E0432**) abortam `run`/`check`; parâmetros não usados continuam aviso;
  escape com prefixo `_`. (#301)
- **Lints estilo `go vet`/clippy** (avisos, não bloqueiam) — `W0004`–`W0016`: shadowing, auto-
  atribuição, comparação redundante, braço de `match` inalcançável, `Result` ignorado (errcheck),
  `mut` desnecessário, divisão por zero literal, condição constante, comparação com booleano literal,
  alias de import redundante, `else` desnecessário, operando booleano redundante, chave/elemento
  duplicado; e o código morto (`W0002`) passou a ser detectado de facto (estava implementado mas
  nunca ligado) e cobre `break`/`continue`. (#305, #307, #309)

### SQL — *beta-gate* fechado (#283, #284, #285)

- **API unificada** `query/rows/exec(sql[, params])` + `close()` nos três clientes (SQLite/Postgres/
  MySQL); o *dump* de tabela do SQLite passou a `read_table`.
- **Queries parametrizadas no SQLite** (ligadas ao nível do token — à prova de injeção).
- **Postgres `sslmode` não-silencioso**: aviso único quando a ligação fica não-autenticada.
- Ponte **`data.from_rows`/`from_cols`** + `frame.to_csv`/`to_json` (SQL → DataFrame).
- **Durabilidade do *writer* SQLite** (fsync + nome de temporário único). (#283)

### Numérico / ML

- **Broadcasting + operações de *view*** no autograd (add/sub/mul/div com *backward* por sum-reduce;
  reshape/permute/transpose), *gradient-checked*. (#287)

### Concorrência (#289)

- **Uma só superfície CSP** sobre os dois backends (cooperativo + M:N): a `queue` aceita os mesmos
  operadores `<-`/`close`/`for v in` que `chan`.
- Corrigido o *leak* do registo global de tarefas de `parallel.go` (passa a encolher após `wait`).

### Editor — VSCode & LSP (#302)

- **Highlight de `spawn go`**; **code actions** no LSP: remover import não usado (organize-imports
  automático ao salvar, estilo gopls) e prefixar variável não usada com `_`.

### Documentação & estrutura

- Guias novos: **tour/getting-started**, concorrência, *debugging*, modelos (carregar GGUF/safetensors),
  testes, referência do CLI; `PACKAGES.md` reescrito para o ecossistema git; `ERRORS.md` com causa +
  remediação por código. (#295, #296)
- *Toolchain* fixado (MSRV), `rustfmt`/`clippy`/`deny.toml`, **matriz de CI**, benchmarks `criterion`;
  fronteira *frontend → IR → backend* documentada. (#291)

### Correcções

- **`ayize fmt` sem perdas**: deixou de apagar `import`s e de transformar floats em ints (`3.0`→`3`).
  (#299)
- Estabilidade do *frame* de `eval_expr` (o limite de recursão E0522 volta a disparar antes de um
  stack overflow). (#314)

[0.2.1]: https://github.com/angolardevops/ayize/releases/tag/v0.2.1
[0.2.0]: https://github.com/angolardevops/ayize/releases/tag/v0.2.0
