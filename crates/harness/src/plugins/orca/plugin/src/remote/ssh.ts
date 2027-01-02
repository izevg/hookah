// Safe SSH target validation, POSIX quoting, and Exec wrapper for remote hosts.
// Never uses a local shell; quotes every remote token for the remote login shell.
import type { Exec } from '../hookah'

export type RemoteHostMapping = {
  byHost: Record<string, string>
  error: string | null
}

type ParsedSshTarget = {
  destination: string
  port: string | null
}

export type ConcurrencyLimiter = <T>(fn: () => Promise<T>) => Promise<T>

export type SshOptions = {
  platform?: string
  controlPath?: string
  limit?: ConcurrencyLimiter
  ensureControlDir?: (dir: string) => Promise<boolean>
}

export const MAX_SSH_CONCURRENCY = 3

const MAX_CONTROL_PATH_BYTES = 96
const CONTROL_HASH_EXTRA_BYTES = 38
const CONTROL_CHARS = /[\x00-\x1f\x7f]/
const SSH_DESTINATION = /^(?:[A-Za-z0-9][A-Za-z0-9._-]{0,63}@)?[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/
const PORT_DIGITS = /^[1-9][0-9]{0,4}$/
const WINDOWS_PATH = /^[A-Za-z]:[\\/]|^\\\\|\.exe$/i
const REMOTE_PATH = '$HOME/.local/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH'

type NodeProcess = {
  platform?: string
  env?: Record<string, string | undefined>
  getuid?: () => number
}

type FsStat = {
  isDirectory: () => boolean
  isSymbolicLink: () => boolean
  uid: number
  mode: number
}

type FsPromises = {
  mkdir: (path: string, options: { recursive: boolean; mode: number }) => Promise<unknown>
  lstat: (path: string) => Promise<FsStat>
  chmod: (path: string, mode: number) => Promise<void>
}

function currentProcess(): NodeProcess | undefined {
  return (globalThis as { process?: NodeProcess }).process
}

export function processPlatform(): string {
  return currentProcess()?.platform ?? 'linux'
}

function processEnv(): Record<string, string | undefined> {
  return currentProcess()?.env ?? {}
}

function processUid(): number | null {
  const uid = currentProcess()?.getuid?.()
  return typeof uid === 'number' && Number.isInteger(uid) && uid >= 0 ? uid : null
}

function cleanPosixDir(raw: string | undefined): string | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim().replace(/\/+$/, '')
  return trimmed.startsWith('/') && !CONTROL_CHARS.test(trimmed) ? trimmed : null
}

function fitsControlPath(template: string): boolean {
  const bytes = encodeURIComponent(template).replace(/%[0-9A-F]{2}/g, 'x').length
  return bytes + CONTROL_HASH_EXTRA_BYTES <= MAX_CONTROL_PATH_BYTES
}

/** Picks a private user-owned OpenSSH ControlPath template fitting within macOS sun_path limits. */
export function defaultControlPath(
  env: Record<string, string | undefined> = processEnv(),
  uid: number | null = processUid()
): string | null {
  const xdg = cleanPosixDir(env.XDG_RUNTIME_DIR)
  if (xdg !== null && fitsControlPath(`${xdg}/hk-%C`)) return `${xdg}/hk-%C`
  const home = cleanPosixDir(env.HOME)
  if (home !== null && fitsControlPath(`${home}/.cache/hk-ssh/%C`)) return `${home}/.cache/hk-ssh/%C`
  if (uid !== null && Number.isInteger(uid) && uid >= 0 && fitsControlPath(`/tmp/hk-${uid}/%C`)) {
    return `/tmp/hk-${uid}/%C`
  }
  return null
}

function isOwnedPrivateDir(stat: FsStat, uid: number): boolean {
  return !stat.isSymbolicLink() && stat.isDirectory() && stat.uid === uid && (stat.mode & 0o777) === 0o700
}

