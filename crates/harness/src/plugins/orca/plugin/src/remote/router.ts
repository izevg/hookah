// Host-aware remote SSH and paired-environment resolution for Orca workspaces.
// Reads `orca host list --json` and `orca worktree list --environment <selector> --json`
// with bounded timeouts and routes remote hookah calls over safe SSH exec.
import { hookahClient, type Exec, type ExecResult, type Hookah } from '../hookah'
import { matchWslWorktree, parseServerWorktrees, type ServerWorktree } from '../wsl/bridge'
import { UNREACHABLE_TTL_MS, type HostCache, type OrcaHost } from './cache'
import { isValidSshTarget, lookupRemoteHost, remoteCandidates, sshExec, type RemoteHostMapping } from './ssh'

export type RemoteHostResolution =
  | { kind: 'ssh'; target: string; hostKey: string; hostLabel: string }
  | { kind: 'environment'; env: OrcaHost; target: string; hostKey: string; hostLabel: string }
  | { kind: 'disconnected'; reason: string }
  | { kind: 'unmatched' }

export type RemoteWorktreeMatch = {
  target: string
  hostKey: string
  hostLabel: string
  focus: ServerWorktree
  siblings: ServerWorktree[]
}

export type RemoteFocusOutcome =
  | { kind: 'resolved'; match: RemoteWorktreeMatch }
  | { kind: 'diagnostic'; reason: string }
  | { kind: 'unmatched' }

const HOST_LIST_TIMEOUT_MS = 5_000
const ENV_LIST_TIMEOUT_MS = 10_000
const PROBE_TIMEOUT_MS = 5_000

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function nonEmpty(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null
}

function firstLine(result: ExecResult): string {
  if (result.failed !== null) return result.failed
  const line = (result.stderr || result.stdout).split(/\r?\n/).find((l) => l.trim() !== '')
  return line?.trim() ?? `exit code ${result.code}`
}

function toOrcaHost(raw: unknown): OrcaHost | null {
  if (!isRecord(raw)) return null
  const kind = nonEmpty(raw.kind)
  const id = nonEmpty(raw.id)
  const name = nonEmpty(raw.name) ?? id
  if (kind === null || id === null || name === null) return null
  return {
    kind,
    id,
    name,
    selector: nonEmpty(raw.selector),
    connected: typeof raw.connected === 'boolean' ? raw.connected : null,
    connectionStatus: nonEmpty(raw.connectionStatus),
    platform: nonEmpty(raw.platform)
  }
}

/** Parses `orca host list --json` output into normalized host records. */
export function parseOrcaHosts(stdout: string): OrcaHost[] {
  const doc: unknown = JSON.parse(stdout)
  if (!isRecord(doc)) throw new Error('unexpected `orca host list` output')
  if (doc.ok === false) throw new Error(nonEmpty(doc.error) ?? 'orca host list failed')
  const rows = Array.isArray(doc.hosts)
    ? doc.hosts
    : isRecord(doc.result) && Array.isArray(doc.result.hosts)
      ? doc.result.hosts
      : null
  if (rows === null) throw new Error('unexpected `orca host list` output')
  return rows.map(toOrcaHost).filter((host): host is OrcaHost => host !== null)
}

/** Returns true when Orca reports the host as disconnected. */
export function isHostDisconnected(host: OrcaHost): boolean {
  return host.connected === false || host.connectionStatus === 'disconnected'
}

/** Extracts the safe `--environment` value from an Orca environment host entry. */
export function environmentSelector(host: OrcaHost): string {
  const fromSelector = host.selector?.startsWith('--environment ')
    ? host.selector.slice('--environment '.length).trim()
    : null
  const candidate = fromSelector || host.name || host.id
  return !candidate.startsWith('-') && !/\s/.test(candidate) ? candidate : host.id
}

/** Queries `orca host list --json` using the bounded cache; fails open to an empty list. */
export async function listOrcaHosts(exec: Exec, cache: HostCache): Promise<OrcaHost[]> {
  const cached = cache.getHosts()
  if (cached !== undefined) return cached
  const result = await exec('orca', ['host', 'list', '--json'], { cwd: '.', timeoutMs: HOST_LIST_TIMEOUT_MS })
  if (result.code !== 0) {
    cache.setHosts([], UNREACHABLE_TTL_MS)
    return []
  }
  try {
    const hosts = parseOrcaHosts(result.stdout)
    cache.setHosts(hosts)
    return hosts
  } catch {
    cache.setHosts([], UNREACHABLE_TTL_MS)
    return []
  }
}

