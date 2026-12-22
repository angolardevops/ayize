#!/usr/bin/env bash
# Aceitação do AEP-0034 F1 em Linux: numa máquina limpa (um contentor `ubuntu:24.04` só com
# `build-essential`, sem LLVM, Rust nem o checkout), a toolchain instalada por `install-native.sh`
# compila programas com `ayize build --native` e o binário dá o mesmo stdout que `ayize run`.
#
# Uso: tools/release/check-clean-linux.sh <AYIZE_HOME>   (o directório que o install-native.sh
#      preencheu, com bin/ e lib/<triple>/). Requer docker. A arquitectura do contentor é a do
#      host do docker, que tem de ser a da toolchain.

set -euo pipefail
HOME_AZ="$(cd "${1:?usage: check-clean-linux.sh <AYIZE_HOME>}" && pwd)"
WS="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"   # ayize-lang/
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ayize-clean.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# Os programas: o `fib` tipado (só o runtime core, `libayize_rt.a`) e um que chama a stdlib
# (ponte `libayize_rt_std.a`, com SQL).
cp "$WS/conformance/10-recursion.az" "$WORK/fib.az"
cat > "$WORK/stdmix.az" <<'EOF'
import hash
import json
import sql
fn main() {
  print(hash.sha256_hex([97, 98, 99]))
  print(json.to_string({"a": 1, "b": 2}))
  let db = "/tmp/ayz_clean.db"
  let _a = sql.sqlite_exec(db, "CREATE TABLE IF NOT EXISTS t (id INTEGER)")
  print(sql.sqlite_query(db, "SELECT 1 AS one"))
}
EOF

docker run --rm -v "$HOME_AZ:/opt/ayize:ro" -v "$WORK:/work" -w /work ubuntu:24.04 bash -euc '
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq && apt-get install -y -qq build-essential >/dev/null
  export AYIZE_HOME=/opt/ayize PATH=/opt/ayize/bin:/usr/bin:/bin
  for t in llvm-config rustc cargo; do
    if command -v $t >/dev/null; then echo "not clean: $t present" >&2; exit 1; fi
  done
  ayize doctor
  for f in fib stdmix; do
    ayize build --native $f.az -o $f-bin
    ./$f-bin > $f.native.out
    ayize run $f.az > $f.interp.out
    cmp $f.native.out $f.interp.out
    echo "$f: same stdout as ayize run ($(wc -l < $f.native.out) lines)"
  done
  echo "--- ldd fib-bin"; ldd fib-bin
'
