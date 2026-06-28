---
name: ayize-release
description: Full Ayize release pipeline — build release binary, install to ~/.ayize/bin, bump VSIX version, package and install extension in VSCode and Antigravity IDE. Use when the user says "fazer release", "instalar", "rebuildir o binário", or after a significant set of changes.
---

# ayize-release — pipeline completo de release

Constrói, instala e distribui a Ayize em todas as superfícies: binário CLI + extensão VSCode/Antigravity.

## Pré-condições

Antes de fazer release, verificar que a suite passa:
```bash
cargo test -p ayize-cli -- conformance 2>&1 | tail -3
cargo test -p ayize-stdlib -- gradient 2>&1 | tail -3
```
Se algum falhar → `/ayize-fix` primeiro. Não fazer release com testes quebrados.

---

## Passo 1 — Build do binário release

```bash
cd /home/walter/ngolacloud/docs/ayize-tutor/ayize-lang
cargo build --release -p ayize-cli 2>&1 | grep -E "Compiling ayize-cli|Finished|^error"
```

Verificar:
```bash
ls -lh target/release/ayize
file target/release/ayize | head -1
```

---

## Passo 2 — Instalar o binário

```bash
DEST="/home/walter/.ayize/bin/ayize"
cp target/release/ayize "$DEST"
chmod +x "$DEST"
ayize --version   # deve mostrar a versão correcta
ayize serve --help | grep -E "dev|--az"   # verificar novos comandos
```

---

## Passo 3 — Bump da versão VSIX

Decidir o novo número de versão (semver):
- **patch** (0.2.x → 0.2.x+1): correcções de bugs, sem novas features
- **minor** (0.2.x → 0.3.0): nova feature na extensão (novo comando, novo destaque de sintaxe)
- **major**: quebra de compatibilidade (raro)

```bash
EXT_DIR="/home/walter/ngolacloud/docs/ayize-tutor/ayize-lang/tools/vscode-extension"
# Ver versão actual:
python3 -c "import json; d=json.load(open('$EXT_DIR/package.json')); print(d['version'])"
# Editar package.json: "version": "0.X.Y"
```

---

## Passo 4 — Compilar TypeScript e empacotar VSIX

```bash
cd "$EXT_DIR"
npm run compile 2>&1 | tail -5
npx vsce package --no-dependencies 2>&1 | tail -5
# Confirmar o ficheiro gerado:
ls -lh ayize-*.vsix | tail -3
```

---

## Passo 5 — Instalar no VSCode

```bash
VSIX=$(ls "$EXT_DIR"/ayize-*.vsix | sort -V | tail -1)
code --install-extension "$VSIX" --force 2>&1
```

Verificar:
```bash
ls ~/.vscode/extensions/ | grep ayize | sort -V | tail -3
```

---

## Passo 6 — Instalar no Antigravity IDE

```bash
ANTI_CLI="/home/walter/.local/share/antigravity-ide/bin/antigravity-ide"
"$ANTI_CLI" --install-extension "$VSIX" --force 2>&1
```

Verificar:
```bash
"$ANTI_CLI" --list-extensions 2>/dev/null | grep ayize
```

---

## Passo 7 — Smoke test final

```bash
# Binário
ayize --version
ayize serve doc --port 8100 &
sleep 0.5
curl -s http://127.0.0.1:8100/ | grep -c "documentação oficial"
kill %1

# Novo comando dev
ayize serve dev --help | grep -E "dev|--az"
```

---

## Relatório de release

```
Release Ayize
=============
Binário:    v0.43.0  →  ~/.ayize/bin/ayize
VSIX:       0.X.Y    →  ayize-0.X.Y.vsix
VSCode:     instalado  (~/.vscode/extensions/ayize.ayize-0.X.Y)
Antigravity: instalado

Testes antes da release:
  conformance: PASS (N testes)
  gradient:    PASS

Novidades desta release:
  - <lista de mudanças>

Próximas IDEs a suportar: JetBrains, Zed, Helix
```

---

## CLIs de referência

| IDE | CLI de install | Extensões dir |
|---|---|---|
| VSCode | `code --install-extension` | `~/.vscode/extensions/` |
| Antigravity IDE | `~/.local/share/antigravity-ide/bin/antigravity-ide --install-extension` | configurado no IDE |
| JetBrains (futuro) | `~/.local/share/JetBrains/Toolbox/apps/*/bin/idea.sh installPlugins` | — |
