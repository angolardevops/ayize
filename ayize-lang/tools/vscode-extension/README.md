# Ayize para VSCode

Suporte para a linguagem **Ayize** (`.az`): syntax highlighting (TextMate),
language server (diagnósticos, autocomplete, code actions) e snippets.

## Organize imports ao gravar (estilo Go)

Ao gravar um ficheiro `.az`, a extensão remove automaticamente os **imports não
usados** (operação segura — imports não têm efeitos colaterais), tal como o
`gopls` faz em Go. As **variáveis não usadas** NÃO são apagadas: são reportadas
como diagnósticos com uma quick fix `Prefix with _` que aplicas à mão (apagar
`let x = call()` poderia descartar um efeito colateral).

Controla o comportamento com a definição `ayize.organizeImportsOnSave` (por
defeito `true`). O `ayize-lsp` expõe estas correcções via `textDocument/codeAction`
(kinds `source.organizeImports` e `quickfix`).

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
