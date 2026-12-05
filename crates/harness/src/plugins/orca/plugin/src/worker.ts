// The plugin's worker. It never edits anything on its own: per-edit feedback comes from the hooks
// of the agent Orca hosts (`hookah setup <agent>`). The worker adds what only Orca can: it reads
// hookah's latest verdict per worktree, runs a check on demand, and (when the user allows it)
// sets hookah up for an agent right before Orca starts it.
import type { OrcaWorkerApi } from 'orca/worker'
import {
  candidates,
  describe,
  exec,
  harnessFor,
  hookahClient,
  label,
  setupScope,
  summarize,
  toolHealth,
  type Exec,
  type Hookah
} from './hookah'
import type { ProjectRow, WorktreeRow } from './protocol'

/** A worktree on this machine, as `workspace.list` reports it. */
type Worktree = { id: string; projectId: string | null; name: string; branch: string | null; path: string }

type Settings = { hookahPath: string; setup: 'suggest' | 'auto' | 'off'; checkTimeoutSeconds: number }

/** Tests replace the process runner. */
export const runner: { exec: Exec } = { exec }

const PARALLEL = 4
const OUTSIDE_PROJECT = 'That worktree is outside the focused project or is no longer available.'

function userSetupCommand(harness: string): string {
  return `\`hookah setup ${harness} --scope user\``
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export default function activate(orca: OrcaWorkerApi): void {
  const running = new Set<string>()
  const checkErrors = new Map<string, string>()
  const settingUp = new Map<string, Promise<string>>()
  const told = new Set<string>()

  async function settings(): Promise<Settings> {
    const all = (await orca.settings.get()) as Record<string, unknown>
    const setup = all.setup === 'auto' || all.setup === 'off' ? all.setup : 'suggest'
    const timeout = typeof all.checkTimeoutSeconds === 'number' ? all.checkTimeoutSeconds : 300
    return {
      hookahPath: typeof all.hookahPath === 'string' && all.hookahPath !== '' ? all.hookahPath : 'hookah',
      setup,
      checkTimeoutSeconds: Math.min(1800, Math.max(10, timeout))
    }
  }

  /** The hookah client for the first candidate program that starts. */
  async function hookah(): Promise<Hookah> {
    const configured = (await settings()).hookahPath
    const env = (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {}
    for (const bin of candidates(configured, env)) {
      const probe = await runner.exec(bin, ['--version'], { cwd: '.', timeoutMs: 5000 })
      if (probe.code === 0) return hookahClient(runner.exec, bin)
    }
    throw new Error(`cannot run \`${configured}\`: install hookah or set its path in the plugin settings`)
  }

  async function worktrees(): Promise<Worktree[]> {
    const { workspaces } = await orca.host.call('workspace.list')
    return workspaces
      .filter((w) => w.kind === 'worktree' && (w.hostId === null || w.hostId === 'local'))
      .map((w) => ({ id: w.id, projectId: w.projectId ?? null, name: w.name, branch: w.branch, path: w.path }))
  }

  /** Launch hooks can identify a worktree by its project ID and path instead of its list ID. */
  function find(list: Worktree[], id: string | null | undefined, branch?: string, name?: string): Worktree | null {
    if (id) {
      const byId = list.find((w) => w.id === id)
        ?? list.find((w) => w.projectId !== null && `${w.projectId}::${w.path}` === id)
      if (byId) return byId
    }
    const byBranch = branch ? list.filter((w) => w.branch === branch) : []
    if (byBranch.length === 1) return byBranch[0]
    const byName = name ? list.filter((w) => w.name === name) : []
    return byName.length === 1 ? byName[0] : null
  }

  async function focused(list?: Worktree[]): Promise<Worktree | null> {
    const ctx = await orca.host.call('workspace.readContext')
    if (ctx === null) return null
    const local = list ?? await worktrees()
    // When Orca provides an ID, never substitute a local worktree with the same branch or name.
    return ctx.workspaceId ? find(local, ctx.workspaceId) : find(local, null, ctx.branch, ctx.displayName)
  }

  async function projectWorktrees() {
    const local = await worktrees()
    const focus = await focused(local)
    if (focus === null) return { focus, list: [] }
    const siblings = focus.projectId === null ? [] : local.filter((w) => w.id !== focus.id && w.projectId === focus.projectId)
    return { focus, list: [focus, ...siblings] }
  }

  async function projectWorktree(id: string): Promise<Worktree | undefined> {
    return (await projectWorktrees()).list.find((w) => w.id === id)
  }

  async function projects(path: string): Promise<ProjectRow[]> {
    return (await hookah()).status(path)
  }

  function row(w: Worktree, rows: ProjectRow[], statusError: string | null = null): WorktreeRow {
    return {
      workspaceId: w.id, name: w.name, branch: w.branch, path: w.path, running: running.has(w.id),
      statusError, checkError: checkErrors.get(w.id) ?? null, ...summarize(rows),
      projects: rows.map((project) => ({ ...project, toolchain: null, health: [] })),
      agentHooks: [], slop: { overall: null, changed: null }
    }
  }

  async function readRow(client: Hookah, w: Worktree): Promise<WorktreeRow> {
    try {
      return row(w, await client.status(w.path))
    } catch (e) {
      return row(w, [], errorMessage(e))
    }
  }

  async function inspect(client: Hookah, w: Worktree): Promise<WorktreeRow> {
    const [result, agents, overall, changedFiles] = await Promise.all([
      readRow(client, w),
      client.detect(w.path).catch((e) => {
        orca.log(`agent hooks: ${errorMessage(e)}`)
        return []
      }),
      client.slop(w.path, false),
      client.slop(w.path, true)
    ])
    const roots = result.projects.length === 0 ? [{ root: w.path, status: null }] : result.projects
    const projects = await Promise.all(roots.map(async ({ root, status }) => {
      const toolchain = await client.toolchain(root).catch((e) => {
        orca.log(`toolchain: ${errorMessage(e)}`)
        return null
      })
      return { root, status, toolchain, health: toolHealth(toolchain, status) }
    }))
    return {
      ...result, projects,
      agentHooks: agents.filter((agent) => agent.installed).map((agent) => ({ harness: agent.harness, scope: setupScope(agent) })),
      slop: { overall, changed: changedFiles }
    }
  }

  function changed(workspaceId: string | null): void {
    orca.panels.post('hookah.changed', { workspaceId })
    void refreshStatusBar()
  }

  async function refreshStatusBar(): Promise<void> {
    try {
      const w = await focused()
      if (w === null) {
        await orca.host.call('statusBar.update', { id: 'status', text: 'hookah', tone: 'neutral', icon: 'info', tooltip: 'hookah: no worktree focused' })
        return
      }
      const rows = await projects(w.path)
      const l = label(summarize(rows))
      await orca.host.call('statusBar.update', { id: 'status', text: l.text, tone: l.tone, icon: l.icon, tooltip: describe(w.name, rows) })
    } catch (e) {
      const message = errorMessage(e)
      orca.log(`status bar: ${message}`)
      await orca.host.call('statusBar.update', { id: 'status', text: 'hookah: unavailable', tone: 'warning', icon: 'warning', tooltip: message }).catch(() => undefined)
    }
  }

  /** Runs `hookah check --changed` in the background; false when one is running already. */
  function startCheck(w: Worktree): boolean {
    if (running.has(w.id)) return false
    checkErrors.delete(w.id)
    running.add(w.id)
    changed(w.id)
    void (async () => {
      let message: string
      try {
        const client = await hookah()
        const timeout = (await settings()).checkTimeoutSeconds * 1000
        const result = await client.check(w.path, timeout)
        message = result.output.trim() || (result.passed ? 'ok' : 'failed')
      } catch (e) {
        message = errorMessage(e)
        checkErrors.set(w.id, message)
      } finally {
        running.delete(w.id)
      }
      changed(w.id)
      await orca.host.call('notifications.show', { title: `hookah: ${w.name}`, body: message.slice(0, 400) }).catch(() => undefined)
    })()
    return true
  }

  async function installHooks(w: Worktree): Promise<string> {
    const client = await hookah()
    const out: string[] = []
    let wrote = false
    try {
      for (const d of await client.detect(w.path)) {
        const scope = setupScope(d)
        if (scope === null) continue
        if (scope === 'user') {
          const reason = d.harness === 'zcode' ? 'the standalone CLI uses user hooks' : 'has no project config'
          out.push(`${d.harness}: ${reason}. Run ${userSetupCommand(d.harness)} in a terminal.`)
          continue
        }
        await client.setup(w.path, d.harness)
        wrote = true
        out.push(`${d.harness}: wrote its project config in ${w.name}`)
      }
      if (out.length === 0) return 'hookah: nothing to set up, every installed agent has hookah hooks already'
      if (wrote) out.push('Restart the agent so it reads the new hooks.')
      return out.join('\n')
    } finally {
      if (wrote) changed(w.id)
    }
  }

  function setupHooks(w: Worktree): Promise<string> {
    const pending = settingUp.get(w.id)
    if (pending !== undefined) return pending
    const setup = installHooks(w).finally(() => settingUp.delete(w.id))
    settingUp.set(w.id, setup)
    return setup
  }

  // ---- panel -------------------------------------------------------------------------------

  orca.panels.handle('hookah.list', async () => {
    try {
      const { focus, list } = await projectWorktrees()
      if (focus === null) return { worktrees: [], focusedWorkspaceId: null, projectId: null, error: null }
      const scope = { focusedWorkspaceId: focus.id, projectId: focus.projectId }
      let client: Hookah
      try {
        client = await hookah()
      } catch (e) {
        return { worktrees: list.map((w) => row(w, [])), ...scope, error: errorMessage(e) }
      }
      const rows: WorktreeRow[] = new Array(list.length)
      let next = 0
      const worker = async (): Promise<void> => {
        for (let i = next++; i < list.length; i = next++) {
          rows[i] = i === 0 ? await inspect(client, list[i]) : await readRow(client, list[i])
        }
      }
      await Promise.all(Array.from({ length: Math.min(PARALLEL, list.length) }, worker))
      return { worktrees: rows, ...scope, error: null }
    } catch (e) {
      return { worktrees: [], focusedWorkspaceId: null, projectId: null, error: errorMessage(e) }
    }
  })

  orca.panels.handle('hookah.inspect', async ({ workspaceId }) => {
    try {
      const w = await projectWorktree(workspaceId)
      if (w === undefined) return { worktree: null, error: OUTSIDE_PROJECT }
      return { worktree: await inspect(await hookah(), w), error: null }
    } catch (e) {
      return { worktree: null, error: errorMessage(e) }
    }
  })

  orca.panels.handle('hookah.check', async ({ workspaceId }) => {
    const w = await projectWorktree(workspaceId)
    if (w === undefined) return { started: false, error: OUTSIDE_PROJECT }
    return { started: startCheck(w), error: null }
  })

  orca.panels.handle('hookah.setup', async ({ workspaceId }) => {
    try {
      const w = await projectWorktree(workspaceId)
      if (w === undefined) return { ok: false, message: OUTSIDE_PROJECT }
      return { ok: true, message: await setupHooks(w) }
    } catch (e) {
      return { ok: false, message: errorMessage(e) }
    }
  })

  // ---- palette commands --------------------------------------------------------------------

  orca.commands.register('hookah.status', async () => {
    const w = await focused()
    if (w === null) return 'hookah: no worktree is focused'
    return describe(w.name, await projects(w.path))
  })

  orca.commands.register('hookah.check', async () => {
    const w = await focused()
    if (w === null) return 'hookah: no worktree is focused'
    return startCheck(w)
      ? `hookah: checking ${w.name}; a notification shows the result`
      : `hookah: a check is already running in ${w.name}`
  })

  orca.commands.register('hookah.setup', async () => {
    const w = await focused()
    if (w === null) return 'hookah: no worktree is focused'
    return setupHooks(w)
  })

  // ---- events ------------------------------------------------------------------------------

  /** The stop hook may still be writing its verdict when the agent reports done: look again. */
  function settle(workspaceId: string | null): void {
    for (const ms of [1500, 8000]) {
      const timer = setTimeout(() => changed(workspaceId), ms) as { unref?: () => void } & ReturnType<typeof setTimeout>
      timer.unref?.()
    }
  }

  orca.events.on('agent.status.changed', (e) => {
    if (e.state === 'done' || e.state === 'waiting') {
      changed(e.workspaceListId ?? e.workspaceId)
      settle(e.workspaceListId ?? e.workspaceId)
    }
  })
  let previousFocus: string | null | undefined
  orca.events.on('workspace.changed', ({ context }) => {
    const focus = context === null ? null : JSON.stringify([context.workspaceId, context.branch, context.displayName])
    if (focus === previousFocus) return
    previousFocus = focus
    changed(null)
  })
  orca.events.on('workspace.created', (e) => changed(e.workspaceListId ?? e.workspaceId))
  orca.events.on('workspace.removed', (e) => {
    const id = e.workspaceListId ?? e.workspaceId
    checkErrors.delete(id)
    changed(id)
  })

  // ---- hook: set hookah up before an agent starts ------------------------------------------

  /** Never denies and never changes the launch, and never throws: the hook only prepares. */
  orca.hooks.on('agent.launch.before', async (event) => {
    try {
      const harness = harnessFor(event.agent)
      if (harness === null || event.workspaceKind !== 'worktree' || event.workspaceId === null) return
      const mode = (await settings()).setup
      if (mode === 'off') return
      const w = find(await worktrees(), event.workspaceId)
      if (w === null) return
      const client = await hookah()
      const d = (await client.detect(w.path)).find((x) => x.harness === harness)
      const scope = d === undefined ? null : setupScope(d)
      if (scope === null) return
      const key = `${w.path}|${harness}`
      if (mode === 'auto' && scope === 'project') {
        await client.setup(w.path, harness)
        told.add(key)
        void orca.host.call('notifications.show', {
          title: `hookah: set up for ${harness}`,
          body: `Wrote the ${harness} project config in ${w.name}. Review it before you commit.`
        })
      } else if (!told.has(key)) {
        told.add(key)
        void orca.host.call('notifications.show', {
          title: `hookah is not set up for ${harness}`,
          body: scope === 'user'
            ? `Run ${userSetupCommand(harness)} in a terminal.`
            : `Run "hookah: set up hooks for this worktree" in ${w.name}, or \`hookah setup ${harness}\` in a terminal.`
        })
      }
    } catch (e) {
      orca.log(`agent.launch.before: ${errorMessage(e)}`)
    }
  })

  void refreshStatusBar()
}
