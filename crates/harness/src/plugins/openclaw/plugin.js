/**
 * OpenClaw plugin for hookah: runs the project's own format, lint, and test checks on what the
 * agent edits. Install it with `hookah setup openclaw` (or print it with `hookah plugin openclaw`).
 * See docs/setup/assistants/openclaw.md.
 *
 * Start: when a session starts it runs `hookah hook openclaw` with `event: "start"`, which
 * records the problems the project already has (in the background) so later reports only show
 * what the agent introduced.
 *
 * Edit phase: after the file tools `write`, `edit`, and `apply_patch` it runs `hookah hook
 * openclaw` and appends hookah's report to the tool result the model reads next (tool-result middleware).
 *
 * Stop phase: when the agent is about to give its final answer after edits, it runs the checks
 * over the whole session (`before_agent_finalize`). If they fail it hands the model the report
 * once: as steering for the active run when the host accepts it, else queued for the next turn
 * (the host's embedded runner never reruns a turn that edited files), and as a revision request
 * for runtimes that honor one. If the checks still fail after that, it only warns the user.
 *
 * The plugin and the binary talk through one JSON document each way (contract version `v: 1`).
 * Everything fails open: a problem in the plugin or in hookah never breaks a tool call or a turn.
 *
 * Settings (environment): `HOOKAH_BIN` is the binary to run (default `hookah` from PATH).
 */
import { execFile } from "node:child_process"
import { promisify } from "node:util"
import path from "node:path"

const CONTRACT = 1
const EDIT_TIMEOUT_MS = 30_000
const STOP_TIMEOUT_MS = 120_000
const START_TIMEOUT_MS = 10_000
const NEXT_TURN_TTL_MS = 24 * 60 * 60 * 1000
const MAX_SESSIONS = 256
const FILE_TOOLS = new Set(["write", "edit"])

/** Added, updated, and moved-to files of an `apply_patch` text; deletions are skipped. */
function patchedFiles(patch) {
  const files = []
  for (const line of patch.split("\n")) {
    const add = /^\*\*\* (?:Add|Update) File:\s*(.+?)\s*$/.exec(line)
    const move = /^\*\*\* Move to:\s*(.+?)\s*$/.exec(line)
    if (add) files.push(add[1])
    else if (move && files.length > 0) files[files.length - 1] = move[1]
  }
  return [...new Set(files)]
}

const SHELL_TOOLS = new Set(["bash", "terminal", "exec", "shell", "exec_command"])

function shellCommand(tool, args) {
  if (!SHELL_TOOLS.has(tool)) return
  const command = args?.command ?? args?.cmd
  return typeof command === "string" && command.trim() ? command : undefined
}

function patchTargets(patch) {
  return typeof patch === "string" ? patchedFiles(patch) : []
}

/** The files a tool call leaves behind, as the model passed them (possibly relative). */
function editedFiles(tool, params) {
  if (!params || typeof params !== "object") return []
  if (FILE_TOOLS.has(tool)) {
    const file = params.path ?? params.file_path ?? params.filePath
    return typeof file === "string" && file ? [file] : []
  }
  if (tool !== "apply_patch") return []
  return patchTargets(params.input ?? params.patch)
}

const execute = promisify(execFile)

function invoke(cwd, payload, timeout, bin) {
  const body = JSON.stringify({ v: CONTRACT, cwd, ...payload })
  const pending = execute(bin, ["hook", "openclaw"], { cwd, env: process.env, timeout, encoding: "utf8" })
  pending.child.stdin?.on("error", () => undefined)
  pending.child.stdin?.end(body)
  return pending
}

function parseReply(text, warn) {
  let reply
  try {
    reply = JSON.parse(text)
  } catch {
    return warn("unreadable reply; skipping checks")
  }
  if (reply === null) return warn("unreadable reply; skipping checks")
  if (reply.v !== CONTRACT) return warn("unknown reply version; skipping checks")
  if (reply.user_text) warn(reply.user_text)
  return reply
}

