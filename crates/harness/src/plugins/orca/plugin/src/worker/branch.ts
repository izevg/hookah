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

function validOverride(value: string): string | null {
  const next = value.trim()
  return next === '' || next.startsWith('-') || /[\x00-\x20\x7f]/.test(next) ? null : next
}

function overrideCandidate(value: string | undefined | null): string | null {
  if (value == null) return null
  const next = validOverride(value)
  if (next === null) throw new Error('Enter a Git base ref without spaces or a leading dash.')
  return next
}

function createOverrideMutations(storage: OrcaWorkerApi['storage'], log: (message: string) => void) {
  let nextSeq = 0
  const latestByWorkspace = new Map<string, number>()
  const latestByKey = new Map<string, number>()
  const writeChain = new Map<string, Promise<void>>()

  function begin(workspaceId: string, baseOverride: string | null | undefined): number | null {
    if (baseOverride === undefined) return null
    if (baseOverride !== null && validOverride(baseOverride) === null) return null
    const seq = ++nextSeq
    latestByWorkspace.set(workspaceId, seq)
    return seq
  }

  function trackKey(key: string, seq: number | null): void {
    if (seq !== null && (latestByKey.get(key) ?? 0) < seq) latestByKey.set(key, seq)
  }

  function isLatestMutation(workspaceId: string, key: string, seq: number): boolean {
    return latestByWorkspace.get(workspaceId) === seq && latestByKey.get(key) === seq
  }

  async function readStored(key: string): Promise<string | null> {
    const stored = await storage.get(key)
    return typeof stored === 'string' ? stored : null
  }

  function commit(workspaceId: string, key: string, seq: number, value: string | null): Promise<string | null> {
    const previous = writeChain.get(key) ?? Promise.resolve()
    const next = previous.then(async () => {
      if (!isLatestMutation(workspaceId, key, seq)) return readStored(key)
      if (value === null) await storage.delete(key)
      else await storage.set(key, value)
      return value
    })
    const tail = next.then(() => undefined, (error: unknown) => {
      log(`Orca branch override write: ${errorMessage(error)}`)
    })
    writeChain.set(key, tail)
    void tail.then(() => {
      if (writeChain.get(key) === tail) writeChain.delete(key)
    })
    return next
  }

  return { begin, trackKey, readStored, commit }
}

export function registerBranchRequests<W extends BranchWorktree>(
  orca: OrcaWorkerApi, exec: Exec, projectWorktree: (id: string, localOnly?: boolean) => Promise<W | undefined>,
  hookahFor: (worktree: W) => Promise<Hookah>
): void {
  const lookup = createBaseLookup(exec, (message) => orca.log(message))
  const mutations = createOverrideMutations(orca.storage, (message) => orca.log(message))

  async function readBranch(
    input: BranchRequest, response: BranchResponse, seq: number | null
  ): Promise<BranchResponse> {
    const w = await projectWorktree(input.workspaceId)
    if (w === undefined) throw new Error(OUTSIDE_PROJECT)
    response.canOpen = canOpen(w)
    const key = await baseStorageKey(w)
    mutations.trackKey(key, seq)
    response.baseOverride = await mutations.readStored(key)
    response.detectedBase = await readBase(w, input.refresh === true, exec, lookup).catch((error: unknown) => {
      orca.log(`Orca branch base: ${errorMessage(error)}`)
      return null
    })
    const candidate = overrideCandidate(input.baseOverride)
    if (input.baseOverride === null && seq !== null) {
      response.baseOverride = await mutations.commit(input.workspaceId, key, seq, null)
    }
    const base = candidate ?? response.baseOverride ?? response.detectedBase
    if (base !== null) response.report = await (await hookahFor(w)).slopBranch(w.path, base, input.includeUncommitted)
    if (candidate !== null && seq !== null) {
      response.baseOverride = await mutations.commit(input.workspaceId, key, seq, candidate)
    }
    return response
  }

  orca.panels.handle('hookah.slop.branch', (input) => {
    const seq = mutations.begin(input.workspaceId, input.baseOverride)
    const response: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: false, report: null, error: null }
    return readBranch(input, response, seq).catch((error: unknown) => ({ ...response, error: errorMessage(error) }))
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
