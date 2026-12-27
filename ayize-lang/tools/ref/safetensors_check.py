"""Lê um ficheiro gravado por `checkpoint.save_tensors(..., dtype: "f32")` e confere os valores.

Uso: python3 tools/ref/safetensors_check.py <ficheiro> <nome>=<v1>,<v2>,... [<chave>=<valor> de meta]

Com a biblioteca `safetensors` (e `numpy`) instalada, lê com ela: é o critério do AEP-0045 F3.
Sem ela, lê com o leitor abaixo, escrito a partir da especificação do formato (8 bytes do
tamanho do cabeçalho, o cabeçalho JSON, os dados little-endian). A saída diz qual dos dois leu.
"""
import json
import struct
import sys


def ler_a_mao(caminho):
    with open(caminho, "rb") as f:
        dados = f.read()
    (n,) = struct.unpack("<Q", dados[:8])
    cab = json.loads(dados[8 : 8 + n])
    corpo = dados[8 + n :]
    meta = cab.pop("__metadata__", {})
    out = {}
    for nome, info in cab.items():
        assert info["dtype"] == "F32", info
        a, b = info["data_offsets"]
        k = 1
        for d in info["shape"]:
            k *= d
        assert b - a == 4 * k, (nome, a, b, info["shape"])
        out[nome] = list(struct.unpack("<%df" % k, corpo[a:b]))
    return out, meta


def ler(caminho):
    try:
        from safetensors import safe_open
    except ImportError:
        return ler_a_mao(caminho), "leitor à mão (a biblioteca safetensors não está instalada)"
    out = {}
    with safe_open(caminho, framework="numpy") as f:
        meta = f.metadata() or {}
        for nome in f.keys():
            t = f.get_tensor(nome)
            assert str(t.dtype) == "float32", t.dtype
            out[nome] = [float(x) for x in t.reshape(-1)]
    return (out, meta), "safetensors " + __import__("safetensors").__version__


def main():
    caminho, *pares = sys.argv[1:]
    (tensores, meta), quem = ler(caminho)
    for par in pares:
        k, v = par.split("=", 1)
        if k in tensores:
            quer = [struct.unpack("<f", struct.pack("<f", float(x)))[0] for x in v.split(",")]
            assert tensores[k] == quer, (k, tensores[k], quer)
        else:
            assert meta.get(k) == v, (k, meta)
    print("ok:", quem, "|", ", ".join(sorted(tensores)), "|", meta)


main()
