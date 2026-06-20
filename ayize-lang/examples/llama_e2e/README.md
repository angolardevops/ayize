# Fixtures do exemplo `llama_e2e`

Artefactos reais do ecossistema HuggingFace usados por
[`../llama_e2e.az`](../llama_e2e.az) para demonstrar o pipeline texto↔modelo de ponta a
ponta na Ayize.

- **`model.safetensors`** + `config.json` — um Llama pequeno (vocab 400, d 64, 2 camadas,
  4 cabeças de query / 2 KV — GQA), gerado com o `transformers` (pesos aleatórios). Foi
  gravado por `LlamaForCausalLM.save_pretrained(..., safe_serialization=True)`.
- **`tokenizer.model`** — tokenizer SentencePiece (BPE + `byte_fallback`, vocab 400),
  treinado com a lib `sentencepiece`. O `vocab_size` coincide com o do modelo para que os
  *ids* sejam válidos.

O modelo tem **pesos aleatórios** (não foi treinado), por isso o texto gerado é sem
sentido — o objetivo do exemplo é mostrar o **pipeline completo** a correr: SentencePiece
`encode` → `llama.load_hf` + `generate` → SentencePiece `decode`. A correção de cada peça
está validada *bit-a-bit* contra `transformers`/`sentencepiece` nos testes
(`crates/ayize-stdlib/tests/fixtures/`).
