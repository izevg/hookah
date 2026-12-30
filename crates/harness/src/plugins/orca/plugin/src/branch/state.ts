import { atom, plugin, read, set } from 'orca'
import type { BranchRequest, BranchResponse, FindingLocation, WorktreeRow } from '../protocol'

export type TabId = 'overview' | 'slop' | 'worktrees' | 'settings'
export const activeTab = atom<TabId>('hookah.activeTab', 'overview', { persist: 'workspace' })
export const scope = atom<'project' | 'branch' | 'changed'>('project')
export const changedOnly = atom(true)
export const visibleFindings = atom(25)

export type ComparisonTarget = {
  key: string
  workspaceId: string
  hostId: string | null
}

export function comparisonTarget(worktree: Pick<WorktreeRow, 'workspaceId' | 'hostId' | 'hostLabel'>): ComparisonTarget {
  return {
    key: JSON.stringify([worktree.hostId ?? worktree.hostLabel ?? 'local', worktree.workspaceId]),
    workspaceId: worktree.workspaceId,
    hostId: worktree.hostId ?? null
  }
}

type Options = Partial<Omit<BranchRequest, 'workspaceId' | 'hostId'>>
type RefreshBucket = {
  globalStale: boolean
  globalConsumed: ReadonlySet<string>
  workspaces: ReadonlySet<string>
}
type PendingRefresh = {
  passive: RefreshBucket
  manual: RefreshBucket
}

export type Comparison = {
  key: string
  workspaceId: string
  hostId: string | null
  session: number
  includeUncommitted: boolean
  busy: boolean
  response: BranchResponse | null
  draft: string
  draftDirty: boolean
  retryOptions: Options | null
  openError: string | null
}

const emptyBucket: RefreshBucket = {
  globalStale: false,
  globalConsumed: new Set<string>(),
  workspaces: new Set<string>()
}
const emptyPending: PendingRefresh = { passive: emptyBucket, manual: emptyBucket }

export const comparison = atom<Comparison | null>(null)
const pendingRefresh = atom<PendingRefresh>(emptyPending)
let latest = 0
let nextSession = 0

function bucketHas(bucket: RefreshBucket, key: string): boolean {
  return bucket.workspaces.has(key)
    || (bucket.globalStale && !bucket.globalConsumed.has(key))
}

function markBucket(bucket: RefreshBucket, key: string | null): RefreshBucket {
  if (key === null) {
    return { globalStale: true, globalConsumed: new Set<string>(), workspaces: new Set(bucket.workspaces) }
  }
  if (bucket.workspaces.has(key)) return bucket
  const workspaces = new Set(bucket.workspaces)
  workspaces.add(key)
  return { ...bucket, workspaces }
}

function consumeBucket(bucket: RefreshBucket, key: string): RefreshBucket {
  if (!bucketHas(bucket, key)) return bucket
  const workspaces = new Set(bucket.workspaces)
  workspaces.delete(key)
  const globalConsumed = new Set(bucket.globalConsumed)
  if (bucket.globalStale) globalConsumed.add(key)
  return { globalStale: bucket.globalStale, globalConsumed, workspaces }
}

function hasFailedApply(state: Comparison | null): boolean {
  return state?.response?.error != null && state.retryOptions?.baseOverride !== undefined
}

function hasPendingRefresh(key: string, state: Comparison | null): boolean {
  const queued = read(pendingRefresh)
  if (bucketHas(queued.manual, key)) return true
  return !hasFailedApply(state) && bucketHas(queued.passive, key)
}

function consumePendingRefresh(key: string): boolean {
  const queued = read(pendingRefresh)
  const hadManual = bucketHas(queued.manual, key)
  const hadPassive = bucketHas(queued.passive, key)
  if (!hadManual && !hadPassive) return false
  set(pendingRefresh, {
    passive: consumeBucket(queued.passive, key),
    manual: consumeBucket(queued.manual, key)
  })
  return true
}

export function updateDraft(key: string, draft: string): void {
  const state = read(comparison)
  if (state?.key === key) set(comparison, { ...state, draft, draftDirty: true })
}

export function resetComparison(): void {
  latest++
  set(comparison, null)
  set(pendingRefresh, emptyPending)
}

export function invalidateComparison(key: string | null, manual = false): void {
  const queued = read(pendingRefresh)
  if (manual) {
    set(pendingRefresh, { ...queued, manual: markBucket(queued.manual, key) })
    return
  }
  set(pendingRefresh, { ...queued, passive: markBucket(queued.passive, key) })
}

export function needsBranchLoad(target: ComparisonTarget): boolean {
  const current = read(comparison)
  const previous = current?.key === target.key ? current : null
  return previous === null || hasPendingRefresh(target.key, previous)
}

export function branchVisible(): boolean {
  return read(activeTab) === 'slop' && read(scope) === 'branch'
}

