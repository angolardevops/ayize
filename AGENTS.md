# Ayize — harness de desenvolvimento para os agentes

> **Ficheiro de referência primário.** agentes de IA lê este ficheiro em cada sessão.
> Os outros AIs têm os seus equivalentes (`GEMINI.md`, `.github/copilot-instructions.md`,
> `.cursor/rules/ayize.mdc`) que derivam daqui.

---

## O que é a Ayize

A **Ayize** é uma linguagem de programação de propósito geral, escrita em Rust, pensada de raiz para
a era dos modelos de linguagem. O repositório tem duas camadas:

| Camada | Local | O que é |
|---|---|---|
| **Linguagem** | `ayize-lang/` | o interpretador, compilador, stdlib, CLI — o produto |
| **Tutor** | `partes/`, `index.html` | o curso interactivo que ensina Rust construindo a Ayize |

O binário é `~/.ayize/bin/ayize`. A documentação serve-se com `ayize serve doc` (linguagem) e
`ayize serve dev` (internals Rust, com `--az` para painéis .az lado a lado).

---

## A filosofia — os 6 princípios

Cada princípio tem um revisor responsável. Antes de alterar qualquer coisa, pergunta:
**"Os 6 revisores aprovariam isto?"**

| # | Princípio | Revisor | Lente |
|---|---|---|---|
| 1 | **Simplicity** — poucos primitivos ortogonais que compõem | Rob Pike | CSP, `|>`, `set`, surface da linguagem |
| 2 | **Readability** — uma forma óbvia; erros claros com causa raiz | Guido van Rossum | ergonomia, REPL, mensagens de erro `E0xxx` |
| 3 | **Safety** — erros como valores; sem falha silenciosa; sem UB | Graydon Hoare | eval, scheduler, parsers não-confiados, typeck |
| 4 | **Data ergonomics** — batch > loops; APIs encadeáveis; interop | Wes McKinney | Frame, linalg n-d, json/csv/parquet/Arrow |
| 5 | **Numeric core** — arrays n-d de 1ª classe; broadcasting; kernels | Jim Hugunin | Tensor, `@`, autograd, GGUF dequant, LoRA |
| 6 | **ML correctness** — math certa; reprodutível; scope honesto | Sebastian Raschka | GPT, autograd, treino, doc honesta |

---

## Mapa da codebase

```
ayize-lang/
├── crates/
│   ├── ayize-lexer/      Token + Span (logos)
│   ├── ayize-parser/     AST: Expr/Stmt/Block (Pratt + recursive descent)
│   ├── ayize-sema/       resolução de nomes, retornos, contratos, dead code
│   ├── ayize-typeck/     inferência de tipos + shape-check de tensores
│   ├── ayize-interp/     motor de bytecode (vm/) + CSP scheduler (sched.rs, conc.rs)
│   │   └── modules.rs    ponte stdlib→Value (~7 kloc — MAIOR ficheiro)
│   ├── ayize-stdlib/     stdlib de IA e utilitários (~45 módulos)
│   │   └── autograd.rs   reverse-mode autograd (gradient-checked)
│   ├── ayize-decimal/    o número de base 10: contas exactas e arredondamento (AEP-0074)
│   ├── ayize-hal/        trait Device + CpuDevice + wgpu + CUDA
│   ├── ayize-target/     os alvos: triple, CPU base, funcionalidades em falta (AEP-0034)
│   ├── ayize-ffi/        chamadas a bibliotecas C: autorização, dlopen, ABI (AEP-0037)
│   ├── ayize-compiler/   MIR tipada + lowering AST→MIR + LLVM JIT/AOT
│   ├── ayize-driver/     orquestra os passes (lex→parse→sema→interp/compile)
│   ├── ayize-lsp/        Language Server (VSCode / Antigravity IDE)
│   ├── ayize-rt/         runtime nativo (AOT) — ABI C
│   ├── ayize-rt-std/     ponte stdlib no runtime nativo
│   └── ayize-cli/        toolchain: run/repl/fmt/test/serve/completions
│       └── doc/
│           ├── index.html  docs da linguagem (ayize serve doc): uma <section class="page"> por página
│           ├── dev.html    internals Rust (ayize serve dev)
│           ├── doc.css, doc.js  estilo e navegação, comuns às duas ({{VERSION}} é preenchido ao servir)
│           ├── search.js   pesquisa em texto integral, sem DOM (search.test.js corre com node --test)
│           └── en/         inglês: ui.tsv (menus) e pages.html (texto das páginas; o código vem de index.html)
├── tools/release/          runtimes do `build --target`: construir, assinar e provar em cada alvo (AEP-0034)
├── conformance/           *.az + *.out — fonte de verdade dos testes
└── tools/vscode-extension/ extensão VSCode/Antigravity (VSIX)
```

---

## Invariantes — NUNCA quebrar

