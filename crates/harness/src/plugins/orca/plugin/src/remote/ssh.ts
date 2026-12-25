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

const CONTROL_CHARS = /[\x00-\x1f\x7f]/
const SSH_DESTINATION = /^(?:[A-Za-z0-9][A-Za-z0-9._-]{0,63}@)?[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/
const PORT_DIGITS = /^[1-9][0-9]{0,4}$/
const WINDOWS_PATH = /^[A-Za-z]:[\\/]|^\\\\|\.exe$/i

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
  return `cd ${quotePosix(cwd)} && PATH="$HOME/.local/bin:$PATH" exec ${argv}`
}

/** Adapts an Exec runner to run commands over non-interactive SSH on `target`. */
export function sshExec(exec: Exec, target: string): Exec {
  const parsed = parseSshTarget(target)
  if (parsed === null) throw new Error(`${INVALID_TARGET_ERROR} Got: ${target}`)
  const portArgs = parsed.port !== null ? ['-p', parsed.port] : []
  return (file, args, { cwd, timeoutMs }) => exec(
    'ssh',
    ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', ...portArgs, '--', parsed.destination, buildRemoteCommand(cwd, file, args)],
    { cwd: '.', timeoutMs }
  )
}

/** Picks POSIX hookah executable candidates to probe on a remote host. */
export function remoteCandidates(configuredHookahPath: string): string[] {
  const trimmed = configuredHookahPath.trim()
  if (trimmed === '' || trimmed === 'hookah' || WINDOWS_PATH.test(trimmed)) return ['hookah']
  return [trimmed, 'hookah']
}
