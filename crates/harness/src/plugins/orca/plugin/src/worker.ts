// The plugin's worker. It never edits anything on its own: per-edit feedback comes from the hooks
// of the agent Orca hosts (`hookah setup <agent>`). The worker reads hookah's latest verdict per
// worktree, runs checks on demand, and optionally prepares hooks before local agent launches.
import type { OrcaWorkerApi } from 'orca/worker'
import { harnessFor, setupScope } from './hookah'
import type { PluginSettings } from './protocol'
import { errorMessage, OUTSIDE_PROJECT, registerBranchRequests } from './worker/branch'
import { createFocusTracker, findWorktreeById } from './worker/focus'
import { createLaunchSetup, userSetupCommand } from './worker/launch'
import { createClients } from './worker/workspace/client'
import { createDiscovery, onlyLocal, runner, type Worktree } from './worker/workspace/discovery'
import { registerStatus, unsupportedCommandMessage, type CheckState, type Workspace } from './worker/status'
import { parseWslMapping } from './wsl/bridge'
import { createHostCache, type HostCache } from './remote/cache'
import { parseRemoteHostMapping } from './remote/ssh'

export { runner }

type Settings = () => Promise<PluginSettings>
type Changed = (workspaceId: string | null, focusChanged?: boolean) => void

const DEFAULT_SETTINGS: PluginSettings = {
  hookahPath: 'hookah',
  setup: 'suggest',
  checkTimeoutSeconds: 300,
  wslDistro: '',
  remoteHosts: ''
}

function clampTimeout(seconds: number): number {
  return Math.min(1800, Math.max(10, Math.round(seconds)))
}

function isSetup(value: unknown): value is PluginSettings['setup'] {
  return value === 'suggest' || value === 'auto' || value === 'off'
}

function validateMappingField(
  value: unknown,
  parse: (raw: string) => { error: string | null },
  typeError: string
): string | null {
  if (value === undefined) return null
  if (typeof value !== 'string') return typeError
  return parse(value).error
}

function validateSettingsPatch(patch: Partial<PluginSettings>): string | null {
  if (patch.setup !== undefined && !isSetup(patch.setup)) {
    return 'Choose suggest, auto, or off for hosted agent hooks.'
  }
  if (patch.hookahPath !== undefined && typeof patch.hookahPath !== 'string') {
    return 'Enter a hookah command as text.'
  }
  if (patch.checkTimeoutSeconds !== undefined && !Number.isFinite(patch.checkTimeoutSeconds)) {
    return 'Enter a numeric check timeout.'
  }
  return validateMappingField(patch.wslDistro, parseWslMapping, 'Enter a WSL distribution as text.')
    ?? validateMappingField(patch.remoteHosts, parseRemoteHostMapping, 'Enter remote host mappings as text.')
}

function registerSettings(orca: OrcaWorkerApi, hostCache: HostCache, changed: Changed): Settings {
  let settingsWrites = 0

  async function settings(): Promise<PluginSettings> {
    const all = await orca.settings.get()
    const timeout = all.checkTimeoutSeconds
    return {
      hookahPath: (typeof all.hookahPath === 'string' && all.hookahPath.trim()) || DEFAULT_SETTINGS.hookahPath,
      setup: isSetup(all.setup) ? all.setup : DEFAULT_SETTINGS.setup,
      checkTimeoutSeconds: typeof timeout === 'number' && Number.isFinite(timeout)
        ? clampTimeout(timeout) : DEFAULT_SETTINGS.checkTimeoutSeconds,
      wslDistro: typeof all.wslDistro === 'string' ? all.wslDistro.trim() : DEFAULT_SETTINGS.wslDistro,
      remoteHosts: typeof all.remoteHosts === 'string' ? all.remoteHosts.trim() : DEFAULT_SETTINGS.remoteHosts
    }
  }

  async function writeSettings(patch: Partial<PluginSettings>) {
    if (patch.hookahPath !== undefined) await orca.settings.set('hookahPath', patch.hookahPath.trim() || DEFAULT_SETTINGS.hookahPath)
    if (patch.setup !== undefined) await orca.settings.set('setup', patch.setup)
    if (patch.checkTimeoutSeconds !== undefined) await orca.settings.set('checkTimeoutSeconds', clampTimeout(patch.checkTimeoutSeconds))
    if (patch.wslDistro !== undefined) await orca.settings.set('wslDistro', patch.wslDistro.trim())
    if (patch.remoteHosts !== undefined) await orca.settings.set('remoteHosts', patch.remoteHosts.trim())
  }

  async function saveSettings(patch: Partial<PluginSettings>) {
    const invalid = validateSettingsPatch(patch)
    if (invalid !== null) return { settings: await settings(), error: invalid }
    settingsWrites++
    const error = await writeSettings(patch).then(() => null, errorMessage)
    settingsWrites--
    hostCache.clear()
    changed(null)
    return { settings: await settings(), error }
  }

  orca.settings.onDidChange?.(() => {
    if (settingsWrites === 0) {
      hostCache.clear()
      changed(null)
    }
  })
  orca.panels.handle('hookah.settings.get', settings)
  orca.panels.handle('hookah.settings.set', saveSettings)

  return settings
}

