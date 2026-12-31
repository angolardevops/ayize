# Carregar um modelo e gerar texto

Este é o guia "*LLM-native*" da Ayize: pega num **modelo real** do ecossistema
HuggingFace — pesos `safetensors` + tokenizer SentencePiece — e corre o pipeline
completo **texto → ids → modelo Llama → ids → texto**, tudo a partir de `.az`.

Se o que queres é **treinar** um modelo do zero, vê
[`BUILD-AN-LLM.md`](BUILD-AN-LLM.md). Esta página é sobre **carregar pesos
existentes** e **inferir**.

> **Fronteira honesta (núcleo vs produção).** Os internos do transformer
> (atenção, RMSNorm, RoPE, SwiGLU, GQA, autograd) e os leitores de formato
> (`safetensors`, `gguf`, `onnx`) são a **stdlib**, implementada e **testada
> bit-a-bit** contra `transformers`/`sentencepiece`/`ggml` em
> [`ayize-lang/crates/ayize-stdlib/`](../ayize-lang/crates/ayize-stdlib/). O que
> **não** está no núcleo: aceleração GPU em produção e o transporte distribuído
> (ver [AEP-0019/0020/0021](aep/) e a [secção Escala](MODULES.md#escala--distribuído)
> de `MODULES.md`). O exemplo aqui corre **em CPU, no interpretador**, e é real.

## 1. Os artefactos

O repositório traz um Llama pequeno e os seus artefactos em
[`ayize-lang/examples/llama_e2e/`](../ayize-lang/examples/llama_e2e/):

| Ficheiro | O que é |
|---|---|
| `model.safetensors` | checkpoint Llama (HuggingFace), gravado por `save_pretrained(..., safe_serialization=True)` |
| `config.json` | a config do checkpoint (vocab 400, hidden 64, 2 camadas, 4 query / 2 KV heads — GQA) |
| `tokenizer.model` | tokenizer SentencePiece (BPE + `byte_fallback`, vocab 400) |

O modelo tem **pesos aleatórios** (não foi treinado), por isso o texto gerado é
sem sentido — o objetivo é mostrar o **pipeline completo** a correr de ponta a
ponta. A correção de cada peça (RoPE, mapa de nomes, SentencePiece) está validada
contra a referência nos testes da stdlib.

A `config.json` mapeia 1-para-1 nos argumentos de `llama.new`:

```json
{ "vocab_size": 400, "hidden_size": 64, "max_position_embeddings": 128,
  "intermediate_size": 128, "num_attention_heads": 4,
  "num_key_value_heads": 2, "num_hidden_layers": 2 }
```

## 2. O programa end-to-end

[`ayize-lang/examples/llama_e2e.az`](../ayize-lang/examples/llama_e2e.az):

```rust
import spm
import llama

fn main() {
    let dir = "examples/llama_e2e"

    // 1. Tokenizer SentencePiece (vocab 400, BPE + byte_fallback).
    let tok = spm.from_file("${dir}/tokenizer.model")?
    print("tokenizer: ${tok.vocab_size()} tokens")

    // 2. Modelo Llama com a MESMA config do checkpoint.
    //    vocab, d, block_size, hidden, n_heads, n_kv_heads, n_layers, seed
    let model = llama.new(400, 64, 128, 128, 4, 2, 2, 0)
    model.load_hf("${dir}/model.safetensors")
    print("pesos HuggingFace carregados")

    // 3. Texto → ids.
    let prompt = "the quick brown"
    let ids = tok.encode(prompt)
    print("prompt: ${prompt}")
    print("ids:    ${ids}")

    // 4. Geração autoregressiva (greedy) — corre o forward do Llama por dentro.
    let out = model.generate(ids, 6, 0.0, 7)

    // 5. ids → texto.
    print("saída (ids):  ${out}")
    print("saída (texto): ${tok.decode(out)}")
    print("--- pipeline texto↔modelo completo ✓ ---")
}
```

A correr a partir de `ayize-lang/`:

```console
$ ayize run examples/llama_e2e.az
tokenizer: 400 tokens
pesos HuggingFace carregados
prompt: the quick brown
ids:    [270, 363, 325, 342, 295, 293, 330]
saída (ids):  [270, 363, 325, 342, 295, 293, 330, 134, 319, 288, 33, 72, 317]
saída (texto): the quick brown�jumbEdi
--- pipeline texto↔modelo completo ✓ ---
```

(O `�` é esperado: o SentencePiece `byte_fallback` produz *byte tokens* que não
formam sempre UTF-8 válido — com pesos aleatórios, é normal.)

### As três peças

1. **Tokenizer** — `spm.from_file(path)` carrega um `tokenizer.model` real
   (Llama-1/2, Mistral). `encode`/`decode` são validados bit-a-bit contra a lib
   `sentencepiece` (AEP-15). Para tokenizers byte-level (GPT-2, Llama-3) usa
   antes `bpe.from_file("tokenizer.json")`. Ver [`MODULES.md` → `spm`/`bpe`](MODULES.md#spm).
2. **Pesos** — `llama.new(...)` cria a arquitetura e `model.load_hf(path)` carrega
   o checkpoint HuggingFace: mapeia os nomes, transpõe as `Linear` e converte o
   RoPE *rotate_half*→*interleaved* (AEP-12/13). A config tem de bater (vocab,
   hidden, heads…), senão dá erro limpo — não corrupção silenciosa.
3. **Geração** — `model.generate(ids, max_tokens, temperature, seed)` corre o forward
   autoregressivo. Com `temperature = 0.0` é *greedy* (determinístico).

## 3. O caminho safetensors (gravar / carregar pesos próprios)

`load_hf` é para checkpoints HF. Para os **teus** pesos (treinados em Ayize), o
par é `save`/`load` — formato safetensors da Ayize, que valida as formas. Tanto o
`gpt` como o `llama` o suportam. Exemplo runnable em
[`examples/stdlib/weights.az`](../ayize-lang/examples/stdlib/weights.az):

```rust
import gpt

fn main() {
    let seq = [0, 1, 2, 0, 1, 2, 0, 1, 2]

    let m = gpt.new(3, 16, 9, 32, 2, 5)
    train m { data: seq, steps: 200, lr: 0.02 }
    m.save("/tmp/ayize_model.safetensors")
    print("pesos gravados")

    // um modelo FRESCO (pesos aleatórios) carrega os pesos treinados.
    let fresh = gpt.new(3, 16, 9, 32, 2, 999)
    fresh.load("/tmp/ayize_model.safetensors")

    let a = m.generate([0, 1], 4, 0.0, 0)
    let b = fresh.generate([0, 1], 4, 0.0, 0)
    print("inferência idêntica: ${a == b}")   // true
}
```

```console
$ ayize run examples/stdlib/weights.az
pesos gravados
treinado  = [0, 1, 2, 0, 1, 2]
carregado = [0, 1, 2, 0, 1, 2]
inferência idêntica: true
```

O round-trip preserva os pesos exatamente: o modelo fresco gera o mesmo que o
treinado. O `load` aceita F64/F32/F16/BF16 — ou seja, checkpoints HF reais.

## 4. O caminho GGUF (pesos do llama.cpp)

Para inspecionar e ler tensores de um ficheiro **GGUF** (o formato do
llama.cpp/ggml), usa o módulo `gguf`. Lê o cabeçalho (versão, metadata, infos dos
tensores) e carrega tensores F32/F16, os quants de bloco (Q8_0/Q4_0/Q4_1/Q5_0/
Q5_1) e os K-quants (Q2_K…Q6_K) — todos desquantizados para F32, validados
bit-a-bit contra o ggml.

```rust
import gguf

fn main() {
    let info = gguf.info("model.gguf")            // {version, metadata, tensors}
    print("version: ${info.version}")
    for t in info.tensors {                       // cada t = {name, shape, dtype}
        print("${t.name}  ${t.shape}  ${t.dtype}")
    }

    // carrega um tensor com nome, já desquantizado para F32:
    let w = gguf.load("model.gguf", "token_embd.weight")
    print("shape: ${w.shape()}")
}
```

Em erro (ficheiro inexistente, tensor sem nome) levantam um erro de runtime
limpo, com código. O leitor é um parser binário próprio, sem dependências.
Detalhes em
[`MODULES.md` → `gguf`](MODULES.md#gguf) e na fonte
[`crates/ayize-stdlib/src/gguf.rs`](../ayize-lang/crates/ayize-stdlib/src/gguf.rs).

> O exemplo GGUF não é executado aqui porque o repositório não traz um `.gguf` de
> teste (traz o `safetensors` do §2–3). A API é a documentada; substitui
> `"model.gguf"`/`"token_embd.weight"` por um ficheiro e tensor reais.

## 5. Interop ONNX

Para grafos **ONNX** há `onnx.info` (metadata), `onnx.load` (um inicializador) e
`onnx.run` (executa o grafo num op set de MLP/atenção — Fase-1, AEP-10). Ver
[`MODULES.md` → `onnx`](MODULES.md#onnx).

## 6. Geração com KV-cache

Para geração incremental O(n) por token (em vez de reprocessar o prompt inteiro a
cada passo), o módulo `kvcache` expõe a atenção causal com cache:
`kvcache.KvAttention(wq, wk, wv)` e `.step(x)`. Ver
[`MODULES.md` → `kvcache`](MODULES.md#kvcache) e o exemplo
[`examples/stdlib/kvcache.az`](../ayize-lang/examples/stdlib/kvcache.az).

## 7. Resumo das superfícies

| Quero… | Usa | Devolve |
|---|---|---|
| tokenizer SentencePiece | `spm.from_file` | `Spm` (`encode`/`decode`/`vocab_size`) |
| tokenizer BPE byte-level (HF) | `bpe.from_file` | `Bpe` |
| construir um Llama | `llama.new(...)` | `Llama` |
| carregar checkpoint HF | `model.load_hf(path)` | — |
| gravar/carregar pesos próprios | `model.save/load(path)` | safetensors |
| gravar/carregar um modelo escrito em Ayize | `checkpoint.save_tensors(path, nn.state(m))` / `checkpoint.load_tensors(path)` | `Result` |
| gerar tokens | `model.generate(ids, n, temp, seed)` | `list[int]` |
| ler pesos GGUF | `gguf.info` / `gguf.load` | `Result<map>` / `Result<Tensor>` |
| ler/correr ONNX | `onnx.info` / `onnx.load` / `onnx.run` | `Result` |

---

Ver também: [`MODULES.md`](MODULES.md) (catálogo completo: `llama`, `gpt`, `spm`,
`bpe`, `gguf`, `onnx`, `kvcache`, `nn`, `quant`), [`BUILD-AN-LLM.md`](BUILD-AN-LLM.md)
(treinar do zero) e os [AEPs](aep/) (arquitetura e roadmap).
