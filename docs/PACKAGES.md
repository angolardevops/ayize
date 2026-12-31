# Pacotes — criar, depender e distribuir módulos em Ayize

Um **módulo** em Ayize é qualquer ficheiro `.az` cujas funções de topo são a sua
API pública. Para além dos [módulos *builtin*](MODULES.md), podes:

1. importar um ficheiro `.az` **ao lado** do teu (`import utils` → `utils.az`);
2. criar uma **biblioteca** reutilizável (`ayize new --lib`) e **depender dela**
   noutro projecto — localmente (`--path`) ou a partir de um **repositório git**
   (`--git`/`<url>@<tag>`).

O ecossistema é **descentralizado, ao estilo Go**: não há registo central. Uma
dependência git é fixada a um **commit exacto** num `Ayize.lock` (reprodutível),
e "publicar" é simplesmente **criar/empurrar uma tag git** que outros podem
`ayize add`. O `ayize build` produz um **executável self-contained** que embebe o
programa e as dependências resolvidas.

> **Pré-requisito:** dependências git precisam do comando `git` no `PATH` — o ayize
> não traz um git embebido. É preciso para **resolver** (`ayize add`, `ayize update`,
> e a primeira resolução de um lock numa máquina sem a cache). Depois de
> `ayize vendor` (§3.1), `run`/`build`/`tree` correm sem `git` nem rede.

A sintaxe e a saída de cada comando estão em [`CLI.md`](CLI.md); aqui está o
**modelo** e um **exemplo completo, executado de ponta a ponta**.

## 1. Estrutura de um projecto

`ayize new <nome>` cria a estrutura de um pacote binário:

```
ola/
├── Ayize.toml         # manifesto: [package] + [dependencies]
├── .gitignore         # ignora /build/, /ayize_modules/ e /.ayize/
└── src/
    └── main.az        # entrypoint (fn main)
```

O `Ayize.toml` de um binário:

```toml
[package]
name = "ola"
version = "0.1.0"
edition = "2026"
entry = "src/main.az"

# Dependências: `ayize add <nome> --git <url>` ou `ayize add <nome> --path <dir>`.
[dependencies]
```

`ayize run` (sem argumentos) corre o `entry` declarado no manifesto. Uma
**biblioteca** (`ayize new <nome> --lib`) tem `lib = "src/<nome>.az"` em vez de
`entry`, e é esse ficheiro que o `import <nome>` resolve.

## 2. O manifesto `Ayize.toml`

