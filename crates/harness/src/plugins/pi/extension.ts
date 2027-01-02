/**
 * Pi extension for hookah: runs the project's own format, lint, and test checks on what the
 * agent edits. Install it with `hookah plugin pi > .pi/extensions/hookah.ts` (project) or into
 * `~/.pi/agent/extensions/` (global). See docs/setup/plugins/pi.md.
 *
 * Start: when a session starts (`session_start`) it runs `hookah hook pi` with `event: "start"`,
 * which records the problems the project already has (in the background) so later reports only
 * show what the agent introduced.
 *
 * Edit phase: after a file-writing tool (`write`, `edit`) it runs `hookah hook pi` and appends
 * hookah's report to the tool result the model reads.
 *
 * Stop phase: when the agent finishes a run (`agent_end`) after edits, it runs the checks over
 * the whole session. If they fail it injects the report once as a new message so the agent keeps
 * working. If the checks still fail after that injection, it only warns the user (no loop).
 *
 * The extension and the binary talk through one JSON document each way (contract version
 * `v: 1`). Everything fails open: a problem in the extension or in hookah never breaks a tool
 * call.
 *
 * Settings (environment): `HOOKAH_BIN` is the binary to run (default `hookah` from PATH). It may
 * be a wrapper script, for example one that runs `mise exec -- hookah "$@"`.
 */
import { spawn } from "node:child_process"
import { resolve } from "node:path"
import type { AgentEndEvent, ExtensionAPI, ExtensionContext, ToolResultEvent } from "@mariozechner/pi-coding-agent"

const CONTRACT = 1
const EDIT_TIMEOUT_MS = 30_000
const STOP_TIMEOUT_MS = 120_000
const START_TIMEOUT_MS = 10_000
const IDLE_POLL_MS = 25
const IDLE_WAIT_MS = 10_000

/** hookah's answer: `block` means the model must act on `model_text`; `user_text` is for people. */
type Reply = { v?: number; block?: boolean; model_text?: string; user_text?: string }

/** Built-in tools whose `path` argument names the one file they write. */
const FILE_TOOLS = new Set(["write", "edit"])

const SHELL_TOOLS = new Set(["bash", "terminal", "exec", "shell", "exec_command"])

function shellInvocation(tool: string, input: unknown, cwd: string) {
  if (!SHELL_TOOLS.has(tool) || !input || typeof input !== "object") return
  const args = input as Record<string, unknown>
  const command = args.command ?? args.cmd
  if (typeof command !== "string" || !command.trim()) return
  const workdir = [args.workdir, args.cwd].find(
    (dir): dir is string => typeof dir === "string" && dir.trim().length > 0,
  )
  return { event: "shell", command, cwd: workdir ? resolve(cwd, workdir) : cwd }
}

/** The files a tool call leaves behind, as the model passed them (possibly relative). */
function editedFiles(tool: string, input: unknown): string[] {
  if (!FILE_TOOLS.has(tool) || !input || typeof input !== "object") return []
  const args = input as Record<string, unknown>
  const file = args.path ?? args.file_path
  return typeof file === "string" && file ? [file] : []
}

function hasUI(ctx: ExtensionContext): boolean {
  try {
    return ctx.hasUI
  } catch {
    // Pi may have disposed the context by the time a check finishes.
    return false
  }
}

function warnUser(ctx: ExtensionContext, text: string) {
  try {
    if (hasUI(ctx)) ctx.ui.notify(text, "warning")
    else process.stderr.write(text + "\n")
  } catch {
    // The notification channel closed. Writing to stderr over an active TUI would corrupt it.
    return
  }
}

function modelOf(ctx: ExtensionContext): string | undefined {
  try {
    const m = ctx.model as { provider?: string; id?: string } | undefined
    if (!m?.id) return undefined
    if (!m.provider) return m.id
    const prefix = `${m.provider}/`
    return m.id.toLowerCase().startsWith(prefix.toLowerCase()) ? m.id : `${prefix}${m.id}`
  } catch {
    // A stale model getter is expected during teardown. Checks can run without a model.
    return undefined
  }
}

type Result = { reply?: Reply; warning?: string }

function decode(out: string, warning?: string): Result {
  try {
    const reply = JSON.parse(out) as Reply
    return reply.v === CONTRACT ? { reply, warning } : { warning: "unknown reply version" }
  } catch {
    return { warning: "unreadable reply" }
  }
}

