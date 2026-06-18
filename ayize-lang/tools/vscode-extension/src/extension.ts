// Cliente VSCode da Ayize: arranca o language server (ayize-lsp) e fala LSP com ele.
// A coloração de sintaxe e os snippets são declarativos (package.json) e funcionam
// sempre — mesmo sem o `ayize-lsp` instalado. O LSP é opcional: se o executável não
// existir, arrancamos em silêncio (sem popups de erro).
import { workspace, ExtensionContext, window } from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} from "vscode-languageclient/node";

let client: LanguageClient | undefined;

export function activate(_context: ExtensionContext) {
  // Caminho do servidor: configurável (ayize.lsp.path), por defeito "ayize-lsp" no PATH.
  const command = workspace.getConfiguration("ayize").get<string>("lsp.path", "ayize-lsp");

  const serverOptions: ServerOptions = {
    run: { command, transport: TransportKind.stdio },
    debug: { command, transport: TransportKind.stdio },
  };

  const clientOptions: LanguageClientOptions = {
    // aplica-se a todos os ficheiros .az
    documentSelector: [{ scheme: "file", language: "ayize" }],
    synchronize: {
      fileEvents: workspace.createFileSystemWatcher("**/*.az"),
    },
  };

  client = new LanguageClient("ayize", "Ayize Language Server", serverOptions, clientOptions);
  // Se o ayize-lsp não estiver instalado, não estragamos a experiência de edição:
  // a sintaxe já funciona; avisamos uma vez de forma discreta e seguimos.
  client.start().catch(() => {
    window.setStatusBarMessage(
      "Ayize: language server (ayize-lsp) não encontrado — apenas syntax highlighting.",
      8000,
    );
  });
}

export function deactivate(): Thenable<void> | undefined {
  return client ? client.stop() : undefined;
}
