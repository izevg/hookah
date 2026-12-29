// The plugin's worker. It never edits anything on its own: per-edit feedback comes from the hooks
// of the agent Orca hosts (`hookah setup <agent>`). The worker reads hookah's latest verdict per
// worktree, runs checks on demand, and optionally prepares hooks before local agent launches.
import type { OrcaWorkerApi } from 'orca/worker'
import {
  candidates,
  exec,
  formatStatusReport,
  formatStatusTooltip,
  harnessFor,
  hookahClient,
  label,
  setupScope,
  summarize,
  toolHealth,
  truncateTooltip,
  type Exec,
  type Hookah,
  type Label,
  type WorktreeDiffSummary
} from './hookah'
import type { BranchResponse, PluginSettings, ProjectRow, UnsupportedWorkspace, WorktreeList, WorktreeRow } from './protocol'
import { baseRef, baseStorageKey, createBaseLookup, openLocalFinding } from './branch/worktree'
import {
  listWslWorktrees,
  matchWslWorktree,
  parseWslMapping,
  wslCandidates,
  wslExec,
  type ServerWorktree,
  type WslMapping
} from './wsl/bridge'
import { createHostCache, type HostCache } from './remote/cache'
import {
  environmentSelector, listEnvironmentWorktrees, probeRemoteHookah, resolvePairedEnvironmentFocus, resolveRemoteHost
} from './remote/router'
import { lookupRemoteHost, parseRemoteHostMapping, type RemoteHostMapping } from './remote/ssh'

type Worktree = {
  id: string
  projectId: string | null
  name: string
  branch: string | null
  baseRef: string | null
  path: string
  hostId: string | null
  wslDistro: string | null
  remoteTarget: string | null
  hostKey: string | null
  hostLabel: string | null
  pairedSelector: string | null
}

type FocusResult =
  | { kind: 'none' }
  | { kind: 'local'; focus: Worktree; list: Worktree[] }
  | { kind: 'wsl'; distro: string; focus: Worktree; list: Worktree[] }
  | { kind: 'remote'; target: string; hostKey: string; focus: Worktree; list: Worktree[] }
  | { kind: 'unsupported'; workspace: UnsupportedWorkspace }

/** Tests replace the process runner. */
export const runner: { exec: Exec } = { exec }

const PARALLEL = 4
const TOOLTIP_WORKTREES = 12
const OUTSIDE_PROJECT = 'That worktree is outside the focused project or is no longer available.'
const UNBRIDGED_REASON =
  'This workspace is on a paired or remote Orca Server. On Windows with WSL, set WSL distribution in Settings. Otherwise run `hookah ui` inside the worktree on that server.'
const REMOTE_LABEL: Label = { text: 'hookah: remote', tone: 'neutral', icon: 'info' }
const UNAVAILABLE_LABEL: Label = { text: 'hookah: unavailable', tone: 'warning', icon: 'warning' }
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

function isLocalHost(hostId: string | null | undefined): boolean {
  return hostId === null || hostId === undefined || hostId === 'local'
}

function onlyLocal(list: Worktree[]): Worktree[] {
  return list.filter((w) => isLocalHost(w.hostId))
}

function findById(list: Worktree[], id: string): Worktree | null {
  return list.find((w) => w.id === id)
    ?? list.find((w) => w.projectId !== null && `${w.projectId}::${w.path}` === id)
    ?? null
}

function findByNameOrBranch(list: Worktree[], branch?: string, name?: string): Worktree | null {
  const byBranch = branch ? list.filter((w) => w.branch === branch) : []
  if (byBranch.length === 1) return byBranch[0]
  const byName = name ? list.filter((w) => w.name === name) : []
  return byName.length === 1 ? byName[0] : null
}

function siblingsOf(list: Worktree[], focus: Worktree): Worktree[] {
  if (focus.projectId === null) return [focus]
  return [focus, ...list.filter((w) => w.id !== focus.id && w.projectId === focus.projectId)]
}

