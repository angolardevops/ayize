#!/usr/bin/env bash
# Constrói o runtime de um alvo do `ayize build --target` (AEP-0034, Fase 1): o próprio `ayize`, sem o
# LLVM, que um bundle nunca usa.
#
# Uso: tools/release/build-runtime.sh <triple> <saída>
# Cada alvo constrói-se no seu sistema; em Linux, com o `musl-tools` (o `ring` compila C).
# Com AYIZE_TOOLCHAIN_PUBKEY=<hex>, o `ayize` aceita também runtimes assinados com essa chave (só a CI).

set -euo pipefail
TRIPLE="${1:?usage: build-runtime.sh <triple> <output>}"
OUT="${2:?usage: build-runtime.sh <triple> <output>}"
cd "$(dirname "${BASH_SOURCE[0]}")/../.."   # ayize-lang/

if [ -n "${AYIZE_TOOLCHAIN_PUBKEY+set}" ] && ! [[ "$AYIZE_TOOLCHAIN_PUBKEY" =~ ^[0-9a-f]{64}$ ]]; then
    echo "AYIZE_TOOLCHAIN_PUBKEY is not an Ed25519 public key in hex" >&2
    exit 1
fi

export CARGO_PROFILE_RELEASE_STRIP=symbols
case "$TRIPLE" in
    # Sem isto, o .exe pede a VCRUNTIME140.dll, que não vem com o Windows.
    *-windows-msvc) export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static" ;;
    # O `ring` compila C que não usa a libc: basta um clang com o alvo WebAssembly, sem o wasi-sdk.
    wasm32-wasip1)
        CLANG="${WASM_CLANG:-$(command -v clang-18 || echo "$(brew --prefix llvm@18 2>/dev/null)/bin/clang")}"
        export CC_wasm32_wasip1="$CLANG" AR_wasm32_wasip1="${WASM_AR:-$(dirname "$(readlink -f "$CLANG")")/llvm-ar}" ;;
esac
cargo build --release --target "$TRIPLE" -p ayize-cli ${CARGO_ARGS:-}

BIN="${CARGO_TARGET_DIR:-target}/$TRIPLE/release/ayize"
case "$TRIPLE" in *-windows-*) BIN="$BIN.exe" ;; wasm32-*) BIN="$BIN.wasm" ;; esac
mkdir -p "$(dirname "$OUT")"
cp "$BIN" "$OUT"
echo "runtime $TRIPLE → $OUT ($(wc -c < "$OUT" | tr -d ' ') bytes)"
