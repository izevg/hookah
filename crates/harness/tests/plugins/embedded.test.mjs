import assert from "node:assert/strict"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import test from "node:test"

import openclaw from "../../src/plugins/openclaw/plugin.js"
import pi from "../../src/plugins/pi/extension.ts"

// Node runs the fixture as "node hook <harness>" in the workspace supplied by the plugin.
function workspace(t) {
  const cwd = mkdtempSync(join(tmpdir(), "hookah-plugin-"))
  const previous = process.env.HOOKAH_BIN
  process.env.HOOKAH_BIN = process.execPath
  t.after(() => {
    if (previous === undefined) delete process.env.HOOKAH_BIN
    else process.env.HOOKAH_BIN = previous
    rmSync(cwd, { recursive: true, force: true })
  })
  writeFileSync(join(cwd, "hook"), `
    const fs = require("node:fs")
    const request = JSON.parse(fs.readFileSync(0, "utf8"))
    fs.appendFileSync("calls", JSON.stringify(request) + "\\n")
    if (request.command === "broken") process.stdout.write("{")
    else if (request.event === "edit") console.log('{"v":1,"model_text":"edit advice"}')
    else if (request.event === "stop" && !request.already_continuing)
      console.log('{"v":1,"block":true,"model_text":"fix this"}')
    else if (request.event !== "shell") console.log('{"v":1,"block":false}')
  `)
  const calls = () => readFileSync(join(cwd, "calls"), "utf8").trim().split("\n").map(line => JSON.parse(line))
  return { cwd, calls }
}

test("OpenClaw retains the workspace and model across hooks and requests only one revision", async t => {
  const { cwd, calls } = workspace(t)
  const hooks = new Map()
  const warnings = []
  const queued = []
  openclaw.register({
    on: (name, callback) => hooks.set(name, callback),
    registerAgentToolResultMiddleware: callback => hooks.set("tool", callback),
    logger: { warn: message => warnings.push(message) },
    session: { workflow: {
      steerActiveRun: async () => ({ steered: false }),
      enqueueNextTurnInjection: async guidance => { queued.push(guidance); return { enqueued: true } },
    } },
  })
  const ctx = { sessionKey: "session" }
  const tool = hooks.get("tool")
  hooks.get("before_model_resolve")({ model: "model", provider: "provider" }, { ...ctx, workspaceDir: cwd })
  await hooks.get("session_start")(ctx, ctx)
  const result = await tool({ toolName: "write", args: { path: "a.ts" }, result: { content: [] } }, ctx)
  assert.equal(result.result.content[0].text, "edit advice")
  const finish = hooks.get("before_agent_finalize")
  assert.deepEqual(await finish({}, ctx), { action: "revise", reason: "fix this" })
  assert.equal(queued[0].text, "fix this")
  assert.equal(await finish({}, ctx), undefined)
  await finish({}, ctx)
  const requests = calls()
  assert.deepEqual(requests.map(r => r.event), ["start", "edit", "stop", "stop"])
  assert.deepEqual(requests[1].files, [join(cwd, "a.ts")])
  assert.ok(requests.every(r => r.model === "provider/model" && r.cwd === cwd && r.session_id === "session"))
  assert.equal(requests[3].already_continuing, true)
  assert.equal(await tool({ toolName: "shell", args: { command: "broken" } }, ctx), undefined)
  assert.match(warnings.at(-1), /unreadable reply/)
  hooks.get("session_end")({}, ctx)
})

