import type { Exec } from '../hookah'
import type { FindingLocation } from '../protocol'
import { extractWorktreeArray, uniqueWorktree } from '../wsl/bridge'
import { safeLocation } from './report'

export type WorktreeIdentity = {
  id: string
  projectId: string | null
  path: string
  hostId: string | null
}

export async function baseStorageKey(worktree: WorktreeIdentity): Promise<string> {
  const nodeCrypto = 'node:crypto'
  const { createHash } = await import(nodeCrypto) as {
    createHash(algorithm: string): { update(value: string): { digest(encoding: 'hex'): string } }
  }
  const identity = JSON.stringify([worktree.hostId ?? 'local', worktree.id])
  return `hookah.branchBase:${createHash('sha256').update(identity).digest('hex')}`
}

export function baseRef(value: unknown): string | null {
  if (typeof value !== 'object' || value === null || !('baseRef' in value)) return null
  return typeof value.baseRef === 'string' ? value.baseRef.trim() || null : null
}

export function findWorktreeBase(rows: unknown[], worktree: WorktreeIdentity): string | null {
  const entries = rows.filter((row): row is Record<string, unknown> => typeof row === 'object' && row !== null)
    .filter((entry) => (entry.hostId ?? entry.host ?? 'local') === (worktree.hostId ?? 'local'))
  const exact = entries.find((entry) => entry.id === worktree.id || entry.worktreeId === worktree.id)
  return baseRef(exact ?? uniqueWorktree(entries.filter((entry) => matchesProject(entry, worktree))))
}

function matchesProject(entry: Record<string, unknown>, worktree: WorktreeIdentity): boolean {
  return worktree.projectId !== null && entry.path === worktree.path
    && (entry.repoId === worktree.projectId || entry.projectId === worktree.projectId)
}

export function createBaseLookup(exec: Exec, log: (message: string) => void) {
  type Listing = { project: string | null; expires: number; rows: Promise<unknown[]> }
  let cached: Listing | null = null

  async function list(repo: string | null): Promise<unknown[]> {
    const args = ['worktree', 'list', '--environment', 'local',
      ...(repo === null ? [] : ['--repo', `id:${repo}`]), '--json']
    const result = await exec('orca', args, { cwd: '.', timeoutMs: 8_000 })
    if (result.code !== 0) throw new Error(result.failed ?? (result.stderr.trim() || `exit ${result.code}`))
    return extractWorktreeArray(JSON.parse(result.stdout))
  }

  function listProject(project: string | null): Promise<unknown[]> {
    if (project === null || project.includes(':')) return list(null)
    return list(project).catch((error: unknown) => {
      log(`Orca worktree lookup for ${project}: ${String(error)}. Retrying without a repo filter.`)
      return list(null)
    })
  }

  function startListing(project: string | null, now: number): Listing {
    const listing = { project, expires: now + 5_000, rows: listProject(project) }
    listing.rows = listing.rows.catch((error: unknown) => {
      if (cached === listing) cached = null
      log(`Orca worktree lookup: ${String(error)}`)
      return []
    })
    return listing
  }

  return async (worktree: WorktreeIdentity, refresh: boolean): Promise<string | null> => {
    const now = Date.now()
    if (refresh || cached === null || cached.expires <= now || cached.project !== worktree.projectId) {
      cached = startListing(worktree.projectId, now)
    }
    return findWorktreeBase(await cached.rows, worktree)
  }
}

async function resolveFinding(path: string, location: FindingLocation): Promise<{ root: string; file: string }> {
  if (!safeLocation(location)) throw new Error('Expected a file and line inside this worktree.')
  const pathModule = 'node:path'
  const fsModule = 'node:fs/promises'
  const paths = await import(pathModule) as {
    resolve(root: string, path: string): string
    relative(root: string, file: string): string
    isAbsolute(path: string): boolean
    sep: string
  }
  const fs = await import(fsModule) as {
    realpath(path: string): Promise<string>
    stat(path: string): Promise<{ isFile(): boolean }>
  }
  const root = await fs.realpath(path)
  const file = await fs.realpath(paths.resolve(root, location.path))
  const relative = paths.relative(root, file)
  if (relative === '' || relative === '..' || relative.startsWith(`..${paths.sep}`) || paths.isAbsolute(relative)
    || !(await fs.stat(file)).isFile()) throw new Error('Expected a file inside this worktree.')
  return { root, file }
}

export async function openLocalFinding(exec: Exec, workspace: WorktreeIdentity, location: FindingLocation): Promise<void> {
  const { root, file } = await resolveFinding(workspace.path, location)
  const selector = workspace.id.includes('::') ? `id:${workspace.id}` : `path:${workspace.path}`
  const args = ['file', 'open', '--path', file, '--worktree', selector, '--line', String(location.line),
    ...(location.column === null ? [] : ['--column', String(location.column)]),
    '--environment', 'local', '--focus', '--json']
  const result = await exec('orca', args, { cwd: root, timeoutMs: 8_000 })
  if (result.code !== 0) throw new Error(result.failed ?? 'Orca could not open this file. Use the location shown.')
}
