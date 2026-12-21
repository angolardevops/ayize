"""Referência de um tokenizer SentencePiece (Llama-2) para validar o `spm` da Ayize.

Ferramenta de desenvolvimento: NÃO é dependência da Ayize. Precisa dos pacotes `sentencepiece`
e `tokenizers`. Grava, para cada caso, os ids da biblioteca original da Google
(`SentencePieceProcessor.encode`, sem BOS/EOS) e o `decode` dela; e, se houver `tokenizer.json`, os do
`tokenizers` do HuggingFace (`encode(text, add_special_tokens=False)`).

    python spm_reference.py <dir com tokenizer.model [e tokenizer.json]> <saida.json> [corpus...]

O corpus é o de `tokenizer_reference.py` (casos difíceis, varredura Unicode, parágrafos dos
ficheiros dados), mais cada *piece* do vocabulário, descodificada.
"""
import json
import os
import sys

import sentencepiece
import tokenizers
from tokenizers import Tokenizer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from bpe_reference import EDGE, paragraphs  # noqa: E402
from tokenizer_reference import LLAMA3_EDGE, unicode_sweep  # noqa: E402

SPM_EDGE = [
    " leading space", "double  space", "trailing space ", "\u2581literal meta-space",
    "<s>not a control token</s>", "<unk>", "byte fallback: \u0000\u0001\u007f \U0001F9E0 \uFFFF",
    # Mistral v0.3: tokens de controlo do formato de chat e das ferramentas.
    "[INST] What is 2+2? [/INST]", "[AVAILABLE_TOOLS][TOOL_CALLS] [TOOL_RESULTS]x[/TOOL_RESULTS]",
]


def main():
    src, out, files = sys.argv[1], sys.argv[2], sys.argv[3:]
    sp = sentencepiece.SentencePieceProcessor(model_file=os.path.join(src, "tokenizer.model"))
    hf_path = os.path.join(src, "tokenizer.json")
    hf = Tokenizer.from_file(hf_path) if os.path.exists(hf_path) else None
    cases = [{"source": "edge", "text": t} for t in EDGE + LLAMA3_EDGE + SPM_EDGE]
    cases += [{"source": "unicode", "text": t} for t in unicode_sweep()]
    for i in range(sp.get_piece_size()):
        if sp.is_control(i) or sp.is_unknown(i) or sp.is_byte(i):
            continue
        cases.append({"source": "vocab", "text": sp.decode([i])})
    for f in files:
        try:
            cases += [{"source": os.path.basename(f), "text": p} for p in paragraphs(f)]
        except UnicodeDecodeError:
            continue
    for c in cases:
        c["ids"] = sp.encode(c["text"])
        # O `▁` escrito no texto volta como espaço: o round-trip compara com isto, não com o texto.
        c["decoded"] = sp.decode(c["ids"])
        if hf is not None:
            c["hf_ids"] = hf.encode(c["text"], add_special_tokens=False).ids
    meta = {
        "sentencepiece": sentencepiece.__version__,
        "tokenizers": tokenizers.__version__,
        "cases": cases,
    }
    with open(out, "w", encoding="utf-8") as f:
        json.dump(meta, f, ensure_ascii=False)
    diff = sum(1 for c in cases if "hf_ids" in c and c["hf_ids"] != c["ids"])
    print(json.dumps({"cases": len(cases), "tokens": sum(len(c["ids"]) for c in cases),
                      "hf_vs_sentencepiece_different": diff}))


if __name__ == "__main__":
    main()
