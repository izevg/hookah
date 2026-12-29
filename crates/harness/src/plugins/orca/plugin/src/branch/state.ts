import { atom, plugin, read, set } from 'orca'
import type { BranchRequest, BranchResponse, FindingLocation } from '../protocol'

export type TabId = 'overview' | 'slop' | 'worktrees' | 'settings'
export const activeTab = atom<TabId>('hookah.activeTab', 'overview', { persist: 'workspace' })
export const scope = atom<'project' | 'branch' | 'changed'>('project')
export const changedOnly = atom(true)
export const visibleFindings = atom(25)

export type Comparison = {
  workspaceId: string
  includeUncommitted: boolean
  busy: boolean
  refreshQueued: boolean
  response: BranchResponse | null
  draft: string
  draftDirty: boolean
  openError: string | null
}

export const comparison = atom<Comparison | null>(null)
let latest = 0

export function updateDraft(workspaceId: string, draft: string): void {
  const state = read(comparison)
  if (state?.workspaceId === workspaceId) set(comparison, { ...state, draft, draftDirty: true })
}

export function invalidateComparison(workspaceId: string | null): void {
  const state = read(comparison)
  if (state !== null && (workspaceId === null || workspaceId === state.workspaceId)) {
    set(comparison, { ...state, refreshQueued: true })
  }
}

export function needsBranchLoad(workspaceId: string): boolean {
  const state = read(comparison)
  return state?.workspaceId !== workspaceId || state.refreshQueued
}

export function branchVisible(): boolean {
  return read(activeTab) === 'slop' && read(scope) === 'branch'
}

type Options = Partial<Omit<BranchRequest, 'workspaceId'>>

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
    busy: true, refreshQueued: false, openError: null
  }
}

function shouldStart(previous: Comparison | null, options?: Options): boolean {
  if (previous?.busy) {
    if (options?.refresh === true) set(comparison, { ...previous, refreshQueued: true })
    return false
  }
  return options !== undefined || previous?.refreshQueued === true || previous?.response?.error !== null
}

function retryOptions(previous: Comparison | null, options?: Options): Options | undefined {
  return previous?.refreshQueued || (options === undefined && (previous?.response?.error ?? null) !== null)
    ? { ...options, refresh: true }
    : options
}

function finishComparison(pending: Comparison, response: BranchResponse, options?: Options): boolean {
  const latestState = read(comparison)
  const live = latestState?.workspaceId === pending.workspaceId ? latestState : pending
  const refreshQueued = live.refreshQueued
  const applied = options?.baseOverride
  const editedDuringFlight = live.draftDirty && live.draft !== pending.draft
  const draftDirty = editedDuringFlight
    || (applied === undefined ? live.draftDirty : applied !== null && response.error !== null)
  const draft = draftDirty ? live.draft : response.baseOverride ?? ''
  set(comparison, { ...live, draft, draftDirty, refreshQueued, busy: false, response })
  return refreshQueued
}

export async function compareBranch(
  workspaceId: string, options?: Options
): Promise<void> {
  const current = read(comparison)
  const previous = current?.workspaceId === workspaceId ? current : null
  if (!shouldStart(previous, options)) return
  options = retryOptions(previous, options)

  const id = ++latest
  const pending = startComparison(workspaceId, previous, options)
  set(comparison, pending)
  set(visibleFindings, 25)
  const response = await requestComparison({ ...options, workspaceId, includeUncommitted: pending.includeUncommitted })
  if (id === latest && finishComparison(pending, response, options) && branchVisible()) {
    await compareBranch(workspaceId)
  }
}

export async function openFinding(workspaceId: string, location: FindingLocation): Promise<void> {
  const id = latest
  const result = await plugin.request('hookah.openFile', { ...location, workspaceId }).catch((error: unknown) => ({
    error: error instanceof Error ? error.message : String(error)
  }))
  const state = read(comparison)
  if (id === latest && state?.workspaceId === workspaceId) set(comparison, { ...state, openError: result.error })
}
