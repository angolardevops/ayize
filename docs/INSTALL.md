# Instalar o Ayize

O Ayize distribui-se como código-fonte e compila-se com a *toolchain* do Rust.
São dois executáveis: **`ayize`** (a CLI: `run`, `new`, `add`, `build`, `install`,
`update`, `tree`, `publish`, `bench`, `lint`, `doc`, `repl`, …) e **`ayize-lsp`**
(o *language server*, usado pela extensão do VSCode).

## 1. Pré-requisitos

- **Rust** (edição 2021+), via [rustup](https://rustup.rs):
  ```bash
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  ```
- **Git** para clonar o repositório **e** para resolver dependências git
  (`ayize add --git`, `ayize publish`). O `ayize` invoca o `git` do `PATH`.
- *(Opcional)* **Node.js ≥ 18** + `npm`, apenas para compilar a extensão do VSCode.

O Ayize **não tem dependências externas em runtime** — a stdlib é toda de raiz.

## 2. Obter o código

```bash
git clone https://github.com/angolardevops/ayize.git
cd ayize/ayize-lang
```

## 3. Compilar e instalar a CLI

A forma mais simples (instala `ayize` e `ayize-lsp` em `~/.cargo/bin`, que o
rustup já põe no `PATH`):

```bash
cargo install --path crates/ayize-cli     # instala o binário `ayize`
cargo install --path crates/ayize-lsp     # instala o `ayize-lsp` (para o VSCode)
```

Em alternativa, compila sem instalar e copia os binários à mão:

```bash
cargo build --release                      # alvos em target/release/
install -Dm755 target/release/ayize      ~/.local/bin/ayize
install -Dm755 target/release/ayize-lsp  ~/.local/bin/ayize-lsp   # se existir
```

Confirma:

```bash
ayize --version
ayize run examples/hello.az      # ou: echo 'fn main(){ print("olá") }' > /tmp/h.az && ayize run /tmp/h.az
```

> **Backend nativo (`ayize build --native`, `ayize run --jit`).** Para ter o backend LLVM e o
> runtime nativo instalados, usa o script da release em vez do `cargo build` acima:
>
> ```bash
> tools/release/install-native.sh                  # instala em ~/.ayize/{bin,lib/<triple>}
> AYIZE_HOME=/opt/ayize tools/release/install-native.sh
> ```
>
> Precisa do LLVM 18 só para **compilar** a toolchain: `brew install llvm@18` em macOS, ou
> `apt-get install llvm-18-dev liblld-18-dev libpolly-18-dev libzstd-dev libxml2-dev zlib1g-dev
> libncurses-dev` em Debian/Ubuntu. O LLVM e as dependências dele ficam ligados
> estaticamente, por isso o `ayize` resultante copia-se para outra máquina da mesma
> arquitectura sem o LLVM. Lá, o `ayize build --native` só precisa de um linker C (`cc`). Em
> Linux, a máquina de destino tem de ter uma glibc igual ou mais nova do que a da máquina onde
> a toolchain foi construída.
> No fim, o script corre o `ayize doctor`, que diz o que falta, se faltar alguma coisa.
>
> Um `cargo build --features jit` simples também funciona, mas só dentro do checkout: o
> binário fica ligado às dylibs do LLVM do sistema e procura as staticlibs em `target/`.

> **Drivers SQL (feature `sql`, no default).** Os clientes de fio SQLite/Postgres/MySQL
> (~11k LOC) estão atrás da feature `sql`, que faz parte do *default* do CLI — o binário
> distribuído continua a trazer SQL. Para um build mais leve (núcleo numérico/LLM sem os
> drivers), compile com `--no-default-features` (adicionando as features que queira), por ex.:
>
> ```bash
> cargo install --path crates/ayize-cli --no-default-features --force        # sem SQL
> cargo install --path crates/ayize-cli --no-default-features --features sql  # SQL explícito
> ```
>
> Sem a feature, `import sql` num `.az` dá um erro limpo:
> `E0426: module \`sql\` not available: built without the 'sql' feature`. O TLS dos drivers
> (Postgres/MySQL via `rustls`) compõe automaticamente — `rustls` já é mandatório (partilhado
> com o `http`), por isso não há feature de TLS separada para ligar.

## 4. Auto-completar do shell

A CLI gera *scripts* de completação para `bash`, `zsh` e `fish`:

```bash
# bash
ayize completions bash | sudo tee /etc/bash_completion.d/ayize > /dev/null
# zsh  (num diretório do $fpath, ficheiro _ayize)
ayize completions zsh > ~/.zfunc/_ayize
# fish
ayize completions fish > ~/.config/fish/completions/ayize.fish
```

## 5. Primeiro projecto

```bash
ayize new ola            # cria ola/ com Ayize.toml + src/main.az
cd ola
ayize run                # corre o entrypoint do Ayize.toml
ayize check              # análise estática de src/ e tests/ (nomes, tipos, imports)
ayize lint               # o mesmo, com um diagnóstico por linha
ayize test               # corre os testes de src/ e tests/
ayize bench              # corre as funções fn bench_*() (mede o tempo por iteração)
ayize doc                # gera a referência da API (markdown + HTML)
ayize build              # → ./build/ola (executável self-contained)
ayize install            # → ~/.ayize/bin/ola (estilo go install)
```

Depois de instalar, segue o [tour da linguagem](GETTING-STARTED.md) para um
arranque guiado (cada exemplo corre).

Para criar e usar **módulos próprios** (`ayize new --lib`, `ayize add` local ou
git, `ayize update`/`tree`/`publish`, `Ayize.lock`), ver [`PACKAGES.md`](PACKAGES.md).
Para a referência da linguagem e dos módulos *builtin*, ver
[`LANGUAGE.md`](LANGUAGE.md) e [`MODULES.md`](MODULES.md).

---

## 6. Extensão do VSCode

A extensão (em `tools/vscode-extension/`) dá *syntax highlighting* (TextMate),
*snippets* e diagnósticos/autocomplete via o *language server* `ayize-lsp`.

### Pré-requisito
Garante que o `ayize-lsp` está no `PATH` (passo 3). Se estiver noutro sítio,
configura o caminho em **Settings → `ayize.lsp.path`**.

### Opção A — instalar a partir de um `.vsix` (recomendado)

```bash
cd tools/vscode-extension
npm install
npm run compile
npm install -g @vscode/vsce
vsce package                     # gera ayize-<versão>.vsix
code --install-extension ayize-*.vsix
```

### Opção B — modo de desenvolvimento

```bash
cd tools/vscode-extension
npm install
npm run compile
code .                           # depois carrega F5 → abre uma janela com a extensão
```

### Opção C — *symlink* manual

```bash
cd tools/vscode-extension && npm install && npm run compile
ln -s "$PWD" ~/.vscode/extensions/ayize-lang
# reinicia o VSCode
```

### Verificar
Abre qualquer `.az`: o código fica colorido, os *snippets* (`fn`, `match`, …)
aparecem, e os erros surgem sublinhados (via `ayize-lsp`). Se não houver
diagnósticos, confirma que `ayize-lsp` corre no terminal e revê `ayize.lsp.path`.

---

Ver também: [`PACKAGES.md`](PACKAGES.md) · [`MODULES.md`](MODULES.md) ·
[`LANGUAGE.md`](LANGUAGE.md) · [`ARCHITECTURE.md`](ARCHITECTURE.md).
