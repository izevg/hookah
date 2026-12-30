// Opt-in bridge for paired Orca Server worktrees running inside WSL on Windows.
// Every command passes arguments via argv arrays without shell interpolation.
import type { Exec } from '../hookah'

export type WslMapping = {
  defaultDistro: string | null
  byHost: Record<string, string>
  error: string | null
}

export type ServerWorktree = {
  id: string
  repoId: string | null
  projectId: string | null
  name: string
  branch: string | null
  baseRef: string | null
  path: string
}

const DISTRO_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/
const CONTROL_CHARS = /[\x00-\x1f\x7f]/
const WINDOWS_PATH = /^[A-Za-z]:[\\/]|^\\\\|\.exe$/i
const WSL_SH_WRAPPER = 'PATH="$HOME/.local/bin:$PATH"; exec "$@"'
const LIST_TIMEOUT_MS = 10_000

const INVALID_DISTRO_ERROR =
  'Invalid WSL distribution name: use letters, digits, dots, underscores, or hyphens, starting with a letter or digit.'

function invalidMapping(error: string): WslMapping {
  return { defaultDistro: null, byHost: {}, error }
}

function parseEntry(entry: string, state: { defaultDistro: string | null; byHost: Record<string, string> }): string | null {
  const eq = entry.indexOf('=')
  if (eq === -1) {
    if (!DISTRO_NAME.test(entry)) return INVALID_DISTRO_ERROR
    if (state.defaultDistro !== null) return 'Specify one default WSL distribution or map hosts with hostId=Distro.'
    state.defaultDistro = entry
    return null
  }
  const host = entry.slice(0, eq).trim()
  const distro = entry.slice(eq + 1).trim()
  if (host === '' || host === 'local' || /\s/.test(host)) {
    return 'Invalid host mapping: use non-empty remote hostId=Distro.'
  }
  if (!DISTRO_NAME.test(distro)) return INVALID_DISTRO_ERROR
  state.byHost[host] = distro
  return null
}

/** Parses a bare distro name or comma/semicolon-separated hostId=Distro pairs. */
export function parseWslMapping(raw: string): WslMapping {
  if (CONTROL_CHARS.test(raw)) return invalidMapping('WSL distribution cannot contain control characters.')
  const trimmed = raw.trim()
  if (trimmed === '') return { defaultDistro: null, byHost: {}, error: null }
  const state: { defaultDistro: string | null; byHost: Record<string, string> } = { defaultDistro: null, byHost: {} }
  for (const part of trimmed.split(/[,;]/)) {
    const entry = part.trim()
    if (entry === '') continue
    const error = parseEntry(entry, state)
    if (error !== null) return invalidMapping(error)
  }
  return { ...state, error: null }
}

/** Resolves the configured WSL distribution for a non-local host, or null when unbridged. */
export function resolveWslDistro(mapping: WslMapping, hostId: string | null): string | null {
  if (mapping.error !== null || hostId === 'local') return null
  if (hostId !== null && Object.prototype.hasOwnProperty.call(mapping.byHost, hostId)) {
    return mapping.byHost[hostId]
  }
  return mapping.defaultDistro
}

/** Normalizes separators and strips trailing slashes while preserving POSIX root `/`. */
export function normalizePosixRoot(path: string): string {
  const trimmed = path.trim()
  if (trimmed === '') return ''
  const normalized = trimmed.replaceAll('\\', '/').replace(/\/+$/, '')
  return normalized === '' ? '/' : normalized
}

