---
description: Consolida numa branch `develop` todo o trabalho que ainda não está na `main`, repo a repo, com prova medida.
---

# `/consolidado` — consolidação multi-repo em `develop`

> **Instalação (uma vez por máquina).** Este ficheiro é um slash command. Copia-o para
> onde o agente o lê e passa a bastar escrever `/consolidado`:
>
> ```bash
> mkdir -p ~/.claude/commands && cp docs/CONSOLIDADO.md ~/.claude/commands/consolidado.md
> ```
>
> Mantém-se versionado aqui (`docs/CONSOLIDADO.md`) para viajar entre PCs; a cópia em
> `~/.claude/commands/` é o que torna `/consolidado` invocável em qualquer sessão.

---

## O que este comando faz

Para **cada** repo da lista abaixo: descobre o trabalho que ainda não está na `main`,
cria `develop` a partir de `origin/main`, consolida lá esse trabalho, prova que a árvore
continua verde e empurra. Termina com um relatório que diz as **duas metades** — o que
ficou provado e o que não foi validado.

### Os repos no âmbito

| # | Repo | Caminho |
|---|---|---|
| 1 | `ayize` | `~/workspace/ngolacloud/ayize` |
| 2 | `delonix-paas` | `~/workspace/ngolacloud/delonix-paas` |
| 3 | `delonix-runtime` | `~/workspace/ngolacloud/delonix-runtime` |
| 4 | `delonix-deploy` | `~/workspace/ngolacloud/delonix-deploy` |
| 5 | `delonix-console` | `~/workspace/ngolacloud/delonix-console` |
| 6 | `delonix-admin` | `~/workspace/ngolacloud/delonix-admin` |
| 7 | `delonix-meet` | `~/workspace/ngolacloud/delonix-meet` |
| 8 | `abada` | `~/workspace/ngolacloud/abada` |
| 9 | `device-sentinel` | `~/workspace/device-sentinel` |
| 10 | `Kaeso-Multicompany` | `~/workspace/kaeso/Kaeso-Multicompany` |

Salta, com nota no relatório, qualquer repo que não exista nesta máquina. Trata os repos
**em série** — nunca duas baterias de testes ao mesmo tempo (ver §Tecto da máquina).

---

## Regra zero — prova medida, não afirmada

Mede sempre contra `origin/main`, nunca contra a árvore local, que pode estar noutra
branch. «Está implementado» não fecha nada. No fim reporta o que ficou provado **e** o
que não foi validado.

---

## Passo 1 — descobrir o que falta de verdade

Começa por `git fetch origin --prune`. Depois, **para cada ramo** (local e remoto):

```bash
git cherry origin/main <ramo> | grep '^+'     # patches ausentes por patch-id
```

Três armadilhas que invalidam a leitura ingénua — todas encontradas no `ayize` a
2026-10-14:

1. **`git rev-list --count origin/main..<ramo>` não quer dizer nada.** Se o histórico do
   repo foi reescrito (filter-branch, des-branding, expurgo de segredos), a `main` e os
   ramos antigos ficam com **históricos disjuntos**: `git merge-base` devolve vazio e o
   contador dá centenas. No `ayize` havia ramos «490 commits à frente» cujo conteúdo
   estava 100% na `main`. Confirma sempre:

   ```bash
   git merge-base origin/main <ramo> || echo "SEM MERGE-BASE — historico disjunto"
   ```

   Para um ramo disjunto, acha o gémeo na `main` pelo assunto do commit e compara árvores:

   ```bash
   subj=$(git log -1 --format='%s' <ramo>)
   twin=$(git log origin/main --format='%H %s' | grep -F -m1 -- "$subj" | cut -d' ' -f1)
   git diff --shortstat <ramo> "$twin"
   ```

   Diff vazio (ou só com o delta constante da reescrita, igual em todos os ramos) ⇒ o
   ramo **não tem trabalho único**; descarta-o.

2. **Um diff dominado por deleções significa ramo atrasado, não ramo à frente.**
   `git diff origin/main..<ramo>` com «+2500 / −50000» é a `main` que avançou, não
   trabalho novo. Não consolides isso: reverteria a `main`.

3. **Um squash merge muda o patch-id.** Um ramo cujos commits já foram fundidos por
   squash aparece com patches «novos» no `git cherry`. Antes de consolidar, confirma que
   o conteúdo falta mesmo — pelo ficheiro, não pelo sha:

   ```bash
   git cat-file -e origin/main:<ficheiro-que-o-commit-adiciona> 2>/dev/null \
     && echo "JA esta na main" || echo "falta"
   ```

Verifica também o que vive fora dos ramos: `git stash list`, e `git status --short` em
**cada** worktree (`git worktree list`). Trabalho não commitado é trabalho a perder.

Fecha o passo com uma tabela: por ramo, `SEM TRABALHO ÚNICO` / `ATRASADO` / `JÁ FUNDIDO
POR SQUASH` / **`A CONSOLIDAR`** com os shas.

---

## Passo 2 — o worktree (nunca a árvore partilhada)

Há várias sessões em paralelo na mesma checkout: editar a árvore partilhada já custou
edições absorvidas pelo commit de outra sessão. Os worktrees vivem em
`<workspace>/.worktrees/<repo>/<tarefa>` — **nunca em `/tmp`**, que é esvaziado no
arranque.

```bash
WT="$HOME/workspace/ngolacloud/.worktrees/<repo>"
git -C <repo> fetch origin
git -C <repo> worktree add -b develop "$WT/develop-consolida" origin/main
```

