# Constrói e treina um LLM em Ayize

Um guia *aprender-fazendo* ao estilo de Sebastian Raschka
(*Build a Large Language Model From Scratch*): vais **treinar um GPT real** e
gerar texto — tudo em `.az`. No fim tens um modelo que aprende e completa texto.

> **Âmbito honesto.** Em Ayize, os internos do transformer (atenção causal
> multi-head, LayerNorm, GELU, cross-entropy e o **autograd reverse-mode**) são a
> biblioteca padrão, implementada e testada em Rust — vê
> [`ayize-lang/crates/ayize-stdlib/src/`](../ayize-lang/crates/ayize-stdlib/src/)
> (`model.rs` — atenção causal multi-head, Linear/LayerNorm/Embedding treináveis;
> `autograd.rs` — GELU, cross-entropy, embedding e o motor de gradientes;
> `gpt.rs` — o modelo + treino/geração) e o capítulo 14 do curso em
> [`../partes/`](../partes/). Aqui **compões e treinas** a partir de `.az`. É o
> mesmo princípio do `nn.Module` do PyTorch: orquestras em alto nível, o motor faz
> o resto.

Pré-requisito: o `ayize` instalado (ver [README](../README.md)).

## A pipeline (figura do Raschka)

A imagem-roteiro do livro tem 9 passos em 3 fases. O que o Ayize já faz:

| Fase | Passo | Estado |
|---|---|---|
| 1 · construir | 1) preparação de dados & sampling | ✅ stdlib (`tokenizer`) |
| 1 · construir | 2) mecanismo de atenção | ✅ stdlib (atenção causal multi-head) |
| 1 · construir | 3) arquitetura do LLM | ✅ stdlib (embeddings, transformer, LayerNorm, GELU, MLP) |
| 2 · pré-treinar | 4) pré-treino | ✅ `model.train` |
| 2 · pré-treinar | 5) training loop | ✅ Adam + autograd |
| 2 · pré-treinar | 6) avaliação | ✅ loss + geração |
| 2 · pré-treinar | 7) gravar/carregar pesos (safetensors) | ✅ `model.save` / `model.load` |
| 3 · finetune | 8) finetune → classificador | ✅ `gpt.classifier(...).finetune` |
| 3 · finetune | 9) finetune → assistente | ✅ `model.finetune_instructions` |

Este guia cobre os passos 1–6 (pré-treino e geração) e os passos 8–9 (finetuning),
todos corríveis em `.az`.

## Passo 1 — Dados: do texto a tokens

Um LLM não vê texto, vê *ids* de tokens. O módulo `tokenizer` constrói um
vocabulário ao nível do caractere a partir do teu corpus e converte nos dois
sentidos (sem perdas):

```ayize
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
    print("decode = ${tok.decode(amostra)}")
}
```

O treino é **previsão do próximo token**: para a sequência `ids`, o modelo aprende
a prever `ids[i+1]` a partir de `ids[0..i]`. (O par *(input, target)* é
`ids[:-1]` / `ids[1:]`; o `model.train` faz isto por ti.)

## Passo 2 — O modelo: um GPT

`gpt.new` constrói um GPT-2 *pre-norm* completo: embeddings de token **e**
posicionais, bloco transformer com atenção causal multi-head + MLP (GELU) e
ligações residuais, LayerNorm e a *head* de saída.

```ayize
// gpt.new(vocab, d, block_size, hidden, heads, seed)
let model = gpt.new(v, 32, ids.len(), 64, 4, 7)
```

- `vocab` — tamanho do vocabulário (do tokenizer)
- `d` — dimensão dos embeddings (32)
- `block_size` — contexto máximo (aqui, todo o corpus)
- `hidden` — largura do MLP (64)
- `heads` — número de cabeças de atenção (4)
- `seed` — semente determinística da inicialização (mesma seed → mesmos pesos)

## Passo 3 — Pré-treino

`model.train(ids, steps, lr)` corre o training loop real (zero-grad → forward →
cross-entropy → backward → passo de Adam) e devolve a loss inicial e final:

```ayize
let r = model.train(ids, 300, 0.02)
print("treino: loss ${r["first"]} → ${r["last"]}")
```

A loss a cair de ~2.7 para perto de zero é o sinal de que o modelo **memorizou**
(não *generalizou*) este corpus minúsculo — é uma demonstração didática do ciclo
de treino, não um modelo de linguagem com capacidade de generalização. Para
generalizar é preciso muito mais dados, parâmetros e regularização.

## Passo 4 — Avaliação e geração

Gera autoregressivamente a partir de um prompt. `temperature = 0` é guloso
(determinístico, escolhe sempre o token mais provável); valores maiores introduzem
variedade.

```ayize
let prompt = tok.encode("ayize ")
let out = model.generate(prompt, 22, 0.0, 0)   // (prompt, n_novos, temperatura, seed)
print("gerado = ${tok.decode(out)}")
```

## Programa completo

Isto é [`ayize-lang/examples/stdlib/nanogpt.az`](../ayize-lang/examples/stdlib/nanogpt.az) —
treina ~300 passos (poucos segundos) e gera:

