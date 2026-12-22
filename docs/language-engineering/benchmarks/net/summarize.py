#!/usr/bin/env python3
"""Resume um .jsonl do run_net.sh: mediana, mín e máx entre rondas por (servidor, modo, c)."""
import json, statistics, sys
rows = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
g = {}
for r in rows:
    L = r["load"]; k = (L["mode"], L["conc"], r["server"])
    g.setdefault(k, []).append((L["rps"], L["p99_us"], L["p999_us"], L["errors"], r["server_peak_rss_kib"]))
print("| Modo | c | Servidor | Rondas | req/s mediana [mín–máx] | p99 mediana (µs) | p99.9 mediana (µs) | erros (soma) | RSS servidor máx (MiB) |")
print("|---|---:|---|---:|---:|---:|---:|---:|---:|")
for (mode, c, srv) in sorted(g, key=lambda k: (k[0] != "close", k[1], k[2])):
    v = g[(mode, c, srv)]; rps = [x[0] for x in v]
    print(f"| {mode} | {c} | {srv} | {len(v)} | {statistics.median(rps):,.0f} [{min(rps):,.0f}–{max(rps):,.0f}] | "
          f"{statistics.median(x[1] for x in v):,.0f} | {statistics.median(x[2] for x in v):,.0f} | {sum(x[3] for x in v)} | {max(x[4] for x in v)/1024:.1f} |")
