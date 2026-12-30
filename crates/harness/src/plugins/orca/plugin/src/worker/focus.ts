import type { OrcaWorkerApi } from 'orca/worker'
import { errorMessage, isLocalHost, matchesHost } from './branch'

type FocusContext = {
  workspaceId?: string | null
  branch: string | null
  displayName: string
}

type ListedWorkspace = {
  id: string
  kind: string
  projectId?: string | null
  path: string
  name: string
  branch: string | null
  hostId?: string | null
}

export function findWorktreeById<T extends { id: string; projectId?: string | null; path: string }>(
  list: T[],
  id: string
): T | null {
  return list.find((w) => w.id === id)
    ?? list.find((w) => w.projectId != null && `${w.projectId}::${w.path}` === id)
    ?? null
}

export function findWorktreeByNameOrBranch<T extends { name: string; branch: string | null }>(
  list: T[],
  branch?: string | null,
  name?: string
): T | null {
  const byBranch = branch ? list.filter((w) => w.branch === branch) : []
  if (byBranch.length === 1) return byBranch[0]
  const byName = name ? list.filter((w) => w.name === name) : []
  return byName.length === 1 ? byName[0] : null
}

export function remoteHostMismatch(
  remoteRow: { hostId: string | null } | null,
  expectedHostId: string | null | undefined
): boolean {
  if (expectedHostId === undefined) return false
  return remoteRow !== null ? !matchesHost(remoteRow, expectedHostId) : isLocalHost(expectedHostId)
}

function isLocalNonWorktree(
  workspaces: { id: string; kind: string; hostId?: string | null }[],
  workspaceId: string
): boolean {
  return workspaces.some((w) => w.id === workspaceId && w.kind !== 'worktree' && isLocalHost(w.hostId))
}

export type ListedFocusDecision<W> =
  | { kind: 'local'; match: W }
  | { kind: 'none' }
  | { kind: 'remote'; workspaceId: string }

export function decideListedFocus<
  W extends { id: string; projectId: string | null; path: string; name: string; branch: string | null; hostId: string | null }
>(
  workspaces: { id: string; kind: string; hostId: string | null }[],
  worktrees: W[],
  ctx: { workspaceId?: string | null; branch?: string | null; displayName?: string },
  expectedHostId?: string | null
): ListedFocusDecision<W> {
  const local = worktrees.filter((w) => isLocalHost(w.hostId))
  const localMatch = ctx.workspaceId
    ? findWorktreeById(local, ctx.workspaceId)
    : findWorktreeByNameOrBranch(local, ctx.branch, ctx.displayName)
  if (localMatch !== null) return { kind: 'local', match: localMatch }
  if (!ctx.workspaceId || isLocalNonWorktree(workspaces, ctx.workspaceId)) return { kind: 'none' }
  const remoteRow = findWorktreeById(worktrees.filter((w) => !isLocalHost(w.hostId)), ctx.workspaceId)
  return remoteHostMismatch(remoteRow, expectedHostId)
    ? { kind: 'none' }
    : { kind: 'remote', workspaceId: ctx.workspaceId }
}

function matchWorkspace(workspaces: ListedWorkspace[], context: FocusContext): ListedWorkspace | null {
  const worktrees = workspaces.filter((w) => w.kind === 'worktree')
  const local = worktrees.filter((w) => isLocalHost(w.hostId))
  if (context.workspaceId) {
    return findWorktreeById(local, context.workspaceId)
      ?? workspaces.find((w) => w.id === context.workspaceId && w.kind !== 'worktree' && isLocalHost(w.hostId))
      ?? findWorktreeById(worktrees.filter((w) => !isLocalHost(w.hostId)), context.workspaceId)
      ?? workspaces.find((w) => w.id === context.workspaceId)
      ?? null
  }
  return findWorktreeByNameOrBranch(local, context.branch, context.displayName)
}

function focusIdentity(workspaces: ListedWorkspace[], context: FocusContext): unknown[] {
  const hit = matchWorkspace(workspaces, context)
  if (hit === null) {
    return ['unlisted', context.workspaceId ?? null, null, null, context.branch, context.displayName]
  }
  return [hit.hostId ?? 'local', hit.id, hit.projectId ?? null, hit.path, context.branch, context.displayName]
}

export function createFocusTracker(orca: OrcaWorkerApi, onChange: () => void) {
  let previous: string | null | undefined
  let latestSeq = 0

  return async (context: FocusContext | null): Promise<void> => {
    const seq = ++latestSeq
    let next: string | null
    if (context === null) {
      next = null
    } else {
      const tuple = await orca.host.call('workspace.list').then(
        ({ workspaces }) => focusIdentity(workspaces, context),
        (error: unknown) => {
          orca.log(`workspace.changed host lookup: ${errorMessage(error)}`)
          return [`unresolved:${seq}`, context.workspaceId ?? null, context.branch, context.displayName]
        }
      )
      next = JSON.stringify(tuple)
    }
    if (seq !== latestSeq || next === previous) return
    previous = next
    onChange()
  }
}
