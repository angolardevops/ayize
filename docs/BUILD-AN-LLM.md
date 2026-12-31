# Construir um LLM em Ayize — Guia Completo

Um guia *aprender-fazendo* ao estilo de Sebastian Raschka
(*Build a Large Language Model From Scratch*): vais **treinar um GPT real** e
gerar texto — tudo em `.az`. No fim tens um modelo que aprende, classifica e
completa texto, com suporte a fine-tuning, treino distribuído e serviço HTTP.

> **Versão.** Este guia usa a API que entrou na v0.2.0 do Ayize: args nomeados,
> os construtos nativos `train`/`infer`, `data.dataset`/`data.example` e as
> cabeças de tarefa `base.classifier()`, `.generator()` e `.embedder()`. A
> saída de exemplo do `ayize --version` é a da 0.54.0.
>
> **Âmbito honesto.** Os internos do transformer (atenção causal multi-head,
> LayerNorm, GELU, cross-entropy e o **autograd reverse-mode**) são a
> biblioteca padrão, implementada e testada em Rust. Vê
> [`ayize-lang/crates/ayize-stdlib/src/`](../ayize-lang/crates/ayize-stdlib/src/).
> Aqui **compões e treinas** a partir de `.az` — é o mesmo princípio do
> `nn.Module` do PyTorch: orquestras em alto nível, o motor faz o resto.

---

## Visão geral

A pipeline "Build an LLM" de Raschka tem 9 passos em 3 fases. O Ayize cobre
todos eles:

| Fase | Passo | O que acontece | Estado |
|---|---|---|---|
| 1 · construir | 1) preparação de dados & tokenização | texto → ids | ✅ `tokenizer` |
| 1 · construir | 2) mecanismo de atenção | atenção causal multi-head | ✅ stdlib |
| 1 · construir | 3) arquitetura do LLM | embeddings, transformer, LayerNorm, GELU | ✅ stdlib |
| 2 · pré-treinar | 4) pré-treino | Adam + autograd | ✅ `model.train` |
| 2 · pré-treinar | 5) training loop | zero-grad → forward → loss → backward → step | ✅ stdlib |
| 2 · pré-treinar | 6) avaliação e geração | loss + `model.generate` | ✅ stdlib |
| 2 · pré-treinar | 7) gravar/carregar pesos | safetensors | ✅ `model.save`/`model.load` |
| 3 · finetune | 8) classificação supervisionada | `train clf { ... }` + `infer clf on x` | ✅ v0.2.0 |
| 3 · finetune | 9) instruction-tuning + LoRA | `train m { from:, method: gpt.lora(...), data: pares }` | ✅ |

Este guia percorre todos os passos com exemplos `.az` completos e executáveis.

---

## Pré-requisitos

- `ayize` instalado — ver [README](../README.md)
- Nenhuma dependência externa; toda a stdlib corre no interpretador

```console
$ ayize --version
ayize 0.54.0
```

---

## Parte 1: Tokenização

Um LLM não vê texto — vê *ids* de tokens. O módulo `tokenizer` constrói um
vocabulário ao nível do caractere a partir do teu corpus e converte nos dois
sentidos, sem perdas.

```ayize
// Ficheiro: examples/stdlib/tokenizer.az
import tokenizer

fn main() {
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms."
    let tok = tokenizer.char(corpus)

    let v = tok.vocab_size()
    let ids = tok.encode(corpus)
    print("vocab = ${v}, ${ids.len()} tokens")

    // round-trip: ids de volta a texto
    let amostra = tok.encode("ayize")
    print("encode(ayize) = ${amostra}")
    print("decode        = ${tok.decode(amostra)}")
}
```

```console
$ ayize run examples/stdlib/tokenizer.az
vocab = 13, 56 tokens
encode(ayize) = [0, 1, 2, 3, 4]
decode        = ayize
```

