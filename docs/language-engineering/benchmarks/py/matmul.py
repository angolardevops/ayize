# matmul ingénuo 120x120 sobre listas planas (o mesmo algoritmo em Ayize, Rust e Go)
def main():
    n = 120
    a = [float(i % 13) for i in range(n * n)]
    b = [float(i % 7) for i in range(n * n)]
    c = [0.0] * (n * n)
    for i in range(n):
        for k in range(n):
            aik = a[i * n + k]
            for j in range(n):
                c[i * n + j] += aik * b[k * n + j]
    print(sum(c))


main()