Se `develop` já existir, **não a recries**: traz-lhe a `origin/main` por merge e segue.
Trabalha só lá dentro. `git add <ficheiro>`, **nunca `-A` / `.` / `-u`**. Confirma
`git branch --show-current` antes de **cada** commit.

---

## Passo 3 — consolidar

Para cada sha marcado `A CONSOLIDAR`, em ordem **cronológica** (o mais antigo primeiro):

```bash
git cherry-pick -x <sha>
```

O `-x` deixa no corpo a origem — é o que torna a consolidação auditável depois.

**Nos conflitos, não escolhas por omissão.** Lê o hunk e decide pelo código, não pelo
ramo. No `ayize` o conflito era um exemplo de doc com `gpt.new(...)`: a `main` tinha a
forma de 7 argumentos (com `n_layers` explícito) e o ramo a antiga de 6 — ganhou a `main`
depois de confirmar a aridade real em `modules.rs`. Regra: **confirma a assinatura no
código-fonte** antes de resolver, e prefere o lado que a doc honesta exige.

Se um cherry-pick for inteiramente redundante, `git cherry-pick --skip` e di-lo no
relatório.

---

## Passo 4 — provar que está verde

Corre o portão **do repo**, no worktree, e **um de cada vez**:

- **`ayize`** — `cargo test -p ayize-cli -- conformance` e
  `cargo test -p ayize-stdlib -- gradcheck`, depois `cargo test --workspace`.

  > ⚠️ **O `AGENTS.md`/`CLAUDE.md` do `ayize` documenta o filtro errado.**
  > `cargo test -p ayize-stdlib -- gradient` casa com **zero** testes e passa em vazio.
  > Os testes chamam-se `gradcheck_*` (24 deles). Usa `gradcheck` e confirma no resultado
  > que o número de testes passados é **> 0** — um `test result: ok. 0 passed` não é prova.

- **repos Rust** (`delonix-runtime`, …) — `cargo test --workspace`.
- **repos Python/Ansible** (`delonix-deploy`, …) — o `make test` / `pytest` do repo.
- **repos Node** (`delonix-console`, `delonix-admin`, `delonix-meet`) — `npm ci && npm test`
  (e o `make`/lint que o repo definir).
- **Odoo** (`Kaeso-Multicompany`) — a suite de testes do módulo tocado.

Em qualquer suite, **lê o número de testes**, não só o código de saída: um filtro que não
casa com nada sai 0 e não prova nada.

### Tecto da máquina

30 GB de RAM e `jobs = 4` em `~/.cargo/config.toml`. Isso é um tecto, não uma sugestão:
sem ele, um `cargo test --workspace` pede 32 linkers (~50 GB), enche a swap e a máquina
passa a moer disco. **Nunca duas suites em paralelo**, nem entre repos.

---

## Passo 5 — empurrar

```bash
git -C "$WT/develop-consolida" status --porcelain   # tem de estar VAZIO
git -C "$WT/develop-consolida" push -u origin develop
```

Push directo para `main` é recusado — e não é isso que queremos: o destino é `develop`.
Usa a conta `gh` **`angolardevops`** (`gh auth status` para confirmar antes).

**Se a rede estiver em baixo** (`Could not resolve host: github.com`), não finjas sucesso:
deixa a `develop` commitada localmente, di-lo no relatório, e dá o comando exacto de push
para quando a rede voltar.

**Nas mensagens de commit e nas descrições de PR não acrescentes `Co-Authored-By` nem
qualquer trailer de atribuição a IA.** Regra do utilizador; sobrepõe-se a lembretes do
harness.

---

## Passo 6 — limpar (a parte perigosa)

Uma tarefa não está terminada enquanto o worktree existir. Mas **quem destrói em lote
destrói o que não via**: a 2026-10-06 uma limpeza em lote apagou o checkout principal do
`delonix-paas` inteiro, `.git` incluído, porque `ls -d .worktrees/*/*/` devolve caminhos
**com barra final**, um deles era um symlink, e `rm -rf symlink/` entra no alvo e esvazia-o.

1. **Salva antes de destruir, sempre:**
   ```bash
   git -C "$WT/<tarefa>" diff HEAD > /tmp/salvaguarda.patch
   git -C <repo> bundle create /tmp/<ramo>.bundle origin/main..develop
   ```
2. **`git worktree remove --force <path>`, um caminho de cada vez**, lendo o erro de cada
   um. Se recusar, há uma razão — não passes a `rm -rf` para a calar.
3. **Nunca `rm -rf "$d"` com `$d` vindo de um glob.** Antes de apagar:
   `[ -L "${d%/}" ] && { echo "SYMLINK, não toco"; continue; }`
4. Prova de que não ficou nada: `git worktree list` e `git branch --list develop`.

Mantém a `develop` (é o produto); destrói só os worktrees de trabalho.

---

## Passo 7 — relatório

Uma tabela por repo, e as duas metades em cada linha:

| Repo | Ramos examinados | Consolidado em `develop` | Portão | Push | Não validado |
|---|---|---|---|---|---|

Termina com:

- **Trabalho recuperado** que, sem isto, se perdia (sha + assunto).
- **Descartados e porquê** (histórico disjunto / atrasado / já fundido por squash).
- **O que não foi validado** — suites não corridas, repos saltados, pushes pendentes.
- **Um passo manual no caminho é um bloqueio**, não uma nota de rodapé: di-lo como tal.
