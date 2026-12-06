import assert from "node:assert/strict"
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"
import test from "node:test"
import { fileURLToPath, pathToFileURL } from "node:url"

const here = dirname(fileURLToPath(import.meta.url))
const pluginUrl = pathToFileURL(resolve(here, "../plugin.ts")).href

function makeFakeHookah(dir, replyMap) {
  const logFile = join(dir, "calls.jsonl")
  const script = join(dir, "fake-hookah.mjs")
  writeFileSync(
    script,
    `#!/usr/bin/env node
import { appendFileSync, readFileSync } from "node:fs"
const raw = readFileSync(0, "utf8")
appendFileSync(${JSON.stringify(logFile)}, raw + "\\n")
const req = JSON.parse(raw)
const replies = ${JSON.stringify(replyMap)}
const reply = replies[req.event] ?? { v: 1, block: false }
process.stdout.write(JSON.stringify(reply))
`,
  )
  chmodSync(script, 0o755)
  return {
    script,
    readCalls() {
      try {
        return readFileSync(logFile, "utf8")
          .trim()
          .split("\n")
          .filter(Boolean)
          .map((line) => JSON.parse(line))
      } catch {
        return []
      }
    },
  }
}

test("opencode v2 default definition registers hooks, handles edit/shell/stop, and disposes cleanly", async () => {
  const mod = await import(pluginUrl)
  assert.equal(mod.default?.id, "hookah")
  assert.equal(typeof mod.default?.setup, "function")

  // Non-server contexts (e.g. TUI probe) must return a no-op disposer without throwing.
  const noopDispose = await mod.default.setup({})
  assert.equal(typeof noopDispose, "function")
  await noopDispose()

  const dir = mkdtempSync(join(tmpdir(), "hookah-oc-v2-"))
  const prevBin = process.env.HOOKAH_BIN
  try {
    const fake = makeFakeHookah(dir, {
      start: { v: 1, block: false },
      edit: { v: 1, block: true, model_text: "hookah: 1 problem" },
      shell: { v: 1, block: false, model_text: "[hookah] shell advisory" },
      stop: { v: 1, block: true, model_text: "hookah: fix stop failure" },
    })
    process.env.HOOKAH_BIN = fake.script

    const toolHooks = new Map()
    let toolDisposed = false
    const prompts = []
    const queue = []
    let wake = null
    let closed = false
    const pushEvent = (item) => {
      queue.push(item)
      if (wake) {
        const fn = wake
        wake = null
        fn()
      }
    }

    const ctx = {
      location: { directory: dir },
      tool: {
        async hook(name, fn) {
          toolHooks.set(name, fn)
          return {
            async dispose() {
              toolDisposed = true
            },
          }
        },
      },
      session: {
        async prompt(req) {
          prompts.push(req)
        },
      },
      event: {
        subscribe({ signal, types }) {
          assert.ok(types.includes("session.created"))
          assert.ok(types.includes("session.execution.succeeded"))
          signal?.addEventListener("abort", () => {
            closed = true
            pushEvent(null)
          })
          return {
            async *[Symbol.asyncIterator]() {
              while (!closed) {
                if (queue.length === 0) {
                  await new Promise((r) => (wake = r))
                }
                const next = queue.shift()
                if (next === null || next === undefined) break
                yield next
              }
            },
          }
        },
      },
    }

    const dispose = await mod.default.setup(ctx)
    const after = toolHooks.get("execute.after")
    assert.equal(typeof after, "function")

    // Session creation with model triggers start baseline; subagent session is skipped.
    pushEvent({
      type: "session.created",
      data: { sessionID: "ses-1", model: { providerID: "anthropic", id: "claude-sonnet-4-6" } },
    })
    pushEvent({
      type: "session.created",
      data: { sessionID: "ses-child", parentID: "ses-1" },
    })
    await new Promise((r) => setTimeout(r, 150))

    // Edit tool with string content appends model_text.
    const editEvent = {
      tool: "edit",
      sessionID: "ses-1",
      input: { path: "src/app.ts" },
      status: "completed",
      result: { content: "edited ok" },
    }
    await after(editEvent)
    assert.equal(editEvent.result.content, "edited ok\n\nhookah: 1 problem")

    // Freeform patch tool with array content appends text part.
    const patchEvent = {
      tool: "patch",
      sessionID: "ses-1",
      input: "*** Update File: src/other.ts\n",
      status: "completed",
      result: { content: [{ type: "text", text: "patched" }] },
    }
    await after(patchEvent)
    assert.deepEqual(patchEvent.result.content, [
      { type: "text", text: "patched" },
      { type: "text", text: "\n\nhookah: 1 problem" },
    ])

    // Shell tool with output-only result forwards command + resolved workdir.
    const shellEvent = {
      tool: "shell",
      sessionID: "ses-1",
      input: { command: "echo x > src/a.ts", workdir: "sub" },
      status: "completed",
      result: { output: "done" },
    }
    await after(shellEvent)
    assert.equal(shellEvent.result.output, "done\n\n[hookah] shell advisory")

    // Turn completion triggers stop check and injects prompt once via ctx.session.prompt.
    pushEvent({ type: "session.execution.succeeded", data: { sessionID: "ses-1" } })
    await new Promise((r) => setTimeout(r, 200))
    assert.deepEqual(prompts, [{ sessionID: "ses-1", text: "hookah: fix stop failure" }])

    const calls = fake.readCalls()
    assert.deepEqual(
      calls.map((c) => c.event),
      ["start", "edit", "edit", "shell", "stop"],
    )
    assert.equal(calls[0].model, "anthropic/claude-sonnet-4-6")
    assert.deepEqual(calls[2].files, ["src/other.ts"])
    assert.equal(calls[3].cwd, resolve(dir, "sub"))
    assert.equal(calls[4].already_continuing, false)

    await dispose()
    assert.equal(toolDisposed, true)
  } finally {
    if (prevBin === undefined) delete process.env.HOOKAH_BIN
    else process.env.HOOKAH_BIN = prevBin
    rmSync(dir, { recursive: true, force: true })
  }
})

