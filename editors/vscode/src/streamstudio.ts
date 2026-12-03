// Opening a YAML file in StreamStudio (the graph editor): which Python runs it, the command lines, and reading what
// they print. Nothing here imports `vscode`, so it is tested under plain Node (src/test/streamstudio.test.ts).

/** The module whose `main` is the `streamstudio` command line: `python -m streamstudio.cli …`. */
export const MODULE = "streamstudio.cli";

/** The part of the Python extension's API (`ms-python.python`'s exports) used to find its selected interpreter. */
export interface PythonApi {
  environments?: {
    getActiveEnvironmentPath(resource?: unknown): { path: string };
    resolveEnvironment(environment: { path: string } | string): Promise<{ executable: { uri?: { fsPath: string } } } | undefined>;
  };
}

/**
 * The interpreter the Python extension has selected — for `resource`'s folder, else for the window — as an executable
 * that exists; undefined when there is no Python extension or none of its answers is a file. (In a multi-root
 * workspace it was seen to answer `${workspaceFolder:<name>}` expanded against another folder: a path that is not
 * there.)
 */
export async function selectedPython(
  api: PythonApi | undefined,
  resource: unknown,
  isFile: (file: string) => boolean,
): Promise<string | undefined> {
  const environments = api?.environments;
  if (environments === undefined) {
    return undefined;
  }
  for (const scope of [resource, undefined]) {
    const active = environments.getActiveEnvironmentPath(scope);
    if (!active?.path) {
      continue;
    }
    const resolved = await environments.resolveEnvironment(active).catch(() => undefined);
    const executable = resolved?.executable.uri?.fsPath ?? active.path;
    if (isFile(executable)) {
      return executable;
    }
  }
  return undefined;
}

/**
 * The arguments that open `file`'s graph. StreamStudio answers from the editor already serving its folder, on
 * whatever port it took; else it starts one in the background on the next free port. The extension opens the page.
 */
export function openArgs(file: string): string[] {
  return ["-m", MODULE, "open", file, "--auto_port", "--background", "--browser", "never"];
}

/** The page that opens on the graph: the last address `streamstudio open` prints. */
export function graphAddress(output: string): string | undefined {
  const addresses = output.match(/https?:\/\/\S+/g);
  return addresses ? addresses[addresses.length - 1] : undefined;
}

/**
 * The command line that opens `url` in the browser `app` names (the `confluid.streamstudio.browser` setting): on macOS
 * an application's name or path (`open -a "Google Chrome" <url>`), elsewhere a command (`firefox`, a path to
 * `chrome.exe`) given the address. Undefined for an empty setting: the system's default browser opens it.
 */
export function browserCommand(
  app: string,
  url: string,
  platform: NodeJS.Platform = process.platform,
): [string, string[]] | undefined {
  const name = app.trim();
  if (!name) {
    return undefined;
  }
  return platform === "darwin" ? ["open", ["-a", name, url]] : [name, [url]];
}