O treino é **previsão do próximo token**: para a sequência `ids`, o modelo
aprende a prever `ids[i+1]` a partir de `ids[0..i]`. O par *(input, target)*
é `ids[:-1]` / `ids[1:]`; o `model.train` faz isto por ti.

Além do tokenizer ao nível do caractere, a stdlib inclui BPE (`tokenizer.bpe`)
para vocabulários maiores — útil quando escalas para corpus reais.

---

## Parte 2: Tensores e o operador `@`

O módulo `linalg` fornece tensores densos como objectos de 1.ª classe; os valores
são guardados em `f64`. O operador `@` é o *headline ergonómico* do Ayize para
multiplicação matricial — o mesmo que `@` no Python/NumPy. Quando anotas as formas
(`tensor<f32>[s,d]`), o `ayize check` verifica-as antes de correr: `[2, 3] @ [4, 5]`
dá E0513. O `f32` da anotação não muda o armazenamento, que continua a ser `f64`.

```ayize
// Ficheiro: examples/stdlib/linalg.az
import linalg

fn main() {
    let a = linalg.matrix(2, 3, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])?
    let w = linalg.matrix(3, 2, [1.0, 0.0, 0.0, 1.0, 1.0, 1.0])?

    // matmul pelo operador @ — mismatch de forma → erro limpo, nunca corrupção silenciosa
    let y = a @ w
    print("shape(a @ w) = ${y.shape()}")   // [2, 2]

    // camada: relu(x @ w + b)
    let b = linalg.matrix(2, 2, [0.1, 0.1, 0.1, 0.1])?
    let ativado = ((a @ w) + b).relu()
    print("relu(a @ w + b) = ${ativado.to_list()}")

    // softmax + argmax (cabeça de classificação)
    let logits = linalg.vector([2.0, 1.0, 0.1])
    let probs  = logits.softmax()
    print("softmax = ${probs.to_list()}")
    print("classe  = ${probs.argmax()}")
}
```

Operações disponíveis: `matmul`, `+`, `relu`, `softmax`, `argmax`, `randn`,
`zeros`, `to_list`, `shape`. Para matrizes maiores (≥ 2¹⁸ elementos) o runtime
despacha automaticamente para GPU quando compilado com `--features gpu` ou
`--features gpu-cuda`.

---

## Parte 3: Autograd e treino de um MLP

O módulo `nn` implementa diferenciação automática reverse-mode (grafo de
computação + `backward()`). Um `nn.param` é um tensor diferenciável — a folha
do grafo. O `nn.backward` preenche os gradientes; o optimizer dá o passo.

### Regressão linear com SGD

```ayize
// Ficheiro: examples/stdlib/autograd.az
import nn
import linalg

fn main() {
    // aprender W tal que X @ W ≈ T  (y = 2x + 1)
    let x   = nn.param(linalg.matrix(4, 2, [1.0,1.0, 1.0,2.0, 1.0,3.0, 1.0,4.0])?)
    let t   = linalg.matrix(4, 1, [3.0, 5.0, 7.0, 9.0])?
    let w   = nn.param(linalg.matrix(2, 1, [0.0, 0.0])?)
    let opt = nn.sgd([w], 0.02)

    for _step in 0..400 {
        opt.zero_grad()
        let pred = nn.matmul(x, w)
        let loss = nn.mse(pred, t)
        nn.backward(loss)   // preenche w.grad
        opt.step()          // W -= lr * dW
    }
    print("W aprendido = ${w.value().to_list()}")   // ≈ [1.0, 2.0]
}
```

### MLP para XOR (Adam + ReLU)

O XOR é o exemplo-canónico de não-linearidade — uma camada linear não o
resolve. Um MLP de 2 camadas consegue:

