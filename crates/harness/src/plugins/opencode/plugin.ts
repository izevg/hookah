/**
 * opencode plugin for hookah: runs the project's own format, lint, and test checks on what the
 * agent edits. Supports both opencode v2 (default `{ id, setup }` export) and opencode v1
 * (`HookahPlugin` export). Install it with `hookah setup opencode` (or `--scope user`), or
 * `hookah plugin opencode > .opencode/plugins/hookah.ts`. See docs/setup/plugins/opencode.md.
 *
 * Start: when a session is created it runs `hookah hook opencode` with `event: "start"`, which
 * records the problems the project already has (in the background) so later reports only show
 * what the agent introduced.
 *
 * Edit phase: after a file-writing tool (`write`, `edit`, `multiedit`, `apply_patch`, `patch`)
 * or shell tool (`shell`, `bash`, `terminal`, `exec`, `exec_command`) it runs `hookah hook
 * opencode` and appends hookah's report to the tool output the model reads.
 *
 * Stop phase: when a session finishes a turn after edits (`session.execution.succeeded` in v2,
 * `session.idle` in v1), it runs the checks over the whole session. If they fail it injects the
 * report once as a new user message so the agent keeps working. If the checks still fail after
 * that injection, it only warns the user (no loop).
 *
 * The plugin and the binary talk through one JSON document each way (contract version `v: 1`).
 * Everything fails open: a problem in the plugin or in hookah never breaks a tool call.
 *
 * Settings (environment): `HOOKAH_BIN` is the binary to run (default `hookah` from PATH). It may
 * be a wrapper script, for example one that runs `mise exec -- hookah "$@"`.
 */
import { spawn } from "node:child_process"
import { resolve } from "node:path"

const CONTRACT = 1
const EDIT_TIMEOUT_MS = 30_000
const STOP_TIMEOUT_MS = 120_000
const START_TIMEOUT_MS = 10_000
const MAX_TOAST = 600
const MAX_SESSIONS = 256

/** hookah's answer: `block` means the model must act on `model_text`; `user_text` is for people. */
type Reply = { v?: number; block?: boolean; model_text?: string; user_text?: string }

type Host = {
  directory: string
  log: (level: "info" | "warn", message: string) => void | Promise<void>
  warnUser: (text: string) => void | Promise<void>
  promptSession: (sessionID: string, text: string) => Promise<void>
}

/** Tools whose `filePath` or `path` argument names the one file they write. */
const FILE_TOOLS = new Set(["write", "edit", "multiedit"])

const SHELL_TOOLS = new Set(["bash", "terminal", "exec", "shell", "exec_command"])

type Args = Record<string, unknown>
type ToolResult = { content?: unknown; output?: unknown }
type Model = { providerID?: string; id?: string; modelID?: string }
type Session = { sessionID?: string; parentID?: string; model?: Model }
type Tool = { sessionID?: string; tool: string; callID: string; args?: unknown }
type Chat = { sessionID?: string; model?: Model | string; provider?: { id?: string } }
type EventV1 = { type: string; properties?: { sessionID?: string; info?: Session & Model } }
type EventV2 = { type: string; data?: Session }
type Client = {
  app: { log(request: { body: Args }): Promise<unknown> }
  tui: { showToast(request: { body: Args }): Promise<unknown> }
  session: { promptAsync(request: Args): Promise<unknown> }
}
type ToolEvent = Tool & { status: string; input?: unknown; result?: ToolResult }
type Context = {
  location?: { directory?: string }
  session: { prompt(request: { sessionID: string; text: string }): Promise<unknown> }
  event: { subscribe(filter: { signal: AbortSignal; types: string[] }): AsyncIterable<EventV2> }
  tool: { hook(name: string, handler: (event: ToolEvent) => Promise<void>): Promise<{ dispose?(): void }> }
}

function fields(args: unknown): Args {
  return args && typeof args === "object" ? args as Args : {}
}

function shellCommand(tool: string, args: unknown): string | undefined {
  if (!SHELL_TOOLS.has(tool)) return
  const input = fields(args)
  const text = input.command ?? input.cmd
  return typeof text === "string" && text.trim() ? text : undefined
}

function editedFiles(tool: string, args: unknown): string[] {
  if (tool === "apply_patch" || tool === "patch") {
    const text = typeof args === "string" ? args : fields(args).patchText
    return typeof text === "string" ? patchedFiles(text) : []
  }
  if (!FILE_TOOLS.has(tool)) return []
  const input = fields(args)
  const file = input.filePath ?? input.path
  return typeof file === "string" && file ? [file] : []
}

