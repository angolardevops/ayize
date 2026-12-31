#!/usr/bin/env python3
"""Compara o `ayize-decimal` com o `decimal` do Python, em contas ao acaso com semente fixa.

    cargo build --release -p ayize-decimal --example oraculo
    python3 -I tools/oraculo.py ../../target/release/examples/oraculo 1000000
    python3 -I tools/oraculo.py --escrever tests/oraculo.txt 3000

O Python calcula com 4000 algarismos, e só depois se pergunta o que cabe no tipo da Ayize.
"""
import random
import subprocess
import sys
from decimal import (ROUND_CEILING, ROUND_DOWN, ROUND_FLOOR, ROUND_HALF_DOWN, ROUND_HALF_EVEN, ROUND_HALF_UP,
                     ROUND_UP, Context, Decimal)

WIDE = Context(prec=4000, Emax=999999, Emin=-999999)
MAX = 2**96 - 1
MODES = {"half_even": ROUND_HALF_EVEN, "half_up": ROUND_HALF_UP, "half_down": ROUND_HALF_DOWN, "up": ROUND_UP,
         "down": ROUND_DOWN, "ceil": ROUND_CEILING, "floor": ROUND_FLOOR}


def text(x):
    s = format(x, "f")
    if "." in s:
        s = s.rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s


def exact(x):
    """`x`, se couber sem arredondar."""
    s = text(x).lstrip("-")
    whole, _, frac = s.partition(".")
    return text(x) if len(frac) <= 28 and int(whole + frac) <= MAX else "Inexact"


def places(x, dp, mode):
    return exact(x.quantize(Decimal(1).scaleb(-dp), MODES[mode], WIDE))


def divide(a, b):
    """Com as casas que couberem."""
    q = WIDE.divide(a, b)
    for dp in range(28, -1, -1):
        r = q.quantize(Decimal(1).scaleb(-dp), ROUND_HALF_EVEN, WIDE)
        if abs(int(r.scaleb(dp, WIDE))) <= MAX:
            return text(r)
    return "Inexact"


def divide_scale(a, b):
    """A mesma conta, com os zeros à direita que o `decimal` do Python daria."""
    s = divide(a, b)
    if s == "Inexact":
        return s
    q, scale = Decimal(s), len(s.partition(".")[2])
    want = max(0, b.as_tuple().exponent - a.as_tuple().exponent)
    while scale < want and abs(int(q.scaleb(scale + 1, WIDE))) <= MAX:
        scale += 1
    return format(q.quantize(Decimal(1).scaleb(-scale), ROUND_HALF_EVEN, WIDE), "f")


def number(rng, digits=28):
    m = rng.randrange(10 ** rng.randrange(1, digits + 1))
    if rng.random() < 0.2:  # muitos zeros à direita
        m = m // 10**6 * 10**6
    x = Decimal(m).scaleb(-rng.randrange(0, 29))
    return -x if rng.random() < 0.3 else x


def case(rng):
    op = rng.choice(["add", "sub", "mul", "mul", "div", "divs", "rem", "cmp", "round", "mulr", "divr", "pow"])
    a, b = number(rng), number(rng, rng.choice([6, 28]))
    dp, mode = rng.randrange(0, 29), rng.choice(list(MODES))
    if op in ("div", "divs", "rem", "divr") and b == 0:
        b = Decimal(3)
    if op == "pow":
        a, b, dp = Decimal(rng.randrange(1, 20000)).scaleb(-4), Decimal(rng.randrange(0, 200)), rng.randrange(0, 13)
    if op in ("round", "mulr") and rng.random() < 0.3:  # mesmo a meio
        dp = rng.randrange(0, 10)
        a, b = Decimal(rng.randrange(10**6) * 10 + 5).scaleb(-dp - 1), Decimal(1)
    want = {
        "add": lambda: exact(WIDE.add(a, b)),
        "sub": lambda: exact(WIDE.subtract(a, b)),
        "mul": lambda: exact(WIDE.multiply(a, b)),
        "div": lambda: divide(a, b),
        "divs": lambda: divide_scale(a, b),
        "rem": lambda: exact(WIDE.remainder(a, b)),
        "cmp": lambda: "Less" if a < b else "Greater" if a > b else "Equal",
        "round": lambda: places(a, dp, mode),
        "mulr": lambda: places(WIDE.multiply(a, b), dp, mode),
        "divr": lambda: places(WIDE.divide(a, b), dp, mode),
        "pow": lambda: places(WIDE.power(a, b), dp, mode),
    }[op]()
    line = f"{op} {format(a, 'f')} {format(b, 'f')}"
    return (line if op in ("add", "sub", "mul", "div", "rem", "cmp") else f"{line} {dp} {mode}"), want


def main():
    rng = random.Random(74)
    if sys.argv[1] == "--escrever":
        with open(sys.argv[2], "w", encoding="utf-8") as f:
            f.write("# Gerado por tools/oraculo.py --escrever. Não editar.\n")
            f.writelines(f"{a} = {b}\n" for a, b in (case(rng) for _ in range(int(sys.argv[3]))))
        return
    cases = [case(rng) for _ in range(int(sys.argv[2]))]
    out = subprocess.run([sys.argv[1]], input="\n".join(a for a, _ in cases), capture_output=True, text=True, check=True)
    got = out.stdout.splitlines()
    wrong = [(a, w, g) for (a, w), g in zip(cases, got) if w != g]
    print(f"{len(got)} contas, {sum(w == 'Inexact' for _, w in cases)} que não cabem, {len(wrong)} diferentes")
    for a, w, g in wrong[:10]:
        print(f"  {a}\n    python: {w}\n    ayize:  {g}")
    sys.exit(bool(wrong) or len(got) != len(cases))


if __name__ == "__main__":
    main()