/** Creates or verifies a non-symlink 0700 directory owned by `uid`; fails closed to `false`. */
export async function ensurePrivateControlDir(dir: string, uid: number | null = processUid()): Promise<boolean> {
  if (uid === null || cleanPosixDir(dir) === null) return false
  try {
    return await verifyControlDir(dir, uid)
  } catch (error) {
    // An inaccessible or read-only directory simply disables connection sharing.
    const code = (error as { code?: string } | null)?.code
    if (code !== 'EACCES' && code !== 'EPERM' && code !== 'EROFS') {
      console.warn('hookah: cannot verify SSH control directory:', code ?? String(error))
    }
    return false
  }
}

async function verifyControlDir(dir: string, uid: number): Promise<boolean> {
  const specifier = 'node:fs'
  const { promises: fs } = (await import(specifier)) as { promises: FsPromises }
  await fs.mkdir(dir, { recursive: true, mode: 0o700 })
  const first = await fs.lstat(dir)
  if (first.isSymbolicLink() || !first.isDirectory() || first.uid !== uid) return false
  if ((first.mode & 0o777) === 0o700) return true
  await fs.chmod(dir, 0o700)
  return isOwnedPrivateDir(await fs.lstat(dir), uid)
}

/** Caps concurrent async operations in FIFO order and always releases its slot. */
export function createConcurrencyLimiter(maxConcurrency: number): ConcurrencyLimiter {
  const cap = Number.isFinite(maxConcurrency) ? Math.max(1, Math.floor(maxConcurrency)) : 1
  let active = 0
  const queue: (() => void)[] = []

  const acquire = (): Promise<void> | undefined => {
    if (active < cap) {
      active++
      return undefined
    }
    return new Promise<void>((resolve) => { queue.push(resolve) })
  }

  const release = (): void => {
    const next = queue.shift()
    if (next !== undefined) {
      next()
      return
    }
    active--
  }

  return async <T>(fn: () => Promise<T>): Promise<T> => {
    const wait = acquire()
    if (wait !== undefined) await wait
    try {
      return await fn()
    } finally {
      release()
    }
  }
}

const INVALID_TARGET_ERROR =
  'Invalid SSH target: use host, user@host, or host:port (port 1-65535) with letters, digits, dots, underscores, or hyphens.'

function invalidMapping(error: string): RemoteHostMapping {
  return { byHost: {}, error }
}

function parseSshTarget(target: string): ParsedSshTarget | null {
  const colon = target.indexOf(':')
  if (colon === -1) return SSH_DESTINATION.test(target) ? { destination: target, port: null } : null
  const destination = target.slice(0, colon)
  const port = target.slice(colon + 1)
  if (!SSH_DESTINATION.test(destination) || !PORT_DIGITS.test(port)) return null
  const portNumber = Number(port)
  return portNumber >= 1 && portNumber <= 65535 ? { destination, port: String(portNumber) } : null
}

/** Validates an SSH target against option injection, invalid ports, whitespace, and shell metacharacters. */
export function isValidSshTarget(target: string): boolean {
  return parseSshTarget(target) !== null
}

function parseEntry(entry: string, byHost: Record<string, string>): string | null {
  const eq = entry.indexOf('=')
  if (eq === -1) {
    return 'Invalid remote host mapping: use hostId=sshTarget (for example ssh:mybox=dev@mybox.internal).'
  }
  const host = entry.slice(0, eq).trim()
  const target = entry.slice(eq + 1).trim()
  if (host === '' || host === 'local' || /\s/.test(host)) {
    return 'Invalid host ID in remote host mapping: use a non-empty remote hostId=sshTarget.'
  }
  if (!isValidSshTarget(target)) return INVALID_TARGET_ERROR
  byHost[host] = target
  return null
}

