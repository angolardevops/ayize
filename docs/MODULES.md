# Apêndice — Módulos *builtin* do Ayize

Referência completa de **todos os módulos da biblioteca padrão** e de **todas as
suas funções e métodos**. Tudo o que está aqui é importado com `import <módulo>` e
está em `crates/ayize-stdlib/`, sem nada a instalar, e quase tudo é escrito de raiz. A criptografia não: o
TLS é do `rustls`, os resumos são do RustCrypto e a aleatoriedade segura vem do sistema. A ligação ao
interpretador está em `crates/ayize-interp/src/modules.rs`.

## Convenções

- **Assinaturas.** `modulo.funcao(arg: tipo, ...) -> retorno`. Os tipos são os do
  Ayize: `int`, `float`, `number` (int ou float), `string`, `bool`, `list`, `map`,
  `nil`, mais os tipos-objecto da stdlib (`Tensor`, `Regex`, `Frame`, `Gpt`, …).
- **`?` (Result).** Funções marcadas com **`Result`** podem falhar; desempacota-as
  com `?` (propaga o erro) ou com `match`/`.unwrap_or(...)`. Ver
  [Erros como valores](LANGUAGE.md) e [`docs/ERRORS.md`](ERRORS.md).
- **`?` no tipo de retorno** (ex.: `string?`) significa "ou `nil`".
- **Objectos.** Vários módulos devolvem objectos com métodos próprios
  (ex.: `regex.new(...)` → `Regex`); os métodos estão listados sob o seu tipo.

