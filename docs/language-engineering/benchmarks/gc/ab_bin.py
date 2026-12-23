# A/B emparelhado entre DOIS binários (AEP-0032 F2): o anterior (sem colector por omissão nem
# alocador que conta) e o novo, cada um com a sua omissão (sem AYIZE_GC no ambiente). Em cada
# ronda corre o mesmo .az com os dois, em ordem alternada; a métrica é a razão novo/anterior
# DENTRO da ronda (cancela a deriva de carga da máquina), com IC 95 % por bootstrap.
# Uso: python3 ab_bin.py <anterior> <novo> <saida.json> <rondas> <ficheiros.az...>
import json, os, random, resource, statistics, subprocess, sys
A = sys.argv[1]; B = sys.argv[2]; out = sys.argv[3]; rounds = int(sys.argv[4]); files = sys.argv[5:]
rng = random.Random(42)
env = dict(os.environ); env.pop("AYIZE_GC", None)
def run(f, b):
    # Tempo de CPU do processo filho (user + sys): resiste à carga da máquina melhor do que o relógio.
    a = resource.getrusage(resource.RUSAGE_CHILDREN)
    subprocess.run([b, "run", f], env=env, stdout=subprocess.DEVNULL, check=True)
    b_ = resource.getrusage(resource.RUSAGE_CHILDREN)
    return (b_.ru_utime + b_.ru_stime - a.ru_utime - a.ru_stime) * 1e3
res = []
for f in files:
    run(f, A); run(f, B)  # aquecimento
    old, new, ratio = [], [], []
    for r in range(rounds):
        order = [A, B] if r % 2 == 0 else [B, A]
        m = {b: run(f, b) for b in order}
        old.append(m[A]); new.append(m[B]); ratio.append(m[B] / m[A])
    boot = sorted(statistics.median(rng.choices(ratio, k=len(ratio))) for _ in range(2000))
    e = {"workload": os.path.basename(f), "rounds": rounds, "old_ms": old, "new_ms": new,
         "old_median_ms": statistics.median(old), "new_median_ms": statistics.median(new),
         "ratio_median": statistics.median(ratio), "ratio_ci95": [boot[50], boot[1949]]}
    res.append(e)
    print(f"{e['workload']:>18}: anterior {e['old_median_ms']:.1f} ms, novo {e['new_median_ms']:.1f} ms, "
          f"novo/anterior {e['ratio_median']:.3f} [{boot[50]:.3f}–{boot[1949]:.3f}]", flush=True)
json.dump({"tool": "ab_bin.py (A/B emparelhado entre binários)", "metric": "cpu_ms", "results": res}, open(out, "w"), indent=1)