| Secção / chave | Significado |
|---|---|
| `[package] name` | nome do pacote (e do binário produzido por `build`/`install`) |
| `[package] version` | versão **semver** (`vX.Y.Z` é a tag que `publish` cria) |
| `[package] edition` | edição da linguagem (`"2026"`, a única hoje). Sem campo: a mais antiga suportada. Uma edição desconhecida é erro ([AEP-0038](aep/AEP-0038.md)) |
| `[package] ayize` | a versão mínima da toolchain (`"0.55.0"`, sem operadores). Vale também nas dependências: com um `ayize` mais antigo, os comandos recusam e dizem quem a pede |
| `[package] entry` | *entrypoint* do binário (default `src/main.az`) |
| `[package] lib` | ficheiro da API pública, se for biblioteca (`src/<nome>.az`) |
| `[dependencies]` | uma linha por dependência (ver formas abaixo) |
| `[ffi] allow` | as bibliotecas C que o programa pode carregar com `ffi.open`, por nome (`"z"`) ou caminho (`"./native/libgeo.so"`). Só conta no projecto que se corre: numa dependência é ignorado ([AEP-0037](aep/AEP-0037.md)) |
| `[ffi] needs` | as bibliotecas C que este pacote precisa. É um pedido: o `ayize add` e o `ayize update` mostram-no a quem o usa, e não autoriza nada |
| `[tool.<nome>]` | livre, para ferramentas externas: o `ayize` não a lê |
| `[workspace] members` | as pastas dos pacotes de um workspace (ver [§6](#6-workspaces)). Com ela, `[package]` é opcional |

Uma chave que não está nesta tabela (nem é `license`, `description` ou `authors`, os metadados de `[package]`)
é erro no teu projecto, com a chave parecida. No manifesto de uma dependência é ignorada, para que um pacote
mais novo continue a servir ([AEP-0068](aep/AEP-0068.md)).

```console
$ ayize run
ayize: invalid Ayize.toml: unknown key `dependecies`
  hint: did you mean `dependencies`?
```

Para juntar uma dependência git basta o endereço, como no `go get`:

```console
$ ayize add github.com/u/greet@v1.2.0
```

O nome vem do `[package] name` do pacote, não do repositório: `github.com/u/ayize-greet` pode dar
`import greet`. Sem `@`, escreve a versão estável mais alta. Sem esquema, o endereço é `https://`.

As três formas de uma dependência em `[dependencies]`:

```toml
[dependencies]
# 1) local (path): symlink directo para a fonte
utils = { path = "../utils" }

# 2) git por tag semver: 1.2.0 ou superior compatível (a forma recomendada)
greet = { git = "https://github.com/u/greet", tag = "v1.2.0" }

# 3) git por commit exacto
fast  = { git = "https://github.com/u/fast", rev = "7a4cccb25d15" }
```

### 2.1 Que versão se usa

Uma `tag` é uma versão **mínima**. Quando vários pacotes pedem o mesmo, o ayize escolhe a **mais alta
das versões pedidas** (*minimal version selection*, como o Go; [AEP-0067](aep/AEP-0067.md)):

| `a` pede `c` | `b` pede `c` | Usa-se |
|---|---|---|
| `v1.0.0` | `v1.2.0` | 1.2.0, mesmo que já exista a 1.5.0: ninguém a pediu |
| `v1.0.0` | `v2.0.0` | erro: majors diferentes são incompatíveis |
| `v0.1.0` | `v0.2.0` | erro: em `0.x`, também um minor diferente é incompatível |

O resultado depende só dos manifestos. Não depende da ordem das dependências, da data nem das tags que
o repositório ganhe depois. Um programa usa uma só versão de cada pacote, e um conflito diz quem pediu o
quê:

```console
$ ayize run
ayize: dependency resolution failed: incompatible versions of `c` (https://github.com/u/c):
  v1.0.0  required by app → a v1.0.0
  v2.0.0  required by app → b v1.0.0
  1.x and 2.x are not compatible, and a program uses one version of each package
  hint: choose versions of the packages above that agree on one of them
```

- Não há `^`, `=`, `*` nem `latest`: a versão escrita já é um mínimo. Para fixar um commit, usa `rev`.
- Um `rev` vale pela versão que o `Ayize.toml` desse commit declara. Se outro pacote pedir uma versão
  superior, é erro.
- Uma pré-release (`v1.5.0-rc1`) só entra se alguém a pedir pelo nome.
- O mesmo nome não pode referir dois pacotes (dois URLs ou dois caminhos).

## 3. O lockfile `Ayize.lock`

Para builds **reprodutíveis**, cada dependência git é fixada ao **commit exacto**
resolvido. O `ayize add`/`update`/`run`/`build` escrevem/lêem o `Ayize.lock`.
Comita-o.

```toml
# Auto-generated by ayize. Records the exact resolved commit of each
# dependency for reproducible builds. Commit this file.
version = 2
requirements = "sha256:9f2b…"   # os pedidos a que este lock responde

[[package]]
name = "greet"
source = "git+file:///tmp/ayize-pkg-demo/greet"
tag = "v0.1.0"
rev = "f15dcfc3482d9e2605c329ea64abfea170e7623b"
checksum = "sha256:3c1e…"   # 64 dígitos hex
```

O `checksum` é o hash do **conteúdo** da árvore fixada: o sha256 de uma listagem
`<sha256 do ficheiro>  <caminho>` por ficheiro, ordenada pelo caminho, sem `.git/`.
O `rev` prova o commit; o `checksum` prova os bytes que vão correr. Em cada
resolução o ayize recalcula-o e, se não bater com o lock, **recusa** com a causa
(`checksum mismatch for dependency …`) — é o que acontece se alguém editar a cache
em `~/.ayize/cache/git/` ou uma cópia em `vendor/`. Um lock antigo, sem
`checksum`, ganha-o na resolução seguinte. Para o repor, apaga a pasta
indicada, ou volta a correr `ayize vendor`.

O que o checksum **não** faz: não diz que o código é de confiança — só que é o
mesmo que estava quando o lock foi escrito (como o `go.sum`, sem um servidor de
checksums central). Também não cobre as dependências `path`, que mudam por desenho.

O `requirements` é o hash dos pedidos do projecto e das suas dependências `path`. Enquanto bater com os
manifestos, o lock é usado tal como está, sem rede. Se editares o `Ayize.toml`, o comando seguinte volta a
resolver, actualiza o lock e mostra em stderr o que mudou. Um lock `version = 1` é convertido na primeira
resolução.

Uma tag publicada não muda. Se `v1.2.0` passar a apontar para outro commit, os builds com lock continuam
no commit fixado, e o `ayize update` recusa (`tag v1.2.0 of … moved`).

O repositório é descarregado uma vez para uma **cache** em `~/.ayize/cache/git/<host>/<path>/`, com uma
pasta por commit usado.

### 3.1 `ayize vendor` — construir sem git nem rede

```console
$ ayize vendor
vendored 1 git dependency(ies) into vendor/ (content hashes verified)
```

Copia cada dependência git fixada no lock (incluindo as transitivas, achatadas por
nome) para `vendor/<nome>/`, verifica o checksum de cada cópia e escreve
`vendor/modules.txt`. Daí em diante, com o lock presente, a resolução usa as
cópias e **não chama o `git`**: comita `vendor/` e o projecto constrói numa máquina
sem `git`, sem rede e sem a cache. Uma cópia editada é recusada como a cache.

- As dependências `path` não são copiadas (já vivem no disco do projecto).
- `ayize vendor` substitui a pasta inteira; recusa apagar um `vendor/` que não
  tenha o `modules.txt` (não foi ele que o criou).
- Para mudar de versão: `ayize update` (precisa de `git`, ignora o `vendor/`) e
  depois `ayize vendor` outra vez.

### 3.2 `--offline` e `--locked` — exigir em vez de esperar

Com o lock em dia e os commits em `vendor/` ou na cache, o ayize já não usa a rede nem muda o lock. Estas
flags tornam isso uma garantia: se não puder ser assim, o comando falha em vez de o fazer na mesma.

- `--offline`: falha se faltar um commit, sem tentar nenhuma ligação.
- `--locked`: falha se o `Ayize.lock` não existir ou não corresponder ao `Ayize.toml`, e mostra o que mudaria.

Numa CI, `ayize ci` usa sempre `--locked`, e apanha um `Ayize.toml` editado sem o lock correspondente. Os comandos que as
aceitam e as mensagens estão no [`CLI.md`](CLI.md#--offline-e---locked).

## 4. Exemplo completo — executado de ponta a ponta

O que se segue são transcrições **reais** (`ayize` 0.1.112). Usamos URLs
`file://` num diretório temporário para não depender da rede — mas com um URL
HTTPS o fluxo é idêntico.

### 4.1 Criar a biblioteca

```console
$ mkdir -p /tmp/ayize-pkg-demo && cd /tmp/ayize-pkg-demo
$ ayize new greet --lib
library 'greet' created  (entry: src/greet.az)
```

Editamos a API pública em `greet/src/greet.az`:

```rust
// Library `greet`. The top-level functions of this file are the module's
// public API — import them in another project with `import greet`.

fn hello(who: string) -> string {
    return "hello, ${who}, from greet!"
}

fn shout(who: string) -> string {
    return "HELLO, ${who.upper()}!"
}
```

### 4.2 Publicar (criar a tag git)

A "publicação" é criar uma tag git anotada. O `ayize publish` valida primeiro o
manifesto, a análise estática e os testes:

```console
$ cd greet
$ git init -q && git add -A && git commit -q -m "greet v0.1.0"
$ ayize publish
created annotated tag v0.1.0
no git remote configured; add one and `git push --tags` to publish
```

Com um remote real, seria `ayize publish --push` (ou `git push --tags`). A versão
da tag é a `version` do manifesto.

### 4.3 Criar o consumidor e adicionar a dependência

```console
$ cd /tmp/ayize-pkg-demo
$ ayize new app
project 'app' created  (run: cd app && ayize run)

$ cd app
$ ayize add greet file:///tmp/ayize-pkg-demo/greet@v0.1.0
added 'greet'  (git = "file:///tmp/ayize-pkg-demo/greet", tag = "v0.1.0")  →  import greet
```

O `add` escreveu a dependência no `Ayize.toml` e fixou o commit no `Ayize.lock`:

```console
$ cat Ayize.toml
[package]
name = "app"
version = "0.1.0"
edition = "2026"
entry = "src/main.az"

# Dependências locais: adiciona com `ayize add <nome> --path <dir>`.
[dependencies]
greet = { git = "file:///tmp/ayize-pkg-demo/greet", tag = "v0.1.0" }

$ cat Ayize.lock
# Auto-generated by ayize. Records the exact resolved commit of each
# dependency for reproducible builds. Commit this file.
version = 2
requirements = "sha256:9f2b…"

[[package]]
name = "greet"
source = "git+file:///tmp/ayize-pkg-demo/greet"
tag = "v0.1.0"
rev = "f15dcfc3482d9e2605c329ea64abfea170e7623b"
```

### 4.4 Usar e correr

`app/src/main.az`:

```rust
import greet

fn main() {
    print(greet.hello("world"))
    print(greet.shout("ayize"))
}
```

```console
$ ayize run
hello, world, from greet!
HELLO, AYIZE!
```

O grafo de dependências, com o SHA fixado:

```console
$ ayize tree
app
  greet@f15dcfc3482d
```

### 4.5 Construir um executável self-contained

O `ayize build` embebe o programa **e** a dependência resolvida — o binário não
precisa do código-fonte nem da `ayize` para correr:

```console
$ ayize build
built app → /tmp/ayize-pkg-demo/app/build/app

$ ./build/app
hello, world, from greet!
HELLO, AYIZE!
```

Portável — copia-o para outro lado e corre na mesma:

```console
$ cp build/app /tmp/app-standalone
$ /tmp/app-standalone
hello, world, from greet!
HELLO, AYIZE!
```

Para instalar no `PATH` (estilo `go install`), `ayize install` coloca-o em
`~/.ayize/bin/<name>`.

### 4.6 Atualizar

Quando a biblioteca ganha uma tag nova, `ayize update` sobe a versão mínima no `Ayize.toml` para a
compatível mais alta, e actualiza o lock:

```console
$ ayize update
greet  v0.1.0 → v0.1.2  (v0.2.0 exists, not compatible)
```

### 4.7 Retirar

`ayize remove greet` tira a dependência do `Ayize.toml` e do lock, e avisa se algum ficheiro ainda a importa.

## 5. Dependências locais (`--path`)

Para desenvolver lado-a-lado, usa um caminho local — instalado como *symlink*
para a fonte, por isso editar a biblioteca reflecte-se de imediato no consumidor:

```console
$ ayize add saudacoes --path ../saudacoes
added 'saudacoes'  (path = "../saudacoes")  →  import saudacoes
```

Escreve no manifesto `saudacoes = { path = "../saudacoes" }` e materializa
`ayize_modules/saudacoes` (no `.gitignore`).

## 6. Workspaces

Um workspace é uma pasta com vários pacotes que se desenvolvem juntos e partilham as versões das dependências
([AEP-0068 §7](aep/AEP-0068.md)). Na raiz:

```toml
[workspace]
members = ["core", "app", "tools/gen"]
```

Cada membro tem o seu `Ayize.toml`, e usa outro com uma dependência `path`:

```console
$ ayize add core --path core -p app
added 'core'  (path = "../core")  →  import core
$ ayize run
3.6
$ ayize tree
core
app
  core (path core)
gen
```

**Um lock.** O `Ayize.lock` e o `vendor/` estão na raiz. A regra das versões (§2.1) aplica-se aos pedidos de
todos os membros, e o resultado não depende da ordem de `members`. Um conflito entre membros é erro:

```console
$ ayize check
ayize: dependency resolution failed: incompatible versions of `greet` (file:///tmp/greet):
  v1.2.0  required by app
  v2.0.0  required by core
  1.x and 2.x are not compatible, and a workspace uses one version of each package
  hint: choose versions of the packages above that agree on one of them
```

**Em que membro trabalha cada comando.**

| Onde | `check` `lint` `fmt` `test` `ci` `update` `tree` `clean` | `run` `build` | `add` `remove` |
|---|---|---|---|
| na raiz | todos, pela ordem de `members` | o único que é um programa; com vários, erro a pedir `-p` | o pacote da raiz; sem ele, erro a pedir `-p` |
| na pasta de um membro | esse | esse | esse |
| com `-p <nome>` | esse (o `tree` e o `clean` não têm `-p`) | esse | esse |

- O `-p` funciona a partir de qualquer pasta do workspace, e recebe o nome do pacote, não o da pasta.
- O programa e os testes correm na pasta do membro. Os caminhos das flags (`--path`, `-o`, `--profile`, `--trace`)
  contam a partir de onde se chama.
- Um membro só importa as dependências que declara, mesmo que outro tenha mais. O `[ffi] allow` de um não vale nos
  outros.

**O que é um membro.** Uma pasta dentro da raiz, com `Ayize.toml` e um nome que nenhum outro usa. Não há padrões
(`*`) nem workspaces dentro de workspaces. Se a raiz tiver `[package]`, esse pacote também faz parte, sem se
escrever em `members`. Uma pasta que `members` não lista é um projecto independente, com o seu lock. Um
`Ayize.lock` na pasta de um membro é erro: apaga-o.

**Limite.** Um membro ainda não se publica: a tag `vX.Y.Z` é do repositório inteiro, e uma dependência git lê o
`Ayize.toml` da raiz dele.

## 7. Como a resolução de `import` funciona

Para `import foo`, o interpretador procura, por ordem:

1. **módulo *builtin*** com esse nome (ver [`MODULES.md`](MODULES.md));
2. **ficheiro irmão** `foo.az` na directoria do ficheiro que importa;
3. **dependência fixada pelo lock**: o `ayize` exporta os caminhos resolvidos
   (lock → cache git) e o `import` resolve por aí;
4. **pacote instalado**: sobe a árvore e, em cada nível, procura
   `ayize_modules/foo/src/foo.az` (ou `.../src/lib.az`, ou `ayize_modules/foo.az`).

Imports circulares são detectados (erro `E0427`), a correr e no `ayize check`; o mesmo módulo importado por
dois caminhos (diamante) é permitido.

## 8. Resumo dos comandos

| Comando | O que faz |
|---|---|
| `ayize new <nome>` | cria um projecto binário (`src/main.az`) |
| `ayize new <nome> --lib` | cria uma biblioteca (`src/<nome>.az`) |
| `ayize add github.com/u/axum[@vX.Y.Z]` | dependência git, com o nome que o pacote declara; sem versão, escreve a estável mais alta |
| `ayize add <nome> --path <dir>` | dependência local (symlink) |
| `ayize add <nome> --git <url> [--tag vX.Y.Z\|--rev <sha>]` | dependência git; sem versão, escreve a estável mais alta |
| `ayize add <nome> <url>@<tag>` | dependência git (forma curta) |
| `ayize remove <nome>` | tira a dependência do manifesto e do lock |
| `ayize update` | sobe os mínimos do `Ayize.toml` para as versões compatíveis mais altas; actualiza o lock |
| `ayize vendor` | copia as deps git para `vendor/` (verificadas); depois resolve sem `git` |
| `ayize tree` | imprime o grafo de dependências resolvidas |
| `… --offline` | não usa a rede; falha se faltar um commit (§3.2) |
| `… --locked` | não muda o `Ayize.lock`; falha se estiver desactualizado (§3.2) |
| `… -p <membro>` | trabalha num membro do workspace (§6) |
| `ayize run` | corre o `entry` do `Ayize.toml` (resolve deps via lock+cache) |
| `ayize build` | constrói um executável self-contained em `./build/<nome>` |
| `ayize install [path]` | constrói e instala em `~/.ayize/bin/<nome>` |
| `ayize publish [--push]` | valida (análise, testes, tudo submetido) e cria a tag git (publicação Go-style) |

---

Ver também: [`CLI.md`](CLI.md) (referência completa da CLI) ·
[`INSTALL.md`](INSTALL.md) (instalar a *toolchain*) ·
[`MODULES.md`](MODULES.md) (módulos *builtin*) · [`LANGUAGE.md`](LANGUAGE.md)
(a linguagem).