test("opencode v1 HookahPlugin export remains backwards compatible", async () => {
  const mod = await import(pluginUrl)
  assert.equal(typeof mod.HookahPlugin, "function")

  const dir = mkdtempSync(join(tmpdir(), "hookah-oc-v1-"))
  const prevBin = process.env.HOOKAH_BIN
  try {
    const fake = makeFakeHookah(dir, {
      edit: { v: 1, block: true, model_text: "hookah: v1 edit" },
      stop: { v: 1, block: true, model_text: "hookah: v1 stop" },
    })
    process.env.HOOKAH_BIN = fake.script

    const prompts = []
    const hooks = await mod.HookahPlugin({
      directory: dir,
      client: {
        app: { log: async () => undefined },
        tui: { showToast: async () => undefined },
        session: {
          promptAsync: async (req) => {
            prompts.push(req)
          },
        },
      },
    })

    await hooks["tool.execute.before"](
      { tool: "write", callID: "c1" },
      { args: { filePath: "a.ts" } },
    )
    const out = { output: "written" }
    await hooks["tool.execute.after"]({ tool: "write", callID: "c1", sessionID: "s1" }, out)
    assert.equal(out.output, "written\n\nhookah: v1 edit")

    await hooks.event({ event: { type: "session.idle", properties: { sessionID: "s1" } } })
    assert.deepEqual(prompts, [
      { path: { id: "s1" }, body: { parts: [{ type: "text", text: "hookah: v1 stop" }] } },
    ])
  } finally {
    if (prevBin === undefined) delete process.env.HOOKAH_BIN
    else process.env.HOOKAH_BIN = prevBin
    rmSync(dir, { recursive: true, force: true })
  }
})
