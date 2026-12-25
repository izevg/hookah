// Unit tests for Orca host list parsing, environment discovery, and remote routing.
import { assert, test } from 'orca/testing'
import type { Exec, ExecResult } from '../../src/hookah'
import { createHostCache } from '../../src/remote/cache'
import {
  environmentSelector, listEnvironmentWorktrees, parseOrcaHosts, probeRemoteHookah,
  resolvePairedEnvironmentFocus, resolveRemoteHost
} from '../../src/remote/router'
import { buildRemoteCommand, parseRemoteHostMapping } from '../../src/remote/ssh'

const OK = (stdout: string): ExecResult => ({ code: 0, stdout, stderr: '', failed: null })
const EMPTY_MAP = parseRemoteHostMapping('')

const HOSTS_JSON = JSON.stringify({
  ok: true,
  result: {
    hosts: [
      {
        kind: 'ssh', name: 'strana-immers', id: 'ssh-1792757253897-nn6cdx',
        selector: '--host ssh:ssh-1792757253897-nn6cdx', connected: true, connectionStatus: 'connected'
      },
      {
        kind: 'ssh', name: 'offline-box', id: 'ssh-offline-1',
        selector: '--host ssh:ssh-offline-1', connected: false, connectionStatus: 'disconnected'
      },
      {
        kind: 'environment', name: 'strana-immers', id: 'f5a80d25-cb78-417a-8ad6-e3aa5a5d6ec9',
        platform: 'linux', selector: '--environment strana-immers'
      },
      {
        kind: 'environment', name: 'offline-box', id: 'env-offline-1',
        platform: 'linux', selector: '--environment offline-box'
      }
    ]
  }
})

const ENV_WORKTREES_JSON = JSON.stringify({
  ok: true,
  result: {
    worktrees: [
      { id: 'repo-a::/srv/repo-a/main', repoId: 'repo-a', displayName: 'main', branch: 'refs/heads/main', path: '/srv/repo-a/main', hostId: 'local' },
      { id: 'repo-a::/srv/repo-a/fix', repoId: 'repo-a', displayName: 'fix', branch: 'refs/heads/fix', path: '/srv/repo-a/fix', hostId: 'local' },
      { id: 'repo-remote::/other/main', repoId: 'repo-remote', displayName: 'other', branch: 'main', path: '/other/main', hostId: 'ssh:nested' }
    ]
  }
})

function keyedExec(table: Map<string, ExecResult>, calls: string[]): Exec {
  return async (file, args) => {
    const key = [file, ...args].join(' ')
    calls.push(key)
    return table.get(key) ?? { code: 2, stdout: '', stderr: `unmatched: ${key}`, failed: null }
  }
}

const sshKey = (target: string, cwd: string, file: string, ...args: string[]) =>
  ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '--', target, buildRemoteCommand(cwd, file, args)].join(' ')

test('parseOrcaHosts extracts ssh and environment hosts from wrapped JSON', () => {
  const hosts = parseOrcaHosts(HOSTS_JSON)

  assert.deepEqual(hosts.map((h) => [h.kind, h.name, h.connected]), [
    ['ssh', 'strana-immers', true],
    ['ssh', 'offline-box', false],
    ['environment', 'strana-immers', null],
    ['environment', 'offline-box', null]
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

test('listEnvironmentWorktrees queries orca with --environment and drops non-local server rows', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca worktree list --environment strana-immers --json', OK(ENV_WORKTREES_JSON)]]), calls)

  const entries = await listEnvironmentWorktrees(exec, 'strana-immers')

  assert.deepEqual(entries.map((e) => e.id), ['repo-a::/srv/repo-a/main', 'repo-a::/srv/repo-a/fix'])
  assert.deepEqual(calls, ['orca worktree list --environment strana-immers --json'])
})

test('listEnvironmentWorktrees rejects a selector with a leading hyphen', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map(), calls)

  const result = listEnvironmentWorktrees(exec, '--bad')

  await assert.rejects(result, /Invalid Orca environment selector/)
  assert.deepEqual(calls, [])
})

test('resolveRemoteHost uses explicit remoteHosts mapping without querying orca host list', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map(), calls)
  const mapping = parseRemoteHostMapping('ssh:custom=dev@custom.internal')

  const resolution = await resolveRemoteHost(exec, createHostCache(), mapping, 'ssh:custom')

  assert.deepEqual(resolution, {
    kind: 'ssh', target: 'dev@custom.internal', hostKey: 'ssh:custom', hostLabel: 'SSH: dev@custom.internal'
  })
  assert.deepEqual(calls, [])
})

test('resolveRemoteHost matches a connected SSH host from orca host list by ssh:id', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', OK(HOSTS_JSON)]]), calls)

  const resolution = await resolveRemoteHost(exec, createHostCache(), EMPTY_MAP, 'ssh:ssh-1792757253897-nn6cdx')

  assert.deepEqual(resolution, {
    kind: 'ssh', target: 'strana-immers', hostKey: 'ssh:ssh-1792757253897-nn6cdx', hostLabel: 'SSH: strana-immers'
  })
  assert.deepEqual(calls, ['orca host list --json'])
})

