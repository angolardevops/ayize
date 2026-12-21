"""Referência genérica de um `tokenizer.json` (HuggingFace `tokenizers`) para validar o BPE da Ayize.

Ferramenta de desenvolvimento: NÃO é dependência da Ayize. Só precisa do pacote `tokenizers`.
Grava, para cada caso, as *pieces* do pré-tokenizador (`pre_tokenize_str`) e os ids de
`encode(text, add_special_tokens=False)` — a Ayize não acrescenta o BOS do `post_processor`.

    python tokenizer_reference.py <tokenizer.json> <saida.json> [ficheiros de corpus...]

O corpus é: os casos difíceis de `bpe_reference.py` + casos próprios do Llama-3 + uma varredura
Unicode (cada ponto de código atribuído até U+2FFFF, em contexto de letras, números,
espaços e pontuação) + cada token do vocabulário, descodificado (apanha o `ignore_merges`
do Llama-3: 588 tokens só saem inteiros com ele) + cada parágrafo dos ficheiros dados.
"""
import json
import os
import sys
import unicodedata

import tokenizers
from tokenizers import Tokenizer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from bpe_reference import EDGE, paragraphs  # noqa: E402

LLAMA3_EDGE = [
    "\r\n", "a\r\nb", "x \r\n\r\n  y", " \n x", "\n\n\nfoo", "foo\n\n\n", "  \n  \n  bar",
    "1234567 12 123 1 0.001 3,141,592", "'S 'Re 'VE 'Ll 'D 'M 'T 'sup 'hello", "!!!\n\n", " ??\r\n",
    "\tword \u3000ideographic space", "a1b2c3 ab12cd345", "$100 #tag @user (paren)",
    "<|begin_of_text|>Hello<|eot_id|>", "<|start_header_id|>user<|end_header_id|>\n\nHi",
    # Llama-3.1: chamadas de ferramentas e padding.
    "<|python_tag|>print(1)<|eom_id|>", "x<|finetune_right_pad_id|><|finetune_right_pad_id|>",
]


def unicode_sweep():
    chunk = []
    for cp in range(0x20, 0x30000):
        if 0xD800 <= cp <= 0xDFFF:
            continue
        ch = chr(cp)
        if unicodedata.category(ch) in ("Cn", "Cs", "Co"):
            continue
        chunk.append(f"a{ch}b {ch}1{ch} {ch}{ch}\n{ch}.")
        if len(chunk) == 32:
            yield " ".join(chunk)
            chunk = []
    if chunk:
        yield " ".join(chunk)


def main():
    path, out, files = sys.argv[1], sys.argv[2], sys.argv[3:]
    tok = Tokenizer.from_file(path)
    pre = tok.pre_tokenizer
    cases = [{"source": "edge", "text": t} for t in EDGE + LLAMA3_EDGE]
    cases += [{"source": "unicode", "text": t} for t in unicode_sweep()]
    for i in sorted(tok.get_vocab(with_added_tokens=False).values()):
        t = tok.decode([i])
        if "\ufffd" not in t:  # tokens que são só um pedaço de um carácter UTF-8
            cases.append({"source": "vocab", "text": t})
    for f in files:
        try:
            cases += [{"source": os.path.basename(f), "text": p} for p in paragraphs(f)]
        except UnicodeDecodeError:
            continue
    for c in cases:
        c["ids"] = tok.encode(c["text"], add_special_tokens=False).ids
        if pre is not None:
            # As pieces vêm em byte-level (`Ġ` = espaço); a Ayize compara texto, por isso
            # cortamos o texto original pelos offsets.
            c["pieces"] = [c["text"][a:b] for _, (a, b) in pre.pre_tokenize_str(c["text"])]
    meta = {"tokenizers": tokenizers.__version__, "unicode": unicodedata.unidata_version, "cases": cases}
    with open(out, "w", encoding="utf-8") as f:
        json.dump(meta, f, ensure_ascii=False)
    print(json.dumps({"cases": len(cases), "tokens": sum(len(c["ids"]) for c in cases)}))


if __name__ == "__main__":
    main()
