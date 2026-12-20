"""Ids de referência do tokenizer GPT-2 (HuggingFace `tokenizers`) para validar o BPE da Ayize.

Ferramenta de desenvolvimento: NÃO é dependência da Ayize. Precisa de `transformers` e de um
directório com o tokenizer do `openai-community/gpt2` (vocab.json + merges.txt; o
`tokenizer.json` gera-se com `save_pretrained`, ver abaixo).

    python bpe_reference.py <dir_tokenizer> <saida.json> [ficheiros de corpus...]

O corpus é: casos difíceis escritos à mão + cada parágrafo dos ficheiros dados.
Grava `<dir_tokenizer>/tokenizer.json` se ainda não existir.
"""
import json
import os
import sys

import tokenizers
import transformers
from transformers import GPT2TokenizerFast

EDGE = [
    "",
    " ",
    "   ",
    "\n",
    "\n\n\n",
    "\t\tindented\twith tabs",
    "Hello world",
    " Hello  world   ",
    "trailing spaces   ",
    "line one\nline two\n\n  line four\n",
    "I'm you're he's we've they'll she'd can't",
    "I'M YOU'RE HE'S WE'VE THEY'LL SHE'D CAN'T",
    "'s's 't 'quoted' \"double\"",
    "numbers 1 12 123 1234 12345 3.14159 -42 1e10 0x1F",
    "2026-12-21 10:30:00 +01:00",
    "punctuation!!! ??? ... ,,, ;;; ::: --- ___ ***",
    "a.b,c;d:e!f?g(h)i[j]k{l}m<n>o/p\\q|r",
    "emails a.b@example.com and urls https://example.com/path?x=1&y=2#frag",
    "Olá, coração! Ação, informação, pão, maçã, você, avó, à, É",
    "Ünïcödé çømbïnïng: e\u0301 a\u0300 n\u0303",
    "日本語のテキスト、中文文本，한국어 텍스트",
    "Ελληνικά, Русский текст, العربية, עברית, हिन्दी",
    "emoji 😀 🚀 👨‍👩‍👧 🇵🇹 ❤️",
    "zero\u200bwidth\u00a0nbsp\u2028sep",
    "fn main() {\n    let x: Vec<u32> = vec![1, 2, 3];\n    println!(\"{x:?}\");\n}\n",
    "def f(x):\n\treturn x ** 2  # comment\n",
    "<|endoftext|>",
    "before<|endoftext|>after",
    "     leading spaces",
    "mixed \t \n \r\n whitespace",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
]


def paragraphs(path):
    with open(path, encoding="utf-8", errors="strict") as f:
        text = f.read()
    for p in text.split("\n\n"):
        if p.strip():
            yield p


def main():
    src, out, files = sys.argv[1], sys.argv[2], sys.argv[3:]
    tok = GPT2TokenizerFast.from_pretrained(src)
    if not os.path.exists(os.path.join(src, "tokenizer.json")):
        tok.save_pretrained(src)
    cases = [{"source": "edge", "text": t} for t in EDGE]
    for path in files:
        try:
            cases += [{"source": os.path.basename(path), "text": p} for p in paragraphs(path)]
        except UnicodeDecodeError:
            continue
    for c in cases:
        c["ids"] = tok(c["text"])["input_ids"]
    meta = {
        "transformers": transformers.__version__,
        "tokenizers": tokenizers.__version__,
        "cases": cases,
    }
    with open(out, "w", encoding="utf-8") as f:
        json.dump(meta, f, ensure_ascii=False)
    print(json.dumps({"cases": len(cases), "tokens": sum(len(c["ids"]) for c in cases)}))


if __name__ == "__main__":
    main()
