# Padrões Rust para desenvolvimento da Ayize

> Referência de padrões recorrentes na codebase. Qualquer AI que adicione código
> à Ayize deve seguir estes padrões — são o "idioma da casa".

---

## Padrão 1 — Função de stdlib (NativeFn)

Toda a função de stdlib que pode falhar é um `Value::NativeFn`:

```rust
// Em ayize-interp/src/modules.rs — padrão de registo
items.insert("parse_int".into(), Value::NativeFn(|args| {
    // 1. Extrair argumentos com mensagem informativa
    let s = args.get(0)
        .and_then(|v| v.as_str())
        .ok_or("modulo.parse_int: arg 0 deve ser string")?;

    // 2. Lógica com propagação de erro
    let n: i64 = s.parse()
        .map_err(|e| format!("modulo.parse_int: '{s}' não é inteiro: {e}"))?;

    // 3. Devolver como Value::Result(true, …) se falível para o utilizador .az
    //    ou directamente como Value se infalível
    Ok(Value::Int(n))
}));
```

**Regras:**
- `args.get(N).and_then(|v| v.as_TYPE())` — extracção segura com `?`
- Mensagem de erro: `"modulo.funcao: descrição do problema"`
- Sem `unwrap()`, sem `expect()`, sem `panic!()`

---

## Padrão 2 — Objecto opaco (Value::Object)

Para tipos Rust que não mapeiam directamente para um `Value` básico:

```rust
// Criar um objecto opaco
Ok(Value::Object {
    type_name: Rc::new("Tensor".into()),
    data: Rc::new(tensor),   // qualquer T: Any + 'static
})

// Aceder numa função de método (modules.rs call_method)
pub fn call_method(type_name: &str, method: &str,
                   obj: &dyn Any, args: &[Value]) -> Result<Value, String> {
    match (type_name, method) {
        ("Tensor", "shape") => {
            let t = obj.downcast_ref::<Tensor>()
                .ok_or("Tensor.shape: tipo interno errado")?;
            Ok(Value::List(Rc::new(RefCell::new(
                t.shape.iter().map(|&n| Value::Int(n as i64)).collect()
            ))))
        }
        _ => Err(format!("método {type_name}.{method} desconhecido")),
    }
}
```

---

## Padrão 3 — Canal CSP (scheduler)

Para operações que envolvem canais ou concorrência:

```rust
// Em eval.rs — enviar num canal
Expr::Send { chan, val } => {
    let ch_id = match self.eval(chan)? {
        Value::Channel(id) => id,
        other => return Err(format!("send: esperava canal, obteve {}", type_name(&other))),
    };
    let owned = to_owned(&val_evaluated)
        .ok_or("send: uma closure não atravessa canais — E0571")?;
    self.ctx.send(ch_id, owned);
    Ok(Value::Nil)
}
```

**Regra:** só `OwnedValue` atravessa canais. Converter com `crossing::Crossing`: `copy`, e `commit` depois de o
envio resultar. Se falhar → E0571.

---

## Padrão 4 — Result como valor .az

```rust
// Devolver Ok ao código .az
Ok(Value::Result(true, Rc::new(Value::Int(42))))    // Ok(42)

// Devolver Err ao código .az
Ok(Value::Result(false, Rc::new(Value::Str(Rc::new("ficheiro não existe".into())))))  // Err("…")

// O eval do operador ? desempacota:
// Value::Result(true, v)  → devolve *v à expressão
// Value::Result(false, e) → propaga Err(e) para o chamador
```

---

## Padrão 5 — Autograd (Var)

Para novas operações diferenciáveis:

```rust
// em autograd.rs
pub fn relu(x: &Var) -> Var {
    let xv = x.value();
    // forward: max(0, x)
    let out = Tensor {
        shape: xv.shape.clone(),
        data: xv.data.iter().map(|&v| v.max(0.0)).collect(),
    };
    let x2 = x.clone();
    Var(Rc::new(RefCell::new(Node {
        value: RefCell::new(Some(out.clone())),
        shape: out.shape.clone(),
        grad: None,
        parents: vec![x.clone()],
        // backward: grad_relu = grad_out * (x > 0)
        backward: Box::new(move |grad_out| {
            let xv = x2.value();
            let g: Vec<f64> = grad_out.data.iter().zip(&xv.data)
                .map(|(&g, &v)| if v > 0.0 { g } else { 0.0 })
                .collect();
            x2.accum_grad(Tensor { shape: xv.shape.clone(), data: g });
        }),
    })))
}
```