function requestComparison(request: BranchRequest): Promise<BranchResponse> {
  return plugin.request('hookah.slop.branch', request).catch((error: unknown) => ({
    detectedBase: null, baseOverride: null, canOpen: false, report: null,
    error: error instanceof Error ? error.message : String(error)
  }))
}

function startComparison(target: ComparisonTarget, previous: Comparison | null, options?: Options): Comparison {
  const state = previous ?? {
    session: ++nextSession, includeUncommitted: false, draft: '', draftDirty: false, response: null
  }
  return {
    ...state, key: target.key, workspaceId: target.workspaceId, hostId: target.hostId,
    includeUncommitted: options?.includeUncommitted ?? state.includeUncommitted,
    busy: true, retryOptions: null, openError: null
  }
}

function isRecoverableError(previous: Comparison | null): boolean {
  const error = previous?.response?.error ?? null
  return error !== null && previous?.retryOptions?.baseOverride === undefined
}

function shouldStart(
  previous: Comparison | null, key: string, options?: Options, fromCompletion = false
): boolean {
  if (previous?.busy) {
    if (options?.refresh === true) invalidateComparison(key, true)
    return false
  }
  if (options !== undefined || previous === null || hasPendingRefresh(key, previous)) return true
  return !fromCompletion && isRecoverableError(previous)
}

function resolveOptions(previous: Comparison | null, key: string, options?: Options): Options | undefined {
  const queued = consumePendingRefresh(key)
  if (queued || (options === undefined && isRecoverableError(previous))) {
    return { ...options, refresh: true }
  }
  return options
}

function failedRetryOptions(pending: Comparison, options?: Options): Options {
  return options?.baseOverride === undefined || options.baseOverride === null
    ? { includeUncommitted: pending.includeUncommitted }
    : { includeUncommitted: pending.includeUncommitted, baseOverride: options.baseOverride }
}

function keepsDraft(
  pending: Comparison, live: Comparison, response: BranchResponse, options?: Options
): boolean {
  if (live.draftDirty && live.draft !== pending.draft) return true
  const applied = options?.baseOverride
  if (applied === undefined) return live.draftDirty
  if (applied === null) return false
  if (response.error !== null) return true
  return live.draftDirty && live.draft.trim() !== applied.trim()
}

function nextDraftState(
  pending: Comparison, live: Comparison, response: BranchResponse, options?: Options
): Pick<Comparison, 'draft' | 'draftDirty'> {
  const draftDirty = keepsDraft(pending, live, response, options)
  return { draft: draftDirty ? live.draft : response.baseOverride ?? '', draftDirty }
}

function finishComparison(pending: Comparison, response: BranchResponse, options?: Options): boolean {
  const latestState = read(comparison)
  const live = latestState?.key === pending.key && latestState.session === pending.session ? latestState : pending
  const draft = nextDraftState(pending, live, response, options)
  const retryOptions = response.error === null ? null : failedRetryOptions(pending, options)
  const next = { ...live, ...draft, retryOptions, busy: false, response }
  set(comparison, next)
  return hasPendingRefresh(pending.key, next)
}

async function runComparison(
  target: ComparisonTarget, options: Options | undefined, fromCompletion: boolean
): Promise<void> {
  const current = read(comparison)
  const previous = current?.key === target.key ? current : null
  if (!shouldStart(previous, target.key, options, fromCompletion)) return
  const resolved = resolveOptions(previous, target.key, options)

  const id = ++latest
  const pending = startComparison(target, previous, resolved)
  set(comparison, pending)
  set(visibleFindings, 25)
  const response = await requestComparison({
    ...resolved, workspaceId: target.workspaceId, hostId: target.hostId, includeUncommitted: pending.includeUncommitted
  })
  if (id === latest && finishComparison(pending, response, resolved) && branchVisible()) {
    await runComparison(target, undefined, true)
  }
}

export function compareBranch(target: ComparisonTarget, options?: Options): Promise<void> {
  return runComparison(target, options, false)
}

export function syncBranch(target: ComparisonTarget): Promise<void> {
  return runComparison(target, undefined, true)
}

export function retryBranch(target: ComparisonTarget): Promise<void> {
  const state = read(comparison)
  const candidate = state?.key === target.key ? state.retryOptions : null
  return compareBranch(target, { ...candidate, refresh: true })
}

export async function openFinding(target: ComparisonTarget, location: FindingLocation): Promise<void> {
  const id = latest
  const result = await plugin.request('hookah.openFile', {
    ...location, workspaceId: target.workspaceId, hostId: target.hostId
  }).catch((error: unknown) => ({
    error: error instanceof Error ? error.message : String(error)
  }))
  const state = read(comparison)
  if (id === latest && state?.key === target.key) set(comparison, { ...state, openError: result.error })
}
