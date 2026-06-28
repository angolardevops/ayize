---
name: ayize-stdlib-add
description: Add a new stdlib module to Ayize — creates the Rust implementation, registers it in modules.rs, adds the doc section in index.html, and adds conformance tests. Follows the batteries-included philosophy (Guido) with correct error handling (Graydon) and ergonomic API (McKinney/Pike).
---

# ayize-stdlib-add — adicionar um módulo à stdlib

Segue o princípio **batteries-included** (Guido): um novo módulo deve fazer uma coisa bem, com
uma API que seja óbvia ao primeiro uso. Não adicionar overlapping com módulos existentes (Pike).

## Protocolo

### 1. Verificar que não existe já
```bash
grep -r "<nome-modulo>" ayize-lang/crates/ayize-interp/src/modules.rs | head -5
grep -r "<nome-modulo>" ayize-lang/crates/ayize-stdlib/src/ | head -5
```
Se existe → usar `/ayize-fix` ou `/ayize-architect` em vez disto.

### 2. Criar a implementação Rust

**Ficheiro:** `ayize-lang/crates/ayize-stdlib/src/<modulo>.rs`

```rust
//! Módulo `<modulo>` — <uma frase: o que faz e porquê>.
//!
//! Todos os erros são `Result<Value, String>` — nunca pânico.

use crate::value::Value;
use std::rc::Rc;

/// <função principal>
pub fn <funcao>(args: &[Value]) -> Result<Value, String> {
    // 1. Extrair argumentos com mensagens de erro informativas
    let x = args.get(0)
        .and_then(|v| v.as_int())
        .ok_or("<modulo>.<funcao>: arg 0 deve ser int")?;

    // 2. Implementar a lógica
    let resultado = /* ... */;

    // 3. Devolver como Value
    Ok(Value::/* tipo */(resultado))
}
```

**Checklist Rust:**
- [ ] Todos os erros são `Result<T, String>` com `?`
- [ ] Sem `unwrap()` / `expect()` / `panic!()`
- [ ] `clippy::all` passa
- [ ] `//!` de módulo explica o PORQUÊ

### 3. Registar em modules.rs

**Ficheiro:** `ayize-lang/crates/ayize-interp/src/modules.rs`

```rust
// Adicionar a função make_<modulo>():
pub fn make_<modulo>() -> Value {
    let mut items: HashMap<String, Value> = HashMap::new();

    items.insert("<funcao>".into(), Value::NativeFn(|args| {
        ayize_stdlib::<modulo>::<funcao>(args)
    }));

    // … mais funções

    Value::Module {
        name: Rc::new("<modulo>".into()),
        items: Rc::new(items),
    }
}

// No fn load_modules():
modules.insert("<modulo>".into(), make_<modulo>());
```

### 4. Adicionar à documentação (doc/index.html)

Template para a secção do módulo:

```html
<!-- ───── <modulo> ───── -->
<h3 id="<modulo>" class="mod-h"><modulo> <span class="badge [util|IA]">[util|IA]</span></h3>
<p><Uma frase descritiva. Referências ao que usa internamente.></p>
<table>
  <tr><th>Função</th><th>Assinatura</th><th>Descrição</th></tr>
  <tr><td><code><modulo>.<funcao></code></td><td><code>(<args>) → <tipo></code></td><td><descrição></td></tr>
</table>
<pre><code>import <modulo>

fn main() {
    // exemplo EXECUTÁVEL e CORRECTO (testar antes de commitar)
    print(<modulo>.<funcao>(<args>))   // → <saída esperada>
}</code></pre>
```

Adicionar também ao sidebar:
```html
<a href="#<modulo>"><modulo></a>
```

### 5. Criar testes de conformance

**Ficheiro:** `ayize-lang/conformance/NN-<modulo>.az`
```ayize
import <modulo>

fn main() {
    print(<modulo>.<funcao>(<args>))
}
```

**Ficheiro:** `ayize-lang/conformance/NN-<modulo>.out`
```
<saída esperada exacta>
```

### 6. Verificar tudo

```bash
cargo test --workspace 2>&1 | grep -E "FAILED|passed|error"
cargo test -p ayize-cli -- conformance 2>&1 | tail -10
ayize run ayize-lang/conformance/NN-<modulo>.az   # saída manual
```

### 7. Relatório

```
Módulo: <nome>
Funções: <lista>
Badge: util | IA
Dependências externas: nenhuma | <lista>
Conformance: NN-<modulo>.az + .out
Doc: doc/index.html #<modulo> + sidebar
Filtro dos 6:
  Pike: [ortogonal com existentes? sem overlapping?]
  Guido: [API óbvia? um só caminho?]
  Graydon: [sem unwrap? erros informativos?]
  McKinney: [se data: batch-first? encadeável?]
  Hugunin: [se numérico: shapes correctos?]
  Raschka: [se ML: math verificada?]
```
