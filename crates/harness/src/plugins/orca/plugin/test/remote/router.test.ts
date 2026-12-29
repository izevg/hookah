// Unit tests for Orca host list parsing, environment discovery, and remote routing.
import { assert, test } from 'orca/testing'
import type { Exec, ExecResult } from '../../src/hookah'
import { createHostCache, UNREACHABLE_TTL_MS } from '../../src/remote/cache'
import {
  environmentSelector, listEnvironmentWorktrees, listOrcaHosts, parseOrcaHosts, probeRemoteHookah,
  resolvePairedEnvironmentFocus, resolveRemoteHost
} from '../../src/remote/router'
import { MAX_SSH_CONCURRENCY, parseRemoteHostMapping } from '../../src/remote/ssh'
import { keyedExec, okResult, rejectionMessage, slopJson, sshKey, statusJson } from '../fixtures/hookah'

const EMPTY_MAP = parseRemoteHostMapping('')

const HOSTS_JSON = JSON.stringify({
  ok: true,
  result: {
    hosts: [
      { kind: 'ssh', name: 'strana-immers', id: 'ssh-1792757253897-nn6cdx', selector: '--host ssh:ssh-1792757253897-nn6cdx', connected: true, connectionStatus: 'connected' },
      { kind: 'ssh', name: 'offline-box', id: 'ssh-offline-1', selector: '--host ssh:ssh-offline-1', connected: false, connectionStatus: 'disconnected' },
      { kind: 'ssh', name: 'bool-offline', id: 'ssh-bool-off', connected: false },
      { kind: 'environment', name: 'strana-immers', id: 'f5a80d25-cb78-417a-8ad6-e3aa5a5d6ec9', platform: 'linux', selector: '--environment strana-immers' },
      { kind: 'environment', name: 'offline-box', id: 'env-offline-1', platform: 'linux', selector: '--environment offline-box' }
    ]
  }
})

const EMPTY_HOSTS_JSON = JSON.stringify({ ok: true, result: { hosts: [] } })

const ENV_WORKTREES_JSON = JSON.stringify({
  ok: true,
  result: {
    worktrees: [
      { id: 'repo-a::/srv/repo-a/main', repoId: 'repo-a', displayName: 'main', branch: 'refs/heads/main', path: '/srv/repo-a/main', hostId: 'local' },
      { id: 'repo-a::/srv/repo-a/fix', repoId: 'repo-a', displayName: 'fix', branch: 'refs/heads/fix', baseRef: 'main', path: '/srv/repo-a/fix', hostId: 'local' },
      { id: 'repo-remote::/other/main', repoId: 'repo-remote', displayName: 'other', branch: 'main', path: '/other/main', hostId: 'ssh:nested' }
    ]
  }
})

const MAIN_ENTRY = { id: 'repo-a::/srv/repo-a/main', repoId: 'repo-a', projectId: null, name: 'main', branch: 'main', baseRef: null, path: '/srv/repo-a/main' }
const FIX_ENTRY = { id: 'repo-a::/srv/repo-a/fix', repoId: 'repo-a', projectId: null, name: 'fix', branch: 'fix', baseRef: 'main', path: '/srv/repo-a/fix' }

const MULTI_ENV_HOSTS_JSON = JSON.stringify({
  ok: true,
  result: {
    hosts: [
      { kind: 'environment', name: 'env-offline', id: 'env-off-id', platform: 'linux', selector: '--environment env-offline' },
      { kind: 'environment', name: 'env-ok', id: 'env-ok-id', platform: 'linux', selector: '--environment env-ok' },
      { kind: 'ssh', name: 'env-ok', id: 'ssh-ok-id', selector: '--host ssh:ssh-ok-id', connected: true, connectionStatus: 'connected' }
    ]
  }
})

function pairedFallbackExec(calls: string[]): Exec {
  return keyedExec(new Map<string, ExecResult>([
    ['orca host list --json', okResult(MULTI_ENV_HOSTS_JSON)],
    ['orca worktree list --environment env-offline --json', { code: 1, stdout: '', stderr: 'timed out\n', failed: null }],
    ['orca worktree list --environment env-ok --json', okResult(ENV_WORKTREES_JSON)]
  ]), calls)
}

