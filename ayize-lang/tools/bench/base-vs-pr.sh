#!/usr/bin/env bash
# Compara o `ayize` de um commit de base com o desta árvore, na mesma máquina e em rondas alternadas.
#
#   tools/bench/base-vs-pr.sh <commit-base> [pasta-de-saída]
#
# Escreve bench.json, bench.md e bench.html na pasta (por omissão, target/bench-pr). Sai com 0 mesmo que
# um benchmark tenha piorado: num runner partilhado o resultado informa, não reprova (metodologia, §6). Sai
# com erro se não conseguir medir, salvo se a base for anterior a este benchmark: aí não há o que comparar.
set -euo pipefail

[ $# -ge 1 ] || { sed -n '4p' "$0" | cut -c5- >&2; exit 2; }
cd "$(dirname "$0")/../.."
base=$(git rev-parse --verify "$1^{commit}")
out=${2:-target/bench-pr}
mkdir -p "$out"
out=$(cd "$out" && pwd)
bench=tools/bench/interpretador.az

# O `--base-ayize` pede à base o mesmo protocolo do `ayize bench`, que chegou com este ficheiro. Uma base
# mais antiga não se consegue medir: diz-se, em vez de reprovar a PR por causa da base.
if ! git cat-file -e "$base:./$bench" 2>/dev/null; then
  note="No comparison: the base \`$base\` predates \`ayize bench\` with \`--base-ayize\` (it has no \`$bench\`)."
  echo "$note" | tee "$out/bench.md"
  echo null > "$out/bench.json"
  exit 0
fi

tmp=$(mktemp -d)
trap 'git worktree remove --force "$tmp/base" 2>/dev/null || true; rm -rf "$tmp"' EXIT
git worktree add --quiet --detach "$tmp/base" "$base"

# O mesmo `target`: as dependências externas compilam uma vez só. O binário copia-se antes do segundo build.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
build() { (cd "$1" && cargo build --release -p ayize-cli --no-default-features) && cp "$CARGO_TARGET_DIR/release/ayize" "$2"; }
build "$tmp/base/ayize-lang" "$tmp/ayize-base"
build . "$tmp/ayize-pr"

rm -f "$out/bench.json"
status=0
"$tmp/ayize-pr" bench "$bench" --base-ayize "$tmp/ayize-base" --out "$out/bench.json" || status=$?
[ -s "$out/bench.json" ] || { echo "error: the comparison did not run (exit $status)" >&2; exit 1; }

"$tmp/ayize-pr" bench report "$out/bench.json" --format html --out "$out/bench.html"
{
  "$tmp/ayize-pr" bench report "$out/bench.json" --format markdown
  echo
  echo "Base \`$base\`. To reproduce: \`ayize-lang/tools/bench/base-vs-pr.sh $base\`."
} > "$out/bench.md"
echo "report → $out/bench.md, $out/bench.html"
