# matmul 512x512 só com listas: a referência assimétrica de az/tensor.az. O par justo é py_numpy/tensor.py.
def main():
    n = 512
    a = [[1.0] * n for _ in range(n)]
    b = [[1.0] * n for _ in range(n)]
    c = []
    for row in a:
        acc = [0.0] * n
        for aik, b_row in zip(row, b):
            acc = [x + aik * y for x, y in zip(acc, b_row)]
        c.append(acc)
    print(c[0][0])


main()