function createChecks(
  orca: OrcaWorkerApi, { hookahFor }: Workspace, settings: Settings, changed: Changed, { running, checkErrors }: CheckState
) {
  async function check(w: Worktree): Promise<string> {
    const client = await hookahFor(w)
    const timeout = (await settings()).checkTimeoutSeconds * 1000
    const result = await client.check(w.path, timeout)
    return result.output.trim() || (result.passed ? 'ok' : 'failed')
  }

  async function run(w: Worktree) {
    const message = await check(w).catch((e) => {
      const reason = errorMessage(e)
      checkErrors.set(w.id, reason)
      return reason
    })
    running.delete(w.id)
    changed(w.id)
    await orca.host.call('notifications.show', { title: `hookah: ${w.name}`, body: message.slice(0, 400) })
  }

  function startCheck(w: Worktree): boolean {
    if (running.has(w.id)) return false
    checkErrors.delete(w.id)
    running.add(w.id)
    changed(w.id)
    void run(w).catch((e) => orca.log(`check: ${errorMessage(e)}`))
    return true
  }

  return startCheck
}

function createSetup({ hookahFor }: Workspace, changed: Changed) {
  const settingUp = new Map<string, Promise<string>>()

  async function installHooks(w: Worktree): Promise<string> {
    const client = await hookahFor(w)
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

  return setupHooks
}

function registerCommands(
  orca: OrcaWorkerApi, workspace: Workspace, settings: Settings, changed: Changed, checks: CheckState
) {
  const { focused, projectWorktree, hookahFor } = workspace
  const setupHooks = createSetup(workspace, changed)
  const startCheck = createChecks(orca, workspace, settings, changed, checks)
  registerBranchRequests(orca, (...args) => runner.exec(...args), projectWorktree, hookahFor)

  orca.panels.handle('hookah.check', async ({ workspaceId }) => {
    const w = await projectWorktree(workspaceId)
    if (w === undefined) return { started: false, error: OUTSIDE_PROJECT }
    return { started: startCheck(w), error: null }
  })

  async function setup(workspaceId: string) {
    const w = await projectWorktree(workspaceId)
    if (w === undefined) return { ok: false, message: OUTSIDE_PROJECT }
    return { ok: true, message: await setupHooks(w) }
  }

  orca.panels.handle('hookah.setup', ({ workspaceId }) =>
    setup(workspaceId).catch((e) => ({ ok: false, message: errorMessage(e) })))

  orca.commands.register('hookah.check', async () => {
    const resolved = await focused()
    if (resolved.kind === 'none') return 'hookah: no worktree is focused'
    if (resolved.kind === 'unsupported') return unsupportedCommandMessage(resolved.workspace)
    return startCheck(resolved.focus)
      ? `hookah: checking ${resolved.focus.name}; a notification shows the result`
      : `hookah: a check is already running in ${resolved.focus.name}`
  })

  orca.commands.register('hookah.setup', async () => {
    const resolved = await focused()
    if (resolved.kind === 'none') return 'hookah: no worktree is focused'
    if (resolved.kind === 'unsupported') return unsupportedCommandMessage(resolved.workspace)
    return setupHooks(resolved.focus)
  })
}

function registerEvents(
  orca: OrcaWorkerApi, { listAllWorkspaces, localHookah }: Workspace, settings: Settings, changed: Changed,
  { checkErrors }: CheckState
) {
  const applyLaunchHook = createLaunchSetup(orca)
  const trackFocus = createFocusTracker(orca, () => changed(null, true))

  async function prepareLocalAgent(event: { agent: string; workspaceKind: string | null; workspaceId: string | null }): Promise<void> {
    const harness = harnessFor(event.agent)
    if (harness === null || event.workspaceKind !== 'worktree' || event.workspaceId === null) return
    const mode = (await settings()).setup
    if (mode === 'off') return
    const w = findWorktreeById(onlyLocal((await listAllWorkspaces()).worktrees), event.workspaceId)
    if (w === null) return
    await applyLaunchHook(await localHookah(), w, harness, mode)
  }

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
  orca.events.on('workspace.changed', ({ context }) => trackFocus(context))
  orca.events.on('workspace.created', (e) => changed(e.workspaceListId ?? e.workspaceId))
  orca.events.on('workspace.removed', (e) => {
    const id = e.workspaceListId ?? e.workspaceId
    checkErrors.delete(id)
    changed(id)
  })

  orca.hooks.on('agent.launch.before', (event) =>
    prepareLocalAgent(event).catch((e) => orca.log(`agent.launch.before: ${errorMessage(e)}`)))
}

export default function activate(orca: OrcaWorkerApi): void {
  const hostCache = createHostCache()
  const checks: CheckState = { running: new Set(), checkErrors: new Map() }
  const settings = registerSettings(orca, hostCache, changed)
  const workspace = { ...createDiscovery(orca, settings, hostCache), ...createClients(settings, hostCache) }
  const { refreshStatusBar, statusCommand } = registerStatus(orca, workspace, hostCache, checks)

  function changed(workspaceId: string | null, focusChanged = false): void {
    orca.panels.post('hookah.changed', focusChanged ? { workspaceId, focusChanged } : { workspaceId })
    void refreshStatusBar()
  }

  orca.commands.register('hookah.status', statusCommand)
  registerCommands(orca, workspace, settings, changed, checks)
  registerEvents(orca, workspace, settings, changed, checks)
  void refreshStatusBar()
}
