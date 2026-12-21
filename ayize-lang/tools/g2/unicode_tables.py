"""Gera `crates/ayize-stdlib/src/unicode_tables.rs`: as classes `\\p{L}`, `\\p{N}` e `\\s` tal
como o Oniguruma do `tokenizers` (HuggingFace) as vê — é ele que corre as regexes de
pré-tokenização do GPT-2 e do Llama-3, e o `is_alphabetic`/`is_numeric` do Rust não coincidem
com elas (marcas combinantes, numerais romanos, …).

Ferramenta de desenvolvimento: NÃO é dependência da Ayize. Só precisa do pacote `tokenizers`.

    python unicode_tables.py > crates/ayize-stdlib/src/unicode_tables.rs
"""
import sys

import tokenizers
from tokenizers import Regex
from tokenizers.pre_tokenizers import Split

MAX = 0x110000


def members(cls):
    """Os pontos de código que `cls` casa, perguntados ao próprio Oniguruma."""
    split = Split(Regex(cls), behavior="removed")
    out = set()
    step = 4096
    for base in range(0, MAX, step):
        cps = [c for c in range(base, min(base + step, MAX)) if not 0xD800 <= c <= 0xDFFF]
        s = "".join(chr(c) for c in cps)
        kept = set()
        for _, (a, b) in split.pre_tokenize_str(s):
            kept.update(range(a, b))
        out.update(cps[i] for i in range(len(cps)) if i not in kept)
    return out


def ranges(cps):
    rs, start, prev = [], None, None
    for c in sorted(cps):
        if start is None:
            start = prev = c
        elif c == prev + 1:
            prev = c
        else:
            rs.append((start, prev))
            start = prev = c
    if start is not None:
        rs.append((start, prev))
    return rs


def emit(name, doc, rs):
    print(f"/// {doc} ({len(rs)} intervalos).")
    print(f"pub const {name}: &[(u32, u32)] = &[")
    for a, b in rs:
        print(f"    (0x{a:X}, 0x{b:X}),")
    print("];\n")


def main():
    letters, numbers, spaces = members(r"\p{L}"), members(r"\p{N}"), members(r"\s")
    assert not letters & numbers
    print("//! GERADO por `tools/g2/unicode_tables.py` — não editar à mão.")
    print("//!")
    print("//! As classes `\\p{L}`, `\\p{N}` e `\\s` do Oniguruma usado pelo `tokenizers` "
          f"{tokenizers.__version__}: as regexes")
    print("//! de pré-tokenização do GPT-2 e do Llama-3 dependem delas, e o `is_alphabetic`/`is_numeric`")
    print("//! do Rust classificam de outra forma as marcas combinantes e os numerais romanos, por exemplo.\n")
    emit("LETTER", "`\\p{L}`", ranges(letters))
    emit("NUMBER", "`\\p{N}`", ranges(numbers))
    emit("SPACE", "`\\s`", ranges(spaces))
    print("fn contains(table: &[(u32, u32)], c: char) -> bool {")
    print("    let c = c as u32;")
    print("    table")
    print("        .binary_search_by(|&(a, b)| if c < a { std::cmp::Ordering::Greater } else if c > b { std::cmp::Ordering::Less } else { std::cmp::Ordering::Equal })")
    print("        .is_ok()")
    print("}\n")
    for fn, t, d in (("is_letter", "LETTER", "\\\\p{L}"), ("is_number", "NUMBER", "\\\\p{N}"), ("is_space", "SPACE", "\\\\s")):
        print(f"/// `{d.replace(chr(92)*2, chr(92))}` do Oniguruma.")
        print(f"pub fn {fn}(c: char) -> bool {{")
        print(f"    contains({t}, c)")
        print("}\n")
    print(f"letters={len(letters)} numbers={len(numbers)} spaces={len(spaces)}", file=sys.stderr)


if __name__ == "__main__":
    main()
