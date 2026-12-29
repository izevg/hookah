import type { OrcaWorkerApi } from 'orca/worker'
import { errorMessage, isLocalHost } from './branch'

type FocusContext = {
  workspaceId?: string | null
  branch: string | null
  displayName: string
}

type ListedWorkspace = {
  id: string
  kind: string
  name: string
  branch: string | null
  hostId?: string | null
}

function resolveHostId(workspaces: ListedWorkspace[], context: FocusContext): string {
  const worktrees = workspaces.filter((w) => w.kind === 'worktree')
  const local = worktrees.filter((w) => isLocalHost(w.hostId))
  if (context.workspaceId) {
    const hit = local.find((w) => w.id === context.workspaceId)
      ?? worktrees.find((w) => w.id === context.workspaceId)
      ?? workspaces.find((w) => w.id === context.workspaceId)
    return hit === undefined ? 'unlisted' : (hit.hostId ?? 'local')
  }
  const byName = local.find((w) => w.branch === context.branch || w.name === context.displayName)
  return byName === undefined ? 'unlisted' : (byName.hostId ?? 'local')
}

export function createFocusTracker(orca: OrcaWorkerApi, onChange: () => void) {
  let previous: string | null | undefined
  let latestSeq = 0

  return async (context: FocusContext | null): Promise<void> => {
    const seq = ++latestSeq
    let next: string | null
    if (context === null) {
      next = null
    } else {
      const hostId = await orca.host.call('workspace.list').then(
        ({ workspaces }) => resolveHostId(workspaces, context),
        (error: unknown) => {
          orca.log(`workspace.changed host lookup: ${errorMessage(error)}`)
          return `unresolved:${seq}`
        }
      )
      next = JSON.stringify([hostId, context.workspaceId, context.branch, context.displayName])
    }
    if (seq !== latestSeq || next === previous) return
    previous = next
    onChange()
  }
}
