"""Escreve signatures.txt a partir dos vectores do NIST e do Wycheproof (origem no README).

    python3 signatures.py PASTA [N] > signatures.txt

Do ML-DSA-65 ficam N casos (1 por omissão) de cada tipo de comentário; com N = 0 ficam todos. As linhas:

    key     algoritmo, pública das linhas que se seguem
    valid   mensagem, contexto, assinatura
    invalid mensagem, contexto, assinatura
    keygen  algoritmo, semente, SHA-256(pública)

Os casos «acceptable» do Ed25519 ficam de fora: são os que cada biblioteca decide como quer.
"""
import collections, hashlib, json, re, sys

folder, limit = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 1
seen = collections.Counter()
last = None


def groups(name):
    return json.load(open(f"{folder}/{name}"))["testGroups"]


def write(alg, pk, valid, msg, ctx, sig, why):
    global last
    key = (alg, re.sub(r"\d+", "", why))
    seen[key] += 1
    if alg == "mldsa65" and limit and seen[key] > limit:
        return
    if last != (alg, pk):
        last = (alg, pk)
        print("key", alg, pk.lower())
    print("valid" if valid else "invalid", msg.lower(), ctx.lower(), sig.lower())


for g in groups("ed25519_test.json"):
    for t in g["tests"]:
        if t["result"] != "acceptable":
            write("ed25519", g["publicKey"]["pk"], t["result"] == "valid", t["msg"], "", t["sig"], "")
for g in groups("mldsa_65_verify_test.json"):
    for t in g["tests"]:
        write("mldsa65", g["publicKey"], t["result"] == "valid", t["msg"], t.get("ctx", ""), t["sig"], t["comment"])
for g in groups("ML-DSA-sigVer-FIPS204.json"):
    if (g["parameterSet"], g["signatureInterface"], g["preHash"]) == ("ML-DSA-65", "external", "pure"):
        for t in g["tests"]:
            write("mldsa65", t["pk"], t["testPassed"], t["message"], t["context"], t["signature"], "nist " + t["reason"])
for g in groups("ML-DSA-keyGen-FIPS204.json"):
    if g["parameterSet"] == "ML-DSA-65":
        for t in g["tests"]:
            print("keygen mldsa65", t["seed"].lower(), hashlib.sha256(bytes.fromhex(t["pk"])).hexdigest())