function fromServerWorktree(entry: ServerWorktree, hostId: string | null, distro: string): Worktree {
  return {
    ...entry, hostId: hostId ?? `wsl:${distro}`, wslDistro: distro,
    remoteTarget: null, hostKey: null, hostLabel: `WSL: ${distro}`, pairedSelector: null
  }
}

function fromRemoteServerWorktree(
  entry: ServerWorktree,
  hostId: string | null,
  target: string,
  hostKey: string,
  hostLabel: string
): Worktree {
  return {
    ...entry, hostId: hostId ?? hostKey, wslDistro: null,
    remoteTarget: target, hostKey, hostLabel, pairedSelector: null
  }
}

function attachRemote(w: Worktree, target: string, hostKey: string, hostLabel: string, pairedSelector: string | null): Worktree {
  return { ...w, remoteTarget: target, hostKey, hostLabel, pairedSelector }
}

type WorkspaceInfo = {
  workspaceId: string
  name: string
  branch: string | null
  hostId: string | null
}

type WslFocusResult =
  | { kind: 'wsl'; distro: string; focus: Worktree; list: Worktree[] }
  | { kind: 'not_found'; workspace: UnsupportedWorkspace }
  | { kind: 'error'; workspace: UnsupportedWorkspace }

function pickWslDistro(mapping: WslMapping, hostId: string | null): { distro: string; explicit: boolean } | null {
  if (mapping.error !== null || hostId === 'local') return null
  if (hostId !== null && Object.prototype.hasOwnProperty.call(mapping.byHost, hostId)) {
    return { distro: mapping.byHost[hostId], explicit: true }
  }
  if (hostId !== null && hostId.startsWith('ssh:')) return null
  return mapping.defaultDistro !== null ? { distro: mapping.defaultDistro, explicit: false } : null
}

