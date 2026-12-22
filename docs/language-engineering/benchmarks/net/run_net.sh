#!/bin/sh
# Linha de base de rede: Ayize http.serve vs Go net/http vs Rust std (thread por ligação).
# Uso: run_net.sh BIN_DIR AYIZE_BIN [DURAÇÃO] > resultados.jsonl
# Cada servidor arranca, recebe carga em vários modos e é terminado; o RSS do servidor é o máximo
# amostrado durante a carga (ps, a cada 100 ms).
set -u
RSSF=$(mktemp)
trap 'rm -f "$RSSF"' EXIT
BIN=$1; AY=$2; D=${3:-5s}; HERE=$(cd "$(dirname "$0")" && pwd)
run() {  # nome porta cmd...
  name=$1; port=$2; shift 2
  "$@" >/dev/null 2>&1 & pid=$!
  sleep 1
  for spec in "close 1" "close 32" "keepalive 32" "keepalive 256"; do
    set -- $spec; mode=$1; c=$2
    peak=0
    ( while kill -0 $pid 2>/dev/null; do r=$(ps -o rss= -p $pid | tr -d ' '); echo "${r:-0}"; sleep 0.1; done ) > "$RSSF" &
    sampler=$!
    res=$("$BIN/loadgen" -addr 127.0.0.1:$port -c $c -d $D -mode $mode)
    kill $sampler 2>/dev/null; wait $sampler 2>/dev/null
    peak=$(sort -n "$RSSF" | tail -1)
    echo "{\"server\":\"$name\",\"server_peak_rss_kib\":${peak:-0},\"load\":$res}"
  done
  kill $pid 2>/dev/null; wait $pid 2>/dev/null
}
# Ordem e pausa: o modo `close` deixa milhares de sockets em TIME_WAIT; sem pausa, o servidor
# seguinte herda o esgotamento de portas efémeras. ORDER roda entre rondas; PAUSE em segundos.
PAUSE=${PAUSE:-35}
for s in ${ORDER:-ayize go rust}; do
  case $s in
    ayize) run ayize 18081 "$AY" run "$HERE/hello.az" ;;
    go)    run go    18082 "$BIN/go_net" 127.0.0.1:18082 ;;
    rust)  run rust  18083 "$BIN/rs_net" 127.0.0.1:18083 ;;
  esac
  sleep "$PAUSE"
done
