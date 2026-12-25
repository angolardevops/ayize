#!/usr/bin/env bash
# Constrói e instala a toolchain nativa distribuível (AEP-0034 F1):
#   <AYIZE_HOME>/bin/ayize, ayize-lsp      — com o LLVM 18 ligado estaticamente (feature `jit`)
#   <AYIZE_HOME>/lib/<triple>/libayize_rt.a, libayize_rt_std.a — o runtime que o AOT liga
#
# O binário resultante só depende de bibliotecas do sistema base: copia-se para outra máquina da
# mesma arquitectura e `ayize build --native` funciona lá sem LLVM, Homebrew nem checkout. A única
# dependência na máquina que CONSTRÓI binários é um linker C (`cc`); na que os CORRE, nenhuma.
#
# Porquê um prefixo de LLVM "só estático": o llvm-sys já liga o LLVM em estático, mas as
# dependências de sistema do LLVM (`llvm-config --system-libs`: zstd, xml2, …) saem como dylibs,
# e com o directório de bibliotecas do LLVM do Homebrew no caminho do linker também a `libunwind`
# dele. Um directório com os `.a` do LLVM e os `.a` dessas dependências faz o linker escolhê-los.
#
# Uso (a partir de qualquer sítio no checkout):
#   tools/release/install-native.sh                    # instala em ~/.ayize
#   AYIZE_HOME=/tmp/az tools/release/install-native.sh # noutro sítio
#   AYIZE_FEATURES=gpu tools/release/install-native.sh # features extra do ayize-cli
# Requer: cargo, LLVM 18 com o lld (brew install llvm@18 | apt-get install llvm-18-dev liblld-18-dev libpolly-18-dev
# libzstd-dev libxml2-dev zlib1g-dev libtinfo-dev), cc.

set -euo pipefail

WS="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"   # ayize-lang/
AYIZE_HOME="${AYIZE_HOME:-$HOME/.ayize}"
TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
OS="$(uname -s)"

die() { echo "install-native: $*" >&2; exit 1; }

# ── 1. O LLVM 18 de origem ──────────────────────────────────────────────────────────────────────
LLVM="${LLVM_SYS_180_PREFIX:-}"
if [ -z "$LLVM" ]; then
    if command -v brew >/dev/null && brew --prefix llvm@18 >/dev/null 2>&1; then
        LLVM="$(brew --prefix llvm@18)"
    elif [ -x /usr/lib/llvm-18/bin/llvm-config ]; then
        LLVM=/usr/lib/llvm-18
    else
        die "LLVM 18 not found (set LLVM_SYS_180_PREFIX, or brew install llvm@18 / apt-get install llvm-18-dev)"
    fi
fi
LLVM_CONFIG="$LLVM/bin/llvm-config"
[ -x "$LLVM_CONFIG" ] || die "$LLVM_CONFIG not found"
case "$("$LLVM_CONFIG" --version)" in 18.*) ;; *) die "need LLVM 18, $LLVM_CONFIG is $("$LLVM_CONFIG" --version)";; esac

[ -f "$("$LLVM_CONFIG" --libdir)/liblldELF.a" ] || die "the lld libraries are not in $LLVM (apt-get install liblld-18-dev)"

# ── 2. O prefixo só estático ────────────────────────────────────────────────────────────────────
# Caminho fixo (não `mktemp`): o llvm-sys recompila quando o LLVM_SYS_180_PREFIX muda, e com um
# caminho novo a cada corrida a cache da CI nunca servia.
STAGE="${TMPDIR:-/tmp}/ayize-llvm-static-$(id -u)"
rm -rf "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/lib"
LIBDIR="$("$LLVM_CONFIG" --libdir)"
for f in "$LIBDIR"/*.a; do
    case "$(basename "$f")" in libunwind.a|libc++*.a) continue;; esac   # os do sistema servem
    ln -s "$f" "$STAGE/lib/"
done

# Onde procurar `lib<nome>.a` para as dependências de sistema do LLVM.
static_dirs=()
if [ "$OS" = Darwin ] && command -v brew >/dev/null; then
    for formula in zstd libxml2 zlib ncurses libffi; do
        p="$(brew --prefix "$formula" 2>/dev/null || true)"
        [ -n "$p" ] && static_dirs+=("$p/lib")
    done
else
    multi="$(gcc -print-multiarch 2>/dev/null || true)"
    [ -n "$multi" ] && static_dirs+=("/usr/lib/$multi")
    static_dirs+=(/usr/lib /usr/lib64 /lib)
fi
SDK_LIB=""
[ "$OS" = Darwin ] && SDK_LIB="$(xcrun --show-sdk-path)/usr/lib"

for flag in $("$LLVM_CONFIG" --system-libs --link-static); do
    name="${flag#-l}"
    [ "$name" = "$flag" ] && continue
    # macOS: o que o SDK traz (`.tbd`) é do sistema base — fica dinâmico, existe em qualquer Mac.
    if [ -n "$SDK_LIB" ] && [ -e "$SDK_LIB/lib$name.tbd" ]; then continue; fi
    # Linux: libm/libdl/librt/libpthread são da glibc.
    case "$name" in m|dl|rt|pthread|c) continue;; esac
    found=""
    for d in "${static_dirs[@]}"; do
        if [ -f "$d/lib$name.a" ]; then found="$d/lib$name.a"; break; fi
    done
    [ -n "$found" ] || die "no static lib$name.a for LLVM's -l$name (install its -dev/-static package)"
    ln -sf "$found" "$STAGE/lib/"
done

cat > "$STAGE/bin/llvm-config" <<EOF
#!/bin/sh
for a in "\$@"; do [ "\$a" = "--libdir" ] && { echo "$STAGE/lib"; exit 0; }; done
exec "$LLVM_CONFIG" "\$@"
EOF
chmod +x "$STAGE/bin/llvm-config"

# ── 3. Build ────────────────────────────────────────────────────────────────────────────────────
FEATURES="ayize-cli/jit"
for f in ${AYIZE_FEATURES:-}; do FEATURES="$FEATURES,ayize-cli/$f"; done
cd "$WS"
export LLVM_SYS_180_PREFIX="$STAGE"
cargo build --release -p ayize-cli -p ayize-lsp --features "$FEATURES"
# As staticlibs com o nome limpo (target/release/lib*.a), com a ponte SQL como o binário.
cargo build --release -p ayize-rt -p ayize-rt-std --features ayize-rt-std/sql

# ── 4. Instalação ───────────────────────────────────────────────────────────────────────────────
mkdir -p "$AYIZE_HOME/bin" "$AYIZE_HOME/lib/$TRIPLE"
cp target/release/ayize target/release/ayize-lsp "$AYIZE_HOME/bin/"
cp target/release/libayize_rt.a target/release/libayize_rt_std.a "$AYIZE_HOME/lib/$TRIPLE/"
# As licenças do que vai ligado no `ayize`: o LLVM e o lld.
mkdir -p "$AYIZE_HOME/licenses"
cp tools/release/licenses/llvm.txt "$AYIZE_HOME/licenses/LLVM.txt"
echo "installed → $AYIZE_HOME (bin/, lib/$TRIPLE/)"
AYIZE_HOME="$AYIZE_HOME" "$AYIZE_HOME/bin/ayize" doctor
