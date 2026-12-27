# fib(30) recursivo: custo de chamadas de função
def fib(n):
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)


print(fib(30))
