import type { OrcaWorkerApi } from 'orca/worker'
import type { Exec, Hookah } from '../hookah'
import type { BranchRequest, BranchResponse, RefsRequest } from '../protocol'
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

export type ProjectWorktreeOptions = {
  localOnly?: boolean
  expectedHostId?: string | null
}

export function matchesHost(w: { hostId: string | null }, expected: string | null | undefined): boolean {
  return expected === undefined || (w.hostId ?? null) === expected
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

type PendingResolution = {
  seq: number
  settled: Promise<void>
  finish: () => void
}

function createPending(seq: number): PendingResolution {
  let finish!: () => void
  const settled = new Promise<void>((resolve) => { finish = resolve })
  return { seq, settled, finish }
}

function newerPending(
  pending: Map<string, Set<PendingResolution>>, workspaceId: string, seq: number
): Promise<void>[] {
  return [...(pending.get(workspaceId) ?? [])].filter((entry) => entry.seq > seq).map((entry) => entry.settled)
}

function createOverrideMutations(storage: OrcaWorkerApi['storage'], log: (message: string) => void) {
  let nextSeq = 0
  const pendingByWorkspace = new Map<string, Set<PendingResolution>>()
  const latestByKey = new Map<string, number>()
  const writeChain = new Map<string, Promise<void>>()

  function begin(workspaceId: string, baseOverride: string | null | undefined): PendingResolution | null {
    if (baseOverride === undefined) return null
    if (baseOverride !== null && validOverride(baseOverride) === null) return null
    const entry = createPending(++nextSeq)
    const set = pendingByWorkspace.get(workspaceId) ?? new Set<PendingResolution>()
    set.add(entry)
    pendingByWorkspace.set(workspaceId, set)
    return entry
  }

  function resolveKey(workspaceId: string, entry: PendingResolution | null, key: string | null): void {
    if (entry === null) return
    if (key !== null && (latestByKey.get(key) ?? 0) < entry.seq) latestByKey.set(key, entry.seq)
    const set = pendingByWorkspace.get(workspaceId)
    set?.delete(entry)
    if (set?.size === 0) pendingByWorkspace.delete(workspaceId)
    entry.finish()
  }

  async function readStored(key: string): Promise<string | null> {
    const stored = await storage.get(key)
    return typeof stored === 'string' ? stored : null
  }

  function commit(workspaceId: string, key: string, seq: number, value: string | null): Promise<string | null> {
    const previous = writeChain.get(key) ?? Promise.resolve()
    const next = previous.then(async () => {
      for (;;) {
        const newer = newerPending(pendingByWorkspace, workspaceId, seq)
        if (newer.length === 0) break
        await Promise.all(newer)
      }
      if (latestByKey.get(key) !== seq) return readStored(key)
      const write = value === null ? storage.delete(key) : storage.set(key, value)
      await write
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

  return { begin, resolveKey, readStored, commit }
}

export function registerBranchRequests<W extends BranchWorktree>(
  orca: OrcaWorkerApi, exec: Exec, projectWorktree: (id: string, options?: ProjectWorktreeOptions) => Promise<W | undefined>,
  hookahFor: (worktree: W) => Promise<Hookah>
): void {
  const lookup = createBaseLookup(exec, (message) => orca.log(message))
  const mutations = createOverrideMutations(orca.storage, (message) => orca.log(message))

  async function readBranch(
    input: BranchRequest, response: BranchResponse, ticket: PendingResolution | null
  ): Promise<BranchResponse> {
    try {
      const w = await projectWorktree(input.workspaceId, { expectedHostId: input.hostId })
      if (w === undefined || !matchesHost(w, input.hostId)) throw new Error(OUTSIDE_PROJECT)
      response.canOpen = canOpen(w)
      const key = await baseStorageKey(w)
      mutations.resolveKey(input.workspaceId, ticket, key)
      response.baseOverride = await mutations.readStored(key)
      response.detectedBase = await readBase(w, input.refresh === true, exec, lookup).catch((error: unknown) => {
        orca.log(`Orca branch base: ${errorMessage(error)}`)
        return null
      })
      const candidate = overrideCandidate(input.baseOverride)
      if (input.baseOverride === null && ticket !== null) {
        response.baseOverride = await mutations.commit(input.workspaceId, key, ticket.seq, null)
      }
      const base = candidate ?? response.baseOverride ?? response.detectedBase
      if (base !== null) response.report = await (await hookahFor(w)).slopBranch(w.path, base, input.includeUncommitted)
      if (candidate !== null && ticket !== null) {
        response.baseOverride = await mutations.commit(input.workspaceId, key, ticket.seq, candidate)
      }
      return response
    } finally {
      mutations.resolveKey(input.workspaceId, ticket, null)
    }
  }

  orca.panels.handle('hookah.slop.branch', (input) => {
    const ticket = mutations.begin(input.workspaceId, input.baseOverride)
    const response: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: false, report: null, error: null }
    return readBranch(input, response, ticket).catch((error: unknown) => ({ ...response, error: errorMessage(error) }))
  })

  async function readRefs(input: RefsRequest): Promise<{ refs: string[]; error: string | null }> {
    const worktree = await projectWorktree(input.workspaceId, { expectedHostId: input.hostId })
    if (worktree === undefined || !matchesHost(worktree, input.hostId)) throw new Error(OUTSIDE_PROJECT)
    const client = await hookahFor(worktree)
    return { refs: await client.branchRefs(worktree.path), error: null }
  }

  orca.panels.handle('hookah.slop.refs', (input) =>
    readRefs(input).catch((error: unknown) => ({ refs: [], error: errorMessage(error) })))

  orca.panels.handle('hookah.openFile', ({ workspaceId, hostId, ...location }) =>
    projectWorktree(workspaceId, { localOnly: true, expectedHostId: hostId }).then(async (w) => {
      if (w === undefined || !matchesHost(w, hostId)) return { error: OUTSIDE_PROJECT }
      if (!canOpen(w)) return { error: REMOTE_NAVIGATION }
      await openLocalFinding(exec, w, location)
      return { error: null }
    }).catch((error: unknown) => ({ error: errorMessage(error) })))
}
