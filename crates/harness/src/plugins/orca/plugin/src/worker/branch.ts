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
    return matchWslWorktree(entries, w.id, w)?.focus.baseRef ?? null
  }
  return w.wslDistro === null ? lookup(w, refresh) : null
}

function overrideCandidate(value: string | undefined | null): string | null {
  if (value == null) return null
  const next = value.trim()
  if (next === '' || next.startsWith('-') || /[\x00-\x20\x7f]/.test(next)) {
    throw new Error('Enter a Git base ref without spaces or a leading dash.')
  }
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
    const candidate = overrideCandidate(input.baseOverride)
    if (input.baseOverride === null) {
      await orca.storage.delete(key)
      response.baseOverride = null
    }
    const base = candidate ?? response.baseOverride ?? response.detectedBase
    if (base !== null) response.report = await (await hookahFor(w)).slopBranch(w.path, base, input.includeUncommitted)
    if (candidate !== null) {
      await orca.storage.set(key, candidate)
      response.baseOverride = candidate
    }
    return response
  }

  orca.panels.handle('hookah.slop.branch', (input) => {
    const response: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: false, report: null, error: null }
    return readBranch(input, response).catch((error: unknown) => ({ ...response, error: errorMessage(error) }))
  })

  async function readRefs(workspaceId: string): Promise<{ refs: string[]; error: string | null }> {
    const worktree = await projectWorktree(workspaceId)
    if (worktree === undefined) throw new Error(OUTSIDE_PROJECT)
    const client = await hookahFor(worktree)
    return { refs: await client.branchRefs(worktree.path), error: null }
  }

  orca.panels.handle('hookah.slop.refs', ({ workspaceId }) =>
    readRefs(workspaceId).catch((error: unknown) => ({ refs: [], error: errorMessage(error) })))

  orca.panels.handle('hookah.openFile', ({ workspaceId, ...location }) => projectWorktree(workspaceId, true).then(async (w) => {
    if (w === undefined) return { error: OUTSIDE_PROJECT }
    if (!canOpen(w)) return { error: REMOTE_NAVIGATION }
    await openLocalFinding(exec, w, location)
    return { error: null }
  }).catch((error: unknown) => ({ error: errorMessage(error) })))
}
