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
  log: (level: "info" | "warn", message: string) => Promise<void>
  warnUser: (text: string) => Promise<void>
  promptSession: (sessionID: string, text: string) => Promise<void>
}

/** Tools whose `filePath` or `path` argument names the one file they write. */
const FILE_TOOLS = new Set(["write", "edit", "multiedit"])

const SHELL_TOOLS = new Set(["bash", "terminal", "exec", "shell", "exec_command"])

function shellCommand(tool: string, args: any): string | undefined {
  if (!SHELL_TOOLS.has(tool)) return
  const command = args?.command ?? args?.cmd
  return typeof command === "string" && command.trim() ? command : undefined
}

/** The files a tool call leaves behind, as the model passed them (possibly relative). */
function editedFiles(tool: string, args: any): string[] {
  if (tool === "apply_patch" || tool === "patch") {
    const text = typeof args === "string" ? args : args?.patchText
    return typeof text === "string" ? patchedFiles(text) : []
  }
  if (!args || typeof args !== "object") return []
  if (FILE_TOOLS.has(tool)) {
    const file = args.filePath ?? args.path
    return typeof file === "string" && file ? [file] : []
  }
  return []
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
function appendV2ToolResult(result: any, modelText: string): any {
  if (!result || typeof result !== "object") return result
  if (typeof result.content === "string") {
    return { ...result, content: `${result.content}\n\n${modelText}` }
  }
  if (Array.isArray(result.content) && result.content.length > 0) {
    return {
      ...result,
      content: [...result.content, { type: "text", text: `\n\n${modelText}` }],
    }
  }
  if (typeof result.output === "string") {
    return { ...result, output: `${result.output}\n\n${modelText}` }
  }
  return { ...result, content: modelText }
}

function createHookahCore(host: Host) {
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

  const isActive = (sessionID: string) =>
    dirty.has(sessionID) ||
    continuing.has(sessionID) ||
    checking.has(sessionID) ||
    needsModelStart.has(sessionID)

  const evictOldestModel = () => {
    while (models.size > MAX_SESSIONS) {
      let victim: string | undefined
      for (const key of models.keys()) {
        if (!isActive(key)) {
          victim = key
          break
        }
      }
      victim ??= models.keys().next().value
      if (victim === undefined) break
      models.delete(victim)
    }
  }

  const getModel = (sessionID: string): string | undefined => {
    const model = models.get(sessionID)
    if (model !== undefined) {
      models.delete(sessionID)
      models.set(sessionID, model)
    }
    return model
  }

  /** Runs `hookah hook opencode`. Never throws; a failure becomes a user-facing warning. */
  const callHookah = (
    payload: Record<string, unknown>,
    timeoutMs: number,
  ): Promise<Reply | undefined> =>
    new Promise((finish) => {
      let settled = false
      const done = (reply?: Reply, warning?: string) => {
        if (settled) return
        settled = true
        if (warning) void host.warnUser(`hookah: ${warning}; skipping checks`)
        finish(reply)
      }
      try {
        const bin = process.env.HOOKAH_BIN || "hookah"
        const child = spawn(bin, ["hook", "opencode"], {
          cwd: host.directory,
          env: process.env,
          stdio: ["pipe", "pipe", "pipe"],
          timeout: timeoutMs,
        })
        let out = ""
        let err = ""
        child.stdout.on("data", (d) => (out += d))
        child.stderr.on("data", (d) => (err += d))
        child.stdin.on("error", () => undefined)
        child.on("error", (e: NodeJS.ErrnoException) =>
          done(
            undefined,
            e.code === "ENOENT"
              ? `\`${bin}\` not found; install hookah or set HOOKAH_BIN`
              : `cannot run ${bin}: ${e.message}`,
          ),
        )
        child.on("close", (code, signal) => {
          if (signal) return done(undefined, `${bin} timed out after ${timeoutMs / 1000}s`)
          // hookah's own warnings (malformed payload, internal error) arrive on stderr.
          const warning = err.trim() || undefined
          if (code === 0 && payload.event === "shell" && !out.trim()) return done(undefined, warning)
          if (code !== 0 || !out.trim()) return done(undefined, warning ?? `${bin} exited ${code}`)
          try {
            const reply = JSON.parse(out) as Reply
            done(
              reply.v === CONTRACT ? reply : undefined,
              reply.v === CONTRACT ? warning : "unknown reply version",
            )
          } catch {
            done(undefined, "unreadable reply")
          }
        })
        child.stdin.end(JSON.stringify({ v: CONTRACT, cwd: host.directory, ...payload }))
      } catch (e) {
        done(undefined, `cannot run hookah: ${e}`)
      }
    })

  const startBaseline = async (sessionID: string, model?: string) => {
    try {
      const reply = await callHookah(
        {
          event: "start",
          session_id: sessionID,
          already_continuing: false,
          ...(model ? { model } : {}),
        },
        START_TIMEOUT_MS,
      )
      if (reply?.user_text) await host.warnUser(reply.user_text)
    } catch (e) {
      await host.log("warn", `hookah session start failed: ${e}`)
    }
  }

  const rememberModel = (sessionID: unknown, provider: unknown, model: unknown) => {
    const name = formatModel(provider, model)
    if (typeof sessionID === "string" && sessionID && name) {
      models.delete(sessionID)
      models.set(sessionID, name)
      evictOldestModel()
      if (needsModelStart.delete(sessionID)) {
        // Non-blocking: StartSession is idempotent when unfiltered, and starts the baseline when
        // a model filter skipped the model-less session.created call.
        void startBaseline(sessionID, name)
      }
    }
  }

  const forgetSession = (sessionID: unknown) => {
    if (typeof sessionID !== "string" || !sessionID) return
    models.delete(sessionID)
    needsModelStart.delete(sessionID)
    dirty.delete(sessionID)
    continuing.delete(sessionID)
    checking.delete(sessionID)
  }

  const onToolAfter = async (
    tool: string,
    args: any,
    sessionID: unknown,
  ): Promise<Reply | undefined> => {
    if (typeof sessionID !== "string" || !sessionID) return
    const files = editedFiles(tool, args)
    const command = shellCommand(tool, args)
    if (!command && files.length === 0) return
    if (!command) dirty.add(sessionID)
    const workdir =
      typeof args?.workdir === "string" ? resolve(host.directory, args.workdir) : host.directory
    const model = getModel(sessionID)
    return callHookah(
      {
        ...(command ? { event: "shell", command, cwd: workdir } : { event: "edit", files }),
        session_id: sessionID,
        already_continuing: false,
        ...(model ? { model } : {}),
      },
      EDIT_TIMEOUT_MS,
    )
  }

  const onSessionCreated = async (sessionID: unknown, parentID: unknown) => {
    try {
      // Subagent sessions work on the parent's project: they get a baseline lazily if needed.
      if (typeof sessionID !== "string" || !sessionID || parentID) return
      const model = getModel(sessionID)
      if (!model) {
        if (needsModelStart.size >= MAX_SESSIONS) {
          const oldest = needsModelStart.values().next().value
          if (oldest !== undefined) needsModelStart.delete(oldest)
        }
        needsModelStart.add(sessionID)
      }
      await startBaseline(sessionID, model)
    } catch (e) {
      await host.log("warn", `hookah session start failed: ${e}`)
    }
  }

  const onSessionIdle = async (sessionID: unknown) => {
    if (typeof sessionID !== "string" || !sessionID) return
    const injected = continuing.has(sessionID)
    if (checking.has(sessionID) || (!dirty.has(sessionID) && !injected)) return
    checking.add(sessionID)
    try {
      dirty.delete(sessionID)
      continuing.delete(sessionID)
      const model = getModel(sessionID)
      const reply = await callHookah(
        {
          event: "stop",
          session_id: sessionID,
          already_continuing: injected,
          ...(model ? { model } : {}),
        },
        STOP_TIMEOUT_MS,
      )
      if (!reply) return
      if (reply.user_text) await host.warnUser(reply.user_text)
      if (reply.block && reply.model_text) {
        // Remember the injection first: the turn it starts ends in another idle event.
        continuing.add(sessionID)
        try {
          await host.promptSession(sessionID, reply.model_text)
        } catch (e) {
          continuing.delete(sessionID)
          throw e
        }
      }
    } catch (e) {
      await host.log("warn", `hookah stop check failed: ${e}`)
    } finally {
      checking.delete(sessionID)
    }
  }

  return {
    log: host.log,
    warnUser: host.warnUser,
    rememberModel,
    forgetSession,
    onToolAfter,
    onSessionCreated,
    onSessionIdle,
  }
}

/** OpenCode v1 plugin entrypoint. */
export const HookahPlugin = async ({ client, directory }: any) => {
  /** Arguments seen in `tool.execute.before`, used when `after` does not carry them. */
  const pendingArgs = new Map<string, unknown>()

  const log = (level: "info" | "warn", message: string) =>
    client.app
      .log({ body: { service: "hookah", level, message } })
      .catch(() => undefined)

  /** Tells the user only (never the model): a toast, plus a log line for the record. */
  const warnUser = async (text: string) => {
    const message = text.length > MAX_TOAST ? `${text.slice(0, MAX_TOAST)}...` : text
    await client.tui
      .showToast({ body: { title: "hookah", message, variant: "warning", duration: 8000 } })
      .catch(() => undefined)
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

  return {
    "chat.params": async (input: any) => {
      try {
        const modelId = typeof input?.model === "string" ? input.model : input?.model?.id
        const providerId =
          (typeof input?.model === "object" ? input?.model?.providerID : undefined) ??
          input?.provider?.id
        core.rememberModel(input?.sessionID, providerId, modelId)
      } catch {}
    },

    "tool.execute.before": async (input: any, output: any) => {
      try {
        if (!shellCommand(input.tool, output.args) && !editedFiles(input.tool, output.args).length) {
          return
        }
        if (pendingArgs.size > 64) pendingArgs.clear()
        pendingArgs.set(input.callID, output.args)
      } catch {}
    },

    "tool.execute.after": async (input: any, output: any) => {
      try {
        const args = input.args ?? pendingArgs.get(input.callID)
        pendingArgs.delete(input.callID)
        const reply = await core.onToolAfter(input.tool, args, input.sessionID)
        if (!reply) return
        if (reply.model_text && typeof output.output === "string") {
          output.output = `${output.output}\n\n${reply.model_text}`
        }
        if (reply.user_text) await warnUser(reply.user_text)
      } catch (e) {
        await log("warn", `hookah edit check failed: ${e}`)
      }
    },

    event: async ({ event }: any) => {
      if (event.type === "message.updated") {
        try {
          const info = event.properties?.info
          core.rememberModel(
            info?.sessionID,
            info?.providerID ?? info?.model?.providerID,
            info?.modelID ?? info?.model?.modelID,
          )
        } catch {}
        return
      }
      if (event.type === "session.deleted") {
        const props = event.properties
        core.forgetSession(props?.info?.id ?? props?.sessionID)
        return
      }
      if (event.type === "session.created") {
        const info = event.properties?.info
        await core.onSessionCreated(info?.id, info?.parentID)
        return
      }
      if (event.type === "session.idle") {
        await core.onSessionIdle(event.properties?.sessionID)
      }
    },
  }
}

/** OpenCode v2 plugin definition (`{ id, setup }`). */
export default {
  id: "hookah",
  async setup(ctx: any) {
    const noop = async () => {}
    if (!ctx || typeof ctx.tool?.hook !== "function" || typeof ctx.event?.subscribe !== "function") {
      return noop
    }
    const directory =
      typeof ctx.location?.directory === "string" && ctx.location.directory
        ? ctx.location.directory
        : process.cwd()

    const core = createHookahCore({
      directory,
      log: async (level, message) => {
        if (level === "warn") console.warn(`[hookah] ${message}`)
      },
      warnUser: async (text) => {
        console.warn(`[hookah] ${text}`)
      },
      promptSession: async (sessionID, text) => {
        await ctx.session.prompt({ sessionID, text })
      },
    })

    const toolAfter = await ctx.tool.hook("execute.after", async (event: any) => {
      if (event?.status !== "completed") return
      try {
        const reply = await core.onToolAfter(event.tool, event.input, event.sessionID)
        if (!reply) return
        if (reply.model_text && event.result) {
          event.result = appendV2ToolResult(event.result, reply.model_text)
        }
        if (reply.user_text) await core.warnUser(reply.user_text)
      } catch (e) {
        await core.log("warn", `hookah edit check failed: ${e}`)
      }
    })

    const controller = new AbortController()
    const consume = async () => {
      for await (const item of ctx.event.subscribe({
        signal: controller.signal,
        types: [
          "session.created",
          "session.deleted",
          "session.model.selected",
          "session.execution.succeeded",
        ],
      })) {
        if (controller.signal.aborted) break
        const data = item?.data ?? {}
        if (item?.type === "session.model.selected") {
          const m = data.model
          core.rememberModel(data.sessionID, m?.providerID, m?.id ?? m?.modelID)
        } else if (item?.type === "session.deleted") {
          core.forgetSession(data.sessionID)
        } else if (item?.type === "session.created") {
          const m = data.model
          if (m) core.rememberModel(data.sessionID, m.providerID, m.id ?? m.modelID)
          await core.onSessionCreated(data.sessionID, data.parentID)
        } else if (item?.type === "session.execution.succeeded") {
          await core.onSessionIdle(data.sessionID)
        }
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
        await consuming.catch(() => undefined)
      }
    }
  },
}