```ayize
// Ficheiro: examples/stdlib/model.az
import nn
import linalg

fn main() {
    let x       = nn.param(linalg.matrix(4, 2, [0.0,0.0, 0.0,1.0, 1.0,0.0, 1.0,1.0])?)
    let targets = [0, 1, 1, 0]

    // MLP 2 → 8 (ReLU) → 2
    let w1  = nn.param(linalg.randn(2, 8, 1))
    let b1  = nn.param(linalg.zeros([8]))
    let w2  = nn.param(linalg.randn(8, 2, 2))
    let b2  = nn.param(linalg.zeros([2]))
    let opt = nn.adam([w1, b1, w2, b2], 0.05)

    let mut step = 0
    while step < 1500 {
        opt.zero_grad()
        let h      = nn.relu(nn.add_bias(nn.matmul(x, w1), b1))
        let logits = nn.add_bias(nn.matmul(h, w2), b2)
        let loss   = nn.cross_entropy(logits, targets)
        nn.backward(loss)
        opt.step()
        step = step + 1
    }
    let h    = nn.relu(nn.add_bias(nn.matmul(x, w1), b1))
    let loss = nn.cross_entropy(nn.add_bias(nn.matmul(h, w2), b2), targets)
    print("XOR treinado — loss final = ${loss.value().to_list()}")   // → ~0
}
```

O autograd é verificado por *gradient checking* (diferenças finitas) no
conjunto de testes da stdlib — não é um toy.

---

## Parte 4: Transformer (nanoGPT)

`gpt.new` constrói um GPT-2 *pre-norm* completo: embeddings de token **e**
posicionais, blocos transformer com atenção causal multi-head + MLP (GELU) e
ligações residuais, LayerNorm e a *head* de saída.

```ayize
// gpt.new(vocab, d, block_size, hidden, heads, seed)
let model = gpt.new(v, 32, ids.len(), 64, 4, 7)
```

| Parâmetro | Descrição |
|---|---|
| `vocab` | tamanho do vocabulário (do tokenizer) |
| `d` | dimensão dos embeddings |
| `block_size` | contexto máximo (número de tokens) |
| `hidden` | largura do MLP (tipicamente 2–4× `d`) |
| `heads` | número de cabeças de atenção |
| `seed` | semente determinística (mesma seed → mesmos pesos iniciais) |

`train model { data: ids, steps: ..., lr: ... }` corre o training loop real (zero-grad → forward
→ cross-entropy → backward → passo de Adam) e devolve `{"first": f, "last": f}`:

```ayize
// Ficheiro: examples/stdlib/gpt.az
import gpt
import tokenizer

fn main() {
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms."
    let tok    = tokenizer.char(corpus)
    let ids    = tok.encode(corpus)

    let m = gpt.new(tok.vocab_size(), 32, ids.len(), 64, 4, 7)
    let r = train m { data: ids, steps: 200, lr: 0.02 }
    print("treino: loss ${r.first_loss} -> ${r.final_loss}")

    let out: list<int> = m.generate(tok.encode("ayize "), 16, 0.0, 0)
    print("gerado: ${tok.decode(out)}")
}
```

```console
$ ayize run examples/stdlib/gpt.az
treino: loss 2.666... -> 0.000048...
gerado: ayize treina llms. ayize
```

A loss a cair de ~2.7 para perto de zero é o sinal de que o modelo
**memorizou** este corpus minúsculo — é uma demonstração didática do ciclo de
treino, não um modelo com capacidade de generalização. Para generalizar é
preciso muito mais dados, parâmetros e regularização.

### Gravar e carregar pesos

`model.save(path)` grava em formato **safetensors** (o mesmo da Hugging Face);
`model.load(path)` carrega para um modelo da mesma arquitetura — mismatch de
forma dá erro limpo, nunca corrupção silenciosa:

```ayize
// Ficheiro: examples/stdlib/weights.az
let m = gpt.new(3, 16, 9, 32, 2, 5)
train m { data: seq, steps: 200, lr: 0.02 }
m.save("modelo.safetensors")

let fresh = gpt.new(3, 16, 9, 32, 2, 999)   // pesos aleatórios diferentes
fresh.load("modelo.safetensors")              // agora idêntico ao treinado
```