async function warmClientWithStatusFailure(statusResult: ExecResult) {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  cache.setBinary('ssh:1', 'strana-immers', 'hookah', 'hookah', cache.generation())
  const statusKey = sshKey('strana-immers', '/srv/repo', 'hookah', 'status', '--json', '--root', '/srv/repo')
  const exec = keyedExec(new Map([[statusKey, statusResult]]), calls)
  const client = await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')
  return { client, cache, calls, statusKey }
}

async function measureConcurrentPeak(platform: string) {
  const cache = createHostCache(() => 1000, platform)
  const roots = Array.from({ length: 16 }, (_, idx) => `/srv/monorepo/pkg-${idx}`)
  const responses = new Map<string, ExecResult>([
    [sshKey('bao-dev', '/', 'hookah', '--version'), okResult('hookah 0.7.2\n')],
    ...roots.map((root): [string, ExecResult] => [
      sshKey('bao-dev', root, 'hookah', 'detect', root),
      okResult(`project: ${root}\necosystem: rust\ncache: hit\ntools: none detected\n`)
    ])
  ])
  const baseExec = keyedExec(responses, [])
  let active = 0
  let peak = 0
  const exec: Exec = async (file, args, options) => {
    active++
    peak = Math.max(peak, active)
    await Promise.resolve()
    await Promise.resolve()
    active--
    return baseExec(file, args, options)
  }
  const client = await probeRemoteHookah(exec, cache, 'bao-dev', 'ssh:bao', 'hookah')
  const toolchains = await Promise.all(roots.map((root) => client.toolchain(root)))
  return { peak, active, projects: toolchains.map((t) => t?.project), roots }
}

test('parseOrcaHosts extracts ssh and environment hosts from wrapped JSON', () => {
  const hosts = parseOrcaHosts(HOSTS_JSON)

  assert.deepEqual(hosts.map((h) => [h.kind, h.name, h.connected]), [
    ['ssh', 'strana-immers', true], ['ssh', 'offline-box', false], ['ssh', 'bool-offline', false],
    ['environment', 'strana-immers', null], ['environment', 'offline-box', null]
  ])
})

test('parseOrcaHosts throws when ok is false', () => {
  const action = () => parseOrcaHosts(JSON.stringify({ ok: false, error: 'daemon offline' }))

  assert.throws(action, /daemon offline/)
})

test('environmentSelector strips the --environment flag prefix', () => {
  const selector = environmentSelector({
    kind: 'environment', id: 'env-1', name: 'strana-immers',
    selector: '--environment strana-immers', connected: null, connectionStatus: null, platform: 'linux'
  })

  assert.equal(selector, 'strana-immers')
})

test('listOrcaHosts propagates bounded discovery errors on non-zero exit', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', { code: 1, stdout: '', stderr: 'daemon offline\n', failed: null }]]), calls)

  const discovery = await listOrcaHosts(exec, createHostCache())

  assert.deepEqual(discovery, { ok: false, error: 'Could not query Orca hosts: daemon offline' })
  assert.deepEqual(calls, ['orca host list --json'])
})

test('listOrcaHosts retries after a cached failure once UNREACHABLE_TTL_MS expires', async () => {
  let clock = 1000
  const calls: string[] = []
  const table = new Map<string, ExecResult>([['orca host list --json', { code: 1, stdout: '', stderr: 'daemon offline\n', failed: null }]])
  const exec = keyedExec(table, calls)
  const cache = createHostCache(() => clock)

  const first = await listOrcaHosts(exec, cache)
  table.set('orca host list --json', okResult(HOSTS_JSON))
  const cached = await listOrcaHosts(exec, cache)
  clock += UNREACHABLE_TTL_MS
  const retried = await listOrcaHosts(exec, cache)

  assert.deepEqual([first.ok, cached.ok, retried.ok, calls.length], [false, false, true, 2])
})