/** Lists local-to-server worktrees hosted on one paired Orca environment. */
export async function listEnvironmentWorktrees(exec: Exec, selector: string): Promise<ServerWorktree[]> {
  if (selector === '' || selector.startsWith('-') || /\s/.test(selector)) {
    throw new Error(`Invalid Orca environment selector: ${selector}`)
  }
  const result = await exec(
    'orca',
    ['worktree', 'list', '--environment', selector, '--json'],
    { cwd: '.', timeoutMs: ENV_LIST_TIMEOUT_MS }
  )
  if (result.code !== 0) throw new Error(firstLine(result))
  return parseServerWorktrees(result.stdout)
}

function matchesSshHost(host: OrcaHost, hostId: string): boolean {
  if (host.kind !== 'ssh') return false
  const bare = hostId.startsWith('ssh:') ? hostId.slice(4) : hostId
  return host.id === bare || host.name === bare || `ssh:${host.id}` === hostId || `ssh:${host.name}` === hostId
}

function matchesEnvironmentHost(host: OrcaHost, hostId: string): boolean {
  if (host.kind !== 'environment') return false
  const bare = hostId.replace(/^(?:environment|env|runtime):/, '')
  return host.id === hostId || host.name === hostId || host.id === bare || host.name === bare
}

function resolveEnvironmentSsh(
  env: OrcaHost,
  hosts: OrcaHost[],
  mapping: RemoteHostMapping,
  hostId: string | null
): RemoteHostResolution {
  const explicit = lookupRemoteHost(mapping, [
    hostId, env.id, env.name, `environment:${env.id}`, `runtime:${env.id}`, `runtime:${env.name}`
  ])
  if (explicit !== null) {
    return { kind: 'environment', env, target: explicit, hostKey: `env:${env.id}`, hostLabel: `Remote: ${env.name}` }
  }
  const sshHost = hosts.find((h) => h.kind === 'ssh' && (h.name === env.name || h.id === env.id))
  if (sshHost === undefined) {
    return {
      kind: 'disconnected',
      reason: `Remote environment ${env.name} has no matching SSH host. Map ${env.name}=user@host in Remote hosts settings.`
    }
  }
  if (isHostDisconnected(sshHost)) {
    return {
      kind: 'disconnected',
      reason: `Remote host ${sshHost.name} is disconnected. Reconnect it in Orca or map it in Remote hosts settings.`
    }
  }
  if (!isValidSshTarget(sshHost.name)) {
    return {
      kind: 'disconnected',
      reason: `SSH host name "${sshHost.name}" is not a valid SSH target. Map ${env.name}=user@host in Remote hosts settings.`
    }
  }
  return { kind: 'environment', env, target: sshHost.name, hostKey: `env:${env.id}`, hostLabel: `Remote: ${env.name}` }
}

function resolveSshEntry(sshHost: OrcaHost, mapping: RemoteHostMapping, hostId: string): RemoteHostResolution {
  const override = lookupRemoteHost(mapping, [hostId, `ssh:${sshHost.id}`, sshHost.id, `ssh:${sshHost.name}`, sshHost.name])
  if (override !== null) {
    return { kind: 'ssh', target: override, hostKey: hostId, hostLabel: `SSH: ${override}` }
  }
  if (isHostDisconnected(sshHost)) {
    return {
      kind: 'disconnected',
      reason: `SSH host ${sshHost.name} is disconnected. Reconnect it in Orca or map ${hostId}=user@host in Remote hosts settings.`
    }
  }
  if (!isValidSshTarget(sshHost.name)) {
    return {
      kind: 'disconnected',
      reason: `SSH host name "${sshHost.name}" is not a valid SSH target. Map ${hostId}=user@host in Remote hosts settings.`
    }
  }
  return { kind: 'ssh', target: sshHost.name, hostKey: hostId, hostLabel: `SSH: ${sshHost.name}` }
}

