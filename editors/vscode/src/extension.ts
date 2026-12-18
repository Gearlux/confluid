// Confluid YAML: Cmd+click / F12 on a confluid config's names. The reading is done by the Python helper
// (`python -m confluid.locate --serve`, confluid's own include rules and source reading); this file only turns its
// mentions into VS Code links and definitions.

import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import { HelperClient, Location, Mention, pythonSpawner } from "./helper";
import { findPython, importsOf, linkTooltip, mentionAt } from "./mentions";
import { execFile, spawn } from "node:child_process";
import { browserCommand, graphAddress, openArgs, PythonApi, selectedPython } from "./streamstudio";

const SELECTOR: vscode.DocumentSelector = [{ scheme: "file", language: "yaml" }];

/** A link whose class the helper has yet to find: resolved on click. */
class DeferredLink extends vscode.DocumentLink {
  constructor(
    range: vscode.Range,
    readonly mention: Mention,
    readonly document: vscode.TextDocument,
  ) {
    super(range);
  }
}

export function activate(context: vscode.ExtensionContext): void {
  const output = vscode.window.createOutputChannel("Confluid");
  const clients = new Map<string, HelperClient>();
  const cache = new Map<string, { version: number; mentions: Promise<Mention[]> }>();
  const storage = context.globalStorageUri.fsPath;
  fs.mkdirSync(storage, { recursive: true });

  const clientFor = (document: vscode.TextDocument): HelperClient => {
    const configured = vscode.workspace.getConfiguration("confluid", document.uri).get<string>("pythonPath", "");
    const python = findPython(path.dirname(document.uri.fsPath), configured, isFile);
    let client = clients.get(python);
    if (client === undefined) {
      output.appendLine(`starting the helper with ${python}`);
      // The helper's own log files go to the extension's storage, never into the user's project.
      const env = { ...process.env, LOGGAIR_DIR: path.join(storage, "logs"), PYTHONUNBUFFERED: "1" };
      client = new HelperClient(pythonSpawner(python, storage, env), (line) => output.appendLine(line));
      clients.set(python, client);
    }
    return client;
  };

  const mentionsOf = (document: vscode.TextDocument): Promise<Mention[]> => {
    const key = document.uri.toString();
    const cached = cache.get(key);
    if (cached !== undefined && cached.version === document.version) {
      return cached.mentions;
    }
    const mentions = clientFor(document)
      .locate(document.uri.fsPath, document.getText())
      .catch((error: Error) => {
        output.appendLine(`${document.uri.fsPath}: ${error.message}`);
        cache.delete(key);
        return [] as Mention[];
      });
    cache.set(key, { version: document.version, mentions });
    return mentions;
  };

  const resolve = async (document: vscode.TextDocument, mention: Mention): Promise<Location | undefined> => {
    const imports = importsOf(await mentionsOf(document));
    const found = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Window, title: `confluid: finding ${mention.text}…` },
      () => clientFor(document).resolve(mention.text, imports),
    );
    if (found.target === null) {
      vscode.window.showWarningMessage(`confluid: ${found.reason ?? `cannot find ${mention.text}`}`);
      return undefined;
    }
    return found.target;
  };

  const links: vscode.DocumentLinkProvider<vscode.DocumentLink> = {
    async provideDocumentLinks(document) {
      return (await mentionsOf(document)).flatMap((mention) => {
        const range = new vscode.Range(mention.line, mention.start, mention.line, mention.stop);
        let link: vscode.DocumentLink;
        if (mention.target !== null) {
          link = new vscode.DocumentLink(range, targetUri(mention.target));
        } else if (mention.deferred) {
          link = new DeferredLink(range, mention, document);
        } else {
          return [];
        }
        link.tooltip = linkTooltip(mention);
        return [link];
      });
    },
    async resolveDocumentLink(link) {
      if (link instanceof DeferredLink) {
        const target = await resolve(link.document, link.mention);
        if (target !== undefined) {
          link.target = targetUri(target);
        }
      }
      return link;
    },
  };

  const definitions: vscode.DefinitionProvider = {
    async provideDefinition(document, position) {
      const mention = mentionAt(await mentionsOf(document), position.line, position.character);
      if (mention === undefined) {
        return undefined;
      }
      const target = mention.target ?? (mention.deferred ? await resolve(document, mention) : undefined);
      return target === undefined ? undefined : new vscode.Location(vscode.Uri.file(target.path), new vscode.Position(target.line, 0));
    },
  };

  context.subscriptions.push(
    output,
    vscode.languages.registerDocumentLinkProvider(SELECTOR, links),
    vscode.languages.registerDefinitionProvider(SELECTOR, definitions),
    vscode.commands.registerCommand("confluid.restartHelper", () => {
      cache.clear();
      clients.forEach((client) => client.restart());
      output.appendLine("helper restarted");
    }),
    ...(
      [
        ["confluid.openInStreamStudio", undefined],
        ["confluid.openInStreamStudioBrowser", "browser"],
      ] as const
    ).map(([command, where]) =>
      vscode.commands.registerCommand(command, (uri?: vscode.Uri) =>
        openInStreamStudio(uri, storage, output, where).catch((error: Error) => {
          output.appendLine(`streamstudio: ${error.message}`);
          vscode.window.showErrorMessage(`StreamStudio: ${error.message}`);
        }),
      ),
    ),
    vscode.workspace.onDidCloseTextDocument((document) => cache.delete(document.uri.toString())),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration("confluid.pythonPath")) {
        cache.clear();
        clients.forEach((client) => client.dispose());
        clients.clear();
      }
    }),
    { dispose: () => clients.forEach((client) => client.dispose()) },
  );
}

