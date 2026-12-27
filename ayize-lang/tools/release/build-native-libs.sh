#!/usr/bin/env bash
# Junta as bibliotecas nativas de um alvo do `ayize build --native --target` (AEP-0034, Fase 2): as staticlibs
# do runtime e, em Linux, os objectos de arranque e as bibliotecas da musl.
#
# Uso: tools/release/build-native-libs.sh <triple> <pasta de saída>
# A musl é a que vem com o alvo do Rust fixado em rust-toolchain.toml: a mesma com que o `rustc` liga os
# runtimes da Fase 1. Nada mais se descarrega.

set -euo pipefail
TRIPLE="${1:?usage: build-native-libs.sh <triple> <output folder>}"
OUT="${2:?usage: build-native-libs.sh <triple> <output folder>}"
cd "$(dirname "${BASH_SOURCE[0]}")/../.."   # ayize-lang/

FEATURES=ayize-rt-std/sql
case "$TRIPLE" in *-linux-musl) FEATURES="$FEATURES,ayize-rt/mimalloc" ;; esac
cargo build --release --target "$TRIPLE" -p ayize-rt -p ayize-rt-std --features "$FEATURES" ${CARGO_ARGS:-}

rm -rf "$OUT"
mkdir -p "$OUT"
for lib in libayize_rt.a libayize_rt_std.a; do
    # Sem a informação de depuração, que o linker deitava fora em cada build e pesa mais de metade.
    cp "${CARGO_TARGET_DIR:-target}/$TRIPLE/release/$lib" "$OUT/$lib"
    strip -S "$OUT/$lib"
done
case "$TRIPLE" in *-linux-musl)
    MUSL="$(rustc --print sysroot)/lib/rustlib/$TRIPLE/lib/self-contained"
    for f in rcrt1.o crti.o crtbeginS.o libunwind.a libc.a crtendS.o crtn.o; do cp "$MUSL/$f" "$OUT/$f"; done
    cp tools/release/licenses/musl.txt "$OUT/LICENSE-musl.txt"
    cp tools/release/licenses/llvm.txt "$OUT/LICENSE-libunwind.txt"
    ;;
esac
echo "native libraries $TRIPLE → $OUT ($(du -sk "$OUT" | cut -f1) KB)"
