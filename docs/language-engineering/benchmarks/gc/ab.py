# A/B emparelhado: em cada ronda corre o mesmo .az com e sem AYIZE_GC=1, em ordem alternada;
# a métrica é a razão on/off DENTRO da ronda (cancela a deriva de carga da máquina).
import json, os, random, statistics, subprocess, sys, time
B = sys.argv[1]; out = sys.argv[2]; rounds = int(sys.argv[3]); files = sys.argv[4:]
rng = random.Random(42)
def run(f, gc):
    # Explícito nos dois lados: desde a F2 o colector está ligado por omissão.
    env = dict(os.environ); env["AYIZE_GC"] = "1" if gc else "0"
    t = time.perf_counter()
    subprocess.run([B, "run", f], env=env, stdout=subprocess.DEVNULL, check=True)
    return (time.perf_counter() - t) * 1e3
res = []
for f in files:
    run(f, False); run(f, True)  # aquecimento
    off, on, ratio = [], [], []
    for r in range(rounds):
        order = [False, True] if r % 2 == 0 else [True, False]
        m = {g: run(f, g) for g in order}
        off.append(m[False]); on.append(m[True]); ratio.append(m[True] / m[False])
    boot = sorted(statistics.median(rng.choices(ratio, k=len(ratio))) for _ in range(2000))
    e = {"workload": os.path.basename(f), "rounds": rounds, "off_ms": off, "on_ms": on,
         "off_median_ms": statistics.median(off), "on_median_ms": statistics.median(on),
         "ratio_median": statistics.median(ratio), "ratio_ci95": [boot[50], boot[1949]]}
    res.append(e)
    print(f"{e['workload']:>18}: off {e['off_median_ms']:.1f} ms, on {e['on_median_ms']:.1f} ms, "
          f"on/off {e['ratio_median']:.3f} [{boot[50]:.3f}–{boot[1949]:.3f}]", flush=True)
json.dump({"tool": "ab.py (A/B emparelhado AYIZE_GC=0/1)", "results": res}, open(out, "w"), indent=1)