/** Verifies that hookah's reported root matches the expected worktree path exactly. */
export function verifyRootMatch(expectedWorktreePath: string, reportedRoot: string | null): boolean {
  if (reportedRoot === null) return false
  const expected = normalizePosixRoot(expectedWorktreePath)
  const reported = normalizePosixRoot(reportedRoot)
  return expected !== '' && expected === reported
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function nonEmptyString(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null
}

function normalizeBranch(value: unknown): string | null {
  const branch = nonEmptyString(value)
  if (branch === null) return null
  const stripped = branch.startsWith('refs/heads/') ? branch.slice(11) : branch
  return stripped === '' ? null : stripped
}

function isNonLocalHostField(value: unknown): boolean {
  return value !== undefined && value !== null && value !== 'local'
}

function isLocalServerRow(raw: Record<string, unknown>): boolean {
  return !isNonLocalHostField(raw.hostId)
    && !isNonLocalHostField(raw.host)
    && raw.isRemote !== true
    && raw.remote !== true
}

function worktreeName(raw: Record<string, unknown>, path: string): string {
  return nonEmptyString(raw.displayName) ?? nonEmptyString(raw.name) ?? (path.split('/').at(-1) || path)
}

function toServerWorktree(raw: unknown): ServerWorktree | null {
  if (!isRecord(raw) || !isLocalServerRow(raw)) return null
  const id = nonEmptyString(raw.id) ?? nonEmptyString(raw.worktreeId)
  const rawPath = nonEmptyString(raw.path)
  if (id === null || rawPath === null || !rawPath.startsWith('/')) return null
  const path = normalizePosixRoot(rawPath)
  return { id, repoId: nonEmptyString(raw.repoId), projectId: nonEmptyString(raw.projectId),
    name: worktreeName(raw, path), branch: normalizeBranch(raw.branch),
    baseRef: nonEmptyString(raw.baseRef), path }
}

export function extractWorktreeArray(doc: unknown): unknown[] {
  if (!isRecord(doc)) throw new Error('unexpected `orca worktree list` output')
  if (doc.ok === false) throw new Error(nonEmptyString(doc.error) ?? 'orca worktree list failed')
  if (Array.isArray(doc.worktrees)) return doc.worktrees
  if (isRecord(doc.result) && Array.isArray(doc.result.worktrees)) return doc.result.worktrees
  throw new Error('unexpected `orca worktree list` output')
}

/** Parses JSON from `orca worktree list --json` on a paired Orca Server in WSL. */
export function parseServerWorktrees(stdout: string): ServerWorktree[] {
  const doc: unknown = JSON.parse(stdout)
  return extractWorktreeArray(doc)
    .map(toServerWorktree)
    .filter((entry): entry is ServerWorktree => entry !== null)
}

export function uniqueWorktree<T>(entries: T[]): T | undefined {
  return entries.length === 1 ? entries[0] : undefined
}

type ProjectPath = { projectId: string | null; path: string }

function matchesServerProject(entry: ServerWorktree, workspaceId: string, projectPath?: ProjectPath): boolean {
  return [entry.repoId, entry.projectId].some((id) => id !== null && (projectPath === undefined
    ? `${id}::${entry.path}` === workspaceId
    : id === projectPath.projectId && entry.path === normalizePosixRoot(projectPath.path)))
}

/** Matches worktrees within the selected server. */
export function matchWslWorktree(
  entries: ServerWorktree[],
  workspaceId: string,
  projectPath?: ProjectPath
): { focus: ServerWorktree; siblings: ServerWorktree[] } | null {
  const focus = entries.find((entry) => entry.id === workspaceId)
    ?? uniqueWorktree(entries.filter((entry) => matchesServerProject(entry, workspaceId, projectPath)))
  if (focus === undefined) return null
  const repo = focus.repoId ?? focus.projectId
  const siblings = repo === null
    ? []
    : entries.filter((entry) => entry.id !== focus.id && (entry.repoId ?? entry.projectId) === repo)
  return { focus, siblings }
}

/** Lists worktrees owned by the paired Orca Server inside `distro`. */
export async function listWslWorktrees(exec: Exec, distro: string): Promise<ServerWorktree[]> {
  const result = await exec(
    'wsl.exe',
    ['-d', distro, '--exec', 'sh', '-lc', WSL_SH_WRAPPER, '_', 'orca', 'worktree', 'list', '--json'],
    { cwd: '.', timeoutMs: LIST_TIMEOUT_MS }
  )
  if (result.failed !== null) throw new Error(result.failed)
  if (result.code !== 0) {
    const line = (result.stderr || result.stdout).split(/\r?\n/).find((l) => l.trim() !== '')
    throw new Error(line?.trim() ?? `wsl.exe exited with code ${result.code}`)
  }
  return parseServerWorktrees(result.stdout)
}

/** Adapts an Exec runner to execute commands inside `distro` at the verified Linux `cwd`. */
export function wslExec(exec: Exec, distro: string): Exec {
  return (file, args, { cwd, timeoutMs }) => exec(
    'wsl.exe',
    ['-d', distro, '--cd', cwd, '--exec', 'sh', '-lc', WSL_SH_WRAPPER, '_', file, ...args],
    { cwd: '.', timeoutMs }
  )
}

/** Picks Linux hookah executable candidates to probe inside WSL. */
export function wslCandidates(configuredHookahPath: string): string[] {
  const trimmed = configuredHookahPath.trim()
  if (trimmed === '' || trimmed === 'hookah' || WINDOWS_PATH.test(trimmed)) return ['hookah']
  return [trimmed, 'hookah']
}