function scanOrder(list: Worktree[], focus: Worktree | null): Worktree[] {
  const sameProject = (w: Worktree) => focus?.projectId != null && focus.projectId === w.projectId
  return [...list].sort((a, b) =>
    Number(b.id === focus?.id) - Number(a.id === focus?.id) || Number(sameProject(b)) - Number(sameProject(a))
  )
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

function unsupportedTooltip(workspace: UnsupportedWorkspace): string {
  if (workspace.reason === UNBRIDGED_REASON) {
    return `${workspace.name}: Set WSL distribution in Settings or run hookah ui on the server.`
  }
  return `${workspace.name}: ${workspace.reason}`
}

function unsupportedCommandMessage(workspace: UnsupportedWorkspace): string {
  return `hookah: ${workspace.name} is on an unbridged paired or remote server. ${workspace.reason}`
}

function emptyList(unsupportedWorkspace: UnsupportedWorkspace | null = null, error: string | null = null): WorktreeList {
  return { worktrees: [], focusedWorkspaceId: null, projectId: null, error, unsupportedWorkspace }
}

async function mapWorktrees<T>(list: Worktree[], read: (worktree: Worktree, index: number) => Promise<T>): Promise<T[]> {
  const result: T[] = new Array(list.length)
  let next = 0
  const worker = async () => {
    for (let i = next++; i < list.length; i = next++) result[i] = await read(list[i], i)
  }
  await Promise.all(Array.from({ length: Math.min(PARALLEL, list.length) }, worker))
  return result
}

function userSetupCommand(harness: string): string {
  return `\`hookah setup ${harness} --scope user\``
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function remoteWorkspaceInfo(
  remote: Worktree | null,
  ctx: { workspaceId: string; branch: string; displayName: string }
): WorkspaceInfo {
  return {
    workspaceId: ctx.workspaceId,
    name: remote?.name ?? (ctx.displayName || ctx.workspaceId),
    branch: remote?.branch ?? (ctx.branch || null),
    hostId: remote?.hostId ?? null
  }
}

function remoteListForRow(
  remoteWorktrees: Worktree[],
  remoteRow: Worktree,
  target: string,
  hostKey: string,
  hostLabel: string,
  pairedSelector: string | null
): FocusResult {
  const sameHost = remoteWorktrees.filter((w) => w.hostId === remoteRow.hostId)
  const list = siblingsOf(sameHost, remoteRow).map((w) => attachRemote(w, target, hostKey, hostLabel, pairedSelector))
  return { kind: 'remote', target, hostKey, focus: list[0], list }
}

function unsupportedFallback(
  info: WorkspaceInfo,
  fallbackWorkspace: UnsupportedWorkspace | null,
  discoveryError: string | null
): FocusResult {
  if (fallbackWorkspace !== null && discoveryError !== null) {
    return {
      kind: 'unsupported',
      workspace: {
        ...info,
        reason: `${fallbackWorkspace.reason} Remote host discovery also failed: ${discoveryError}`
      }
    }
  }
  if (discoveryError !== null) return { kind: 'unsupported', workspace: { ...info, reason: discoveryError } }
  if (fallbackWorkspace !== null) return { kind: 'unsupported', workspace: fallbackWorkspace }
  return { kind: 'unsupported', workspace: { ...info, reason: UNBRIDGED_REASON } }
}

async function resolveRemoteRow(
  remoteWorktrees: Worktree[],
  remoteRow: Worktree,
  info: WorkspaceInfo,
  remoteMapping: RemoteHostMapping,
  cache: HostCache,
  fallbackWorkspace: UnsupportedWorkspace | null
): Promise<FocusResult> {
  const resolved = await resolveRemoteHost(runner.exec, cache, remoteMapping, info.hostId)
  if (resolved.kind === 'ssh' || resolved.kind === 'environment') {
    const selector = resolved.kind === 'environment' ? environmentSelector(resolved.env) : null
    return remoteListForRow(remoteWorktrees, remoteRow, resolved.target, resolved.hostKey, resolved.hostLabel, selector)
  }
  if (resolved.kind === 'disconnected') return { kind: 'unsupported', workspace: { ...info, reason: resolved.reason } }
  return unsupportedFallback(info, fallbackWorkspace, resolved.kind === 'error' ? resolved.reason : null)
}

async function resolvePairedFocus(
  info: WorkspaceInfo,
  remoteMapping: RemoteHostMapping,
  cache: HostCache,
  fallbackWorkspace: UnsupportedWorkspace | null
): Promise<FocusResult> {
  const paired = await resolvePairedEnvironmentFocus(runner.exec, cache, remoteMapping, info.workspaceId, info.hostId)
  if (paired.kind === 'resolved') {
    const { target, hostKey, hostLabel, focus: matchFocus, siblings } = paired.match
    const focus = fromRemoteServerWorktree(matchFocus, info.hostId, target, hostKey, hostLabel)
    const rest = siblings.map((entry) => fromRemoteServerWorktree(entry, info.hostId, target, hostKey, hostLabel))
    return { kind: 'remote', target, hostKey, focus, list: [focus, ...rest] }
  }
  if (paired.kind === 'diagnostic') return { kind: 'unsupported', workspace: { ...info, reason: paired.reason } }
  return unsupportedFallback(info, fallbackWorkspace, paired.kind === 'discovery_error' ? paired.reason : null)
}

async function resolveNonLocalFocus(
  worktrees: Worktree[],
  ctx: { workspaceId: string; branch: string; displayName: string },
  cfg: PluginSettings,
  cache: HostCache
): Promise<FocusResult> {
  const remoteWorktrees = worktrees.filter((w) => !isLocalHost(w.hostId))
  const remoteRow = findById(remoteWorktrees, ctx.workspaceId)
  const info = remoteWorkspaceInfo(remoteRow, ctx)
  const remoteMapping = parseRemoteHostMapping(cfg.remoteHosts)
  const wsl = pickWslDistro(parseWslMapping(cfg.wslDistro), info.hostId)

  let fallbackWorkspace: UnsupportedWorkspace | null = null
  if (wsl !== null) {
    const hasExplicitRemote = remoteRow !== null && info.hostId !== null && lookupRemoteHost(remoteMapping, [info.hostId]) !== null
    if (wsl.explicit || !hasExplicitRemote) {
      const wslResult = await resolveWslFocus(wsl.distro, info)
      if (wslResult.kind === 'wsl') return wslResult
      if (wsl.explicit || wslResult.kind === 'error') return { kind: 'unsupported', workspace: wslResult.workspace }
      fallbackWorkspace = wslResult.workspace
    }
  }
  return remoteRow !== null
    ? resolveRemoteRow(remoteWorktrees, remoteRow, info, remoteMapping, cache, fallbackWorkspace)
    : resolvePairedFocus(info, remoteMapping, cache, fallbackWorkspace)
}

function remoteFailureList(resolved: FocusResult, cache: HostCache): WorktreeList | null {
  if (resolved.kind !== 'remote') return null
  const unreachable = cache.getUnreachable(resolved.hostKey, resolved.target)
  if (unreachable === null) return null
  return emptyList({
    workspaceId: resolved.focus.id, name: resolved.focus.name, branch: resolved.focus.branch,
    hostId: resolved.focus.hostId, reason: unreachable
  })
}

function launchNoticeBody(harness: string, scope: 'project' | 'user', name: string): string {
  return scope === 'user'
    ? `Run ${userSetupCommand(harness)} in a terminal.`
    : `Run "hookah: set up hooks for this worktree" in ${name}, or \`hookah setup ${harness}\` in a terminal.`
}

function processEnv(): Record<string, string | undefined> {
  return (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {}
}

async function resolveWslFocus(distro: string, workspace: WorkspaceInfo): Promise<WslFocusResult> {
  try {
    const entries = await listWslWorktrees(runner.exec, distro)
    const matched = matchWslWorktree(entries, workspace.workspaceId)
    if (matched === null) {
      return {
        kind: 'not_found',
        workspace: {
          ...workspace,
          reason: `Workspace was not found in WSL distribution ${distro}. Check the WSL distribution setting or map this host with hostId=Distro.`
        }
      }
    }
    const focus = fromServerWorktree(matched.focus, workspace.hostId, distro)
    const siblings = matched.siblings.map((entry) => fromServerWorktree(entry, workspace.hostId, distro))
    return { kind: 'wsl', distro, focus, list: [focus, ...siblings] }
  } catch (e) {
    return {
      kind: 'error',
      workspace: { ...workspace, reason: `Could not query WSL distribution ${distro}: ${errorMessage(e)}` }
    }
  }
}

function toDiffSummary(row: WorktreeRow, focus: Worktree | null, w: Worktree): WorktreeDiffSummary {
  const changed = row.slop.changed
  const diff = changed === null || changed.legacy ? changed : {
    legacy: false as const, summary: changed.summary, partial: changed.partial, filesCount: changed.filesCount
  }
  return {
    name: w.name, branch: w.branch, focused: w.id === focus?.id,
    sameProject: focus?.projectId != null && w.projectId === focus.projectId,
    overall: row.overall, problems: row.problems, statusError: row.statusError,
    diff,
    lines: row.projects.flatMap(({ status }) => status?.standing === 'fail' ? status.lines : [])
  }
}

function unsupportedDiffSummary(workspace: UnsupportedWorkspace): WorktreeDiffSummary {
  return {
    name: workspace.name, branch: workspace.branch, focused: true, sameProject: false,
    overall: null, problems: 0, statusError: workspace.reason,
    diff: null, lines: []
  }
}

export default function activate(orca: OrcaWorkerApi): void {
  const hostCache = createHostCache()
  const lookupBase = createBaseLookup((...args) => runner.exec(...args))
  const running = new Set<string>()
  const checkErrors = new Map<string, string>()
  const settingUp = new Map<string, Promise<string>>()
  const told = new Set<string>()
  let statusRefresh = 0
  let settingsWrites = 0
  let previousFocus: string | null | undefined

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

  async function localHookah(): Promise<Hookah> {
    const configured = (await settings()).hookahPath
    for (const bin of candidates(configured, processEnv())) {
      const probe = await runner.exec(bin, ['--version'], { cwd: '.', timeoutMs: 5000 })
      if (probe.code === 0) return hookahClient(runner.exec, bin)
    }
    throw new Error(`cannot run \`${configured}\`: install hookah or set its path in the plugin settings`)
  }

  async function wslHookah(distro: string): Promise<Hookah> {
    const configured = (await settings()).hookahPath
    const bridged = wslExec(runner.exec, distro)
    for (const bin of wslCandidates(configured)) {
      const probe = await bridged(bin, ['--version'], { cwd: '/', timeoutMs: 5000 })
      if (probe.code === 0) return hookahClient(bridged, bin, { verifyRoot: true })
    }
    throw new Error(`cannot run \`hookah\` in WSL distribution ${distro}: install hookah in WSL or check the WSL distribution setting`)
  }

  async function remoteHookah(target: string, hostKey: string): Promise<Hookah> {
    return probeRemoteHookah(runner.exec, hostCache, target, hostKey, (await settings()).hookahPath)
  }

  function hookahFor(w: Worktree): Promise<Hookah> {
    if (w.wslDistro !== null) return wslHookah(w.wslDistro)
    if (w.remoteTarget !== null) return remoteHookah(w.remoteTarget, w.hostKey ?? w.hostId ?? `ssh:${w.remoteTarget}`)
    return localHookah()
  }

  async function listAllWorkspaces() {
    const { workspaces } = await orca.host.call('workspace.list')
    const worktrees: Worktree[] = workspaces
      .filter((w) => w.kind === 'worktree')
      .map((w) => ({
        id: w.id, projectId: w.projectId ?? null, name: w.name, branch: w.branch,
        baseRef: baseRef(w), path: w.path, hostId: w.hostId ?? null, wslDistro: null,
        remoteTarget: null, hostKey: null, hostLabel: null, pairedSelector: null
      }))
    return { workspaces, worktrees }
  }

  async function focused(known?: { workspaces: { id: string; kind: string; hostId: string | null }[]; worktrees: Worktree[] }): Promise<FocusResult> {
    const ctx = await orca.host.call('workspace.readContext')
    if (ctx === null) return { kind: 'none' }
    const { workspaces, worktrees } = known ?? await listAllWorkspaces()
    const local = onlyLocal(worktrees)
    // When Orca provides an ID, never substitute a local worktree with the same branch or name.
    const localMatch = ctx.workspaceId ? findById(local, ctx.workspaceId) : findByNameOrBranch(local, ctx.branch, ctx.displayName)
    if (localMatch !== null) {
      localMatch.baseRef ??= baseRef(ctx)
      return { kind: 'local', focus: localMatch, list: siblingsOf(local, localMatch) }
    }
    if (!ctx.workspaceId) return { kind: 'none' }
    if (workspaces.some((w) => w.id === ctx.workspaceId && w.kind !== 'worktree' && isLocalHost(w.hostId))) {
      return { kind: 'none' }
    }
    const resolved = await resolveNonLocalFocus(worktrees, { ...ctx, workspaceId: ctx.workspaceId }, await settings(), hostCache)
    if (resolved.kind === 'wsl' || resolved.kind === 'remote') resolved.focus.baseRef ??= baseRef(ctx)
    return resolved
  }

  async function projectWorktree(id: string): Promise<Worktree | undefined> {
    const resolved = await focused()
    return resolved.kind === 'local' || resolved.kind === 'wsl' || resolved.kind === 'remote'
      ? resolved.list.find((w) => w.id === id)
      : undefined
  }

  async function branchBase(w: Worktree, refresh: boolean): Promise<string | null> {
    if (w.baseRef !== null) return w.baseRef
    if (w.pairedSelector !== null) {
      const entries = await listEnvironmentWorktrees(runner.exec, w.pairedSelector).catch(() => [])
      const serverId = w.projectId === null ? w.id : `${w.projectId}::${w.path}`
      return (matchWslWorktree(entries, w.id) ?? matchWslWorktree(entries, serverId))?.focus.baseRef ?? null
    }
    return w.wslDistro === null && w.hostKey?.startsWith('env:') !== true ? lookupBase(w, refresh) : null
  }

  function row(w: Worktree, rows: ProjectRow[], statusError: string | null = null): WorktreeRow {
    return {
      workspaceId: w.id, name: w.name, branch: w.branch, path: w.path,
      hostLabel: w.hostLabel ?? (w.wslDistro !== null ? `WSL: ${w.wslDistro}` : null),
      running: running.has(w.id), statusError, checkError: checkErrors.get(w.id) ?? null,
      ...summarize(rows),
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

  async function readDiff(client: Hookah, w: Worktree): Promise<WorktreeRow> {
    const [result, diff] = await Promise.all([readRow(client, w), client.slop(w.path, true)])
    return { ...result, slop: { overall: null, changed: diff } }
  }

  async function inspect(client: Hookah, w: Worktree): Promise<WorktreeRow> {
    const [result, agents, overall] = await Promise.all([
      readDiff(client, w),
      client.detect(w.path).catch((e) => {
        orca.log(`agent hooks: ${errorMessage(e)}`)
        return []
      }),
      client.slop(w.path, false)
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
      slop: { ...result.slop, overall }
    }
  }

  async function scanDiffs(list: Worktree[], focus: Worktree | null, client?: Hookah): Promise<WorktreeDiffSummary[]> {
    if (list.length === 0) return []
    const active = client ?? await hookahFor(list[0])
    return mapWorktrees(list, async (w) => toDiffSummary(await readDiff(active, w), focus, w))
  }

  async function scanHostDiffs(list: Worktree[], focus: Worktree | null): Promise<WorktreeDiffSummary[]> {
    try {
      return await scanDiffs(list, focus)
    } catch (e) {
      const message = errorMessage(e)
      return list.map((w) => toDiffSummary(row(w, [], message), focus, w))
    }
  }

  function changed(workspaceId: string | null, focusChanged = false): void {
    orca.panels.post('hookah.changed', focusChanged ? { workspaceId, focusChanged } : { workspaceId })
    void refreshStatusBar()
  }

  async function refreshStatusBar(): Promise<void> {
    const sequence = ++statusRefresh
    const update = async (display: Label, tooltip: string) => {
      if (sequence !== statusRefresh) return
      await orca.host.call('statusBar.update', { id: 'status', ...display, tooltip: truncateTooltip(tooltip) })
    }
    try {
      const known = await listAllWorkspaces()
      if (sequence !== statusRefresh) return
      const resolved = await focused(known)
      if (sequence !== statusRefresh) return
      if (resolved.kind === 'none') {
        await update(label({ overall: null, problems: 0 }), 'hookah: no worktree focused')
        return
      }
      if (resolved.kind === 'unsupported') {
        await update(REMOTE_LABEL, unsupportedTooltip(resolved.workspace))
        return
      }
      const allTargets = resolved.kind === 'local' ? scanOrder(onlyLocal(known.worktrees), resolved.focus) : resolved.list
      const summaries = await scanDiffs(allTargets.slice(0, TOOLTIP_WORKTREES), resolved.focus)
      const current = summaries[0]
      await update(current.statusError === null ? label(current) : UNAVAILABLE_LABEL,
        formatStatusTooltip(summaries, 256, allTargets.length - summaries.length))
    } catch (e) {
      if (sequence !== statusRefresh) return
      const message = errorMessage(e)
      orca.log(`status bar: ${message}`)
      await update(UNAVAILABLE_LABEL, message).catch(() => undefined)
    }
  }

  function startCheck(w: Worktree): boolean {
    if (running.has(w.id)) return false
    checkErrors.delete(w.id)
    running.add(w.id)
    changed(w.id)
    void (async () => {
      let message: string
      try {
        const client = await hookahFor(w)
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

  async function saveSettings(patch: Partial<PluginSettings>) {
    const invalid = validateSettingsPatch(patch)
    if (invalid !== null) return { settings: await settings(), error: invalid }
    let error: string | null = null
    settingsWrites++
    try {
      if (patch.hookahPath !== undefined) await orca.settings.set('hookahPath', patch.hookahPath.trim() || DEFAULT_SETTINGS.hookahPath)
      if (patch.setup !== undefined) await orca.settings.set('setup', patch.setup)
      if (patch.checkTimeoutSeconds !== undefined) await orca.settings.set('checkTimeoutSeconds', clampTimeout(patch.checkTimeoutSeconds))
      if (patch.wslDistro !== undefined) await orca.settings.set('wslDistro', patch.wslDistro.trim())
      if (patch.remoteHosts !== undefined) await orca.settings.set('remoteHosts', patch.remoteHosts.trim())
    } catch (e) {
      error = errorMessage(e)
    } finally {
      settingsWrites--
      hostCache.clear()
      changed(null)
    }
    return { settings: await settings(), error }
  }

  async function statusCommand(): Promise<string> {
    try {
      const known = await listAllWorkspaces()
      const local = onlyLocal(known.worktrees)
      const resolved = await focused(known)
      if (resolved.kind === 'wsl' || resolved.kind === 'remote') {
        const [remoteRows, localRows] = await Promise.all([
          scanHostDiffs([resolved.focus], resolved.focus),
          local.length > 0 ? scanHostDiffs(local, null) : Promise.resolve([])
        ])
        return formatStatusReport([...remoteRows, ...localRows])
      }
      if (resolved.kind === 'unsupported') {
        if (local.length === 0) return unsupportedCommandMessage(resolved.workspace)
        const localRows = await scanHostDiffs(local, null)
        return formatStatusReport([unsupportedDiffSummary(resolved.workspace), ...localRows])
      }
      if (local.length === 0) return 'hookah: no local worktrees'
      const focus = resolved.kind === 'local' ? resolved.focus : null
      return formatStatusReport(await scanDiffs(scanOrder(local, focus), focus))
    } catch (e) {
      return errorMessage(e)
    }
  }

  async function applyLaunchHook(client: Hookah, w: Worktree, harness: string, mode: 'suggest' | 'auto'): Promise<void> {
    const detection = (await client.detect(w.path)).find((x) => x.harness === harness)
    const scope = detection === undefined ? null : setupScope(detection)
    if (scope === null) return
    const key = `${w.path}|${harness}`
    if (mode === 'auto' && scope === 'project') {
      await client.setup(w.path, harness)
      told.add(key)
      void orca.host.call('notifications.show', {
        title: `hookah: set up for ${harness}`,
        body: `Wrote the ${harness} project config in ${w.name}. Review it before you commit.`
      })
      return
    }
    if (told.has(key)) return
    told.add(key)
    void orca.host.call('notifications.show', {
      title: `hookah is not set up for ${harness}`,
      body: launchNoticeBody(harness, scope, w.name)
    })
  }

  async function prepareLocalAgent(event: { agent: string; workspaceKind: string | null; workspaceId: string | null }): Promise<void> {
    const harness = harnessFor(event.agent)
    if (harness === null || event.workspaceKind !== 'worktree' || event.workspaceId === null) return
    const mode = (await settings()).setup
    if (mode === 'off') return
    const w = findById(onlyLocal((await listAllWorkspaces()).worktrees), event.workspaceId)
    if (w === null) return
    await applyLaunchHook(await localHookah(), w, harness, mode)
  }

  // ---- panel -------------------------------------------------------------------------------

  orca.panels.handle('hookah.list', async (input) => {
    try {
      if (input?.refresh === true) {
        hostCache.clearUnreachable()
        void refreshStatusBar()
      }
      const resolved = await focused()
      if (resolved.kind === 'none') return emptyList()
      if (resolved.kind === 'unsupported') return emptyList(resolved.workspace)
      const scope = { focusedWorkspaceId: resolved.focus.id, projectId: resolved.focus.projectId, unsupportedWorkspace: null }
      let client: Hookah
      try {
        client = await hookahFor(resolved.focus)
      } catch (e) {
        if (resolved.kind === 'remote') {
          return emptyList({
            workspaceId: resolved.focus.id, name: resolved.focus.name, branch: resolved.focus.branch,
            hostId: resolved.focus.hostId, reason: errorMessage(e)
          })
        }
        return { worktrees: resolved.list.map((w) => row(w, [])), ...scope, error: errorMessage(e) }
      }
      const rows = await mapWorktrees(resolved.list, (w, index) => index === 0 ? inspect(client, w) : readDiff(client, w))
      return remoteFailureList(resolved, hostCache) ?? { worktrees: rows, ...scope, error: null }
    } catch (e) {
      return emptyList(null, errorMessage(e))
    }
  })

  orca.panels.handle('hookah.inspect', async ({ workspaceId }) => {
    try {
      const w = await projectWorktree(workspaceId)
      if (w === undefined) return { worktree: null, error: OUTSIDE_PROJECT }
      return { worktree: await inspect(await hookahFor(w), w), error: null }
    } catch (e) {
      return { worktree: null, error: errorMessage(e) }
    }
  })

  orca.panels.handle('hookah.slop.branch', async (input) => {
    const response: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: false, report: null, error: null }
    try {
      const w = await projectWorktree(input.workspaceId)
      if (w === undefined) return { ...response, error: OUTSIDE_PROJECT }
      response.canOpen = isLocalHost(w.hostId) && w.wslDistro === null && w.remoteTarget === null
      const key = await baseStorageKey(w)
      const stored = await orca.storage.get(key)
      response.baseOverride = typeof stored === 'string' ? stored : null
      response.detectedBase = await branchBase(w, input.refresh === true)
      if (input.baseOverride !== undefined) {
        const next = input.baseOverride?.trim() || null
        if (next !== null && (next.startsWith('-') || /[\x00-\x20\x7f]/.test(next))) {
          return { ...response, error: 'Enter a Git base ref without spaces or a leading dash.' }
        }
        if (next === null) await orca.storage.delete(key)
        else await orca.storage.set(key, next)
        response.baseOverride = next
      }
      const base = response.baseOverride ?? response.detectedBase
      if (base !== null) response.report = await (await hookahFor(w)).slopBranch(w.path, base, input.includeUncommitted)
    } catch (e) {
      response.error = errorMessage(e)
    }
    return response
  })

  orca.panels.handle('hookah.openFile', async ({ workspaceId, ...location }) => {
    try {
      const w = await projectWorktree(workspaceId)
      if (w === undefined) return { error: OUTSIDE_PROJECT }
      if (!isLocalHost(w.hostId) || w.wslDistro !== null || w.remoteTarget !== null) {
        return { error: 'Use the displayed file and line in the remote workspace.' }
      }
      await openLocalFinding(runner.exec, w, location)
      return { error: null }
    } catch (e) {
      return { error: errorMessage(e) }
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

  orca.settings.onDidChange?.(() => {
    if (settingsWrites === 0) {
      hostCache.clear()
      changed(null)
    }
  })
  orca.panels.handle('hookah.settings.get', settings)
  orca.panels.handle('hookah.settings.set', saveSettings)

  // ---- palette commands --------------------------------------------------------------------

  orca.commands.register('hookah.status', statusCommand)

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

  // ---- events ------------------------------------------------------------------------------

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
  orca.events.on('workspace.changed', ({ context }) => {
    const focus = context === null ? null : JSON.stringify([context.workspaceId, context.branch, context.displayName])
    if (focus === previousFocus) return
    previousFocus = focus
    changed(null, true)
  })
  orca.events.on('workspace.created', (e) => changed(e.workspaceListId ?? e.workspaceId))
  orca.events.on('workspace.removed', (e) => {
    const id = e.workspaceListId ?? e.workspaceId
    checkErrors.delete(id)
    changed(id)
  })

  // ---- hook: set hookah up before a local agent starts -------------------------------------

  orca.hooks.on('agent.launch.before', async (event) => {
    try {
      await prepareLocalAgent(event)
    } catch (e) {
      orca.log(`agent.launch.before: ${errorMessage(e)}`)
    }
  })

  void refreshStatusBar()
}
