# 200k inserções num dicionário (chaves string) + 200k lookups + sort de 200k ints
def main():
    n = 200_000
    m = {}
    for i in range(n):
        m[f"k{i}"] = i
    s = 0
    for i in range(n):
        s += m[f"k{i}"]
    xs = [(i * 7919) % n for i in range(n)]
    ys = sorted(xs)
    print(s)
    print(ys[n - 1])


main()