---

## Parte 5: Classificação supervisionada

Esta parte apresenta a **nova API v0.2.0**: args nomeados, `data.dataset`,
`data.example`, o construto nativo `train` e o construto `infer`.

### 5.1 `gpt.model` com args nomeados

Em vez de uma lista posicional de 7 inteiros, a v0.2.0 usa args nomeados —
legível como SQL:

```ayize
import gpt

let base = gpt.model(
    vocab_size:    4,
    seq_len:       3,
    embedding_dim: 16,
    hidden_dim:    32,
    heads:         2,
    layers:        2
)
```

`gpt.model` devolve um *backbone* sem cabeça de tarefa. A cabeça é adicionada
explicitamente — separação limpa entre representação e tarefa:

```ayize
let clf = base.classifier(num_classes: 2)   // backbone + cabeça linear [d → 2]
let gen = base.generator()                   // backbone + cabeça de geração
let emb = base.embedder()                    // backbone sem cabeça (embeddings)
```

### 5.2 `data.dataset` e `data.example`

```ayize
import data

let ds = data.dataset([
    data.example(input: [0, 2, 2], label: 0),
    data.example(input: [0, 3, 2], label: 0),
    data.example(input: [1, 2, 2], label: 1),
    data.example(input: [1, 3, 2], label: 1),
])
```

`data.example(input:, label:)` é a unidade semântica de um exemplo de treino.
`data.dataset([...])` agrupa-os e fornece ao construto `train` a interface
esperada.

### 5.3 Construto `train clf { data:, epochs:, lr: }`

```ayize
let result = train clf {
    data:   ds,
    epochs: 400,
    lr:     0.02
}
```

`train` é um **construto nativo da linguagem** — não é `clf.train(data, 400,
0.02)` nem `sklearn.fit(X, y)`. É um statement declarativo, como `SELECT` em
SQL. Devolve um `TrainResult` tipado:

| Campo | Tipo | Descrição |
|---|---|---|
| `result.accuracy` | `f64` | exatidão no dataset de treino (0.0–1.0) |
| `result.loss` | `f64` | loss final (cross-entropy) |

### 5.4 Construto `infer clf on input`

```ayize
let p = infer clf on [1, 2, 2]
```

`infer` é o par simétrico de `train`. O runtime despacha para `.predict`,
`.generate` ou `.embed` conforme o tipo de cabeça — sem ambiguidade de API.

### 5.5 Programa completo

```ayize
// Ficheiro: examples/stdlib/ai_native.az
import gpt
import data

fn main() {
    // Dataset
    let ds = data.dataset([
        data.example(input: [0, 2, 2], label: 0),
        data.example(input: [0, 3, 2], label: 0),
        data.example(input: [1, 2, 2], label: 1),
        data.example(input: [1, 3, 2], label: 1),
    ])

    // Modelo com args nomeados
    let base = gpt.model(
        vocab_size:    4,
        seq_len:       3,
        embedding_dim: 16,
        hidden_dim:    32,
        heads:         2,
        layers:        2
    )
    let clf = base.classifier(num_classes: 2)

    // Treino com construto nativo
    let result = train clf {
        data:   ds,
        epochs: 400,
        lr:     0.02
    }

    print("=== Treino concluído ===")
    print("accuracy = ${result.accuracy}")
    print("loss     = ${result.loss}")

    // Inferência com construto nativo
    let p0 = infer clf on [0, 3, 2]
    let p1 = infer clf on [1, 2, 2]

    print("")
    print("=== Inferência ===")
    print("infer clf on [0, 3, 2] → ${p0}  (esperado: 0)")
    print("infer clf on [1, 2, 2] → ${p1}  (esperado: 1)")

    // Inferência em lote com |>
    let inputs = [[0, 2, 2], [0, 3, 2], [1, 2, 2], [1, 3, 2]]
    let preds  = inputs.map(fn(x) => infer clf on x)
    print("")
    print("=== Lote ===")
    print("predições = ${preds}")   // [0, 0, 1, 1]
}
```