function createClient(api) {
  function warn(text) {
    const unavailable = error => console.warn("hookah: logger unavailable", error)
    try {
      const logged = api.logger?.warn?.("hookah: " + text)
      logged?.catch?.(unavailable)
    } catch (error) {
      unavailable(error)
    }
  }

  async function call(cwd, payload, timeout) {
    const bin = process.env.HOOKAH_BIN || "hookah"
    let result
    try {
      result = await invoke(cwd, payload, timeout, bin)
    } catch (e) {
      const message = e?.code === "ENOENT"
        ? `\`${bin}\` not found; install hookah or set HOOKAH_BIN`
        : (e?.message ?? String(e))
      return warn(message + "; skipping checks")
    }
    if (payload.event === "shell" && !result.stdout.trim()) {
      if (result.stderr.trim()) warn(result.stderr.trim())
      return
    }
    return parseReply(result.stdout, warn)
  }

  return { call, warn }
}

const sessionOf = (ctx) => ctx?.sessionKey || ctx?.sessionId
const formatModel = (provider, model) => {
  const id = typeof model === "string" ? model : model?.id
  if (typeof id !== "string" || !id) return undefined
  const prov = typeof provider === "string" ? provider : model?.provider
  if (typeof prov !== "string" || !prov) return id
  const prefix = `${prov}/`
  return id.toLowerCase().startsWith(prefix.toLowerCase()) ? id : `${prefix}${id}`
}

function sessionId(event, ctx) {
  return sessionOf(ctx) || sessionOf(event)
}

function directModel(event, ctx) {
  return formatModel(event?.provider ?? ctx?.provider, event?.model ?? ctx?.model)
}

function createSessions() {
  // The host may load the plugin more than once (one registry per runtime phase), so the
  // state lives on `globalThis`, shared by every copy.
  const state = (globalThis[Symbol.for("hookah.openclaw")] ??= {
    /** Workspace directory by session key, learned from the agent-context hooks. */
    workspaces: new Map(),
    /** Latest model identifier by session key, learned from model hooks. */
    models: new Map(),
    /** Session keys that edited files since their last stop check. */
    dirty: new Set(),
    /** Session keys whose last stop check asked for one more pass (the loop guard). */
    continuing: new Set(),
    lastWorkspace: undefined,
  })
  state.models ??= new Map()
  const { workspaces, models, dirty, continuing } = state

  const dirOf = (ctx) => ctx?.workspaceDir || workspaces.get(sessionOf(ctx)) || state.lastWorkspace || process.cwd()
  const isActive = (session) => dirty.has(session) || continuing.has(session)
  const evictOldest = (map) => {
    while (map.size > MAX_SESSIONS) {
      let victim
      for (const key of map.keys()) {
        if (!isActive(key)) {
          victim = key
          break
        }
      }
      victim ??= map.keys().next().value
      if (victim === undefined) break
      map.delete(victim)
    }
  }
  const rememberModel = (session, name) => {
    if (!name || !session) return
    models.delete(session)
    models.set(session, name)
    evictOldest(models)
  }
  const modelOf = (event, ctx) => {
    const direct = directModel(event, ctx)
    if (direct) return direct
    const session = sessionId(event, ctx)
    if (!session) return undefined
    const cached = models.get(session)
    if (cached !== undefined) {
      models.delete(session)
      models.set(session, cached)
    }
    return cached
  }

  return { state, dirOf, modelOf, rememberModel, evictOldest }
}

function registerSessions(api, sessions, warn) {
  const { state, rememberModel, evictOldest } = sessions
  const { workspaces, models, dirty, continuing } = state
  api.on("before_model_resolve", (event, ctx) => {
    const session = sessionOf(ctx)
    rememberModel(session, directModel(event, ctx))
    if (!ctx?.workspaceDir) return
    state.lastWorkspace = ctx.workspaceDir
    if (session) {
      workspaces.delete(session)
      workspaces.set(session, ctx.workspaceDir)
      evictOldest(workspaces)
    }
  })

  api.on("llm_input", (event, ctx) => {
    rememberModel(sessionId(event, ctx), directModel(event, ctx))
  })

  try {
    api.on("session_end", (event, ctx) => {
      const id = sessionId(event, ctx)
      if (!id) return
      models.delete(id)
      workspaces.delete(id)
      dirty.delete(id)
      continuing.delete(id)
    })
  } catch (error) {
    warn("session_end unavailable: " + error)
  }
}

