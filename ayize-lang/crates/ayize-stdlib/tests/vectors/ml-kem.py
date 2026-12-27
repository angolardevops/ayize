"""Escreve ml-kem-768.txt a partir dos vectores do NIST e do Wycheproof (origem no README).

    python3 ml-kem.py PASTA [N] > ml-kem-768.txt

Ficam N casos (3 por omissão) de cada tipo de comentário; com N = 0 ficam todos. As linhas:

    keygen   semente, SHA-256(pública)
    encaps   pública, m, SHA-256(cápsula), segredo
    badkey   uma pública que tem de ser recusada
    decaps   semente, cápsula, segredo
    expanded secreta de 2400 bytes, cápsula, segredo
"""
import collections, hashlib, json, re, sys

folder, limit = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 3
seen = collections.Counter()


def load(name):
    return [(g, t) for g in json.load(open(f"{folder}/{name}"))["testGroups"] for t in g["tests"]]


def sha(h):
    return hashlib.sha256(bytes.fromhex(h)).hexdigest()


def write(why, kind, *fields):
    key = (kind, re.sub(r"\d+", "", why))
    seen[key] += 1
    if limit == 0 or seen[key] <= limit or kind == "keygen" or key[1].startswith("nist"):
        print(kind, *(f.lower() for f in fields))


for _, t in load("mlkem_768_keygen_seed_test.json"):
    write("", "keygen", t["seed"], sha(t["ek"]))
for _, t in load("mlkem_768_encaps_test.json"):
    why = t.get("comment", "") + " ".join(t.get("flags", []))
    if t["result"] == "valid":
        write(why, "encaps", t["ek"], t["m"], sha(t["c"]), t["K"])
    else:
        write(why, "badkey", t["ek"])
for _, t in load("mlkem_768_test.json"):
    if t["result"] == "valid":  # Os inválidos são tamanhos errados, que o tipo não deixa construir.
        write(t.get("comment", ""), "decaps", t["seed"], t["c"], t["K"])
for g, t in load("ML-KEM-keyGen-FIPS203.json"):
    if g["parameterSet"] == "ML-KEM-768":
        write("nist", "keygen", t["d"] + t["z"], sha(t["ek"]))
for g, t in load("ML-KEM-encapDecap-FIPS203.json"):
    if g["parameterSet"] != "ML-KEM-768":
        continue
    if g["function"] == "encapsulation":
        write("nist", "encaps", t["ek"], t["m"], sha(t["c"]), t["k"])
    elif g["function"] == "decapsulation":
        write("nist", "expanded", t["dk"], t["c"], t["k"])
    elif g["function"] == "encapsulationKeyCheck" and not t["testPassed"]:
        write("nist", "badkey", t["ek"])