/** Added, updated, and moved-to files of an `apply_patch` text; deletions are skipped. */
function patchedFiles(patch: string): string[] {
  const files: string[] = []
  for (const line of patch.split("\n")) {
    const add = /^\*\*\* (?:Add|Update) File:\s*(.+?)\s*$/.exec(line)
    const move = /^\*\*\* Move to:\s*(.+?)\s*$/.exec(line)
    if (add) files.push(add[1])
    else if (move && files.length > 0) files[files.length - 1] = move[1]
  }
  return [...new Set(files)]
}

/** Composes `provider/model` when provider is known, preserving any `/` inside routed model IDs. */
function formatModel(provider: unknown, model: unknown): string | undefined {
  if (typeof model !== "string" || !model) return undefined
  if (typeof provider !== "string" || !provider) return model
  const prefix = `${provider}/`
  return model.toLowerCase().startsWith(prefix.toLowerCase()) ? model : `${prefix}${model}`
}

/** Appends hookah's model report to an OpenCode v2 `execute.after` result object. */
function appendV2ToolResult(result: ToolResult, modelText: string): ToolResult {
  if (!result || typeof result !== "object") return result
  if (typeof result.content === "string") {
    return { ...result, content: `${result.content}\n\n${modelText}` }
  }
  if (Array.isArray(result.content) && result.content.length > 0) {
    const part = { type: "text", text: `\n\n${modelText}` }
    return { ...result, content: [...result.content, part] }
  }
  if (typeof result.output === "string") {
    return { ...result, output: `${result.output}\n\n${modelText}` }
  }
  return { ...result, content: modelText }
}

type Run = { code: number | null; signal: string | null; out: string; err: string }

function run(host: Host, payload: Args, timeout: number, bin: string) {
  return new Promise<Run>((finish, reject) => {
    const child = spawn(bin, ["hook", "opencode"], { cwd: host.directory, timeout })
    let out = ""
    let err = ""
    child.on("error", reject)
    child.on("close", (code, signal) => finish({ code, signal, out, err }))
    child.stdout.on("data", (d) => (out += d))
    child.stderr.on("data", (d) => (err += d))
    child.stdin.on("error", () => undefined)
    child.stdin.end(JSON.stringify({ v: CONTRACT, cwd: host.directory, ...payload }))
  })
}

function spawnError(bin: string, e: NodeJS.ErrnoException) {
  return e.code === "ENOENT" ? "`" + bin + "` not found; install hookah or set HOOKAH_BIN" : "cannot run " + bin + ": " + e.message
}

async function callHookah(host: Host, payload: Args, timeout: number) {
  const bin = process.env.HOOKAH_BIN || "hookah"
  function warn(message: string) {
    void host.warnUser("hookah: " + message + "; skipping checks")
    return undefined
  }
  const result = await run(host, payload, timeout, bin).catch((e) => warn(spawnError(bin, e)))
  if (!result) return
  const { code, signal, out, err } = result
  if (signal) return warn(bin + " timed out after " + timeout / 1000 + "s")
  if (code !== 0 || !out.trim()) return reportExit(payload, result, bin, warn)
  return readReply(out, err.trim(), warn)
}

function reportExit(payload: Args, { code, err }: Run, bin: string, warn: (message: string) => undefined) {
  if (code !== 0 || payload.event !== "shell") return warn(err.trim() || bin + " exited " + code)
  if (err.trim()) warn(err.trim())
}

function readReply(out: string, warning: string, warn: (message: string) => undefined) {
  let reply: Reply | null
  try {
    reply = JSON.parse(out)
  } catch {
    return warn("unreadable reply")
  }
  if (reply === null) return warn("unreadable reply")
  if (reply.v !== CONTRACT) return warn("unknown reply version")
  if (warning) warn(warning)
  return reply
}

