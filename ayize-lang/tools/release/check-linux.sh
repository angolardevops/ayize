#!/usr/bin/env bash
# Os executáveis para Linux não têm dependências e correm noutras distribuições (AEP-0034).
#
# Uso: tools/release/check-linux.sh <alvo> <pasta do target-check.py build>     Precisa do Docker.

set -euo pipefail
TARGET="$1"
DIR="$(cd "$2" && pwd)"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BUNDLES=("$DIR"/c2026-*)   # sem `ls | head`: com `pipefail`, falhava de vez em quando por SIGPIPE
EXE="${BUNDLES[0]}"

LDD="$(ldd "$EXE" 2>&1 || true)"
grep -qE 'statically linked|not a dynamic executable' <<< "$LDD" || { echo "FAIL: $LDD" >&2; exit 1; }
echo "ok: no dynamic dependencies"

# A rede fica ligada só ao próprio contentor: a suite usa o localhost.
RUN=(docker run --rm --network none -e AYIZE_SCHED -v "$DIR:$DIR:ro")
for image in alpine:3.22 ubuntu:20.04; do
    echo "== $image"
    python3 "$HERE/target-check.py" run "$TARGET" "$DIR" --all "${RUN[@]}" "$image"
done

echo "== scratch, read-only"
EMPTY="$(mktemp -d)"
trap 'rm -rf "$EMPTY"' EXIT
tar -c -C "$EMPTY" . | docker import - ayize-empty > /dev/null
NAME="$(basename "$EXE")"
SRC="$HERE/../../conformance/${NAME#c2026-}.out"
docker run --rm --network none --read-only -v "$EXE:/app:ro" ayize-empty /app | diff - "$SRC"
echo "ok: runs with nothing else in the image"