```ayize
import gpt
import tokenizer

fn main() {
    let corpus = "ayize treina llms. ayize treina llms. ayize treina llms."

    let tok = tokenizer.char(corpus)
    let v = tok.vocab_size()
    let ids = tok.encode(corpus)
    print("vocab = ${v}, ${ids.len()} tokens")

    let model = gpt.new(v, 32, ids.len(), 64, 4, 7)
    let r = model.train(ids, 300, 0.02)
    print("treino: loss ${r["first"]} → ${r["last"]}")

    let prompt = tok.encode("ayize ")
    let out = model.generate(prompt, 22, 0.0, 0)
    print("gerado = ${tok.decode(out)}")
}
```

```console
$ ayize run ayize-lang/examples/stdlib/nanogpt.az
vocab = 13, 56 tokens
treino: loss 2.666077006435755 → 0.0000482977955949459
prompt  = ayize
gerado  = ayize treina llms. ayize tre
```

Treinaste um LLM de ponta a ponta — tokenização, atenção, transformer, pré-treino
e geração — a partir do Ayize.

## Passo 7 — Gravar e carregar pesos

`model.save(path)` grava os pesos no formato **safetensors** (o mesmo da Hugging
Face); `model.load(path)` carrega-os para um modelo da **mesma arquitetura** (um
mismatch de forma dá erro limpo, nunca corrupção silenciosa):

```ayize
let m = gpt.new(3, 16, 9, 32, 2, 5)
m.train(seq, 200, 0.02)
m.save("model.safetensors")

let fresh = gpt.new(3, 16, 9, 32, 2, 999)   // pesos aleatórios diferentes
fresh.load("model.safetensors")              // agora idêntico ao treinado
```

Exemplo completo: [`ayize-lang/examples/stdlib/weights.az`](../ayize-lang/examples/stdlib/weights.az).
(Carregar pesos de um GPT-2 *externo* precisa ainda de um mapeamento de nomes — no
roteiro.)

## Stage 3 — Finetuning

Depois de um modelo-base, o Stage 3 especializa-o. Ambos os modos correm em `.az`
(exemplo completo: [`ayize-lang/examples/stdlib/finetune.az`](../ayize-lang/examples/stdlib/finetune.az)).

### Passo 8 — Classificação

`gpt.classifier(...)` é o modelo-base + uma cabeça linear `[d → num_classes]`. O
`.finetune` treina a representação do **último token** a prever o rótulo (estilo
Raschka, cap. 6) e devolve também a exatidão:

```ayize
import gpt

fn main() {
    // (vocab, d, block_size, hidden, heads, num_classes, seed)
    let clf = gpt.classifier(4, 16, 3, 32, 2, 2, 7)
    let exemplos = [([0, 2, 2], 0), ([0, 3, 2], 0), ([1, 2, 2], 1), ([1, 3, 2], 1)]
    let r = clf.finetune(exemplos, 400, 0.02)          // [(ids, rótulo)], steps, lr
    print("exatidão = ${r["accuracy"]}")               // 1
    print("predict = ${clf.predict([1, 2, 2])}")       // 1
}
```

### Passo 9 — Instrução (assistente)

`model.finetune_instructions` treina pares *(prompt, resposta)* com a **loss
mascarada** — só os tokens da resposta contam, por isso o modelo aprende a
*responder*, não a repetir o prompt:

```ayize
let model = gpt.new(4, 16, 8, 32, 2, 5)
let pares = [([0, 1], [2, 3])]                          // prompt → resposta
model.finetune_instructions(pares, 500, 0.02)
print("${model.generate([0, 1], 2, 0.0, 0)}")          // [0, 1, 2, 3]
```

## O que está por baixo

Os blocos que orquestraste são código real e testado (autograd verificado por
*gradient checking*):

- atenção causal multi-head, Linear/LayerNorm/Embedding treináveis — [`stdlib/src/model.rs`](../ayize-lang/crates/ayize-stdlib/src/model.rs); GELU, cross-entropy, embedding e o autograd — [`stdlib/src/autograd.rs`](../ayize-lang/crates/ayize-stdlib/src/autograd.rs); o modelo + treino/geração — [`stdlib/src/gpt.rs`](../ayize-lang/crates/ayize-stdlib/src/gpt.rs)
- diferenciação automática reverse-mode (grafo + `backward()`) — [`stdlib/src/autograd.rs`](../ayize-lang/crates/ayize-stdlib/src/autograd.rs)
- cross-entropy estável, Adam/SGD — [`autograd.rs`](../ayize-lang/crates/ayize-stdlib/src/autograd.rs), [`optim.rs`](../ayize-lang/crates/ayize-stdlib/src/optim.rs)
- tokenizer char + BPE — [`tokenizer.rs`](../ayize-lang/crates/ayize-stdlib/src/tokenizer.rs)

O capítulo 14 do curso explica como cada um foi construído.

## A seguir

- **Pesos externos.** `save`/`load` funcionam para modelos Ayize; carregar um GPT-2
  da Hugging Face precisa ainda de um mapeamento de nomes/layout — no roteiro.
- **Escala.** Os treinos acima são demonstrações didáticas; treino a sério precisa do
  backend compilado (LLVM) e de aceleração GPU — o roteiro de longo prazo.
