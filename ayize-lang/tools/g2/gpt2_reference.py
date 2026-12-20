"""Logits de referência do GPT-2 (HuggingFace transformers) para o portão G2 (ADR-0010).

Ferramenta de desenvolvimento: NÃO é dependência da Ayize. Corre num ambiente isolado com
`torch` e `transformers`, sobre um directório com os ficheiros do `openai-community/gpt2`
(config.json, model.safetensors, vocab.json, merges.txt).

    python gpt2_reference.py <dir_gpt2> <saida_prefixo> [texto]

Escreve:
  <saida>.json      ids do texto (tokenizer HF) + forma dos logits + versões
  <saida>.f32.bin   logits [seq, vocab] da referência em float32 (little-endian f64)
  <saida>.f64.bin   os mesmos, com o modelo convertido para float64
Comparar com `cargo run --release -p ayize-stdlib --example gpt2_hf_check`.
"""
import json
import struct
import sys

import torch
import transformers
from transformers import GPT2LMHeadModel, GPT2TokenizerFast

TEXT = "The Ayize language trains and serves models on the hardware you already have, and"


def main():
    src, out = sys.argv[1], sys.argv[2]
    text = sys.argv[3] if len(sys.argv) > 3 else TEXT
    tok = GPT2TokenizerFast.from_pretrained(src)
    ids = tok(text)["input_ids"]
    model = GPT2LMHeadModel.from_pretrained(src, dtype=torch.float32).eval()
    x = torch.tensor([ids])
    with torch.no_grad():
        l32 = model(x).logits[0]
        l64 = model.double()(x).logits[0]
    for name, t in (("f32", l32), ("f64", l64)):
        with open(f"{out}.{name}.bin", "wb") as f:
            f.write(struct.pack(f"<{t.numel()}d", *t.double().flatten().tolist()))
    meta = {
        "text": text,
        "ids": ids,
        "shape": list(l32.shape),
        "torch": torch.__version__,
        "transformers": transformers.__version__,
        "argmax_last_f32": int(l32[-1].argmax()),
        "argmax_last_token": tok.decode([int(l32[-1].argmax())]),
    }
    with open(f"{out}.json", "w") as f:
        json.dump(meta, f, indent=1)
    print(json.dumps({k: meta[k] for k in ("shape", "argmax_last_f32", "argmax_last_token")}))


if __name__ == "__main__":
    main()