export function deactivate(): void {
  // Everything is disposed through context.subscriptions.
}

/** A file URI opening at `line` (VS Code reads a `#L<n>` fragment, 1-based, as the line to show). */
function targetUri(target: Location): vscode.Uri {
  return vscode.Uri.file(target.path).with({ fragment: `L${target.line + 1}` });
}

/**
 * Open a YAML file in StreamStudio with the interpreter the Python extension has selected for it (else the one the
 * helper uses): the editor already serving its folder, or a new one in the background; then its page.
 */
async function openInStreamStudio(
  uri: vscode.Uri | undefined,
  storage: string,
  output: vscode.OutputChannel,
  shownIn?: "browser",
): Promise<void> {
  const target = uri ?? vscode.window.activeTextEditor?.document.uri;
  if (target === undefined || target.scheme !== "file") {
    throw new Error("open a YAML file first");
  }
  const open = vscode.workspace.textDocuments.find((document) => document.uri.toString() === target.toString());
  if (open?.isDirty) {
    await open.save(); // the editor reads the file on disk
  }
  const python = await pythonFor(target);
  output.appendLine(`streamstudio: opening ${target.fsPath} with ${python}`);
  const run = (args: string[]) =>
    new Promise<string>((resolve, reject) => {
      // The extension's storage as the working folder: `python -m` puts it on sys.path, and a project folder there
      // could shadow a package (a `liquifai/` checkout beside the file did).
      execFile(python, args, { cwd: storage, timeout: 120_000, env: { ...process.env, PYTHONUNBUFFERED: "1" } }, (error, stdout, stderr) => {
        output.appendLine(`$ ${python} ${args.join(" ")}`);
        [stdout, stderr].filter(Boolean).forEach((text) => output.appendLine(text.trimEnd()));
        if (error) {
          const last = stderr.trim().split("\n").pop() || error.message;
          reject(new Error(`${last} (${python}; see the Confluid output panel)`));
        } else {
          resolve(stdout);
        }
      });
    });
  const file = target.fsPath;
  const page = await vscode.window.withProgress(
    { location: vscode.ProgressLocation.Notification, title: `StreamStudio: opening ${path.basename(file)}…` },
    async () => graphAddress(await run(openArgs(file))),
  );
  if (page === undefined) {
    throw new Error("streamstudio printed no address (see the Confluid output panel)");
  }
  const address = await vscode.env.asExternalUri(vscode.Uri.parse(page));
  output.appendLine(`streamstudio: ${address.toString(true)}`);
  const where = shownIn ?? vscode.workspace.getConfiguration("confluid", target).get<string>("streamstudio.openIn", "vscode");
  if (where === "browser") {
    const app = vscode.workspace.getConfiguration("confluid", target).get<string>("streamstudio.browser", "");
    const command = browserCommand(app, address.toString(true));
    if (command === undefined) {
      await vscode.env.openExternal(address);
    } else {
      await launch(command, output);
    }
    return;
  }
  // VS Code's built-in Simple Browser, beside the YAML.
  try {
    await vscode.commands.executeCommand("simpleBrowser.api.open", address, {
      viewColumn: vscode.ViewColumn.Beside,
      preserveFocus: false,
    });
  } catch {
    await vscode.commands.executeCommand("simpleBrowser.show", address.toString(true));
  }
}

/**
 * Start the browser's command line. macOS's `open` hands the page over and returns, so its answer is waited for (an
 * application it cannot find is an error); any other command is the browser itself, left running, detached.
 */
function launch([command, args]: [string, string[]], output: vscode.OutputChannel): Promise<void> {
  output.appendLine(`$ ${command} ${args.join(" ")}`);
  return new Promise((resolve, reject) => {
    if (command === "open") {
      execFile(command, args, { timeout: 30_000 }, (error, _stdout, stderr) =>
        error ? reject(new Error(stderr.trim() || error.message)) : resolve(),
      );
      return;
    }
    const child = spawn(command, args, { detached: true, stdio: "ignore" });
    child.once("error", (error) => reject(new Error(`cannot start the browser ${command}: ${error.message}`)));
    child.once("spawn", () => {
      child.unref();
      resolve();
    });
  });
}

/** The Python extension's interpreter for `uri`; without that extension, the one the helper would use. */
async function pythonFor(uri: vscode.Uri): Promise<string> {
  const extension = vscode.extensions.getExtension<PythonApi>("ms-python.python");
  const api = extension === undefined ? undefined : extension.isActive ? extension.exports : await extension.activate();
  const selected = await selectedPython(api, uri, isFile);
  if (selected !== undefined) {
    return selected;
  }
  // No Python extension, or its interpreter is not on disk: the one the helper would use.
  const configured = vscode.workspace.getConfiguration("confluid", uri).get<string>("pythonPath", "");
  return findPython(path.dirname(uri.fsPath), configured, isFile);
}

function isFile(file: string): boolean {
  try {
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
}