```console
$ ayize run examples/stdlib/ai_native.az
=== Treino concluído ===
accuracy = 1
loss     = 0.0001...

=== Inferência ===
infer clf on [0, 3, 2] → 0  (esperado: 0)
infer clf on [1, 2, 2] → 1  (esperado: 1)

=== Lote ===
predições = [0, 0, 1, 1]
```

---

## Parte 6: Geração de texto

### 6.1 API clássica (`gpt.new`)

A API original continua disponível e é a mais direta para geração pura:

```ayize
// Ficheiro: examples/stdlib/gpt.az
import gpt
import tokenizer

fn main() {
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms."
    let tok    = tokenizer.char(corpus)
    let ids    = tok.encode(corpus)

    // gpt.new(vocab, d, block_size, hidden, heads, seed)
    let m = gpt.new(tok.vocab_size(), 32, ids.len(), 64, 4, 7)

    // train → TrainResult (first_loss, final_loss, ...)
    let r = train m { data: ids, steps: 300, lr: 0.02 }
    print("treino: loss ${r.first_loss} → ${r.final_loss}")

    // m.generate(prompt, max_tokens, temperature, seed)
    // temperatura = 0.0 → guloso (determinístico)
    // temperatura > 0   → amostrado (variado)
    let prompt = tok.encode("ayize ")
    let out: list<int> = m.generate(prompt, 22, 0.0, 0)
    print("gerado = ${tok.decode(out)}")
}
```

### 6.2 API v0.2.0 com `.generator()`

Com a nova API, o gerador é uma cabeça de tarefa explícita sobre o backbone:

```ayize
import gpt
import tokenizer

fn main() {
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms."
    let tok    = tokenizer.char(corpus)
    let ids    = tok.encode(corpus)

    let base = gpt.model(
        vocab_size:    tok.vocab_size(),
        seq_len:       ids.len(),
        embedding_dim: 32,
        hidden_dim:    64,
        heads:         4,
        layers:        2
    )
    let gen = base.generator()

    // treino
    let r = train gen { data: ids, steps: 300, lr: 0.02 }
    print("treino: loss ${r.first_loss} → ${r.final_loss}")

    // geração autoregressiva
    let prompt = tok.encode("ayize ")
    let out: list<int> = gen.generate(prompt, 22, 0.0, 0)
    print("gerado = ${tok.decode(out)}")
}
```

```console
$ ayize run examples/stdlib/nanogpt.az
vocab = 13, 56 tokens
treino: loss 2.666... → 0.000048...
gerado = ayize treina llms. ayize tre
```

Os parâmetros de `generate`:

| Parâmetro | Tipo | Descrição |
|---|---|---|
| `prompt` | `[int]` | ids de partida (do tokenizer) |
| `n` | `int` | número de novos tokens a gerar |
| `temp` | `f64` | temperatura: 0.0 = guloso, 1.0 = distribuição completa |
| `seed` | `int` | semente para reprodutibilidade (0 = usa seed interna) |

---

## Parte 7: Fine-tuning (Instruction-tuning + LoRA)

O Stage 3 da pipeline especializa o modelo-base. O Ayize suporta dois modos,
ambos em `examples/stdlib/finetune.az`.

### 7.1 Passo 8 — Classificação com `gpt.classifier`

A API de baixo nível (compatível com versões anteriores) usa `gpt.classifier`
com lista posicional de parâmetros:

```ayize
// Ficheiro: examples/stdlib/finetune.az
import gpt

fn main() {
    // gpt.classifier(vocab, d, block, hidden, heads, num_classes, seed)
    let clf = gpt.classifier(4, 16, 3, 32, 2, 2, 7)
    let exemplos = [
        ([0, 2, 2], 0),
        ([0, 3, 2], 0),
        ([1, 2, 2], 1),
        ([1, 3, 2], 1),
    ]
    // clf.finetune([(ids, label)], steps, lr) → {"accuracy": f64, "first": f64, "last": f64}
    let r = train clf { data: exemplos, steps: 400, lr: 0.02 }
    print("exatidão = ${r.accuracy}")
    print("predict([1, 2, 2]) = ${clf.predict([1, 2, 2])}")
    print("predict([0, 3, 2]) = ${clf.predict([0, 3, 2])}")
}
```

`gpt.classifier` é o modelo-base + uma cabeça linear `[d → num_classes]`. O
`.finetune` treina a representação do **último token** a prever o rótulo —
o mesmo mecanismo do Raschka cap. 6.

### 7.2 Passo 9 — Instruction-tuning com loss mascarada

`train` com pares *(prompt, resposta)* usa a **loss
mascarada** — só os tokens da resposta contam, por isso o modelo aprende a
*responder*, não a repetir o prompt. Cada par tem de caber no contexto do modelo
(`prompt + resposta <= block_size + 1` tokens); um par maior é erro E0534, que diz
qual é e quanto mede:

```ayize
import gpt

fn main() {
    let model = gpt.new(4, 16, 8, 32, 2, 5)
    let pares = [([0, 1], [2, 3])]                // prompt → resposta
    let ri    = train model { data: pares, epochs: 500, lr: 0.02 }
    print("instrução: loss ${ri.first_loss} → ${ri.final_loss}")
    let resposta: list<int> = model.generate([0, 1], 2, 0.0, 0)
    print("generate([0, 1]) = ${resposta}")        // [0, 1, 2, 3]
}
```

O método `model.finetune_instructions(pares, 500, 0.02)` faz o mesmo treino e devolve um mapa.

### 7.3 LoRA

LoRA (*Low-Rank Adaptation*) congela os pesos do modelo e treina só matrizes de
baixo rank somadas a eles. `from:` traz os pesos da base para o modelo a ajustar, e a
base não muda:

```ayize
import gpt

fn main() {
    let base = gpt.new(8, 16, 8, 32, 2, 5)
    train base { data: [0, 1, 2, 3, 0, 1, 2, 3], epochs: 100, lr: 0.02 }

    let model = gpt.new(8, 16, 8, 32, 2, 1)
    let r = train model {
        from:   base,
        method: gpt.lora(rank: 4, alpha: 8, dropout: 0.05),
        data:   [([4, 5], [6, 7]), ([5, 4], [7, 6])],
        val:    [([4, 5], [6, 7])],
        epochs: 200,
        lr:     0.02
    }
    print("LoRA: loss ${r.first_loss} → ${r.final_loss}, validação ${r.val_loss}")
}
```

Um adaptador de rank `r` sobre uma projeção `d × d` tem `2 × r × d` parâmetros, em
vez de `d²`. Compensa quando `r` é muito menor do que `d`: neste modelo de brincar, não é.

O LoRA existe no `Gpt` e no classificador, não no `Llama`. Não há QLoRA, nem forma de
fundir os adaptadores nos pesos base.

---

## Parte 8: Treino distribuído

Para corpus e modelos maiores, o Ayize suporta treino *data-parallel*
distribuído: cada rank treina o seu sub-lote e os gradientes são sincronizados
por all-reduce a cada passo. Os pesos mantêm-se em sincronia — o resultado
iguala o treino num só processo sobre o lote completo.

### 8.1 TCP (sem dependências)