1. **Erros como valores** — `Result(bool, Rc<Value>)` em Rust; `?` em .az. Nunca pânico, nunca silêncio.
2. **Determinismo** — seed explícita, round-robin no scheduler, ordem de inserção nos mapas.
3. **Conformance suite** — `cargo test -p ayize-cli -- conformance` tem de passar sem regressões.
4. **Gradient checking** — `cargo test -p ayize-stdlib -- gradcheck` tem de passar (math correcta).
   O filtro é `gradcheck`, não `gradient`: os testes chamam-se `gradcheck_*` (31 a 2026-12-31)
   e `-- gradient` casa com **zero** testes, saindo `ok. 0 passed` — um falso-verde. Confirma
   sempre que o número de testes passados é > 0.
5. **Doc honesta** — o que a doc diz deve ser o que o código faz. Overclaiming é um BLOCKER (Raschka).
6. **Serve doc em sincronia** — qualquer mudança na linguagem actualiza `doc/index.html` **na mesma PR**.
7. **Zero dependências externas** para o utilizador final — o binário é self-contained.

---

## Tarefas comuns — receitas rápidas

### Corrigir um bug
```bash
# 1. Identificar o ficheiro (sched.rs, eval.rs, modules.rs, …)
cargo test -p ayize-cli -- conformance  # baseline
# 2. Corrigir (seguindo os princípios Graydon: erros explícitos, sem pânico)
# 3. Adicionar/actualizar o .out em conformance/ se o comportamento muda
# 4. Actualizar doc/index.html se a superfície da linguagem muda
cargo test --workspace                  # verde
cargo clippy --workspace --all-targets -- -D warnings   # como na CI
```
→ usar a skill `/ayize-fix`

### Adicionar um módulo stdlib
```bash
# 1. Criar crates/ayize-stdlib/src/<modulo>.rs
# 2. Registar em crates/ayize-interp/src/modules.rs (padrão make_<modulo>), com a assinatura em
#    crates/ayize-parser/src/stdlib/*.azi (@pure ou @impure)
# 3. Adicionar entrada em doc/index.html (secção stdlib)
# 4. Criar conformance/<n>-<modulo>.az + .out
cargo test --workspace
```
→ usar a skill `/ayize-stdlib-add`

### Fazer release
```bash
cd ayize-lang                      # o workspace Cargo está aqui, não na raiz do repo
tools/release/install-native.sh    # ayize + ayize-lsp com o LLVM estático (feature jit) em
                                   # ~/.ayize/bin, e as staticlibs do runtime em
                                   # ~/.ayize/lib/<triple>/ (AEP-0034); acaba com `ayize doctor`.
                                   # Features extra: AYIZE_FEATURES="gpu" (wgpu/Metal) ou gpu-cuda
# bump version em tools/vscode-extension/package.json
cd tools/vscode-extension && npm ci && npm run compile
npx @vscode/vsce package           # SEM --no-dependencies: o extension.js importa o
                                   # vscode-languageclient em runtime; sem node_modules no
                                   # VSIX a extensão falha ao activar
code --install-extension ayize-X.X.X.vsix --force
# Antigravity IDE (Linux): ~/.local/share/antigravity-ide/bin/antigravity-ide --install-extension ayize-X.X.X.vsix --force
# macOS: a app Antigravity 2.42 (com.google.antigravity) não traz CLI de extensões nem pasta
# extensions/ — não há onde instalar o VSIX (verificado a 2026-12-21).
```
→ usar a skill `/ayize-release`

### Sincronizar documentação
```bash
# Após qualquer mudança na linguagem ou stdlib:
# 1. Actualizar doc/index.html (secção relevante + exemplo executável)
# 2. Verificar que dev.html ainda está correcto (se mudou Rust interno)
# 3. ayize serve doc   → ver no browser
# 4. ayize serve dev --az → ver os painéis .az
```
→ usar a skill `/ayize-doc-sync`

### Code review panel
```bash
git diff main...HEAD  # ver o diff
```
→ usar a skill `/ayize-code-review` (despacha os 6 revisores em paralelo)

---

## Registo de agentes

Os agentes e as skills estão em `.claude/`, que fica na máquina e não vai para o repositório (`.gitignore`). Noutra máquina,
seguem-se as receitas acima.

| Agente | Tipo | Quando usar |
|---|---|---|
| `ayize-pike` | revisor | concorrência CSP, surface da linguagem, formatter |
| `ayize-guido` | revisor | ergonomia, REPL, mensagens de erro |
| `ayize-graydon` | revisor | segurança, correctness, scheduler, parsers |
| `ayize-mckinney` | revisor | Frame, linalg, interop de dados |
| `ayize-hugunin` | revisor | Tensor, `@`, autograd numerics, GGUF |
| `ayize-raschka` | revisor | GPT, treino, LoRA, doc honesta |
| `ayize-architect` | decisor | decisões arquitecturais, trade-offs de design |
| `ayize-teacher` | escritor | partes do tutor, exemplos didácticos |

---

## Registo de skills

