// Opening a YAML file in StreamStudio: the interpreter, the running editors, the command line, the page.

import assert from "node:assert/strict";
import { test } from "node:test";
import { graphAddress, openArgs, PythonApi, selectedPython } from "../streamstudio";

test("the graph is opened by its file, on the editor already serving its folder or a new one", () => {
  assert.deepEqual(openArgs("/w/my graphs/demo.yaml"), [
    "-m", "streamstudio.cli", "open", "/w/my graphs/demo.yaml", "--auto_port", "--background", "--browser", "never",
  ]);
});

test("the page is the last address printed", () => {
  const printed = "streamstudio: serving 'g' on http://127.0.0.1:8191  — /g\n  http://127.0.0.1:8191/?graph=demo\n";
  assert.equal(graphAddress(printed), "http://127.0.0.1:8191/?graph=demo");
  assert.equal(graphAddress("nothing"), undefined);
});

test("the Python extension's selected interpreter, resolved to its executable", async () => {
  const api = (resolved: unknown): PythonApi => ({
    environments: {
      getActiveEnvironmentPath: () => ({ path: "/w/.venv/bin/python" }),
      resolveEnvironment: async () => resolved as never,
    },
  });
  const any = () => true;
  assert.equal(await selectedPython(api({ executable: { uri: { fsPath: "/w/.venv/bin/python3" } } }), "r", any), "/w/.venv/bin/python3");
  assert.equal(await selectedPython(api(undefined), "r", any), "/w/.venv/bin/python");
  assert.equal(await selectedPython(undefined, "r", any), undefined);
  assert.equal(await selectedPython({}, "r", any), undefined);
});

test("an interpreter that is not on disk is never used: the window's, else none", async () => {
  // As seen in a multi-root workspace: the file's folder answers a path under another folder.
  const answers = new Map<unknown, string>([["r", "/w/taidal/.venv/bin/python"], [undefined, "/w/.venv/bin/python"]]);
  const api: PythonApi = {
    environments: {
      getActiveEnvironmentPath: (resource) => ({ path: answers.get(resource)! }),
      resolveEnvironment: async () => undefined,
    },
  };
  assert.equal(await selectedPython(api, "r", (file) => file === "/w/.venv/bin/python"), "/w/.venv/bin/python");
  assert.equal(await selectedPython(api, "r", () => false), undefined);
});
