import { atom, plugin, read, set } from 'orca'
import type { BranchRequest, BranchResponse, FindingLocation } from '../protocol'

export type TabId = 'overview' | 'slop' | 'worktrees' | 'settings'
export const activeTab = atom<TabId>('hookah.activeTab', 'overview', { persist: 'workspace' })
export const scope = atom<'project' | 'branch' | 'changed'>('project')
export const changedOnly = atom(true)
export const visibleFindings = atom(25)

type Options = Partial<Omit<BranchRequest, 'workspaceId'>>
type PendingRefresh = { all: boolean; workspaces: string[] }

export type Comparison = {
  workspaceId: string
  includeUncommitted: boolean
  busy: boolean
  response: BranchResponse | null
  draft: string
  draftDirty: boolean
  retryOptions: Options | null
  openError: string | null
}

export const comparison = atom<Comparison | null>(null)
const pendingRefresh = atom<PendingRefresh>({ all: false, workspaces: [] })
let latest = 0

function hasPendingRefresh(workspaceId: string): boolean {
  const queued = read(pendingRefresh)
  return queued.all || queued.workspaces.includes(workspaceId)
}

function consumePendingRefresh(workspaceId: string): boolean {
  const queued = read(pendingRefresh)
  if (!queued.all && !queued.workspaces.includes(workspaceId)) return false
  set(pendingRefresh, { all: false, workspaces: queued.workspaces.filter((id) => id !== workspaceId) })
  return true
}

export function updateDraft(workspaceId: string, draft: string): void {
  const state = read(comparison)
  if (state?.workspaceId === workspaceId) set(comparison, { ...state, draft, draftDirty: true })
}

export function invalidateComparison(workspaceId: string | null): void {
  const queued = read(pendingRefresh)
  if (workspaceId === null) {
    set(pendingRefresh, { all: true, workspaces: [] })
  } else if (!queued.all && !queued.workspaces.includes(workspaceId)) {
    set(pendingRefresh, { all: false, workspaces: [...queued.workspaces, workspaceId] })
  }
}

export function needsBranchLoad(workspaceId: string): boolean {
  const state = read(comparison)
  return state?.workspaceId !== workspaceId || hasPendingRefresh(workspaceId)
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
  const state = previous ?? { includeUncommitted: false, draft: '', draftDirty: false, response: null }
  return {
    ...state, workspaceId, includeUncommitted: options?.includeUncommitted ?? state.includeUncommitted,
    busy: true, retryOptions: null, openError: null
  }
}

function shouldStart(previous: Comparison | null, workspaceId: string, options?: Options): boolean {
  if (previous?.busy) {
    if (options?.refresh === true) invalidateComparison(workspaceId)
    return false
  }
  return options !== undefined || hasPendingRefresh(workspaceId) || previous?.response?.error !== null
}

function resolveOptions(previous: Comparison | null, workspaceId: string, options?: Options): Options | undefined {
  const queued = consumePendingRefresh(workspaceId)
  if (queued || (options === undefined && (previous?.response?.error ?? null) !== null)) {
    return { ...options, refresh: true }
  }
  return options
}

function failedRetryOptions(pending: Comparison, options?: Options): Options {
  return options?.baseOverride === undefined || options.baseOverride === null
    ? { includeUncommitted: pending.includeUncommitted }
    : { includeUncommitted: pending.includeUncommitted, baseOverride: options.baseOverride }
}

function nextDraftState(
  pending: Comparison, live: Comparison, response: BranchResponse, options?: Options
): Pick<Comparison, 'draft' | 'draftDirty'> {
  const applied = options?.baseOverride
  const editedDuringFlight = live.draftDirty && live.draft !== pending.draft
  const draftDirty = editedDuringFlight
    || (applied === undefined ? live.draftDirty : applied !== null && response.error !== null)
  return { draft: draftDirty ? live.draft : response.baseOverride ?? '', draftDirty }
}

function finishComparison(pending: Comparison, response: BranchResponse, options?: Options): boolean {
  const latestState = read(comparison)
  const live = latestState?.workspaceId === pending.workspaceId ? latestState : pending
  const draft = nextDraftState(pending, live, response, options)
  const retryOptions = response.error === null ? null : failedRetryOptions(pending, options)
  set(comparison, { ...live, ...draft, retryOptions, busy: false, response })
  return hasPendingRefresh(pending.workspaceId)
}

export async function compareBranch(
  workspaceId: string, options?: Options
): Promise<void> {
  const current = read(comparison)
  const previous = current?.workspaceId === workspaceId ? current : null
  if (!shouldStart(previous, workspaceId, options)) return
  const resolved = resolveOptions(previous, workspaceId, options)

  const id = ++latest
  const pending = startComparison(workspaceId, previous, resolved)
  set(comparison, pending)
  set(visibleFindings, 25)
  const response = await requestComparison({ ...resolved, workspaceId, includeUncommitted: pending.includeUncommitted })
  if (id === latest && finishComparison(pending, response, resolved) && branchVisible()) {
    await compareBranch(workspaceId)
  }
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
