#!/usr/bin/env bash
# Cria a chave que assina os runtimes. A privada fica no ficheiro indicado, fora do repositório; a pública
# é a linha a juntar a crates/ayize-cli/toolchain-keys.txt.
#
# Uso: tools/release/new-signing-key.sh <ficheiro.pem>     Precisa do OpenSSL 3 (macOS: brew install openssl@3)

set -euo pipefail
KEY="${1:?usage: new-signing-key.sh <file.pem>}"
[ -e "$KEY" ] && { echo "$KEY already exists" >&2; exit 1; }
OPENSSL="${OPENSSL:-openssl}"
(umask 077 && "$OPENSSL" genpkey -algorithm ed25519 -out "$KEY")
"$OPENSSL" pkey -in "$KEY" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n'
echo