function run(ctx: ExtensionContext, payload: Record<string, unknown>, timeoutMs: number) {
  return new Promise<Result>((finish) => {
    const bin = process.env.HOOKAH_BIN || "hookah"
    const child = spawn(bin, ["hook", "pi"], { cwd: ctx.cwd, timeout: timeoutMs })
    let out = ""
    let err = ""
    child.stdout.on("data", (chunk) => (out += chunk))
    child.stderr.on("data", (chunk) => (err += chunk))
    // The child error carries the diagnostic when a failed spawn also closes stdin.
    child.stdin.on("error", () => undefined)
    child.on("error", (e: NodeJS.ErrnoException) => {
      const warning = e.code === "ENOENT"
        ? `\`${bin}\` not found; install hookah or set HOOKAH_BIN`
        : `cannot run ${bin}: ${e.message}`
      finish({ warning })
    })
    child.on("close", (code, signal) => {
      const warning = err.trim() || undefined
      if (signal) return finish({ warning: bin + " timed out after " + timeoutMs / 1000 + "s" })
      if (code === 0 && payload.event === "shell" && !out.trim()) return finish({ warning })
      if (code !== 0 || !out.trim()) return finish({ warning: warning ?? bin + " exited " + code })
      finish(decode(out, warning))
    })
    child.stdin.end(JSON.stringify({ v: CONTRACT, cwd: ctx.cwd, ...payload }))
  })
}

async function callHookah(ctx: ExtensionContext, payload: Record<string, unknown>, timeout: number) {
  const model = modelOf(ctx)
  const result = await run(ctx, { ...(model ? { model } : {}), ...payload }, timeout)
    .catch((error): Result => ({ warning: "cannot run hookah: " + error }))
  if (result.warning) warnUser(ctx, "hookah: " + result.warning + "; skipping checks")
  if (result.reply?.user_text) warnUser(ctx, result.reply.user_text)
  return result.reply
}

function unfinished(event: AgentEndEvent) {
  const last = [...event.messages].reverse().find((m) => m.role === "assistant") as
    | { stopReason?: string }
    | undefined
  return last?.stopReason === "aborted" || last?.stopReason === "error"
}

/**
 * Starts a new agent run with `text`. `agent_end` fires while the agent still counts as busy,
 * and a message queued then would wait for the user's next prompt, so this waits for idle.
 */
async function inject(pi: ExtensionAPI, ctx: ExtensionContext, text: string) {
  const deadline = Date.now() + IDLE_WAIT_MS
  while (!ctx.isIdle()) {
    if (Date.now() > deadline) throw new Error("agent did not become idle")
    await new Promise((r) => setTimeout(r, IDLE_POLL_MS))
  }
  pi.sendMessage({ customType: "hookah", content: text, display: true }, { triggerTurn: true })
}

export default function (pi: ExtensionAPI) {
  /** True if the agent wrote files since the last stop check. */
  let dirty = false
  /** True if the run that just ended was started by a message this extension injected (the loop guard). */
  let continuing = false
  /** True while a stop check is in flight. */
  let checking = false

  async function start(ctx: ExtensionContext) {
    dirty = false
    continuing = false
    await callHookah(ctx, {
      event: "start", session_id: ctx.sessionManager.getSessionId(), already_continuing: false,
    }, START_TIMEOUT_MS)
  }

  async function toolResult(event: ToolResultEvent, ctx: ExtensionContext) {
    if (event.isError) return
    const files = editedFiles(event.toolName, event.input)
    const shell = shellInvocation(event.toolName, event.input, ctx.cwd)
    if (!shell && files.length === 0) return
    if (!shell) dirty = true
    const reply = await callHookah(
      ctx,
      {
        ...(shell ?? { event: "edit", files }),
        session_id: ctx.sessionManager.getSessionId(),
        already_continuing: false,
      },
      EDIT_TIMEOUT_MS,
    )
    if (!reply) return
    if (reply.model_text) {
      return { content: [...event.content, { type: "text" as const, text: `\n${reply.model_text}` }] }
    }
  }

  async function stop(ctx: ExtensionContext) {
    const injected = continuing
    dirty = false
    continuing = false
    const interactive = hasUI(ctx)
    const reply = await callHookah(ctx, {
      event: "stop", session_id: ctx.sessionManager.getSessionId(), already_continuing: injected,
    }, STOP_TIMEOUT_MS)
    if (!reply?.block || !reply.model_text) return
    // Remember the injection before it starts another run.
    continuing = true
    if (!interactive) warnUser(ctx, reply.model_text)
    void inject(pi, ctx, reply.model_text).catch((error) => {
      continuing = false
      if (interactive) warnUser(ctx, "hookah: cannot continue the agent with the report: " + error)
    })
  }

  pi.on("session_start", async (event, ctx) => {
    if (event.reason === "reload") return
    try {
      await start(ctx)
    } catch (error) {
      warnUser(ctx, "hookah: session start failed: " + error)
    }
  })
  pi.on("tool_result", async (event, ctx) => {
    try {
      return await toolResult(event, ctx)
    } catch (error) {
      warnUser(ctx, "hookah: tool check failed: " + error)
    }
  })
  pi.on("agent_end", async (event, ctx) => {
    if (checking || (!dirty && !continuing) || unfinished(event)) return
    checking = true
    try {
      await stop(ctx)
    } catch (error) {
      warnUser(ctx, "hookah: stop check failed: " + error)
    } finally {
      checking = false
    }
  })
}