```ayize
// Ficheiro: examples/stdlib/distributed_gpt.az
import gpt
import dist
import os

fn run() -> Result<int, dyn> {
    let quem = os.env("RANK")
    if quem == nil { return Err("falta a variável RANK") }
    let rank  = quem.to_int()?
    let world = 2

    // mesma seed em todos os ranks → pesos iniciais idênticos
    let model = gpt.new(3, 16, 9, 32, 2, 7)
    let t     = dist.tcp(rank, world, "127.0.0.1:17960")

    // lote completo; cada rank treina metade
    let full = [
        [0, 1, 2, 0, 1, 2, 0, 1, 2],
        [2, 1, 0, 2, 1, 0, 2, 1, 0],
        [1, 2, 0, 1, 2, 0, 1, 2, 0],
        [0, 2, 1, 0, 2, 1, 0, 2, 1],
    ]
    let a       = rank * 2
    let mybatch = [full[a], full[a + 1]]

    let r = model.train_distributed(mybatch, 80, 0.02, t)
    print("rank ${rank}: loss ${r["first"]} -> ${r["last"]}")

    // geração idêntica em todos os ranks (pesos sincronizados)
    let out: list<int> = model.generate([0, 1], 6, 0.0, 0)
    print("rank ${rank}: gen ${out}")
    return Ok(0)
}

fn main() {
    let _r = run()
}
```

```console
# Terminal 1:
$ RANK=0 ayize run examples/stdlib/distributed_gpt.az
rank 0: loss 1.09... -> 0.18...
rank 0: gen [0, 1, 2, 0, 1, 2]

# Terminal 2:
$ RANK=1 ayize run examples/stdlib/distributed_gpt.az
rank 1: loss 1.09... -> 0.18...
rank 1: gen [0, 1, 2, 0, 1, 2]
```

Ambos os ranks imprimem a mesma geração — prova de que os pesos estão
sincronizados.

### 8.2 MPI (multi-nó, bandwidth-optimal)

O backend MPI usa `MPI_COMM_WORLD` — requer o binário compilado com
`--features mpi`:

```ayize
// Ficheiro: examples/stdlib/distributed_gpt_mpi.az
import gpt
import dist

fn run() -> Result<int, dyn> {
    let t     = dist.mpi()           // rank/size de MPI_COMM_WORLD
    let rank  = t.rank()
    let world = t.world_size()

    let model = gpt.new(3, 16, 9, 32, 2, 7)
    let full  = [
        [0, 1, 2, 0, 1, 2, 0, 1, 2],
        [2, 1, 0, 2, 1, 0, 2, 1, 0],
        [1, 2, 0, 1, 2, 0, 1, 2, 0],
        [0, 2, 1, 0, 2, 1, 0, 2, 1],
    ]
    let a       = rank * 2
    let mybatch = [full[a], full[a + 1]]

    let r = model.train_distributed(mybatch, 80, 0.02, t)
    print("rank ${rank}/${world}: loss ${r["first"]} -> ${r["last"]}")
    print("rank ${rank}/${world}: gen ${model.generate([0, 1], 6, 0.0, 0)}")
    return Ok(0)
}

fn main() {
    let _r = run()
}
```

```console
$ mpirun -np 2 ayize run examples/stdlib/distributed_gpt_mpi.az
rank 0/2: loss 1.09... -> 0.18...
rank 0/2: gen [0, 1, 2, 0, 1, 2]
rank 1/2: loss 1.09... -> 0.18...
rank 1/2: gen [0, 1, 2, 0, 1, 2]
```

| Backend | Requisito | Cenário |
|---|---|---|
| `dist.tcp` | só sockets | 1 máquina, sem instalações |
| `dist.mpi` | MPI instalado + `--features mpi` | multi-nó, cluster HPC |

---

## Parte 9: Servir o modelo

O `http.serve` atende cada ligação na sua própria tarefa, e um modelo não passa de uma tarefa para
outra. Por isso a `main` fica com o modelo e os handlers mandam-lhe os pedidos por um canal:

```ayize
import gpt
import http
import json

fn gerar(req: map<string, dyn>, pedidos: chan<(dyn, chan<dyn>)>) -> dyn {
    match json.parse(req["body"]) {
        Ok(corpo) => {
            let resposta = chan(1)
            pedidos <- (corpo["tokens"], resposta)
            return {"body": {"tokens": <- resposta}}
        }
        Err(e) => { return {"status": 400, "body": {"error": "${e}"}} }
    }
}

fn servir(pedidos: chan<dyn>) -> Result<(), string> {
    http.serve("127.0.0.1:8080", gerar, {"args": [pedidos]})?
    return Ok()
}

fn main() {
    let modelo = gpt.new(3, 16, 12, 32, 2, 7)
    let _r = train modelo { data: [0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2], steps: 150, lr: 0.02 }

    let pedidos = chan(16)
    spawn servir(pedidos)
    while true {
        let (tokens, resposta) = <- pedidos
        resposta <- modelo.generate(tokens, 6, 0.0, 0)
    }
}
```

Testa com `curl`:

```console
$ curl http://127.0.0.1:8080/generate -d '{"tokens": [0, 1, 2]}'
{"tokens":[0,1,2,0,1,2,0,1,2]}
```

O [`examples/stdlib/serve.az`](../ayize-lang/examples/stdlib/serve.az) faz o mesmo e termina depois de um
pedido. Ainda não há um servidor compatível com a API da OpenAI na linguagem.

---

## Próximos passos

### RAG (Retrieval-Augmented Generation)

Com `base.embedder()` podes gerar embeddings de documentos, indexá-los e
recuperar os mais relevantes para incluir no contexto antes da geração:

```ayize
let emb   = base.embedder()
let vetor = emb.embed([tok.encode("ayize é uma linguagem AI-native")])
// indexar + recuperar com produto interno / cosine similarity
```

### Agentes

O operador pipe `|>` e os construtos `train`/`infer` compõem-se naturalmente
em pipelines de agentes:

```ayize
let resultado = input
    |> preprocess
    |> (fn(x) => infer clf on x)
    |> postprocess
```

### GPU

Para matmuls maiores (≥ 2¹⁸ elementos), o runtime despacha automaticamente
para GPU:

```console
# Vulkan / Metal / DirectX (wgpu)
cargo install --path crates/ayize-cli --features gpu

# CUDA (NVIDIA)
cargo install --path crates/ayize-cli --features gpu-cuda

ayize run examples/stdlib/train_gpu.az
```

O mesmo `.az` corre em CPU e GPU sem alterações — o runtime decide o device.
Vê `examples/stdlib/train_gpu.az` para um exemplo com matmuls 128×64×128.

### Pesos externos

`model.save`/`model.load` usam safetensors e funcionam para modelos Ayize.
Carregar pesos de um GPT-2 externo (Hugging Face) requer um mapeamento de
nomes/layout — no roteiro de longo prazo.

---

## O que está por baixo

Os blocos que orquestraste são código real e testado:

| Componente | Ficheiro Rust |
|---|---|
| Atenção causal multi-head, Linear, LayerNorm, Embedding | `crates/ayize-stdlib/src/model.rs` |
| GELU, cross-entropy, autograd reverse-mode | `crates/ayize-stdlib/src/autograd.rs` |
| GPT completo, treino, geração, LoRA | `crates/ayize-stdlib/src/gpt.rs` |
| Adam, SGD | `crates/ayize-stdlib/src/optim.rs` |
| Tokenizer char + BPE | `crates/ayize-stdlib/src/tokenizer.rs` |
| Safetensors save/load | `crates/ayize-stdlib/src/safetensors.rs` |
| All-reduce TCP/MPI | `crates/ayize-stdlib/src/dist.rs` |
| Servidor OpenAI-compatible | `crates/ayize-stdlib/src/serve.rs` |

O capítulo 14 do curso explica como cada um foi construído, passo a passo.
