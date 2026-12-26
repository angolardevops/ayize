#!/usr/bin/env python3
"""Empacota e assina um runtime para o `ayize toolchain add` (formato: pkg/toolchain.rs).

Uso: pack-runtime.py <versão> <triple> <runtime> <chave.pem> <pasta de saída>

A assinatura faz-se com o OpenSSL 3 (`pkeyutl -rawin`; o LibreSSL do macOS não serve), para que a chave
privada nunca passe por código nosso.
"""
import hashlib
import pathlib
import re
import struct
import subprocess
import sys
import tempfile


def main() -> None:
    if len(sys.argv) != 6:
        sys.exit(__doc__)
    version, triple, runtime_path, key, out_dir = sys.argv[1:]
    runtime = pathlib.Path(runtime_path).read_bytes()
    # A versão do formato vem do código, para não haver dois sítios a actualizar.
    source = pathlib.Path(__file__).resolve().parents[2] / "crates/ayize-cli/src/pkg/payload.rs"
    found = re.search(r"const FORMAT_VERSION: u64 = (\d+);", source.read_text(encoding="utf-8"))
    if not found:
        sys.exit("FORMAT_VERSION not found in payload.rs")
    manifest = (
        f"ayize-runtime 1\nversion {version}\ntriple {triple}\npayload-format {found[1]}\n"
        f"size {len(runtime)}\nsha256 {hashlib.sha256(runtime).hexdigest()}\n"
    ).encode()
    with tempfile.TemporaryDirectory() as tmp:
        m, s = pathlib.Path(tmp, "manifest"), pathlib.Path(tmp, "sig")
        m.write_bytes(manifest)
        subprocess.run(
            ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", m, "-out", s], check=True
        )
        signature = s.read_bytes()
    if len(signature) != 64:
        sys.exit("the key is not Ed25519")
    out = pathlib.Path(out_dir, f"ayize-runtime-{version}-{triple}.aytc")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(b"AYZTC001" + struct.pack("<I", len(manifest)) + manifest + signature + runtime)
    print(out)


main()