| Skill | Quando usar |
|---|---|
| `/ayize-code-review` | review de diff/subsistema/release com os 6 revisores |
| `/ayize-fix` | corrigir bug seguindo os princípios (Graydon-first) |
| `/ayize-stdlib-add` | adicionar novo módulo à stdlib |
| `/ayize-test` | escrever/correr testes de conformance |
| `/ayize-doc-sync` | sincronizar doc/index.html e dev.html com o código |
| `/ayize-release` | pipeline completo: build → install → VSIX → IDEs |

---

## Estilo de código

### Rust (crates/)
- Erros como `Result<T, String>` ou `Result<T, ayize_stdlib::error::AyError>` — sem `unwrap()` em produção.
- Sem `unsafe` sem comentário justificativo.
- Comentários de módulo (`//!`) explicam o PORQUÊ, não o COMO.
- Lifetime explícita só quando necessária.
- `clippy::all` tem de passar.

### Ayize (.az)
- Funções com nome, métodos e campos de `struct` têm todos os tipos escritos (`E0626`); `ayize fix` ajuda.
- Segue a gramática actual: `let`, `fn`, `type`, `contract`, `enum`, `struct`, `impl`.
- Named args para construtores com ≥3 parâmetros.
- Expressões AI-native (`train`, `infer`, `embed`) em vez de chamadas de método.
- Erros sempre desempacotados com `?` ou `unwrap_or`.

### HTML (doc/)
- Toda a mudança de API → exemplo executável no HTML.
- Exemplos comentados = blocker (fix #10 do panel review).
- Todos os exemplos de `doc/index.html` correm em `cargo test -p ayize-cli --test doc_examples`. Um
  bloco que não possa correr diz porquê em `data-nota="…"`. Com `data-doc="corre|avisa|falha|testa|reprova"`,
  o `<pre class="out">` seguinte é comparado com a saída real; se a mudança for de propósito,
  `AYIZE_DOC_BLESS=1` reescreve-o (revê o diff: o texto à volta pode ter de mudar).
- Uma função, método ou código de erro novo sem documentação faz falhar `cargo test -p ayize-cli --test
  doc_coverage`. Com `AYIZE_DOC_BLESS=1`, o mesmo teste reescreve `docs/DOC-COVERAGE.md`. A lista
  `tests/por-documentar.txt` só encolhe: não lhe acrescentes nada.
- Um texto novo num menu de `doc/index.html` precisa de tradução em `doc/en/ui.tsv`. Mudar uma página já traduzida
  obriga a rever `doc/en/pages.html`: depois de a rever, esvazia o `data-src` dela e corre
  `AYIZE_DOC_BLESS=1 cargo test -p ayize-cli doc_i18n`. O código dos exemplos escreve-se em inglês. Um esquema
  (`data-file="esquema"`) é explicação: tem versão própria em cada idioma.
- `// => valor` no fim de uma linha promete o que ela escreve, e o mesmo teste confere-o. Um comentário
  normal (`// …`) explica; não o uses para mostrar um resultado.
- Cada página tem um papel, e só um: **Fundamentos** (o conceito e o porquê, antes do código; o
  desenho só se justifica com o que está num LE/ADR/AEP), **Aprender** (lições com exercício), **Receitas** (tarefas),
  **Guia** (explicação por tema), **Biblioteca** (assinaturas) e **Referência** (regras exactas).
- Keywords v0.3+ no regex do syntax highlighter.

---

## Contexto de versão (2026-12-31)

- **Linguagem:** v0.3 · **Binário:** 0.54.0 (a 0.55.0 está por publicar) · **VSIX:** 0.2.13
- **Plano em vigor:** [`docs/PLANO.md`](docs/PLANO.md). É o único. Lê-o antes de começar trabalho novo.
- **Estado dos AEPs:** [`docs/aep/README.md`](docs/aep/README.md); **decisões:** [`docs/adr/`](docs/adr/README.md) e
  [`docs/language-engineering/adr/`](docs/language-engineering/adr/README.md)
- **A seguir:** a F4 da tipagem estática (AEP-0043), refeita no ramo `feat/tipagem-f4-develop`; falta juntá-la à `develop`
- **Keywords v0.3:** `struct`, `impl`, `model`, `@annotations`. `graph`, `dataset` e `checkpoint` ainda se lêem, com aviso
- **Sem utilizadores ainda:** uma quebra entra já, sem edição de transição (AEP-0043), e escreve-se no `CHANGELOG` com **Muda:**

## Ramos e integração

- O trabalho junta-se na `develop`. A `main` segue-a por *fast-forward*.
- `push`, *merge* no GitHub, *tags* e publicar só com ordem expressa do mantenedor.
- Cada fase nova de um AEP espera por aprovação.
- **Nunca corras `cargo fmt`:** o repositório não o segue, e reformata cerca de 250 ficheiros.
- Mensagens de commit em português, no formato `feat(área): …`; uma quebra leva `!`.