function createSessions(host: Host) {
  /** Latest model seen per session. */
  const models = new Map<string, string>()
  /** Top-level sessions started before a model was known; retried non-blockingly once learned. */
  const needsModelStart = new Set<string>()
  /** Sessions that edited files since their last stop check. */
  const dirty = new Set<string>()
  /** Sessions whose latest turn was started by a message this plugin injected (the loop guard). */
  const continuing = new Set<string>()
  /** Sessions with a stop check in flight. */
  const checking = new Set<string>()

  function remember(sessionID: string, model: string) {
    models.delete(sessionID)
    models.set(sessionID, model)
    while (models.size > MAX_SESSIONS) {
      const inactive = [...models.keys()].find((key) =>
        !dirty.has(key) && !continuing.has(key) && !checking.has(key) && !needsModelStart.has(key))
      const victim = inactive ?? models.keys().next().value
      if (victim === undefined) break
      models.delete(victim)
    }
  }

  function getModel(sessionID: string) {
    const model = models.get(sessionID)
    if (model !== undefined) remember(sessionID, model)
    return model
  }

  function startBaseline(sessionID: string, model?: string) {
    const payload = { event: "start", session_id: sessionID, already_continuing: false, model }
    return callHookah(host, payload, START_TIMEOUT_MS).then(async (reply) => {
      if (reply?.user_text) await host.warnUser(reply.user_text)
    }).catch((e) => host.log("warn", "hookah session start failed: " + e))
  }

  const rememberModel = (sessionID: unknown, provider: unknown, model: unknown) => {
    const name = formatModel(provider, model)
    if (typeof sessionID !== "string" || !sessionID || !name) return
    remember(sessionID, name)
    // Retry an idempotent start when the initial event had no model for the filter.
    if (needsModelStart.delete(sessionID)) void startBaseline(sessionID, name)
  }

  const forgetSession = (sessionID: unknown) => {
    if (typeof sessionID !== "string" || !sessionID) return
    models.delete(sessionID)
    needsModelStart.delete(sessionID)
    dirty.delete(sessionID)
    continuing.delete(sessionID)
    checking.delete(sessionID)
  }

  async function onSessionCreated(sessionID: unknown, parentID: unknown) {
    // Subagent sessions work on the parent's project: they get a baseline lazily if needed.
    if (typeof sessionID !== "string" || !sessionID || parentID) return
    const model = getModel(sessionID)
    if (!model && needsModelStart.size >= MAX_SESSIONS) {
      const oldest = needsModelStart.values().next().value
      if (oldest !== undefined) needsModelStart.delete(oldest)
    }
    if (!model) needsModelStart.add(sessionID)
    await startBaseline(sessionID, model)
  }

  return { dirty, checking, continuing, getModel, rememberModel, forgetSession, onSessionCreated }
}

function createHookahCore(host: Host) {
  const sessions = createSessions(host)
  const { dirty, checking, continuing, getModel } = sessions

  function onToolAfter(tool: string, args: unknown, sessionID: unknown) {
    if (typeof sessionID !== "string" || !sessionID) return
    const files = editedFiles(tool, args)
    const command = shellCommand(tool, args)
    if (!command && files.length === 0) return
    if (!command) dirty.add(sessionID)
    const dir = fields(args).workdir
    const cwd = typeof dir === "string" ? resolve(host.directory, dir) : host.directory
    return callHookah(host, {
      ...(command ? { event: "shell", command, cwd } : { event: "edit", files }),
      session_id: sessionID, already_continuing: false, model: getModel(sessionID),
    }, EDIT_TIMEOUT_MS)
  }

  async function stop(sessionID: string, injected: boolean) {
    dirty.delete(sessionID)
    continuing.delete(sessionID)
    const reply = await callHookah(host, {
      event: "stop", session_id: sessionID, already_continuing: injected, model: getModel(sessionID),
    }, STOP_TIMEOUT_MS)
    if (reply?.user_text) await host.warnUser(reply.user_text)
    if (!reply?.block || !reply.model_text) return
    continuing.add(sessionID)
    await host.promptSession(sessionID, reply.model_text).catch((e) => {
      continuing.delete(sessionID)
      throw e
    })
  }

  const onSessionIdle = async (sessionID: unknown) => {
    if (typeof sessionID !== "string" || !sessionID) return
    const injected = continuing.has(sessionID)
    if (checking.has(sessionID) || (!dirty.has(sessionID) && !injected)) return
    checking.add(sessionID)
    await stop(sessionID, injected)
      .catch((e) => host.log("warn", "hookah stop check failed: " + e))
      .finally(() => checking.delete(sessionID))
  }

  return { ...host, ...sessions, onToolAfter, onSessionIdle }
}

type Core = ReturnType<typeof createHookahCore>

async function onEvent(core: Core, event: EventV1) {
  const info = event.properties?.info
  switch (event.type) {
    case "message.updated":
      core.rememberModel(info?.sessionID, info?.providerID ?? info?.model?.providerID, info?.modelID ?? info?.model?.modelID)
      break
    case "session.deleted":
      core.forgetSession(info?.id ?? event.properties?.sessionID)
      break
    case "session.created":
      await core.onSessionCreated(info?.id, info?.parentID)
      break
    case "session.idle":
      await core.onSessionIdle(event.properties?.sessionID)
  }
}

function toolHooks(core: Core) {
  const pendingArgs = new Map<string, unknown>()
  const failed = (e: unknown) => core.log("warn", "hookah edit check failed: " + e)

  async function before(input: Tool, output: { args: unknown }) {
    try {
      if (!shellCommand(input.tool, output.args) && !editedFiles(input.tool, output.args).length) return
      if (pendingArgs.size > 64) pendingArgs.clear()
      pendingArgs.set(input.callID, output.args)
    } catch (error) {
      await failed(error)
    }
  }

  async function after(input: Tool, output: ToolResult) {
    const args = input.args ?? pendingArgs.get(input.callID)
    pendingArgs.delete(input.callID)
    const reply = await core.onToolAfter(input.tool, args, input.sessionID)
    if (!reply) return
    if (reply.model_text && typeof output.output === "string") {
      output.output = `${output.output}\n\n${reply.model_text}`
    }
    if (reply.user_text) await core.warnUser(reply.user_text)
  }

  return {
    "tool.execute.before": before,
    "tool.execute.after": (input: Tool, output: ToolResult) => after(input, output).catch(failed),
  }
}

