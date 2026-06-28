---
name: ayize-fix
description: Fix a bug in the Ayize codebase following the 6-reviewer philosophy — Graydon-first (errors as values, no silent failure), then Pike (don't add complexity), then Guido (keep it readable). Runs the conformance suite before and after. Use when there is a specific bug to fix in the interpreter, stdlib, scheduler, compiler, or documentation.
---

# ayize-fix — corrigir bugs na Ayize

Segue o protocolo **Graydon-first**: a correcção tem de ser mais segura do que o código que substitui.
Nunca troca um bug por um `unwrap()` ou por um silêncio.

## Protocolo

### 1. Baseline
```bash
cargo test -p ayize-cli -- conformance 2>&1 | tail -5
cargo test -p ayize-stdlib -- gradient 2>&1 | tail -3
```
Guarda a saída — é o teu baseline para não regredir.

### 2. Localizar o bug
- Ler o ficheiro onde o bug ocorre **completamente** antes de editar.
- Usar `grep` para encontrar padrões relacionados na codebase.
- Identificar todos os locais onde o mesmo padrão pode existir (não corrijas só um).

### 3. Critérios de uma boa correcção (filtro dos 6)

| Revisor | Check |
|---|---|
| **Graydon** | A correcção usa `Result<T, E>`? Não tem `unwrap()` novo? Não introduz novo pânico possível? O erro aponta à causa raiz? |
| **Pike** | A correcção não adiciona complexidade desnecessária? Não duplica um mecanismo que já existe? |
| **Guido** | O código corrigido é mais legível do que antes? A mensagem de erro (se mudou) é mais clara? |
| **McKinney/Hugunin** | Se é data/numérico: o comportamento de batch/shape está correcto? |
| **Raschka** | Se é ML: a math continua correcta? O gradient check ainda passa? |

### 4. Actualizar a conformance suite
Se o bug causava saída errada:
```bash
# Verificar o .out esperado
cat conformance/NN-tema.out
# Corrigir o .out se o comportamento correcto é diferente
# (NUNCA silenciar um teste que deve falhar)
```

### 5. Actualizar a documentação
Se o bug estava na documentação (`doc/index.html`):
- Corrigir o exemplo (nunca comentar — um exemplo comentado é um blocker)
- Verificar que o exemplo é executável: `ayize run exemplo.az`

### 6. Verificar
```bash
cargo test --workspace 2>&1 | grep -E "^error|FAILED|passed|test result"
```

### 7. Relatório da correcção
```
Bug: <descrição do bug>
Localização: <ficheiro:linha>
Causa raiz: <o que estava errado>
Correcção: <o que foi mudado e porquê>
Regressões: <nenhuma / lista>
Filtro dos 6: <PASS / FAIL por revisor>
```

## Padrões de bug comuns na Ayize

| Padrão | Onde procurar | Correcção típica |
|---|---|---|
| `unwrap()` em stdlib | `ayize-stdlib/src/*.rs` | Converter para `Result<T, String>` + `?` |
| Exemplo comentado na doc | `doc/index.html` | Descomentar + testar |
| API desactualizada (6→7 params, r["last"]→r.loss) | `partes/*.html`, `doc/*.html` | Actualizar para v0.3 |
| Missing keyword no highlighter | `doc/*.html` (regex `KW`) | Adicionar ao regex JS |
| Variável indefinida em exemplo | `doc/index.html` (rag, agent) | Criar o objecto antes de usar |
| Deadlock no scheduler | `sched.rs` / `conc.rs` | Verificar a ordem de lock; usar `FinishGuard` |