/** Parses comma- or semicolon-separated hostId=sshTarget mappings. */
export function parseRemoteHostMapping(raw: string): RemoteHostMapping {
  if (CONTROL_CHARS.test(raw)) {
    return invalidMapping('Remote host mappings cannot contain control characters.')
  }
  const trimmed = raw.trim()
  if (trimmed === '') return { byHost: {}, error: null }
  const byHost: Record<string, string> = {}
  for (const part of trimmed.split(/[,;]/)) {
    const entry = part.trim()
    if (entry === '') continue
    const error = parseEntry(entry, byHost)
    if (error !== null) return invalidMapping(error)
  }
  return { byHost, error: null }
}

/** Returns the first explicitly mapped SSH target for the given candidate host keys. */
export function lookupRemoteHost(
  mapping: RemoteHostMapping,
  keys: readonly (string | null | undefined)[]
): string | null {
  if (mapping.error !== null) return null
  for (const key of keys) {
    if (key && key !== 'local' && Object.prototype.hasOwnProperty.call(mapping.byHost, key)) {
      return mapping.byHost[key]
    }
  }
  return null
}

/** Escapes one argument with POSIX single quotes so the remote shell passes it verbatim. */
export function quotePosix(value: string): string {
  if (value.includes('\0')) throw new Error('Remote command argument cannot contain NUL bytes.')
  return `'${value.replaceAll("'", "'\\''")}'`
}

/** Builds a single-quoted remote shell command that runs `file` with `args` inside `cwd`. */
export function buildRemoteCommand(cwd: string, file: string, args: readonly string[]): string {
  const argv = [file, ...args].map(quotePosix).join(' ')
  return `cd ${quotePosix(cwd)} && PATH="${REMOTE_PATH}" exec ${argv}`
}

function controlParentDir(controlPath: string): string | null {
  const slash = controlPath.lastIndexOf('/')
  return slash > 0 ? controlPath.slice(0, slash) : null
}

async function resolveControlPath(options: SshOptions = {}): Promise<string | null> {
  const { platform = processPlatform(), controlPath, ensureControlDir = ensurePrivateControlDir } = options
  // OpenSSH on Windows does not support Unix domain ControlPath sockets.
  if (platform === 'win32') return null
  if (controlPath !== undefined) return controlPath || null
  const candidate = defaultControlPath()
  const dir = candidate === null ? null : controlParentDir(candidate)
  return dir !== null && await ensureControlDir(dir) ? candidate : null
}

function sshPrefixArgs(parsed: ParsedSshTarget, controlPath: string | null): string[] {
  const args = ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10']
  if (controlPath !== null) {
    args.push('-o', 'ControlMaster=auto', '-o', `ControlPath=${controlPath}`, '-o', 'ControlPersist=60')
  }
  args.push('-T')
  if (parsed.port !== null) args.push('-p', parsed.port)
  args.push('--', parsed.destination)
  return args
}

/** Adapts an Exec runner to run commands over non-interactive SSH on `target`. */
export function sshExec(exec: Exec, target: string, options?: SshOptions): Exec {
  const parsed = parseSshTarget(target)
  if (parsed === null) throw new Error(`${INVALID_TARGET_ERROR} Got: ${target}`)
  let prefixPromise: Promise<string[]> | undefined
  const getPrefix = () => {
    prefixPromise ??= resolveControlPath(options).then((controlPath) => sshPrefixArgs(parsed, controlPath))
    return prefixPromise
  }
  const limit = options?.limit
  return (file, args, { cwd, timeoutMs }) => {
    const run = async () => {
      const prefix = await getPrefix()
      return exec('ssh', [...prefix, buildRemoteCommand(cwd, file, args)], { cwd: '.', timeoutMs })
    }
    return limit !== undefined ? limit(run) : run()
  }
}

/** Picks POSIX hookah executable candidates to probe on a remote host. */
export function remoteCandidates(configuredHookahPath: string): string[] {
  const trimmed = configuredHookahPath.trim()
  if (trimmed === '' || trimmed === 'hookah' || WINDOWS_PATH.test(trimmed)) return ['hookah']
  return [trimmed, 'hookah']
}