test('listOrcaHosts clears in-flight state on rejection so the next call retries', async () => {
  let attempt = 0
  const steps = [() => Promise.reject(new Error('ipc pipe reset')), () => Promise.resolve(okResult(HOSTS_JSON))]
  const exec: Exec = async () => steps[attempt++]()
  const cache = createHostCache(() => 1000)

  const firstErr = await rejectionMessage(listOrcaHosts(exec, cache))
  const second = await listOrcaHosts(exec, cache)

  assert.deepEqual([firstErr, second.ok, attempt], ['ipc pipe reset', true, 2])
})

test('listEnvironmentWorktrees queries orca with --environment and drops non-local server rows', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca worktree list --environment strana-immers --json', okResult(ENV_WORKTREES_JSON)]]), calls)

  const entries = await listEnvironmentWorktrees(exec, 'strana-immers')

  assert.deepEqual(entries, [MAIN_ENTRY, FIX_ENTRY])
  assert.deepEqual(calls, ['orca worktree list --environment strana-immers --json'])
})

test('listEnvironmentWorktrees rejects a selector with a leading hyphen', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map(), calls)

  const result = listEnvironmentWorktrees(exec, '--bad')

  await assert.rejects(result, /Invalid Orca environment selector/)
  assert.deepEqual(calls, [])
})

test('resolveRemoteHost uses explicit remoteHosts mapping for an unlisted host after checking host list', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', okResult(EMPTY_HOSTS_JSON)]]), calls)
  const mapping = parseRemoteHostMapping('ssh:custom=dev@custom.internal')

  const resolution = await resolveRemoteHost(exec, createHostCache(), mapping, 'ssh:custom')

  assert.deepEqual(resolution, { kind: 'ssh', target: 'dev@custom.internal', hostKey: 'ssh:custom', hostLabel: 'SSH: dev@custom.internal' })
  assert.deepEqual(calls, ['orca host list --json'])
})

test('resolveRemoteHost matches a connected SSH host from orca host list by ssh:id', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', okResult(HOSTS_JSON)]]), calls)

  const resolution = await resolveRemoteHost(exec, createHostCache(), EMPTY_MAP, 'ssh:ssh-1792757253897-nn6cdx')

  assert.deepEqual(resolution, { kind: 'ssh', target: 'strana-immers', hostKey: 'ssh:ssh-1792757253897-nn6cdx', hostLabel: 'SSH: strana-immers' })
  assert.deepEqual(calls, ['orca host list --json'])
})

test('resolveRemoteHost returns disconnected diagnostic for a disconnected SSH host', async () => {
  const exec = keyedExec(new Map([['orca host list --json', okResult(HOSTS_JSON)]]), [])

  const resolution = await resolveRemoteHost(exec, createHostCache(), EMPTY_MAP, 'ssh:ssh-offline-1')

  assert.deepEqual(resolution, { kind: 'disconnected', reason: 'SSH host offline-box is disconnected. Reconnect it in Orca.' })
})

test('resolveRemoteHost treats boolean-only connected false SSH row as disconnected', async () => {
  const exec = keyedExec(new Map([['orca host list --json', okResult(HOSTS_JSON)]]), [])

  const resolution = await resolveRemoteHost(exec, createHostCache(), EMPTY_MAP, 'ssh:ssh-bool-off')

  assert.deepEqual(resolution, { kind: 'disconnected', reason: 'SSH host bool-offline is disconnected. Reconnect it in Orca.' })
})

test('resolveRemoteHost honors disconnected state even when explicit remoteHosts maps the host', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', okResult(HOSTS_JSON)]]), calls)
  const mapping = parseRemoteHostMapping('ssh:ssh-offline-1=ops@offline.internal, offline-box=ops@offline.internal')

  const resolution = await resolveRemoteHost(exec, createHostCache(), mapping, 'ssh:ssh-offline-1')

  assert.deepEqual(resolution, { kind: 'disconnected', reason: 'SSH host offline-box is disconnected. Reconnect it in Orca.' })
  assert.deepEqual(calls, ['orca host list --json'])
})

test('resolveRemoteHost propagates discovery error when orca host list fails without mapping', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', { code: null, stdout: '', stderr: '', failed: 'spawn orca ENOENT' }]]), calls)

  const resolution = await resolveRemoteHost(exec, createHostCache(), EMPTY_MAP, 'ssh:ssh-1')

  assert.deepEqual(resolution, { kind: 'error', reason: 'Could not query Orca hosts: spawn orca ENOENT' })
})

