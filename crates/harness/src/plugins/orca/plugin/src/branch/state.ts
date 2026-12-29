import { atom, plugin, read, set } from 'orca'
import type { BranchRequest, BranchResponse, FindingLocation } from '../protocol'

export const scope = atom<'project' | 'branch' | 'changed'>('project')
export const changedOnly = atom(true)
export const visibleFindings = atom(25)

type Comparison = {
  workspaceId: string
  includeUncommitted: boolean
  busy: boolean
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

export async function compareBranch(
  workspaceId: string, options?: Partial<Omit<BranchRequest, 'workspaceId'>>
): Promise<void> {
  const previous = read(comparison)
  const same = previous?.workspaceId === workspaceId
  if (same && (options === undefined || previous.busy)) return

  const id = ++latest
  const includeUncommitted = options?.includeUncommitted ?? (same && previous.includeUncommitted)
  const pending = {
    workspaceId, includeUncommitted, busy: true,
    draft: same ? previous.draft : '', response: same ? previous.response : null, openError: null
  }
  set(comparison, pending)
  set(visibleFindings, 25)
  try {
    const response = await plugin.request('hookah.slop.branch', { ...options, workspaceId, includeUncommitted })
    if (id === latest) {
      const draft = (response.error === null ? response.baseOverride : options?.baseOverride ?? response.baseOverride) ?? ''
      set(comparison, { ...pending, draft, busy: false, response })
    }
  } catch (error) {
    if (id !== latest) return
    const message = error instanceof Error ? error.message : String(error)
    set(comparison, {
      ...pending, busy: false,
      response: { detectedBase: null, baseOverride: null, canOpen: false, report: null, error: message }
    })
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
