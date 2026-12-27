#!/bin/bash
# Perfil release do projecto (thin-LTO, cgu=1), sem alterações. Regras fixadas antes de medir:
#  net: rejeitada só se Rust/Go c=32 tiverem uma ronda com p99 > 600 / 1071,75 µs.
#  ambas: rejeitadas se aparecer rustc/cargo ou um ayize de outra sessão durante a corrida (amostra a cada 2 s).
#  Desde as 01:35: também rejeitadas se um python/node alheio passar de 30 % de CPU. A g-cpu-3 caiu por isso.
#  A primeira corrida limpa de cada suite é a oficial, passe ou falhe.
S=${S:?pasta de trabalho}
alheio(){ pgrep -x rustc; pgrep -x cargo; ps -Ao pid=,pcpu=,comm= | awk '$2>3' | grep -E '/(ayize|ayize-[^/ ]*|task_guard[^/]*)$' | grep -v -e "$S/r-" -e ayize-lsp; ps -Ao pid=,pcpu=,comm= | awk '$2>30' | grep -iE '(python|node|clippy-driver)\)?$'; }
unset AYIZE_GPU_THRESHOLD AYIZE_PROCS AYIZE_SCHED
cd $S/wt4; echo "sujo: $(git status --porcelain | wc -l) $(git rev-parse --short HEAD)"
calma(){ local q=0; for i in $(seq 1 700); do
  id=$(top -l 2 -n 0 -s 5 | awk '/CPU usage/{v=$7} END{print v+0}'); n=$(alheio | wc -l | tr -d ' ')
  if awk "BEGIN{exit !($id > 88)}" && [ $n = 0 ]; then q=$((q+1)); else q=0; fi
  [ $q -ge 6 ] && return 0; sleep 10; done; echo "SEM JANELA $(date +%T)"; exit 2; }
corre(){ # nome binário suites dir
  calma; echo "== $1 início $(date +%T) idle=$id"; : > $S/rustc-$1.txt
  ( while true; do alheio >> $S/rustc-$1.txt; sleep 2; done ) & W=$!
  (cd $4 && $S/$2/release/ayize bench compare --suite $3 --out $S/$1.json > $S/$1.log 2>&1; echo "$1 rc=$? $(date +%T)")
  kill $W; wait $W 2>/dev/null; echo "rustc/cargo vistos: $(sort -u $S/rustc-$1.txt | wc -l)"; }
net_ok(){ python3 - $S/$1.json <<'P'
import json,sys
ok=True
for r in json.load(open(sys.argv[1]))["results"]:
    print(r["workload"],r["impl"],"rps",r["rps"],"p99",r["p99_us"],r["samples_p99_us"])
    lim={"rust":600,"go":1071.75}.get(r["impl"])
    if r["workload"].endswith(":32") and lim and max(r["samples_p99_us"])>lim: ok=False
print("LIMPA" if ok else "PERTURBADA"); sys.exit(not ok)
P
}
for k in 1 2 3 4 5 6; do corre g-cpu-$k r-jit cpu,conc $S/wt4; [ -s $S/rustc-g-cpu-$k.txt ] || { echo "OFICIAL g-cpu-$k"; break; }; done
for k in 1 2 3 4 5 6; do corre g-net-$k r-nogpu net $S/wt4; net_ok g-net-$k && [ ! -s $S/rustc-g-net-$k.txt ] && { echo "OFICIAL g-net-$k"; break; }; done
echo FIM