test('resolveRemoteHost caches orca host list across repeated calls within TTL', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const exec = keyedExec(new Map([['orca host list --json', okResult(HOSTS_JSON)]]), calls)

  await resolveRemoteHost(exec, cache, EMPTY_MAP, 'ssh:ssh-1792757253897-nn6cdx')
  await resolveRemoteHost(exec, cache, EMPTY_MAP, 'ssh:ssh-offline-1')

  assert.deepEqual(calls, ['orca host list --json'])
})

test('resolvePairedEnvironmentFocus matches worktree ID and pairs with connected SSH host', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([
    ['orca host list --json', okResult(HOSTS_JSON)],
    ['orca worktree list --environment strana-immers --json', okResult(ENV_WORKTREES_JSON)]
  ]), calls)

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)

  assert.deepEqual(outcome, {
    kind: 'resolved',
    match: {
      target: 'strana-immers', hostKey: 'env:f5a80d25-cb78-417a-8ad6-e3aa5a5d6ec9',
      hostLabel: 'Remote: strana-immers', focus: MAIN_ENTRY, siblings: [FIX_ENTRY]
    }
  })
})

test('resolvePairedEnvironmentFocus returns diagnostic when paired environment SSH host is disconnected', async () => {
  const exec = keyedExec(new Map([
    ['orca host list --json', okResult(HOSTS_JSON)],
    ['orca worktree list --environment offline-box --json', okResult(ENV_WORKTREES_JSON)]
  ]), [])

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), EMPTY_MAP, 'repo-a::/srv/repo-a/main', 'env-offline-1')

  assert.deepEqual(outcome, { kind: 'diagnostic', reason: 'Remote host offline-box is disconnected. Reconnect it in Orca.' })
})

test('resolvePairedEnvironmentFocus honors disconnected SSH host even when explicit remoteHosts maps the environment', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([
    ['orca host list --json', okResult(HOSTS_JSON)],
    ['orca worktree list --environment offline-box --json', okResult(ENV_WORKTREES_JSON)]
  ]), calls)
  const mapping = parseRemoteHostMapping('env-offline-1=ops@offline.internal, offline-box=ops@offline.internal')

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), mapping, 'repo-a::/srv/repo-a/main', 'env-offline-1')

  assert.deepEqual(outcome, { kind: 'diagnostic', reason: 'Remote host offline-box is disconnected. Reconnect it in Orca.' })
  assert.equal(calls.some((call) => call.startsWith('ssh ')), false)
})

test('resolvePairedEnvironmentFocus uses explicit remoteHosts mapping for an environment without SSH entry', async () => {
  const envOnly = JSON.stringify({ ok: true, result: { hosts: [{ kind: 'environment', name: 'prod-env', id: 'env-prod', selector: '--environment prod-env' }] } })
  const calls: string[] = []
  const exec = keyedExec(new Map([
    ['orca host list --json', okResult(envOnly)],
    ['orca worktree list --environment prod-env --json', okResult(ENV_WORKTREES_JSON)]
  ]), calls)
  const mapping = parseRemoteHostMapping('prod-env=deploy@prod.internal')

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), mapping, 'repo-a::/srv/repo-a/main', null)

  assert.deepEqual(outcome, {
    kind: 'resolved',
    match: { target: 'deploy@prod.internal', hostKey: 'env:env-prod', hostLabel: 'Remote: prod-env', focus: MAIN_ENTRY, siblings: [FIX_ENTRY] }
  })
})

test('resolvePairedEnvironmentFocus propagates discovery_error when orca host list fails', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', { code: 1, stdout: '', stderr: 'daemon unavailable\n', failed: null }]]), calls)

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)

  assert.deepEqual(outcome, { kind: 'discovery_error', reason: 'Could not query Orca hosts: daemon unavailable' })
})

test('resolvePairedEnvironmentFocus caches failed paired environment within TTL and skips retrying it', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const exec = pairedFallbackExec(calls)

  const first = await resolvePairedEnvironmentFocus(exec, cache, EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)
  const second = await resolvePairedEnvironmentFocus(exec, cache, EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)

  assert.deepEqual([first.kind, second.kind], ['resolved', 'resolved'])
  assert.deepEqual(calls, [
    'orca host list --json',
    'orca worktree list --environment env-offline --json',
    'orca worktree list --environment env-ok --json',
    'orca worktree list --environment env-ok --json'
  ])
})

