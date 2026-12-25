"""LE-016, passo 4: o mesmo binário no avaliador de árvore, na omissão (com bytecode) e contra o CPython.

    cargo build --release -p ayize-cli
    python3 motores.py <ayize> <saida.json> [amostras]

Tempo de CPU (user+sys) do processo inteiro, com as implementações intercaladas em ordem rotativa.
"""
import json, os, platform, statistics, subprocess, sys, tempfile

ayize, saida = sys.argv[1:3]
n = int(sys.argv[3]) if len(sys.argv) > 3 else 9
aqui = os.path.dirname(os.path.abspath(__file__))
PROGRAMAS = ("fib", "loop", "floats", "matmul", "metodos", "palavras", "resultados", "collections", "strings", "closures", "chan", "spawn")


def corre(cmd, motor=None):
    env = {k: v for k, v in os.environ.items() if k != "AYIZE_ENGINE"}
    if motor:
        env["AYIZE_ENGINE"] = motor
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
    out = p.stdout.read()
    _, st, r = os.wait4(p.pid, 0)
    assert st == 0, cmd
    rss = r.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    return r.ru_utime + r.ru_stime, out, rss


res = {}
for w in PROGRAMAS:
    az, py = f"{aqui}/az/{w}.az", f"{aqui}/py/{w}.py"
    impl = {"arvore": ([ayize, "run", az], "tree"), "omissao": ([ayize, "run", az], None)}
    if os.path.exists(py):
        impl["cpython"] = ([sys.executable, "-I", py], None)
    nomes, t, saidas = list(impl), {k: [] for k in impl}, set()
    for i in range(n + 1):
        for k in nomes[i % len(nomes):] + nomes[: i % len(nomes)]:
            c, out, _ = corre(*impl[k])
            saidas.add(out)
            if i:  # a primeira volta é de aquecimento
                t[k].append(round(c, 4))
    assert len(saidas) == 1, (w, saidas)
    med = {k: round(statistics.median(v), 4) for k, v in t.items()}
    res[w] = {"cpu_s": t, "mediana_s": med}
    print(f"{w:12}", {k: f"{v * 1000:.0f} ms" for k, v in med.items()}, f"{med['arvore'] / med['omissao']:.2f}x", flush=True)

# Memória de uma chamada: o que a recursão a 9000 níveis acrescenta à de 10.
memoria = {}
with tempfile.TemporaryDirectory() as d:
    def rss(prof, motor):
        f = f"{d}/r{prof}.az"
        open(f, "w").write(f"fn r(n) {{ if n == 0 {{ return 0 }} return 1 + r(n - 1) }}\nfn main() {{ print(r({prof})) }}\n")
        return statistics.median(corre([ayize, "run", f], motor)[2] for _ in range(5))
    for nome, motor in (("arvore", "tree"), ("bytecode", "bytecode")):
        memoria[nome] = round((rss(9000, motor) - rss(10, motor)) / 8990)
print("bytes por chamada", memoria)
commit = subprocess.run(["git", "-C", aqui, "rev-parse", "--short=8", "HEAD"], capture_output=True, text=True).stdout.strip()
json.dump({"metrica": "CPU user+sys, processo inteiro", "amostras": n, "commit": commit, "plataforma": platform.platform(),
           "python": platform.python_version(), "resultados": res, "bytes_por_chamada": memoria}, open(saida, "w"), indent=1)
