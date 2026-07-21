---
name: ayize-doc-sync
description: Synchronise ayize-lang/crates/ayize-cli/doc/index.html and dev.html with the current codebase — fix outdated API examples, add missing stdlib entries, update version numbers, and ensure all code examples are executable. Use after any language change, stdlib addition, or CLI command change.
---

# ayize-doc-sync — sincronizar documentação com o código

A documentação serve via `ayize serve doc` e `ayize serve dev` embebida no binário.
**O binário é a documentação.** Se o código mudou, o HTML tem de mudar na mesma PR.

## Princípio

> "Todo o código deve estar disponível na documentação." — filosofia do projecto

Um exemplo comentado é um BLOCKER. Uma API desactualizada é um BLOCKER.
Um módulo sem exemplo é um GAP (MAJOR).

## Protocolo — sincronização completa

### 1. Identificar o que mudou

```bash
git diff main...HEAD -- ayize-lang/crates/ | grep -E "^\\+" | grep -E "pub fn|pub struct|enum Value|gpt\\.new|TrainResult" | head -20
```

### 2. Checklist para doc/index.html

**API de módulos stdlib:**
```bash
# Para cada módulo modificado, verificar que a tabela de funções bate com o código:
grep -n "fn " ayize-lang/crates/ayize-stdlib/src/<modulo>.rs | grep "^pub" | head -20
# Comparar com a tabela HTML no módulo correspondente
```

**Assinaturas críticas (verificar sempre):**
- `gpt.new` → 7 params: `(vocab, d, block, hidden, heads, n_layers, seed)`
- `model.train(data:, epochs:, lr:)` → `TrainResult` → `.loss`, `.accuracy`, `.epochs`
- `model.generate(prompt_ids, max_tokens:, temperature:)` → `GenerationResult` → `.tokens`, `.length`
- `infer clf on input` (não `.predict()`)
- `train clf { … }` (não `.train(…)`)

**Exemplos comentados:** (BUG — fix imediato)
```bash
grep -n "// serve\.\|// deploy\." ayize-lang/crates/ayize-cli/doc/index.html
```

**Versão no footer e header:**
```bash
grep -n "linguagem v" ayize-lang/crates/ayize-cli/doc/index.html | head -3
```

**Keywords no syntax highlighter JS:**
```bash
grep -n "const KW" ayize-lang/crates/ayize-cli/doc/index.html
# Deve incluir: struct|impl|model|graph|dataset|checkpoint|reflect
```

**Módulos na sidebar sem link:**
```bash
grep -o 'href="#[^"]*"' ayize-lang/crates/ayize-cli/doc/index.html | sort -u
```

### 3. Checklist para doc/dev.html

**Snippets Rust actualizados:**
```bash
# Para cada crate com mudanças, verificar que os snippets batem com o código real
grep -A5 "pub struct Sched" ayize-lang/crates/ayize-interp/src/sched.rs
# Comparar com o bloco <pre><code class="rs"> correspondente no dev.html
```

**Painéis .az actualizados:**
```bash
# Os painéis .az devem usar a API v0.3
grep -n 'class="az"' ayize-lang/crates/ayize-cli/doc/dev.html | head -10
```

### 4. Verificar que os exemplos são executáveis

Para cada exemplo na doc que pretende ser executável:
```bash
# Extrair o exemplo e correr
ayize run <exemplo-extraído>.az
# A saída deve bater com o comentário // → ...
```

### 5. Verificar serve após mudança

```bash
ayize serve doc --port 8099 &
sleep 0.5
curl -s http://127.0.0.1:8099/ | grep -c "ayize serve doc"
kill %1
```

### 6. Relatório de sincronização

```
Ficheiros de doc actualizados:
  doc/index.html: <lista de secções]
  doc/dev.html: <lista de secções>

Erros corrigidos:
  - <tipo>: <descrição> (<antes> → <depois>)

Exemplos verificados como executáveis: <N>
Versão: linguagem v0.3, binário 0.43.0
Filtro Raschka (doc honesta): PASS
```

## Padrões de dessincronia mais comuns

| Padrão | Onde detectar | Como corrigir |
|---|---|---|
| API de 6 params vs 7 | `gpt.new` em exemplos | Adicionar `n_layers` e corrigir as chamadas |
| `r["last"]` em vez de `r.loss` | Exemplos de treino | Actualizar para `TrainResult` |
| `modelo` indefinido | `rag` e `agent` examples | Adicionar `let modelo = gpt.model(…).generator()` |
| Keywords v0.3 sem highlight | regex JS `const KW` | Adicionar ao alternation |
| Exemplo comentado | `serve`, `deploy` sections | Descomentar + criar modelo mínimo |
| Versão errada no footer | `footer` tag | Actualizar `linguagem v0.X` |
| Módulo novo sem sidebar link | `<aside>` | Adicionar `<a href="#modulo">` |
| Módulo novo sem tabela | `<section>` do módulo | Criar tabela + exemplo |