> **Referência sempre-actual (`ayize doc`).** Esta página é o catálogo **curado**
> (com assinaturas, métodos e exemplos). Para a lista exaustiva e *auto-gerada* de
> módulos, funções e métodos da versão instalada, corre `ayize doc` — escreve
> `doc/reference.md` e `doc/reference.html` a partir das mesmas assinaturas que o
> `ayize check` usa. Para a folhear no browser, usa `ayize serve doc`
> (`http://127.0.0.1:8099/`). Ver [`CLI.md` → `doc`/`serve`](CLI.md#doc).

Índice rápido por domínio:

| Domínio | Módulos |
|---|---|
| Núcleo / sistema | [`math`](#math) · [`stats`](#stats) · [`random`](#random) · [`crypto`](#crypto) · [`hash`](#hash) · [`time`](#time) · [`regex`](#regex) · [`complex`](#complex) |
| Computação científica (f64) | [`sci`](#sci) |
| Ficheiros / dados | [`io`](#io) · [`fs`](#fs) · [`path`](#path) · [`os`](#os) · [`flags`](#flags) · [`csv`](#csv) · [`json`](#json) · [`toml`](#toml) · [`yaml`](#yaml) · [`encoding`](#encoding) · [`log`](#log) |
| Erros & controlo | [`error`](#error) · [`context`](#context) |
| Rede | [`net`](#net) · [`http`](#http) |
| Tensores / dados analíticos | [`linalg`](#linalg) · [`data`](#data) · [`dataset`](#dataset) · [`plot`](#plot) · [`image`](#image) |
| LLMs / treino | [`nn`](#nn) · [`gpt`](#gpt) · [`tokenizer`](#tokenizer) · [`quant`](#quant) · [`kvcache`](#kvcache) |
| Formatos / interop de modelos | [`gguf`](#gguf) · [`onnx`](#onnx) · [`dlpack`](#dlpack) |
| Escala / distribuído | [`dist`](#dist) · [`zero`](#zero) · [`vllm`](#vllm) |

---

## Núcleo & sistema

### `math`
Funções numéricas escalares (aceitam `int` ou `float`). Um argumento a mais ou a menos é erro E0533.

| Função | Descrição |
|---|---|
| `math.sqrt(x: number) -> float` | raiz quadrada |
| `math.exp(x: number) -> float` | `e^x` |
| `math.ln(x: number) -> float` | logaritmo natural |
| `math.log10(x: number) -> float` | logaritmo base 10 |
| `math.sin/cos/tan(x: number) -> float` | trigonometria |
| `math.floor(x: number) -> int` | arredonda para baixo |
| `math.ceil(x: number) -> int` | arredonda para cima |
| `math.round(x: number) -> int` · `math.round(x: number, digits: int) -> float` | arredonda ao mais próximo, a metade para longe de zero (`2.5 → 3`); com `digits` (0 a 22), a essas casas decimais, sobre o valor exacto do `float` (`math.round(2.675, 2)` dá `2.67`, porque `2.675` é `2.67499…`) |
| `math.abs(x: number) -> number` | valor absoluto (preserva int/float) |
| `math.pow(x: number, y: number) -> float` | `x^y` |
| `math.min(a, b)` / `math.max(a, b)` | menor / maior (tipo preservado) |
| `math.asin/acos/atan(x)` · `math.atan2(y, x)` | trigonometria inversa |
| `math.sinh/cosh/tanh(x)` | trigonometria hiperbólica |
| `math.log2(x)` · `math.log(x, base)` · `math.hypot(x, y)` · `math.cbrt(x)` | logs / hipotenusa / raiz cúbica |
| `math.clamp(x, lo, hi)` · `math.signum(x)` · `math.gcd(a, b)` · `math.lcm(a, b)` | utilitários |
| `math.is_nan(x)` · `math.is_inf(x)` · `math.is_finite(x)` | testes IEEE-754 → bool |
| **constantes:** `math.pi` · `math.e` · `math.tau` · `math.inf` · `math.nan` | valores `float` |

### `stats`
Estatística descritiva sobre listas numéricas. Devolvem `nil` se a lista for vazia.

| Função | Descrição |
|---|---|
| `stats.sum(xs: list[number]) -> float` | soma |
| `stats.mean(xs) -> float?` | média |
| `stats.median(xs) -> float?` | mediana |
| `stats.min(xs) -> float?` / `stats.max(xs) -> float?` | mínimo / máximo |
| `stats.var(xs, sample?: bool = false) -> float?` | variância (amostral se `true`) |
| `stats.std(xs, sample?: bool = false) -> float?` | desvio-padrão |
| `stats.quantile(xs, q: float) -> float?` | quantil `q` |
| `stats.corr(xs, ys) -> float?` | correlação de Pearson |
| `stats.mode(xs) -> float?` | valor mais frequente |
| `stats.normal_pdf(x, mean, std)` · `stats.normal_cdf(x, mean, std)` | densidade / distribuição acumulada da normal |

### `random`
PRNG reprodutível e semeável (xoshiro). `random.Rng(seed)` → objecto `Rng`.

**`Rng`**

| Método | Descrição |
|---|---|
| `rng.next_u64() -> int` | próximo inteiro de 64 bits |
| `rng.next_f64() -> float` | próximo float em `[0, 1)` |
| `rng.uniform(lo: float, hi: float) -> float` | float uniforme em `[lo, hi)` |
| `rng.normal(mean: float, std: float) -> float` | amostra gaussiana |
| `rng.range(lo: int, hi: int) -> int` | inteiro uniforme em `[lo, hi)` |
| `rng.shuffle(xs: list) -> nil` | baralha `xs` no sítio (Fisher–Yates) |
| `rng.choice(xs: list)` | um elemento aleatório (nil se vazia) |

> Para aleatoriedade **criptográfica** (chaves, tokens) usa o módulo [`crypto`](#crypto).

### `crypto`
CSPRNG do SO: bytes/inteiros/tokens criptograficamente seguros. Todas devolvem **`Result`**.

| Função | Descrição |
|---|---|
| `crypto.rand_bytes(n: int) -> Result<list[int]>` | `n` bytes aleatórios (0–255) |
| `crypto.rand_u64() -> Result<int>` | inteiro aleatório de 64 bits |
| `crypto.rand_below(max: int) -> Result<int>` | uniforme em `[0, max)`, `max > 0` |
| `crypto.token_hex(n: int) -> Result<string>` | token hex a partir de `n` bytes |
| `crypto.seal_key(b?: bytes) -> Result<SealKey>` | chave secreta nova, ou a que 32 bytes guardam; não se imprime nem se serializa. **Experimental** |
| `SealKey.export_secret() -> bytes` | o conteúdo da chave |
| `crypto.equal(a, b) -> bool` | dois `bytes`, ou duas chaves do mesmo tipo, em tempo constante |
| `crypto.seal(key, data, aad?) -> Result<bytes>` | XChaCha20-Poly1305: `nonce ‖ cifra ‖ etiqueta`, com um nonce novo de cada vez. **Experimental** |
| `crypto.open(key, sealed, aad?) -> Result<bytes>` | o conteúdo, ou um só erro se a chave, os dados ou o `aad` não baterem certo |
| `crypto.kdf(secret, info, n, salt?) -> bytes` | HKDF-SHA256; `info` não vazio, `n` de 1 a 8160 |
| `crypto.kem_keypair() -> Result<(KemPublic, KemSecret)>` | par X-Wing (X25519 e ML-KEM-768). **Experimental** |
| `crypto.kem_public(b) -> Result<KemPublic>` · `crypto.kem_secret(b) -> Result<KemSecret>` | as chaves a partir de 1216 e 32 bytes |
| `KemPublic.encapsulate() -> Result<(bytes, SharedSecret)>` | a cápsula a enviar e o segredo |
| `KemPublic.to_bytes()` · `KemPublic.fingerprint()` | os bytes, e o SHA-256 deles em hexadecimal |
| `KemSecret.decapsulate(capsule) -> Result<SharedSecret>` | o mesmo segredo; uma cápsula alterada dá outro, não um erro |
| `crypto.derive(shared, info, transcript?) -> SealKey` | HKDF-SHA256, com `salt = SHA-256(transcript)` |
| `crypto.sign_keypair(alg?) -> Result<(VerifyKey, SignSecret)>` | `"hybrid"` (ML-DSA-65 e Ed25519, RFC 10073, por omissão), `"mldsa65"` ou `"ed25519"`. **Experimental** |
| `crypto.verify_key(b, alg?)` · `crypto.sign_secret(b, alg?)` | as chaves a partir de bytes; o tamanho tem de ser o do algoritmo pedido |
| `SignSecret.sign(msg, context?) -> Result<bytes>` | a assinatura |
| `VerifyKey.verify(msg, sig, context?) -> bool` | `false` para tudo o que não confere |
| `VerifyKey.to_bytes()` · `VerifyKey.fingerprint()` | os bytes, e o SHA-256 deles em hexadecimal |
| `crypto.password_hash(password) -> Result<string>` | Argon2id (19 MiB, 2 passagens), no formato PHC. **Experimental** |
| `crypto.password_verify(password, stored) -> Result<bool>` | `Err` se `stored` estiver mal formado ou pedir mais de 256 MiB ou 16 passagens |

### `ffi`
Chama funções de uma biblioteca C (macOS e Linux; interpretador, JIT e AOT). A biblioteca tem de estar autorizada em
`[ffi] allow` no `Ayize.toml`, ou com `--allow-ffi`. Não é uma *sandbox* ([AEP-0037](aep/AEP-0037.md)).

| Função | Descrição |
|---|---|
| `ffi.open(nome: string, {"concurrent": bool}?) -> Result<FfiLib>` | abre uma biblioteca do sistema (`"z"`) ou um caminho com `/` |
| `lib.fn(nome, [tipos], retorno) -> Result<função>` | liga uma função C à assinatura declarada (até 6 argumentos) |
| `lib.handle(p, "função") -> Result<ponteiro>` · `p.close()` | liga a um ponteiro a função que o liberta · liberta já |
| `ffi.buffer(n ou bytes)` | memória que o C pode escrever: `len()`, `bytes(n?)`, `get(tipo, posição)`, `set(tipo, posição, valor)` |
| `ffi.i32` `i64` `u32` `u64` `f32` `f64` `bool` `str` `bytes` `ptr` `void` | os tipos da assinatura (`bytes` só como argumento, `void` só como retorno) |

### `uuid`
UUIDs (RFC 9562), inspirado no `google/uuid` do Go. Forma canónica `8-4-4-4-12`.

| Função | Descrição |
|---|---|
| `uuid.v4() -> Result<string>` | UUID aleatório (122 bits do CSPRNG) |
| `uuid.v7() -> Result<string>` | UUID **ordenado no tempo** (timestamp ms + aleatório) — ideal p/ IDs de pedido/trace e chaves |
| `uuid.parse(s: string) -> Result<string>` | valida e normaliza (aceita maiúsculas, sem hífens, `urn:uuid:`) |
| `uuid.is_valid(s: string) -> bool` · `uuid.version(s) -> Result<int>` · `uuid.nil() -> string` | utilitários |

### `text`
Normalização **Unicode** (UAX #15) — fidelidade de tokenização e comparação robusta de
texto. Validado contra o `unicodedata` do Python.

| Função | Descrição |
|---|---|
| `text.nfc(s: string) -> string` | composição canónica (a forma mais comum) |
| `text.nfd(s: string) -> string` | decomposição canónica |
| `text.nfkc(s: string) -> string` · `text.nfkd(s) -> string` | formas de compatibilidade (ex.: `ﬁ`→`fi`, `½`→`1⁄2`) |
| `text.levenshtein(a, b) -> int` · `text.similarity(a, b) -> float` | distância de edição (code points) · score `[0,1]` |
| `text.wrap(s: string, width: int) -> string` | *word-wrap* greedy (quebra em espaços, preserva parágrafos) |

### `chat`
Templates de **conversa** — renderiza `[{role, content}, …]` no formato de prompt de um
modelo (sem o motor Jinja completo).

| Função | Descrição |
|---|---|
| `chat.render(messages: list[map], format: string, add_generation_prompt?: bool) -> Result<string>` | formatos: `chatml`, `llama2`, `plain` |

### `collections`
Estruturas de conveniência. (Para um *defaultdict*, os mapas já inserem com `m[k] = v`.)

| Função | Descrição |
|---|---|
| `collections.counter(xs: list) -> map` | frequências por elemento (chave = texto do elemento) |
| `collections.most_common(xs: list, n?: int) -> list[(string, int)]` | mais frequentes (desc; empate por chave) |

### `bytes`
Ler e construir valores do tipo `bytes` (imutável, um byte por byte, fatias sem cópia; literal
`b"..."`). Os métodos do tipo estão em [LANGUAGE.md](LANGUAGE.md).

| Função | Descrição |
|---|---|
| `bytes.read(path: string) -> Result<bytes>` | um ficheiro inteiro |
| `bytes.from(x: string \| list[int] \| bytes) -> bytes` | conversão (`E0534` se um inteiro não couber em 0–255) |
| `bytes.builder() -> BytesBuilder` | `push(int)`, `extend(bytes \| string \| list)`, `len()`, `build() -> bytes` (esvazia-o) |
| `bytes.reader(b) -> BytesReader` | `u8()`, `u16_be()`/`u16_le()` até `u64`, `take(n)`, `skip(n)` e `end()` devolvem `Result`; `left()`, `pos()` |

As funções que recebem bytes aceitam `bytes` ou `list[int]`. As que já devolviam `list[int]` não
mudaram; devolvem `bytes`: `s.to_bytes()`, `bytes.read`, `recv_bytes`, `opts.raw` no `http` e
`objstore.get` ([AEP-0041](aep/AEP-0041.md)). Com `import bytes`, a função `bytes(s)` fica escondida
pelo módulo nesse ficheiro.

### `deque` / `heap`
Estruturas de dados mutáveis (partilhadas por referência, como as listas; não atravessam
`spawn go`/`parallel`). Leituras numa posição que não existe dão `nil`.

| Função / método | Descrição |
|---|---|
| `deque.new(items?, maxlen: int?) -> Deque` | fila de duas pontas, O(1) nas duas; com `maxlen`, janela limitada |
| `d.push_back(x)` · `d.push_front(x)` | devolve o item descartado por `maxlen`, ou `nil` |
| `d.pop_back()` · `d.pop_front()` · `d.front()` · `d.back()` · `d.get(i)` | `nil` se não existir; `i < 0` conta do fim |
| `d.extend(items)` · `d.rotate(n = 1)` · `d.clear()` · `d.len()` · `d.is_empty()` · `d.maxlen()` · `d.to_list()` | `x in d`, `for x in d` (da frente para trás) |
| `heap.min(key?)` · `heap.max(key?) -> Heap` | fila de prioridade; empates saem por ordem de inserção (FIFO) em ambas |
| `h.push(item)` · `h.push(item, prioridade)` | prioridade = `key(item)`, a explícita (heap sem `key`) ou o próprio item |
| `h.pop()` · `h.pop_with_priority()` · `h.peek()` · `h.peek_priority()` | `pop_with_priority` → `(prioridade, item)`; `nil` se vazia |
| `h.len()` · `h.is_empty()` · `h.clear()` · `h.to_list()` | `to_list` = ordem de `pop`, sem esvaziar |

Prioridades: `int`/`float`/`str` ou tuplos destes (lexicográfico), todas do mesmo tipo numa heap
(`E0546` se misturadas); `NaN` → `E0534`.

### `iter` / `func` / `opt`
Iteradores **preguiçosos** de passagem única (os métodos de lista continuam eager) e
combinadores de funções. `iter.from` faz snapshot da fonte; `collect`/`reduce`/`count`/`try_map` num
iterador que se sabe infinito dão `E0546`; uma função que puxa do próprio iterador dá `E0546`.

| Função / método | Descrição |
|---|---|
| `iter.from(xs)` | lista, tuplo, set, mapa (chaves), str (caracteres), deque ou `Iter` |
| `iter.count(start = 0, step = 1)` · `iter.repeat(x, n?)` · `iter.range(end)` · `iter.range(start, end, step = 1)` · `iter.iterate(f, x)` | fontes; `count`, `iterate` e `repeat` sem `n` não acabam |
| `it.map(f)` · `filter(p)` · `take(n)` · `skip(n)` · `take_while(p)` · `flat_map(f)` · `scan(f, init)` · `enumerate()` · `zip(o)` · `chain(o)` | adaptadores (devolvem `Iter`) |
| `it.collect()` · `try_map(f) -> Result` · `count()` · `reduce(f, init?)` · `next()` · `first()` · `find(p)` · `any(p)` · `all(p)` · `for x in it` | terminais |
| `func.compose(f, g, …)` | `f(g(x))`: a última aplica-se primeiro |
| `func.partial(f, args…, nome: v…)` | fixa argumentos; os nomeados da chamada final substituem os fixados |
| `opt.map(o, f)` · `opt.unwrap_or(o, d)` · `opt.ok_or(o, e) -> Result` | sobre um `?T`: aplica `f`, dá um valor por omissão, ou passa a `Result`; `nil` conta como ausente |

### `sql`
Bases de dados **sem driver externo** (tudo de raiz): **leitura e escrita de SQLite**,
**cliente PostgreSQL** (wire protocol v3) e **cliente MySQL/MariaDB**. AEP-18.

> Atrás da feature **`sql`** (no *default* do CLI; removível com `--no-default-features`).
> Num build sem ela, `import sql` dá `E0426: module \`sql\` not available: built without the
> 'sql' feature`.

| Função | Descrição |
|---|---|
| `sql.sqlite(path) -> Result<SqliteDb>` | abre um ficheiro SQLite (`.db`/`.sqlite`) |
| `sql.sqlite_exec(path, sql [, params]) -> Result<int>` | escreve (CREATE TABLE/INSERT/UPDATE/DELETE/DROP TABLE, `CREATE [UNIQUE] INDEX`/`DROP INDEX`), com `WHERE` rico, `AUTOINCREMENT` e `UNIQUE`; cria o ficheiro se não existir; devolve linhas afetadas. Os `?` no SQL são ligados de forma segura a partir de `params` |
| `sql.sqlite_query(path, sql [, params]) -> Result<list[map]>` | corre um `SELECT` rico — `[DISTINCT]`, projeção `* \| t.* \| expr [AS x]` (aritmética `+ - * / %`, `\|\|`, `FN(expr)…`), `INNER`/`LEFT [OUTER] JOIN … ON a.x=b.y` + `,`-cross (+ aliases), `WHERE …`, `GROUP BY`/`HAVING`, agregações (`COUNT`/`SUM`/`AVG`/`MIN`/`MAX`/`TOTAL`), `ORDER BY expr [ASC\|DESC], …`, `LIMIT n [OFFSET m]` / `LIMIT m, n`; subconsultas não-correlacionadas (escalar, `IN (SELECT…)`, `EXISTS`, `FROM (SELECT…) AS s`); linhas como `{coluna: valor}`. Os `?` no SQL são ligados de forma segura a partir de `params` |
| `sql.sqlite_vacuum(path) -> Result<nil>` | compacta/desfragmenta o ficheiro (reescrita densa e atómica) |
| `sql.postgres(url) -> Result<PgConn>` | liga a `postgres://user:pass@host:port/db?sslmode=require` |
| `sql.postgres(opts) -> Result<PgConn>` | liga via mapa `{host, port, user, database, password, connect_timeout_ms, read_timeout_ms, sslmode}` |
| `sql.mysql(url) -> Result<MyConn>` | liga a `mysql://user:pass@host:port/db[?sslmode=required]` (MySQL/MariaDB) |
| `sql.mysql(opts) -> Result<MyConn>` | liga via mapa `{host, port, user, database, password, connect_timeout_ms, read_timeout_ms, sslmode}` |

**`SqliteDb`** — **API unificada** (os mesmos verbos que `PgConn`/`MyConn`):
`query(sql [, params]) -> Result<list[map]>` (corre SQL — um `SELECT` rico, ver abaixo —
e devolve linhas como `{coluna: valor}`), `rows(sql [, params]) -> Result<list[list]>`
(corre SQL, linhas posicionais), `exec(sql [, params]) -> Result<int>` (escrita:
CREATE/INSERT/UPDATE/DELETE/DROP + `CREATE [UNIQUE] INDEX`/`DROP INDEX`, reescrita atómica
do ficheiro; devolve linhas afetadas), `close()`. Introspeção: `tables() ->
Result<list[string]>`, `columns(t) -> Result<list[string]>`. Despejo de uma tabela inteira:
`read_table(name) -> Result<list[map]>` (todas as linhas da tabela como `{coluna: valor}`).
`vacuum() -> Result<nil>` compacta o ficheiro.

> **API freeze (beta):** `query`/`rows`/`exec` **correm SQL** nos três clientes (SQLite,
> Postgres, MySQL). O antigo `sqlite.query(table)` (despejo de tabela) passou a chamar-se
> `read_table(name)`, e o antigo `query_sql` foi fundido em `query`. A sintaxe de placeholder
> é nativa de cada backend: `?` no SQLite e MySQL, `$1` no Postgres — só a assinatura ao nível
> da Ayize (`verbo(sql [, params])`) é que é idêntica.

**Colunas com o mesmo nome** — uma linha de `query` é um mapa, que só guarda um valor por
chave. Se o resultado tiver duas colunas com o mesmo nome (`SELECT * FROM a JOIN b …` com um
`id` em cada tabela; no Postgres, também `SELECT 1, 2`, que chama `?column?` às duas), o
resultado é `Err` (`E0534`), mesmo que não haja linhas. Dá um nome a cada uma com `AS`
(`SELECT a.id AS a_id, b.id AS b_id …`) ou usa `rows`, que lê por posição e as devolve todas.
Vale para `query` nos três clientes, `sql.sqlite_query`, `query_cursor` (MySQL) e `pipeline`
(Postgres). `id` e `ID` são chaves diferentes e não dão erro. O `Err` só aparece depois de o
servidor correr o SQL: um `INSERT … RETURNING` com colunas repetidas já escreveu.

**Vários statements num só SQL** — no Postgres, `query(sql)` e `rows(sql)` sem `params` aceitam
vários statements, mas só um pode devolver um resultado (`SET …; SELECT …`). Com dois ou mais
(`SELECT …; SELECT …`) é `Err` (`E0534`), depois de o servidor os ter corrido: faz uma chamada por
cada, ou usa `pipeline`. `exec` aceita qualquer script.

**Parâmetros (`?`) no SQLite** — `query`/`rows`/`exec` (e as free fns `sqlite_query`/
`sqlite_exec`) aceitam uma lista `params` opcional. Cada `?` é ligado **ao nível do token**
ao valor correspondente (tipado: int/float/string/bool/`nil`/blob como lista de bytes) — o
valor **nunca** é re-tokenizado nem re-parseado como SQL, por isso uma string como
`'; DROP TABLE t; --` fica guardada como **um único** literal de texto, jamais executada
(**à prova de injeção**). O nº de `?` tem de bater com o nº de valores (erro claro caso
contrário).

O `WHERE` (em
`UPDATE`/`DELETE`/`SELECT`) é uma expressão rica: comparações `= == != <> < <= > >=`
(numéricas ou de texto), `IS [NOT] NULL`, `LIKE` (`%`/`_`, *case-insensitive* ASCII),
`AND`/`OR`/`NOT` e parênteses (NULL numa comparação → linha excluída, como no SQLite); a
pseudo-coluna `rowid` é suportada. Suporta ainda **`AUTOINCREMENT`** (rowid monotónico via
`sqlite_sequence` — nunca reutiliza um rowid apagado), **índices** (a B-tree do índice é
reconstruída de raiz a cada escrita) com **`UNIQUE`** (duplicado → erro, ficheiro intacto;
`NULL`s distintos), e **preserva triggers/views** *verbatim*. `vacuum() -> Result<nil>`
compacta o ficheiro; uma mutação que não altera nada **não** reescreve o ficheiro
(caminho rápido no-op). O **`SELECT`** (`query`/`sqlite_query`) é rico, avaliado em
memória: projeção `*`, `t.*`, `col [AS x]`, `t.col`, **expressões** (`+ - * / %`, menos
unário, parênteses, concatenação `||`) e agregações
(`COUNT(*)`/`COUNT(col)`/`SUM`/`AVG`/`MIN`/`MAX`/`TOTAL`, que podem envolver expressões como
`SUM(a*b)`); `[DISTINCT]`; `INNER JOIN t2 ON a.x = b.y` e `LEFT [OUTER] JOIN` (preenche
`NULL` no lado sem correspondência) e *cross join* via `,` (+ aliases de tabela `FROM t a` e
refs qualificadas `a.col`; *nested-loop* em memória); `GROUP BY expr[, expr…]` com `HAVING
<expr>` (sobre os agregados do grupo / a linha representativa, incl. alias de saída);
**subconsultas** não-correlacionadas (escalar em `WHERE`/`SELECT`/`HAVING`/`ORDER BY`,
`x [NOT] IN (SELECT…)`, `[NOT] EXISTS (SELECT…)`, e `FROM (SELECT…) AS s`); `ORDER BY expr
ASC, b DESC, …` multi-coluna (ordem de tipos do SQLite: NULL < número < texto < blob);
`LIMIT n [OFFSET m]` e `LIMIT m, n`. A divisão `/` segue o SQLite (inteira entre inteiros,
real se algum operando for real; `÷0` → `NULL`). Ainda **não** suportados (erro claro):
`RIGHT`/`FULL OUTER JOIN` e subconsultas **correlacionadas**.
Suporta também **tabelas `WITHOUT ROWID`** (leitura **e** escrita): armazenadas na B-tree
de índice da PRIMARY KEY (colunas da PK primeiro no registo, depois as restantes; ordenadas
e únicas pela PK). Tipos: int/float/texto/`nil`/blob (lista de bytes). Validado contra o
`sqlite3` (Python) — `PRAGMA integrity_check = ok`, `index_list`/`EXPLAIN QUERY PLAN`,
*round-trip* de BDs com índice + AUTOINCREMENT + `WITHOUT ROWID`, e o `SELECT` rico
(agregações/GROUP BY/HAVING/JOIN/multi-ORDER) cruzado linha-a-linha; parser *fuzz-tested*
(à prova de ficheiros corrompidos).

**`PgConn`** (PostgreSQL) — `query(sql [, params]) -> Result<list[map]>`,
`rows(sql [, params]) -> Result<list[list]>`, `exec(sql [, params]) -> Result<int>` (linhas
afetadas), `param(chave) -> string?` (parâmetro do servidor, ex.: `server_version`),
`copy_in(sql, rows [, oids]) -> Result<int>` (bulk insert via `COPY … FROM STDIN`; `rows` é
uma lista de listas de escalares; devolve o nº de linhas carregadas),
`copy_out(sql [, oids]) -> Result<list[list]>` (bulk export via `COPY … TO STDOUT`; cada
célula é string ou `nil` para NULL),
`pipeline(statements) -> Result<list[map]>` (ver abaixo), `close()`. O `copy_in`/`copy_out`
usam, por omissão, o sub-protocolo COPY em **formato texto** (TAB/`\n` com escaping de
`\`/tab/newline/CR, `\N` = NULL) — muito mais rápido do que `INSERT`/`SELECT` linha-a-linha
(50k linhas carregadas em ~40 ms num Postgres 15 local).

**COPY binário** — quando o SQL contém `WITH (FORMAT binary)`, o `copy_in`/`copy_out`
mudam automaticamente para o **formato binário** do Postgres (assinatura `PGCOPY\n\xff\r\n\0`
+ framing por campo), ainda mais rápido e **exato** para `numeric`/`timestamp` (sem ida-e-volta
por texto). Como o formato on-wire binário tem de bater **exatamente** com o tipo de cada
coluna, passe a lista de OIDs por coluna como argumento extra: `copy_in(sql, rows, oids)` e
`copy_out(sql, oids)` (sem ela, o `copy_in` infere `int8`/`float8`/`bool`/`bytea`/`text` dos
valores — útil só quando as colunas são desses tipos; o `copy_out` sem OIDs devolve cada
campo como texto cru). OIDs comuns: `bool=16`, `bytea=17`, `int8=20`, `int2=21`, `int4=23`,
`oid=26`, `float4=700`, `float8=701`, `numeric=1700`, `date=1082`, `timestamp=1114`,
`timestamptz=1184`, `text=25`. Uma coluna `bytea` recebe/devolve uma lista de bytes (0..255).
Validado contra Postgres 15: o COPY binário e o texto descodificam nos **mesmos valores**
(incl. `9.99::numeric` e um `timestamp` round-trip exato).

**Pipelining** — `pipeline(statements)` envia vários *extended queries* de seguida e faz
**um único** `Sync` no fim (uma ida-e-volta para N statements em vez de N), depois lê todos
os resultados por ordem. `statements` é uma lista de `[sql, params]` (ou só uma string SQL).
Devolve uma lista de mapas, um por statement, na ordem: `{ok: bool, command_tag, affected,
rows}` (`rows` como `.query`). Se um statement falhar (`ErrorResponse`), o Postgres salta
os restantes até ao `Sync`: esse statement vem com `ok=false` e o erro no `command_tag`, e
os seguintes com `ok=false` e `command_tag` a começar por `SKIPPED` — o chamador recebe
sempre **um resultado por statement** (nunca falha em silêncio). Um statement com **colunas
repetidas** vem também com `ok=false`, `rows` vazio e o `E0534` no `command_tag`, mas o servidor
executou-o: `affected` é o valor real e os outros statements mantêm os seus resultados. Validado contra Postgres 15
(100 INSERTs numa só ida-e-volta; erro a meio reportado + restantes saltados).

Com `params` (lista) usa *prepared statements* `$1, $2, …` — **defesa contra
injeção** (os valores vão separados do SQL). O caminho parametrizado (`query(sql, [params])`)
usa **formato binário por coluna** — descreve o *statement* antes do Bind para escolher
binário só nos OIDs que sabe descodificar (int2/4/8, oid, float4/8, bool, bytea, **numeric**
exato, **date**, **timestamp/timestamptz**, época Postgres 2000-01-01) e texto nos restantes
(json/array/uuid → `decode_text`); o *simple query* (`query(sql)`) continua em texto.
Um `float4` lê-se com os dígitos da coluna (`0.1`, e não `0.10000000149011612`), igual com e sem `params`.
Autenticação `trust`/`cleartext`/`MD5`/
**SCRAM-SHA-256** (cripto via módulo `hash`, sem deps). Tipos descodificados por OID:
int/float/bool/`nil`/bytea (lista de bytes); numeric/timestamp/json/array como texto fiel.
**TLS** via `sslmode` (semântica `libpq`): `disable`, `prefer` (default), `require`,
`verify-ca`, `verify-full`. `require` cifra sem verificar o certificado (igual ao `libpq`);
`verify-full` valida cadeia + *hostname* contra os *roots* do SO (o modo seguro). Handshake
rustls (sem cripto à mão). Validado contra **PostgreSQL 15 real** (trust/SCRAM/MD5; TLS com
`pg_stat_ssl.ssl = t`; `verify-full` recusa cert auto-assinado; queries pesadas de 200k+ linhas).

**Aviso de ligação não autenticada (sslmode)** — o default (`prefer`) mantém-se compatível
com o `libpq` (a ligação **não** é recusada), mas deixou de ser um *downgrade silencioso*:
quando o resultado efetivo fica **não autenticado**, é emitido **um aviso (uma vez por
processo)** em `stderr`, em inglês, a nomear o risco e a correção
(`set sslmode=verify-full to authenticate the server`). Matriz:

| sslmode | resultado efetivo | avisa? |
|---|---|---|
| `disable` | texto-em-claro (explícito) | não |
| `prefer` | TLS, cert aceite sem verificar | **sim** (encriptado, não autenticado) |
| `prefer` | servidor sem TLS → texto-em-claro | **sim** (texto-em-claro) |
| `require` | TLS, cert aceite sem verificar | **sim** (encriptado, não autenticado) |
| `verify-ca` | TLS, cadeia verificada | não |
| `verify-full` | TLS, cadeia + *hostname* verificados | não |
**Nota** (concorrência): I/O bloqueante numa goroutine bloqueia o escalonador cooperativo
— use timeouts ou processos/threads (`parallel.go`) para servir em paralelo.

**`MyConn`** (MySQL/MariaDB) — `query(sql [, params]) -> Result<list[map]>`,
`rows(sql [, params]) -> Result<list[list]>`, `exec(sql [, params]) -> Result<int>` (linhas
afetadas), `insert(sql [, params]) -> Result<int>` (último AUTO_INCREMENT; `string` se não couber num `int`),
`query_cursor(sql, params, batch) -> Result<list[map]>` (mesma forma que `query`, mas usa um
**cursor server-side read-only**: `COM_STMT_EXECUTE` com `CURSOR_TYPE_READ_ONLY` + lotes de
`batch` linhas via `COM_STMT_FETCH`, parando no `SERVER_STATUS_LAST_ROW_SENT` — baixa o pico
de memória do **servidor** em result-sets grandes; `params` pode ser `[]`, `batch > 0`),
`load_data(table, rows [, opts]) -> Result<int>` (**bulk load** via `LOAD DATA LOCAL INFILE`,
o equivalente MySQL ao `COPY` do Postgres; ver abaixo),
`server_version() -> string`, `close()`. Com `params` (lista) usa *prepared statements* `?`
(protocolo binário) — **defesa contra injeção**. Autenticação `mysql_native_password` (SHA-1)
e `caching_sha2_password` (SHA-256 *fast-auth*, default do MySQL 8); cripto via módulo `hash`,
sem deps. Tipos: int/float/`nil`/texto; BLOB/VARBINARY → lista de bytes; decimal/datetime/json
como texto fiel. Os inteiros `UNSIGNED` leem-se sem sinal, com e sem `params`. Um `BIGINT
UNSIGNED` acima de `9223372036854775807` não cabe num `int` e vem como **string** com todos os
dígitos (`"18446744073709551615"`), igual em `query`, `rows` e `query_cursor`.
O id que `insert` devolve segue a mesma regra. O protocolo envia-o sempre sem sinal, por isso um
id **negativo** escrito à mão numa coluna `AUTO_INCREMENT` volta como esse número sem sinal.
Um `FLOAT` lê-se com os dígitos da coluna (`0.1`, e não `0.10000000149011612`). Sem `params`, é o
servidor que arredonda o `FLOAT` a 6 algarismos ao escrevê-lo em texto (`16777215` vem como
`16777200`): com `params` ou `query_cursor` vem inteiro, e uma coluna `DOUBLE` não tem este limite.
**`load_data(table, rows [, opts])`** — *bulk load* que faz *stream* das linhas para o
servidor via `LOAD DATA LOCAL INFILE`, **muito** mais rápido do que N `INSERT`s (validado:
50 000 linhas em ~157 ms vs ~2.4 s para 5 000 `INSERT`s linha-a-linha — ~160× por linha).
`rows` é uma lista de listas de escalares (`nil` → NULL; bool → `1`/`0`). As linhas são
codificadas no formato default do MySQL (`FIELDS TERMINATED BY '\t' ESCAPED BY '\\'`,
`LINES TERMINATED BY '\n'`, `\N` = NULL), com escape de TAB/newline/backslash. O 3.º
argumento `opts` (mapa, opcional) aceita `field_term`/`escape`/`line_term` (strings;
`escape` = 1 caráter) e `columns` (lista de nomes de coluna alvo). Devolve as linhas
carregadas. **Requer** `local_infile=ON` no servidor (`SET GLOBAL local_infile=1` ou
`--local-infile=1`); senão o servidor recusa com um erro explícito (sem falhar em silêncio).
O cliente anuncia a capacidade `CLIENT_LOCAL_FILES` no *handshake*; o nome de ficheiro no
*wire* é o *dummy* `ayize://memory` (o conteúdo vem do cliente, nunca do disco).
**TLS** via `sslmode` (nomes do `libmysqlclient`): `disabled`, `preferred` (default),
`required`, `verify_ca`, `verify_identity`. O *handshake* envia um **SSLRequest** (os
primeiros 32 bytes do HandshakeResponse41, com `CLIENT_SSL`) e cifra o socket com rustls
antes da resposta completa. `required` cifra sem verificar o certificado; `verify_ca` valida
a cadeia contra os *roots* do SO; `verify_identity` valida cadeia **+** *hostname* (o modo
seguro). Sobre TLS o **full-auth** do `caching_sha2_password` funciona com **cache fria**
(envia a password em claro pelo canal cifrado, sem RSA) — o default do MySQL 8 liga numa
cache vazia; também aceita `mysql_clear_password` sobre TLS. Sobre texto-em-claro o full-auth
e o `mysql_clear_password` são recusados com erro explícito (proteção contra MITM). Validado
contra **MariaDB 11** e **MySQL 8.4** reais (queries pesadas de 200k+ linhas; TLS com
`Ssl_cipher` não-vazio sobre um utilizador caching_sha2 de cache fria; `verify_identity`
recusa cert auto-assinado).

### `queue`
**Filas** nativas (job queue) — prioridade, `pop` bloqueante e **consumo paralelo**. Um
*handle* de fila atravessa goroutines (`spawn`) e workers `parallel.map` (como um canal),
para produtor/consumidor com paralelismo. Itens têm de ser *Send-safe*.

| Função | Descrição |
|---|---|
| `queue.new() -> Queue` | cria uma fila |

**`Queue`** — `push(item, priority?=0) -> Result` (maior prioridade sai 1.º; fechada → `Err`),
`pop() -> item` (**bloqueia**; `nil` se fechada+vazia), `try_pop() -> item?`,
`peek() -> item?`, `len() -> int`, `close()`, `is_closed() -> bool`.

Uma `Queue` também aceita os **operadores CSP de um canal** (mesma superfície, backend M:N):
`q <- v` (push, prioridade 0), `<- q` (pop bloqueante), `close(q)`, `for v in q` (stream até
fechar). É como a comunicação de um `spawn go` (paralelo real) espelha a de um `chan`
(cooperativo). Ver [LANGUAGE.md → Concorrência](LANGUAGE.md#concorrência).

### `retry`
Repetição com **backoff exponencial** para chamadas de rede/API.

| Função | Descrição |
|---|---|
| `retry.run(attempts: int, base_ms: int, f: fn) -> any` | corre `f()` (0 args); repete enquanto devolver `Err`, recuo `base_ms·2ⁱ` (tecto 60 s); devolve o `Ok` ou o último `Err` |

### `vec`
Operações de **vetores/embeddings** — a base do *retrieval* (RAG). Sobre `list[float]`.
Validado contra o numpy.

| Função | Descrição |
|---|---|
| `vec.dot(a, b) -> Result<float>` · `vec.norm(a) -> float` | produto interno · norma L2 |
| `vec.normalize(a) -> list[float]` | vetor unitário (nulo fica nulo) |
| `vec.cosine(a, b) -> Result<float>` | similaridade do cosseno em `[-1, 1]` |
| `vec.top_k(query, matrix: list[list[float]], k: int) -> Result<list[(int, float)]>` | os `k` vizinhos mais próximos por cosseno → `(índice, score)` |

### `sample`
Estratégias de **descodificação** de LLMs sobre *logits* (`list[float]`). Determinísticas
por `seed` (reprodutíveis).

| Função | Descrição |
|---|---|
| `sample.argmax(logits) -> int` | descodificação gulosa (greedy) |
| `sample.softmax(logits, temperature?=1.0) -> list[float]` | probabilidades (com temperatura) |
| `sample.top_k(logits, k: int, temperature: float, seed: int) -> int` | amostra dos `k` maiores |
| `sample.top_p(logits, p: float, temperature: float, seed: int) -> int` | nucleus sampling |
| `sample.multinomial(probs, seed: int) -> int` | amostra de uma distribuição |
| `sample.repetition_penalty(logits, prev_ids: list[int], penalty: float) -> list[float]` | penaliza tokens repetidos |

### `hash`
Resumos e MAC sobre `bytes` ou listas de inteiros (usa `s.to_bytes()` para converter uma string).

| Função | Descrição |
|---|---|
| `hash.sha256_hex(bytes) -> string` · `hash.sha256(bytes) -> list[int]` | SHA-256 (hex / 32 bytes) |
| `hash.sha512_hex(bytes) -> string` · `hash.sha512(bytes) -> list[int]` | SHA-512 (hex / 64 bytes) |
| `hash.sha3_256_hex(bytes) -> string` · `hash.sha3_256(bytes) -> list[int]` | SHA3-256 |
| `hash.sha3_512_hex(bytes) -> string` · `hash.sha3_512(bytes) -> list[int]` | SHA3-512 |
| `hash.blake3_hex(bytes) -> string` · `hash.blake3(bytes) -> list[int]` | BLAKE3 (32 bytes) |
| `hash.hmac_sha256_hex(key, msg) -> string` · `hash.hmac_sha256(key, msg) -> list[int]` | HMAC-SHA256 (RFC 2104) |

### `encoding`
Base64, hexadecimal e percent-encoding (URL) — a base de trabalho web/API/auth.

| Função | Descrição |
|---|---|
| `encoding.base64_encode(bytes) -> string` · `encoding.base64_decode(s) -> Result<list[int]>` | Base64 (RFC 4648) |
| `encoding.hex_encode(bytes) -> string` · `encoding.hex_decode(s) -> Result<list[int]>` | hexadecimal |
| `encoding.url_encode(s: string) -> string` · `encoding.url_decode(s) -> Result<string>` | percent-encoding |

> Conversões string↔bytes: `s.to_bytes()` (string → `bytes`) e `from_bytes(b)` (`bytes` ou lista → `Result<string>`). `bytes(s)` e `s.bytes()` dão uma lista de inteiros e o aviso `W0028`.

### `time`
Tempo UNIX de relógio + objectos `Duration`/`Stopwatch`/`Instant`/`Timestamp`.

| Função | Descrição |
|---|---|
| `time.unix_secs() -> int` · `time.unix_millis() -> int` | tempo UNIX (segundos / milissegundos) |
| `time.sleep(secs: number) -> nil` | suspende a execução |
| `time.after(secs: number \| Duration) -> chan` | canal que recebe uma vez, ao fim de `secs`, os segundos que passaram (o timeout de um `select`) |
| `time.civil(unix: int) -> map` | decompõe em `{year, month, day, hour, minute, second, weekday}` (UTC) |
| `time.timestamp(y, mo, d, [h, mi, s]) -> int` | compõe um timestamp UNIX (UTC) |
| `time.iso8601(unix: int) -> string` | formata como `YYYY-MM-DDTHH:MM:SSZ` |
| `time.parse(s: string, layout?: string = "rfc3339") -> Result<Timestamp, string>` | lê uma data: RFC 3339 (ou só a data, ou sem fuso), `"%s"`, ou um padrão `strftime`. Sem fuso é UTC; uma data que não existe é `Err` |
| `time.Duration.from_secs/from_millis/from_micros/from_nanos(n: int) -> Duration` | constrói uma duração |
| `time.Stopwatch.start() -> Stopwatch` | inicia um cronómetro |
| `time.Instant.now() -> Instant` | captura o instante actual |

**`Duration`** — `millis() -> int`, `micros() -> int`, `nanos() -> int`,
`secs_f64() -> float`, `add(other: Duration) -> Duration`.
**`Stopwatch`** — `elapsed() -> Duration` (tempo desde o início).
**`Instant`** — `elapsed() -> Duration`, `since(earlier: Instant) -> Duration`.
**`Timestamp`** — um instante UTC, de 1677 a 2262: `format(layout?) -> string`, `unix_nanos() -> int`,
`civil() -> map` (com `nanos`), `add(d: Duration) -> Timestamp`, `sub(earlier: Timestamp) -> Duration` (`E0534`
se o outro for posterior). Compara-se com `<`, `==`, … e ordena-se com `sort()`.

### `regex`
Motor de expressões regulares (estilo Thompson, imune a ReDoS). Suporta classes
`[...]`, atalhos `\d \w \s \D \W \S`, quantificadores `* + ?` e `{n}`/`{n,}`/`{n,m}`,
alternância `|`, âncoras `^`/`$`, grupos `(...)` e não-capturantes `(?:...)`.
`regex.new(pat)` → **`Result<Regex>`**.

**`Regex`**

| Método | Descrição |
|---|---|
| `re.is_match(s: string) -> bool` | casa em qualquer posição |
| `re.find(s: string) -> string?` | texto do primeiro match, ou `nil` |
| `re.find_all(s: string) -> list[string]` | todos os matches (não sobrepostos) |
| `re.captures(s: string) -> list?` | grupos do 1.º match (`[0]`=match inteiro; grupo opcional → `nil`); `nil` se não casar |
| `re.replace_all(s: string, rep: string) -> string` | substitui todos os matches |
| `re.split(s: string) -> list[string]` | divide o texto pelos matches |

Suporta literais, `.`, `*`/`+`/`?`, `{n}`/`{n,m}`, classes `[...]` (intervalos, negação
`[^...]`, e os atalhos `\d \w \s` **dentro** da classe), alternância `|`, grupos `(...)`
e não-capturantes `(?:...)`, âncoras `^`/`$` e os atalhos `\d \w \s \D \W \S`. O motor é
NFA (sem backtracking catastrófico): **backreferences** (`\1`) e **classes negadas dentro
de `[...]`** (`[\D]`) não são suportadas e **erram explicitamente** (nunca em silêncio).

### `complex`
Números complexos e DFT/IDFT (base de sinal e de computação quântica).

| Função | Descrição |
|---|---|
| `complex.new(re: float, im: float) -> Complex` | constrói `re + im·i` |
| `complex.i() -> Complex` | unidade imaginária |
| `complex.dft(xs: list[Complex]) -> list[Complex]` | transformada discreta de Fourier (O(n²)) |
| `complex.idft(xs: list[Complex]) -> list[Complex]` | DFT inversa (O(n²)) |
| `complex.fft(xs: list[Complex]) -> list[Complex]` | **FFT** O(n log n) — qualquer `n` (radix-2 / Bluestein) |
| `complex.ifft(xs: list[Complex]) -> list[Complex]` | FFT inversa (`ifft(fft(x)) == x`) |

**`Complex`** — `re()`, `im()`, `abs()`, `arg()`, `ln()`, `sqrt()`,
`scale(s)`, `conj()`, `exp()`, `add(o)`, `sub(o)`, `mul(o)`, `div(o)`, `pow(o)`.

---

## Computação científica (dupla precisão)

### `sci`
Álgebra linear densa em **`f64`** (dupla precisão) — o núcleo científico. É
um tipo distinto do `Tensor` de ML (este é o tensor diferenciável do autograd; o
`sci` é álgebra linear densa pura). Ambos são `f64`. Decomposições clássicas validadas contra
identidades analíticas com tolerâncias documentadas (ver
[`REPRODUCIBILITY.md`](REPRODUCIBILITY.md)). Erros (singular, não-SPD, forma) são
`Result` recuperáveis — usa `?` ou `match`.

**Construtores**

| Função | Descrição |
|---|---|
| `sci.matrix(rows: int, cols: int, data: list[number]) -> Result<Matrix>` | matriz a partir de dados *row-major* |
| `sci.from_rows(rows: list[list[number]]) -> Result<Matrix>` | matriz a partir de uma lista de linhas |
| `sci.identity(n: int) -> Matrix` | identidade `n × n` |
| `sci.zeros(rows: int, cols: int) -> Matrix` | matriz de zeros |

**`Matrix`** — forma & acesso: `rows() -> int`, `cols() -> int`,
`get(i: int, j: int) -> Result<float>`, `to_rows() -> list[list[float]]`,
`transpose() -> Matrix`, `norm() -> float` (Frobenius).

Operações (as falíveis devolvem `Result`):

| Método | Descrição |
|---|---|
| `m.matmul(b: Matrix) -> Result<Matrix>` | produto matricial |
| `m.matvec(x: list[number]) -> Result<list[float]>` | produto matriz·vetor |
| `m.det() -> Result<float>` | determinante (via LU); singular → `0` |
| `m.solve(b: list[number]) -> Result<list[float]>` | resolve `A·x = b` (LU + substituição) |
| `m.inv() -> Result<Matrix>` | inversa; erra se singular |
| `m.lu() -> Result<(Matrix, Matrix, Matrix)>` | `(L, U, P)` com `P·A = L·U` |
| `m.qr() -> Result<(Matrix, Matrix)>` | `(Q, R)` por Householder; `Q` ortogonal |
| `m.cholesky() -> Result<Matrix>` | `L` inferior com `A = L·Lᵀ` (A SPD); erra se não-SPD |
| `m.eig_symmetric() -> Result<(list[float], Matrix)>` | `(λ, V)` para A simétrica (Jacobi); `A·V = V·diag(λ)` |
| `m.svd() -> Result<(Matrix, list[float], Matrix)>` | `(U, σ, V)` com `A = U·Σ·Vᵀ` (Jacobi unilateral) |
| `m.lstsq(b) -> Result<list[float]>` | mínimos quadrados: minimiza `‖A·x − b‖₂` |
| `m.pinv() -> Result<Matrix>` | pseudo-inversa de Moore–Penrose (via SVD) |
| `m.rank() -> Result<int>` · `m.cond() -> Result<float>` | característica numérica · número de condição |
| `m.norm1()` · `m.norm_inf()` · `m.norm2() -> Result<float>` · `m.trace()` · `m.diagonal() -> list[float]` | normas, traço e diagonal |

Exemplo: [`examples/stdlib/sci.az`](../ayize-lang/examples/stdlib/sci.az).

---

## Ficheiros, sistema & configuração

### `io`
Leitura/escrita de texto em ficheiros. Todas devolvem **`Result`**.

| Função | Descrição |
|---|---|
| `io.read_to_string(path: string) -> Result<string>` | lê o ficheiro inteiro como texto |
| `io.write(path: string, content: string) -> Result<nil>` | escreve texto |
| `io.read_lines(path: string) -> Result<list[string]>` | lê como lista de linhas |
| `io.read_bytes(path) -> Result<list[int]>` (aviso `W0028`: usa `bytes.read`) · `io.write_bytes(path, bytes) -> Result<nil>` | I/O binário |
| `io.append(path, content: string) -> Result<nil>` | acrescenta ao fim do ficheiro |
| `io.read_line() -> Result<string?>` | lê uma linha do stdin (nil em EOF) |

### `fs`
Consultas ao sistema de ficheiros e operações sobre directorias.

| Função | Descrição |
|---|---|
| `fs.exists(path) -> bool` · `fs.is_dir(path) -> bool` · `fs.is_file(path) -> bool` | testes de existência/tipo |
| `fs.size(path) -> Result<int>` | tamanho em bytes |
| `fs.read_dir(path) -> Result<list[string]>` | entradas da directoria |
| `fs.create_dir_all(path) -> Result<nil>` | cria a árvore de directorias |
| `fs.remove_file(path) -> Result<nil>` · `fs.remove_dir_all(path) -> Result<nil>` | apaga ficheiro / árvore |
| `fs.walk(path) -> Result<list[string]>` | listagem recursiva de ficheiros |

### `path`
Manipulação pura de strings de caminho (não toca no disco).

| Função | Descrição |
|---|---|
| `path.join(a: string, b: string) -> string` | junta dois segmentos com o separador do sistema (`\` em Windows) |
| `path.parent(p) -> string?` · `path.basename(p) -> string?` | directoria-pai / componente final |
| `path.ext(p) -> string?` · `path.stem(p) -> string?` | extensão / nome sem extensão |
| `path.is_absolute(p) -> bool` | se o caminho é absoluto |

### `os`
Variáveis de ambiente, argumentos, directoria actual e subprocessos.

| Função | Descrição |
|---|---|
| `os.env(key: string) -> string?` | valor de uma variável, ou `nil` |
| `os.set_env(key, value) -> nil` | define uma variável |
| `os.vars() -> map` | todas as variáveis como `{chave: valor}` |
| `os.args() -> list[string]` | argumentos do processo |
| `os.cwd() -> Result<string>` | directoria de trabalho actual |
| `os.exec(cmd: string, args?: list[string], timeout?: float) -> Result<map>` | corre um subprocesso → `{code, stdout, stderr, ok}`; com `timeout` (segundos) mata o processo e devolve erro se exceder |
| `os.exit(code?: int) -> nunca` | termina o processo (0 = sucesso) |
| `os.signal(names...: string) -> chan` | canal que recebe o nome de cada sinal pedido (`"INT"`, `"TERM"`, `"HUP"`; em Windows, `INT` é o Ctrl-C, `TERM` é o fecho da janela da consola, e `HUP` não existe); enquanto alguém guardar o canal, esses sinais não terminam o processo |

### `flags`
Faz *parse* do `argv` (`--chave=valor`, `--flag`) num objecto `Args`.
`flags.parse(argv: list[string]) -> Args`.

**`Args`** — `get(key) -> string?`, `has(key) -> bool` (alias `contains`),
`positionals() -> list[string]`.

### `csv`
*Parse* e escrita de CSV.

| Função | Descrição |
|---|---|
| `csv.parse(text) -> Result<list[list[string]]>` | linhas de células-string |
| `csv.parse_with_header(text) -> Result<list[map]>` | lista de mapas `{coluna: valor}` |
| `csv.write(rows: list[list[string]]) -> string` | serializa linhas para CSV |

### `json`
*Parse*/serialização de JSON (inteiros exactos preservados).

| Função | Descrição |
|---|---|
| `json.parse(text) -> Result<any>` | JSON → nil/bool/int/float/string/list/map |
| `json.parse(text, T, strict?: bool = false) -> Result<T>` | lê um `struct`/`enum` declarado campo a campo: `int` só aceita inteiros, `float` qualquer número, nada se converte; um campo obrigatório em falta é `Err`, um desconhecido é ignorado (com `strict: true`, `Err`); o `Err` diz o caminho (`$.items[2].preco: expected float, got string "12"`) |
| `json.parse_list(text, T, strict?: bool = false) -> Result<list[T]>` | um array JSON de `T` |
| `json.to_string(v) -> string` | serializa compacto; um `struct` sai com os campos pela ordem da declaração, uma variante de `enum` como `"Nome"`, `{"Nome": v}` ou `{"Nome": [a, b]}`; um valor não serializável (uma função, um infinito ou `NaN`) é `E0535` |
| `json.jq(v, indent?: int = 2) -> string` | *pretty-print* com indentação |
| `json.repair(s: string) -> Result<string>` | repara JSON quase-válido de um LLM (*code fences*, prosa, vírgulas finais) → JSON canónico |

### `toml`
Config TOML (sobre a mesma árvore do JSON).

| Função | Descrição |
|---|---|
| `toml.parse(text) -> Result<map>` | *parse* de uma string TOML |
| `toml.to_string(table: map) -> string` | serializa para TOML; `nil`, que o TOML não tem, ou uma raiz que não é um mapa é `E0563` |
| `toml.read(path) -> Result<map>` · `toml.write(path, table) -> nil` | lê / escreve um ficheiro; se o ficheiro não se pode ler ou escrever, é `E0536` |

### `yaml`
Config YAML (sobre a mesma árvore do JSON).

| Função | Descrição |
|---|---|
| `yaml.parse(text) -> Result<any>` · `yaml.to_string(v) -> string` | *parse* / serializa |
| `yaml.read(path) -> Result<any>` · `yaml.write(path, v) -> nil` | lê / escreve um ficheiro; se o ficheiro não se pode ler ou escrever, é `E0536` |

### `log`
*Logging* estruturado (info/warn/error) para `stderr`, com campos opcionais.

| Função | Descrição |
|---|---|
| `log.info(msg: string, fields?: list[(string, string)]) -> nil` | nível info, com `[(k, v)]` opcional |
| `log.warn(msg, fields?) -> nil` · `log.error(msg, fields?) -> nil` | níveis warn / error |

---

## Erros & controlo

### `error`
Erros encadeáveis (estilo Go `errors.Unwrap` / Rust `Error::source`): acrescenta
contexto sem perder a causa raiz.

| Função | Descrição |
|---|---|
| `error.new(msg: string) -> Error` | erro-folha |
| `error.wrap(msg: string, cause: Error) -> Error` | embrulha `cause` com mais contexto |

**`Error`** — `message() -> string`, `chain() -> list[string]` (exterior→raiz),
`root() -> Error`, `is(needle: string) -> bool` (substring na cadeia),
`cause() -> Error?`, `to_string() -> string` (`"a: b: c"`).

### `context`
Contextos com cancelamento e prazo; cópias partilham o estado (cancelar um cancela todos).

| Função | Descrição |
|---|---|
| `context.background() -> Context` | contexto raiz (nunca cancelado) |
| `context.with_timeout(secs: number) -> Context` | fica "done" após `secs` segundos |

**`Context`** — `cancel() -> nil`, `is_done() -> bool`,
`err() -> string?` (`"context cancelled"`/`"context deadline exceeded"`, ou `nil`),
`done() -> chan` (fecha quando o contexto termina; é sempre o mesmo canal, para um `select`).
Um contexto atravessa `spawn` e canais a partilhar o estado. O I/O de rede aceita-o:
`net.dial(addr, ctx)`, `TcpListener.accept(ctx)`, `TcpStream.recv(max, ctx)`,
`TcpStream.send(bytes, ctx)`, `UdpSocket.recv(max, ctx)`, `http.*` com `opts.ctx` e o
`http.serve` com `opts.ctx` (paragem limpa). Um contexto que termina pára a espera com `Err` (o
cancelamento chega em até 50 ms); a ligação continua utilizável.
`context.with_signal(names...)` dá um contexto que se cancela no primeiro desses sinais (em Windows, sem `HUP`);
depois disso, um segundo sinal termina o processo.

Exemplo: [`examples/stdlib/errors_context.az`](../ayize-lang/examples/stdlib/errors_context.az).

## Rede

### `net`
Sockets TCP/UDP — a camada primitiva sob o `http`. **Segurança:** sockets crus
**não** passam pela guarda anti-SSRF do `http` (capacidade de sistemas deliberada).

| Função | Descrição |
|---|---|
| `net.dial(addr: string, ctx?: Context) -> Result<TcpStream>` | liga-se a um endereço TCP (cliente) |
| `net.listen(addr: string) -> Result<TcpListener>` | escuta TCP (`addr:0` = porta efémera) |
| `net.udp_bind(addr: string) -> Result<UdpSocket>` | cria um socket UDP |

Os sockets são **handles** (id num registo global) — atravessam goroutines (`spawn`),
filas (`queue`) e workers `parallel.map` por valor, para construir servidores e sistemas
de rede.

**`TcpStream`** — `send(bytes) -> Result<nil>`, `recv(max, ctx?) -> Result<list[int]>` (vazio =
fechado), `recv_bytes(max, ctx?) -> Result<bytes>` (o mesmo, sem a lista), `local_addr()`/`peer_addr() -> Result<string>`, `set_nodelay(on?: bool)`
(TCP_NODELAY, latência), `set_timeout(ms: int)` (0 = sem timeout), `close()`.
**`TcpListener`** — `accept() -> Result<(TcpStream, string)>` (stream + endereço do par;
bloqueante), `local_addr() -> Result<string>` (resolve a porta efémera de `:0`), `close()`.
**`UdpSocket`** — `send_to(bytes, addr) -> Result<int>`, `recv(max, ctx?) -> Result<(list[int],
string)>` (dados, origem), `recv_bytes(max, ctx?) -> Result<(bytes, string)>`, `local_addr()`, `set_timeout(ms)`, `close()`.

> **Nota (concorrência cooperativa):** uma chamada **bloqueante** (`accept`/`recv`/`dial`)
> liberta o escalonador enquanto espera: as outras tarefas continuam a correr, por isso um
> servidor e o seu cliente podem viver no mesmo processo. Para limitar a espera, usa
> `set_timeout` ou um `Context` (`recv(max, ctx)`).

### `http`
Cliente HTTP e servidor mínimo, seguros por defeito.

| Função | Descrição |
|---|---|
| `http.get(url, opts?) -> Result<map>` | GET → `{status, headers, body, bytes, ok}` |
| `http.post(url, body: string \| bytes, opts?) -> Result<map>` | POST (string → `application/json`, bytes → `application/octet-stream`) |
| `http.request(method, url, opts?: map) -> Result<map>` | método arbitrário; `opts = {headers: map, body: string, bytes: [int], timeout_ms: int, allow_hosts: [string], ctx: Context, raw: bool}` (estrito: chave desconhecida = erro) |
| `http.put(url, body, opts?) -> Result<map>` · `http.delete(url, opts?) -> Result<map>` | conveniências de `request` |

> **Ligações reutilizadas:** o cliente guarda as ligações paradas (até 4 por esquema+host+porta,
> 30 s) e usa-as nos pedidos seguintes ao mesmo destino — num pedido HTTPS a um site público
> (RTT ≈ 90 ms), ≈ 100 ms em vez de ≈ 500 ms. A configuração TLS (o trust store do SO) carrega
> uma vez por processo. Uma ligação reutilizada volta a passar pela defesa SSRF; um pedido
> idempotente repete-se uma vez se o servidor a tinha fechado, um `POST` não.
| `http.stream(url, opts, callback: fn) -> Result<int>` | **streaming SSE** — chama `callback(evento)` por cada evento; devolve `false` no callback para parar |
| `http.dispatch(handler: fn \| Router, request: map) -> any` | corre um *handler* (ou um `Router`) sobre um mapa de pedido, sem sockets |
| `http.router() -> Router` | encaminha pelo método e pelo caminho: `r.get/post/put/patch/delete/options(padrao, h)`, `r.handle(metodo, padrao, h)`, `r.use(mw)` (`mw(req, next)`), `r.mount(prefixo, sub)`, `r.not_found(h)`, `r.routes()`. Padrões com literais, `:nome` e `*nome` (só no fim); precedência por especificidade (literal > `:param` > `*resto`), não pela ordem de registo; dois padrões que casam com os mesmos caminhos no mesmo método são E0562 no registo. O handler recebe `req["path_params"]` (descodificados) e `req["route"]`. Sem rota: 404 (ou o `not_found`); outro método: 405 com `Allow`; `HEAD` usa o `GET`. No `http.serve`, handlers e middleware têm de ser funções de topo; com `opts.workers` ou `opts.args` é E0534 |
| `http.serve(addr \| listener, handler: fn, opts?: map) -> Result<nil>` | servidor HTTP/1.1 **concorrente** (uma tarefa por ligação, keep-alive); `req = {method, path, query, params, headers, body, bytes, version, remote, tls}`; o handler devolve uma string ou `{status, headers, body \| bytes}` (`body` mapa/lista → JSON); `opts = {max_conns, idle_ms, request_ms, max_body, args, tls, ctx, drain_ms, raw}`, com `tls = {cert, key}` (PEM) para HTTPS; com `ctx`, quando o contexto termina deixa de aceitar, fecha as ligações paradas, deixa acabar os pedidos a meio (até `drain_ms`, 10 s) e devolve `Ok(nil)` |

Cliente seguro por omissão: defesa SSRF (recusa alvos internos), timeouts, TLS validado
e tecto de corpo. A excepção à SSRF é explícita e por host: `opts.allow_hosts` (`"svc.internal"`,
`"svc.internal:8080"`, `"[::1]"`; sem URLs nem wildcards). A resposta vem em `body` se for UTF-8
e em `bytes` (lista 0–255) se for binária — nunca convertida com perdas. Com `opts.raw = true`, no
cliente ou no `http.serve`, o corpo vem só em `raw`, do tipo `bytes` (texto ou binário).

### `parallel`
Paralelismo de dados real — corre uma função sobre os elementos de uma lista em
**vários núcleos ao mesmo tempo** (AEP-7). A função tem de ser **pura** e operar sobre
o subconjunto `Send` (números, strings, bools, nil, listas/conjuntos/tuplos/mapas
destes, módulos e funções nativas, e closures puras). Resultado **na ordem de entrada**,
idêntico ao `map` serial.

| Função | Descrição |
|---|---|
| `parallel.map(xs: list, f: fn) -> list` | aplica `f` a cada elemento, repartido pelos cores |
| `parallel.go(f: fn) -> Task` | corre `f()` (0 args) numa **thread real** (M:N, estilo Go), isolada |

**`Task`** — `wait() -> any` (espera e devolve o resultado; só uma vez), `done() -> bool`
(terminou?, não bloqueia). Comunicação entre `go`-tarefas: por `queue`/sockets (handles
que atravessam threads).

> **`spawn` vs `parallel.go`:** `spawn`/`chan`/`select` são **cooperativos deterministas**
> (uma tarefa de cada vez, reprodutível); `parallel.go` é **paralelo real M:N** (várias ao
> mesmo tempo, não-determinista) — os dois modelos lado a lado.

Erros explícitos (nunca silêncio): se `f` capturar algo não-`Send` (struct/canal),
**mutar** uma variável capturada, ou capturar uma função recursiva/cíclica.

```rust
import parallel

fn square(n: int) -> int { return n * n }

fn main() {
    print(parallel.map([1, 2, 3, 4, 5], square))   // [1, 4, 9, 16, 25] — ordem preservada
}
```

---

## Tensores & dados

### `linalg`
Tensores n-dimensionais de primeira classe (o núcleo da via de IA). Os
construtores devolvem `Tensor`; `matrix` devolve **`Result`**. Suporta os
operadores `a @ b` (matmul) e `a + b` (soma elemento-a-elemento).

**Construtores**

| Função | Descrição |
|---|---|
| `linalg.matrix(rows: int, cols: int, data: list[number]) -> Result<Tensor>` | tensor 2-D a partir de dados achatados |
| `linalg.vector(data: list[number]) -> Tensor` | tensor 1-D |
| `linalg.zeros(shape: list[int]) -> Tensor` · `linalg.ones(shape) -> Tensor` | preenchido com 0 / 1 |
| `linalg.full(shape: list[int], value: number) -> Tensor` | preenchido com uma constante |
| `linalg.arange(n: int, start?: number = 0, step?: number = 1) -> Tensor` | rampa de `n` valores |
| `linalg.randn(rows: int, cols: int, seed: int) -> Tensor` | `rows×cols` ~ N(0, 1/√cols), determinístico |
| `linalg.num_threads() -> int` | nº de *workers* do paralelismo |

**`Tensor`** — forma & dados: `shape() -> list[int]`, `ndim() -> int`,
`to_list() -> list[float]`, `reshape(shape) -> Result`, `permute(axes) -> Result`,
`slice(axis, start, end) -> Result`, `transpose() -> Result`.

Álgebra (devolvem `Result` quando indicado): `matmul(o) -> Result` (aceita **rank>2**, difunde os
lotes por NumPy via `bmm`), `matmul_f16(o) -> Result` / `matmul_bf16(o) -> Result` (GEMM de
**precisão mista**, aceita **rank>2** (difunde o lote por NumPy via `bmm`): arredonda a f16/bf16 e
acumula em alta precisão. **2-D** usa os kernels CUDA half-precision dedicados (se houver GPU), senão
CPU; **rank>2** arredonda as entradas mas corre em `bmm` (acumulação f64 CPU / GEMM f32 GPU) — fiel,
mas **sem** os kernels half-precision dedicados (que são só 2-D). Reprodutível por **(classe de
device, dtype)**, ver [REPRODUCIBILITY.md](REPRODUCIBILITY.md)),
`matmul_parallel(o, threads?) -> Result`, `bmm(o) -> Result` (lotes n-d com broadcasting),
`dot(o) -> Result`,
`add(o)/sub(o)/mul(o)/div(o) -> Result` (elemento-a-elemento com **broadcasting NumPy**),
`scale(s)`. As mesmas regras de broadcasting alimentam o backward das ops `nn.*`
elemento-a-elemento (a redução do gradiente sobre os eixos difundidos).

Ponte tensor↔dados / device: `to_frame(names: list) -> Result<Frame>` (Tensor 2-D → Frame),
`shape() -> list`, `to_list() -> list`. (No `Frame`: `to_tensor(cols?) -> Result<Tensor>` e
`shard(rank, world) -> Result<Frame>` — partição data-parallel, alinhada com `dataset.shard`.)

Elemento-a-elemento: `exp()`, `log()`, `sqrt()`, `abs()`, `sin()`, `cos()`,
`neg()`, `pow(p)`, `relu()`, `softmax()`.

Redução: `sum(axis?)`, `mean(axis?)`, `max(axis?)`, `min(axis?)` (com `axis`
devolvem `Result<Tensor>`; sem `axis`, um `float`), `var() -> float`,
`std() -> float`, `argmax() -> int`, `is_finite() -> bool`.

### `data`
Mini-*DataFrame* colunar (`Frame`) + análise. As funções e os métodos devolvem o valor, e **não** um
`Result`: um ficheiro que não existe, uma linha CSV mal formada ou uma coluna errada são erros de
execução, com código. `?` sobre um `Frame` é `E0523`. `read_parquet`/`write_parquet` exigem a *feature*
`parquet`.

| Função | Descrição |
|---|---|
| `data.read_csv(path, mode:, infer:, dtype:, na:) -> Frame` · `data.from_csv(text, …) -> Frame` | lê CSV de ficheiro / de texto. `mode: "lenient"` aceita linhas com campos a mais ou a menos; `infer: false` deixa tudo em string; `dtype: {"col": "int"}` fixa tipos (`"datetime"` lê datas em RFC 3339 ou `2026-01-05`); `na: ["NA"]` são textos que contam como nulo |
| `data.from_rows(rows: list[map]) -> Frame` | ponte SQL→Frame: cada mapa é uma linha (nome→valor já tipado). Colunas = união das chaves (ordem de 1ª aparição); chave em falta → `null`; um valor que não é escalar é `E0531`; tipos preservados (int+float → float; mistura → string). Lista vazia → Frame vazio |
| `data.from_cols(cols: map[string -> list]) -> Frame` | nome de coluna → valores escalares; todas as listas têm de ter o mesmo comprimento |
| `data.concat(tables: list[Frame]) -> Frame` | as linhas de todas, por ordem; as colunas casam pelo nome e têm de ser as mesmas |
| `data.frame() -> Frame` | Frame vazio (zero colunas, zero linhas) |
| `data.column(values: list) -> Column` | série tipada a partir de uma lista (mesmo tipo de `df["coluna"]`) |
| `data.read_parquet(path) -> Frame` | lê Parquet (*feature* `parquet`) |
| `data.scan_csv(path, columns:, batch_rows:, mode:, infer:, dtype:, na:) -> Iter` | lê CSV em lotes: um `Iter` preguiçoso de `Frame`s com no máximo `batch_rows` linhas (por omissão 65 536). `path` aceita um *glob* no nome do ficheiro. Os tipos inferem-se por lote (`dtype:` fixa-os) |
| `data.scan_parquet(path, columns:, where:, batch_rows:) -> Iter` · `data.scan_ipc(path, columns:, batch_rows:)` | o mesmo para Parquet e Arrow IPC (*feature* `parquet`); só lê as colunas pedidas. `where: {"col": [op, v]}` (ou `{"col": [[op, v], …]}`, `op` em `> >= < <= == !=`) salta, só no Parquet, os *row groups* cujo min/max mostra que nenhuma linha casa; não filtra linhas (isso é `df.filter`) |
| `data.sink_csv(it, path) -> int` · `data.sink_parquet(it, path, row_group_rows:) -> int` | escreve um iterador (ou lista) de `Frame`s com as mesmas colunas à medida que chegam; devolve as linhas escritas. Um lote que diverge é `E0562` e o destino fica como estava |

`print(df)` e `print(coluna)` mostram uma tabela, com tipos, dimensões e nulos (até 20 linhas; acima, as 5
primeiras e as 5 últimas). Dentro de uma lista ou mapa um `Frame` é uma linha: `Frame[1000 × 4]`.

**`Frame`** — `shape() -> [nrows, ncols]`, `nrows()`, `ncols()`,
`columns() -> list[string]`, `schema() -> map`, `head(n?: int = 5)`,
`describe()` (uma linha por coluna), `corr()` (Pearson, só as numéricas), `sample(n, seed)` (sem reposição),
`df["nome"] -> Column`, `select(cols)`, `filter(mask)`,
`group_by(keys, aggs)` com `aggs` = `{"qtd": "sum"}` ou `{"qtd": ["sum", "mean"]}`, `join(other, on, how?: string = "inner")`,
`sort(by, desc?: bool = false)`, `fill_null(value)`, `drop_null()`,
`with_column(name, col)`, `rename(from, to)`,
`pivot(index, columns, values, agg?: string = "sum")`, `melt(keep, names, values)` (o inverso),
`drop(cols)`, `drop_duplicates(cols?)` (fica a primeira),
`sum/mean/min/max/count/median/std/var(col)`, `to_tensor(cols?) -> Tensor`,
`to_rows() -> list[map]`, `to_csv() -> string`, `to_json() -> string` (array de objectos-linha),
`write_parquet(path)`, `lazy() -> Lazy`. Sem outro tipo indicado, devolvem um `Frame` novo; nenhum
altera o original. O par `data.from_rows(...)` / `frame.to_rows()` fecha o *round-trip* DB→Frame→DB, e
`to_csv`/`to_json` exportam sem precisar de Parquet. Uma coluna que não existe é `E0553`, com o nome
mais parecido.

**`Column`** — `to_list()`, `len() -> int`; operadores linha a linha, com outra coluna ou um valor
(AEP-0072): `+ - *` (dois `int` dão `int`), `/` (sempre `float`), `> < >= <= == !=` (coluna de bool), `& | !`
entre colunas de bool, e `-c`; `unique()`, `value_counts() -> Frame` (`value, count`; o nulo conta); `is_null()`, `fill_null(v)`; `cast(dtype, strict?: bool = true, format?: string)` (`"int"`, `"float"`, `"string"`, `"bool"`, `"datetime"`; `format` só neste); `map(f)`;
texto com os nomes de `string`: `contains(s)`, `lower()`, `upper()`, `trim()`, `replace(from, to)`,
`split_get(sep, i)`, `capitalize()`, `trim_start()`, `trim_end()`, `starts_with(s)`, `ends_with(s)`, `slice(start, end)`,
`pad_start(width, fill?)`, `pad_end(width, fill?)`;
janelas móveis: `rolling(window, min?: int = window) -> Rolling`, com `sum/mean/min/max/count/median/std/var()`, que dão uma
`Column`; com menos de `min` valores na janela, nulo;
datas (coluna `datetime`): `year()`, `month()`, `day()`, `hour()`, `minute()`, `second()`, `weekday()` (0 é domingo),
`trunc(unit)`, `format(layout?)`, `unix_nanos()`, e só `min/max/count` nas agregações;
agregações `sum/mean/min/max/count/median()`, `std/var(sample?: bool = true)` e `quantile(q)`.
Uma operação sobre o tipo errado (somar texto, filtrar por uma coluna de inteiros) é `E0531`.

**Valores em falta** — contas e comparações com `null` dão `null`; `filter` só guarda as linhas `true`;
as agregações saltam os `null`; no `group_by` o `null` é um grupo, e no `join` nunca casa. Comparar com
`nil` é um erro: usa `is_null()`.

**`Lazy`** (plano diferido; cada transformação devolve um novo `Lazy`): `lz["nome"] -> LazyColumn`,
`select(cols)`, `filter(expr)`, `with_column(name, expr)`, `group_by(keys, aggs)`, `sort(by, desc?)`, `head(n?)`,
`drop_null()`, `fill_null(value)`, `rename(from, to)` e `collect() -> Frame` (executa).

**`LazyColumn`** — uma expressão, como `lz["qtd"] * 2 > 5`: os operadores da `Column` e `is_null`, `fill_null`,
`cast`, `contains`, `lower`, `upper`, `trim`, `replace`, `split_get`, os outros de texto, os de datas e `rolling`. É avaliada no `collect()`, contra a tabela
desse passo.

### `objstore`
Objectos em armazenamento compatível com S3. Os `data.scan_*`/`data.sink_*` aceitam os mesmos URLs
`s3://bucket/chave` no lugar do caminho. Configura-se pelo ambiente: `AWS_ACCESS_KEY_ID`,
`AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION` (omissão `us-east-1`) e
`AWS_ENDPOINT_URL` (MinIO, R2…). Sem IAM/STS nem multipart.

| Função | Descrição |
|---|---|
| `objstore.list("s3://bucket/prefixo") -> Result<list[map]>` | `{url, key, size}` de cada objecto, por ordem de chave |
| `objstore.get("s3://bucket/chave") -> Result<bytes>` | o objecto inteiro em memória |
| `objstore.put("s3://bucket/chave", dados: bytes \| string \| list[int]) -> Result<int>` | escreve num só `PUT`; devolve os bytes |
| `objstore.download("s3://bucket/chave", caminho) -> Result<int>` | copia para um ficheiro, 8 MiB de cada vez; devolve os bytes |
| `objstore.upload(caminho, "s3://bucket/chave") -> Result<int>` | envia num só `PUT` (até 5 GB, lido para memória); devolve os bytes |

### `dataset`
Carrega e divide dados de treino. As que lêem um ficheiro devolvem **`Result`**.

| Função | Descrição |
|---|---|
| `dataset.text(path) -> Result<string>` | conteúdo do ficheiro |
| `dataset.lines(path) -> Result<list[string]>` | linhas (sem `\n`) |
| `dataset.jsonl(path) -> Result<list[any]>` | um valor JSON por linha (ignora linhas vazias) |
| `dataset.split(items: list, frac: float, seed?: int) -> (list, list)` | `(treino, validação)`: as primeiras `frac` (0..1) para treino. **Sem `seed` não baralha** (corte contíguo — cuidado com dados ordenados!); com `seed`, baralha de forma reprodutível antes de cortar |

```rust
import dataset

fn main() {
    let rows = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
    let (train, val) = dataset.split(rows, 0.8, 42)   // baralha com seed=42, depois 80/20
    print("train=${train.len()} val=${val.len()}")    // train=8 val=2
}
```

Fonte: as funções `ds_*` em
[`crates/ayize-interp/src/modules.rs`](../ayize-lang/crates/ayize-interp/src/modules.rs).

### `plot`
Gráficos de um `Frame` (AEP-0076). Só a tabela vai por posição; `title`, `x_label`, `y_label`, `x_unit` e
`y_unit` valem em todas.

| Função | Descrição |
|---|---|
| `plot.line(df, x:, y:, by?) -> Plot` | uma linha por valor de `by`; interrompe-se num nulo |
| `plot.bar(df, x:, y:, by?) -> Plot` | uma barra por linha da tabela, a partir do zero |
| `plot.scatter(df, x:, y:, by?) -> Plot` | um ponto por linha da tabela |
| `plot.hist(df, x:, bins?) -> Plot` | contagens por intervalo, como o `numpy.histogram` |
| `plot.box(df, y:, x?) -> Plot` | mediana, quartis, bigodes e valores de fora |
| `plot.heatmap(df) -> Plot` | a primeira coluna dá os nomes das linhas, como em `corr()` e `pivot()` |

**`Plot`** — `save(path)` em `.svg` ou `.html`, `to_svg() -> string`, `to_html() -> string`.

Um `x` repetido em `line` e `bar`, mais de 8 séries ou nenhum valor para desenhar são `E0534`. O que não se desenha
(nulos, `NaN`, infinitos) é dito numa nota do gráfico.

Fonte: [`crates/ayize-stdlib/src/plot/`](../ayize-lang/crates/ayize-stdlib/src/plot/mod.rs).

### `image`
Tela RGB com I/O de PPM/PNG. `image.new(w, h) -> Image`;
`image.from_ppm(bytes) -> Result<Image>`.

**`Image`** — `set(x, y, rgb: list[int])`, `get(x, y) -> list[int]`,
`to_grayscale() -> Image`, `resize_nearest(w, h) -> Image`,
`crop(x, y, w, h) -> Image`, `to_tensor() -> list[float]`,
`to_ppm() -> list[int]`, `to_png() -> list[int]`.

---

## LLMs & treino

### `nn`
Primitivas de *autograd* (modo reverso, *gradient-checked*) e optimizadores.

| Função | Descrição |
|---|---|
| `nn.param(t: Tensor) -> Var` | embrulha um tensor como folha treinável |
| `nn.matmul(a: Var, b: Var) -> Var` · `nn.add(a, b)` · `nn.add_bias(a, bias)` | operações diferenciáveis |
| `nn.add(a, b)` · `nn.sub(a, b)` · `nn.mul(a, b)` · `nn.div(a, b)` | elemento-a-elemento com **broadcasting NumPy** (ex.: `[N,D] (op) [D]`); o backward soma-reduz o gradiente à forma original de cada operando |
| `nn.reshape(x: Var, shape: list[int]) -> Var` · `nn.permute(x: Var, axes: list[int]) -> Var` · `nn.transpose(x: Var) -> Var` | ops de *view* com gradiente (backward = op inversa: reshape/permutação inversa/transposta) |
| `nn.relu(x) -> Var` · `nn.gelu(x)` · `nn.softmax_rows(x)` | activações |
| `nn.rms_norm(x: Var, gamma: Var, eps?: float = 1e-5) -> Var` | RMSNorm (Llama/Mistral) |
| `nn.rope(x: Var, base?: float = 10000) -> Var` | RoPE — posição rotativa (preserva a norma) |
| `nn.silu(x: Var) -> Var` · `nn.mul(a: Var, b: Var) -> Var` | SiLU/swish e produto elemento-a-elemento (SwiGLU; broadcasting) |
| `nn.mse(pred: Var, target: Tensor) -> Var` | perda de erro quadrático médio; as duas formas têm de ser iguais |
| `nn.cross_entropy(logits: Var, targets: list[int]) -> Var` | entropia cruzada; um alvo fora do vocabulário é erro E0534 |
| `nn.seq_logprob(logits, targets) -> Var` | log-probabilidade da sequência |
| `nn.dpo_loss(pol_chosen, pol_rejected, ref_chosen: float, ref_rejected: float, beta: float) -> Var` | perda DPO |
| `nn.backward(loss: Var) -> nil` | retropropaga; uma perda que não é escalar (E0562) ou não é finita (E0549) é erro |
| `nn.sgd(params: list[Var], lr: float, momentum: 0.0, weight_decay: 0.0) -> Sgd` | descida do gradiente; `weight_decay` acoplado (`g + λ·w`) |
| `nn.adam(params, lr, betas: (0.9, 0.999), eps: 1e-8) -> Adam` · `nn.adamw(…, weight_decay: 0.01) -> AdamW` | Adam e AdamW (decay desacoplado); os três têm `step`, `zero_grad`, `lr`, `set_lr`, `steps`, `state` e `load_state` |
| `nn.clip_grad_norm(params: list[Var], max_norm: float) -> Result[float, string]` | corta a norma L2 dos gradientes; `Err`, sem os tocar, se não for finita |
| `schedule.constant/linear/cosine(step, base:, warmup: 0, total:, min: 0.0) -> float` | (módulo `schedule`) a taxa do passo, sem estado; aquecimento `base·(step+1)/warmup` |
| `checkpoint.save_tensors(path, tensors, meta: {}, dtype: "f64")` · `checkpoint.load_tensors(path)` | (módulo `checkpoint`) safetensors com nomes e metadados, para `nn.state(m)` e `opt.state()`; `"f64"` é exacto |

Estas funções devolvem o valor, não um `Result`: `nn.adam([w], 0.1)?` dá E0523. Um argumento
errado é um erro de execução com o código indicado, que pára o programa (ou a tarefa, dentro de um
`task.guard`).

| `nn.embedding(table: Var, ids: list[int]) -> Var` | `[len(ids), d]`; a linha `i` é `table[ids[i]]`, ids repetidos somam o gradiente; um id fora da tabela é E0562 |
| `nn.layernorm(x: Var, gamma: Var, beta: Var, eps?: float = 1e-5) -> Var` | normaliza cada linha; `gamma`/`beta` com forma `[d]` ou `[1, d]` |
| `nn.attention(q, k, v: Var, causal?: bool = true, scale?: float = 1/√d) -> Var` | `softmax(q kᵀ · scale) v`; com `causal`, a posição `i` só vê `j ≤ i` |
| `nn.attention_masked(q, k, v, key_mask: list[bool], causal?: bool = true, scale?: float) -> Var` | as chaves com `false` não recebem atenção; uma linha sem chave visível é E0562 |
| `nn.dropout(x: Var, p: float, rng: Rng, training?: bool = true) -> Var` | zera com probabilidade `p` e escala por `1/(1-p)`; a máscara sai do `random.Rng` dado (mesmo `seed`, mesma máscara); `p` fora de `[0, 1)` é E0562 |
| `nn.cat(parts: list[Var], axis: int) -> Var` | concatena; por agora só `axis: 1` (colunas), outro eixo é E0562 |
| `nn.slice(x: Var, start: int, end: int, axis?: int = 1) -> Var` | colunas (ou, com `axis: 0`, linhas) `start..end`; o gradiente volta só à fatia |
| `nn.scale(x: Var, s: float) -> Var` | `x · s` |

**`Var`** — `value() -> Tensor`, `grad() -> Tensor`, `zero_grad() -> nil`, `set_value(t: Tensor) -> nil`
(mesma forma, senão E0562; apaga o gradiente), `numel() -> int`.
**`Sgd` / `Adam`** — `step() -> nil` (uma actualização), `zero_grad() -> nil`.

### `gpt`
Modelo estilo nanoGPT: treina, gera, faz *fine-tune* e classifica, tudo de `.az`.

| Função | Descrição |
|---|---|
| `gpt.new(vocab, d, block_size, hidden, heads, seed: int) -> Result<Gpt>` | constrói um GPT |
| `gpt.classifier(vocab, d, block_size, hidden, heads, num_classes, seed: int) -> Result<Classifier>` | modelo de classificação (base + cabeça linear) |
| `gpt.lora(rank: int, alpha?: float, dropout?: float, seed?: int) -> LoRAConfig` | para o `method:` do `train`. `alpha` vale `rank` por omissão; `dropout` em `[0, 1)`, na entrada dos adaptadores, só em treino |
| `gpt.full() -> FullConfig` | para o `method:` do `train`: treina todos os pesos |

**`Gpt`**

| Método | Descrição |
|---|---|
| `g.train(data:, epochs: ou steps:, lr?:, from?:, method?:, val?:, seed?:) -> TrainResult` | o mesmo que `train g { ... }` ([LANGUAGE.md](LANGUAGE.md)); serve também o `Llama` (sem LoRA) e o `Classifier`. Um corpus maior do que `block_size + 1` tokens é partido em janelas, e cada passo treina na seguinte, em ciclo |
| `g.train(data, config: TrainConfig) -> TrainResult` | a forma do contrato `Trainable`, nos três modelos |
| `g.generate(prompt: list[int], max_tokens: int, temperature?: float, seed?: int) -> list[int]` | os ids do prompt e os novos. `temperature` vale 1.0 e `seed` 0; um prompt vazio é E0534 |
| `g.embed(ids: list[int]) -> list[float]` | o vector do último token |
| `g.lora(rank: int, alpha?: float, seed?: int) -> bool` | activa LoRA/PEFT (congela a base, treina adaptadores). Com LoRA já activo, a mesma configuração mantém os adaptadores e outra é E0534 |
| `g.finetune_instructions(examples: list[(list[int], list[int])], steps, lr) -> Result<map>` | *instruction-tuning* com perda mascarada. Cada exemplo tem de caber no contexto: `prompt + resposta <= block_size + 1` tokens; um que não cabe (ou com um id fora do vocabulário) é erro E0534, que diz qual é e quanto mede |
| `g.save(path: string) -> Result<nil>` · `g.load(path) -> Result<nil>` | grava/carrega pesos em *safetensors*, com a arquitectura (load aceita F64/F32/F16/BF16). Um ficheiro de outra arquitectura é E0562 e não muda o modelo |
| `g.config() -> map[string, int]` | os argumentos do construtor, sem a `seed` |

**`Classifier`** — `train` como no `Gpt`, `predict(ids: list[int]) -> int`, `save`, `load` e `config`. O `load`
activa o LoRA que o ficheiro trouxer. Cada exemplo de treino tem de ter `1..=block_size` ids, todos no vocabulário, e um rótulo em
`0..num_classes`; um que não cumpre é erro E0534, que diz qual é e porquê. O `predict` aceita
uma sequência mais longa e vê os seus últimos `block_size` ids.

### `llama`
Arquitetura **moderna** (Llama/Mistral): **RMSNorm + RoPE + SwiGLU**, sem embeddings
posicionais aprendidos (AEP-12). Mesma superfície de treino/geração do `gpt`.

| Função | Descrição |
|---|---|
| `llama.new(vocab, d, block_size, hidden, n_heads, n_kv_heads, n_layers, seed: int) -> Result<Llama>` | constrói um Llama de `n_layers` camadas com GQA (`n_kv_heads ≤ n_heads`; `d` divisível por `n_heads`) |

**`Llama`** — `train`, `generate`, `embed`, `save`, `load` e `config` como no `Gpt`,
**`load_hf(path)`** (carrega um checkpoint **HuggingFace Llama** — mapeia nomes,
transpõe as `Linear` e converte o RoPE *rotate_half*→*interleaved*; valida contra o
`transformers`), `block_size`/`vocab`.

### `tokenizer`
Conversão texto ↔ ids de tokens (nível de caráter e BPE).

| Função | Descrição |
|---|---|
| `tokenizer.char(text: string) -> CharTokenizer` | tokenizer de carateres sobre o alfabeto do texto |
| `tokenizer.bpe(text: string, vocab_size: int) -> Result<Bpe>` | treina BPE (`vocab_size ≥ 256`) |

**`CharTokenizer` / `Bpe`** (mesma interface) — `vocab_size() -> int`,
`encode(s: string) -> list[int]`, `decode(ids: list[int]) -> string`.

### `bpe`
Carrega um tokenizer **BPE byte-level real** do HuggingFace (`tokenizer.json` —
GPT-2 ou Llama-3). `encode`/`decode` validados **bit-a-bit** contra a lib `tokenizers`
(AEP-14). É a ponte texto↔ids para usar um modelo do ecossistema de ponta a ponta. O
pré-tokenizador vem do ficheiro: são reconhecidos o do GPT-2 e o do Llama-3. Um ficheiro com
outro pré-tokenizador ou com `normalizer` (por exemplo, o do Qwen2) dá erro ao carregar.

| Função | Descrição |
|---|---|
| `bpe.from_file(path) -> Result<Bpe>` | carrega de um `tokenizer.json` (modelo BPE byte-level) |

**`Bpe` (HF)** — `encode(text: string) -> list[int]`, `encode_ordinary(text: string) -> list[int]`,
`decode(ids: list[int]) -> string`, `vocab_size() -> int`.

`encode` reconhece os tokens especiais do ficheiro (`added_tokens`, ex.: `<|endoftext|>` → 50256
no GPT-2), como o `tokenizers`. `encode_ordinary` trata-os como texto comum: usa-o para texto de
utilizadores, para que ninguém injecte um token de controlo. `encode` não acrescenta o BOS do
`post_processor` (`<|begin_of_text|>` = 128000 no Llama-3): junta-o à mão. Validação contra o
HuggingFace em [VALIDACAO.md](VALIDACAO.md#tokenizer-bpe-do-llama-3-2026-12-21).

### `spm`
Carrega um tokenizer **SentencePiece** (`tokenizer.model` — Llama-1/2, Mistral), modo
BPE + `byte_fallback`. `encode`/`decode` validados **bit-a-bit** contra a lib
`sentencepiece` (AEP-15).

| Função | Descrição |
|---|---|
| `spm.from_file(path) -> Result<Spm>` | carrega de um `tokenizer.model` (BPE byte_fallback) |

**`Spm`** — `encode(text: string) -> list[int]`, `decode(ids: list[int]) -> string`,
`vocab_size() -> int`.

`encode` não acrescenta o BOS (`<s>` = 1 no Llama-2) e trata `<s>`, `</s>` e `<unk>` escritos no
texto como texto comum, como a `sentencepiece`; o `tokenizers` do HF reconhece-os. Validação com o
tokenizer do Llama-2 (o mesmo ficheiro do Llama-1) e do Mistral v0.1/v0.3 em
[VALIDACAO.md](VALIDACAO.md#tokenizer-sentencepiece-do-llama-2-2026-12-21). No Mistral, o HF também
difere quando o texto começa por espaço: o `tokenizer.json` dele não põe o `▁` inicial nesse caso.

### `quant`
Quantização Q8/Q4 de pesos + matmul quantizado.

| Função | Descrição |
|---|---|
| `quant.quantize(t: Tensor) -> QTensor` · `quant.dequantize(q) -> Tensor` | Q8 ida/volta (`t` é uma matriz) |
| `quant.quantize_q4(t) -> Q4Tensor` · `quant.dequantize_q4(q) -> Tensor` | Q4 ida/volta (`t` é uma matriz) |
| `quant.qmatmul(a: Tensor, b: QTensor) -> Result<Tensor>` | matmul com operando direito Q8 |
| `quant.q4matmul(a: Tensor, b: Q4Tensor) -> Result<Tensor>` | matmul com operando direito Q4 |

**`QTensor` / `Q4Tensor`** — `bytes() -> int` (tamanho em memória).

### `kvcache`
Atenção causal incremental com *KV-cache* (geração O(n) por token).
`kvcache.KvAttention(wq: Tensor, wk: Tensor, wv: Tensor) -> KvAttention` (as três `[d, d]`).

**`KvAttention`** — `step(x: list[float]) -> list[float]` (processa um token,
acrescenta ao cache), `cache_len() -> int`.

---

## Formatos & interop de modelos

### `gguf`
Lê ficheiros de pesos GGUF (llama.cpp). Devolvem **`Result`**.

| Função | Descrição |
|---|---|
| `gguf.info(path) -> Result<map>` | `{version, metadata, tensors: [{name, shape, dtype}, …]}` |
| `gguf.load(path, name: string) -> Result<Tensor>` | carrega um tensor com nome, como F32 |

### `onnx`
Lê **e executa** grafos ONNX. Devolvem **`Result`**.

| Função | Descrição |
|---|---|
| `onnx.info(path) -> Result<map>` | `{ir_version, opset_version, producer, inputs, outputs, nodes, initializers}` |
| `onnx.load(path, name: string) -> Result<Tensor \| list[int]>` | inicializador FLOAT → `Tensor`; INT64 → `list[int]` |
| `onnx.run(path, inputs: map) -> Result<map>` | executa o grafo; `inputs`/saída são mapas nome→`Tensor` (Fase-1) |

**`onnx.run` (Fase-1, AEP-10):** op set mínimo de MLP/atenção — `MatMul`, `Gemm`
(α/β/transA/transB), `Add`/`Sub`/`Mul`/`Div` (com *broadcasting*), `Relu`/`Sigmoid`/
`Tanh`, `Softmax`, `Reshape`, `Flatten`, `Transpose`, `Concat`. Um operador fora deste
conjunto é **erro explícito** (nunca um resultado errado em silêncio).

### `dlpack`
Interop de tensores *zero-copy* via cápsulas DLPack.

| Função | Descrição |
|---|---|
| `dlpack.capsule(t: Tensor) -> DlCapsule` | embrulha um tensor numa cápsula DLPack |
| `dlpack.from_capsule(c: DlCapsule) -> Result<Tensor>` | reimporta (valida f64/CPU/contíguo) |
| `dlpack.describe(t: Tensor) -> map` | `{shape, dtype, device}` |

---

## Escala & distribuído

> **Núcleo vs produção — leitura honesta.** Os três módulos abaixo implementam o
> **algoritmo** real e testado (a colectiva, o *sharding*, o alocador paginado),
> mas **em processo** (sobre vetores/blocos lógicos). O **transporte** entre nós
> (NCCL/MPI/sockets) e os kernels GPU são *roadmap* — ver
> [AEP-0021](aep/AEP-0021.md) (trait `Transport`; backends in-process/MPI/NCCL),
> [AEP-0019](aep/AEP-0019.md) (AOT LLVM) e [AEP-0020](aep/AEP-0020.md) (kernels GPU
> de produção). A correção destes algoritmos é o que os testes garantem (ex.:
> data-parallel ≡ full-batch; ZeRO-1 ≡ Adam de referência).

### `dist`
Operações **colectivas** de treino distribuído — a espinha do *data-parallel*:
cada *worker* calcula o gradiente no seu *shard* e o `all_reduce` (média)
combina-os antes do passo. Fonte:
[`crates/ayize-stdlib/src/dist.rs`](../ayize-lang/crates/ayize-stdlib/src/dist.rs).
A correção é testada: `data_parallel ≡ full-batch`, inclusive com *shards*
desiguais e com threads reais.

| Função | Descrição |
|---|---|
| `dist.all_reduce(shards: list[list[number]], op: string) -> list[float]` | reduz elemento-a-elemento todos os *shards* com `op` ∈ {`sum`, `mean`, `max`, `min`}; erro se os *shards* não tiverem o mesmo comprimento |
| `dist.all_gather(shards: list[list[number]]) -> list[float]` | concatena todos os *buffers* (cada *rank* fica com tudo) |
| `dist.broadcast(shards: list[list[number]], root: int) -> list[float]` | difunde o *buffer* do `root` para todos (cópia) |

```rust
import dist

fn main() {
    let g0 = [1.0, 2.0, 3.0]    // gradiente do worker 0
    let g1 = [3.0, 2.0, 1.0]    // gradiente do worker 1
    print(dist.all_reduce([g0, g1], "mean"))   // [2.0, 2.0, 2.0]
    print(dist.all_gather([g0, g1]))           // [1.0, 2.0, 3.0, 3.0, 2.0, 1.0]
    print(dist.broadcast([g0, g1], 1))         // [3.0, 2.0, 1.0]
}
```

### `zero`
Matemática do *sharding* de estado do optimizador (estilo **DeepSpeed/ZeRO**): o
*Zero Redundancy Optimizer* reparte o estado (e, em estágios superiores, os
gradientes e os próprios parâmetros) pelos N *workers*, para que cada um guarde só
1/N — **sem mudar o resultado**. Fonte:
[`crates/ayize-stdlib/src/zero.rs`](../ayize-lang/crates/ayize-stdlib/src/zero.rs)
(além das funções expostas, o crate tem um Adam *sharded* ZeRO-1 testado como
idêntico ao Adam de referência).

| Função | Descrição |
|---|---|
| `zero.partition(n: int, workers: int) -> list[[int, int]]` | reparte `n` parâmetros por `workers` *shards* contíguos e balanceados, como pares `[início, tamanho]` (os primeiros `rem` levam +1) |
| `zero.memory(n_params: int, workers: int, stage?: int = 0) -> int` | bytes de estado por *worker* no estágio ZeRO (0–3). Modelo: 2 (params fp16) + 2 (grads) + 12 (optimizer fp32 master+m+v) por parâmetro; o estágio 0 replica tudo, 1 reparte o optimizer, 2 +grads, 3 +params |

```rust
import zero

fn main() {
    print(zero.partition(10, 3))               // [[0, 4], [4, 3], [7, 3]]
    let n = 1000000
    print(zero.memory(n, 8, 0))                // 16000000  (16 B/param, tudo replicado)
    print(zero.memory(n, 8, 3))                // 2000000   (≈ 16/8 B/param)
}
```

### `vllm`
Núcleo de *serving* estilo **vLLM**: KV-cache **paginado** (PagedAttention) +
**continuous batching**. A memória do KV-cache divide-se em blocos de tamanho
fixo; cada sequência tem a sua *block table* alocada a pedido — elimina a
fragmentação e serve mais sequências do que caberiam contíguas. Fonte:
[`crates/ayize-stdlib/src/vllm.rs`](../ayize-lang/crates/ayize-stdlib/src/vllm.rs)
(o alocador `PagedKvCache` — `admit`/`append`/`free`/`block_table` — e o
escalonador estão lá; a superfície `.az` expõe o **simulador** do escalonador).

| Função | Descrição |
|---|---|
| `vllm.simulate(num_blocks: int, block_size: int, requests: list[[int, int]]) -> map` | simula o *continuous batching* de uma fila de `[prompt_len, gen_len]` → `{completed, steps, peak_concurrent, peak_blocks_used}` |

```rust
import vllm

fn main() {
    // 6 blocos de 2 tokens; 3 pedidos (prompt_len, gen_len)
    let stats = vllm.simulate(6, 2, [[3, 4], [3, 5], [3, 6]])
    print(stats)
    // {completed: 3, steps: 11, peak_concurrent: 2, peak_blocks_used: 6}
}
```

O simulador admite novos pedidos mal libertem blocos (em vez de esperar pelo
*batch* inteiro), por isso completa todos respeitando o orçamento de blocos.

---

## Nota — conjuntos (`set`)
O literal `set{ ... }` produz um `Set` de primeira classe (não é um módulo). Métodos:
`add(v)`, `remove(v)`, `clear()`, `contains(v) -> bool`, `is_empty() -> bool`,
`to_list() -> list`, `union(s)`, `inter(s)`, `diff(s)`, mais `len`.

---

Ver também: [`LANGUAGE.md`](LANGUAGE.md) (a linguagem), [`ARCHITECTURE.md`](ARCHITECTURE.md)
(arquitetura interna), [`INSTALL.md`](INSTALL.md) (instalação) e
[`PACKAGES.md`](PACKAGES.md) (criar e usar módulos próprios).
