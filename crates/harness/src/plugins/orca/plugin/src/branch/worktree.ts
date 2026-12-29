import type { Exec } from '../hookah'
import type { FindingLocation } from '../protocol'
import { extractWorktreeArray } from '../wsl/bridge'
import { safeLocation } from './report'

type WorktreeIdentity = {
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
  for (const row of rows) {
    if (typeof row !== 'object' || row === null) continue
    const entry = row as Record<string, unknown>
    if ((entry.hostId ?? entry.host ?? 'local') !== (worktree.hostId ?? 'local')) continue
    const idMatches = entry.id === worktree.id || entry.worktreeId === worktree.id
    const projectMatches = worktree.projectId !== null
      && (entry.repoId ?? entry.projectId) === worktree.projectId && entry.path === worktree.path
    if (idMatches || projectMatches) return baseRef(entry)
  }
  return null
}

export function createBaseLookup(exec: Exec) {
  let cached: { project: string | null; expires: number; rows: Promise<unknown[]> } | null = null
  async function list(project: string | null): Promise<unknown[]> {
    try {
      const args = ['worktree', 'list', '--environment', 'local',
        ...(project === null ? [] : ['--repo', `id:${project}`]), '--json']
      const result = await exec('orca', args, { cwd: '.', timeoutMs: 8_000 })
      return result.code === 0 ? extractWorktreeArray(JSON.parse(result.stdout)) : []
    } catch {
      return []
    }
  }
  return async (worktree: WorktreeIdentity, refresh: boolean): Promise<string | null> => {
    const now = Date.now()
    if (refresh || cached === null || cached.expires <= now || cached.project !== worktree.projectId) {
      cached = { project: worktree.projectId, expires: now + 5_000, rows: list(worktree.projectId) }
    }
    return findWorktreeBase(await cached.rows, worktree)
  }
}

export async function openLocalFinding(exec: Exec, workspace: WorktreeIdentity, location: FindingLocation): Promise<void> {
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
  const root = await fs.realpath(workspace.path)
  const file = await fs.realpath(paths.resolve(root, location.path))
  const relative = paths.relative(root, file)
  if (relative === '' || relative === '..' || relative.startsWith(`..${paths.sep}`) || paths.isAbsolute(relative)
    || !(await fs.stat(file)).isFile()) throw new Error('Expected a file inside this worktree.')

  const selector = workspace.projectId === null ? `path:${workspace.path}` : `id:${workspace.projectId}::${workspace.path}`
  const args = ['file', 'open', '--path', file, '--worktree', selector, '--line', String(location.line),
    ...(location.column === null ? [] : ['--column', String(location.column)]),
    '--environment', 'local', '--focus', '--json']
  const result = await exec('orca', args, { cwd: root, timeoutMs: 8_000 })
  if (result.code !== 0) throw new Error(result.failed ?? 'Orca could not open this file. Use the location shown.')
}