test('resolvePairedEnvironmentFocus retries failed paired environment after cache clear', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const exec = pairedFallbackExec(calls)

  await resolvePairedEnvironmentFocus(exec, cache, EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)
  cache.clear()
  await resolvePairedEnvironmentFocus(exec, cache, EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)

  assert.equal(calls.filter((call) => call === 'orca worktree list --environment env-offline --json').length, 2)
})

test('probeRemoteHookah caches resolved binary and skips redundant --version SSH probes', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const exec = keyedExec(new Map([[versionKey, okResult('hookah 0.7.2\n')]]), calls)

  await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')
  await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')

  assert.deepEqual(calls, [versionKey])
})

test('cold probeRemoteHookah client enforces verifyRoot on status and slop', async () => {
  const table = new Map<string, ExecResult>([
    [sshKey('strana-immers', '/', 'hookah', '--version'), okResult('hookah 0.7.2\n')],
    [sshKey('strana-immers', '/srv/repo-a/main', 'hookah', 'status', '--json', '--root', '/srv/repo-a/main'), okResult(statusJson('/srv/other-repo', 'pass', 0, []))],
    [sshKey('strana-immers', '/srv/repo-a/main', 'hookah', 'slop', '--json', '--root', '/srv/repo-a/main'), okResult(slopJson('/srv/other-repo', 42))]
  ])
  const exec = keyedExec(table, [])

  const client = await probeRemoteHookah(exec, createHostCache(), 'strana-immers', 'ssh:1', 'hookah')
  const statusError = await rejectionMessage(client.status('/srv/repo-a/main'))
  const slop = await client.slop('/srv/repo-a/main', false)

  assert.match(String(statusError), /root mismatch/)
  assert.equal(slop, null)
})

test('probeRemoteHookah negative-caches unreachable failure within TTL', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const exec = keyedExec(new Map([
    [versionKey, { code: 255, stdout: '', stderr: 'ssh: connect to host strana-immers: Connection timed out\n', failed: null }]
  ]), calls)

  const firstError = await rejectionMessage(probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah'))
  const secondError = await rejectionMessage(probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah'))

  assert.match(String(firstError), /cannot reach SSH host strana-immers/)
  assert.deepEqual([secondError, calls], [firstError, [versionKey]])
})

test('probeRemoteHookah retries after cache.clear removes unreachable entry', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  cache.setUnreachable('ssh:1', 'strana-immers', 'stale timeout', cache.generation())
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const exec = keyedExec(new Map([[versionKey, okResult('hookah 0.7.2\n')]]), calls)

  cache.clear()
  await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')
  const cachedBin = cache.getBinary('ssh:1', 'strana-immers', 'hookah')

  assert.deepEqual([cachedBin, calls], ['hookah', [versionKey]])
})

test('stale in-flight probeRemoteHookah failure after cache.clear does not poison cache', async () => {
  const cache = createHostCache(() => 1000)
  let finishProbe!: (result: ExecResult) => void
  const pending = new Promise<ExecResult>((resolve) => { finishProbe = resolve })
  const exec: Exec = async () => pending

  const staleAttempt = probeRemoteHookah(exec, cache, 'old-box', 'ssh:1', 'hookah')
  cache.clear()
  finishProbe({ code: 255, stdout: '', stderr: 'Connection refused\n', failed: null })
  const error = await rejectionMessage(staleAttempt)
  const cachedFailure = cache.getUnreachable('ssh:1', 'old-box')

  assert.match(String(error), /cannot reach SSH host old-box/)
  assert.equal(cachedFailure, null)
})

