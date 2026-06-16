// Cliente VSCode da Ayeze: arranca o language server (ayeze-lsp) e fala LSP com ele.
import { workspace, ExtensionContext } from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} from "vscode-languageclient/node";

let client: LanguageClient;

export function activate(_context: ExtensionContext) {
  // Caminho do servidor: configurável (ayeze.lsp.path), por defeito "ayeze-lsp" no PATH.
  const command = workspace.getConfiguration("ayeze").get<string>("lsp.path", "ayeze-lsp");

  const serverOptions: ServerOptions = {
    run: { command, transport: TransportKind.stdio },
    debug: { command, transport: TransportKind.stdio },
  };

  const clientOptions: LanguageClientOptions = {
    // aplica-se a todos os ficheiros .az
    documentSelector: [{ scheme: "file", language: "ayeze" }],
    synchronize: {
      fileEvents: workspace.createFileSystemWatcher("**/*.az"),
    },
  };

  client = new LanguageClient("ayeze", "Ayeze Language Server", serverOptions, clientOptions);
  client.start();
}

export function deactivate(): Thenable<void> | undefined {
  return client ? client.stop() : undefined;
}
