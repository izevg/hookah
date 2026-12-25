// Safe SSH target validation, POSIX quoting, and Exec wrapper for remote hosts.
// Never uses a local shell; quotes every remote token for the remote login shell.
import type { Exec } from '../hookah'

export type RemoteHostMapping = {
  byHost: Record<string, string>
  error: string | null
}

const CONTROL_CHARS = /[\x00-\x1f\x7f]/
const SSH_TARGET = /^(?:[A-Za-z0-9][A-Za-z0-9._-]{0,63}@)?[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/
const WINDOWS_PATH = /^[A-Za-z]:[\\/]|^\\\\|\.exe$/i

const INVALID_TARGET_ERROR =
  'Invalid SSH target: use host or user@host with letters, digits, dots, underscores, hyphens, or colons.'

function invalidMapping(error: string): RemoteHostMapping {
  return { byHost: {}, error }
}

/** Validates an SSH target against option injection, whitespace, and shell metacharacters. */
export function isValidSshTarget(target: string): boolean {
  return SSH_TARGET.test(target)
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
  return `cd ${quotePosix(cwd)} && PATH="$HOME/.local/bin:$PATH" exec ${argv}`
}

/** Adapts an Exec runner to run commands over non-interactive SSH on `target`. */
export function sshExec(exec: Exec, target: string): Exec {
  if (!isValidSshTarget(target)) throw new Error(`${INVALID_TARGET_ERROR} Got: ${target}`)
  return (file, args, { cwd, timeoutMs }) => exec(
    'ssh',
    ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '--', target, buildRemoteCommand(cwd, file, args)],
    { cwd: '.', timeoutMs }
  )
}

/** Picks POSIX hookah executable candidates to probe on a remote host. */
export function remoteCandidates(configuredHookahPath: string): string[] {
  const trimmed = configuredHookahPath.trim()
  if (trimmed === '' || trimmed === 'hookah' || WINDOWS_PATH.test(trimmed)) return ['hookah']
  return [trimmed, 'hookah']
}
