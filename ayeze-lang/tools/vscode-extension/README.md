# Ayeze para VSCode

Suporte para a linguagem **Ayeze** (`.az`): syntax highlighting (TextMate),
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
vsce package          # gera ayeze-0.1.0.vsix
vsce publish          # publica no Marketplace (precisa de um publisher)
```

O language server `ayeze-lsp` deve estar no `PATH` (ou configura `ayeze.lsp.path`).