test("Pi preserves tool content, defers aborted turns and stops after one injected run", async t => {
  const { cwd, calls } = workspace(t)
  const hooks = new Map()
  const messages = []
  const warnings = []
  pi({
    on: (name, callback) => hooks.set(name, callback),
    sendMessage: message => messages.push(message.content),
  })
  const ctx = {
    cwd, model: { provider: "provider", id: "provider/model" }, sessionManager: { getSessionId: () => "session" },
    isIdle: () => true, hasUI: true, ui: { notify: text => warnings.push(text) },
  }
  const tool = hooks.get("tool_result")
  const finish = hooks.get("agent_end")
  await hooks.get("session_start")({ reason: "startup" }, ctx)
  const content = [{ type: "text", text: "ok" }]
  const reply = await tool({ toolName: "edit", input: { path: "a.ts" }, content }, ctx)
  assert.deepEqual(reply.content, [...content, { type: "text", text: "\nedit advice" }])
  await finish({ messages: [{ role: "assistant", stopReason: "aborted" }] }, ctx)
  assert.equal(calls().length, 2)
  for (let i = 0; i < 3; i++) await finish({ messages: [] }, ctx)
  assert.deepEqual(messages, ["fix this"])
  assert.deepEqual(calls().map(r => r.already_continuing), [false, false, false, true])
  assert.ok(calls().every(r => r.model === "provider/model"))
  assert.equal(await tool({ toolName: "bash", input: { command: "broken" }, content }, ctx), undefined)
  assert.match(warnings.at(-1), /unreadable reply/)
})

test("Pi writes a non-interactive stop report before injecting or resolving agent_end", async t => {
  const { cwd } = workspace(t)
  const hooks = new Map()
  const events = []
  t.mock.method(process.stderr, "write", chunk => { events.push(chunk); return true })
  pi({
    on: (name, callback) => hooks.set(name, callback),
    sendMessage: message => events.push("injected " + message.content),
  })
  const ctx = { cwd, hasUI: false, sessionManager: { getSessionId: () => "session" }, isIdle: () => true }
  await hooks.get("tool_result")({ toolName: "edit", input: { path: "a.ts" }, content: [] }, ctx)

  await hooks.get("agent_end")({ messages: [] }, ctx)
  events.push("resolved")

  assert.deepEqual(events, ["fix this\n", "injected fix this", "resolved"])
})

test("Pi checks edits without a model when the context is stale and leaves the TUI alone", async t => {
  const { cwd, calls } = workspace(t)
  const hooks = new Map()
  const errors = t.mock.method(console, "error", () => {})
  const warnings = []
  pi({ on: (name, callback) => hooks.set(name, callback) })
  const ctx = {
    cwd, hasUI: true, sessionManager: { getSessionId: () => "session" },
    get model() { throw new Error("stale context") },
    ui: { notify: text => warnings.push(text) },
  }

  const result = await hooks.get("tool_result")({ toolName: "edit", input: { path: "a.ts" }, content: [] }, ctx)

  assert.deepEqual(result.content, [{ type: "text", text: "\nedit advice" }])
  assert.equal("model" in calls()[0], false)
  assert.equal(errors.mock.callCount(), 0)
  assert.deepEqual(warnings, [])
})

test("Pi reports a session failure through the active TUI", async t => {
  const hooks = new Map()
  const errors = t.mock.method(console, "error", () => {})
  const warnings = []
  pi({ on: (name, callback) => hooks.set(name, callback) })
  const ctx = {
    hasUI: true, ui: { notify: (...args) => warnings.push(args) },
    sessionManager: { getSessionId() { throw new Error("session closed") } },
  }

  await hooks.get("session_start")({ reason: "startup" }, ctx)

  assert.deepEqual(warnings, [["hookah: session start failed: Error: session closed", "warning"]])
  assert.equal(errors.mock.callCount(), 0)
})

test("OpenClaw warns and skips checks when a request throws a non-error value", async () => {
  const hooks = new Map()
  const warnings = []
  openclaw.register({
    on: (name, callback) => hooks.set(name, callback),
    registerAgentToolResultMiddleware: callback => hooks.set("tool", callback),
    logger: { warn: message => warnings.push(message) },
  })
  const ctx = { sessionKey: { toJSON() { throw null } } }

  const result = await hooks.get("tool")({ toolName: "shell", args: { command: "pwd" } }, ctx)

  assert.equal(result, undefined)
  assert.deepEqual(warnings, ["hookah: null; skipping checks"])
})
