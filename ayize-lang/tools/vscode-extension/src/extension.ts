// Cliente VSCode da Ayize: arranca o language server (ayize-lsp) e fala LSP com ele.
import { workspace, ExtensionContext } from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} from "vscode-languageclient/node";

let client: LanguageClient;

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
  client.start();
}

export function deactivate(): Thenable<void> | undefined {
  return client ? client.stop() : undefined;
}
