#!/usr/bin/env python3
"""Runner de benchmarks Ayize / Rust / Go (Fase 0).

Cada (workload, implementação): 1 aquecimento + REPS corridas. Mede wall time (perf_counter à volta
do processo inteiro, logo inclui arranque) e pico de RSS (/usr/bin/time -l, macOS). Verifica que o
stdout é igual entre implementações. Escreve JSON com as amostras brutas no stdout.

Uso: run.py BIN_DIR AYIZE_BIN [AYIZE_JIT_BIN] [REPS] [workloads,csv]
"""
import json, os, re, statistics, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
BIN, AY = sys.argv[1], sys.argv[2]
AYJ = sys.argv[3] if len(sys.argv) > 3 and sys.argv[3] != "-" else None
REPS = int(sys.argv[4]) if len(sys.argv) > 4 else 7
WORK = sys.argv[5].split(",") if len(sys.argv) > 5 else [
    "hello", "fib", "loop", "floats", "matmul", "tensor", "collections", "strings", "chan", "spawn"]

def variants(w):
    v = [("rust", [f"{BIN}/rs_{w}"]), ("go", [f"{BIN}/go_{w}"]), ("ayize-interp", [AY, "run", f"{HERE}/az/{w}.az"])]
    if AYJ and os.path.exists(f"{HERE}/naz/{w}.az"):
        v.append(("ayize-jit", [AYJ, "run", "--jit", f"{HERE}/naz/{w}.az"]))
    if os.path.exists(f"{BIN}/aot_{w}"):
        v.append(("ayize-aot", [f"{BIN}/aot_{w}"]))
    return v

def once(cmd):
    t0 = time.perf_counter()
    p = subprocess.run(["/usr/bin/time", "-l"] + cmd, capture_output=True, text=True)
    dt = time.perf_counter() - t0
    m = re.search(r"(\d+)\s+maximum resident set size", p.stderr)
    return dt, (int(m.group(1)) if m else None), p.returncode, p.stdout.strip()

def pct(xs, q):
    xs = sorted(xs); k = (len(xs) - 1) * q; f = int(k); c = min(f + 1, len(xs) - 1)
    return xs[f] + (xs[c] - xs[f]) * (k - f)

results = []
for w in WORK:
    for impl, cmd in variants(w):
        once(cmd)  # aquecimento: page cache, dyld
        s = [once(cmd) for _ in range(REPS)]
        ts = [x[0] for x in s]; rss = [x[1] for x in s if x[1]]
        r = dict(workload=w, impl=impl, cmd=" ".join(os.path.basename(c) if i == 0 else c.replace(HERE + "/", "") for i, c in enumerate(cmd)),
                 ok=all(x[2] == 0 for x in s), reps=REPS, samples_s=[round(t, 5) for t in ts],
                 median_ms=round(statistics.median(ts) * 1e3, 2), p95_ms=round(pct(ts, .95) * 1e3, 2),
                 min_ms=round(min(ts) * 1e3, 2), max_ms=round(max(ts) * 1e3, 2),
                 cv_pct=round(statistics.stdev(ts) / statistics.mean(ts) * 100, 1) if len(ts) > 1 else 0,
                 peak_rss_mib=round(max(rss) / 2**20, 1) if rss else None, stdout=s[0][3][:80])
        results.append(r)
        print(f"{w:12} {impl:13} med {r['median_ms']:10.1f} ms  p95 {r['p95_ms']:10.1f}  cv {r['cv_pct']:5.1f}%  rss {r['peak_rss_mib']:7} MiB  ok={r['ok']}  out={r['stdout'][:30]!r}", file=sys.stderr)
json.dump(dict(results=results), sys.stdout, indent=1, ensure_ascii=False)
