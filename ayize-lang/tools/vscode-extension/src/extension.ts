// Cliente VSCode da Ayize: arranca o language server (ayize-lsp) e fala LSP com ele.
// A coloração de sintaxe e os snippets são declarativos (package.json) e funcionam
// sempre — mesmo sem o `ayize-lsp` instalado. O LSP é opcional: se o executável não
// existir, arrancamos em silêncio (sem popups de erro).
//
// Comportamento ao gravar (estilo Go): ao gravar um `.az`, pedimos ao servidor as
// acções de código de kind `source.organizeImports` e aplicamos as edições antes da
// gravação. Só os IMPORTS não usados são removidos automaticamente (operação segura,
// sem efeitos colaterais). As VARIÁVEIS não usadas NÃO são apagadas: são reportadas
// como diagnósticos com uma quick fix "Prefix with _" que o utilizador aplica à mão.
import {
  workspace,
  ExtensionContext,
  window,
  TextEdit,
  Range,
  Position,
  TextDocument,
} from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} from "vscode-languageclient/node";

let client: LanguageClient | undefined;

export function activate(context: ExtensionContext) {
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

  // Organize-imports ao gravar (Go-like). Usamos onWillSave + waitUntil para
  // devolver as edições ANTES de o ficheiro ser escrito no disco.
  context.subscriptions.push(
    workspace.onWillSaveTextDocument((event) => {
      const doc = event.document;
      if (doc.languageId !== "ayize") return;
      if (!workspace.getConfiguration("ayize").get<boolean>("organizeImportsOnSave", true)) return;
      if (!client || !client.isRunning()) return;
      event.waitUntil(organizeImportEdits(doc));
    }),
  );
}

// Pede ao servidor as acções `source.organizeImports` do documento e converte as
// edições da WorkspaceEdit (changes[uri]) em TextEdit[] para o documento gravado.
async function organizeImportEdits(doc: TextDocument): Promise<TextEdit[]> {
  if (!client) return [];
  const uri = doc.uri.toString();
  const params = {
    textDocument: { uri },
    range: {
      start: { line: 0, character: 0 },
      end: { line: 0, character: 0 },
    },
    context: { diagnostics: [], only: ["source.organizeImports"] },
  };
  try {
    const actions: any = await client.sendRequest("textDocument/codeAction", params);
    if (!Array.isArray(actions)) return [];
    const edits: TextEdit[] = [];
    for (const action of actions) {
      const changes = action?.edit?.changes;
      if (!changes) continue;
      const docEdits = changes[uri];
      if (!Array.isArray(docEdits)) continue;
      for (const e of docEdits) {
        const range = new Range(
          new Position(e.range.start.line, e.range.start.character),
          new Position(e.range.end.line, e.range.end.character),
        );
        edits.push(new TextEdit(range, e.newText ?? ""));
      }
    }
    return edits;
  } catch {
    return [];
  }
}

export function deactivate(): Thenable<void> | undefined {
  return client ? client.stop() : undefined;
}
