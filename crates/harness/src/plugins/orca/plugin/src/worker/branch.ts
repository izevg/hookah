import type { OrcaWorkerApi } from 'orca/worker'
import type { Exec, Hookah } from '../hookah'
import type { BranchRequest, BranchResponse } from '../protocol'
import { baseStorageKey, createBaseLookup, openLocalFinding, type WorktreeIdentity } from '../branch/worktree'
import { matchWslWorktree } from '../wsl/bridge'
import { listEnvironmentWorktrees } from '../remote/router'

type BranchWorktree = WorktreeIdentity & {
  baseRef: string | null
  wslDistro: string | null
  remoteTarget: string | null
  hostKey: string | null
  pairedSelector: string | null
}

export const OUTSIDE_PROJECT = 'That worktree is outside the focused project or is no longer available.'
export const REMOTE_NAVIGATION = 'Use the displayed file and line in the remote workspace.'

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export function isLocalHost(hostId: string | null | undefined): boolean {
  return hostId === null || hostId === undefined || hostId === 'local'
}

function canOpen(w: BranchWorktree): boolean {
  return isLocalHost(w.hostId) && w.wslDistro === null && w.remoteTarget === null
}

async function readBase(
  w: BranchWorktree, refresh: boolean, exec: Exec, lookup: ReturnType<typeof createBaseLookup>
): Promise<string | null> {
  if (w.baseRef !== null) return w.baseRef
  if (w.pairedSelector !== null) {
    const entries = await listEnvironmentWorktrees(exec, w.pairedSelector)
    const serverId = w.projectId === null ? w.id : `${w.projectId}::${w.path}`
    return (matchWslWorktree(entries, w.id) ?? matchWslWorktree(entries, serverId))?.focus.baseRef ?? null
  }
  return canOpen(w) ? lookup(w, refresh) : null
}

async function updateOverride(storage: OrcaWorkerApi['storage'], key: string, value: string | null): Promise<string | null> {
  const next = value?.trim() || null
  if (next !== null && (next.startsWith('-') || /[\x00-\x20\x7f]/.test(next))) {
    throw new Error('Enter a Git base ref without spaces or a leading dash.')
  }
  if (next === null) await storage.delete(key)
  else await storage.set(key, next)
  return next
}

export function registerBranchRequests<W extends BranchWorktree>(
  orca: OrcaWorkerApi, exec: Exec, projectWorktree: (id: string, localOnly?: boolean) => Promise<W | undefined>,
  hookahFor: (worktree: W) => Promise<Hookah>
): void {
  const lookup = createBaseLookup(exec, (message) => orca.log(message))

  async function readBranch(input: BranchRequest, response: BranchResponse): Promise<BranchResponse> {
    const w = await projectWorktree(input.workspaceId)
    if (w === undefined) throw new Error(OUTSIDE_PROJECT)
    response.canOpen = canOpen(w)
    const key = await baseStorageKey(w)
    const stored = await orca.storage.get(key)
    response.baseOverride = typeof stored === 'string' ? stored : null
    response.detectedBase = await readBase(w, input.refresh === true, exec, lookup).catch((error: unknown) => {
      orca.log(`Orca branch base: ${errorMessage(error)}`)
      return null
    })
    if (input.baseOverride !== undefined) response.baseOverride = await updateOverride(orca.storage, key, input.baseOverride)
    const base = response.baseOverride ?? response.detectedBase
    if (base !== null) response.report = await (await hookahFor(w)).slopBranch(w.path, base, input.includeUncommitted)
    return response
  }

  orca.panels.handle('hookah.slop.branch', (input) => {
    const response: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: false, report: null, error: null }
    return readBranch(input, response).catch((error: unknown) => ({ ...response, error: errorMessage(error) }))
  })

  orca.panels.handle('hookah.openFile', ({ workspaceId, ...location }) => projectWorktree(workspaceId, true).then(async (w) => {
    if (w === undefined) return { error: OUTSIDE_PROJECT }
    if (!canOpen(w)) return { error: REMOTE_NAVIGATION }
    await openLocalFinding(exec, w, location)
    return { error: null }
  }).catch((error: unknown) => ({ error: errorMessage(error) })))
}
