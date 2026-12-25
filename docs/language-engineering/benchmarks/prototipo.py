"""LE-016, passo 3: os dois motores do protótipo contra o avaliador e o CPython.

    cargo build --release -p ayize-cli
    cargo build --release -p ayize-interp --features proto --example proto
    python3 prototipo.py <ayize> <proto> <saida.json> [amostras]

Tempo de CPU (user+sys) do processo inteiro, com as implementações intercaladas em ordem rotativa.
"""
import json, os, platform, statistics, subprocess, sys

ayize, proto, saida = sys.argv[1:4]
n = int(sys.argv[4]) if len(sys.argv) > 4 else 9
aqui = os.path.dirname(os.path.abspath(__file__))


def corre(cmd):
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    out = p.stdout.read()
    _, st, r = os.wait4(p.pid, 0)
    assert st == 0, cmd
    return r.ru_utime + r.ru_stime, out


res = {}
for w in ("fib", "loop", "floats", "matmul"):
    az, py = f"{aqui}/az/{w}.az", f"{aqui}/py/{w}.py"
    impl = {"avaliador": [ayize, "run", az], "B-bytecode": [proto, "b", az], "C-closures": [proto, "c", az]}
    if os.path.exists(py):
        impl["cpython"] = [sys.executable, "-I", py]
    nomes, t, saidas = list(impl), {k: [] for k in impl}, set()
    for i in range(n + 1):
        for k in nomes[i % len(nomes):] + nomes[: i % len(nomes)]:
            c, out = corre(impl[k])
            saidas.add(out)
            if i:  # a primeira volta é de aquecimento
                t[k].append(round(c, 4))
    assert len(saidas) == 1, (w, saidas)
    med = {k: round(statistics.median(v), 4) for k, v in t.items()}
    res[w] = {"cpu_s": t, "mediana_s": med}
    print(w, {k: f"{v * 1000:.0f} ms" for k, v in med.items()})
commit = subprocess.run(["git", "-C", aqui, "rev-parse", "--short=8", "HEAD"], capture_output=True, text=True).stdout.strip()
json.dump({"metrica": "CPU user+sys, processo inteiro", "amostras": n, "commit": commit, "plataforma": platform.platform(),
           "python": platform.python_version(), "resultados": res}, open(saida, "w"), indent=1)
