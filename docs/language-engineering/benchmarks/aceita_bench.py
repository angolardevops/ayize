"""Ensaio de aceitação do `ayize bench`: falsos alarmes com o mesmo código, e deteção de +10 % de trabalho.

    python3 -I aceita_bench.py <ayize> [pares] [target-ms]

Cada par guarda uma baseline, volta a medir o mesmo programa e mede outro com 10 % mais iterações.
Alvo, com a máquina parada: >= 95 % sem diferença no primeiro caso, e o atraso detetado no segundo.
"""
import os, re, subprocess, sys, tempfile

ayize = os.path.abspath(sys.argv[1])
pares = int(sys.argv[2]) if len(sys.argv) > 2 else 20
alvo = sys.argv[3] if len(sys.argv) > 3 else "100"


def programa(n):
    return f"""fn bench_conta() {{ let mut s = 0  for i in 0..{5 * n} {{ s = (s + i * 7) % 1000003 }} }}
fn bench_mapa() {{ let m = {{}}  for i in 0..{n} {{ m["k" + str(i)] = i }} }}
fn f(n) {{ if n < 2 {{ return n }}  return f(n - 1) + f(n - 2) }}
fn bench_chama() {{ for i in 0..{n // 50} {{ f(6) }} }}
"""


with tempfile.TemporaryDirectory() as d:

    def mede(n, *args):
        with open(f"{d}/b.az", "w") as f:
            f.write(programa(n))
        r = subprocess.run([ayize, "bench", "b.az", "--target-ms", alvo, *args], cwd=d, capture_output=True, text=True)
        return re.findall(r" → .*%  (.+)$", r.stdout, re.M)

    print("carga antes:", os.getloadavg()[0])
    igual, dez = [], []
    for _ in range(pares):
        mede(1000, "--save-baseline", "a")
        igual += mede(1000, "--baseline", "a")
        dez += mede(1100, "--baseline", "a")
    print("carga depois:", os.getloadavg()[0])

alarmes = sum(x in ("SLOWER", "faster") for x in igual)
print(f"mesmo código: {len(igual) - alarmes}/{len(igual)} sem diferença ({100 * (1 - alarmes / len(igual)):.0f} %)")
print(f"+10 % de trabalho: {dez.count('SLOWER')}/{len(dez)} detetados ({100 * dez.count('SLOWER') / len(dez):.0f} %)")
