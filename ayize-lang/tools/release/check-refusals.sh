#!/usr/bin/env bash
# Um runtime que não é o certo é recusado, cada caso com o seu erro (AEP-0034).
#
# Uso: tools/release/check-refusals.sh <ayize> <alvo> <pasta>
# A pasta traz o pacote bom, `other-key/` (assinado por outra chave) e `other-version/`.

set -euo pipefail
AYIZE="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
TARGET="$2"
PACKAGES="$(cd "$3" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
export AYIZE_HOME="$WORK/home"
GOOD="$(ls "$PACKAGES"/*.aytc)"

refused() { # <texto esperado> <comando…>
    local want="$1" out
    shift
    if out="$("$@" 2>&1)"; then
        echo "FAIL: accepted: $*" >&2; exit 1
    fi
    if ! grep -qF "$want" <<< "$out"; then
        echo "FAIL: expected \`$want\`, got: $out" >&2; exit 1
    fi
    echo "ok: $want"
}
# Troca o último byte de um ficheiro, que é do runtime.
damage() { python3 -c 'import sys; f=open(sys.argv[1],"r+b"); f.seek(-1,2); b=f.read(1)[0]; f.seek(-1,2); f.write(bytes([b^1]))' "$1"; }

cd "$WORK"
"$AYIZE" new demo > /dev/null
cd demo
refused "is not installed" "$AYIZE" build --target "$TARGET"
refused "signature is not valid" "$AYIZE" toolchain add --file "$PACKAGES"/other-key/*.aytc
refused "the package is from ayize 0.0.1" "$AYIZE" toolchain add --file "$PACKAGES"/other-version/*.aytc
cp "$GOOD" "$WORK/bad.aytc"
damage "$WORK/bad.aytc"
refused "does not match its signed SHA-256" "$AYIZE" toolchain add --file "$WORK/bad.aytc"
[ -z "$(find "$AYIZE_HOME/lib" -name '*.aytc' 2>/dev/null)" ] || { echo "FAIL: a refused package was installed" >&2; exit 1; }

"$AYIZE" toolchain add --file "$GOOD"
"$AYIZE" build --target "$TARGET"
damage "$(find "$AYIZE_HOME/lib" -name '*.aytc')"
refused "cannot use the installed runtime for $TARGET" "$AYIZE" build --target "$TARGET"
refused "failed for: $TARGET" "$AYIZE" build --all-targets
