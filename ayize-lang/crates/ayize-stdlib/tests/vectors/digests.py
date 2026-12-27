"""Escreve digests.txt a partir dos vectores do NIST (SHA-3) e do BLAKE3 (origem no README).

    python3 digests.py PASTA > digests.txt

Do SHA-3 ficam os casos com bytes inteiros: a Ayize não resume bits soltos. As linhas:

    sha3-256, sha3-512   mensagem, resumo
    blake3               tamanho da mensagem (0, 1, … 250, 0, 1, …), resumo
"""
import json, sys

folder = sys.argv[1]
for n in (256, 512):
    for g in json.load(open(f"{folder}/sha3-{n}.json"))["testGroups"]:
        for t in g["tests"] if g["testType"] == "AFT" else ():
            if t["len"] % 8 == 0:
                print(f"sha3-{n}", t["msg"].lower() if t["len"] else "", t["md"].lower())
for c in json.load(open(f"{folder}/blake3.json"))["cases"]:
    print("blake3", c["input_len"], c["hash"][:64])
