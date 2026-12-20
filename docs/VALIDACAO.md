# Validação contra implementações de referência

Cada linha aqui é uma comparação reproduzível entre a Ayize e uma implementação de referência
pública, com o commit, as versões e o comando. Uma comparação só entra com o resultado medido.

## G2, parte 1: logits do GPT-2 124M (2026-12-21)

**Resultado: passa.** Os logits do `Gpt` da Ayize, carregado com os pesos publicados do GPT-2,
coincidem com os do HuggingFace transformers.

| | |
|---|---|
| Commit | `8ffa5189b183` |
| Pesos | `openai-community/gpt2`, `model.safetensors` (548 105 171 bytes, F32) |
| Referência | transformers 4.57.6, torch 2.8.0 (CPU), `GPT2LMHeadModel` |
| Entrada | 16 tokens: "The Ayize language trains and serves models on the hardware you already have, and" |
| Modelo da Ayize | `Gpt::from_gpt2_hf`: 124 439 808 parâmetros, cabeça partilhada, tensores `f64` |

| Comparação | max \|Δ\| | média \|Δ\| | Mesmo token mais provável nas 16 posições |
|---|---:|---:|:---:|
| contra a referência em float64 | 3,8·10⁻¹³ | 9,2·10⁻¹⁴ | sim |
| contra a referência em float32 (critério: ±1e-3) | 3,6·10⁻⁴ | 5,6·10⁻⁵ | sim |

Como ler:

- **A equivalência é exacta.** Contra a referência em float64, a diferença está no limite da
  precisão numérica. Os 3,6·10⁻⁴ contra a float32 são o erro de arredondamento da própria
  referência em f32, não da Ayize.
- **Encontrou e corrigiu um erro.** A constante √(2/π) da GELU estava truncada (0,7978846) e dava
  4,4·10⁻⁶ de diferença. Com o valor exacto, a diferença desceu para 3,8·10⁻¹³.
- **"Em f32" ainda não se aplica à Ayize.** O núcleo de tensores da Ayize é só `f64` (ADR-0003). O
  critério ±1e-3 foi aplicado aos logits `f64` da Ayize contra a referência f32.
- **Âmbito:** uma frase de 16 tokens, não o contexto inteiro de 1024. Os ids vieram do tokenizer
  do HuggingFace; o BPE da Ayize não foi validado nesta comparação.

O portão G2 completo também exige treinar numa GPU até à loss de referência publicada, com MFU
≥30 %. Essa parte **não foi feita**.

### Reproduzir

Os pesos e o ambiente Python ficam fora do repositório. O `torch` só serve para gerar a
referência; não é uma dependência da Ayize.

```console
$ python3 -m venv ref && ref/bin/pip install torch transformers
$ # descarregar config.json, model.safetensors, vocab.json e merges.txt de
$ # https://huggingface.co/openai-community/gpt2 para gpt2/
$ ref/bin/python ayize-lang/tools/g2/gpt2_reference.py gpt2 r
$ cd ayize-lang && cargo run --release -p ayize-stdlib --example gpt2_hf_check -- ../gpt2 ../r
```

Saída desta corrida:

```text
loaded: 124439808 params, vocab 50257, d 768, ctx 1024, layers 12 (0.6 s)
forward: 16 tokens in 0.15 s
vs reference f64: max |Δ| = 3.837e-13 (token 7, id 27571), mean |Δ| = 9.170e-14, argmax equal at every position: true
vs reference f32: max |Δ| = 3.559e-4 (token 11, id 25038), mean |Δ| = 5.592e-5, argmax equal at every position: true, tolerance 1e-3
argmax of the last position: id 340
G2 logits: PASS
```
