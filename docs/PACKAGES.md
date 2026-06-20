# Pacotes — criar, instalar e usar módulos em Ayize

Um **módulo** em Ayize é qualquer ficheiro `.az` cujas funções de topo são a sua
API pública. Para além dos [módulos *builtin*](MODULES.md), podes:

1. importar um ficheiro `.az` **ao lado** do teu (`import utils` → `utils.az`);
2. criar uma **biblioteca** reutilizável (`ayize new --lib`) e **instalá-la**
   noutro projecto com `ayize add`.

Este guia cobre o caminho completo: criar uma biblioteca do zero, instalá-la e usá-la.

## 1. Estrutura de um projecto

`ayize new <nome>` cria a estrutura de um pacote:

```
ola/
├── Ayize.toml         # manifesto: [package] + [dependencies]
├── .gitignore         # ignora /ayize_modules/
└── src/
    └── main.az        # entrypoint (fn main)
```

O `Ayize.toml`:

```toml
[package]
name = "ola"
version = "0.1.0"
edition = "2026"
entry = "src/main.az"

# Dependências locais: adiciona com `ayize add <nome> --path <dir>`.
[dependencies]
```

`ayize run` (sem argumentos) corre o `entry` declarado no manifesto.

## 2. Criar uma biblioteca do zero

Uma biblioteca é um pacote com `lib = "src/<nome>.az"` em vez de `entry`. As
funções de topo desse ficheiro são a API pública do módulo.

```bash
ayize new saudacoes --lib
```

Gera:

```
saudacoes/
├── Ayize.toml            # tem  lib = "src/saudacoes.az"
└── src/
    └── saudacoes.az      # a API pública
```

`src/saudacoes.az` (edita à vontade):

```rust
// Biblioteca `saudacoes`. As funções de topo deste ficheiro são a API
// pública do módulo — importa-as noutro projecto com `import saudacoes`.

fn saudar(quem: string) -> string {
    return "olá, ${quem}, de saudacoes!"
}
```

> **Convenção importante:** uma biblioteca chamada `foo` expõe-se em `src/foo.az`.
> É esse o ficheiro que o `import foo` resolve. Podes ter mais ficheiros em `src/`
> e importá-los a partir de `foo.az` (imports relativos à sua directoria).

## 3. Instalar a biblioteca com `ayize add`

A partir do projecto que vai *consumir* a biblioteca:

```bash
cd ola
ayize add saudacoes --path ../saudacoes
```

O `ayize add`:

1. **valida** que `../saudacoes` é um pacote (tem `Ayize.toml`);
2. **regista** a dependência no `Ayize.toml`:
   ```toml
   [dependencies]
   saudacoes = { path = "../saudacoes" }
   ```
3. **instala-a** em `ayize_modules/saudacoes` (um *symlink* para `../saudacoes`).

Não há cópias: o *symlink* aponta sempre para a fonte, por isso editar a
biblioteca reflecte-se de imediato no consumidor (sem reinstalar). O directório
`ayize_modules/` é gerado e fica no `.gitignore`.

## 4. Usar o módulo

Em `ola/src/main.az`:

```rust
import saudacoes

fn main() {
    print(saudacoes.saudar("mundo"))
}
```

```bash
ayize run
# olá, mundo, de saudacoes!
```

## 5. Como a resolução de `import` funciona

Para `import foo`, o interpretador procura, por ordem:

1. **módulo *builtin*** com esse nome (ver [`MODULES.md`](MODULES.md));
2. **ficheiro irmão** `foo.az` na directoria do ficheiro que importa;
3. **pacote instalado**: sobe a árvore a partir do ficheiro e, em cada nível,
   procura `ayize_modules/foo/src/foo.az` (ou `.../src/lib.az`, ou
   `ayize_modules/foo.az`).

Por isso, dentro de um projecto, `import foo` encontra uma dependência instalada
por `ayize add` mesmo a partir de `src/main.az` (sobe um nível até `ayize_modules/`).
Imports circulares são detectados (erro `E0427`); o mesmo módulo importado por dois
caminhos (diamante) é permitido.

## 6. Resumo dos comandos

| Comando | O que faz |
|---|---|
| `ayize new <nome>` | cria um projecto binário (`src/main.az`) |
| `ayize new <nome> --lib` | cria uma biblioteca (`src/<nome>.az`) |
| `ayize add <nome> --path <dir>` | instala um pacote local como dependência |
| `ayize run` | corre o `entry` do `Ayize.toml` |
| `ayize run <ficheiro.az>` | corre um ficheiro específico |

## 7. Exemplo completo (copiar-colar)

```bash
# 1) a biblioteca
ayize new saudacoes --lib
# (edita saudacoes/src/saudacoes.az se quiseres)

# 2) a aplicação que a usa
ayize new ola
cd ola
ayize add saudacoes --path ../saudacoes

# 3) usa-a
printf 'import saudacoes\n\nfn main() {\n    print(saudacoes.saudar("mundo"))\n}\n' > src/main.az
ayize run
# → olá, mundo, de saudacoes!
```

---

Ver também: [`INSTALL.md`](INSTALL.md) (instalar a *toolchain*) ·
[`MODULES.md`](MODULES.md) (módulos *builtin*) · [`LANGUAGE.md`](LANGUAGE.md)
(a linguagem).
