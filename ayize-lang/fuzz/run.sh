#!/usr/bin/env bash
# Corre cada alvo de fuzz por tempo limitado, com as sementes versionadas.
#   ./run.sh                 # todos os alvos, 60 s cada
#   SECS=600 ./run.sh json   # só `json`, 10 min
# Um crash/pânico deixa o input em artifacts/<alvo>/ e faz o script sair ≠ 0
# (os outros alvos continuam a correr).
set -uo pipefail
cd "$(dirname "$0")"
SECS="${SECS:-60}"
TOOLCHAIN="${TOOLCHAIN:-nightly}"
# O triple do host do rustc, explícito: um `cargo-fuzz` pré-compilado para musl (é o que o
# taiki-e/install-action instala no CI) usaria o seu próprio triple como alvo, e o ASan
# não funciona com a libc estática do musl.
HOST="$(rustc "+$TOOLCHAIN" -vV | sed -n 's/^host: //p')"
TARGETS=("$@")
if [ ${#TARGETS[@]} -eq 0 ]; then
  while IFS= read -r t; do TARGETS+=("$t"); done < <(cargo "+$TOOLCHAIN" fuzz list)
fi
failed=()
for t in "${TARGETS[@]}"; do
  mkdir -p "corpus/$t" "artifacts/$t"
  echo "::group::fuzz $t (${SECS}s)"
  # corpus/<alvo> primeiro: é aí que o libFuzzer grava os inputs novos; seeds/ só é lido.
  if ! cargo "+$TOOLCHAIN" fuzz run --target "$HOST" "$t" "corpus/$t" "seeds/$t" -- \
      -max_total_time="$SECS" -timeout=10 -rss_limit_mb=2048 -max_len=262144 \
      -print_final_stats=1; then
    failed+=("$t")
  fi
  echo "::endgroup::"
done
if [ ${#failed[@]} -gt 0 ]; then
  echo "alvos com crash: ${failed[*]} (inputs em fuzz/artifacts/)" >&2
  exit 1
fi
echo "todos os alvos limpos (${SECS}s cada)"
