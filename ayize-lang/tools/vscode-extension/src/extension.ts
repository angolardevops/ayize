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
  debug,
  DebugAdapterExecutable,
  DebugConfiguration,
  ExtensionContext,
  window,
  TextEdit,
  Range,
  Position,
  TextDocument,
} from "vscode";
import { spawnSync } from "node:child_process";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
  TransportKind,
} from "vscode-languageclient/node";

let client: LanguageClient | undefined;

// Depurador: o adaptador DAP é o próprio binário (`ayize debug --dap`), lançado pelo
// editor com o protocolo no stdio. Sem launch.json, F5 num `.az` depura o ficheiro.
function registerDebugger(context: ExtensionContext) {
  context.subscriptions.push(
    debug.registerDebugAdapterDescriptorFactory("ayize", {
      createDebugAdapterDescriptor() {
        const ayize = workspace.getConfiguration("ayize").get<string>("binary.path", "ayize");
        return new DebugAdapterExecutable(ayize, ["debug", "--dap"]);
      },
    }),
    debug.registerDebugConfigurationProvider("ayize", {
      resolveDebugConfiguration(_folder, config: DebugConfiguration) {
        if (!config.type && !config.request && !config.name) {
          const editor = window.activeTextEditor;
          if (editor && editor.document.languageId === "ayize") {
            config.type = "ayize";
            config.name = "Ayize: depurar o ficheiro actual";
            config.request = "launch";
            config.program = "${file}";
          }
        }
        if (!config.program) {
          window.showErrorMessage("Ayize: abre um ficheiro .az (ou define `program` no launch.json) para depurar.");
          return undefined;
        }
        return config;
      },
    }),
  );
}

export function activate(context: ExtensionContext) {
  registerDebugger(context);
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

  // Auto-format ao gravar (ayize fmt).
  // Corre `ayize fmt <ficheiro>` antes de gravar; se formatar com sucesso,
  // aplica o conteúdo formatado como uma edição que substitui o documento.
  context.subscriptions.push(
    workspace.onWillSaveTextDocument((event) => {
      const doc = event.document;
      if (doc.languageId !== "ayize") return;

      const cfg = workspace.getConfiguration("ayize");
      const fmtOnSave = cfg.get<boolean>("formatOnSave", true);
      const organizeOnSave = cfg.get<boolean>("organizeImportsOnSave", true);

      const edits: Promise<TextEdit[]>[] = [];

      // 1. ayize fmt — formata o ficheiro chamando o binário
      if (fmtOnSave && doc.uri.scheme === "file") {
        edits.push(fmtEdits(doc));
      }

      // 2. Organize-imports via LSP (Go-like) — só se LSP estiver activo
      if (organizeOnSave && client?.isRunning()) {
        edits.push(organizeImportEdits(doc));
      }

      if (edits.length > 0) {
        event.waitUntil(
          Promise.all(edits).then((results) => results.flat()),
        );
      }
    }),
  );
}

// Chama `ayize fmt <path>` em modo dry-run (stdout) e devolve um único TextEdit
// que substitui o conteúdo completo do documento pelo resultado formatado.
// Se o binário falhar (sintaxe inválida, etc.) devolve [] para não bloquear o save.
async function fmtEdits(doc: TextDocument): Promise<TextEdit[]> {
  const path = doc.uri.fsPath;
  const ayize = workspace.getConfiguration("ayize").get<string>("binary.path", "ayize");

  // Escreve o conteúdo actual num ficheiro temporário para `ayize fmt` processar
  // sem modificar o ficheiro original até o VS Code confirmar o save.
  const tmp = path + ".ayize_fmt_tmp";
  const { writeFileSync, readFileSync, unlinkSync, existsSync } = await import("node:fs");
  try {
    writeFileSync(tmp, doc.getText(), "utf8");
    const result = spawnSync(ayize, ["fmt", tmp], { encoding: "utf8", timeout: 5000 });
    if (result.status !== 0 || !existsSync(tmp)) return [];
    const formatted = readFileSync(tmp, "utf8");
    unlinkSync(tmp);
    if (formatted === doc.getText()) return []; // sem alterações
    const fullRange = new Range(
      new Position(0, 0),
      new Position(doc.lineCount, 0),
    );
    return [TextEdit.replace(fullRange, formatted)];
  } catch {
    try { if (existsSync(tmp)) unlinkSync(tmp); } catch { /* ignore */ }
    return [];
  }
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
