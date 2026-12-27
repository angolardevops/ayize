# 10M iterações de aritmética inteira. Dentro de uma função: no topo do ficheiro as variáveis são
# globais, e o CPython leva mais do dobro do tempo.
def main():
    acc = 0
    i = 0
    while i < 10_000_000:
        acc = (acc + i * 7) % 1000003
        i += 1
    print(acc)


main()
