#!/usr/bin/env python3
"""Empacota e assina o que um alvo precisa para o `ayize toolchain add` (formato: pkg/toolchain.rs).

Uso: pack-runtime.py <versão> <triple> <conteúdo> <chave.pem> <pasta de saída>

O conteúdo é um ficheiro, o runtime do `build --target`, ou uma pasta, as bibliotecas do `build --native
--target` (tools/release/build-native-libs.sh).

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
    version, triple, source, key, out_dir = sys.argv[1:]
    if pathlib.Path(source).is_dir():
        kind = "native"
        # Por ordem alfabética, para o mesmo conteúdo dar sempre o mesmo pacote.
        files = [(p.name, p.read_bytes()) for p in sorted(pathlib.Path(source).iterdir())]
        content = b"".join(data for _, data in files)
        extra, listing = "", "".join(f"file {len(data)} {name}\n" for name, data in files)
    else:
        kind = "runtime"
        content = pathlib.Path(source).read_bytes()
        # A versão do formato vem do código, para não haver dois sítios a actualizar.
        payload = pathlib.Path(__file__).resolve().parents[2] / "crates/ayize-cli/src/pkg/payload.rs"
        found = re.search(r"const FORMAT_VERSION: u64 = (\d+);", payload.read_text(encoding="utf-8"))
        if not found:
            sys.exit("FORMAT_VERSION not found in payload.rs")
        extra, listing = f"payload-format {found[1]}\n", ""
    manifest = (
        f"ayize-{kind} 1\nversion {version}\ntriple {triple}\n{extra}"
        f"size {len(content)}\nsha256 {hashlib.sha256(content).hexdigest()}\n{listing}"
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
    out = pathlib.Path(out_dir, f"ayize-{kind}-{version}-{triple}.aytc")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(b"AYZTC001" + struct.pack("<I", len(manifest)) + manifest + signature + content)
    print(out)


main()