test('resolveRemoteHost returns disconnected diagnostic for a disconnected SSH host', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', OK(HOSTS_JSON)]]), calls)

  const resolution = await resolveRemoteHost(exec, createHostCache(), EMPTY_MAP, 'ssh:ssh-offline-1')

  assert.equal(resolution.kind, 'disconnected')
  assert.match(resolution.kind === 'disconnected' ? resolution.reason : '', /offline-box is disconnected/)
})

test('resolveRemoteHost lets explicit remoteHosts override a disconnected SSH host by name', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([['orca host list --json', OK(HOSTS_JSON)]]), calls)
  const mapping = parseRemoteHostMapping('offline-box=ops@offline.internal')

  const resolution = await resolveRemoteHost(exec, createHostCache(), mapping, 'ssh:ssh-offline-1')

  assert.deepEqual(resolution, {
    kind: 'ssh', target: 'ops@offline.internal', hostKey: 'ssh:ssh-offline-1', hostLabel: 'SSH: ops@offline.internal'
  })
})

test('resolveRemoteHost caches orca host list across repeated calls within TTL', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const exec = keyedExec(new Map([['orca host list --json', OK(HOSTS_JSON)]]), calls)

  await resolveRemoteHost(exec, cache, EMPTY_MAP, 'ssh:ssh-1792757253897-nn6cdx')
  await resolveRemoteHost(exec, cache, EMPTY_MAP, 'ssh:ssh-offline-1')

  assert.deepEqual(calls, ['orca host list --json'])
})

test('resolvePairedEnvironmentFocus matches worktree ID and pairs with connected SSH host', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([
    ['orca host list --json', OK(HOSTS_JSON)],
    ['orca worktree list --environment strana-immers --json', OK(ENV_WORKTREES_JSON)]
  ]), calls)

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), EMPTY_MAP, 'repo-a::/srv/repo-a/main', null)

  assert.equal(outcome.kind, 'resolved')
  assert.deepEqual(outcome.kind === 'resolved'
    ? [outcome.match.target, outcome.match.hostLabel, outcome.match.focus.id, outcome.match.siblings.map((s) => s.id)]
    : [],
  ['strana-immers', 'Remote: strana-immers', 'repo-a::/srv/repo-a/main', ['repo-a::/srv/repo-a/fix']])
})

test('resolvePairedEnvironmentFocus returns diagnostic when paired environment SSH host is disconnected', async () => {
  const calls: string[] = []
  const exec = keyedExec(new Map([
    ['orca host list --json', OK(HOSTS_JSON)],
    ['orca worktree list --environment offline-box --json', OK(ENV_WORKTREES_JSON)]
  ]), calls)

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), EMPTY_MAP, 'repo-a::/srv/repo-a/main', 'env-offline-1')

  assert.equal(outcome.kind, 'diagnostic')
  assert.match(outcome.kind === 'diagnostic' ? outcome.reason : '', /offline-box is disconnected/)
})

test('resolvePairedEnvironmentFocus uses explicit remoteHosts mapping for an environment without SSH entry', async () => {
  const envOnly = JSON.stringify({
    ok: true,
    result: { hosts: [{ kind: 'environment', name: 'prod-env', id: 'env-prod', selector: '--environment prod-env' }] }
  })
  const calls: string[] = []
  const exec = keyedExec(new Map([
    ['orca host list --json', OK(envOnly)],
    ['orca worktree list --environment prod-env --json', OK(ENV_WORKTREES_JSON)]
  ]), calls)
  const mapping = parseRemoteHostMapping('prod-env=deploy@prod.internal')

  const outcome = await resolvePairedEnvironmentFocus(exec, createHostCache(), mapping, 'repo-a::/srv/repo-a/main', null)

  assert.equal(outcome.kind, 'resolved')
  assert.deepEqual(outcome.kind === 'resolved' ? [outcome.match.target, outcome.match.hostLabel] : [],
    ['deploy@prod.internal', 'Remote: prod-env'])
})

test('probeRemoteHookah caches resolved binary and skips redundant --version SSH probes', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const exec = keyedExec(new Map([[versionKey, OK('hookah 0.7.2\n')]]), calls)

  await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')
  await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')

  assert.deepEqual(calls, [versionKey])
})

test('probeRemoteHookah negative-caches unreachable failures and retries after cache.clear', async () => {
  const calls: string[] = []
  const cache = createHostCache(() => 1000)
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const table = new Map<string, ExecResult>([
    [versionKey, { code: 255, stdout: '', stderr: 'ssh: connect to host strana-immers: Connection timed out\n', failed: null }]
  ])
  const exec = keyedExec(table, calls)

  await assert.rejects(probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah'), /cannot reach SSH host strana-immers/)
  await assert.rejects(probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah'), /cannot reach SSH host strana-immers/)
  const callsBeforeClear = calls.length
  cache.clear()
  table.set(versionKey, OK('hookah 0.7.2\n'))
  await probeRemoteHookah(exec, cache, 'strana-immers', 'ssh:1', 'hookah')

  assert.equal(callsBeforeClear, 1)
  assert.equal(calls.length, 2)
})
