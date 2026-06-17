# Ayize para VSCode

Suporte para a linguagem **Ayize** (`.az`): syntax highlighting (TextMate),
language server (diagnósticos, autocomplete) e snippets.

## Instalar (desenvolvimento)
```bash
npm install
npm run compile
# F5 no VSCode para abrir uma janela de desenvolvimento com a extensão carregada
```

## Empacotar e publicar
```bash
npm install -g @vscode/vsce
vsce package          # gera ayize-0.1.0.vsix
vsce publish          # publica no Marketplace (precisa de um publisher)
```

O language server `ayize-lsp` deve estar no `PATH` (ou configura `ayize.lsp.path`).