function toolPayload(event, cwd, command, files) {
  if (!command) return { event: "edit", files: files.map((file) => path.resolve(cwd, file)) }
  const dir = event.args?.workdir
  return { event: "shell", command, cwd: typeof dir === "string" ? path.resolve(cwd, dir) : cwd }
}

async function steer(workflow, guidance, warn) {
  try {
    const steered = await workflow.steerActiveRun?.(guidance)
    if (steered?.steered) return true
  } catch (error) {
    warn("cannot steer the active run: " + error)
  }
  const next = { ...guidance, ttlMs: NEXT_TURN_TTL_MS }
  try {
    const queued = await workflow.enqueueNextTurnInjection?.(next)
    if (queued?.enqueued) warn("checks are failing; the report is queued for the agent's next turn")
  } catch (error) {
    warn("cannot queue the report: " + error)
  }
  return false
}

async function deliver(api, event, ctx, id, text, warn) {
  const sessionKey = event.sessionKey || ctx?.sessionKey
  const guidance = { sessionKey, text, idempotencyKey: `hookah-${event.runId || id}` }
  const workflow = api.session?.workflow
  if (sessionKey && workflow && await steer(workflow, guidance, warn)) return
  return { action: "revise", reason: text }
}

function handlers(api, { state, dirOf, modelOf }, { call, warn }) {
  const { dirty, continuing } = state

  async function start(event, ctx) {
    const id = event.sessionKey || event.sessionId
    if (!id) return
    const model = modelOf(event, ctx || { sessionKey: id })
    await call(
      dirOf({ sessionKey: id }),
      { event: "start", session_id: id, already_continuing: false, model },
      START_TIMEOUT_MS,
    )
  }

  async function edit(event, ctx) {
    const files = editedFiles(event.toolName, event.args)
    const command = shellCommand(event.toolName, event.args)
    if ((!command && !files.length) || event.isError) return
    const cwd = event.cwd || dirOf(ctx)
    const session = sessionOf(ctx)
    const model = modelOf(event, ctx)
    if (!command) dirty.add(session)
    const reply = await call(
      cwd,
      {
        ...toolPayload(event, cwd, command, files),
        session_id: session,
        already_continuing: false,
        model,
      },
      EDIT_TIMEOUT_MS,
    )
    if (!reply?.model_text) return
    const content = Array.isArray(event.result?.content) ? event.result.content : []
    return { result: { ...event.result, content: [...content, { type: "text", text: reply.model_text }] } }
  }

  async function stop(event, ctx) {
    const id = sessionId(event, ctx)
    const injected = continuing.has(id)
    if (!dirty.has(id) && !injected) return
    dirty.delete(id)
    continuing.delete(id)
    const model = modelOf(event, ctx)
    const reply = await call(
      event.cwd || dirOf(ctx),
      { event: "stop", session_id: id, already_continuing: injected, model },
      STOP_TIMEOUT_MS,
    )
    if (reply?.block && reply.model_text) {
      continuing.add(id)
      return deliver(api, event, ctx, id, reply.model_text, warn)
    }
  }

  return { start, edit, stop }
}

export default {
  id: "hookah",
  name: "hookah",
  description: "Runs the project's own checks after file edits and feeds failures back.",
  register(api) {
    const sessions = createSessions()
    const client = createClient(api)
    const { start, edit, stop } = handlers(api, sessions, client)
    const safe = (name, handle) => (event, ctx) =>
      handle(event, ctx).catch((e) => client.warn(name + " failed: " + e))
    registerSessions(api, sessions, client.warn)
    api.on("session_start", safe("session start", start))
    api.registerAgentToolResultMiddleware(safe("edit check", edit), {
      runtimes: ["openclaw"], matcher: ["write", "edit", "apply_patch", ...SHELL_TOOLS],
    })
    api.on("before_agent_finalize", safe("stop check", stop))
  },
}