/** Resolves an SSH or paired environment host for `hostId` using explicit mappings and `orca host list`. */
export async function resolveRemoteHost(
  exec: Exec,
  cache: HostCache,
  mapping: RemoteHostMapping,
  hostId: string | null
): Promise<RemoteHostResolution> {
  if (hostId !== null) {
    const explicit = lookupRemoteHost(mapping, [hostId])
    if (explicit !== null) {
      return { kind: 'ssh', target: explicit, hostKey: hostId, hostLabel: `SSH: ${explicit}` }
    }
  }
  const hosts = await listOrcaHosts(exec, cache)
  if (hostId !== null) {
    const sshHost = hosts.find((host) => matchesSshHost(host, hostId))
    if (sshHost !== undefined) return resolveSshEntry(sshHost, mapping, hostId)
    const env = hosts.find((host) => matchesEnvironmentHost(host, hostId))
    if (env !== undefined) return resolveEnvironmentSsh(env, hosts, mapping, hostId)
  }
  return { kind: 'unmatched' }
}

/** Resolves a focused workspace absent from local `workspace.list` across paired Orca environments. */
export async function resolvePairedEnvironmentFocus(
  exec: Exec,
  cache: HostCache,
  mapping: RemoteHostMapping,
  workspaceId: string,
  hostId: string | null
): Promise<RemoteFocusOutcome> {
  const hosts = await listOrcaHosts(exec, cache)
  const environments = hosts.filter((host) => host.kind === 'environment')
  const candidates = hostId !== null
    ? environments.filter((env) => matchesEnvironmentHost(env, hostId))
    : environments
  if (candidates.length === 0) return { kind: 'unmatched' }

  let lastError: string | null = null
  for (const env of candidates) {
    try {
      const entries = await listEnvironmentWorktrees(exec, environmentSelector(env))
      const matched = matchWslWorktree(entries, workspaceId)
      if (matched === null) continue
      const transport = resolveEnvironmentSsh(env, hosts, mapping, hostId)
      if (transport.kind === 'disconnected') return { kind: 'diagnostic', reason: transport.reason }
      if (transport.kind === 'unmatched') return { kind: 'unmatched' }
      return {
        kind: 'resolved',
        match: { target: transport.target, hostKey: transport.hostKey, hostLabel: transport.hostLabel, ...matched }
      }
    } catch (e) {
      lastError = `Could not query remote environment ${env.name}: ${e instanceof Error ? e.message : String(e)}`
    }
  }
  return lastError !== null ? { kind: 'diagnostic', reason: lastError } : { kind: 'unmatched' }
}

function isSshTransportFailure(result: ExecResult): boolean {
  return result.failed !== null || result.code === 255
}

/** Probes remote `hookah` over SSH with per-host binary and unreachable negative caching. */
export async function probeRemoteHookah(
  exec: Exec,
  cache: HostCache,
  target: string,
  hostKey: string,
  configuredHookahPath: string
): Promise<Hookah> {
  const blocked = cache.getUnreachable(hostKey)
  if (blocked !== null) throw new Error(blocked)

  const bridged = sshExec(exec, target)
  const cachedBin = cache.getBinary(hostKey, configuredHookahPath)
  if (cachedBin !== null) return hookahClient(bridged, cachedBin, { verifyRoot: true })

  let lastResult: ExecResult | null = null
  for (const bin of remoteCandidates(configuredHookahPath)) {
    const probe = await bridged(bin, ['--version'], { cwd: '/', timeoutMs: PROBE_TIMEOUT_MS })
    if (probe.code === 0) {
      cache.setBinary(hostKey, configuredHookahPath, bin)
      return hookahClient(bridged, bin, { verifyRoot: true })
    }
    lastResult = probe
    if (isSshTransportFailure(probe)) break
  }
  const reason = lastResult !== null && isSshTransportFailure(lastResult)
    ? `cannot reach SSH host ${target}: ${firstLine(lastResult)}. Verify non-interactive SSH access or update Remote hosts in Settings.`
    : `cannot run \`hookah\` on SSH host ${target}: install hookah on the remote host or check Remote hosts in Settings.`
  cache.setUnreachable(hostKey, reason)
  throw new Error(reason)
}