**Regra:** sempre incluir um teste de gradient checking após adicionar uma op.

---

## Padrão 6 — MIR Lowering

Para adicionar um novo nó AST ao lowering MIR:

```rust
// em ayize-compiler/src/lower.rs
Expr::NovaConstrução { campo } => {
    // 1. Baixar os sub-expressões
    let v = self.lower_expr(campo)?;

    // 2. Determinar o tipo MIR
    let ty = self.ty_of(&v);
    if ty.is_unsupported() {
        // fallback ao interpretador — não compilar
        return Ok(self.emit(Inst::Dynamic(/* … */), Ty::Dynamic));
    }

    // 3. Emitir a instrução MIR
    Ok(self.emit(Inst::NovaInst { v, ty: ty.clone() }, ty))
}
```

**Regra:** `Ty::Unsupported` → fallback ao interpretador (nunca erro). `Ty::Dynamic` → compilável mas boxado.

---

## Padrão 7 — HAL Device

Para adicionar um novo kernel ao HAL:

```rust
// Em ayize-hal/src/lib.rs — adicionar ao trait Device
pub trait Device: Send + Sync {
    fn name(&self) -> &str;
    fn add(&self, a: &[f32], b: &[f32]) -> Vec<f32>;
    fn matmul(&self, a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Vec<f32>;
    // Novo kernel:
    fn softmax(&self, x: &[f32], rows: usize, cols: usize) -> Vec<f32>;
}

// Implementar em CpuDevice (obrigatório — baseline sempre disponível)
impl Device for CpuDevice {
    fn softmax(&self, x: &[f32], rows: usize, cols: usize) -> Vec<f32> {
        // implementação escalar correcta (depois optimiza com SIMD/GPU)
        // …
    }
}

// Implementar em WgpuDevice e CudaDevice (opcional mas ideal)
```

**Regra:** o `CpuDevice` é o fallback garantido. Nunca adicionar um kernel que só funciona na GPU.

---

## Padrão 8 — Módulo na doc (index.html)

Para cada novo módulo, o HTML segue esta estrutura exacta:

```html
<!-- ───── <modulo> ───── -->
<h3 id="<modulo>" class="mod-h"><modulo> <span class="badge [IA|util]">[IA|util]</span></h3>
<p><Uma frase descritiva.></p>
<table>
  <tr><th>Função</th><th>Assinatura</th><th>Descrição</th></tr>
  <tr><td><code><modulo>.fn</code></td><td><code>(args) → Result&lt;T&gt;</code></td><td>…</td></tr>
</table>
<pre><code>import <modulo>

fn main() {
    // exemplo executável — nunca comentado
    print(<modulo>.fn(args))   // → saída esperada
}</code></pre>
```

**Regra:** o exemplo tem de ser executável com `ayize run`. Sem comentários de substituição.

---

## Anti-padrões (NUNCA fazer)

```rust
// ✗ pânico em código de stdlib
args[0].as_int().unwrap()
args.get(0).expect("precisa de arg")

// ✗ silenciar erros
let _ = resultado_que_pode_falhar;

// ✗ unsafe sem justificação
unsafe { std::mem::transmute(x) }  // sem comentário a explicar porquê

// ✗ dependência externa no binário do utilizador
// (só são permitidas em features opcionais: jit, gpu-wgpu, gpu-cuda)
```

```ayize
// ✗ em exemplos de doc: código comentado
// serve.openai(m, "127.0.0.1:8000")   ← BLOCKER

// ✗ API desactualizada
gpt.new(vocab, d, block, hidden, heads, seed)   // falta n_layers ← BLOCKER

// ✗ acesso de mapa em vez de TrainResult
r["last"]   // deve ser r.loss ← BLOCKER
```
