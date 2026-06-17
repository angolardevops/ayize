# Constrói e treina um LLM em Ayeze

Um guia *aprender-fazendo* ao estilo de Sebastian Raschka
(*Build a Large Language Model From Scratch*): vais **treinar um GPT real** e
gerar texto — tudo em `.az`. No fim tens um modelo que aprende e completa texto.

> **Âmbito honesto.** Em Ayeze, os internos do transformer (atenção causal
> multi-head, LayerNorm, GELU, cross-entropy e o **autograd reverse-mode**) são a
> biblioteca padrão, implementada e testada em Rust — vê
> [`ayeze-lang/crates/ayeze-stdlib/src/`](../ayeze-lang/crates/ayeze-stdlib/src/)
> (`autograd.rs`, `gpt.rs`, `nn.rs`) e o capítulo 14 do curso em
> [`../partes/`](../partes/). Aqui **compões e treinas** a partir de `.az`. É o
> mesmo princípio do `nn.Module` do PyTorch: orquestras em alto nível, o motor faz
> o resto.

Pré-requisito: o `ayeze` instalado (ver [README](../README.md)).

## A pipeline (figura do Raschka)

A imagem-roteiro do livro tem 9 passos em 3 fases. O que o Ayeze já faz:

| Fase | Passo | Estado |
|---|---|---|
| 1 · construir | 1) preparação de dados & sampling | ✅ stdlib (`tokenizer`) |
| 1 · construir | 2) mecanismo de atenção | ✅ stdlib (atenção causal multi-head) |
| 1 · construir | 3) arquitetura do LLM | ✅ stdlib (embeddings, transformer, LayerNorm, GELU, MLP) |
| 2 · pré-treinar | 4) pré-treino | ✅ `model.train` |
| 2 · pré-treinar | 5) training loop | ✅ Adam + autograd |
| 2 · pré-treinar | 6) avaliação | ✅ loss + geração |
| 2 · pré-treinar | 7) carregar pesos pré-treinados | ⏳ existe em Rust (safetensors); ainda não na superfície `.az` |
| 3 · finetune | 8) finetune → classificador | ⬜ roteiro |
| 3 · finetune | 9) finetune → assistente | ⬜ roteiro |

Este guia cobre os passos 1–6 (corríveis hoje em `.az`).

## Passo 1 — Dados: do texto a tokens

Um LLM não vê texto, vê *ids* de tokens. O módulo `tokenizer` constrói um
vocabulário ao nível do caractere a partir do teu corpus e converte nos dois
sentidos (sem perdas):

```ayeze
import tokenizer

fn main() {
    let corpus = "ayeze treina llms. ayeze treina llms. ayeze treina llms."
    let tok = tokenizer.char(corpus)

    let v = tok.vocab_size()
    let ids = tok.encode(corpus)
    print("vocab = ${v}, ${ids.len()} tokens")

    // round-trip: ids de volta a texto
    let amostra = tok.encode("ayeze")
    print("encode(ayeze) = ${amostra}")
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

```ayeze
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

```ayeze
let r = model.train(ids, 300, 0.02)
print("treino: loss ${r["first"]} → ${r["last"]}")
```

A loss a cair de ~2.7 para perto de zero é o sinal de que o modelo memorizou o
padrão do corpus.

## Passo 4 — Avaliação e geração

Gera autoregressivamente a partir de um prompt. `temperature = 0` é guloso
(determinístico, escolhe sempre o token mais provável); valores maiores introduzem
variedade.

```ayeze
let prompt = tok.encode("ayeze ")
let out = model.generate(prompt, 22, 0.0, 0)   // (prompt, n_novos, temperatura, seed)
print("gerado = ${tok.decode(out)}")
```

## Programa completo

Isto é [`ayeze-lang/examples/stdlib/nanogpt.az`](../ayeze-lang/examples/stdlib/nanogpt.az) —
treina ~300 passos (poucos segundos) e gera:

```ayeze
import gpt
import tokenizer

fn main() {
    let corpus = "ayeze treina llms. ayeze treina llms. ayeze treina llms."

    let tok = tokenizer.char(corpus)
    let v = tok.vocab_size()
    let ids = tok.encode(corpus)
    print("vocab = ${v}, ${ids.len()} tokens")

    let model = gpt.new(v, 32, ids.len(), 64, 4, 7)
    let r = model.train(ids, 300, 0.02)
    print("treino: loss ${r["first"]} → ${r["last"]}")

    let prompt = tok.encode("ayeze ")
    let out = model.generate(prompt, 22, 0.0, 0)
    print("gerado = ${tok.decode(out)}")
}
```

```console
$ ayeze run ayeze-lang/examples/stdlib/nanogpt.az
vocab = 13, 56 tokens
treino: loss 2.6951584815979004 → 0.00004596620419761166
gerado = ayeze treina llms. ayeze tre
```

Treinaste um LLM de ponta a ponta — tokenização, atenção, transformer, pré-treino
e geração — a partir do Ayeze.

## O que está por baixo

Os blocos que orquestraste são código real e testado (autograd verificado por
*gradient checking*):

- atenção causal multi-head, LayerNorm, GELU, embeddings — [`stdlib/src/nn.rs`](../ayeze-lang/crates/ayeze-stdlib/src/nn.rs) e [`model` no gpt.rs](../ayeze-lang/crates/ayeze-stdlib/src/gpt.rs)
- diferenciação automática reverse-mode (grafo + `backward()`) — [`stdlib/src/autograd.rs`](../ayeze-lang/crates/ayeze-stdlib/src/autograd.rs)
- cross-entropy estável, Adam/SGD — [`autograd.rs`](../ayeze-lang/crates/ayeze-stdlib/src/autograd.rs), [`optim.rs`](../ayeze-lang/crates/ayeze-stdlib/src/optim.rs)
- tokenizer char + BPE — [`tokenizer.rs`](../ayeze-lang/crates/ayeze-stdlib/src/tokenizer.rs)

O capítulo 14 do curso explica como cada um foi construído.

## A seguir

- **Carregar pesos pré-treinados (passo 7).** A I/O de `safetensors` já existe na
  stdlib (Rust); falta expô-la à superfície `.az`.
- **Finetuning (passos 8–9).** Cabeça de classificação + treino com labels, e
  *instruction-tuning* para um assistente — o roteiro da Fase 3.
