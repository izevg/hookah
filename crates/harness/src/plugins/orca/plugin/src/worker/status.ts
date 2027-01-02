import type { OrcaWorkerApi } from 'orca/worker'
import {
  formatStatusReport, formatStatusTooltip, label, setupScope, summarize, toolHealth, truncateTooltip,
  type Hookah, type Label, type WorktreeDiffSummary
} from '../hookah'
import type { ProjectRow, UnsupportedWorkspace, WorktreeList, WorktreeRow } from '../protocol'
import type { HostCache } from '../remote/cache'
import { errorMessage, OUTSIDE_PROJECT } from './branch'
import { onlyLocal, UNBRIDGED_REASON, type Worktree, type FocusResult, type createDiscovery } from './workspace/discovery'
import type { createClients } from './workspace/client'

export type Workspace = ReturnType<typeof createDiscovery> & ReturnType<typeof createClients>
export type CheckState = { running: Set<string>; checkErrors: Map<string, string> }

const PARALLEL = 4
const TOOLTIP_WORKTREES = 12
const REMOTE_LABEL: Label = { text: 'hookah: remote', tone: 'neutral', icon: 'info' }
const UNAVAILABLE_LABEL: Label = { text: 'hookah: unavailable', tone: 'warning', icon: 'warning' }

function scanOrder(list: Worktree[], focus: Worktree | null): Worktree[] {
  const sameProject = (w: Worktree) => focus?.projectId != null && focus.projectId === w.projectId
  return [...list].sort((a, b) =>
    Number(b.id === focus?.id) - Number(a.id === focus?.id) || Number(sameProject(b)) - Number(sameProject(a))
  )
}

function unsupportedTooltip(workspace: UnsupportedWorkspace): string {
  if (workspace.reason === UNBRIDGED_REASON) {
    return `${workspace.name}: Set WSL distribution in Settings or run hookah ui on the server.`
  }
  return `${workspace.name}: ${workspace.reason}`
}

export function unsupportedCommandMessage(workspace: UnsupportedWorkspace): string {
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

function remoteFailureList(resolved: FocusResult, cache: HostCache): WorktreeList | null {
  if (resolved.kind !== 'remote') return null
  const unreachable = cache.getUnreachable(resolved.hostKey, resolved.target)
  if (unreachable === null) return null
  return emptyList({
    workspaceId: resolved.focus.id, name: resolved.focus.name, branch: resolved.focus.branch,
    hostId: resolved.focus.hostId, reason: unreachable
  })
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

function createRows(orca: OrcaWorkerApi, { running, checkErrors }: CheckState) {
  function row(w: Worktree, rows: ProjectRow[], statusError: string | null = null): WorktreeRow {
    return {
      workspaceId: w.id, hostId: w.hostId, name: w.name, branch: w.branch, path: w.path,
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
    } catch (error) {
      return row(w, [], errorMessage(error))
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

  return { row, readDiff, inspect }
}

type Rows = ReturnType<typeof createRows>

function createScanner({ hookahFor }: Workspace, { row, readDiff }: Rows) {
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

  return { scanDiffs, scanHostDiffs }
}

function createStatusBar(orca: OrcaWorkerApi, workspace: Workspace, scan: ReturnType<typeof createScanner>) {
  const { focused, listAllWorkspaces } = workspace
  const { scanDiffs, scanHostDiffs } = scan
  let statusRefresh = 0

  async function refreshStatusBar(): Promise<void> {
    const sequence = ++statusRefresh
    const update = async (display: Label, tooltip: string) => {
      if (sequence !== statusRefresh) return
      await orca.host.call('statusBar.update', { id: 'status', ...display, tooltip: truncateTooltip(tooltip) })
    }
    await refresh(sequence, update).catch(async (e) => {
      if (sequence !== statusRefresh) return
      const message = errorMessage(e)
      orca.log(`status bar: ${message}`)
      await update(UNAVAILABLE_LABEL, message).catch((error) => orca.log(errorMessage(error)))
    })
  }

  async function refresh(sequence: number, update: (display: Label, tooltip: string) => Promise<void>) {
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
  }

  async function statusCommand(): Promise<string> {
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
  }

  return { refreshStatusBar, statusCommand: () => statusCommand().catch(errorMessage) }
}

export function registerStatus(orca: OrcaWorkerApi, workspace: Workspace, hostCache: HostCache, checks: CheckState) {
  const rows = createRows(orca, checks)
  const bar = createStatusBar(orca, workspace, createScanner(workspace, rows))
  const { focused, hookahFor, projectWorktree } = workspace

  async function list(refresh: boolean): Promise<WorktreeList> {
    if (refresh) {
      hostCache.clearUnreachable()
      void bar.refreshStatusBar()
    }
    const resolved = await focused()
    if (resolved.kind === 'none') return emptyList()
    if (resolved.kind === 'unsupported') return emptyList(resolved.workspace)
    const scope = { focusedWorkspaceId: resolved.focus.id, projectId: resolved.focus.projectId, unsupportedWorkspace: null }
    const result = await hookahFor(resolved.focus).then((client) => ({ client }), (e) => ({ error: errorMessage(e) }))
    if ('error' in result) {
      if (resolved.kind === 'remote') {
        const { id, name, branch, hostId } = resolved.focus
        return emptyList({ workspaceId: id, name, branch, hostId, reason: result.error })
      }
      return { worktrees: resolved.list.map((w) => rows.row(w, [])), ...scope, error: result.error }
    }
    const worktrees = await mapWorktrees(resolved.list, (w, index) =>
      index === 0 ? rows.inspect(result.client, w) : rows.readDiff(result.client, w))
    return remoteFailureList(resolved, hostCache) ?? { worktrees, ...scope, error: null }
  }

  async function inspect(workspaceId: string) {
    const w = await projectWorktree(workspaceId)
    if (w === undefined) return { worktree: null, error: OUTSIDE_PROJECT }
    return { worktree: await rows.inspect(await hookahFor(w), w), error: null }
  }

  orca.panels.handle('hookah.list', (input) =>
    list(input?.refresh === true).catch((e) => emptyList(null, errorMessage(e))))
  orca.panels.handle('hookah.inspect', ({ workspaceId }) =>
    inspect(workspaceId).catch((e) => ({ worktree: null, error: errorMessage(e) })))
  return bar
}
