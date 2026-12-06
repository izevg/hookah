import assert from "node:assert/strict"
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync } from "node:fs"
import { stripTypeScriptTypes } from "node:module"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import test from "node:test"

test("Pi shell advice resolves workdir and cwd against the session directory", async (t) => {
  const scratch = mkdtempSync(join(tmpdir(), "hookah-pi-shell-"))
  t.after(() => rmSync(scratch, { recursive: true, force: true }))
  const root = realpathSync(scratch)
  const child = join(root, "nested workspace")
  mkdirSync(child)

  process.env.HOOKAH_BIN = resolve(process.env.HOOKAH_BIN ?? "target/debug/hookah")
  process.env.HOOKAH_SHELL_GUARD = "on"
  const source = stripTypeScriptTypes(readFileSync(new URL("../extension.ts", import.meta.url), "utf8"))
  const extension = (await import("data:text/javascript;base64," + Buffer.from(source).toString("base64"))).default
  const hooks = new Map()
  extension({ on: (event, callback) => hooks.set(event, callback) })
  const result = hooks.get("tool_result")
  const context = { cwd: root, sessionManager: { getSessionId: () => "pi-shell-test" } }

  for (const [directories, expected] of [
    [{ workdir: "nested workspace", cwd: root }, "a.rs"],
    [{ cwd: child }, "a.rs"],
    [{ workdir: "", cwd: child }, "a.rs"],
    [{}, "'nested workspace/a.rs'"],
  ]) {
    const path = join(child, "a.rs").replaceAll("\\", "/")
    const reply = await result({
      toolName: "bash",
      input: { command: "echo hi > '" + path + "'", ...directories },
      content: [],
    }, context)
    assert.ok(reply?.content[0]?.text.includes("hookah check " + expected + "' BY HAND"), JSON.stringify(reply))
  }
})
