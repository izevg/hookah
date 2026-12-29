import { atom, plugin, read, set } from 'orca'
import type { BranchRequest, BranchResponse, FindingLocation } from '../protocol'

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
  openError: string | null
}

export const comparison = atom<Comparison | null>(null)
let latest = 0

export function updateDraft(workspaceId: string, draft: string): void {
  const state = read(comparison)
  if (state?.workspaceId === workspaceId) set(comparison, { ...state, draft })
}

type Options = Partial<Omit<BranchRequest, 'workspaceId'>>

function requestComparison(request: BranchRequest): Promise<BranchResponse> {
  return plugin.request('hookah.slop.branch', request).catch((error: unknown) => ({
    detectedBase: null, baseOverride: null, canOpen: false, report: null,
    error: error instanceof Error ? error.message : String(error)
  }))
}

function startComparison(workspaceId: string, previous: Comparison | null, options?: Options): Comparison {
  return {
    workspaceId, includeUncommitted: options?.includeUncommitted ?? previous?.includeUncommitted ?? false,
    busy: true, refreshQueued: false, draft: previous?.draft ?? '', response: previous?.response ?? null, openError: null
  }
}

function shouldStart(previous: Comparison | null, options?: Options): boolean {
  if (previous?.busy) {
    if (options?.refresh === true) set(comparison, { ...previous, refreshQueued: true })
    return false
  }
  return options !== undefined || previous?.response?.error !== null
}

function retryOptions(previous: Comparison | null, options?: Options): Options | undefined {
  if (options !== undefined || previous?.response == null || previous.response.error === null) return options
  return { refresh: true }
}

function finishComparison(pending: Comparison, response: BranchResponse, options?: Options): boolean {
  const refreshQueued = read(comparison)?.refreshQueued === true
  const requestedDraft = response.error === null ? null : options?.baseOverride
  const draft = requestedDraft ?? response.baseOverride ?? ''
  set(comparison, { ...pending, draft, busy: false, response })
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
  if (id === latest && finishComparison(pending, response, options)) {
    await compareBranch(workspaceId, { refresh: true })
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
