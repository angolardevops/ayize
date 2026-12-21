#!/bin/sh
# Compila as referências Rust e Go (e, se houver um ayize com --features jit, as variantes AOT).
# Uso: ./build.sh [OUT_DIR] [AYIZE_JIT_BIN]
set -e
HERE=$(cd "$(dirname "$0")" && pwd); OUT=${1:-$HERE/bin}; AYJ=${2:-}
mkdir -p "$OUT"
for p in fib loop floats matmul tensor collections strings chan spawn hello; do
  rustc -C opt-level=3 -o "$OUT/rs_$p" "$HERE/rs/$p.rs"
  (cd "$HERE/go/$p" && GO111MODULE=off go build -o "$OUT/go_$p" main.go)
done
if [ -n "$AYJ" ]; then
  for p in fib loop floats; do "$AYJ" build --native "$HERE/naz/$p.az" -o "$OUT/aot_$p"; done
fi
echo "binários em $OUT"