/** OpenCode v1 plugin entrypoint. */
export const HookahPlugin = ({ client, directory }: { client: Client; directory: string }) => {
  // Host services may be unavailable during startup or shutdown, even for diagnostics.
  async function notify(send: () => Promise<unknown>) {
    try {
      await send()
    } catch (error) {
      console.warn("[hookah] notification failed", error)
    }
  }

  async function log(level: "info" | "warn", message: string) {
    await notify(() => client.app.log({ body: { service: "hookah", level, message } }))
  }

  /** Tells the user only (never the model): a toast, plus a log line for the record. */
  const warnUser = async (text: string) => {
    const message = text.length > MAX_TOAST ? `${text.slice(0, MAX_TOAST)}...` : text
    const body = { title: "hookah", message, variant: "warning", duration: 8000 }
    await notify(() => client.tui.showToast({ body }))
    await log("warn", text)
  }

  const core = createHookahCore({
    directory,
    log,
    warnUser,
    promptSession: async (id, text) => {
      await client.session.promptAsync({
        path: { id },
        body: { parts: [{ type: "text", text }] },
      })
    },
  })

  const failed = (e: unknown) => log("warn", "hookah session event failed: " + e)
  async function chat(input: Chat) {
    try {
      if (!input) return
      const model = input.model
      const provider = typeof model === "object" ? model?.providerID : undefined
      core.rememberModel(input.sessionID, provider ?? input.provider?.id, typeof model === "string" ? model : model?.id)
    } catch (error) {
      await failed(error)
    }
  }

  return Promise.resolve({
    ...toolHooks(core),
    "chat.params": chat,
    event: ({ event }: { event: EventV1 }) => onEvent(core, event).catch(failed),
  })
}

async function onV2Event(core: Core, item: EventV2) {
  const { sessionID, parentID, model } = item?.data ?? {}
  function remember() {
    core.rememberModel(sessionID, model?.providerID, model?.id ?? model?.modelID)
  }
  switch (item?.type) {
    case "session.model.selected":
      remember()
      break
    case "session.created":
      if (model) remember()
      await core.onSessionCreated(sessionID, parentID)
      break
    case "session.deleted":
      core.forgetSession(sessionID)
      break
    case "session.execution.succeeded":
      await core.onSessionIdle(sessionID)
  }
}

async function afterV2(core: Core, event: ToolEvent) {
  if (event?.status !== "completed") return
  const reply = await core.onToolAfter(event.tool, event.input, event.sessionID)
  if (!reply) return
  if (reply.model_text && event.result) {
    event.result = appendV2ToolResult(event.result, reply.model_text)
  }
  if (reply.user_text) await core.warnUser(reply.user_text)
}

/** OpenCode v2 plugin definition (`{ id, setup }`). */
export default {
  id: "hookah",
  async setup(ctx: Context) {
    const noop = () => undefined
    if (!ctx || typeof ctx.tool?.hook !== "function" || typeof ctx.event?.subscribe !== "function") {
      return noop
    }
    const dir = ctx.location?.directory
    const directory = typeof dir === "string" && dir ? dir : process.cwd()

    const core = createHookahCore({
      directory,
      log: (level, message) => {
        if (level === "warn") console.warn(`[hookah] ${message}`)
      },
      warnUser: (text) => {
        console.warn(`[hookah] ${text}`)
      },
      promptSession: async (sessionID, text) => {
        await ctx.session.prompt({ sessionID, text })
      },
    })

    const toolAfter = await ctx.tool.hook("execute.after", (event) =>
      afterV2(core, event).catch((e) => core.log("warn", "hookah edit check failed: " + e)))

    const controller = new AbortController()
    const consume = async () => {
      for await (const item of ctx.event.subscribe({
        signal: controller.signal,
        types: [
          "session.created", "session.deleted", "session.model.selected", "session.execution.succeeded",
        ],
      })) {
        if (controller.signal.aborted) break
        await onV2Event(core, item)
      }
    }
    const consuming = consume().catch((e) => {
      if (!controller.signal.aborted) {
        void core.log("warn", `hookah event subscription failed: ${e}`)
      }
    })

    return async () => {
      controller.abort()
      try {
        await toolAfter?.dispose?.()
      } finally {
        await consuming
      }
    }
  },
}