test('warm client invalidates binary and short-circuits after mid-session SSH transport failure', async () => {
  const { client, cache, calls, statusKey } = await warmClientWithStatusFailure({ code: 255, stdout: '', stderr: 'Broken pipe\n', failed: null })

  const firstError = await rejectionMessage(client.status('/srv/repo'))
  const secondError = await rejectionMessage(client.detect('/srv/repo'))
  const cachedBin = cache.getBinary('ssh:1', 'strana-immers', 'hookah')
  const unreachable = cache.getUnreachable('ssh:1', 'strana-immers')

  assert.match(String(firstError), /cannot reach SSH host strana-immers: Broken pipe/)
  assert.deepEqual([secondError, cachedBin, unreachable, calls], [firstError, null, firstError, [statusKey]])
})

test('warm client invalidates binary and caches transport failure on spawn ENOENT with null exit code', async () => {
  const { client, cache, calls, statusKey } = await warmClientWithStatusFailure({ code: null, stdout: '', stderr: '', failed: 'spawn ssh ENOENT' })

  const firstError = await rejectionMessage(client.status('/srv/repo'))
  const cachedBin = cache.getBinary('ssh:1', 'strana-immers', 'hookah')
  const unreachable = cache.getUnreachable('ssh:1', 'strana-immers')

  assert.match(String(firstError), /cannot reach SSH host strana-immers: spawn ssh ENOENT/)
  assert.deepEqual([cachedBin, unreachable, calls], [null, firstError, [statusKey]])
})

test('concurrent listOrcaHosts calls share one in-flight orca host list command', async () => {
  const calls: string[] = []
  let finish!: (result: ExecResult) => void
  const pending = new Promise<ExecResult>((resolve) => { finish = resolve })
  const exec = keyedExec(new Map([['orca host list --json', pending]]), calls)
  const cache = createHostCache(() => 1000)

  const req = Promise.all([listOrcaHosts(exec, cache), listOrcaHosts(exec, cache)])
  finish(okResult(HOSTS_JSON))
  const [first, second] = await req

  assert.deepEqual([calls, first.ok, second], [['orca host list --json'], true, first])
})

test('concurrent probeRemoteHookah calls share one in-flight SSH version probe', async () => {
  const calls: string[] = []
  let finish!: (result: ExecResult) => void
  const pending = new Promise<ExecResult>((resolve) => { finish = resolve })
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const exec = keyedExec(new Map([[versionKey, pending]]), calls)
  const cache = createHostCache(() => 1000)

  const req = Promise.all([
    probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah'),
    probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')
  ])
  finish(okResult('hookah 0.7.2\n'))
  await req
  const cachedBin = cache.getBinary('ssh:1', 'strana-immers', 'hookah')

  assert.deepEqual([calls, cachedBin], [[versionKey], 'hookah'])
})

test('remote client bounds 16 concurrent commands to MAX_SSH_CONCURRENCY active SSH processes on POSIX', async () => {
  const { peak, active, projects, roots } = await measureConcurrentPeak('linux')

  assert.deepEqual([peak, active, projects], [MAX_SSH_CONCURRENCY, 0, roots])
})

test('remote client bounds 16 concurrent commands to 2 active SSH processes on Windows', async () => {
  const { peak, active, projects, roots } = await measureConcurrentPeak('win32')

  assert.deepEqual([peak, active, projects], [2, 0, roots])
})

test('queued SSH commands short-circuit inside limiter when slot 1 fails with exit 255', async () => {
  const cache = createHostCache(() => 1000, 'linux')
  cache.setBinary('ssh:bao', 'bao-dev', 'hookah', 'hookah', cache.generation())
  const roots = Array.from({ length: 16 }, (_, idx) => `/srv/monorepo/pkg-${idx}`)
  let spawned = 0
  const exec: Exec = async () => {
    spawned++
    await Promise.resolve()
    return { code: 255, stdout: '', stderr: 'Connection reset by peer\n', failed: null }
  }

  const client = await probeRemoteHookah(exec, cache, 'bao-dev', 'ssh:bao', 'hookah')
  const errors = await Promise.all(roots.map((root) => rejectionMessage(client.status(root))))
  const expected = 'cannot reach SSH host bao-dev: Connection reset by peer. Verify non-interactive SSH access or update Remote hosts in Settings.'

  assert.equal(spawned <= MAX_SSH_CONCURRENCY, true)
  assert.deepEqual(errors, Array.from({ length: 16 }, () => expected))
})
