import { atom, plugin, read, set } from 'orca'
import type { BranchRequest, BranchResponse, FindingLocation } from '../protocol'

export type TabId = 'overview' | 'slop' | 'worktrees' | 'settings'
export const activeTab = atom<TabId>('hookah.activeTab', 'overview', { persist: 'workspace' })
export const scope = atom<'project' | 'branch' | 'changed'>('project')
export const changedOnly = atom(true)
export const visibleFindings = atom(25)

type Options = Partial<Omit<BranchRequest, 'workspaceId'>>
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
  workspaceId: string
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

function bucketHas(bucket: RefreshBucket, workspaceId: string): boolean {
  return bucket.workspaces.has(workspaceId)
    || (bucket.globalStale && !bucket.globalConsumed.has(workspaceId))
}

function markBucket(bucket: RefreshBucket, workspaceId: string | null): RefreshBucket {
  if (workspaceId === null) {
    return { globalStale: true, globalConsumed: new Set<string>(), workspaces: new Set(bucket.workspaces) }
  }
  if (bucket.workspaces.has(workspaceId)) return bucket
  const workspaces = new Set(bucket.workspaces)
  workspaces.add(workspaceId)
  return { ...bucket, workspaces }
}

function consumeBucket(bucket: RefreshBucket, workspaceId: string): RefreshBucket {
  if (!bucketHas(bucket, workspaceId)) return bucket
  const workspaces = new Set(bucket.workspaces)
  workspaces.delete(workspaceId)
  const globalConsumed = new Set(bucket.globalConsumed)
  if (bucket.globalStale) globalConsumed.add(workspaceId)
  return { globalStale: bucket.globalStale, globalConsumed, workspaces }
}

function hasFailedApply(state: Comparison | null): boolean {
  return state?.response?.error != null && state.retryOptions?.baseOverride !== undefined
}

function hasPendingRefresh(workspaceId: string, state: Comparison | null): boolean {
  const queued = read(pendingRefresh)
  if (bucketHas(queued.manual, workspaceId)) return true
  return !hasFailedApply(state) && bucketHas(queued.passive, workspaceId)
}

function consumePendingRefresh(workspaceId: string): boolean {
  const queued = read(pendingRefresh)
  const hadManual = bucketHas(queued.manual, workspaceId)
  const hadPassive = bucketHas(queued.passive, workspaceId)
  if (!hadManual && !hadPassive) return false
  set(pendingRefresh, {
    passive: consumeBucket(queued.passive, workspaceId),
    manual: consumeBucket(queued.manual, workspaceId)
  })
  return true
}

export function updateDraft(workspaceId: string, draft: string): void {
  const state = read(comparison)
  if (state?.workspaceId === workspaceId) set(comparison, { ...state, draft, draftDirty: true })
}

export function invalidateComparison(workspaceId: string | null, manual = false): void {
  const queued = read(pendingRefresh)
  if (manual) {
    set(pendingRefresh, { ...queued, manual: markBucket(queued.manual, workspaceId) })
    return
  }
  set(pendingRefresh, { ...queued, passive: markBucket(queued.passive, workspaceId) })
}

export function needsBranchLoad(workspaceId: string): boolean {
  const current = read(comparison)
  const previous = current?.workspaceId === workspaceId ? current : null
  return previous === null || hasPendingRefresh(workspaceId, previous)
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

function startComparison(workspaceId: string, previous: Comparison | null, options?: Options): Comparison {
  const state = previous ?? {
    session: ++nextSession, includeUncommitted: false, draft: '', draftDirty: false, response: null
  }
  return {
    ...state, workspaceId, includeUncommitted: options?.includeUncommitted ?? state.includeUncommitted,
    busy: true, retryOptions: null, openError: null
  }
}

function isRecoverableError(previous: Comparison | null): boolean {
  const error = previous?.response?.error ?? null
  return error !== null && previous?.retryOptions?.baseOverride === undefined
}

function shouldStart(
  previous: Comparison | null, workspaceId: string, options?: Options, fromCompletion = false
): boolean {
  if (previous?.busy) {
    if (options?.refresh === true) invalidateComparison(workspaceId, true)
    return false
  }
  if (options !== undefined || previous === null || hasPendingRefresh(workspaceId, previous)) return true
  return !fromCompletion && isRecoverableError(previous)
}

function resolveOptions(previous: Comparison | null, workspaceId: string, options?: Options): Options | undefined {
  const queued = consumePendingRefresh(workspaceId)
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
  const live = latestState?.workspaceId === pending.workspaceId ? latestState : pending
  const draft = nextDraftState(pending, live, response, options)
  const retryOptions = response.error === null ? null : failedRetryOptions(pending, options)
  const next = { ...live, ...draft, retryOptions, busy: false, response }
  set(comparison, next)
  return hasPendingRefresh(pending.workspaceId, next)
}

async function runComparison(
  workspaceId: string, options: Options | undefined, fromCompletion: boolean
): Promise<void> {
  const current = read(comparison)
  const previous = current?.workspaceId === workspaceId ? current : null
  if (!shouldStart(previous, workspaceId, options, fromCompletion)) return
  const resolved = resolveOptions(previous, workspaceId, options)

  const id = ++latest
  const pending = startComparison(workspaceId, previous, resolved)
  set(comparison, pending)
  set(visibleFindings, 25)
  const response = await requestComparison({ ...resolved, workspaceId, includeUncommitted: pending.includeUncommitted })
  if (id === latest && finishComparison(pending, response, resolved) && branchVisible()) {
    await runComparison(workspaceId, undefined, true)
  }
}

export function compareBranch(workspaceId: string, options?: Options): Promise<void> {
  return runComparison(workspaceId, options, false)
}

export function syncBranch(workspaceId: string): Promise<void> {
  return runComparison(workspaceId, undefined, true)
}

export function retryBranch(workspaceId: string): Promise<void> {
  const state = read(comparison)
  const candidate = state?.workspaceId === workspaceId ? state.retryOptions : null
  return compareBranch(workspaceId, { ...candidate, refresh: true })
}

export async function openFinding(workspaceId: string, location: FindingLocation): Promise<void> {
  const id = latest
  const result = await plugin.request('hookah.openFile', { ...location, workspaceId }).catch((error: unknown) => ({
    error: error instanceof Error ? error.message : String(error)
  }))
  const state = read(comparison)
  if (id === latest && state?.workspaceId === workspaceId) set(comparison, { ...state, openError: result.error })
}
